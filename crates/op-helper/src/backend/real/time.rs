//! The real date and time backend.
//!
//! The logic ([`RealTime`]) is generic over [`TimeOs`]; [`Win32Time`] makes
//! the calls for real and the tests use a fake. Reads mirror the UI's
//! (`op-win/src/personal/real/clock.rs`) so the compare-and-set passes for
//! an unchanged machine:
//!
//! * automatic time is on when `W32Time\Parameters\Type` is `NTP`
//!   (any case) and `W32Time\TimeProviders\NtpClient\Enabled` is 1;
//! * automatic time zone is on when `tzautoupdate`'s `Start` is not 4
//!   (disabled);
//! * the time zone is `GetDynamicTimeZoneInformation`'s `TimeZoneKeyName`,
//!   with "adjust for daylight saving automatically" the inverse of
//!   `DynamicDaylightTimeDisabled`.
//!
//! `SyncTimeNow` asks the running Windows Time service to resynchronise by
//! starting `w32tm.exe /resync`, Windows' documented command for it. The
//! program is the one in the system directory (`GetSystemDirectoryW`, never
//! a search of `PATH`), the arguments are fixed (nothing from the request),
//! it gets no window and inherits no handles. Its environment is not the
//! helper's (which the owner's unelevated programs can shape through
//! `HKCU\Environment`) but a fixed block built from the Windows and system
//! folders alone ([`w32tm_environment`]). It runs in a job object that
//! kills it when the helper's last handle to the job closes, so it never
//! outlives the helper. The helper waits on its process handle for at most
//! [`SYNC_WAIT`] (in slices, ending early when the UI has gone) and maps
//! its exit code. A sync still running then is left to finish; the request
//! answers `Reply::Requested` (asked, not confirmed), never `Done`. One at a
//! time: while that process runs, a second sync is refused, until
//! [`SYNC_ABANDON`] has passed since it started; then (or when it can no
//! longer be polled) it is ended and a new one may start.
//!
//! This is the one place the helper starts a process, an exception to
//! `docs/design/elevated-helper.md` 4.1 that the main session chose over
//! calling the undocumented `W32TimeSyncNow` export directly. Re-reading
//! the configuration (`SERVICE_CONTROL_PARAMCHANGE`) does not promise a
//! sync, and starting the service would be a second change nobody asked
//! for.
//!
//! Before starting it the service is checked (query only): stopped or
//! disabled is refused with a sentence that says so, and the service is
//! never started or reconfigured. Not journalled: there is nothing to undo.

use crate::backend::{BResult, BackendError, SyncOutcome, TimeBackend};
use op_proto::{MAX_SYSTEM_TIME, MIN_SYSTEM_TIME, TimeZoneId, TimeZoneSetting};

/// `ERROR_FILE_NOT_FOUND`.
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// How long `SyncTimeNow` waits for `w32tm` to finish. Well below the UI's
/// `op_proto::REQUEST_HARD_TIMEOUT`; a normal sync finishes in a few
/// seconds, an unreachable server after its own timeout.
pub const SYNC_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long a `w32tm` still running after [`SYNC_WAIT`] is left alone.
/// A sync asked for after that ends it (closing its job) and starts anew.
pub const SYNC_ABANDON: std::time::Duration = std::time::Duration::from_secs(120);

/// The program and its fixed arguments.
pub const W32TM_EXE: &str = "w32tm.exe";
pub const W32TM_ARGS: &str = "/resync";

/// Win32 errors in `w32tm`'s exit code (it reports failures as an HRESULT,
/// `0x8007xxxx`, or a plain Win32 code). Which ones it returns is
/// unverified until a real run.
const ERROR_SERVICE_NOT_ACTIVE: u32 = 1062;
const RPC_S_UNKNOWN_IF: u32 = 1717;
const RPC_S_SERVER_UNAVAILABLE: u32 = 1722;
const EPT_S_NOT_REGISTERED: u32 = 1753;
const ERROR_TIMEOUT: u32 = 1460;

const TIME_SERVICE_STOPPED: &str = "the Windows Time service is not running, so the clock was \
     not synced; OxidePanel does not start the service";
const TIME_SERVICE_DISABLED: &str = "the Windows Time service is disabled, so the clock was not \
     synced; OxidePanel does not change the service";
const SYNC_NO_TIME: &str = "Windows got no time from its time server, so the clock was not \
     synced";
const SYNC_ALREADY_RUNNING: &str = "a clock sync OxidePanel asked for is still running; try \
     again in a moment";

/// The Windows Time service, as `SyncTimeNow` checks it before asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeService {
    Running,
    /// Installed and not disabled, but not running (or starting/stopping).
    Stopped,
    /// Its start type is disabled.
    Disabled,
    /// Not installed.
    Missing,
}

/// What a resync request came back with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resync {
    /// `w32tm` finished with this exit code.
    Exited(u32),
    /// Not finished within the wait; it goes on by itself.
    StillRunning,
    /// The one this helper started earlier is still running; nothing was
    /// started.
    AlreadyRunning,
    /// There is no `w32tm.exe` in the system directory.
    Unavailable,
}
/// `ERROR_INVALID_PARAMETER`.
const ERROR_INVALID_PARAMETER: u32 = 87;
/// `ERROR_SERVICE_DOES_NOT_EXIST`.
const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;
/// `tzautoupdate` start types (`SERVICE_DEMAND_START`, `SERVICE_DISABLED`).
const START_MANUAL: u32 = 3;
const START_DISABLED: u32 = 4;
/// `ERROR_INVALID_DATA`: a saved auto-time state that does not parse.
const ERROR_INVALID_DATA: u32 = 13;
const TZAUTO_AUTOMATIC: &str = "the automatic time zone service was set to start automatically \
     outside Windows Settings; change it there";

/// The two W32Time source types OxidePanel writes: exactly what Windows
/// Settings' "Set time automatically" switch writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncType {
    Ntp,
    NoSync,
}

impl SyncType {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncType::Ntp => "NTP",
            SyncType::NoSync => "NoSync",
        }
    }

    /// `None` for every other source (`NT5DS`, `AllSync`, absent): a domain
    /// or custom configuration OxidePanel does not touch.
    pub fn parse(s: &str) -> Option<SyncType> {
        if s.eq_ignore_ascii_case("NTP") {
            Some(SyncType::Ntp)
        } else if s.eq_ignore_ascii_case("NoSync") {
            Some(SyncType::NoSync)
        } else {
            None
        }
    }
}

/// `tzautoupdate`'s two start types: on (manual, trigger-started) or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TzAutoStart {
    Manual,
    Disabled,
}

/// A UTC instant broken down as `SYSTEMTIME` wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utc {
    pub year: u16,
    pub month: u16,
    /// 0 = Sunday.
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// Unix seconds to a UTC calendar date (proleptic Gregorian; Howard
/// Hinnant's `civil_from_days`). `None` before 1970 or past year 65535.
pub fn utc_from_unix(secs: i64) -> Option<Utc> {
    if secs < 0 {
        return None;
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(Utc {
        year: u16::try_from(year).ok()?,
        month: month as u16,
        // 1970-01-01 was a Thursday.
        day_of_week: ((days + 4) % 7) as u16,
        day: day as u16,
        hour: (rem / 3600) as u16,
        minute: (rem % 3600 / 60) as u16,
        second: (rem % 60) as u16,
    })
}

/// The system calls the time backend makes.
pub trait TimeOs: Send {
    /// `W32Time\Parameters\Type`; `None` if absent.
    fn sync_type(&self) -> BResult<Option<String>>;
    fn set_sync_type(&mut self, t: SyncType) -> BResult<()>;
    /// `W32Time\TimeProviders\NtpClient\Enabled`; `None` if absent.
    fn ntp_client_enabled(&self) -> BResult<Option<u32>>;
    /// Writes `Enabled = 1`.
    fn enable_ntp_client(&mut self) -> BResult<()>;
    /// Writes `Enabled` back to a saved value, or deletes it (`None`).
    fn set_ntp_client(&mut self, value: Option<u32>) -> BResult<()>;
    /// Asks a running Windows Time service to re-read its configuration.
    /// Best effort: a stopped service reads it when it next starts.
    fn notify_time_service(&mut self);
    /// `tzautoupdate`'s `Start`; `None` if the service is not installed.
    fn tzauto_start(&self) -> BResult<Option<u32>>;
    fn set_tzauto_start(&mut self, start: TzAutoStart) -> BResult<()>;
    /// The current zone's key name and whether automatic DST is on.
    fn current_zone(&self) -> BResult<(String, bool)>;
    /// True if `key` is in the system's own zone list.
    fn zone_exists(&self, key: &str) -> BResult<bool>;
    /// Sets the zone from the system's own definition of `key`; with
    /// `auto_dst` off, without daylight saving ([`dst_switch`]).
    fn set_zone(&mut self, key: &str, auto_dst: bool) -> BResult<()>;
    fn set_clock(&mut self, utc: Utc) -> BResult<()>;
    /// The Windows Time service's state and start type (query only).
    fn time_service(&self) -> BResult<TimeService>;
    /// Starts `<system directory>\w32tm.exe /resync` (no window, no
    /// inherited handles), unless the one started earlier still runs, and
    /// waits at most `wait` for it to finish.
    fn resync(&mut self, wait: std::time::Duration) -> BResult<Resync>;
}

/// The time backend's logic over an OS layer.
pub struct RealTime<O = Win32Time>(pub O);

/// The saved form of the two raw values behind "automatic time":
/// `W32Time\Parameters\Type` (NTP or NoSync) and
/// `NtpClient\Enabled` (a number, or `-` when absent), one per line.
pub fn encode_auto_time(ty: SyncType, enabled: Option<u32>) -> Vec<u8> {
    let e = enabled.map_or_else(|| "-".to_string(), |v| v.to_string());
    format!("{}\n{e}", ty.as_str()).into_bytes()
}

pub fn decode_auto_time(raw: &[u8]) -> Option<(SyncType, Option<u32>)> {
    let text = std::str::from_utf8(raw).ok()?;
    let (ty, e) = text.split_once('\n')?;
    let ty = SyncType::parse(ty)?;
    let enabled = if e == "-" {
        None
    } else {
        Some(e.parse().ok()?)
    };
    Some((ty, enabled))
}

const MANAGED_ELSEWHERE: &str = "the clock is synchronised from a domain or a custom time source; \
     change it in Windows Settings";

impl<O: TimeOs> TimeBackend for RealTime<O> {
    fn auto_time(&self) -> BResult<bool> {
        let ty = self.0.sync_type()?;
        let enabled = self.0.ntp_client_enabled()?;
        Ok(ty.as_deref().and_then(SyncType::parse) == Some(SyncType::Ntp) && enabled == Some(1))
    }

    /// On: `NtpClient\Enabled = 1`, then `Type = NTP` (in that order, so a
    /// failure half-way still reads "off" and is journalled as aborted).
    /// Off: `Type = NoSync`. Then a running W32Time is told to re-read its
    /// configuration (`SERVICE_CONTROL_PARAMCHANGE`, which it accepts).
    ///
    /// Refused with nothing written when the source is anything but `NTP`
    /// or `NoSync` (a domain `NT5DS`, `AllSync`, absent): undo could not put
    /// such a source back. Undo restores both raw values saved with the
    /// record ([`TimeBackend::auto_time_state`]).
    fn check_auto_time(&self, _to: bool) -> BResult<()> {
        match self.0.sync_type()?.as_deref().and_then(SyncType::parse) {
            Some(_) => Ok(()),
            None => Err(BackendError::Refused(MANAGED_ELSEWHERE)),
        }
    }

    /// Both raw values, so undo puts back exactly what was there (for
    /// example `Type = NTP` with `NtpClient\Enabled = 0`, which reads "off").
    fn auto_time_state(&self) -> BResult<Option<Vec<u8>>> {
        let ty = self.0.sync_type()?.as_deref().and_then(SyncType::parse);
        let Some(ty) = ty else {
            return Err(BackendError::Refused(MANAGED_ELSEWHERE));
        };
        Ok(Some(encode_auto_time(ty, self.0.ntp_client_enabled()?)))
    }

    fn check_auto_time_state(&self, raw: &[u8]) -> BResult<()> {
        decode_auto_time(raw)
            .map(|_| ())
            .ok_or(BackendError::Os(ERROR_INVALID_DATA))
    }

    /// Writes the saved `Enabled` first and `Type` last, then notifies the
    /// service. Only `NTP` / `NoSync` and a number (or absence) are accepted.
    fn restore_auto_time_state(&mut self, raw: &[u8]) -> BResult<()> {
        let (ty, enabled) = decode_auto_time(raw).ok_or(BackendError::Os(ERROR_INVALID_DATA))?;
        self.check_auto_time(true)?;
        if self.0.ntp_client_enabled()? != enabled {
            self.0.set_ntp_client(enabled)?;
        }
        if self.0.sync_type()?.as_deref().and_then(SyncType::parse) != Some(ty) {
            self.0.set_sync_type(ty)?;
        }
        self.0.notify_time_service();
        Ok(())
    }

    fn set_auto_time(&mut self, enabled: bool) -> BResult<()> {
        let ty = self.0.sync_type()?;
        let client_on = self.0.ntp_client_enabled()? == Some(1);
        match (enabled, ty.as_deref().and_then(SyncType::parse)) {
            (_, None) => return Err(BackendError::Refused(MANAGED_ELSEWHERE)),
            (true, Some(current)) => {
                if !client_on {
                    self.0.enable_ntp_client()?;
                }
                if current != SyncType::Ntp {
                    self.0.set_sync_type(SyncType::Ntp)?;
                }
            }
            (false, Some(SyncType::Ntp)) => self.0.set_sync_type(SyncType::NoSync)?,
            (false, Some(SyncType::NoSync)) => return Ok(()),
        }
        self.0.notify_time_service();
        Ok(())
    }

    fn check_auto_time_zone(&self, to: bool) -> BResult<()> {
        let current = self
            .0
            .tzauto_start()?
            .ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        if !to && current != START_DISABLED && current != START_MANUAL {
            return Err(BackendError::Refused(TZAUTO_AUTOMATIC));
        }
        Ok(())
    }

    fn auto_time_zone(&self) -> BResult<bool> {
        match self.0.tzauto_start()? {
            Some(s) => Ok(s != START_DISABLED),
            None => Err(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST)),
        }
    }

    /// Changes `tzautoupdate`'s start type through the service control
    /// manager (`ChangeServiceConfigW`): manual (trigger-started, what
    /// Settings writes) for on, disabled for off. Undo writes the other.
    /// Turning it off is refused when the start type is not manual (an
    /// automatic start set some other way), since undo would not restore
    /// it. Location access, which the service also needs, is per-user and
    /// not touched.
    fn set_auto_time_zone(&mut self, enabled: bool) -> BResult<()> {
        let current = self
            .0
            .tzauto_start()?
            .ok_or(BackendError::Os(ERROR_SERVICE_DOES_NOT_EXIST))?;
        if enabled {
            if current == START_DISABLED {
                self.0.set_tzauto_start(TzAutoStart::Manual)?;
            }
            Ok(())
        } else {
            match current {
                START_DISABLED => Ok(()),
                START_MANUAL => self.0.set_tzauto_start(TzAutoStart::Disabled),
                _ => Err(BackendError::Refused(TZAUTO_AUTOMATIC)),
            }
        }
    }

    /// Asks the running Windows Time service to sync the clock now. See
    /// the module documentation; nothing else is changed.
    fn sync_now(&mut self) -> BResult<SyncOutcome> {
        match self.0.time_service()? {
            TimeService::Running => {}
            TimeService::Stopped => return Err(BackendError::Refused(TIME_SERVICE_STOPPED)),
            TimeService::Disabled => return Err(BackendError::Refused(TIME_SERVICE_DISABLED)),
            TimeService::Missing => return Err(BackendError::Unsupported),
        }
        match self.0.resync(SYNC_WAIT)? {
            Resync::Exited(code) => w32tm_result(code).map(|()| SyncOutcome::Done),
            // Asked, not confirmed within the bounded wait: protocol 6's
            // `Reply::Requested` (C.4), never `Done`.
            Resync::StillRunning => Ok(SyncOutcome::Requested),
            Resync::AlreadyRunning => Err(BackendError::Refused(SYNC_ALREADY_RUNNING)),
            Resync::Unavailable => Err(BackendError::Unsupported),
        }
    }

    fn time_zone(&self) -> BResult<TimeZoneSetting> {
        let (key, auto_dst) = self.0.current_zone()?;
        Ok(TimeZoneSetting {
            zone: TimeZoneId(key),
            auto_dst,
        })
    }

    fn zone_exists(&self, zone: &TimeZoneId) -> BResult<bool> {
        self.0.zone_exists(&zone.0)
    }

    /// `SetDynamicTimeZoneInformation` with the system's own definition of
    /// the zone (from `EnumDynamicTimeZoneInformation`) and the requested
    /// daylight-saving switch, with `SeTimeZonePrivilege` enabled for the
    /// call. Undo sets the previous zone and switch the same way, so it is
    /// exact as long as Windows still lists the old zone.
    fn set_time_zone(&mut self, setting: &TimeZoneSetting) -> BResult<()> {
        self.0.set_zone(&setting.zone.0, setting.auto_dst)
    }

    /// `SetSystemTime` with `SeSystemtimePrivilege` enabled for the call.
    /// Not journalled and not undoable (time moves on). The range was
    /// checked by the handler; it is checked again here.
    fn set_system_time(&mut self, unix_seconds: i64) -> BResult<()> {
        if !(MIN_SYSTEM_TIME..=MAX_SYSTEM_TIME).contains(&unix_seconds) {
            return Err(BackendError::Os(ERROR_INVALID_PARAMETER));
        }
        let utc = utc_from_unix(unix_seconds).ok_or(BackendError::Os(ERROR_INVALID_PARAMETER))?;
        self.0.set_clock(utc)
    }
}

/// "Adjust for daylight saving time automatically": with it off, the zone
/// is written without daylight saving, as Windows' own date and time dialog
/// writes it: no transition dates (`wMonth = 0`), no daylight bias, and
/// `DynamicDaylightTimeDisabled`. With it on, the system's definition is
/// used unchanged, which is also how undo restores the rules.
pub fn dst_switch(
    d: &mut crate::backend::real::ffi::time::DYNAMIC_TIME_ZONE_INFORMATION,
    auto_dst: bool,
) {
    d.DynamicDaylightTimeDisabled = !auto_dst;
    if !auto_dst {
        d.StandardDate.wMonth = 0;
        d.DaylightDate.wMonth = 0;
        d.DaylightBias = 0;
    }
}

/// The real OS layer. **Writes change the machine; never called by tests.**
pub struct Win32Time;

/// Polls a running program until it exits, for at most `wait`: `poll`
/// waits up to the slice it is given and returns the exit code once there
/// is one. Ends early, with `None`, once the UI has gone (checked between
/// slices of 50 ms); `None` also when the wait is over.
pub(crate) fn wait_for_exit(
    mut poll: impl FnMut(std::time::Duration) -> BResult<Option<u32>>,
    wait: std::time::Duration,
) -> BResult<Option<u32>> {
    use std::time::{Duration, Instant};
    const SLICE: Duration = Duration::from_millis(50);
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Some(code) = poll(left.min(SLICE))? {
            return Ok(Some(code));
        }
        if Instant::now() >= deadline || crate::wait::ui_gone() {
            return Ok(None);
        }
    }
}

/// The program's full path and its whole command line, from the system
/// directory alone: nothing else goes in.
pub(crate) fn w32tm_command(system_dir: &str) -> (String, String) {
    let exe = format!("{}\\{W32TM_EXE}", system_dir.trim_end_matches('\\'));
    let line = format!("\"{exe}\" {W32TM_ARGS}");
    (exe, line)
}

/// The whole environment `w32tm` gets, as a `CREATE_UNICODE_ENVIRONMENT`
/// block: `NAME=value` entries, each NUL-terminated, sorted by name
/// ignoring case, and a final NUL. Built from the Windows folder
/// (`GetSystemWindowsDirectoryW`) and the system folder alone; nothing comes
/// from the helper's own environment.
pub(crate) fn w32tm_environment(windows_dir: &str, system_dir: &str) -> Vec<u16> {
    let win = windows_dir.trim_end_matches('\\');
    let sys = system_dir.trim_end_matches('\\');
    // `TEMP`/`TMP` (H8): `<Windows>\Temp` is *not* a folder only
    // administrators can write; by Windows' default, users may create files
    // and folders there but not read or replace other accounts' files (not
    // verified here: reading its ACL unelevated is denied). It is
    // acceptable because `w32tm /resync` is an RPC client of the
    // time service and is not known to use a temporary file at all; what it
    // might create there is its own, and nothing it runs or loads is looked
    // up in `TEMP`. Not `<Windows>\SystemTemp`: that is the folder Windows
    // gives SYSTEM, and an elevated administrator (which the helper is) may
    // not be able to write it. Leaving `TEMP` out would make `GetTempPath`
    // fall back to the Windows folder itself.
    let temp = format!("{win}\\Temp");
    let mut vars: Vec<(&str, String)> = vec![
        ("PATH", sys.to_string()),
        ("SystemRoot", win.to_string()),
        ("TEMP", temp.clone()),
        ("TMP", temp),
        ("windir", win.to_string()),
    ];
    let b = win.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        vars.push(("SystemDrive", win[..2].to_string()));
    }
    vars.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in vars {
        block.extend(format!("{name}={value}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

/// What `w32tm`'s exit code means for the request.
fn w32tm_result(code: u32) -> BResult<()> {
    if code == 0 {
        return Ok(());
    }
    let win32 = if code & 0xFFFF_0000 == 0x8007_0000 {
        code & 0xFFFF
    } else {
        code
    };
    match win32 {
        ERROR_SERVICE_NOT_ACTIVE
        | RPC_S_UNKNOWN_IF
        | RPC_S_SERVER_UNAVAILABLE
        | EPT_S_NOT_REGISTERED => Err(BackendError::Refused(TIME_SERVICE_STOPPED)),
        ERROR_TIMEOUT => Err(BackendError::Refused(SYNC_NO_TIME)),
        other => Err(BackendError::Os(other)),
    }
}

mod win32 {
    use super::{
        BResult, BackendError, Resync, SyncType, TimeOs, TimeService, TzAutoStart, Utc, Win32Time,
    };
    use crate::backend::ServiceBackend;
    use crate::backend::real::ffi::job::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use crate::backend::real::ffi::time::{
        DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation,
        GetDynamicTimeZoneInformation, SetDynamicTimeZoneInformation, TIME_ZONE_ID_INVALID,
    };
    use crate::backend::real::privilege;
    use crate::backend::real::reg::{self, Key, View};
    use crate::backend::real::services::{self, RealServices};
    use op_proto::win::wide;
    use op_proto::{ServiceName, StartType};
    use std::sync::Mutex;
    use std::time::Duration;
    use std::time::Instant;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, SYSTEMTIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Security::{SE_SYSTEMTIME_NAME, SE_TIME_ZONE_NAME};
    use windows::Win32::System::Services::{
        ControlService, SERVICE_ACCEPT_PARAMCHANGE, SERVICE_CONTROL_PARAMCHANGE,
        SERVICE_PAUSE_CONTINUE, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    };
    use windows::Win32::System::SystemInformation::SetSystemTime;
    use windows::Win32::System::SystemInformation::{
        GetSystemDirectoryW, GetSystemWindowsDirectoryW,
    };
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
    };
    use windows::core::{PCWSTR, PWSTR};

    const PARAMS: &str = r"SYSTEM\CurrentControlSet\Services\W32Time\Parameters";
    const NTP_CLIENT: &str = r"SYSTEM\CurrentControlSet\Services\W32Time\TimeProviders\NtpClient";
    const TZAUTO: &str = r"SYSTEM\CurrentControlSet\Services\tzautoupdate";
    const W32TIME: &str = r"SYSTEM\CurrentControlSet\Services\W32Time";
    /// `SERVICE_DISABLED`.
    const START_DISABLED: u32 = 4;

    /// A process handle, closed when dropped.
    struct Process(HANDLE);
    // SAFETY: a process handle may be waited on and closed from any thread.
    unsafe impl Send for Process {}
    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: an owned, open handle, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    impl Process {
        /// Waits up to `slice`; the exit code once it has exited.
        fn poll(&self, slice: Duration) -> BResult<Option<u32>> {
            let ms = u32::try_from(slice.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: an open process handle.
            let r = unsafe { WaitForSingleObject(self.0, ms) };
            if r == WAIT_TIMEOUT {
                return Ok(None);
            }
            if r != WAIT_OBJECT_0 {
                return Err(last_error());
            }
            let mut code = 0u32;
            // SAFETY: an open process handle and a valid out pointer.
            unsafe { GetExitCodeProcess(self.0, &mut code) }
                .map_err(|e| crate::backend::real::os_err(&e))?;
            Ok(Some(code))
        }
    }

    /// A job object that kills its processes when its last handle closes:
    /// when it is dropped, or when the helper exits for any reason.
    struct Job(HANDLE);
    // SAFETY: a job handle may be used and closed from any thread.
    unsafe impl Send for Job {}
    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: an owned, open handle, closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    impl Job {
        fn kill_on_close() -> BResult<Self> {
            // SAFETY: no attributes, no name.
            let h = unsafe { CreateJobObjectW(std::ptr::null(), PCWSTR::null()) };
            if h.is_invalid() || h.0.is_null() {
                return Err(last_error());
            }
            let job = Job(h);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: a valid job handle and a structure of the stated size.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if !ok.as_bool() {
                return Err(last_error());
            }
            Ok(job)
        }
    }

    /// A `w32tm` this helper started that had not finished when its
    /// request was answered, with its job (dropping the slot ends it).
    struct InFlight {
        process: Process,
        _job: Job,
        started: Instant,
    }

    /// At most one at a time. A new sync is refused while it still runs,
    /// until [`super::SYNC_ABANDON`] has passed.
    static IN_FLIGHT: Mutex<Option<InFlight>> = Mutex::new(None);

    fn windows_dir() -> BResult<String> {
        let mut buf = [0u16; 260];
        // SAFETY: a valid buffer; as for the system directory below. The
        // shared Windows folder, not a per-session one.
        let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(last_error());
        }
        Ok(String::from_utf16_lossy(&buf[..n]))
    }

    fn system_dir() -> BResult<String> {
        let mut buf = [0u16; 260];
        // SAFETY: a valid buffer; returns the length without the NUL, or
        // the size needed when it does not fit (MAX_PATH always does for
        // the system directory), or 0 on failure.
        let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(last_error());
        }
        Ok(String::from_utf16_lossy(&buf[..n]))
    }

    const REG_SZ: u32 = 1;
    const REG_DWORD: u32 = 4;

    fn last_error() -> BackendError {
        // SAFETY: reads the calling thread's last error.
        BackendError::Os(unsafe { GetLastError() }.0)
    }

    fn key_name(d: &DYNAMIC_TIME_ZONE_INFORMATION) -> String {
        let n = d.TimeZoneKeyName;
        let end = n.iter().position(|&u| u == 0).unwrap_or(n.len());
        String::from_utf16_lossy(&n[..end])
    }

    /// The system's own definition of `key`, if it lists it.
    fn find_zone(key: &str) -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
        (0u32..)
            .map_while(|i| {
                let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
                // SAFETY: `d` is a valid out structure; non-zero ends the list.
                (unsafe { EnumDynamicTimeZoneInformation(i, &mut d) } == 0).then_some(d)
            })
            .find(|d| key_name(d) == key)
    }

    fn open_for_write(path: &str) -> BResult<Key> {
        Key::open(path, View::Native64, true)?.ok_or(BackendError::Os(super::ERROR_FILE_NOT_FOUND))
    }

    impl TimeOs for Win32Time {
        fn sync_type(&self) -> BResult<Option<String>> {
            reg::read_string(PARAMS, View::Native64, "Type")
        }

        fn set_sync_type(&mut self, t: SyncType) -> BResult<()> {
            let bytes: Vec<u8> = op_proto::win::wide(t.as_str())
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            open_for_write(PARAMS)?.set("Type", REG_SZ, &bytes)
        }

        fn ntp_client_enabled(&self) -> BResult<Option<u32>> {
            reg::read_dword(NTP_CLIENT, View::Native64, "Enabled")
        }

        fn enable_ntp_client(&mut self) -> BResult<()> {
            open_for_write(NTP_CLIENT)?.set("Enabled", REG_DWORD, &1u32.to_le_bytes())
        }

        fn set_ntp_client(&mut self, value: Option<u32>) -> BResult<()> {
            let key = open_for_write(NTP_CLIENT)?;
            match value {
                Some(v) => key.set("Enabled", REG_DWORD, &v.to_le_bytes()),
                None => key.delete("Enabled"),
            }
        }

        fn notify_time_service(&mut self) {
            let name = ServiceName("W32Time".into());
            let Ok(Some(h)) = services::open(&name, SERVICE_QUERY_STATUS | SERVICE_PAUSE_CONTINUE)
            else {
                return;
            };
            let Ok(st) = services::status(&h) else {
                return;
            };
            if st.dwCurrentState == SERVICE_RUNNING
                && st.dwControlsAccepted & SERVICE_ACCEPT_PARAMCHANGE != 0
            {
                let mut out = SERVICE_STATUS::default();
                // SAFETY: valid handle and out pointer.
                let _ = unsafe { ControlService(h.0, SERVICE_CONTROL_PARAMCHANGE, &mut out) };
            }
        }

        fn tzauto_start(&self) -> BResult<Option<u32>> {
            reg::read_dword(TZAUTO, View::Native64, "Start")
        }

        fn set_tzauto_start(&mut self, start: TzAutoStart) -> BResult<()> {
            let to = match start {
                TzAutoStart::Manual => StartType::Manual,
                TzAutoStart::Disabled => StartType::Disabled,
            };
            RealServices.set_start_type(&ServiceName("tzautoupdate".into()), to)
        }

        fn current_zone(&self) -> BResult<(String, bool)> {
            let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `d` is a valid out structure.
            if unsafe { GetDynamicTimeZoneInformation(&mut d) } == TIME_ZONE_ID_INVALID {
                return Err(last_error());
            }
            Ok((key_name(&d), !d.DynamicDaylightTimeDisabled))
        }

        fn zone_exists(&self, key: &str) -> BResult<bool> {
            Ok(find_zone(key).is_some())
        }

        fn set_zone(&mut self, key: &str, auto_dst: bool) -> BResult<()> {
            let mut d = find_zone(key).ok_or(BackendError::Os(super::ERROR_FILE_NOT_FOUND))?;
            super::dst_switch(&mut d, auto_dst);
            let _p = privilege::Enabled::new(SE_TIME_ZONE_NAME)?;
            // SAFETY: `d` is a complete structure from the system's list.
            if !unsafe { SetDynamicTimeZoneInformation(&d) }.as_bool() {
                return Err(last_error());
            }
            Ok(())
        }

        fn set_clock(&mut self, utc: Utc) -> BResult<()> {
            let st = SYSTEMTIME {
                wYear: utc.year,
                wMonth: utc.month,
                wDayOfWeek: utc.day_of_week,
                wDay: utc.day,
                wHour: utc.hour,
                wMinute: utc.minute,
                wSecond: utc.second,
                wMilliseconds: 0,
            };
            let _p = privilege::Enabled::new(SE_SYSTEMTIME_NAME)?;
            // SAFETY: a valid SYSTEMTIME in UTC.
            unsafe { SetSystemTime(&st) }.map_err(|e| crate::backend::real::os_err(&e))
        }

        fn time_service(&self) -> BResult<TimeService> {
            let Some(start) = reg::read_dword(W32TIME, View::Native64, "Start")? else {
                return Ok(TimeService::Missing);
            };
            if start == START_DISABLED {
                return Ok(TimeService::Disabled);
            }
            let name = ServiceName("W32Time".into());
            let Some(h) = services::open(&name, SERVICE_QUERY_STATUS)? else {
                return Ok(TimeService::Missing);
            };
            Ok(if services::status(&h)?.dwCurrentState == SERVICE_RUNNING {
                TimeService::Running
            } else {
                TimeService::Stopped
            })
        }

        fn resync(&mut self, wait: Duration) -> BResult<Resync> {
            let mut slot = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(f) = slot.as_ref() {
                // Still running and not yet abandoned: refuse. Exited, past
                // the deadline, or no longer pollable: the slot is cleared,
                // which closes its job and ends the process if it runs.
                if let Ok(None) = f.process.poll(Duration::ZERO)
                    && f.started.elapsed() < super::SYNC_ABANDON
                {
                    return Ok(Resync::AlreadyRunning);
                }
            }
            *slot = None;

            let dir = system_dir()?;
            let env = super::w32tm_environment(&windows_dir()?, &dir);
            let job = Job::kill_on_close()?;
            let (exe, line) = super::w32tm_command(&dir);
            let exe_w = wide(&exe);
            let dir_w = wide(&dir);
            let mut line_w = wide(&line);
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            // SAFETY: NUL-terminated strings and a double-NUL-terminated
            // environment block that outlive the call; the command line
            // buffer is mutable as CreateProcessW requires. The program is
            // named by full path (no search), handles are not inherited, no
            // window is created, and it starts suspended so it is in its
            // job before it runs a single instruction.
            let started = unsafe {
                CreateProcessW(
                    PCWSTR(exe_w.as_ptr()),
                    Some(PWSTR(line_w.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                    Some(env.as_ptr().cast()),
                    PCWSTR(dir_w.as_ptr()),
                    &si,
                    &mut pi,
                )
            };
            if let Err(e) = started {
                return match crate::backend::real::os_err(&e) {
                    BackendError::Os(super::ERROR_FILE_NOT_FOUND) => Ok(Resync::Unavailable),
                    other => Err(other),
                };
            }
            let process = Process(pi.hProcess);
            let thread = Process(pi.hThread); // closed on every path below
            // SAFETY: valid job and process handles.
            let joined = unsafe { AssignProcessToJobObject(job.0, process.0) }.as_bool();
            // SAFETY: the suspended main thread of the process just started.
            if !joined || unsafe { ResumeThread(thread.0) } == u32::MAX {
                let e = last_error();
                // H10: if this `TerminateProcess` failed too, one suspended
                // `w32tm` would stay outside the job until reboot, never
                // having run a line. Not a realistic failure: the handle is
                // the full-access one `CreateProcessW` returned for our own
                // child, so its result is ignored.
                // SAFETY: the process handle has terminate access.
                unsafe {
                    let _ = TerminateProcess(process.0, 1);
                }
                return Err(e);
            }
            drop(thread);
            match super::wait_for_exit(|slice| process.poll(slice), wait)? {
                Some(code) => Ok(Resync::Exited(code)),
                None => {
                    *slot = Some(InFlight {
                        process,
                        _job: job,
                        started: Instant::now(),
                    });
                    Ok(Resync::StillRunning)
                }
            }
        }
    }

    #[cfg(test)]
    mod live {
        use super::*;
        use crate::backend::TimeBackend;
        use crate::backend::real::time::RealTime;

        /// Live, read-only: every read the handler makes works unelevated
        /// and the current zone is one the system lists.
        #[test]
        fn reads_work_unelevated() {
            let t = RealTime(Win32Time);
            let _ = t.auto_time().expect("auto time");
            let _ = t.auto_time_zone().expect("auto time zone");
            let z = t.time_zone().expect("time zone");
            assert!(z.zone.is_well_formed());
            assert!(t.zone_exists(&z.zone).expect("zone list"));
        }

        /// Live, query only: the Windows Time service's state and start
        /// type read unelevated. Never asks for a sync.
        #[test]
        fn time_service_reads_unelevated() {
            let s = Win32Time.time_service().expect("time service");
            assert_ne!(s, TimeService::Missing, "W32Time is part of Windows");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::backend::real::testkit::{self, Observe};
    use op_proto::{HelperError, Reply, Request};

    #[derive(Debug, Clone, PartialEq, Default)]
    struct Machine {
        sync_type: Option<String>,
        ntp_enabled: Option<u32>,
        tzauto: Option<u32>,
        zone: (String, bool),
        zones: Vec<String>,
        clock: Vec<Utc>,
        notified: u32,
        writes: u32,
        fail_next: Option<u32>,
        /// Fail the write that finds `writes == .0` with error `.1`.
        fail_at: Option<(u32, u32)>,
        /// The Windows Time service as `time_service` reports it.
        service: Option<TimeService>,
        /// What the next resync answers (`Exited(0)` if unset).
        resync_answer: Option<BResult<Resync>>,
        /// Every resync asked for, with the wait it was given.
        resyncs: Vec<std::time::Duration>,
    }

    #[derive(Clone)]
    struct FakeOs(Arc<Mutex<Machine>>);

    impl FakeOs {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Machine {
                sync_type: Some("NTP".into()),
                ntp_enabled: Some(1),
                tzauto: Some(START_MANUAL),
                zone: ("W. Europe Standard Time".into(), true),
                zones: vec![
                    "W. Europe Standard Time".into(),
                    "Tokyo Standard Time".into(),
                ],
                ..Default::default()
            })))
        }
        fn m(&self) -> std::sync::MutexGuard<'_, Machine> {
            self.0.lock().unwrap()
        }
        fn write(&self) -> BResult<()> {
            let mut m = self.m();
            if let Some(c) = m.fail_next.take() {
                return Err(BackendError::Os(c));
            }
            if let Some((at, c)) = m.fail_at
                && m.writes == at
            {
                m.fail_at = None;
                return Err(BackendError::Os(c));
            }
            m.writes += 1;
            Ok(())
        }
    }

    impl TimeOs for FakeOs {
        fn sync_type(&self) -> BResult<Option<String>> {
            Ok(self.m().sync_type.clone())
        }
        fn set_sync_type(&mut self, t: SyncType) -> BResult<()> {
            self.write()?;
            self.m().sync_type = Some(t.as_str().into());
            Ok(())
        }
        fn ntp_client_enabled(&self) -> BResult<Option<u32>> {
            Ok(self.m().ntp_enabled)
        }
        fn enable_ntp_client(&mut self) -> BResult<()> {
            self.write()?;
            self.m().ntp_enabled = Some(1);
            Ok(())
        }
        fn set_ntp_client(&mut self, value: Option<u32>) -> BResult<()> {
            self.write()?;
            self.m().ntp_enabled = value;
            Ok(())
        }
        fn notify_time_service(&mut self) {
            self.m().notified += 1;
        }
        fn tzauto_start(&self) -> BResult<Option<u32>> {
            Ok(self.m().tzauto)
        }
        fn set_tzauto_start(&mut self, start: TzAutoStart) -> BResult<()> {
            self.write()?;
            self.m().tzauto = Some(match start {
                TzAutoStart::Manual => START_MANUAL,
                TzAutoStart::Disabled => START_DISABLED,
            });
            Ok(())
        }
        fn current_zone(&self) -> BResult<(String, bool)> {
            Ok(self.m().zone.clone())
        }
        fn zone_exists(&self, key: &str) -> BResult<bool> {
            Ok(self.m().zones.iter().any(|z| z == key))
        }
        fn set_zone(&mut self, key: &str, auto_dst: bool) -> BResult<()> {
            self.write()?;
            self.m().zone = (key.into(), auto_dst);
            Ok(())
        }
        fn set_clock(&mut self, utc: Utc) -> BResult<()> {
            self.write()?;
            self.m().clock.push(utc);
            Ok(())
        }
        fn time_service(&self) -> BResult<TimeService> {
            Ok(self.m().service.unwrap_or(TimeService::Running))
        }
        fn resync(&mut self, wait: std::time::Duration) -> BResult<Resync> {
            let mut m = self.m();
            m.resyncs.push(wait);
            m.resync_answer.take().unwrap_or(Ok(Resync::Exited(0)))
        }
    }

    type State = (Option<String>, Option<u32>, Option<u32>, (String, bool));

    impl Observe for FakeOs {
        type State = State;
        fn state(&self) -> State {
            let m = self.m();
            (m.sync_type.clone(), m.ntp_enabled, m.tzauto, m.zone.clone())
        }
        fn writes(&self) -> u32 {
            self.m().writes
        }
    }

    fn rig(os: &FakeOs) -> crate::handler::Handler {
        testkit::handler(|b| b.time = Box::new(RealTime(os.clone())))
    }

    fn state(ty: &str, ntp: u32, tz: u32, zone: &str, dst: bool) -> State {
        (Some(ty.into()), Some(ntp), Some(tz), (zone.into(), dst))
    }

    const WEST: &str = "W. Europe Standard Time";
    const TOKYO: &str = "Tokyo Standard Time";

    fn auto_time(enabled: bool, expected_current: bool) -> Request {
        Request::SetAutoTime {
            enabled,
            expected_current,
        }
    }

    fn auto_zone(enabled: bool, expected_current: bool) -> Request {
        Request::SetAutoTimeZone {
            enabled,
            expected_current,
        }
    }

    fn zone(key: &str, auto_dst: bool, cur: &str, cur_dst: bool) -> Request {
        Request::SetTimeZone {
            setting: TimeZoneSetting {
                zone: TimeZoneId(key.into()),
                auto_dst,
            },
            expected_current: TimeZoneSetting {
                zone: TimeZoneId(cur.into()),
                auto_dst: cur_dst,
            },
        }
    }

    #[test]
    fn auto_time_off_matrix() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            auto_time(false, true),
            auto_time(false, false),
            None,
            state("NTP", 1, 3, WEST, true),
            state("NoSync", 1, 3, WEST, true),
        );
        // Apply, undo and redo each told the service to re-read.
        assert_eq!(os.m().notified, 3);
    }

    #[test]
    fn auto_time_on_matrix() {
        let os = FakeOs::new();
        os.m().sync_type = Some("NoSync".into());
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            auto_time(true, false),
            auto_time(true, true),
            None,
            state("NoSync", 1, 3, WEST, true),
            state("NTP", 1, 3, WEST, true),
        );
    }

    #[test]
    fn auto_time_on_enables_a_disabled_ntp_client() {
        let os = FakeOs::new();
        os.m().ntp_enabled = Some(0); // NTP but the client is off: reads off
        let mut h = rig(&os);
        assert!(matches!(
            testkit::send(&mut h, auto_time(true, false)),
            Ok(Reply::Applied { .. })
        ));
        assert_eq!(os.state(), state("NTP", 1, 3, WEST, true));
    }

    /// Item 8: `Type = NTP` with the client off reads "off"; turning it on
    /// and undoing puts back `Enabled = 0` (and an absent value), not 1.
    #[test]
    fn auto_time_undo_restores_both_raw_values() {
        for enabled in [Some(0), Some(7), None] {
            let os = FakeOs::new();
            os.m().ntp_enabled = enabled;
            let mut h = rig(&os);
            let before = os.state();
            let id = match testkit::send(&mut h, auto_time(true, false)) {
                Ok(Reply::Applied { journal_id, .. }) => journal_id,
                other => panic!("{other:?}"),
            };
            assert_eq!(os.state(), state("NTP", 1, 3, WEST, true));
            assert!(matches!(
                testkit::send(&mut h, Request::UndoMachineChange { journal_id: id }),
                Ok(Reply::Undone { .. })
            ));
            assert_eq!(os.state(), before, "undo from {enabled:?}");
            assert!(matches!(
                testkit::send(&mut h, Request::RedoMachineChange { journal_id: id }),
                Ok(Reply::Undone { .. })
            ));
            assert_eq!(os.state(), state("NTP", 1, 3, WEST, true));
        }
    }

    /// A damaged saved state is found before the undo is journalled.
    #[test]
    fn damaged_auto_time_state_is_refused_before_journalling() {
        let os = FakeOs::new();
        os.m().ntp_enabled = Some(0);
        let (mut h, j) = testkit::journalled(|b| b.time = Box::new(RealTime(os.clone())));
        let id = match testkit::send(&mut h, auto_time(true, false)) {
            Ok(Reply::Applied { journal_id, .. }) => journal_id,
            other => panic!("{other:?}"),
        };
        j.replace_payload(id, b"NT5DS\n1".to_vec());
        let (n, w) = (j.len(), os.writes());
        assert_eq!(
            testkit::send(&mut h, Request::UndoMachineChange { journal_id: id }),
            Err(HelperError::journal_unavailable())
        );
        assert_eq!((j.len(), os.writes()), (n, w));
    }

    #[test]
    fn auto_time_state_round_trips_and_rejects_junk() {
        for (ty, e) in [(SyncType::Ntp, Some(0)), (SyncType::NoSync, None)] {
            assert_eq!(decode_auto_time(&encode_auto_time(ty, e)), Some((ty, e)));
        }
        for junk in [&b""[..], b"NTP", b"NT5DS\n1", b"NTP\nx", b"\xff\n1"] {
            assert_eq!(decode_auto_time(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn domain_time_source_is_refused() {
        for source in ["NT5DS", "AllSync"] {
            for to in [true, false] {
                let os = FakeOs::new();
                os.m().sync_type = Some(source.into());
                let (mut h, j) = testkit::journalled(|b| b.time = Box::new(RealTime(os.clone())));
                testkit::refused_before_journal(&mut h, &j, &os, auto_time(to, false));
                assert_eq!(os.m().notified, 0);
            }
        }
    }

    /// Item 12: daylight saving off clears the transition dates and bias.
    #[test]
    fn dst_off_clears_the_rules_and_on_keeps_them() {
        use crate::backend::real::ffi::time::DYNAMIC_TIME_ZONE_INFORMATION;
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        zone.StandardDate.wMonth = 10;
        zone.DaylightDate.wMonth = 3;
        zone.DaylightBias = -60;
        let mut on = zone;
        dst_switch(&mut on, true);
        assert!(!on.DynamicDaylightTimeDisabled);
        assert_eq!(
            (
                on.StandardDate.wMonth,
                on.DaylightDate.wMonth,
                on.DaylightBias
            ),
            (10, 3, -60)
        );
        let mut off = zone;
        dst_switch(&mut off, false);
        assert!(off.DynamicDaylightTimeDisabled);
        assert_eq!(
            (
                off.StandardDate.wMonth,
                off.DaylightDate.wMonth,
                off.DaylightBias
            ),
            (0, 0, 0)
        );
    }

    #[test]
    fn auto_time_failure_half_way_is_aborted_and_reads_off() {
        let os = FakeOs::new();
        os.m().sync_type = Some("NoSync".into());
        os.m().ntp_enabled = Some(0);
        let mut h = rig(&os);
        // The client write succeeds, the type write after it fails.
        os.m().fail_at = Some((1, 5));
        let r = testkit::send(&mut h, auto_time(true, false));
        assert_eq!(
            r,
            Err(HelperError::Os {
                code: 5,
                record: op_proto::WriteRecord::Aborted { journal_id: 1 }
            })
        );
        assert!(
            !RealTime(os.clone()).auto_time().unwrap(),
            "still reads off"
        );
        assert_eq!(os.m().notified, 0);
    }

    #[test]
    fn auto_time_zone_matrix() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            auto_zone(false, true),
            auto_zone(false, false),
            None,
            state("NTP", 1, 3, WEST, true),
            state("NTP", 1, 4, WEST, true),
        );
    }

    #[test]
    fn auto_time_zone_with_an_automatic_start_is_refused() {
        let os = FakeOs::new();
        os.m().tzauto = Some(2);
        let (mut h, j) = testkit::journalled(|b| b.time = Box::new(RealTime(os.clone())));
        testkit::refused_before_journal(&mut h, &j, &os, auto_zone(false, true));
    }

    #[test]
    fn auto_time_zone_service_missing_is_an_os_error() {
        let os = FakeOs::new();
        os.m().tzauto = None;
        let mut h = rig(&os);
        testkit::fails_with(
            &mut h,
            &os,
            auto_zone(false, true),
            HelperError::Os {
                code: ERROR_SERVICE_DOES_NOT_EXIST,
                record: op_proto::WriteRecord::NotRecorded,
            },
        );
    }

    #[test]
    fn time_zone_matrix() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            zone(TOKYO, false, WEST, true),
            zone(TOKYO, false, WEST, false),
            Some(zone("Tokyo\\..\\x", false, WEST, true)),
            state("NTP", 1, 3, WEST, true),
            state("NTP", 1, 3, TOKYO, false),
        );
    }

    #[test]
    fn unknown_zone_is_not_found() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        testkit::fails_with(
            &mut h,
            &os,
            zone("Atlantis Standard Time", true, WEST, true),
            HelperError::not_found("time zone"),
        );
    }

    #[test]
    fn write_failures_map_to_os_errors() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        use op_proto::WriteRecord;
        // Each journalled write is closed as aborted under its own id; the
        // clock set is an action, never journalled.
        for (req, record) in [
            (
                auto_time(false, true),
                WriteRecord::Aborted { journal_id: 1 },
            ),
            (
                auto_zone(false, true),
                WriteRecord::Aborted { journal_id: 2 },
            ),
            (
                zone(TOKYO, true, WEST, true),
                WriteRecord::Aborted { journal_id: 3 },
            ),
            (
                Request::SetSystemTime {
                    unix_seconds: 1_700_000_000,
                },
                WriteRecord::NotRecorded,
            ),
        ] {
            os.m().fail_next = Some(1314); // ERROR_PRIVILEGE_NOT_HELD
            testkit::fails_with(&mut h, &os, req, HelperError::Os { code: 1314, record });
        }
    }

    #[test]
    fn set_system_time_converts_and_is_not_journalled() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        let r = testkit::send(
            &mut h,
            Request::SetSystemTime {
                unix_seconds: 1_700_000_000,
            },
        );
        assert_eq!(r, Ok(Reply::Done));
        assert_eq!(
            os.m().clock,
            vec![Utc {
                year: 2023,
                month: 11,
                day_of_week: 2,
                day: 14,
                hour: 22,
                minute: 13,
                second: 20,
            }]
        );
        let r = testkit::send(
            &mut h,
            Request::SetSystemTime {
                unix_seconds: MAX_SYSTEM_TIME + 1,
            },
        );
        assert!(matches!(r, Err(HelperError::InvalidParameter { .. })));
        assert_eq!(os.m().clock.len(), 1);
        // The backend re-checks the range on its own.
        assert_eq!(
            RealTime(os.clone()).set_system_time(0),
            Err(BackendError::Os(ERROR_INVALID_PARAMETER))
        );
    }

    /// Sends `SyncTimeNow` with the service in `service` and the resync
    /// answering `answer`; returns the reply and how many resyncs were
    /// asked for. Asserts nothing was written or journalled either way.
    fn sync(service: TimeService, answer: BResult<Resync>) -> (Result<Reply, HelperError>, usize) {
        let os = FakeOs::new();
        os.m().service = Some(service);
        os.m().resync_answer = Some(answer);
        let (mut h, journal) = testkit::journalled(|b| b.time = Box::new(RealTime(os.clone())));
        let before = os.state();
        let r = testkit::send(&mut h, Request::SyncTimeNow);
        assert_eq!(os.state(), before, "a sync changed a setting");
        assert_eq!(os.writes(), 0, "a sync wrote");
        assert_eq!(journal.len(), 0, "a sync was journalled");
        let asked = os.m().resyncs.len();
        (r, asked)
    }

    fn refused_with(r: Result<Reply, HelperError>, words: &str) {
        match r {
            Err(HelperError::PolicyDenied { reason }) => {
                assert!(reason.contains(words), "{reason}")
            }
            other => panic!("expected a refusal saying {words:?}, got {other:?}"),
        }
    }

    #[test]
    fn sync_now_asks_the_running_service_and_waits_a_bounded_time() {
        let os = FakeOs::new();
        let mut h = rig(&os);
        assert_eq!(testkit::send(&mut h, Request::SyncTimeNow), Ok(Reply::Done));
        assert_eq!(os.m().resyncs, vec![SYNC_WAIT]);
        assert!(SYNC_WAIT < op_proto::REQUEST_HARD_TIMEOUT);
    }

    /// The program comes from the system directory, by full path, with the
    /// one fixed argument; nothing else can reach the command line.
    #[test]
    fn the_command_is_the_system_w32tm_with_fixed_arguments() {
        let (exe, line) = w32tm_command(r"C:\Windows\system32");
        assert_eq!(exe, r"C:\Windows\system32\w32tm.exe");
        assert_eq!(line, r#""C:\Windows\system32\w32tm.exe" /resync"#);
        let (exe, _) = w32tm_command(r"D:\Win\System32\");
        assert_eq!(exe, r"D:\Win\System32\w32tm.exe");
    }

    /// `w32tm` gets a fixed environment from the two folders alone:
    /// nothing of the helper's own (`PATH`, `windir`, `__COMPAT_LAYER`, ...)
    /// can reach it.
    #[test]
    fn the_w32tm_environment_is_built_from_the_windows_folders_alone() {
        let block = w32tm_environment(r"C:\WINDOWS\", r"C:\WINDOWS\system32");
        assert_eq!(block[block.len() - 2..], [0, 0], "double NUL at the end");
        let text = String::from_utf16(&block[..block.len() - 1]).unwrap();
        let entries: Vec<&str> = text.split_terminator('\0').collect();
        assert_eq!(
            entries,
            [
                r"PATH=C:\WINDOWS\system32",
                "SystemDrive=C:",
                r"SystemRoot=C:\WINDOWS",
                r"TEMP=C:\WINDOWS\Temp",
                r"TMP=C:\WINDOWS\Temp",
                r"windir=C:\WINDOWS",
            ]
        );
        // Sorted by name ignoring case, as CreateProcessW expects.
        let names: Vec<String> = entries
            .iter()
            .map(|e| e.split('=').next().unwrap().to_ascii_uppercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn sync_now_never_starts_or_changes_the_service() {
        let (r, asked) = sync(TimeService::Stopped, Ok(Resync::Exited(0)));
        refused_with(r, "not running");
        assert_eq!(asked, 0, "asked a stopped service");
        let (r, asked) = sync(TimeService::Disabled, Ok(Resync::Exited(0)));
        refused_with(r, "disabled");
        assert_eq!(asked, 0, "asked a disabled service");
        let (r, asked) = sync(TimeService::Missing, Ok(Resync::Exited(0)));
        assert_eq!(r, Err(HelperError::Unsupported));
        assert_eq!(asked, 0);
    }

    #[test]
    fn sync_now_maps_w32tm_exit_codes() {
        // The service stopped between the check and the run: as a bare
        // Win32 code or as an HRESULT.
        for code in [
            ERROR_SERVICE_NOT_ACTIVE,
            0x8007_0000 | ERROR_SERVICE_NOT_ACTIVE,
            0x8007_0000 | RPC_S_UNKNOWN_IF,
            0x8007_0000 | RPC_S_SERVER_UNAVAILABLE,
            0x8007_0000 | EPT_S_NOT_REGISTERED,
        ] {
            let (r, _) = sync(TimeService::Running, Ok(Resync::Exited(code)));
            refused_with(r, "not running");
        }
        let (r, _) = sync(TimeService::Running, Ok(Resync::Exited(0x8007_05B4)));
        refused_with(r, "no time from its time server");
        // Anything else is its Win32 code, with no record.
        for (code, win32) in [(0x8007_0005, 5), (5, 5), (0xC000_0005, 0xC000_0005)] {
            let (r, _) = sync(TimeService::Running, Ok(Resync::Exited(code)));
            assert_eq!(
                r,
                Err(HelperError::Os {
                    code: win32,
                    record: op_proto::WriteRecord::NotRecorded
                })
            );
        }
    }

    /// The bounded wait itself, with a poll the test controls (no process).
    #[test]
    fn the_wait_is_bounded_and_returns_the_exit_code() {
        use std::time::{Duration, Instant};
        let mut polls = 0;
        let r = wait_for_exit(
            |_| {
                polls += 1;
                Ok((polls == 3).then_some(7))
            },
            Duration::from_secs(5),
        );
        assert_eq!(r, Ok(Some(7)));
        assert_eq!(polls, 3);

        let t = Instant::now();
        let mut slices = Vec::new();
        let r = wait_for_exit(
            |slice| {
                slices.push(slice);
                std::thread::sleep(slice);
                Ok(None)
            },
            Duration::from_millis(120),
        );
        assert_eq!(r, Ok(None));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(slices.iter().all(|s| *s <= Duration::from_millis(50)));

        let r = wait_for_exit(|_| Err(BackendError::Os(6)), Duration::from_secs(5));
        assert_eq!(r, Err(BackendError::Os(6)));
    }

    /// The UI's exit ends the wait at once.
    #[test]
    fn the_wait_ends_when_the_ui_has_gone() {
        use std::time::{Duration, Instant};
        crate::wait::set_ui_gone_on_this_thread(true);
        let t = Instant::now();
        let r = wait_for_exit(|_| Ok(None), Duration::from_secs(30));
        crate::wait::set_ui_gone_on_this_thread(false);
        assert_eq!(r, Ok(None));
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    /// Not finished in time: never "done". A second sync while the first
    /// still runs starts nothing.
    #[test]
    fn a_sync_still_running_is_not_reported_done_and_a_second_is_refused() {
        let (r, asked) = sync(TimeService::Running, Ok(Resync::StillRunning));
        assert_eq!(r, Ok(Reply::Requested));
        assert_eq!(asked, 1);
        let (r, _) = sync(TimeService::Running, Ok(Resync::AlreadyRunning));
        refused_with(r, "still running");
        let (r, _) = sync(TimeService::Running, Ok(Resync::Unavailable));
        assert_eq!(r, Err(HelperError::Unsupported));
    }

    #[test]
    fn sync_types() {
        assert_eq!(SyncType::parse("ntp"), Some(SyncType::Ntp));
        assert_eq!(SyncType::parse("NoSync"), Some(SyncType::NoSync));
        assert_eq!(SyncType::parse("NT5DS"), None);
        assert_eq!(SyncType::parse(""), None);
    }

    #[test]
    fn unix_to_utc() {
        let d = |s| utc_from_unix(s).unwrap();
        let u = d(0);
        assert_eq!((u.year, u.month, u.day, u.day_of_week), (1970, 1, 1, 4));
        let u = d(MIN_SYSTEM_TIME);
        assert_eq!((u.year, u.month, u.day, u.day_of_week), (2020, 1, 1, 3));
        let u = d(MAX_SYSTEM_TIME);
        assert_eq!((u.year, u.month, u.day, u.day_of_week), (2100, 1, 1, 5));
        // A leap day, and the last second before midnight.
        let u = d(951_782_400 + 86_399);
        assert_eq!(
            (
                u.year,
                u.month,
                u.day,
                u.day_of_week,
                u.hour,
                u.minute,
                u.second
            ),
            (2000, 2, 29, 2, 23, 59, 59)
        );
        assert_eq!(utc_from_unix(-1), None);
    }
}
