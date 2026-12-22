//! The real service backend over the SCM. Never creates or deletes
//! services, never changes a binary path, account or failure actions:
//! only the start type and start/stop.

use std::ffi::c_void;

use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    ENUM_SERVICE_STATUSW, ENUM_SERVICE_TYPE, EnumDependentServicesW, OpenSCManagerW, OpenServiceW,
    QUERY_SERVICE_CONFIGW, QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatusEx,
    SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_ACTIVE, SERVICE_AUTO_START,
    SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_LAUNCH_PROTECTED,
    SERVICE_CONTROL_STOP, SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DEMAND_START, SERVICE_DISABLED,
    SERVICE_ENUMERATE_DEPENDENTS, SERVICE_ERROR, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_START_TYPE, SERVICE_STATUS,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, StartServiceW,
};
use windows::core::PCWSTR;

use super::reg::{View, read_string};
use crate::backend::{BResult, BackendError, ServiceBackend, ServiceInfo, ServiceKind};
use op_proto::win::wide;
use op_proto::{ServiceName, ServiceState, StartType};

/// `ERROR_SERVICE_DOES_NOT_EXIST`.
const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;

pub struct RealServices;

pub(crate) struct Sc(pub(crate) SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: we own the SCM or service handle.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn scm() -> BResult<Sc> {
    // SAFETY: local SCM, connect right only.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map(Sc)
        .map_err(|e| super::os_err(&e))
}

/// Opens a service; `Ok(None)` if it does not exist. The name was
/// validated (`[A-Za-z0-9_.-]`, <= 256) before it reaches here.
pub(crate) fn open(name: &ServiceName, access: u32) -> BResult<Option<Sc>> {
    let m = scm()?;
    let w = wide(&name.0);
    // SAFETY: valid SCM handle and NUL-terminated name.
    match unsafe { OpenServiceW(m.0, PCWSTR(w.as_ptr()), access) } {
        Ok(h) => Ok(Some(Sc(h))),
        Err(e) if op_proto::win::win32_code(&e) == ERROR_SERVICE_DOES_NOT_EXIST => Ok(None),
        Err(e) => Err(super::os_err(&e)),
    }
}

pub(crate) fn status(h: &Sc) -> BResult<SERVICE_STATUS_PROCESS> {
    let mut buf = vec![0u8; std::mem::size_of::<SERVICE_STATUS_PROCESS>()];
    let mut needed = 0;
    // SAFETY: the buffer is exactly one SERVICE_STATUS_PROCESS.
    unsafe { QueryServiceStatusEx(h.0, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut needed) }
        .map_err(|e| super::os_err(&e))?;
    // SAFETY: filled by the call above; read unaligned from a byte buffer.
    Ok(unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const SERVICE_STATUS_PROCESS) })
}

fn map_state(s: u32) -> ServiceState {
    match s {
        1 => ServiceState::Stopped,
        2 => ServiceState::StartPending,
        3 => ServiceState::StopPending,
        4 => ServiceState::Running,
        5 => ServiceState::ContinuePending,
        6 => ServiceState::PausePending,
        _ => ServiceState::Paused,
    }
}

fn map_kind(t: u32) -> ServiceKind {
    const DRIVER: u32 = 0x1 | 0x2 | 0x8; // kernel, file system, recognizer
    const OWN: u32 = 0x10;
    const SHARE: u32 = 0x20;
    const USER_SERVICE: u32 = 0x40;
    const TEMPLATE: u32 = 0x80;
    if t & DRIVER != 0 {
        ServiceKind::Driver
    } else if t & (USER_SERVICE | TEMPLATE) != 0 {
        ServiceKind::Other
    } else if t & OWN != 0 {
        ServiceKind::OwnProcess
    } else if t & SHARE != 0 {
        ServiceKind::ShareProcess
    } else {
        ServiceKind::Other
    }
}

/// `QueryServiceConfig2W` into an 8-byte-aligned buffer.
fn config2(h: &Sc, level: windows::Win32::System::Services::SERVICE_CONFIG) -> BResult<Vec<u64>> {
    let mut needed = 0u32;
    // SAFETY: size query, then a read into a buffer of that size.
    unsafe {
        let _ = QueryServiceConfig2W(h.0, level, None, &mut needed);
        let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        let bytes = std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
        QueryServiceConfig2W(h.0, level, Some(bytes), &mut needed)
            .map_err(|e| super::os_err(&e))?;
        Ok(buf)
    }
}

impl ServiceBackend for RealServices {
    fn query(&self, name: &ServiceName) -> BResult<Option<ServiceInfo>> {
        let Some(h) = open(
            name,
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS,
        )?
        else {
            return Ok(None);
        };

        // Configuration.
        let mut needed = 0u32;
        // SAFETY: size query, then a read into an aligned buffer of that size.
        let (kind, start_raw, image_path) = unsafe {
            let _ = QueryServiceConfigW(h.0, None, 0, &mut needed);
            let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
            QueryServiceConfigW(
                h.0,
                Some(buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW),
                (buf.len() * 8) as u32,
                &mut needed,
            )
            .map_err(|e| super::os_err(&e))?;
            let c = &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW);
            (
                map_kind(c.dwServiceType.0),
                c.dwStartType.0,
                c.lpBinaryPathName.to_string().unwrap_or_default(),
            )
        };
        let delayed = {
            let buf = config2(&h, SERVICE_CONFIG_DELAYED_AUTO_START_INFO)?;
            // SAFETY: the buffer holds a SERVICE_DELAYED_AUTO_START_INFO.
            unsafe {
                (*(buf.as_ptr() as *const SERVICE_DELAYED_AUTO_START_INFO))
                    .fDelayedAutostart
                    .as_bool()
            }
        };
        // Launch protection; an error here fails closed (treated as protected).
        let launch_protected = match config2(&h, SERVICE_CONFIG_LAUNCH_PROTECTED) {
            // SAFETY: the buffer holds a SERVICE_LAUNCH_PROTECTED_INFO (one u32).
            Ok(buf) => unsafe { *(buf.as_ptr() as *const u32) != 0 },
            Err(_) => true,
        };
        let start_type = match start_raw {
            2 if delayed => Some(StartType::AutomaticDelayed),
            2 => Some(StartType::Automatic),
            3 => Some(StartType::Manual),
            4 => Some(StartType::Disabled),
            _ => None, // boot or system start: drivers
        };

        let state = map_state(status(&h)?.dwCurrentState.0);

        // Active dependants.
        let mut running_dependents = Vec::new();
        let mut needed = 0u32;
        let mut count = 0u32;
        // SAFETY: size query, then a read into an aligned buffer; entries
        // are read only within `count` and while `buf` lives.
        unsafe {
            let _ = EnumDependentServicesW(h.0, SERVICE_ACTIVE, None, 0, &mut needed, &mut count);
            if needed > 0 {
                let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
                EnumDependentServicesW(
                    h.0,
                    SERVICE_ACTIVE,
                    Some(buf.as_mut_ptr() as *mut ENUM_SERVICE_STATUSW),
                    (buf.len() * 8) as u32,
                    &mut needed,
                    &mut count,
                )
                .map_err(|e| super::os_err(&e))?;
                let arr = std::slice::from_raw_parts(
                    buf.as_ptr() as *const ENUM_SERVICE_STATUSW,
                    count as usize,
                );
                for d in arr {
                    running_dependents.push(d.lpServiceName.to_string().unwrap_or_default());
                }
            }
        }

        // svchost services name their real code in Parameters\ServiceDll
        // (or, for a few, directly under the service key).
        let key = format!(r"SYSTEM\CurrentControlSet\Services\{}", name.0);
        let service_dll =
            match read_string(&format!(r"{key}\Parameters"), View::Native64, "ServiceDll")? {
                Some(d) => Some(d),
                None => read_string(&key, View::Native64, "ServiceDll")?,
            };

        Ok(Some(ServiceInfo {
            kind,
            start_type,
            state,
            launch_protected,
            image_path,
            service_dll,
            running_dependents,
        }))
    }

    fn set_start_type(&mut self, name: &ServiceName, start: StartType) -> BResult<()> {
        let h = open(name, SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG)?
            .ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        let (raw, delayed): (SERVICE_START_TYPE, bool) = match start {
            StartType::Automatic => (SERVICE_AUTO_START, false),
            StartType::AutomaticDelayed => (SERVICE_AUTO_START, true),
            StartType::Manual => (SERVICE_DEMAND_START, false),
            StartType::Disabled => (SERVICE_DISABLED, false),
        };
        // SAFETY: valid handle; every other field is SERVICE_NO_CHANGE / null.
        unsafe {
            ChangeServiceConfigW(
                h.0,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                raw,
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
        }
        .map_err(|e| super::os_err(&e))?;
        if raw == SERVICE_AUTO_START {
            let info = SERVICE_DELAYED_AUTO_START_INFO {
                fDelayedAutostart: delayed.into(),
            };
            // SAFETY: `info` outlives the call.
            unsafe {
                ChangeServiceConfig2W(
                    h.0,
                    SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                    Some(&info as *const _ as *const c_void),
                )
            }
            .map_err(|e| super::os_err(&e))?;
        }
        Ok(())
    }

    fn start(&mut self, name: &ServiceName) -> BResult<()> {
        let h = open(name, SERVICE_START)?.ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        // SAFETY: valid handle, no arguments.
        unsafe { StartServiceW(h.0, None) }.map_err(|e| super::os_err(&e))
    }

    fn stop(&mut self, name: &ServiceName) -> BResult<()> {
        let h = open(name, SERVICE_STOP)?.ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        let mut st = SERVICE_STATUS::default();
        // SAFETY: valid handle and out pointer.
        unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut st) }.map_err(|e| super::os_err(&e))
    }

    fn state(&self, name: &ServiceName) -> BResult<ServiceState> {
        let h = open(name, SERVICE_QUERY_STATUS)?
            .ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        Ok(map_state(status(&h)?.dwCurrentState.0))
    }
}
