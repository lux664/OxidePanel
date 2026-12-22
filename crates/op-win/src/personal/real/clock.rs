//! The clock, time zone and time sync, for real.
//!
//! The time zone is set by this process: the unelevated token already holds
//! `SeTimeZonePrivilege` (disabled until enabled). If Windows still refuses,
//! the change becomes a `SetTimeZone` helper request. Everything else
//! machine-wide goes through the helper channel.

use crate::Error;
use crate::personal::WriteError;
use crate::personal::admin::{NoAdmin, PersonalAdminChannel, PersonalAdminRequest};
use crate::personal::clock::{
    ClockRead, ClockSnapshot, ClockWrite, CurrentZone, LocalTime, SyncService, SyncState, ZoneInfo,
    ZoneKey, ZoneSelection, filetime_to_unix, ntp_host, parse_tzi, sort_zones,
    validate_unix_seconds,
};
use crate::personal::reg::{Key, Root, from_wide, wide};
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, GetDynamicTimeZoneInformation,
    SetDynamicTimeZoneInformation,
};
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::PCWSTR;

const TIME_ZONES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones";
const W32TIME: &str = r"SYSTEM\CurrentControlSet\Services\W32Time";
const TZAUTO: &str = r"SYSTEM\CurrentControlSet\Services\tzautoupdate";
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
const ERROR_ACCESS_DENIED: i32 = 5;

/// The real clock. The admin channel serves what the UI process cannot do.
#[derive(Clone)]
pub struct SystemClock {
    admin: Arc<dyn PersonalAdminChannel>,
}

impl SystemClock {
    pub fn new(admin: Arc<dyn PersonalAdminChannel>) -> SystemClock {
        SystemClock { admin }
    }

    /// A clock with no helper: machine-wide writes are "needs administrator".
    pub fn without_helper() -> SystemClock {
        SystemClock::new(Arc::new(NoAdmin))
    }

    fn ask(&self, r: PersonalAdminRequest) -> Result<(), WriteError> {
        r.validate().map_err(WriteError::Invalid)?;
        self.admin
            .submit(&r)
            .map_err(|e| WriteError::from_admin(&r, e))
    }
}

fn current_dtzi() -> (DYNAMIC_TIME_ZONE_INFORMATION, u32) {
    let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `d` is a valid out structure.
    let id = unsafe { GetDynamicTimeZoneInformation(&mut d) };
    (d, id)
}

fn display_name(key: &str) -> Option<(String, bool, i32)> {
    let k = Key::open(Root::Machine, &format!("{TIME_ZONES}\\{key}"))?;
    let tzi = k.binary("TZI").and_then(|d| parse_tzi(&d))?;
    let name = k
        .string("MUI_Display")
        .and_then(|m| resolve_indirect(&m))
        .or_else(|| k.string("Display"))
        .unwrap_or_else(|| key.to_string());
    Some((name, tzi.has_dst, tzi.utc_offset_minutes))
}

fn resolve_indirect(s: &str) -> Option<String> {
    let w = wide(s);
    let mut out = [0u16; 256];
    // SAFETY: `w` is NUL-terminated and `out` is writable.
    unsafe { SHLoadIndirectString(PCWSTR(w.as_ptr()), &mut out, None) }.ok()?;
    let r = from_wide(&out);
    (!r.is_empty()).then_some(r)
}

fn service_state(name: &str) -> SyncService {
    let n = wide(name);
    // SAFETY: query-only access; every handle opened is closed.
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return SyncService::Stopped;
        };
        let out = match OpenServiceW(scm, PCWSTR(n.as_ptr()), SERVICE_QUERY_STATUS) {
            Ok(svc) => {
                let mut st = SERVICE_STATUS::default();
                let r = if QueryServiceStatus(svc, &mut st).is_ok()
                    && st.dwCurrentState == SERVICE_RUNNING
                {
                    SyncService::Running
                } else {
                    SyncService::Stopped
                };
                let _ = CloseServiceHandle(svc);
                r
            }
            Err(_) => SyncService::Missing,
        };
        let _ = CloseServiceHandle(scm);
        out
    }
}

/// Enables `SeTimeZonePrivilege` in this process's token.
fn enable_time_zone_privilege() -> Result<(), windows::core::Error> {
    // SAFETY: opens our own token, adjusts one privilege, closes the handle.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )?;
        let name = wide("SeTimeZonePrivilege");
        let mut luid = LUID::default();
        let r = LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(name.as_ptr()), &mut luid).and_then(
            |_| {
                let mut tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    ..Default::default()
                };
                tp.Privileges[0].Luid = luid;
                tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
                AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None)
            },
        );
        let _ = CloseHandle(token);
        r
    }
}

impl ClockRead for SystemClock {
    fn now(&self) -> Result<ClockSnapshot, Error> {
        // SAFETY: no arguments; returns the local time by value.
        let t = unsafe { GetLocalTime() };
        let (d, id) = current_dtzi();
        let bias = d.Bias
            + if id == 2 {
                d.DaylightBias
            } else {
                d.StandardBias
            };
        Ok(ClockSnapshot {
            time: LocalTime::new(
                t.wYear,
                t.wMonth as u8,
                t.wDay as u8,
                t.wHour as u8,
                t.wMinute as u8,
                t.wSecond as u8,
            ),
            utc_offset_minutes: -bias,
        })
    }

    fn zone(&self) -> Result<CurrentZone, Error> {
        let (d, id) = current_dtzi();
        let key = from_wide(&d.TimeZoneKeyName);
        let zk = ZoneKey::new(key.clone())
            .ok_or_else(|| Error::new("read time zone", "the zone id is not recognised"))?;
        let (name, has_dst, _) = display_name(&key).unwrap_or((key, false, 0));
        let dst = id == 2;
        Ok(CurrentZone {
            key: zk,
            name,
            utc_offset_minutes: -(d.Bias + if dst { d.DaylightBias } else { d.StandardBias }),
            dst_active: dst,
            auto_dst: !d.DynamicDaylightTimeDisabled,
            has_dst,
        })
    }

    fn zones(&self) -> Result<Vec<ZoneInfo>, Error> {
        let root = Key::open(Root::Machine, TIME_ZONES)
            .ok_or_else(|| Error::new("list time zones", "the zone list cannot be read"))?;
        let mut out = Vec::new();
        for sub in root.subkeys() {
            let (Some(key), Some((name, has_dst, off))) =
                (ZoneKey::new(sub.clone()), display_name(&sub))
            else {
                continue;
            };
            out.push(ZoneInfo {
                key,
                name,
                utc_offset_minutes: off,
                has_dst,
            });
        }
        sort_zones(&mut out);
        Ok(out)
    }

    fn sync_state(&self) -> Result<SyncState, Error> {
        let params = Key::open(Root::Machine, &format!("{W32TIME}\\Parameters"));
        let client = Key::open(
            Root::Machine,
            &format!("{W32TIME}\\TimeProviders\\NtpClient"),
        );
        let auto_time = match (&params, &client) {
            (Some(p), Some(c)) => Some(
                p.string("Type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("NTP"))
                    && c.dword("Enabled") == Some(1),
            ),
            _ => None,
        };
        let last = Key::open(Root::Machine, &format!("{W32TIME}\\Config"))
            .and_then(|k| k.qword("LastKnownGoodTime"))
            .and_then(filetime_to_unix);
        Ok(SyncState {
            service: service_state("W32Time"),
            auto_time,
            server: params
                .as_ref()
                .and_then(|p| p.string("NtpServer"))
                .and_then(|s| ntp_host(&s)),
            auto_zone: Key::open(Root::Machine, TZAUTO)
                .and_then(|k| k.dword("Start"))
                .map(|s| s != 4),
            last_known_good_unix: last,
        })
    }
}

impl ClockWrite for SystemClock {
    fn set_zone(&self, key: &ZoneKey, auto_dst: bool) -> Result<ZoneSelection, WriteError> {
        let (cur, _) = current_dtzi();
        let before = ZoneSelection {
            key: ZoneKey::new(from_wide(&cur.TimeZoneKeyName))
                .ok_or_else(|| Error::new("read time zone", "the zone id is not recognised"))?,
            auto_dst: !cur.DynamicDaylightTimeDisabled,
        };
        // Only a zone Windows itself lists may be set.
        let mut target = None;
        let mut i = 0;
        loop {
            let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `d` is a valid out structure.
            if unsafe { EnumDynamicTimeZoneInformation(i, &mut d) } != 0 {
                break;
            }
            if from_wide(&d.TimeZoneKeyName) == key.as_str() {
                target = Some(d);
                break;
            }
            i += 1;
        }
        let Some(mut d) = target else {
            return Err(WriteError::Invalid(format!(
                "{key} is not one of the time zones this PC lists"
            )));
        };
        d.DynamicDaylightTimeDisabled = !auto_dst;
        let fallback = || PersonalAdminRequest::SetTimeZone {
            key: key.to_string(),
            auto_dst,
            expected_key: before.key.to_string(),
            expected_auto_dst: before.auto_dst,
        };
        if let Err(e) = enable_time_zone_privilege() {
            self.fallback(fallback(), e.code().0)?;
            return Ok(before);
        }
        // SAFETY: `d` is a fully initialised structure from the system list.
        match unsafe { SetDynamicTimeZoneInformation(&d) } {
            Ok(()) => Ok(before),
            Err(e) => {
                self.fallback(fallback(), e.code().0)?;
                Ok(before)
            }
        }
    }

    fn set_auto_time(&self, enabled: bool) -> Result<bool, WriteError> {
        let before = self.sync_state()?.auto_time.unwrap_or(false);
        self.ask(PersonalAdminRequest::SetAutoTime {
            enabled,
            expected_current: before,
        })?;
        Ok(before)
    }

    fn set_auto_zone(&self, enabled: bool) -> Result<bool, WriteError> {
        let before = self.sync_state()?.auto_zone.unwrap_or(false);
        self.ask(PersonalAdminRequest::SetAutoTimeZone {
            enabled,
            expected_current: before,
        })?;
        Ok(before)
    }

    fn set_system_time(&self, unix_seconds: i64) -> Result<(), WriteError> {
        validate_unix_seconds(unix_seconds)?;
        self.ask(PersonalAdminRequest::SetSystemTime { unix_seconds })
    }

    fn sync_now(&self) -> Result<(), WriteError> {
        self.ask(PersonalAdminRequest::SyncNow)
    }
}

impl SystemClock {
    /// The zone write failed locally: when it is a rights problem, ask the
    /// helper (`Ok` when it made the change); otherwise report the failure.
    fn fallback(&self, request: PersonalAdminRequest, code: i32) -> Result<(), WriteError> {
        // HRESULT_FROM_WIN32 wraps the Win32 code in the low 16 bits.
        let win32 = code & 0xFFFF;
        if win32 == ERROR_PRIVILEGE_NOT_HELD || win32 == ERROR_ACCESS_DENIED {
            self.ask(request)
        } else {
            Err(WriteError::Failed(Error::new(
                "set time zone",
                format!("Windows error {win32}"),
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only; asserts shape only.
    #[test]
    fn live_reads_work() {
        let c = SystemClock::without_helper();
        let now = c.now().expect("now");
        assert!(now.time.is_valid());
        let z = c.zone().expect("zone");
        assert!(!z.name.is_empty());
        let zones = c.zones().expect("zones");
        assert!(zones.len() > 50);
        assert!(zones.iter().any(|x| x.key == z.key));
        c.sync_state().expect("sync");
    }

    #[test]
    fn machine_writes_without_a_helper_need_admin() {
        let c = SystemClock::without_helper();
        assert!(c.sync_now().unwrap_err().needs_admin());
        assert!(c.set_system_time(1_800_000_000).unwrap_err().needs_admin());
        assert!(matches!(c.set_system_time(5), Err(WriteError::Invalid(_))));
    }
}
