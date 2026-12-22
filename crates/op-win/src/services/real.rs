//! The real service reader and writer over the service control manager.
//!
//! Reads open handles with `SERVICE_QUERY_CONFIG` / enumerate rights only
//! and may run live. [`SystemServices::start`] and [`SystemServices::stop`]
//! are written for review and **never run** during development;
//! configuration changes are always requests for the elevated helper.

use super::{
    ServiceConfig, ServiceInfo, ServiceRead, ServiceState, ServiceWrite, StartMode,
    parse_dependencies, validate_for_change, validate_name,
};
use crate::Error;
use crate::startup::reg::wide;
use crate::startup::{AdminChannel, AdminRequest, WriteError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_MORE_DATA,
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_DISABLED,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_STATUSW,
    ENUM_SERVICE_TYPE, EnumDependentServicesW, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
    QUERY_SERVICE_CONFIGW, QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatusEx,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_STOP, SERVICE_ACTIVE, SERVICE_CONFIG,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_TRIGGER_INFO, SERVICE_CONTROL_STOP, SERVICE_ENUMERATE_DEPENDENTS,
    SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STATE_ALL, SERVICE_STATUS,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

/// `SERVICE_WIN32 | SERVICE_USER_SERVICE | SERVICE_USERSERVICE_INSTANCE`.
const TYPES: ENUM_SERVICE_TYPE = ENUM_SERVICE_TYPE(0x30 | 0x40 | 0x80);
/// A per-user service instance (hidden: the template carries the settings).
const USERSERVICE_INSTANCE: u32 = 0x80;

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed once.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open_scm(access: u32) -> Result<Sc, Error> {
    // SAFETY: null machine and database names mean the local active database.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
        .map(Sc)
        .map_err(|e| Error::win("open the service control manager", e))
}

fn open_service(scm: &Sc, name: &str, access: u32) -> Result<Sc, windows::core::Error> {
    let n = wide(name);
    // SAFETY: `n` is a valid NUL-terminated string.
    unsafe { OpenServiceW(scm.0, PCWSTR(n.as_ptr()), access) }.map(Sc)
}

fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: the pointer comes from the SCM and is NUL-terminated.
        unsafe { p.to_string().unwrap_or_default() }
    }
}

fn query_config2(h: &Sc, level: SERVICE_CONFIG) -> Option<Vec<u8>> {
    let mut need = 0u32;
    // SAFETY: first call only asks for the required size.
    let _ = unsafe { QueryServiceConfig2W(h.0, level, None, &mut need) };
    if need == 0 {
        return None;
    }
    let mut buf = vec![0u8; need as usize];
    // SAFETY: `buf` is `need` bytes.
    unsafe { QueryServiceConfig2W(h.0, level, Some(&mut buf), &mut need) }.ok()?;
    Some(buf)
}

/// Reads one service's configuration with query rights only.
fn read_config(scm: &Sc, name: &str) -> Option<ServiceConfig> {
    let h = open_service(scm, name, SERVICE_QUERY_CONFIG).ok()?;
    let mut cfg = ServiceConfig {
        name: name.to_string(),
        start: None,
        description: String::new(),
        dependencies: Vec::new(),
        account: String::new(),
        trigger_start: false,
    };
    let mut start_type = None;
    let mut need = 0u32;
    // SAFETY: first call only asks for the required size.
    let _ = unsafe { QueryServiceConfigW(h.0, None, 0, &mut need) };
    if need > 0 {
        // 8-byte aligned storage for the struct and the strings behind it.
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let p = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        // SAFETY: `buf` holds at least `need` bytes and is aligned for the struct.
        if unsafe { QueryServiceConfigW(h.0, Some(p), need, &mut need) }.is_ok() {
            // SAFETY: the call succeeded, so `p` points at an initialised
            // struct whose strings live in the same buffer.
            unsafe {
                start_type = Some((*p).dwStartType.0);
                cfg.account = pwstr_to_string(PWSTR((*p).lpServiceStartName.0));
                let mut d = (*p).lpDependencies.0;
                let mut deps = Vec::new();
                if !d.is_null() {
                    while *d != 0 {
                        let mut len = 0;
                        while *d.add(len) != 0 {
                            len += 1;
                        }
                        deps.push(String::from_utf16_lossy(std::slice::from_raw_parts(d, len)));
                        d = d.add(len + 1);
                    }
                }
                cfg.dependencies = parse_dependencies(&deps);
            }
        }
    }
    let delayed = query_config2(&h, SERVICE_CONFIG_DELAYED_AUTO_START_INFO)
        .and_then(|b| {
            b.get(..4)
                .map(|x| i32::from_le_bytes([x[0], x[1], x[2], x[3]]) != 0)
        })
        .unwrap_or(false);
    cfg.start = start_type.and_then(|t| StartMode::from_raw(t, delayed));
    if let Some(b) = query_config2(&h, SERVICE_CONFIG_DESCRIPTION) {
        // The struct is one pointer into the same buffer, which is alive.
        if let Some(raw) = b.get(..std::mem::size_of::<usize>()) {
            let addr =
                usize::from_le_bytes(raw.try_into().unwrap_or([0; std::mem::size_of::<usize>()]));
            // SAFETY: the address was written by the SCM and points at a
            // NUL-terminated string inside `b`.
            cfg.description = pwstr_to_string(PWSTR(addr as *mut u16));
        }
    }
    if let Some(b) = query_config2(&h, SERVICE_CONFIG_TRIGGER_INFO) {
        // `cTriggers` is the first field.
        cfg.trigger_start = b
            .get(..4)
            .is_some_and(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) > 0);
    }
    Some(cfg)
}

fn status_of(h: &Sc) -> Result<ServiceState, windows::core::Error> {
    let mut buf = vec![0u64; std::mem::size_of::<SERVICE_STATUS_PROCESS>().div_ceil(8)];
    let mut need = 0u32;
    // SAFETY: the byte view covers exactly the u64 buffer.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
    // SAFETY: `bytes` is large enough for SERVICE_STATUS_PROCESS.
    unsafe { QueryServiceStatusEx(h.0, SC_STATUS_PROCESS_INFO, Some(bytes), &mut need) }?;
    // SAFETY: the call filled the buffer with a SERVICE_STATUS_PROCESS.
    let p = unsafe { &*(buf.as_ptr() as *const SERVICE_STATUS_PROCESS) };
    Ok(ServiceState::from_raw(p.dwCurrentState.0))
}

fn wait_for(h: &Sc, want: ServiceState, limit: Duration) -> ServiceState {
    let started = Instant::now();
    loop {
        let s = status_of(h).unwrap_or(ServiceState::Stopped);
        if s == want || started.elapsed() > limit {
            return s;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Names of running services that depend on `name`.
fn running_dependents(h: &Sc) -> Vec<String> {
    let mut need = 0u32;
    let mut count = 0u32;
    // SAFETY: first call only asks for the required size.
    let r = unsafe { EnumDependentServicesW(h.0, SERVICE_ACTIVE, None, 0, &mut need, &mut count) };
    match r {
        Ok(()) => Vec::new(),
        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {
            let mut buf = vec![0u64; (need as usize).div_ceil(8)];
            let p = buf.as_mut_ptr() as *mut ENUM_SERVICE_STATUSW;
            // SAFETY: `buf` is at least `need` bytes and aligned.
            if unsafe {
                EnumDependentServicesW(h.0, SERVICE_ACTIVE, Some(p), need, &mut need, &mut count)
            }
            .is_err()
            {
                return Vec::new();
            }
            // SAFETY: the call wrote `count` entries at `p`.
            let items = unsafe { std::slice::from_raw_parts(p, count as usize) };
            items
                .iter()
                .map(|s| pwstr_to_string(PWSTR(s.lpDisplayName.0)))
                .collect()
        }
        Err(_) => Vec::new(),
    }
}

fn map_open_error(name: &str, e: windows::core::Error) -> WriteError {
    if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() {
        WriteError::NotFound(format!("There is no service named {name}."))
    } else {
        WriteError::Failed(Error::win("open the service", e))
    }
}

/// The real service reader and writer.
pub struct SystemServices {
    admin: Arc<dyn AdminChannel>,
}

impl SystemServices {
    /// With `admin` as the channel to the elevated helper. Pass
    /// [`crate::startup::NoAdmin`] until the helper exists.
    pub fn new(admin: Arc<dyn AdminChannel>) -> SystemServices {
        SystemServices { admin }
    }

    fn submit(&self, req: AdminRequest) -> Result<(), WriteError> {
        self.admin
            .submit(&req)
            .map_err(|e| WriteError::from_admin(&req, e))
    }
}

impl std::fmt::Debug for SystemServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SystemServices")
    }
}

impl ServiceRead for SystemServices {
    fn list(&self) -> Result<Vec<ServiceInfo>, Error> {
        let scm = open_scm(SC_MANAGER_ENUMERATE_SERVICE)?;
        let mut needed = 0u32;
        let mut returned = 0u32;
        let mut resume = 0u32;
        // SAFETY: first call only asks for the required size.
        let _ = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                TYPES,
                SERVICE_STATE_ALL,
                None,
                &mut needed,
                &mut returned,
                Some(&mut resume),
                PCWSTR::null(),
            )
        };
        // The list can grow between the two calls: leave headroom and retry.
        for _ in 0..3 {
            let mut buf = vec![0u64; (needed as usize + 8192).div_ceil(8)];
            resume = 0;
            // SAFETY: the byte view covers exactly the aligned u64 buffer.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8)
            };
            // SAFETY: `bytes` is a valid writable buffer.
            let r = unsafe {
                EnumServicesStatusExW(
                    scm.0,
                    SC_ENUM_PROCESS_INFO,
                    TYPES,
                    SERVICE_STATE_ALL,
                    Some(bytes),
                    &mut needed,
                    &mut returned,
                    Some(&mut resume),
                    PCWSTR::null(),
                )
            };
            match r {
                Ok(()) => {
                    // SAFETY: the call wrote `returned` entries at the start.
                    let items = unsafe {
                        std::slice::from_raw_parts(
                            buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
                            returned as usize,
                        )
                    };
                    return Ok(items
                        .iter()
                        .filter(|s| {
                            s.ServiceStatusProcess.dwServiceType.0 & USERSERVICE_INSTANCE == 0
                        })
                        .map(|s| {
                            let st = &s.ServiceStatusProcess;
                            ServiceInfo::basic(
                                pwstr_to_string(PWSTR(s.lpServiceName.0)),
                                pwstr_to_string(PWSTR(s.lpDisplayName.0)),
                                ServiceState::from_raw(st.dwCurrentState.0),
                                st.dwControlsAccepted & SERVICE_ACCEPT_STOP != 0,
                            )
                        })
                        .collect());
                }
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => continue,
                Err(e) => return Err(Error::win("list services", e)),
            }
        }
        Err(Error::new("list services", "the list kept changing"))
    }

    fn config(&self) -> Result<Vec<ServiceConfig>, Error> {
        let names: Vec<String> = self.list()?.into_iter().map(|s| s.name).collect();
        let scm = open_scm(SC_MANAGER_ENUMERATE_SERVICE)?;
        Ok(names.iter().filter_map(|n| read_config(&scm, n)).collect())
    }

    fn state(&self, name: &str) -> Result<ServiceState, Error> {
        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let h = open_service(&scm, name, SERVICE_QUERY_STATUS)
            .map_err(|e| Error::win("open the service", e))?;
        status_of(&h).map_err(|e| Error::win("read the service state", e))
    }

    fn start_mode(&self, name: &str) -> Result<Option<StartMode>, Error> {
        let scm = open_scm(SC_MANAGER_CONNECT)?;
        Ok(read_config(&scm, name).and_then(|c| c.start))
    }
}

impl ServiceWrite for SystemServices {
    fn start(&self, name: &str) -> Result<ServiceState, WriteError> {
        validate_name(name)?;
        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let h = match open_service(&scm, name, SERVICE_START | SERVICE_QUERY_STATUS) {
            Ok(h) => h,
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                // The helper refuses if the state moved since this read.
                let state = self.state(name)?;
                if state.is_active() {
                    return Ok(state);
                }
                self.submit(AdminRequest::StartService {
                    name: name.into(),
                    expected_state: state,
                })?;
                return self.state(name).map_err(WriteError::from);
            }
            Err(e) => return Err(map_open_error(name, e)),
        };
        // SAFETY: valid handle with SERVICE_START; no arguments.
        match unsafe { StartServiceW(h.0, None) } {
            Ok(()) => Ok(wait_for(&h, ServiceState::Running, Duration::from_secs(10))),
            Err(e) if e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {
                Ok(ServiceState::Running)
            }
            Err(e) if e.code() == ERROR_SERVICE_DISABLED.to_hresult() => Err(WriteError::Refused(
                "The service is disabled. Set its start type to Manual or Automatic first.".into(),
            )),
            Err(e) => Err(WriteError::Failed(Error::win("start the service", e))),
        }
    }

    fn stop(&self, name: &str) -> Result<ServiceState, WriteError> {
        validate_for_change(name)?;
        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let rights = SERVICE_STOP | SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS;
        let h = match open_service(&scm, name, rights) {
            Ok(h) => h,
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                let state = self.state(name)?;
                if !state.is_active() {
                    return Ok(state);
                }
                self.submit(AdminRequest::StopService {
                    name: name.into(),
                    expected_state: state,
                })?;
                return self.state(name).map_err(WriteError::from);
            }
            Err(e) => return Err(map_open_error(name, e)),
        };
        let dependents = running_dependents(&h);
        if !dependents.is_empty() {
            return Err(WriteError::Refused(format!(
                "Running services depend on it: {}. Stop them first.",
                dependents.join(", ")
            )));
        }
        let mut status = SERVICE_STATUS::default();
        // SAFETY: valid handle with SERVICE_STOP; `status` is a valid out value.
        match unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut status) } {
            Ok(()) => Ok(wait_for(&h, ServiceState::Stopped, Duration::from_secs(15))),
            Err(e) if e.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => {
                Ok(ServiceState::Stopped)
            }
            Err(e) if e.code() == ERROR_DEPENDENT_SERVICES_RUNNING.to_hresult() => Err(
                WriteError::Refused("Running services depend on it. Stop them first.".into()),
            ),
            Err(e) if e.code() == ERROR_SERVICE_CANNOT_ACCEPT_CTRL.to_hresult() => Err(
                WriteError::Refused("The service cannot be stopped right now.".into()),
            ),
            Err(e) => Err(WriteError::Failed(Error::win("stop the service", e))),
        }
    }

    fn set_start(&self, name: &str, mode: StartMode) -> Result<StartMode, WriteError> {
        validate_for_change(name)?;
        let previous = self.start_mode(name)?.ok_or_else(|| {
            WriteError::Refused(format!("The start type of {name} cannot be read."))
        })?;
        if previous == mode {
            return Ok(previous);
        }
        // No unelevated token may change configuration: always the helper.
        self.submit(AdminRequest::SetServiceStart {
            name: name.into(),
            start: mode,
            expected_current: previous,
        })?;
        Ok(previous)
    }
}
