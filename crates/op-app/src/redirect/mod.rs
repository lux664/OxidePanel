//! The Control Panel redirect, app side; its
//! switches are on the Behaviour page
//! (`docs/research/control-panel-redirect.md` section 7,
//! `docs/design/protocol-6.md` part B).
//!
//! Two switches, both off by default, and nothing here turns one on except
//! a call from a page handler on the owner's action:
//! - **Switch A** (`cpl.rs`): this account's `.cpl` verb, written by this
//!   unelevated process in HKCU and recorded in the UI journal
//!   ([`cpl::AREA`], undone by [`cpl::CplApplier`]).
//! - **Switch B** (`machine.rs`): the IFEO `Debugger` value on
//!   `control.exe`, through the helper's protocol 6 request; the helper
//!   journals it. Read unelevated for the status (`ifeo.rs`).
//!
//! [`status::status`] is the one status a page draws. Switching off is
//! always offered when anything of ours (or left by an older install) is
//! there, without the stub.
//!
//! The stub `oxide-redirect.exe` (its own crate) opens OxidePanel only for
//! an account whose Switch A is on; every other account gets Windows'
//! Control Panel even with Switch B on.

// Nothing calls this module until its settings page lands.
#![allow(dead_code)]

pub mod cpl;
pub mod ifeo;
pub mod machine;
pub mod machine_log;
pub mod status;

#[cfg(test)]
mod tests;

#[cfg(windows)]
use std::path::Path;
use std::sync::Arc;

use crate::page::Appliers;

/// The stub's file name, beside `oxidepanel.exe`.
pub const STUB_FILE: &str = "oxide-redirect.exe";

/// Where this install's stub is.
pub trait Install: Send + Sync {
    /// The stub's canonical path beside this program (long names, no
    /// `\\?\`), and whether a regular file is there. `None` if this
    /// program's own folder cannot be found.
    fn stub(&self) -> Option<(String, bool)>;
    /// Whether the stub and every folder above it can be changed only by
    /// administrators: the helper's own rule for the stub (B.2), the same
    /// read-only check `oxidepanel.exe` makes of itself and the helper.
    /// A verb must never name a program this account could replace: an
    /// elevated program of this account opening a `.cpl` would run it.
    fn stub_protected(&self) -> bool;
}

/// The real install: this program's own folder. Reads only its own files,
/// never a path from the registry.
pub struct RealInstall;

impl Install for RealInstall {
    fn stub(&self) -> Option<(String, bool)> {
        let exe = std::fs::canonicalize(std::env::current_exe().ok()?).ok()?;
        let text = exe.to_str()?;
        let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
        let (dir, _) = plain.rsplit_once('\\')?;
        if !local_drive_path(dir) {
            return None;
        }
        let stub = format!("{dir}\\{STUB_FILE}");
        let present = std::fs::symlink_metadata(&stub).is_ok_and(|m| m.is_file());
        Some((stub, present))
    }

    #[cfg(windows)]
    fn stub_protected(&self) -> bool {
        self.stub().is_some_and(|(stub, present)| {
            present && op_proto::win::acl::check_admin_only_writable(Path::new(&stub)).is_ok()
        })
    }

    #[cfg(not(windows))]
    fn stub_protected(&self) -> bool {
        false
    }
}

/// A fixed install, for tests: protected unless [`FakeInstall::unprotect`]
/// is called.
#[derive(Clone, Default)]
pub struct FakeInstall {
    stub: Arc<std::sync::Mutex<Option<(String, bool)>>>,
    unprotected: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeInstall {
    pub fn at(path: &str, present: bool) -> FakeInstall {
        FakeInstall {
            stub: Arc::new(std::sync::Mutex::new(Some((path.into(), present)))),
            ..FakeInstall::default()
        }
    }

    /// The stub's folder can be changed by this account.
    pub fn unprotect(&self, unprotected: bool) {
        self.unprotected
            .store(unprotected, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Install for FakeInstall {
    fn stub(&self) -> Option<(String, bool)> {
        self.stub.lock().unwrap().clone()
    }

    fn stub_protected(&self) -> bool {
        self.stub().is_some_and(|(_, present)| present)
            && !self.unprotected.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `X:\` followed by non-empty components, none `.` or `..`, no `/`, no
/// character a file name cannot hold. Text only.
pub fn local_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    if path.len() == 3 {
        return true;
    }
    let bad = |c: char| matches!(c, '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c < ' ';
    path[3..]
        .split('\\')
        .all(|s| !s.is_empty() && s != "." && s != ".." && !s.contains(bad) && !device_name(s))
}

/// A reserved device name as a path segment (`CON`, `NUL`, `COM1`, also
/// with an extension or trailing spaces): Windows opens the device for it.
/// Kept in step with the copy in `op-helper/src/backend/ifeo.rs`.
fn device_name(seg: &str) -> bool {
    let base = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
    let up = base.to_ascii_uppercase();
    if matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let num = up.strip_prefix("COM").or_else(|| up.strip_prefix("LPT"));
    num.is_some_and(|n| {
        matches!(
            n,
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{b9}"
                | "\u{b2}"
                | "\u{b3}"
        )
    })
}

/// The reads and the HKCU writes.
#[derive(Clone)]
pub struct RedirectBackend {
    pub cpl: Arc<dyn cpl::CplRegistry>,
    pub ifeo: Arc<dyn ifeo::IfeoReader>,
    pub install: Arc<dyn Install>,
    pub log: Arc<dyn machine_log::MachineLog>,
    /// A development build: neither switch is ever changed from here, in
    /// either direction (the owner's rule for development builds; only an
    /// installed copy changes how Control Panel opens).
    pub dev_build: bool,
    /// Neither switch can be turned on yet, because that was never tried on
    /// a real PC. Turning one off always works.
    pub coming_soon: bool,
}

impl RedirectBackend {
    /// The real system. Built once per process; reads only until a page
    /// handler calls a switch.
    #[cfg(windows)]
    pub fn system() -> RedirectBackend {
        RedirectBackend {
            cpl: Arc::new(cpl::RealCpl),
            ifeo: Arc::new(ifeo::RealIfeo),
            install: Arc::new(RealInstall),
            log: Arc::new(machine_log::RealMachineLog::default()),
            dev_build: cfg!(debug_assertions),
            coming_soon: !op_win::devices::Unverified::ControlPanel.enabled(),
        }
    }

    /// Switch A on or off, for a page handler on the owner's click.
    /// **Blocking** (registry): off the UI thread. Refused in a
    /// development build before anything is read or written.
    pub fn switch_cpl(&self, on: bool) -> Result<Option<op_core::NewChange>, cpl::SwitchError> {
        if self.dev_build {
            return Err(cpl::SwitchError::Refused(status::text::DEV_BUILD));
        }
        if on && self.coming_soon {
            return Err(cpl::SwitchError::Refused(status::text::COMING_SOON));
        }
        if on {
            cpl::switch_on(self.cpl.as_ref(), self.install.as_ref())
        } else {
            cpl::switch_off(self.cpl.as_ref(), self.install.as_ref())
        }
    }

    /// Switch B on or off through the helper, for a page handler on the
    /// owner's click. **Blocking**: off the UI thread. `cpl_on` and
    /// `usable` come from the status the page showed. Refused in a
    /// development build before anything is sent.
    pub fn switch_control(
        &self,
        link: &dyn machine::MachineLink,
        on: bool,
        cpl_on: bool,
        usable: bool,
    ) -> Result<op_proto::Reply, machine::ControlError> {
        if self.dev_build {
            return Err(machine::ControlError::Refused(status::text::DEV_BUILD));
        }
        if on && self.coming_soon {
            return Err(machine::ControlError::Refused(status::text::COMING_SOON));
        }
        machine::switch_control(link, on, cpl_on, usable)
    }

    /// Reads everything the status needs (off the UI thread): both
    /// switches, the stub, and whether the helper's journal holds an
    /// unfinished redirect change. `helper` comes from the caller
    /// ([`machine::helper_status`]).
    pub fn snapshot(&self, helper: Option<op_proto::RedirectStatus>) -> status::Snapshot {
        status::Snapshot {
            cpl: self.cpl.read(),
            native: self.ifeo.read(ifeo::View::Native),
            wow32: self.ifeo.read(ifeo::View::Wow32),
            stub: self.install.stub(),
            stub_protected: self.install.stub_protected(),
            interrupted: self.log.interrupted(),
            helper,
        }
    }
}

/// The current backend: the system's, or in tests this thread's fakes.
#[cfg(all(windows, not(test)))]
pub fn current_backend() -> RedirectBackend {
    static BACKEND: std::sync::OnceLock<RedirectBackend> = std::sync::OnceLock::new();
    BACKEND.get_or_init(RedirectBackend::system).clone()
}

#[cfg(test)]
pub use tests::{current_backend, fakes, set_coming_soon, set_dev_build};

/// The journal applier for Switch A (add to `registry::appliers`).
#[cfg(any(windows, test))]
pub fn appliers() -> Appliers {
    let b = current_backend();
    vec![(
        cpl::AREA,
        Box::new(cpl::CplApplier {
            reg: b.cpl,
            install: b.install,
            dev_build: b.dev_build,
        }),
    )]
}
