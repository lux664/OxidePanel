//! In-memory startup state for tests and the gallery.

use super::{
    AdminChannel, AdminError, AdminRequest, ApprovedKey, ApprovedStore, RawFolderFile, RawPackaged,
    RawPolicy, RawRun, RawStartup, RawTask, RegView, Scope, StartupId, StartupItem, StartupRead,
    StartupState, StartupToggle, StartupWrite, StartupWriter, TaskFlags, WriteError,
    approved_enabled, assemble, encode_disabled, encode_enabled,
};
use crate::Error;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// `StartupApproved` values in memory.
#[derive(Debug, Default)]
pub struct MemoryApproved {
    map: Mutex<HashMap<ApprovedKey, Vec<u8>>>,
}

impl MemoryApproved {
    pub fn new() -> MemoryApproved {
        MemoryApproved::default()
    }

    /// All values.
    pub fn snapshot(&self) -> HashMap<ApprovedKey, Vec<u8>> {
        self.map.lock().unwrap().clone()
    }

    /// Puts a value in place, bypassing the writer (test setup).
    pub fn seed(&self, key: ApprovedKey, value: Vec<u8>) {
        self.map.lock().unwrap().insert(key, value);
    }
}

impl ApprovedStore for MemoryApproved {
    fn get(&self, key: &ApprovedKey) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.map.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &ApprovedKey, value: Option<&[u8]>) -> Result<(), WriteError> {
        let mut m = self.map.lock().unwrap();
        match value {
            Some(v) => {
                m.insert(key.clone(), v.to_vec());
            }
            None => {
                m.remove(key);
            }
        }
        Ok(())
    }
}

/// Task enabled flags in memory.
#[derive(Debug, Default)]
pub struct MemoryTasks {
    map: Mutex<HashMap<String, bool>>,
}

impl MemoryTasks {
    pub fn new() -> MemoryTasks {
        MemoryTasks::default()
    }

    pub fn set(&self, path: &str, enabled: bool) {
        self.map.lock().unwrap().insert(path.to_string(), enabled);
    }
}

impl TaskFlags for MemoryTasks {
    fn enabled(&self, path: &str) -> Result<bool, Error> {
        self.map
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .ok_or_else(|| Error::new("read task", format!("no task {path}")))
    }
}

/// A pretend elevated helper: applies requests to the fake state.
struct FakeHelper {
    approved: Arc<MemoryApproved>,
    tasks: Arc<MemoryTasks>,
    connected: AtomicBool,
    log: Mutex<Vec<AdminRequest>>,
}

/// The time the pretend helper stamps on a disabled entry.
const FAKE_HELPER_FILETIME: u64 = 0x01DC_0000_0000_0000;

impl AdminChannel for FakeHelper {
    fn submit(&self, request: &AdminRequest) -> Result<(), AdminError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(AdminError::NotAvailable);
        }
        self.log.lock().unwrap().push(request.clone());
        match request {
            AdminRequest::SetMachineStartupApproved {
                list,
                name,
                enabled,
                expected_current,
            } => {
                let key = ApprovedKey {
                    scope: Scope::Machine,
                    list: *list,
                    name: name.clone(),
                };
                // Like the helper: refuse when the entry moved since the read.
                let now = approved_enabled(self.approved.get(&key).ok().flatten().as_deref());
                if now != *expected_current {
                    return Err(AdminError::Refused(format!(
                        "{name} changed since it was read"
                    )));
                }
                let value = if *enabled {
                    encode_enabled()
                } else {
                    encode_disabled(FAKE_HELPER_FILETIME)
                };
                self.approved.seed(key, value);
                Ok(())
            }
            AdminRequest::SetTaskEnabled { path, enabled } => {
                if self.tasks.enabled(path).is_err() {
                    return Err(AdminError::Refused(format!("no such task {path}")));
                }
                self.tasks.set(path, *enabled);
                Ok(())
            }
            other => Err(AdminError::Refused(format!(
                "not a startup request: {}",
                other.describe()
            ))),
        }
    }
}

/// A fake that lists seeded entries and records writes. Cloning shares state.
#[derive(Clone)]
pub struct FakeStartup {
    raw: Arc<Mutex<RawStartup>>,
    task_commands: Arc<Mutex<Vec<(String, String)>>>,
    approved: Arc<MemoryApproved>,
    tasks: Arc<MemoryTasks>,
    helper: Arc<FakeHelper>,
    writer: Arc<StartupWriter>,
    fail_reads: Arc<AtomicBool>,
}

impl FakeStartup {
    /// An empty fake whose pretend helper is **not** connected.
    pub fn new() -> FakeStartup {
        let approved = Arc::new(MemoryApproved::new());
        let tasks = Arc::new(MemoryTasks::new());
        let helper = Arc::new(FakeHelper {
            approved: approved.clone(),
            tasks: tasks.clone(),
            connected: AtomicBool::new(false),
            log: Mutex::new(Vec::new()),
        });
        let writer = Arc::new(
            StartupWriter::new(approved.clone(), tasks.clone(), helper.clone())
                .with_clock(|| 0x01DB_0000_0000_0000),
        );
        FakeStartup {
            raw: Arc::new(Mutex::new(RawStartup::default())),
            task_commands: Arc::new(Mutex::new(Vec::new())),
            approved,
            tasks,
            helper,
            writer,
            fail_reads: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A small realistic set: two user entries (one already disabled), a
    /// machine entry, a folder shortcut, a policy entry, a sign-in task and
    /// a packaged task. Names are invented.
    pub fn with_fixture() -> FakeStartup {
        let f = FakeStartup::new();
        f.add_run(
            Scope::User,
            RegView::Native,
            "Contoso Sync",
            r#""C:\Program Files\Contoso\sync.exe" --background"#,
        );
        f.add_run(
            Scope::User,
            RegView::Native,
            "Fabrikam Updater",
            r#"C:\Fabrikam\update.exe /silent"#,
        );
        f.add_run(
            Scope::Machine,
            RegView::Native,
            "Northwind Agent",
            r#""C:\Program Files\Northwind\agent.exe""#,
        );
        f.add_run(
            Scope::Machine,
            RegView::Wow32,
            "Tailspin Helper",
            r#"C:\Tailspin\helper32.exe"#,
        );
        f.add_folder(
            Scope::User,
            "Litware Notes.lnk",
            r#"C:\Users\someone\Start\Litware Notes.lnk"#,
        );
        f.add_policy(Scope::Machine, "Corp Policy Tool", r#"C:\Corp\policy.exe"#);
        f.add_task(
            r"\Adventure Works\Backup",
            true,
            r#"C:\Adventure\backup.exe --nightly"#,
        );
        f.add_packaged("Wingtip.Player_8wekyb3d8bbwe", "PlayerStartup", 2);
        f.set_approved(
            &StartupId::Run {
                scope: Scope::User,
                view: RegView::Native,
                name: "Fabrikam Updater".into(),
            },
            Some(encode_disabled(0x01DA_0000_0000_0000)),
        );
        f
    }

    pub fn add_run(&self, scope: Scope, view: RegView, name: &str, command: &str) {
        self.raw.lock().unwrap().runs.push(RawRun {
            scope,
            view,
            name: name.into(),
            command: command.into(),
        });
    }

    pub fn add_folder(&self, scope: Scope, file: &str, path: &str) {
        self.raw.lock().unwrap().folders.push(RawFolderFile {
            scope,
            file: file.into(),
            path: path.into(),
        });
    }

    pub fn add_policy(&self, scope: Scope, name: &str, command: &str) {
        self.raw.lock().unwrap().policies.push(RawPolicy {
            scope,
            name: name.into(),
            command: command.into(),
        });
    }

    pub fn add_task(&self, path: &str, enabled: bool, command: &str) {
        self.tasks.set(path, enabled);
        self.task_commands
            .lock()
            .unwrap()
            .push((path.into(), command.into()));
    }

    pub fn add_packaged(&self, family: &str, task: &str, state: u32) {
        self.raw.lock().unwrap().packaged.push(RawPackaged {
            family: family.into(),
            task: task.into(),
            state,
        });
    }

    /// Sets (`Some`) or clears (`None`) the `StartupApproved` value of an
    /// entry, bypassing the writer.
    pub fn set_approved(&self, id: &StartupId, value: Option<Vec<u8>>) {
        let key = id
            .approved_key()
            .expect("entry has a StartupApproved value");
        match value {
            Some(v) => self.approved.seed(key, v),
            None => {
                let _ = self.approved.set(&key, None);
            }
        }
    }

    /// The `StartupApproved` value of an entry.
    pub fn approved_value(&self, id: &StartupId) -> Option<Vec<u8>> {
        id.approved_key()
            .and_then(|k| self.approved.get(&k).ok().flatten())
    }

    /// Whether a task is enabled.
    pub fn task_enabled(&self, path: &str) -> Option<bool> {
        self.tasks.enabled(path).ok()
    }

    /// Connects or disconnects the pretend elevated helper.
    pub fn set_admin_connected(&self, connected: bool) {
        self.helper.connected.store(connected, Ordering::SeqCst);
    }

    /// Requests the pretend helper accepted, in order.
    pub fn admin_requests(&self) -> Vec<AdminRequest> {
        self.helper.log.lock().unwrap().clone()
    }

    /// Makes both read calls fail.
    pub fn set_fail_reads(&self, fail: bool) {
        self.fail_reads.store(fail, Ordering::SeqCst);
    }

    fn check_reads(&self) -> Result<(), Error> {
        if self.fail_reads.load(Ordering::SeqCst) {
            Err(Error::new("read startup entries", "injected failure"))
        } else {
            Ok(())
        }
    }
}

impl Default for FakeStartup {
    fn default() -> Self {
        FakeStartup::new()
    }
}

impl StartupRead for FakeStartup {
    fn list_fast(&self) -> Result<Vec<StartupItem>, Error> {
        self.check_reads()?;
        let mut raw = self.raw.lock().unwrap().clone();
        raw.approved = self.approved.snapshot();
        Ok(assemble(&raw))
    }

    fn list_tasks(&self) -> Result<Vec<StartupItem>, Error> {
        self.check_reads()?;
        let tasks = self
            .task_commands
            .lock()
            .unwrap()
            .iter()
            .map(|(path, command)| RawTask {
                path: path.clone(),
                enabled: self.tasks.enabled(path).unwrap_or(false),
                command: command.clone(),
            })
            .collect();
        Ok(assemble(&RawStartup {
            tasks,
            ..RawStartup::default()
        }))
    }

    fn state(&self, id: &StartupId) -> Result<StartupState, Error> {
        match id {
            StartupId::Run { .. } | StartupId::Folder { .. } => Ok(StartupState::Approved(
                self.approved.get(&id.approved_key().expect("has key"))?,
            )),
            StartupId::Task { path } => Ok(StartupState::Flag(self.tasks.enabled(path)?)),
            _ => Err(Error::new("read startup state", "entry has no state")),
        }
    }
}

impl StartupWrite for FakeStartup {
    fn set_enabled(&self, id: &StartupId, enabled: bool) -> Result<StartupToggle, WriteError> {
        self.writer.set_enabled(id, enabled)
    }

    fn restore(&self, id: &StartupId, state: &StartupState) -> Result<(), WriteError> {
        self.writer.restore(id, state)
    }
}
