//! The real startup reader and writer.
//!
//! Reads (registry, folders, Task Scheduler, packaged-app state) are
//! side-effect free and may run live. The only write implemented here is the
//! per-user `StartupApproved` value ([`RegistryApproved::set`]); it is
//! written for review and **never run** during development. Every other
//! write is a request for the elevated helper.

use super::reg::{ComGuard, Key, WOW64_32};
use super::{
    AdminChannel, ApprovedKey, ApprovedList, ApprovedStore, RawFolderFile, RawPackaged, RawPolicy,
    RawRun, RawStartup, RawTask, RegView, Scope, StartupId, StartupItem, StartupRead, StartupState,
    StartupToggle, StartupWrite, StartupWriter, TaskFlags, WriteError, assemble,
    is_user_visible_task,
};
use crate::Error;
use std::sync::Arc;
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TASK_ENUM_HIDDEN, TASK_TRIGGER_LOGON,
    TASK_TRIGGER_TYPE2, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{BSTR, GUID, Interface};

const CV: &str = r"Software\Microsoft\Windows\CurrentVersion";
const APP_MODEL: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

fn root(scope: Scope) -> HKEY {
    match scope {
        Scope::User => HKEY_CURRENT_USER,
        Scope::Machine => HKEY_LOCAL_MACHINE,
    }
}

fn approved_path(list: ApprovedList) -> String {
    let leaf = match list {
        ApprovedList::Run => "Run",
        ApprovedList::Run32 => "Run32",
        ApprovedList::StartupFolder => "StartupFolder",
    };
    format!(r"{CV}\Explorer\StartupApproved\{leaf}")
}

/// The `StartupApproved` values in the registry. Per-user writes only.
#[derive(Clone, Copy, Debug, Default)]
pub struct RegistryApproved;

impl ApprovedStore for RegistryApproved {
    fn get(&self, key: &ApprovedKey) -> Result<Option<Vec<u8>>, Error> {
        match Key::open(root(key.scope), &approved_path(key.list), 0) {
            Ok(k) => Ok(k.get_binary(&key.name)),
            // No key means no value: enabled.
            Err(e) if e.0 == 2 => Ok(None),
            Err(e) => Err(Error::new("read StartupApproved", format!("error {}", e.0))),
        }
    }

    fn set(&self, key: &ApprovedKey, value: Option<&[u8]>) -> Result<(), WriteError> {
        if key.scope != Scope::User {
            // Machine values are written by the helper, never here.
            return Err(WriteError::Refused(
                "machine startup entries are changed by the administrator helper".into(),
            ));
        }
        let k = Key::create_for_write(HKEY_CURRENT_USER, &approved_path(key.list))
            .map_err(|e| write_error("open StartupApproved", e.0))?;
        match value {
            Some(v) => k.set_binary(&key.name, v),
            None => k.delete_value(&key.name),
        }
        .map_err(|e| write_error("write StartupApproved", e.0))
    }
}

fn write_error(context: &'static str, code: u32) -> WriteError {
    if code == ERROR_ACCESS_DENIED.0 {
        WriteError::Refused(format!("{context}: access denied"))
    } else {
        WriteError::Failed(Error::new(context, format!("error {code}")))
    }
}

fn bstr(f: impl FnOnce(&mut BSTR) -> windows::core::Result<()>) -> String {
    let mut b = BSTR::new();
    let _ = f(&mut b);
    b.to_string()
}

/// Scheduled tasks via the Task Scheduler COM API. Read-only.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTasks;

fn connect() -> Result<ITaskService, Error> {
    // SAFETY: standard COM activation of the Task Scheduler service object.
    unsafe {
        let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| Error::win("create the Task Scheduler object", e))?;
        svc.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )
        .map_err(|e| Error::win("connect to the Task Scheduler", e))?;
        Ok(svc)
    }
}

impl TaskFlags for SystemTasks {
    fn enabled(&self, path: &str) -> Result<bool, Error> {
        let _com = ComGuard::new();
        let svc = connect()?;
        // SAFETY: COM calls on interfaces we own.
        unsafe {
            let root = svc
                .GetFolder(&BSTR::from("\\"))
                .map_err(|e| Error::win("open the task root folder", e))?;
            let t: IRegisteredTask = root
                .GetTask(&BSTR::from(path))
                .map_err(|e| Error::win("find the scheduled task", e))?;
            Ok(t.Enabled()
                .map_err(|e| Error::win("read the task state", e))?
                .as_bool())
        }
    }
}

/// The first exec action as "program arguments".
fn task_command(task: &IRegisteredTask) -> Option<String> {
    // SAFETY: COM calls on interfaces we own; out parameters are locals.
    unsafe {
        let def = task.Definition().ok()?;
        let actions = def.Actions().ok()?;
        let mut n = 0i32;
        actions.Count(&mut n).ok()?;
        for i in 1..=n {
            let Ok(action) = actions.get_Item(i) else {
                continue;
            };
            if let Ok(exec) = action.cast::<IExecAction>() {
                let program = bstr(|b| exec.Path(b));
                let args = bstr(|b| exec.Arguments(b));
                return Some(if args.is_empty() {
                    program
                } else {
                    format!("{program} {args}")
                });
            }
        }
        None
    }
}

fn has_logon_trigger(task: &IRegisteredTask) -> bool {
    // SAFETY: COM calls on interfaces we own.
    unsafe {
        let Ok(def) = task.Definition() else {
            return false;
        };
        let Ok(triggers) = def.Triggers() else {
            return false;
        };
        let mut n = 0i32;
        if triggers.Count(&mut n).is_err() {
            return false;
        }
        (1..=n).any(|i| {
            triggers.get_Item(i).is_ok_and(|t| {
                let mut ty = TASK_TRIGGER_TYPE2(0);
                t.Type(&mut ty).is_ok() && ty == TASK_TRIGGER_LOGON
            })
        })
    }
}

fn walk_tasks(folder: &ITaskFolder, out: &mut Vec<RawTask>) {
    // SAFETY: COM calls on interfaces we own; collection indices are 1-based.
    unsafe {
        if let Ok(tasks) = folder.GetTasks(TASK_ENUM_HIDDEN.0) {
            for i in 1..=tasks.Count().unwrap_or(0) {
                let Ok(t) = tasks.get_Item(&VARIANT::from(i)) else {
                    continue;
                };
                let path = t.Path().map(|b| b.to_string()).unwrap_or_default();
                if path.is_empty() || !is_user_visible_task(&path) || !has_logon_trigger(&t) {
                    continue;
                }
                out.push(RawTask {
                    enabled: t.Enabled().map(|b| b.as_bool()).unwrap_or(false),
                    command: task_command(&t).unwrap_or_default(),
                    path,
                });
            }
        }
        if let Ok(subs) = folder.GetFolders(0) {
            for i in 1..=subs.Count().unwrap_or(0) {
                let Ok(f) = subs.get_Item(&VARIANT::from(i)) else {
                    continue;
                };
                // Microsoft's own tasks are hidden by default: skip the tree.
                let p = f.Path().map(|b| b.to_string()).unwrap_or_default();
                if p.eq_ignore_ascii_case("\\Microsoft") {
                    continue;
                }
                walk_tasks(&f, out);
            }
        }
    }
}

fn logon_tasks() -> Result<Vec<RawTask>, Error> {
    let _com = ComGuard::new();
    let svc = connect()?;
    // SAFETY: COM calls on interfaces we own.
    let root = unsafe {
        svc.GetFolder(&BSTR::from("\\"))
            .map_err(|e| Error::win("open the task root folder", e))?
    };
    let mut out = Vec::new();
    walk_tasks(&root, &mut out);
    Ok(out)
}

fn known_folder(id: &GUID) -> Option<std::path::PathBuf> {
    // SAFETY: the returned string is copied and freed with `CoTaskMemFree`.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(Into::into)
    }
}

fn read_run(scope: Scope, view: RegView, out: &mut Vec<RawRun>) {
    let wow = if view == RegView::Wow32 { WOW64_32 } else { 0 };
    if let Ok(k) = Key::open(root(scope), &format!(r"{CV}\Run"), wow) {
        for (name, ty, data) in k.values() {
            if let Some(command) = value_text(ty, &data) {
                out.push(RawRun {
                    scope,
                    view,
                    name,
                    command,
                });
            }
        }
    }
}

/// A `REG_SZ`/`REG_EXPAND_SZ` payload as text; other types are not commands.
fn value_text(ty: u32, data: &[u8]) -> Option<String> {
    use windows::Win32::System::Registry::{REG_EXPAND_SZ, REG_SZ};
    if ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0 {
        return None;
    }
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(super::reg::from_wide(&units))
}

fn read_folder(scope: Scope, out: &mut Vec<RawFolderFile>) {
    let id = match scope {
        Scope::User => FOLDERID_Startup,
        Scope::Machine => FOLDERID_CommonStartup,
    };
    let Some(dir) = known_folder(&id) else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let file = e.file_name().to_string_lossy().into_owned();
        if !ft.is_file() || file.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        out.push(RawFolderFile {
            scope,
            file,
            path: e.path().to_string_lossy().into_owned(),
        });
    }
}

fn read_policy(scope: Scope, out: &mut Vec<RawPolicy>) {
    if let Ok(k) = Key::open(root(scope), &format!(r"{CV}\Policies\Explorer\Run"), 0) {
        for (name, ty, data) in k.values() {
            if let Some(command) = value_text(ty, &data) {
                out.push(RawPolicy {
                    scope,
                    name,
                    command,
                });
            }
        }
    }
}

fn read_approved(raw: &mut RawStartup) {
    for scope in [Scope::User, Scope::Machine] {
        for list in [
            ApprovedList::Run,
            ApprovedList::Run32,
            ApprovedList::StartupFolder,
        ] {
            if let Ok(k) = Key::open(root(scope), &approved_path(list), 0) {
                for (name, ty, data) in k.values() {
                    if ty == windows::Win32::System::Registry::REG_BINARY.0 {
                        raw.approved.insert(ApprovedKey { scope, list, name }, data);
                    }
                }
            }
        }
    }
}

fn read_packaged(out: &mut Vec<RawPackaged>) {
    let Ok(base) = Key::open(HKEY_CURRENT_USER, APP_MODEL, 0) else {
        return;
    };
    for family in base.subkeys() {
        let Ok(fk) = Key::open(HKEY_CURRENT_USER, &format!(r"{APP_MODEL}\{family}"), 0) else {
            continue;
        };
        for task in fk.subkeys() {
            let path = format!(r"{APP_MODEL}\{family}\{task}");
            if let Some(state) = Key::open(HKEY_CURRENT_USER, &path, 0)
                .ok()
                .and_then(|k| k.get_dword("State"))
            {
                out.push(RawPackaged {
                    family: family.clone(),
                    task,
                    state,
                });
            }
        }
    }
}

/// The real startup reader and writer. Cheap to share behind an `Arc`.
pub struct SystemStartup {
    writer: StartupWriter,
}

impl SystemStartup {
    /// With `admin` as the channel to the elevated helper. Pass
    /// [`super::NoAdmin`] until the helper exists.
    pub fn new(admin: Arc<dyn AdminChannel>) -> SystemStartup {
        SystemStartup {
            writer: StartupWriter::new(Arc::new(RegistryApproved), Arc::new(SystemTasks), admin),
        }
    }
}

impl StartupRead for SystemStartup {
    fn list_fast(&self) -> Result<Vec<StartupItem>, Error> {
        let mut raw = RawStartup::default();
        read_run(Scope::User, RegView::Native, &mut raw.runs);
        read_run(Scope::Machine, RegView::Native, &mut raw.runs);
        read_run(Scope::Machine, RegView::Wow32, &mut raw.runs);
        read_folder(Scope::User, &mut raw.folders);
        read_folder(Scope::Machine, &mut raw.folders);
        read_policy(Scope::User, &mut raw.policies);
        read_policy(Scope::Machine, &mut raw.policies);
        read_approved(&mut raw);
        read_packaged(&mut raw.packaged);
        Ok(assemble(&raw))
    }

    fn list_tasks(&self) -> Result<Vec<StartupItem>, Error> {
        let raw = RawStartup {
            tasks: logon_tasks()?,
            ..RawStartup::default()
        };
        Ok(assemble(&raw))
    }

    fn state(&self, id: &StartupId) -> Result<StartupState, Error> {
        match id {
            StartupId::Run { .. } | StartupId::Folder { .. } => {
                let key = id.approved_key().expect("run and folder have a key");
                Ok(StartupState::Approved(RegistryApproved.get(&key)?))
            }
            StartupId::Task { path } => Ok(StartupState::Flag(SystemTasks.enabled(path)?)),
            _ => Err(Error::new("read startup state", "entry has no state")),
        }
    }
}

impl StartupWrite for SystemStartup {
    fn set_enabled(&self, id: &StartupId, enabled: bool) -> Result<StartupToggle, WriteError> {
        self.writer.set_enabled(id, enabled)
    }

    fn restore(&self, id: &StartupId, state: &StartupState) -> Result<(), WriteError> {
        self.writer.restore(id, state)
    }
}

impl std::fmt::Debug for SystemStartup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SystemStartup")
    }
}
