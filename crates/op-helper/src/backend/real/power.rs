//! The real power backend: hibernation, Fast Startup and the allowlisted
//! power-plan values.
//!
//! The logic ([`RealPower`]) is generic over [`PowerOs`], the handful of
//! system calls it needs; [`Win32Power`] makes them for real and the tests
//! use a fake. What the helper reads is exactly what the UI reads
//! (`op-win/src/power/real.rs`), so the handler's compare-and-set passes for
//! an unchanged machine:
//!
//! * hibernation is on when `SYSTEM_POWER_CAPABILITIES` reports both
//!   `SystemS4` and `HiberFilePresent`;
//! * Fast Startup is on when `HiberbootEnabled` under
//!   `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Power` is
//!   non-zero. An absent value is reported as `ERROR_FILE_NOT_FOUND`, the
//!   same "cannot tell" the UI shows, so nothing is changed on a guess.
//!
//! Allowlisted plan settings (`SetPowerSetting`, `op_proto::
//! POWER_SETTING_ALLOWLIST`) go through the documented power API, as the UI
//! does (`docs/research/api-power-system.md`, section 3):
//!
//! * a request may name only a plan in Windows' own list of plans at that
//!   moment (`PowerEnumerate(ACCESS_SCHEME)`): any other GUID, a hidden or
//!   sentinel one included, reads as not found and is never written;
//! * a value is `PowerReadACValueIndex` / `PowerReadDCValueIndex` on the
//!   request's plan; `ERROR_FILE_NOT_FOUND` (no such plan or setting) reads
//!   as `None`, which the handler reports as not found;
//! * the range is the one Windows reports: `PowerReadValueMin/Max/
//!   Increment` for a range setting (timeouts, percentages), and the lowest
//!   to highest of `PowerReadPossibleValue` for a list setting (actions,
//!   boost mode). The handler checks every write against it, undo
//!   included; `op_proto` separately limits what a new request may set;
//! * a write is `PowerWriteACValueIndex` / `PowerWriteDCValueIndex`, then
//!   `PowerSetActiveScheme` on the same plan if it is the active one, the
//!   documented step that makes the new value take effect. Writing never
//!   changes which plan is active.

use crate::backend::{BResult, BackendError, PowerBackend, PowerRange};
use op_proto::{Guid, PowerSettingId, PowerSource};

/// `ERROR_FILE_NOT_FOUND`.
const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `ERROR_INVALID_DATA`: a range or value list Windows reports that makes
/// no sense (minimum above maximum, no values at all).
const ERROR_INVALID_DATA: u32 = 13;

/// What the capability query says about hibernation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HiberCaps {
    /// `SystemS4`: the platform can hibernate.
    pub s4: bool,
    /// `HiberFilePresent`: hibernation is turned on (`hiberfil.sys` exists).
    pub hiber_file: bool,
}

/// The system calls the power backend makes.
pub trait PowerOs: Send {
    fn hiber_caps(&self) -> BResult<HiberCaps>;
    /// `CallNtPowerInformation(SystemReserveHiberFile, on)`.
    fn reserve_hiberfile(&mut self, on: bool) -> BResult<()>;
    /// The raw `HiberbootEnabled` DWORD; `None` if absent or not a DWORD.
    fn hiberboot(&self) -> BResult<Option<u32>>;
    fn set_hiberboot(&mut self, value: u32) -> BResult<()>;

    /// One index of a plan setting; `None` if the plan or the setting does
    /// not exist (`ERROR_FILE_NOT_FOUND`).
    fn read_index(
        &self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
    ) -> BResult<Option<u32>>;
    fn write_index(
        &mut self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        value: u32,
    ) -> BResult<()>;
    /// `PowerReadValueMin/Max/Increment`; `None` for a setting that is a
    /// list of values rather than a range.
    fn value_range(&self, setting: PowerSettingId) -> BResult<Option<PowerRange>>;
    /// The numeric values of a list setting, in Windows' order (empty for a
    /// range setting).
    fn possible_values(&self, setting: PowerSettingId) -> BResult<Vec<u32>>;
    fn active_scheme(&self) -> BResult<Guid>;
    /// The plans Windows lists (`PowerEnumerate(ACCESS_SCHEME)`).
    fn schemes(&self) -> BResult<Vec<Guid>>;
    /// `PowerSetActiveScheme`: re-applies `scheme` (always the plan that is
    /// already active; see [`RealPower::set_power_value`]).
    fn reapply_scheme(&mut self, scheme: Guid) -> BResult<()>;
}

/// The power backend's logic over an OS layer.
pub struct RealPower<O = Win32Power>(pub O);

impl<O: PowerOs> PowerBackend for RealPower<O> {
    fn hibernation(&self) -> BResult<bool> {
        let c = self.0.hiber_caps()?;
        Ok(c.s4 && c.hiber_file)
    }

    /// Turns hibernation on or off: `CallNtPowerInformation(
    /// SystemReserveHiberFile)` creates or deletes `hiberfil.sys` (the API
    /// behind `powercfg /hibernate`). Undo makes the opposite call. Turning
    /// it back on recreates the file at Windows' default size and type, so
    /// a custom `/size` or `/type reduced` set outside OxidePanel is not
    /// restored. Fast Startup depends on hibernation; Windows itself
    /// disables Fast Startup while hibernation is off.
    fn set_hibernation(&mut self, enabled: bool) -> BResult<()> {
        self.0.reserve_hiberfile(enabled)
    }

    fn fast_startup(&self) -> BResult<bool> {
        match self.0.hiberboot()? {
            Some(v) => Ok(v != 0),
            None => Err(BackendError::Os(ERROR_FILE_NOT_FOUND)),
        }
    }

    /// Writes `HiberbootEnabled` as 1 or 0 (what Control Panel's "Turn on
    /// fast startup" box writes). Takes effect at the next shutdown. Undo
    /// writes the previous 0 or 1; any other non-zero value Windows may
    /// have stored reads as "on" and is restored as 1.
    fn set_fast_startup(&mut self, enabled: bool) -> BResult<()> {
        self.0.set_hiberboot(u32::from(enabled))
    }

    fn power_value(
        &self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
    ) -> BResult<Option<u32>> {
        if !self.0.schemes()?.contains(&scheme) {
            return Ok(None); // not a plan Windows lists: not found
        }
        self.0.read_index(scheme, setting, source)
    }

    /// The range Windows reports for the setting, so that undo can put back
    /// any value Windows itself accepts, even one outside what a new
    /// request may set.
    fn power_range(&self, setting: PowerSettingId) -> BResult<PowerRange> {
        if let Some(r) = self.0.value_range(setting)? {
            if r.min > r.max {
                return Err(BackendError::Os(ERROR_INVALID_DATA));
            }
            return Ok(r);
        }
        let values = self.0.possible_values(setting)?;
        match (values.iter().min(), values.iter().max()) {
            (Some(&min), Some(&max)) => Ok(PowerRange {
                min,
                max,
                increment: 1,
            }),
            _ => Err(BackendError::Os(ERROR_INVALID_DATA)),
        }
    }

    /// Writes one index, then re-applies the plan if it is the active one
    /// (Windows applies a changed value of the active plan only then). The
    /// active plan is read, never changed: re-applying it is the documented
    /// "make this value take effect" step. A failed re-apply is returned
    /// after the value was written; the handler then reads the value back
    /// and records what it finds. The plan must still be one Windows lists.
    /// The active plan is read, then re-applied: if another program
    /// switches plans in the microseconds between, this re-applies the one
    /// that was active, an unrequested switch it does not journal. Accepted
    /// for its size; the window is too short to close without a lock
    /// Windows does not offer.
    fn set_power_value(
        &mut self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        value: u32,
    ) -> BResult<()> {
        if !self.0.schemes()?.contains(&scheme) {
            return Err(BackendError::Os(ERROR_FILE_NOT_FOUND));
        }
        self.0.write_index(scheme, setting, source, value)?;
        if self.0.active_scheme()? == scheme {
            self.0.reapply_scheme(scheme)?;
        }
        Ok(())
    }
}

/// An `NTSTATUS` as the HRESULT `HRESULT_FROM_NT` makes of it, so it
/// cannot be mistaken for a Win32 error code.
pub fn nt_code(status: i32) -> u32 {
    (status as u32) | 0x1000_0000
}

/// The real OS layer. **Writes change the machine; never called by tests.**
#[cfg(windows)]
pub struct Win32Power;

#[cfg(windows)]
mod win32 {
    use super::{BResult, BackendError, HiberCaps, PowerOs, PowerRange, Win32Power, nt_code};
    use crate::backend::real::ffi::power::{
        self as p, CallNtPowerInformation, SYSTEM_POWER_CAPABILITIES, SystemPowerCapabilities,
        SystemReserveHiberFile,
    };
    use crate::backend::real::net_win32::win_guid;
    use crate::backend::real::privilege;
    use crate::backend::real::reg::{self, Key, View};
    use op_proto::{Guid, PowerSettingId, PowerSource};
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::SE_CREATE_PAGEFILE_NAME;
    use windows::core::GUID;

    const POWER_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Power";
    const REG_DWORD: u32 = 4;

    impl PowerOs for Win32Power {
        fn hiber_caps(&self) -> BResult<HiberCaps> {
            let mut c = SYSTEM_POWER_CAPABILITIES::default();
            // SAFETY: the output buffer is exactly the structure's size.
            let st = unsafe {
                CallNtPowerInformation(
                    SystemPowerCapabilities,
                    std::ptr::null(),
                    0,
                    (&mut c as *mut SYSTEM_POWER_CAPABILITIES).cast(),
                    size_of::<SYSTEM_POWER_CAPABILITIES>() as u32,
                )
            };
            if st != 0 {
                return Err(BackendError::Os(nt_code(st)));
            }
            Ok(HiberCaps {
                s4: c.SystemS4,
                hiber_file: c.HiberFilePresent,
            })
        }

        fn reserve_hiberfile(&mut self, on: bool) -> BResult<()> {
            // Reserving or freeing the file needs SeCreatePagefilePrivilege,
            // which an administrator holds but has disabled.
            let _p = privilege::Enabled::new(SE_CREATE_PAGEFILE_NAME)?;
            let flag = u8::from(on); // BOOLEAN
            // SAFETY: a one-byte BOOLEAN input; no output.
            let st = unsafe {
                CallNtPowerInformation(
                    SystemReserveHiberFile,
                    (&flag as *const u8).cast(),
                    1,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if st != 0 {
                return Err(BackendError::Os(nt_code(st)));
            }
            Ok(())
        }

        fn hiberboot(&self) -> BResult<Option<u32>> {
            reg::read_dword(POWER_KEY, View::Native64, "HiberbootEnabled")
        }

        fn set_hiberboot(&mut self, value: u32) -> BResult<()> {
            let key = Key::open(POWER_KEY, View::Native64, true)?
                .ok_or(BackendError::Os(super::ERROR_FILE_NOT_FOUND))?;
            key.set("HiberbootEnabled", REG_DWORD, &value.to_le_bytes())
        }

        fn read_index(
            &self,
            scheme: Guid,
            setting: PowerSettingId,
            source: PowerSource,
        ) -> BResult<Option<u32>> {
            let (sc, sub, set) = (win_guid(&scheme), sub_guid(&setting), set_guid(&setting));
            let mut v = 0u32;
            let read = match source {
                PowerSource::Ac => p::PowerReadACValueIndex,
                PowerSource::Dc => p::PowerReadDCValueIndex,
            };
            // SAFETY: the GUIDs and the out value live across the call; a
            // null root key means the system's power store.
            let rc = unsafe { read(std::ptr::null_mut(), &sc, &sub, &set, &mut v) };
            match rc {
                0 => Ok(Some(v)),
                super::ERROR_FILE_NOT_FOUND => Ok(None),
                code => Err(BackendError::Os(code)),
            }
        }

        fn write_index(
            &mut self,
            scheme: Guid,
            setting: PowerSettingId,
            source: PowerSource,
            value: u32,
        ) -> BResult<()> {
            let (sc, sub, set) = (win_guid(&scheme), sub_guid(&setting), set_guid(&setting));
            let write = match source {
                PowerSource::Ac => p::PowerWriteACValueIndex,
                PowerSource::Dc => p::PowerWriteDCValueIndex,
            };
            // SAFETY: the GUIDs live across the call; null root key as above.
            werr(unsafe { write(std::ptr::null_mut(), &sc, &sub, &set, value) })
        }

        fn value_range(&self, setting: PowerSettingId) -> BResult<Option<PowerRange>> {
            let (sub, set) = (sub_guid(&setting), set_guid(&setting));
            let (mut min, mut max, mut inc) = (0u32, 0u32, 0u32);
            // SAFETY: the GUIDs and out values live across each call.
            let rc = unsafe { p::PowerReadValueMin(std::ptr::null_mut(), &sub, &set, &mut min) };
            if rc == super::ERROR_FILE_NOT_FOUND {
                // A list setting has no minimum.
                return Ok(None);
            }
            werr(rc)?;
            // SAFETY: as above.
            werr(unsafe { p::PowerReadValueMax(std::ptr::null_mut(), &sub, &set, &mut max) })?;
            // SAFETY: as above.
            werr(unsafe {
                p::PowerReadValueIncrement(std::ptr::null_mut(), &sub, &set, &mut inc)
            })?;
            Ok(Some(PowerRange {
                min,
                max,
                increment: inc,
            }))
        }

        fn possible_values(&self, setting: PowerSettingId) -> BResult<Vec<u32>> {
            let (sub, set) = (sub_guid(&setting), set_guid(&setting));
            let mut out = Vec::new();
            // A list setting has a handful of values; the bound only stops
            // a misbehaving store.
            for index in 0..64u32 {
                let mut ty = 0u32;
                let mut buf = [0u8; 4];
                let mut size = buf.len() as u32;
                // SAFETY: `buf` holds `size` bytes; the GUIDs and out values
                // live across the call.
                let rc = unsafe {
                    p::PowerReadPossibleValue(
                        std::ptr::null_mut(),
                        &sub,
                        &set,
                        &mut ty,
                        index,
                        buf.as_mut_ptr(),
                        &mut size,
                    )
                };
                match rc {
                    0 if ty == REG_DWORD && size == 4 => out.push(u32::from_le_bytes(buf)),
                    0 => return Err(BackendError::Os(super::ERROR_INVALID_DATA)),
                    super::ERROR_FILE_NOT_FOUND => break,
                    code => return Err(BackendError::Os(code)),
                }
            }
            Ok(out)
        }

        fn active_scheme(&self) -> BResult<Guid> {
            let mut g: *mut GUID = std::ptr::null_mut();
            // SAFETY: the out pointer receives a LocalAlloc'd GUID, freed
            // below.
            werr(unsafe { p::PowerGetActiveScheme(std::ptr::null_mut(), &mut g) })?;
            if g.is_null() {
                return Err(BackendError::Os(super::ERROR_INVALID_DATA));
            }
            // SAFETY: `g` points to a GUID the call allocated.
            let v = unsafe { *g };
            // SAFETY: allocated by PowerGetActiveScheme with LocalAlloc.
            unsafe {
                LocalFree(Some(HLOCAL(g.cast())));
            }
            Ok(Guid::from_u128(v.to_u128()))
        }

        fn schemes(&self) -> BResult<Vec<Guid>> {
            let mut out = Vec::new();
            for index in 0..1024u32 {
                let mut buf = [0u8; 16];
                let mut size = buf.len() as u32;
                // SAFETY: `buf` holds `size` bytes; null scheme and subgroup
                // ask for the list of plans.
                let rc = unsafe {
                    p::PowerEnumerate(
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        std::ptr::null(),
                        p::ACCESS_SCHEME,
                        index,
                        buf.as_mut_ptr(),
                        &mut size,
                    )
                };
                match rc {
                    // `Guid` holds a GUID's bytes in memory order.
                    0 if size == 16 => out.push(Guid(buf)),
                    0 => return Err(BackendError::Os(super::ERROR_INVALID_DATA)),
                    p::ERROR_NO_MORE_ITEMS => return Ok(out),
                    code => return Err(BackendError::Os(code)),
                }
            }
            Err(BackendError::Os(super::ERROR_INVALID_DATA))
        }

        fn reapply_scheme(&mut self, scheme: Guid) -> BResult<()> {
            let g = win_guid(&scheme);
            // SAFETY: the GUID lives across the call.
            werr(unsafe { p::PowerSetActiveScheme(std::ptr::null_mut(), &g) })
        }
    }

    fn werr(rc: u32) -> BResult<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(BackendError::Os(rc))
        }
    }

    fn sub_guid(s: &PowerSettingId) -> GUID {
        win_guid(&s.subgroup)
    }

    fn set_guid(s: &PowerSettingId) -> GUID {
        win_guid(&s.setting)
    }

    #[cfg(test)]
    mod live {
        use super::*;

        /// Live, read-only.
        #[test]
        fn reads_work_unelevated() {
            let p = Win32Power;
            p.hiber_caps().expect("capability query");
            p.hiberboot().expect("registry read");
        }

        /// Live, read-only: every allowlisted setting has a value on the
        /// active plan, and a range the handler can check against (from
        /// the min/max for a range setting, from the value list for a list
        /// setting). Nothing is written.
        #[test]
        fn allowlisted_settings_read_on_the_active_plan() {
            let os = Win32Power;
            let scheme = os.active_scheme().expect("active plan");
            let listed = os.schemes().expect("plan list");
            assert!(listed.contains(&scheme), "the active plan is listed");
            let real = super::super::RealPower(Win32Power);
            for a in op_proto::POWER_SETTING_ALLOWLIST {
                for source in [PowerSource::Ac, PowerSource::Dc] {
                    // A PC may lack a setting (no disk idle, no USB hub
                    // driver); then it reads as absent, not as an error.
                    let v = os.read_index(scheme, a.id, source);
                    assert!(v.is_ok(), "{} {source:?}: {v:?}", a.name);
                }
                if os
                    .read_index(scheme, a.id, PowerSource::Ac)
                    .unwrap()
                    .is_some()
                {
                    let r = crate::backend::PowerBackend::power_range(&real, a.id);
                    assert!(r.is_ok(), "{}: {r:?}", a.name);
                }
            }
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
        caps: HiberCaps,
        hiberboot: Option<u32>,
        writes: u32,
        fail_next: Option<u32>,
    }

    #[derive(Clone, Default)]
    struct FakeOs(Arc<Mutex<Machine>>);

    impl FakeOs {
        fn with(caps: HiberCaps, hiberboot: Option<u32>) -> Self {
            Self(Arc::new(Mutex::new(Machine {
                caps,
                hiberboot,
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
            m.writes += 1;
            Ok(())
        }
    }

    impl PowerOs for FakeOs {
        fn hiber_caps(&self) -> BResult<HiberCaps> {
            Ok(self.m().caps)
        }
        fn reserve_hiberfile(&mut self, on: bool) -> BResult<()> {
            self.write()?;
            self.m().caps.hiber_file = on;
            Ok(())
        }
        fn hiberboot(&self) -> BResult<Option<u32>> {
            Ok(self.m().hiberboot)
        }
        fn set_hiberboot(&mut self, value: u32) -> BResult<()> {
            self.write()?;
            self.m().hiberboot = Some(value);
            Ok(())
        }
        // Plan settings are [`PlanOs`]'s part; these tests have none.
        fn read_index(&self, _: Guid, _: PowerSettingId, _: PowerSource) -> BResult<Option<u32>> {
            Ok(None)
        }
        fn write_index(
            &mut self,
            _: Guid,
            _: PowerSettingId,
            _: PowerSource,
            _: u32,
        ) -> BResult<()> {
            unreachable!("no plan settings here")
        }
        fn value_range(&self, _: PowerSettingId) -> BResult<Option<PowerRange>> {
            Ok(None)
        }
        fn possible_values(&self, _: PowerSettingId) -> BResult<Vec<u32>> {
            Ok(Vec::new())
        }
        fn active_scheme(&self) -> BResult<Guid> {
            unreachable!("no plan settings here")
        }
        fn schemes(&self) -> BResult<Vec<Guid>> {
            Ok(Vec::new())
        }
        fn reapply_scheme(&mut self, _: Guid) -> BResult<()> {
            unreachable!("no plan settings here")
        }
    }

    impl Observe for FakeOs {
        type State = (HiberCaps, Option<u32>);
        fn state(&self) -> Self::State {
            let m = self.m();
            (m.caps, m.hiberboot)
        }
        fn writes(&self) -> u32 {
            self.m().writes
        }
    }

    const ON: HiberCaps = HiberCaps {
        s4: true,
        hiber_file: true,
    };
    const OFF: HiberCaps = HiberCaps {
        s4: true,
        hiber_file: false,
    };

    fn rig(os: &FakeOs) -> crate::handler::Handler {
        testkit::handler(|b| b.power = Box::new(RealPower(os.clone())))
    }

    fn hib(enabled: bool, expected_current: bool) -> Request {
        Request::SetHibernation {
            enabled,
            expected_current,
        }
    }

    fn fast(enabled: bool, expected_current: bool) -> Request {
        Request::SetFastStartup {
            enabled,
            expected_current,
        }
    }

    #[test]
    fn hibernation_matrix() {
        let os = FakeOs::with(ON, Some(1));
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            hib(false, true),
            hib(false, false),
            None, // both fields are plain booleans: nothing to get wrong
            (ON, Some(1)),
            (OFF, Some(1)),
        );
    }

    #[test]
    fn hibernation_needs_s4_and_the_file() {
        // No S4 (some VMs): read as off even if a stale file is present.
        let os = FakeOs::with(
            HiberCaps {
                s4: false,
                hiber_file: true,
            },
            Some(0),
        );
        assert!(!RealPower(os).hibernation().unwrap());
    }

    #[test]
    fn fast_startup_matrix() {
        let os = FakeOs::with(ON, Some(0));
        let mut h = rig(&os);
        testkit::matrix(
            &mut h,
            &os,
            fast(true, false),
            fast(true, true),
            None,
            (ON, Some(0)),
            (ON, Some(1)),
        );
    }

    #[test]
    fn absent_hiberboot_is_not_guessed() {
        let os = FakeOs::with(ON, None);
        let mut h = rig(&os);
        testkit::fails_with(
            &mut h,
            &os,
            fast(true, false),
            HelperError::Os {
                code: 2,
                record: op_proto::WriteRecord::NotRecorded,
            },
        );
    }

    #[test]
    fn write_failures_map_to_os_errors() {
        let os = FakeOs::with(ON, Some(1));
        let mut h = rig(&os);
        // STATUS_PRIVILEGE_NOT_HELD as the OS layer reports it.
        let code = nt_code(0xC000_0061_u32 as i32);
        os.m().fail_next = Some(code);
        testkit::fails_with(
            &mut h,
            &os,
            hib(false, true),
            HelperError::Os {
                code,
                record: op_proto::WriteRecord::Aborted { journal_id: 1 },
            },
        );
        os.m().fail_next = Some(5);
        testkit::fails_with(
            &mut h,
            &os,
            fast(false, true),
            HelperError::Os {
                code: 5,
                record: op_proto::WriteRecord::Aborted { journal_id: 2 },
            },
        );
    }

    // ------------------------------------------------- plan settings

    use std::collections::{BTreeMap, HashMap};

    type Key = ([u8; 16], [u8; 16], [u8; 16], bool);

    /// A power store: plan setting values, Windows' ranges and value lists,
    /// the active plan, and every re-apply.
    #[derive(Default)]
    struct Plans {
        values: BTreeMap<Key, u32>,
        ranges: HashMap<PowerSettingId, PowerRange>,
        lists: HashMap<PowerSettingId, Vec<u32>>,
        active: Option<Guid>,
        reapplied: Vec<Guid>,
        writes: u32,
        fail_reapply: Option<u32>,
        /// Plans that hold values but that Windows does not list.
        unlisted: Vec<Guid>,
    }

    #[derive(Clone, Default)]
    struct PlanOs(Arc<Mutex<Plans>>);

    fn key(scheme: Guid, setting: PowerSettingId, source: PowerSource) -> Key {
        (
            scheme.0,
            setting.subgroup.0,
            setting.setting.0,
            source == PowerSource::Ac,
        )
    }

    impl PlanOs {
        fn m(&self) -> std::sync::MutexGuard<'_, Plans> {
            self.0.lock().unwrap()
        }
    }

    impl PowerOs for PlanOs {
        fn hiber_caps(&self) -> BResult<HiberCaps> {
            Ok(ON)
        }
        fn reserve_hiberfile(&mut self, _: bool) -> BResult<()> {
            unreachable!("not part of these tests")
        }
        fn hiberboot(&self) -> BResult<Option<u32>> {
            Ok(Some(0))
        }
        fn set_hiberboot(&mut self, _: u32) -> BResult<()> {
            unreachable!("not part of these tests")
        }
        fn read_index(
            &self,
            scheme: Guid,
            setting: PowerSettingId,
            source: PowerSource,
        ) -> BResult<Option<u32>> {
            Ok(self.m().values.get(&key(scheme, setting, source)).copied())
        }
        fn write_index(
            &mut self,
            scheme: Guid,
            setting: PowerSettingId,
            source: PowerSource,
            value: u32,
        ) -> BResult<()> {
            let mut m = self.m();
            let k = key(scheme, setting, source);
            if !m.values.contains_key(&k) {
                return Err(BackendError::Os(ERROR_FILE_NOT_FOUND));
            }
            m.writes += 1;
            m.values.insert(k, value);
            Ok(())
        }
        fn value_range(&self, setting: PowerSettingId) -> BResult<Option<PowerRange>> {
            Ok(self.m().ranges.get(&setting).copied())
        }
        fn possible_values(&self, setting: PowerSettingId) -> BResult<Vec<u32>> {
            Ok(self.m().lists.get(&setting).cloned().unwrap_or_default())
        }
        fn active_scheme(&self) -> BResult<Guid> {
            self.m()
                .active
                .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))
        }
        /// Every plan that holds a value, except the unlisted ones.
        fn schemes(&self) -> BResult<Vec<Guid>> {
            let m = self.m();
            let mut out: Vec<Guid> = m.values.keys().map(|k| Guid(k.0)).collect();
            out.dedup();
            out.retain(|g| !m.unlisted.contains(g));
            Ok(out)
        }
        fn reapply_scheme(&mut self, scheme: Guid) -> BResult<()> {
            let mut m = self.m();
            if let Some(c) = m.fail_reapply.take() {
                return Err(BackendError::Os(c));
            }
            m.reapplied.push(scheme);
            Ok(())
        }
    }

    impl Observe for PlanOs {
        type State = Vec<(Key, u32)>;
        fn state(&self) -> Self::State {
            self.m().values.iter().map(|(k, v)| (*k, *v)).collect()
        }
        fn writes(&self) -> u32 {
            self.m().writes
        }
    }

    const BALANCED: Guid = Guid::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
    const SAVER: Guid = Guid::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);

    fn allowed(name: &str) -> PowerSettingId {
        op_proto::POWER_SETTING_ALLOWLIST
            .iter()
            .find(|a| a.name == name)
            .unwrap()
            .id
    }

    /// Balanced is active; display-off is 300 s on AC and 600 s on DC on
    /// both plans; the lid takes Windows' four actions.
    fn plans() -> PlanOs {
        let os = PlanOs::default();
        {
            let mut m = os.m();
            let display = allowed("display-off");
            let lid = allowed("lid-close");
            for scheme in [BALANCED, SAVER] {
                m.values.insert(key(scheme, display, PowerSource::Ac), 300);
                m.values.insert(key(scheme, display, PowerSource::Dc), 600);
                m.values.insert(key(scheme, lid, PowerSource::Ac), 1);
            }
            m.ranges.insert(
                display,
                PowerRange {
                    min: 0,
                    max: u32::MAX,
                    increment: 1,
                },
            );
            m.lists.insert(lid, vec![0, 1, 2, 3]);
            m.active = Some(BALANCED);
        }
        os
    }

    fn set(
        scheme: Guid,
        name: &str,
        source: PowerSource,
        value: u32,
        expected_current: u32,
    ) -> Request {
        Request::SetPowerSetting {
            scheme,
            setting: allowed(name),
            source,
            value,
            expected_current,
        }
    }

    #[test]
    fn a_timeout_applies_undoes_and_redoes() {
        let os = plans();
        let mut h = rig_plans(&os);
        let before = os.state();
        let mut after = before.clone();
        let k = key(BALANCED, allowed("display-off"), PowerSource::Ac);
        after.iter_mut().find(|(x, _)| *x == k).unwrap().1 = 900;
        testkit::matrix(
            &mut h,
            &os,
            set(BALANCED, "display-off", PowerSource::Ac, 900, 300),
            set(BALANCED, "display-off", PowerSource::Ac, 900, 120),
            // Above what a request may set (a day).
            Some(set(BALANCED, "display-off", PowerSource::Ac, 86_401, 300)),
            before,
            after,
        );
        // Apply, undo and redo each re-applied the active plan; nothing
        // else was ever made active.
        assert_eq!(os.m().reapplied, vec![BALANCED; 3]);
        assert_eq!(os.m().active, Some(BALANCED));
    }

    #[test]
    fn a_plan_that_is_not_active_is_written_but_not_applied() {
        let os = plans();
        let mut h = rig_plans(&os);
        let r = testkit::send(
            &mut h,
            set(SAVER, "display-off", PowerSource::Dc, 1_200, 600),
        );
        assert!(matches!(r, Ok(Reply::Applied { .. })), "{r:?}");
        let k = key(SAVER, allowed("display-off"), PowerSource::Dc);
        assert_eq!(os.m().values[&k], 1_200);
        assert!(os.m().reapplied.is_empty());
        assert_eq!(os.m().active, Some(BALANCED));
    }

    #[test]
    fn a_list_setting_takes_its_range_from_windows_values() {
        let os = plans();
        let mut h = rig_plans(&os);
        let r = testkit::send(&mut h, set(BALANCED, "lid-close", PowerSource::Ac, 3, 1));
        assert!(matches!(r, Ok(Reply::Applied { .. })), "{r:?}");
        // "Turn off the display" is a button action, not a lid action: the
        // request is refused before the helper reads anything.
        let w = os.writes();
        let r = testkit::send(&mut h, set(BALANCED, "lid-close", PowerSource::Ac, 4, 3));
        assert!(
            matches!(r, Err(HelperError::InvalidParameter { .. })),
            "{r:?}"
        );
        assert_eq!(os.writes(), w);
    }

    #[test]
    fn undo_restores_a_value_a_request_could_not_set() {
        // Windows (powercfg, a vendor tool) set two days; OxidePanel's
        // request limit is one day, but undo must still put it back.
        let os = plans();
        let k = key(BALANCED, allowed("display-off"), PowerSource::Ac);
        os.m().values.insert(k, 172_800);
        let mut h = rig_plans(&os);
        let id = match testkit::send(
            &mut h,
            set(BALANCED, "display-off", PowerSource::Ac, 600, 172_800),
        ) {
            Ok(Reply::Applied { journal_id, .. }) => journal_id,
            other => panic!("{other:?}"),
        };
        assert_eq!(os.m().values[&k], 600);
        let r = testkit::send(&mut h, Request::UndoMachineChange { journal_id: id });
        assert!(matches!(r, Ok(Reply::Undone { .. })), "{r:?}");
        assert_eq!(os.m().values[&k], 172_800);
    }

    #[test]
    fn a_missing_plan_is_not_found_and_nothing_is_written() {
        let os = plans();
        let mut h = rig_plans(&os);
        let ghost = Guid::from_u128(0x0bad0000_0000_4000_8000_000000000001);
        let w = os.writes();
        let r = testkit::send(&mut h, set(ghost, "display-off", PowerSource::Ac, 600, 300));
        assert!(matches!(r, Err(HelperError::NotFound { .. })), "{r:?}");
        assert_eq!(os.writes(), w);
    }

    /// A plan the power store holds but Windows does not list (a hidden or
    /// overlay GUID) is not found: nothing is read as current, nothing is
    /// written; and a plan that leaves the list is not written by the
    /// backend even when asked directly.
    #[test]
    fn a_plan_windows_does_not_list_is_not_found_and_never_written() {
        let os = plans();
        os.m().unlisted.push(SAVER);
        let mut h = rig_plans(&os);
        let w = os.writes();
        let r = testkit::send(&mut h, set(SAVER, "display-off", PowerSource::Ac, 900, 300));
        assert!(matches!(r, Err(HelperError::NotFound { .. })), "{r:?}");
        assert_eq!(os.writes(), w);
        let mut real = RealPower(os.clone());
        assert_eq!(
            real.set_power_value(SAVER, allowed("display-off"), PowerSource::Ac, 900),
            Err(BackendError::Os(ERROR_FILE_NOT_FOUND))
        );
        assert_eq!(os.writes(), w);
    }

    #[test]
    fn a_failed_reapply_is_an_error_after_the_write() {
        let os = plans();
        os.m().fail_reapply = Some(5);
        let mut h = rig_plans(&os);
        let r = testkit::send(
            &mut h,
            set(BALANCED, "display-off", PowerSource::Ac, 900, 300),
        );
        assert!(
            matches!(
                r,
                Err(HelperError::Os {
                    code: 5,
                    record: op_proto::WriteRecord::Unknown { .. }
                        | op_proto::WriteRecord::Aborted { .. }
                })
            ),
            "{r:?}"
        );
    }

    #[test]
    fn a_range_windows_reports_upside_down_is_refused() {
        let os = plans();
        os.m().ranges.insert(
            allowed("display-off"),
            PowerRange {
                min: 10,
                max: 5,
                increment: 1,
            },
        );
        assert_eq!(
            RealPower(os).power_range(allowed("display-off")),
            Err(BackendError::Os(ERROR_INVALID_DATA))
        );
    }

    fn rig_plans(os: &PlanOs) -> crate::handler::Handler {
        testkit::handler(|b| b.power = Box::new(RealPower(os.clone())))
    }

    #[test]
    fn ntstatus_becomes_an_nt_hresult() {
        assert_eq!(nt_code(0xC000_0022_u32 as i32), 0xD000_0022);
        assert_eq!(nt_code(0xC000_0061_u32 as i32), 0xD000_0061);
    }
}
