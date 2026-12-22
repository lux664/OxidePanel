//! Switch A: the per-user `.cpl` verb (research `control-panel-redirect.md`
//! 2.2), written by this unelevated process, recorded in the UI journal.
//!
//! The one value: `HKCU\Software\Classes\cplfile\shell\cplopen\command`,
//! default, `REG_SZ` `"<install dir>\oxide-redirect.exe" --cpl "%1",%*`.
//! Nothing under HKLM is touched, so removing it restores Windows' verb.
//!
//! The command runs the stub, not `oxidepanel.exe` (research 2.2 names
//! `oxidepanel.exe --cpl`, and in the same section asks for a small program
//! that falls back when OxidePanel is missing): the stub's route table and
//! pass-through are then the only ones, and a `.cpl` the stub does not
//! route reaches the real Control Panel exactly as Windows would have
//! started it.

use op_core::{ApplyError, ChangeApplier, ChangeOp, NewChange, Scope, Value};
use std::sync::{Arc, Mutex, MutexGuard};

use super::Install;

/// Journal area of Switch A.
pub const AREA: &str = "redirect.cpl";
/// The one journal key in [`AREA`].
pub const KEY: &str = "cplopen";
/// The verb's arguments after the program (the stub's `route::VERB_ARGS`
/// holds the same text; its tests check).
pub const VERB_ARGS: &str = r#" --cpl "%1",%*"#;

/// The keys from `HKCU` down to the one holding the value. Constants: no
/// key name ever comes from anywhere else.
pub const CHAIN: [&str; 4] = [
    r"Software\Classes\cplfile",
    r"Software\Classes\cplfile\shell",
    r"Software\Classes\cplfile\shell\cplopen",
    r"Software\Classes\cplfile\shell\cplopen\command",
];

/// The command key's default value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Absent,
    /// `REG_SZ` text.
    Text(String),
    /// Any other type.
    OtherType,
}

/// What the verb looks like now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CplRead {
    /// How many keys of [`CHAIN`] exist, from the top (0 to 4).
    pub depth: u8,
    pub command: Command,
    /// The command key holds a value besides its default (a
    /// `DelegateExecute`, say): someone else's.
    pub command_extra: bool,
}

impl CplRead {
    pub const CLEAN: CplRead = CplRead {
        depth: 0,
        command: Command::Absent,
        command_extra: false,
    };
}

/// The HKCU operations, on [`CHAIN`] only. Reads and the two writes; the
/// real one never runs in tests.
pub trait CplRegistry: Send + Sync {
    fn read(&self) -> Result<CplRead, String>;
    /// Creates the missing keys of [`CHAIN`] and sets the command key's
    /// default value to `command` (`REG_SZ`).
    fn write(&self, command: &str) -> Result<(), String>;
    /// Deletes the command key's default value, then each key of
    /// [`CHAIN`] from the deepest up while it is empty (no value, no
    /// subkey) and more than `keep` keys exist.
    fn remove(&self, keep: u8) -> Result<(), String>;
}

/// The verb's command for the stub at `stub` (canonical path).
pub fn command_for(stub: &str) -> String {
    format!("\"{stub}\"{VERB_ARGS}")
}

/// What the verb is, for OxidePanel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CplKind {
    /// Windows' own verb.
    Off,
    /// Our command for this install.
    On,
    /// Our command's shape for another folder: left by an older or moved
    /// install. Switching off removes it; nothing puts it back.
    Stale,
    /// Someone else's: left alone.
    NotOurs,
}

/// Classifies a read against our command. Text only: a path read from the
/// registry is never opened.
pub fn classify(read: &CplRead, ours: Option<&str>) -> CplKind {
    if read.command_extra {
        return CplKind::NotOurs;
    }
    match &read.command {
        Command::Absent => CplKind::Off,
        Command::Text(t) if ours.is_some_and(|o| t.eq_ignore_ascii_case(o)) => CplKind::On,
        Command::Text(t) if ours_by_shape(t) => CplKind::Stale,
        _ => CplKind::NotOurs,
    }
}

/// `"X:\...\oxide-redirect.exe" --cpl "%1",%*` exactly, with a plain local
/// drive path.
pub fn ours_by_shape(text: &str) -> bool {
    let Some(quoted) = text.strip_suffix(VERB_ARGS) else {
        return false;
    };
    let Some(path) = quoted.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return false;
    };
    let Some((dir, file)) = path.rsplit_once('\\') else {
        return false;
    };
    file.eq_ignore_ascii_case(super::STUB_FILE) && super::local_drive_path(dir) && dir.len() > 3
}

/// Why a switch could not be changed. The sentence is shown whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchError {
    Refused(&'static str),
    Failed(String),
}

pub const CPL_NOT_OURS: &str =
    "another program opens .cpl files for this account; OxidePanel leaves it alone";
pub const CPL_STALE: &str =
    "an older OxidePanel left its .cpl setting for this account; switch it off first";
pub const STUB_MISSING: &str = "OxidePanel's redirect program is missing; reinstall OxidePanel";
/// R4: the stub's folder is not admin-only (a build folder, a portable
/// copy).
pub const STUB_UNPROTECTED: &str = "OxidePanel is in a folder that programs can change without \
     administrator rights, so Control Panel is not sent to it. Install OxidePanel with its \
     setup program to use this";
pub const NO_UNDO: &str = "this change cannot be undone";
/// Undo or redo from a development build's History: one clause, shown
/// after "Could not undo: " (no full stop of its own).
pub const DEV_BUILD_UNDO: &str = "only an installed OxidePanel changes how Control Panel opens";

fn change(description: &str, before: Value, after: Value) -> NewChange {
    NewChange::reversible(
        description,
        vec![ChangeOp {
            area: AREA.into(),
            key: KEY.into(),
            scope: Scope::User,
            before,
            after,
        }],
    )
}

pub const ON_TEXT: &str = "Opened .cpl files in OxidePanel";
pub const OFF_TEXT: &str = "Stopped opening .cpl files in OxidePanel";

/// Held across every read-check-write of the verb: a page click and a
/// History undo or redo never interleave in this process (a failed
/// click's rollback could otherwise remove what History just wrote).
/// shortcut: one process only; two OxidePanel copies on different
/// settings folders are not serialised (each re-reads, and the applier's
/// conflict check refuses what moved).
static CHANGING: Mutex<()> = Mutex::new(());

pub(super) fn changing() -> MutexGuard<'static, ()> {
    CHANGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Switches the `.cpl` verb on for this account. `Ok(None)`: already on,
/// nothing written. `Ok(Some(change))`: written; the caller records it.
/// Called only from a page handler, on the owner's action.
pub fn switch_on(
    reg: &dyn CplRegistry,
    install: &dyn Install,
) -> Result<Option<NewChange>, SwitchError> {
    let _one = changing();
    let (stub, present) = install.stub().ok_or(SwitchError::Refused(STUB_MISSING))?;
    if !present {
        return Err(SwitchError::Refused(STUB_MISSING));
    }
    if !install.stub_protected() {
        return Err(SwitchError::Refused(STUB_UNPROTECTED));
    }
    let ours = command_for(&stub);
    let read = reg.read().map_err(SwitchError::Failed)?;
    match classify(&read, Some(&ours)) {
        CplKind::On => return Ok(None),
        CplKind::Stale => return Err(SwitchError::Refused(CPL_STALE)),
        CplKind::NotOurs => return Err(SwitchError::Refused(CPL_NOT_OURS)),
        CplKind::Off => {}
    }
    let depth = read.depth;
    let written = reg.write(&ours);
    let back = reg.read();
    match (written, back) {
        (Ok(()), Ok(r)) if classify(&r, Some(&ours)) == CplKind::On => Ok(Some(change(
            ON_TEXT,
            Value::UInt(u64::from(depth)),
            Value::Text(ours),
        ))),
        (w, _) => {
            // Put back what was there: our value gone, keys we created gone.
            let _ = reg.remove(depth);
            Err(SwitchError::Failed(match w {
                Err(e) => e,
                Ok(()) => "the setting did not read back as written".into(),
            }))
        }
    }
}

/// Switches the `.cpl` verb off for this account: removes our command, or
/// a stale one of our shape, and the keys left empty. Someone else's verb
/// is left alone. Always possible without the stub.
pub fn switch_off(
    reg: &dyn CplRegistry,
    install: &dyn Install,
) -> Result<Option<NewChange>, SwitchError> {
    let _one = changing();
    let ours = install.stub().map(|(s, _)| command_for(&s));
    let read = reg.read().map_err(SwitchError::Failed)?;
    let Command::Text(before) = &read.command else {
        return Ok(None);
    };
    match classify(&read, ours.as_deref()) {
        CplKind::On | CplKind::Stale => {}
        CplKind::Off | CplKind::NotOurs => return Ok(None),
    }
    reg.remove(0).map_err(SwitchError::Failed)?;
    let after = reg.read().map_err(SwitchError::Failed)?;
    if after.command != Command::Absent {
        return Err(SwitchError::Failed(
            "the setting is still there after removing it".into(),
        ));
    }
    Ok(Some(change(
        OFF_TEXT,
        Value::Text(before.clone()),
        Value::UInt(u64::from(after.depth)),
    )))
}

/// Undo and redo of Switch A through the UI journal. Writes only our
/// command for this install (so undoing the removal of a stale value is
/// refused), and only over the state the change left.
pub struct CplApplier {
    pub reg: Arc<dyn CplRegistry>,
    pub install: Arc<dyn Install>,
    /// A development build refuses undo and redo too: it may share the
    /// settings folder (and so History) with the installed copy.
    pub dev_build: bool,
}

impl ChangeApplier for CplApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if op.area != AREA || op.key != KEY || op.scope != Scope::User {
            return Err(ApplyError::Invalid(format!("{}:{}", op.area, op.key)));
        }
        if self.dev_build {
            return Err(ApplyError::Invalid(DEV_BUILD_UNDO.into()));
        }
        let _one = changing();
        let failed = |e: String| ApplyError::Failed(e);
        let read = self.reg.read().map_err(failed)?;
        match (&op.before, &op.after) {
            // Put our command back (redo of an enable, undo of a disable).
            (Value::UInt(_), Value::Text(cmd)) => {
                let ours = self.install.stub().map(|(s, _)| command_for(&s));
                if ours.as_deref().is_none_or(|o| !o.eq_ignore_ascii_case(cmd)) {
                    return Err(ApplyError::Invalid(NO_UNDO.into()));
                }
                // The same checks as switching on: never a verb naming a
                // missing or replaceable program.
                if !self.install.stub().is_some_and(|(_, present)| present) {
                    return Err(ApplyError::Invalid(STUB_MISSING.into()));
                }
                if !self.install.stub_protected() {
                    return Err(ApplyError::Invalid(STUB_UNPROTECTED.into()));
                }
                if read.command != Command::Absent || read.command_extra {
                    return Err(ApplyError::Conflict(
                        "the .cpl setting was changed since".into(),
                    ));
                }
                self.reg.write(cmd).map_err(failed)?;
                let back = self.reg.read().map_err(failed)?;
                if classify(&back, ours.as_deref()) != CplKind::On {
                    let _ = self.reg.remove(read.depth);
                    return Err(ApplyError::Failed(
                        "the setting did not read back as written".into(),
                    ));
                }
                Ok(())
            }
            // Take our command away (undo of an enable, redo of a disable).
            (Value::Text(cmd), Value::UInt(keep)) => {
                let same = matches!(&read.command, Command::Text(t) if t.eq_ignore_ascii_case(cmd));
                if !same || read.command_extra {
                    return Err(ApplyError::Conflict(
                        "the .cpl setting was changed since".into(),
                    ));
                }
                let keep = u8::try_from(*keep)
                    .ok()
                    .filter(|k| usize::from(*k) <= CHAIN.len())
                    .ok_or_else(|| ApplyError::Invalid("saved key depth".into()))?;
                self.reg.remove(keep).map_err(failed)
            }
            _ => Err(ApplyError::Invalid("saved .cpl setting".into())),
        }
    }
}

/// An in-memory [`CplRegistry`]: the chain's depth, the command, and
/// whether the command key holds something else.
#[derive(Clone, Default)]
pub struct FakeCpl {
    pub state: Arc<std::sync::Mutex<FakeCplState>>,
}

#[derive(Clone, Debug, Default)]
pub struct FakeCplState {
    pub depth: u8,
    pub command: Option<Command>,
    pub command_extra: bool,
    /// Keys other than the next one in the chain hang under these levels
    /// (1-based), so they are never empty.
    pub busy: Vec<u8>,
    pub fail_write: bool,
    pub fail_remove: bool,
    pub writes: u32,
}

impl CplRegistry for FakeCpl {
    fn read(&self) -> Result<CplRead, String> {
        let s = self.state.lock().unwrap();
        Ok(CplRead {
            depth: s.depth,
            command: s.command.clone().unwrap_or(Command::Absent),
            command_extra: s.command_extra,
        })
    }
    fn write(&self, command: &str) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        s.writes += 1;
        if s.fail_write {
            // Fails after creating the keys, like a real partial write.
            s.depth = 4;
            return Err("access denied".into());
        }
        s.depth = 4;
        s.command = Some(Command::Text(command.into()));
        Ok(())
    }
    fn remove(&self, keep: u8) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        s.writes += 1;
        if s.fail_remove {
            return Err("access denied".into());
        }
        s.command = None;
        while s.depth > keep {
            let empty = !(s.depth == 4 && s.command_extra) && !s.busy.contains(&s.depth);
            if !empty {
                break;
            }
            s.depth -= 1;
        }
        Ok(())
    }
}

/// The real HKCU operations. Never called in tests.
#[cfg(windows)]
pub struct RealCpl;

#[cfg(windows)]
mod real {
    use super::{CHAIN, Command, CplRead, CplRegistry, RealCpl};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
        REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW,
        RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn err(what: &str, e: WIN32_ERROR) -> String {
        format!("{what}: error {}", e.0)
    }

    /// An open HKCU key, closed on drop.
    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: opened by RegOpenKeyExW/RegCreateKeyExW, closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open(
        path: &str,
        access: windows::Win32::System::Registry::REG_SAM_FLAGS,
    ) -> Result<Option<Key>, String> {
        let w = wide(path);
        let mut h = HKEY::default();
        // SAFETY: constant path from CHAIN; valid out pointer.
        let r =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()), None, access, &mut h) };
        match r {
            ERROR_SUCCESS => Ok(Some(Key(h))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(err(path, e)),
        }
    }

    /// (values, subkeys) of an open key.
    fn counts(k: &Key) -> Result<(u32, u32), String> {
        let (mut subkeys, mut values) = (0u32, 0u32);
        // SAFETY: open key; only the two counts are asked for.
        let r = unsafe {
            RegQueryInfoKeyW(
                k.0,
                None,
                None,
                None,
                Some(&mut subkeys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        };
        if r != ERROR_SUCCESS {
            return Err(err("query key", r));
        }
        Ok((values, subkeys))
    }

    impl CplRegistry for RealCpl {
        fn read(&self) -> Result<CplRead, String> {
            let mut depth = 0u8;
            let mut last = None;
            for path in CHAIN {
                match open(path, KEY_READ)? {
                    Some(k) => {
                        depth += 1;
                        last = Some(k);
                    }
                    None => break,
                }
            }
            if depth < 4 {
                return Ok(CplRead {
                    depth,
                    command: Command::Absent,
                    command_extra: false,
                });
            }
            let k = last.expect("depth 4 means the command key is open");
            let mut ty = REG_VALUE_TYPE::default();
            let mut buf = vec![0u8; 4096];
            let mut len = buf.len() as u32;
            // SAFETY: open key; the default value; buffer and its size.
            let r = unsafe {
                RegQueryValueExW(
                    k.0,
                    PCWSTR::null(),
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            let command = match r {
                ERROR_FILE_NOT_FOUND => Command::Absent,
                ERROR_SUCCESS if ty == REG_SZ && len.is_multiple_of(2) => {
                    let units: Vec<u16> = buf[..len as usize]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    let text = String::from_utf16_lossy(&units);
                    Command::Text(text.trim_end_matches('\0').to_owned())
                }
                ERROR_SUCCESS => Command::OtherType,
                e => return Err(err("read the .cpl verb", e)),
            };
            let (values, _) = counts(&k)?;
            let default_counted = u32::from(command != Command::Absent);
            Ok(CplRead {
                depth,
                command,
                command_extra: values > default_counted,
            })
        }

        fn write(&self, command: &str) -> Result<(), String> {
            let mut h = HKEY::default();
            let path = wide(CHAIN[3]);
            // SAFETY: constant path; creates the missing keys of the chain;
            // valid out pointer.
            let r = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(path.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    None,
                    &mut h,
                    None,
                )
            };
            if r != ERROR_SUCCESS {
                return Err(err("create the .cpl verb", r));
            }
            let k = Key(h);
            let data: Vec<u8> = wide(command).iter().flat_map(|u| u.to_le_bytes()).collect();
            // SAFETY: open key; the default value; REG_SZ bytes with their
            // terminating NUL.
            let r = unsafe { RegSetValueExW(k.0, PCWSTR::null(), None, REG_SZ, Some(&data)) };
            if r != ERROR_SUCCESS {
                return Err(err("set the .cpl verb", r));
            }
            Ok(())
        }

        fn remove(&self, keep: u8) -> Result<(), String> {
            if let Some(k) = open(CHAIN[3], KEY_SET_VALUE)? {
                // SAFETY: open key; the default value.
                let r = unsafe { RegDeleteValueW(k.0, PCWSTR::null()) };
                if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
                    return Err(err("remove the .cpl verb", r));
                }
            }
            for i in (usize::from(keep)..CHAIN.len()).rev() {
                let Some(k) = open(CHAIN[i], KEY_READ)? else {
                    continue;
                };
                if counts(&k)? != (0, 0) {
                    break;
                }
                drop(k);
                let (parent, name) = CHAIN[i]
                    .rsplit_once('\\')
                    .expect("chain paths have a parent");
                let Some(p) = open(parent, KEY_SET_VALUE | KEY_READ)? else {
                    break;
                };
                let n = wide(name);
                // SAFETY: open parent; a constant child name; deletes only
                // an empty key (checked above; Windows refuses one with
                // subkeys).
                let r = unsafe { RegDeleteKeyW(p.0, PCWSTR(n.as_ptr())) };
                if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
                    return Err(err("remove an empty key of the .cpl verb", r));
                }
            }
            Ok(())
        }
    }
}
