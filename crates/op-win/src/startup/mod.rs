//! Startup apps: everything Windows launches when the user signs in.
//!
//! One list across every source: the `Run` keys (user, machine, 32-bit),
//! the two Startup folders, policy-enforced `Run` keys (read-only), logon
//! scheduled tasks and packaged-app startup tasks (read-only: there is no
//! supported way to toggle another package's task). The enabled state of
//! `Run` and folder entries lives in `StartupApproved`, a 12-byte value per
//! entry that Task Manager and Settings share; the original `Run` value is
//! never touched.
//!
//! - **Read:** [`StartupRead`], with a fast part (registry and folders,
//!   milliseconds) and a slow part (the Task Scheduler, a few hundred ms) so
//!   a page can paint early.
//! - **Write:** [`StartupWrite`], implemented by [`StartupWriter`] over three
//!   small traits ([`ApprovedStore`], [`TaskFlags`], [`AdminChannel`]) so the
//!   byte logic is tested without a registry. Per-user entries are written
//!   in-process with the prior bytes captured for undo; machine entries and
//!   tasks go through the elevated helper and return
//!   [`WriteError::NeedsAdmin`] until one is connected.
//! - **Fake:** [`FakeStartup`].
//!
//! Layout of the 12-byte value (community knowledge, layout confirmed by
//! observation, see `docs/research/api-apps-startup.md`): bytes 0..4 are
//! little-endian flags, bytes 4..12 a FILETIME of when it was disabled. Bit 0
//! of the first byte means "disabled". No record at all means enabled.

pub mod admin;
mod fake;
#[cfg(windows)]
mod real;
#[cfg(windows)]
pub(crate) mod reg;

pub use admin::{
    AdminChannel, AdminError, AdminRequest, ApprovedList, NoAdmin, RecordingAdmin, WriteError,
};
pub use fake::{FakeStartup, MemoryApproved, MemoryTasks};
#[cfg(windows)]
pub use real::{RegistryApproved, SystemStartup, SystemTasks};

use crate::Error;
use op_core::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// Whose state an entry is: the signed-in user's or the whole machine's.
/// (A local twin of `op_core::Scope`, which has no `Hash`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    User,
    Machine,
}

impl From<Scope> for op_core::Scope {
    fn from(s: Scope) -> op_core::Scope {
        match s {
            Scope::User => op_core::Scope::User,
            Scope::Machine => op_core::Scope::Machine,
        }
    }
}

/// Which registry view a machine `Run` entry comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegView {
    /// The native (64-bit) `Run` key. The only view for per-user entries.
    Native,
    /// `WOW6432Node\...\Run`, entries added by 32-bit installers.
    Wow32,
}

/// Where a startup entry comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartupSource {
    RunUser,
    RunMachine,
    RunMachine32,
    FolderUser,
    FolderCommon,
    /// `Policies\Explorer\Run` (enforced by policy; read-only).
    PolicyUser,
    PolicyMachine,
    /// A scheduled task with a sign-in trigger.
    LogonTask,
    /// A packaged (MSIX) app's startup task.
    Packaged,
}

impl StartupSource {
    /// A short label for a list.
    pub fn label(self) -> &'static str {
        match self {
            StartupSource::RunUser => "Your registry",
            StartupSource::RunMachine | StartupSource::RunMachine32 => "All users' registry",
            StartupSource::FolderUser => "Your Startup folder",
            StartupSource::FolderCommon => "All users' Startup folder",
            StartupSource::PolicyUser | StartupSource::PolicyMachine => "Policy",
            StartupSource::LogonTask => "Scheduled at sign-in",
            StartupSource::Packaged => "Store app",
        }
    }
}

/// Stable identity of one startup entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StartupId {
    Run {
        scope: Scope,
        view: RegView,
        name: String,
    },
    Folder {
        scope: Scope,
        /// The file name inside the Startup folder.
        file: String,
    },
    Policy {
        scope: Scope,
        name: String,
    },
    Task {
        path: String,
    },
    Packaged {
        family: String,
        task: String,
    },
}

/// Names the `StartupApproved` value that governs an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ApprovedKey {
    pub scope: Scope,
    pub list: ApprovedList,
    pub name: String,
}

impl StartupId {
    /// The `StartupApproved` value for this entry, if it has one.
    pub fn approved_key(&self) -> Option<ApprovedKey> {
        match self {
            StartupId::Run { scope, view, name } => Some(ApprovedKey {
                scope: *scope,
                list: match view {
                    RegView::Native => ApprovedList::Run,
                    RegView::Wow32 => ApprovedList::Run32,
                },
                name: name.clone(),
            }),
            StartupId::Folder { scope, file } => Some(ApprovedKey {
                scope: *scope,
                list: ApprovedList::StartupFolder,
                name: file.clone(),
            }),
            _ => None,
        }
    }

    /// Who may change this entry.
    pub fn access(&self) -> Access {
        match self {
            StartupId::Run { scope, .. } | StartupId::Folder { scope, .. } => match scope {
                Scope::User => Access::User,
                Scope::Machine => Access::NeedsAdmin,
            },
            StartupId::Task { .. } => Access::NeedsAdmin,
            StartupId::Policy { .. } => Access::ReadOnly(ReadOnlyReason::Policy),
            StartupId::Packaged { .. } => Access::ReadOnly(ReadOnlyReason::Packaged),
        }
    }

    /// A string for the undo journal. Round-trips through [`StartupId::from_key`].
    pub fn to_key(&self) -> String {
        fn scope(s: Scope) -> &'static str {
            match s {
                Scope::User => "user",
                Scope::Machine => "machine",
            }
        }
        match self {
            StartupId::Run {
                scope: s,
                view,
                name,
            } => {
                let v = match view {
                    RegView::Native => "native",
                    RegView::Wow32 => "wow32",
                };
                format!("run:{}:{v}:{name}", scope(*s))
            }
            StartupId::Folder { scope: s, file } => format!("folder:{}:{file}", scope(*s)),
            StartupId::Policy { scope: s, name } => format!("policy:{}:{name}", scope(*s)),
            StartupId::Task { path } => format!("task:{path}"),
            StartupId::Packaged { family, task } => format!("pkg:{family}:{task}"),
        }
    }

    /// Parses a journal key. Strict: anything unexpected is `None`.
    pub fn from_key(key: &str) -> Option<StartupId> {
        fn scope(s: &str) -> Option<Scope> {
            match s {
                "user" => Some(Scope::User),
                "machine" => Some(Scope::Machine),
                _ => None,
            }
        }
        let (kind, rest) = key.split_once(':')?;
        let id = match kind {
            "run" => {
                let mut p = rest.splitn(3, ':');
                let s = scope(p.next()?)?;
                let view = match p.next()? {
                    "native" => RegView::Native,
                    "wow32" => RegView::Wow32,
                    _ => return None,
                };
                StartupId::Run {
                    scope: s,
                    view,
                    name: p.next()?.to_string(),
                }
            }
            "folder" => {
                let (s, file) = rest.split_once(':')?;
                StartupId::Folder {
                    scope: scope(s)?,
                    file: file.to_string(),
                }
            }
            "policy" => {
                let (s, name) = rest.split_once(':')?;
                StartupId::Policy {
                    scope: scope(s)?,
                    name: name.to_string(),
                }
            }
            "task" => StartupId::Task {
                path: rest.to_string(),
            },
            "pkg" => {
                let (family, task) = rest.split_once(':')?;
                StartupId::Packaged {
                    family: family.to_string(),
                    task: task.to_string(),
                }
            }
            _ => return None,
        };
        let name = match &id {
            StartupId::Run { name, .. } | StartupId::Policy { name, .. } => name.as_str(),
            StartupId::Folder { file, .. } => file.as_str(),
            StartupId::Task { path } => path.as_str(),
            StartupId::Packaged { family, task } => {
                if family.is_empty() || task.is_empty() {
                    return None;
                }
                family.as_str()
            }
        };
        if name.is_empty() || name.contains('\0') {
            return None;
        }
        Some(id)
    }
}

/// Why an entry cannot be changed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyReason {
    /// A policy enforces it.
    Policy,
    /// A packaged app's startup task: change it in Windows Settings.
    Packaged,
}

/// Who can change an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// The UI process, no elevation.
    User,
    /// Only the elevated helper.
    NeedsAdmin,
    ReadOnly(ReadOnlyReason),
}

/// One startup entry as shown in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupItem {
    pub id: StartupId,
    /// What the user sees: the value name, file name without `.lnk`, task
    /// name, or package family.
    pub name: String,
    /// The command line, shortcut path, task action or task id.
    pub command: String,
    pub source: StartupSource,
    pub enabled: bool,
    pub access: Access,
}

// --- The StartupApproved bytes -------------------------------------------

/// Length of a `StartupApproved` value.
pub const APPROVED_LEN: usize = 12;

/// Seconds between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;

/// A FILETIME (100 ns ticks since 1601) for `unix_secs`.
pub fn filetime_from_unix(unix_secs: u64) -> u64 {
    (unix_secs + FILETIME_UNIX_OFFSET_SECS) * 10_000_000
}

/// The current FILETIME.
pub fn filetime_now() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    filetime_from_unix(secs)
}

/// Whether a stored `StartupApproved` value means enabled. No value means
/// enabled; bit 0 of the first byte set means disabled; the other bits are
/// not interpreted.
pub fn approved_enabled(bytes: Option<&[u8]>) -> bool {
    match bytes.and_then(|b| b.first()) {
        None => true,
        Some(first) => first & 1 == 0,
    }
}

/// The value Windows writes for an enabled entry.
pub fn encode_enabled() -> Vec<u8> {
    let mut v = vec![0u8; APPROVED_LEN];
    v[0] = 0x02;
    v
}

/// The value Windows writes for an entry disabled at `filetime`.
pub fn encode_disabled(filetime: u64) -> Vec<u8> {
    let mut v = vec![0u8; APPROVED_LEN];
    v[0] = 0x03;
    v[4..].copy_from_slice(&filetime.to_le_bytes());
    v
}

// --- Raw data and assembly -----------------------------------------------

/// A `Run` registry value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawRun {
    pub scope: Scope,
    pub view: RegView,
    pub name: String,
    pub command: String,
}

/// A file in a Startup folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFolderFile {
    pub scope: Scope,
    pub file: String,
    pub path: String,
}

/// A `Policies\Explorer\Run` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPolicy {
    pub scope: Scope,
    pub name: String,
    pub command: String,
}

/// A scheduled task with a sign-in trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTask {
    /// Full path, e.g. `\Vendor\Updater`.
    pub path: String,
    pub enabled: bool,
    /// The first exec action, program and arguments.
    pub command: String,
}

/// A packaged app's startup task state record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPackaged {
    pub family: String,
    pub task: String,
    /// `StartupTaskState`: 0 disabled, 1 disabled by user, 2 enabled,
    /// 3 disabled by policy, 4 enabled by policy.
    pub state: u32,
}

/// What the readers collect, before it is merged into [`StartupItem`]s.
#[derive(Clone, Debug, Default)]
pub struct RawStartup {
    pub runs: Vec<RawRun>,
    pub folders: Vec<RawFolderFile>,
    pub policies: Vec<RawPolicy>,
    pub tasks: Vec<RawTask>,
    pub packaged: Vec<RawPackaged>,
    pub approved: HashMap<ApprovedKey, Vec<u8>>,
}

/// The package family name without its publisher id:
/// `Vendor.App_8wekyb3d8bbwe` becomes `Vendor.App`.
pub fn family_display_name(family: &str) -> &str {
    family.rsplit_once('_').map_or(family, |(name, _)| name)
}

/// The last component of a task path: `\Vendor\Updater` is `Updater`.
pub fn task_display_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// A shortcut's display name: the file name without `.lnk`/`.url`.
pub fn folder_display_name(file: &str) -> &str {
    let lower = file.to_ascii_lowercase();
    for ext in [".lnk", ".url"] {
        if lower.ends_with(ext) {
            return &file[..file.len() - ext.len()];
        }
    }
    file
}

/// Merges raw sources and the `StartupApproved` state into one list sorted
/// by name. Machine `Run` values are matched to the machine list; a value
/// without a record is enabled.
pub fn assemble(raw: &RawStartup) -> Vec<StartupItem> {
    let mut out = Vec::new();
    for r in &raw.runs {
        let id = StartupId::Run {
            scope: r.scope,
            view: r.view,
            name: r.name.clone(),
        };
        let enabled = id
            .approved_key()
            .map(|k| approved_enabled(raw.approved.get(&k).map(Vec::as_slice)))
            .unwrap_or(true);
        let source = match (r.scope, r.view) {
            (Scope::User, _) => StartupSource::RunUser,
            (Scope::Machine, RegView::Native) => StartupSource::RunMachine,
            (Scope::Machine, RegView::Wow32) => StartupSource::RunMachine32,
        };
        out.push(StartupItem {
            access: id.access(),
            name: r.name.clone(),
            command: r.command.clone(),
            source,
            enabled,
            id,
        });
    }
    for f in &raw.folders {
        let id = StartupId::Folder {
            scope: f.scope,
            file: f.file.clone(),
        };
        let enabled = id
            .approved_key()
            .map(|k| approved_enabled(raw.approved.get(&k).map(Vec::as_slice)))
            .unwrap_or(true);
        out.push(StartupItem {
            access: id.access(),
            name: folder_display_name(&f.file).to_string(),
            command: f.path.clone(),
            source: match f.scope {
                Scope::User => StartupSource::FolderUser,
                Scope::Machine => StartupSource::FolderCommon,
            },
            enabled,
            id,
        });
    }
    for p in &raw.policies {
        let id = StartupId::Policy {
            scope: p.scope,
            name: p.name.clone(),
        };
        out.push(StartupItem {
            access: id.access(),
            name: p.name.clone(),
            command: p.command.clone(),
            source: match p.scope {
                Scope::User => StartupSource::PolicyUser,
                Scope::Machine => StartupSource::PolicyMachine,
            },
            enabled: true,
            id,
        });
    }
    for t in &raw.tasks {
        let id = StartupId::Task {
            path: t.path.clone(),
        };
        out.push(StartupItem {
            access: id.access(),
            name: task_display_name(&t.path).to_string(),
            command: t.command.clone(),
            source: StartupSource::LogonTask,
            enabled: t.enabled,
            id,
        });
    }
    for p in &raw.packaged {
        let id = StartupId::Packaged {
            family: p.family.clone(),
            task: p.task.clone(),
        };
        out.push(StartupItem {
            access: id.access(),
            name: family_display_name(&p.family).to_string(),
            command: p.task.clone(),
            source: StartupSource::Packaged,
            enabled: matches!(p.state, 2 | 4),
            id,
        });
    }
    out.sort_by_cached_key(|i| (i.name.to_lowercase(), i.id.to_key()));
    out
}

/// Whether a scheduled task is a startup task worth listing: hides
/// Microsoft's own `\Microsoft\Windows\*` tasks (Task Manager does too).
pub fn is_user_visible_task(path: &str) -> bool {
    !path
        .to_ascii_lowercase()
        .starts_with("\\microsoft\\windows\\")
}

// --- State for undo ------------------------------------------------------

/// The state of one entry as undo needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartupState {
    /// The raw `StartupApproved` value, or `None` when there is none.
    Approved(Option<Vec<u8>>),
    /// An on/off flag (tasks).
    Flag(bool),
}

impl StartupState {
    /// For the journal: `Absent`, `Bytes` or `Bool`.
    pub fn to_value(&self) -> Value {
        match self {
            StartupState::Approved(None) => Value::Absent,
            StartupState::Approved(Some(b)) => Value::Bytes(b.clone()),
            StartupState::Flag(b) => Value::Bool(*b),
        }
    }

    /// The state a journal value describes for `id`, or `None` if the
    /// value's shape does not fit the entry.
    pub fn from_value(id: &StartupId, v: &Value) -> Option<StartupState> {
        match (id, v) {
            (StartupId::Run { .. } | StartupId::Folder { .. }, Value::Absent) => {
                Some(StartupState::Approved(None))
            }
            (StartupId::Run { .. } | StartupId::Folder { .. }, Value::Bytes(b)) => {
                Some(StartupState::Approved(Some(b.clone())))
            }
            (StartupId::Task { .. }, Value::Bool(b)) => Some(StartupState::Flag(*b)),
            _ => None,
        }
    }

    /// Whether this state means "enabled".
    pub fn enabled(&self) -> bool {
        match self {
            StartupState::Approved(b) => approved_enabled(b.as_deref()),
            StartupState::Flag(b) => *b,
        }
    }
}

/// What a toggle changed, for the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupToggle {
    pub before: StartupState,
    pub after: StartupState,
}

// --- Traits --------------------------------------------------------------

/// Reads startup entries. Blocking; call off the UI thread.
pub trait StartupRead: Send + Sync {
    /// Run keys, Startup folders, policy keys and packaged-app state.
    /// Milliseconds. Missing keys are empty, not errors.
    fn list_fast(&self) -> Result<Vec<StartupItem>, Error>;
    /// Scheduled tasks with a sign-in trigger (a few hundred milliseconds).
    fn list_tasks(&self) -> Result<Vec<StartupItem>, Error>;
    /// The current state of one entry, for undo's compare-and-set.
    fn state(&self, id: &StartupId) -> Result<StartupState, Error>;
}

/// Changes startup entries. Blocking; call off the UI thread.
pub trait StartupWrite: Send + Sync {
    /// Enables or disables one entry and returns the states before and after
    /// (the prior bytes, for undo). Per-user entries are written in-process;
    /// machine entries and tasks return [`WriteError::NeedsAdmin`] until the
    /// helper is connected; packaged and policy entries are
    /// [`WriteError::Unsupported`].
    fn set_enabled(&self, id: &StartupId, enabled: bool) -> Result<StartupToggle, WriteError>;
    /// Puts an entry back into a state captured earlier (undo).
    fn restore(&self, id: &StartupId, state: &StartupState) -> Result<(), WriteError>;
}

/// The `StartupApproved` values, per hive.
pub trait ApprovedStore: Send + Sync {
    fn get(&self, key: &ApprovedKey) -> Result<Option<Vec<u8>>, Error>;
    /// Writes (`Some`) or deletes (`None`) the value. Only called for
    /// [`Scope::User`] keys; machine writes go through the helper.
    fn set(&self, key: &ApprovedKey, value: Option<&[u8]>) -> Result<(), WriteError>;
}

/// Reads whether a scheduled task is enabled.
pub trait TaskFlags: Send + Sync {
    fn enabled(&self, path: &str) -> Result<bool, Error>;
}

/// The write logic shared by the real and fake implementations.
pub struct StartupWriter {
    approved: Arc<dyn ApprovedStore>,
    tasks: Arc<dyn TaskFlags>,
    admin: Arc<dyn AdminChannel>,
    now: fn() -> u64,
}

impl StartupWriter {
    pub fn new(
        approved: Arc<dyn ApprovedStore>,
        tasks: Arc<dyn TaskFlags>,
        admin: Arc<dyn AdminChannel>,
    ) -> StartupWriter {
        StartupWriter {
            approved,
            tasks,
            admin,
            now: filetime_now,
        }
    }

    /// Replaces the clock (tests).
    pub fn with_clock(mut self, now: fn() -> u64) -> StartupWriter {
        self.now = now;
        self
    }

    fn machine_request(key: &ApprovedKey, enabled: bool, current: Option<&[u8]>) -> AdminRequest {
        AdminRequest::SetMachineStartupApproved {
            list: key.list,
            name: key.name.clone(),
            enabled,
            expected_current: approved_enabled(current),
        }
    }

    fn submit(&self, req: AdminRequest) -> Result<(), WriteError> {
        self.admin
            .submit(&req)
            .map_err(|e| WriteError::from_admin(&req, e))
    }
}

impl StartupWrite for StartupWriter {
    fn set_enabled(&self, id: &StartupId, enabled: bool) -> Result<StartupToggle, WriteError> {
        match id {
            StartupId::Run { .. } | StartupId::Folder { .. } => {
                let key = id.approved_key().expect("run and folder have a key");
                let before = self.approved.get(&key)?;
                match key.scope {
                    Scope::User => {
                        let new = if enabled {
                            encode_enabled()
                        } else {
                            encode_disabled((self.now)())
                        };
                        self.approved.set(&key, Some(&new))?;
                        Ok(StartupToggle {
                            before: StartupState::Approved(before),
                            after: StartupState::Approved(Some(new)),
                        })
                    }
                    Scope::Machine => {
                        self.submit(Self::machine_request(&key, enabled, before.as_deref()))?;
                        // The helper stamps its own time: read what it wrote.
                        let after = self.approved.get(&key)?;
                        Ok(StartupToggle {
                            before: StartupState::Approved(before),
                            after: StartupState::Approved(after),
                        })
                    }
                }
            }
            StartupId::Task { path } => {
                let before = self.tasks.enabled(path)?;
                self.submit(AdminRequest::SetTaskEnabled {
                    path: path.clone(),
                    enabled,
                })?;
                Ok(StartupToggle {
                    before: StartupState::Flag(before),
                    after: StartupState::Flag(enabled),
                })
            }
            StartupId::Policy { .. } => Err(WriteError::Unsupported(
                "This entry is enforced by a policy.".into(),
            )),
            StartupId::Packaged { .. } => Err(WriteError::Unsupported(
                "Windows has no supported way to change a Store app's startup task from \
                 another program. Use Windows Settings > Apps > Startup."
                    .into(),
            )),
        }
    }

    fn restore(&self, id: &StartupId, state: &StartupState) -> Result<(), WriteError> {
        match (id, state) {
            (StartupId::Run { .. } | StartupId::Folder { .. }, StartupState::Approved(bytes)) => {
                let key = id.approved_key().expect("run and folder have a key");
                match key.scope {
                    Scope::User => self.approved.set(&key, bytes.as_deref()),
                    // The helper cannot write exact bytes (it stamps its own
                    // time): restore the enabled flag, which is what undo
                    // means to the user.
                    //
                    // Changes the helper made are undone through its own
                    // journal; this path serves entries recorded without
                    // helper ids, against the value read now.
                    Scope::Machine => {
                        let now = self.approved.get(&key)?;
                        self.submit(Self::machine_request(
                            &key,
                            approved_enabled(bytes.as_deref()),
                            now.as_deref(),
                        ))
                    }
                }
            }
            (StartupId::Task { path }, StartupState::Flag(on)) => {
                self.submit(AdminRequest::SetTaskEnabled {
                    path: path.clone(),
                    enabled: *on,
                })
            }
            _ => Err(WriteError::Refused(
                "the saved state does not fit this entry".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
