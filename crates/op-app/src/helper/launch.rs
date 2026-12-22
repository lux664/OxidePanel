//! The real launcher. **Shows a UAC prompt.** Not compiled into tests.
//!
//! Written and reviewed, never executed during development: a debug build
//! refuses to launch unless the owner sets `OXIDEPANEL_ALLOW_ELEVATED_HELPER=1`
//! (see [`super::launch_permitted`]).

use std::path::PathBuf;

use op_proto::client;
use op_proto::{HelperError, Reply, Request};

use super::{
    HelperLauncher, HelperLink, LaunchError, LaunchFailed, LeftHelper, LinkLost, Unavailable,
};
use crate::logger::{Code, Event, event};

/// The opt-in a development build needs before it may raise a UAC prompt.
const OPT_IN: &str = "OXIDEPANEL_ALLOW_ELEVATED_HELPER";

pub struct RealLauncher;

fn permitted() -> Result<(), String> {
    super::launch_permitted(
        cfg!(debug_assertions),
        std::env::var(OPT_IN).ok().as_deref(),
    )
}

/// `oxidepanel-helper.exe` next to this program.
fn helper_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.join("oxidepanel-helper.exe");
    path.is_file().then_some(path)
}

/// Whether `exe` and every folder above it may be changed only by
/// administrators (read only). The path is the owner's: only the verdict is
/// recorded.
fn protected(exe: &std::path::Path) -> bool {
    match op_proto::win::acl::check_admin_only_writable(exe) {
        Ok(()) => true,
        Err(f) => {
            log::warn!("program folder not protected: {}", f.reason);
            false
        }
    }
}

/// This program and the helper beside it.
fn both_protected(helper: &std::path::Path) -> bool {
    protected(helper) && std::env::current_exe().is_ok_and(|ui| protected(&ui))
}

impl HelperLauncher for RealLauncher {
    /// No disk: only whether this build may start it.
    fn available(&self) -> bool {
        permitted().is_ok()
    }

    /// Reads the permissions of both programs and their folders (read
    /// only): the check `start_helper_keeping` makes before its prompt, and
    /// the one the helper makes of `oxidepanel.exe` after it (exit 61), so a
    /// copy that could never start the helper says so up front.
    fn unavailable(&self) -> Option<Unavailable> {
        if permitted().is_err() {
            return Some(Unavailable::NotPermitted);
        }
        let Some(exe) = helper_exe() else {
            return Some(Unavailable::NoHelperProgram);
        };
        (!both_protected(&exe)).then_some(Unavailable::NotProtected)
    }

    fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed> {
        permitted().map_err(|m| {
            event(Event::HelperStartFailed {
                why: Unavailable::NotPermitted.reason(),
                code: Code::None,
            });
            LaunchError::NotAllowed(m)
        })?;
        let exe = helper_exe().ok_or_else(|| {
            event(Event::HelperStartFailed {
                why: Unavailable::NoHelperProgram.reason(),
                code: Code::None,
            });
            LaunchError::NotAllowed("its program is not installed next to OxidePanel.".into())
        })?;
        // The helper refuses a user-writable `oxidepanel.exe` only after the
        // prompt (exit 61): refuse here instead, without one.
        // `start_helper_keeping` checks the helper's own program.
        if !std::env::current_exe().is_ok_and(|ui| protected(&ui)) {
            event(Event::HelperStartFailed {
                why: Unavailable::NotProtected.reason(),
                code: Code::None,
            });
            return Err(LaunchError::NotAllowed(super::NOT_PROTECTED.into()).into());
        }
        // The prompt is owned by no window: the shell's own UAC dialog.
        // A start that fails after the helper process exists hands it back:
        // the session keeps it until it has exited.
        let session = client::start_helper_keeping(&exe, None).map_err(|f| LaunchFailed {
            error: super::start::launch_error(f.error),
            left: f.process.map(|p| Box::new(Left(p)) as Box<dyn LeftHelper>),
        })?;
        Ok(Box::new(RealLink(session)))
    }
}

struct RealLink(client::HelperSession);

impl HelperLink for RealLink {
    fn request(&mut self, request: Request) -> Result<Result<Reply, HelperError>, LinkLost> {
        // Requests are sent one at a time, so a helper whose process has
        // already exited has nothing of ours: this one is never written.
        if self.0.process.has_exited() {
            return Err(LinkLost {
                why: "the helper's process had exited".into(),
                sent: false,
            });
        }
        self.0.client.request(request).map_err(|e| LinkLost {
            why: e.to_string(),
            sent: true,
        })
    }

    fn abandon(self: Box<Self>) -> Option<Box<dyn LeftHelper>> {
        Some(Box::new(Left(self.0.abandon())))
    }
}

/// A lost helper's process (or one whose start failed): its handle, kept to
/// see it exit.
struct Left(client::HelperProcess);

impl LeftHelper for Left {
    fn wait_exit(&self, timeout: std::time::Duration) -> bool {
        self.0.wait_exit(timeout)
    }

    fn has_exited(&self) -> bool {
        self.0.has_exited()
    }

    fn exit_code(&self) -> Option<u32> {
        self.0.exit_code()
    }
}
