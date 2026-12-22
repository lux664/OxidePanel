//! The live power configuration.
//!
//! Reads are safe to run live. The **write code here (`set_active_plan`,
//! `write_setting`) is reviewed but never run on the development PC.** Machine
//! writes contain no Win32 code: they answer `NeedsHelper`. The power mode is
//! read through a hand-declared export of `powrprof.dll`; there is no setter.

use super::{
    AcDc, BatteryHealth, BatteryStatus, PlanId, PowerCaps, PowerError, PowerHelperRequest,
    PowerMachineWrite, PowerMode, PowerPlan, PowerRead, PowerSetting, PowerUserWrite,
};
use crate::Error;
use crate::system::reg::{Key, from_wide};
use std::ffi::c_void;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HLOCAL, LocalFree,
};
use windows::Win32::System::Power::{
    ACCESS_SCHEME, CallNtPowerInformation, GetSystemPowerStatus, PowerEnumerate,
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerReadFriendlyName,
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex,
    SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS, SystemPowerCapabilities,
};
use windows::core::GUID;

/// The real power configuration.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPower;

// Undocumented export (not in the `windows` crate). Read only.
#[link(name = "powrprof", kind = "raw-dylib")]
unsafe extern "system" {
    fn PowerGetEffectiveOverlayScheme(g: *mut GUID) -> u32;
}

fn guid(id: u128) -> GUID {
    GUID::from_u128(id)
}

fn os_err(context: &'static str, code: u32) -> PowerError {
    if code == ERROR_ACCESS_DENIED.0 {
        PowerError::AccessDenied(context.into())
    } else {
        PowerError::Os(Error::new(context, format!("error {code}")))
    }
}

fn friendly_name(plan: &GUID) -> Option<String> {
    let mut size = 0u32;
    // SAFETY: size query; `plan` outlives the call.
    let e = unsafe {
        PowerReadFriendlyName(None, Some(plan as *const GUID), None, None, None, &mut size)
    };
    if e != ERROR_SUCCESS || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` has `size` bytes.
    let e = unsafe {
        PowerReadFriendlyName(
            None,
            Some(plan as *const GUID),
            None,
            None,
            Some(buf.as_mut_ptr()),
            &mut size,
        )
    };
    if e != ERROR_SUCCESS {
        return None;
    }
    let w: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let s = from_wide(&w);
    (!s.is_empty()).then_some(s)
}

impl PowerRead for SystemPower {
    fn plans(&self) -> Result<Vec<PowerPlan>, Error> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut g = GUID::zeroed();
            let mut size = size_of::<GUID>() as u32;
            // SAFETY: `g` is a 16-byte buffer, `size` its length.
            let e = unsafe {
                PowerEnumerate(
                    None,
                    None,
                    None,
                    ACCESS_SCHEME,
                    i,
                    Some(&mut g as *mut GUID as *mut u8),
                    &mut size,
                )
            };
            if e == ERROR_NO_MORE_ITEMS || e != ERROR_SUCCESS {
                break;
            }
            out.push(PowerPlan {
                id: PlanId(g.to_u128()),
                name: friendly_name(&g).unwrap_or_else(|| "Power plan".into()),
            });
        }
        Ok(out)
    }

    fn active_plan(&self) -> Result<PlanId, Error> {
        let mut p: *mut GUID = std::ptr::null_mut();
        // SAFETY: `p` receives a LocalAlloc'd GUID that is freed below.
        let e = unsafe { PowerGetActiveScheme(None, &mut p) };
        if e != ERROR_SUCCESS || p.is_null() {
            return Err(Error::new(
                "read the active power plan",
                format!("error {}", e.0),
            ));
        }
        // SAFETY: `p` is a valid GUID pointer; freed exactly once.
        let g = unsafe { *p };
        // SAFETY: the pointer came from `PowerGetActiveScheme` and is freed once.
        let _ = unsafe { LocalFree(Some(HLOCAL(p as *mut c_void))) };
        Ok(PlanId(g.to_u128()))
    }

    fn mode(&self) -> Result<PowerMode, Error> {
        let mut g = GUID::zeroed();
        // SAFETY: `g` is a valid out pointer; the export only reads state.
        let r = unsafe { PowerGetEffectiveOverlayScheme(&mut g) };
        if r != 0 {
            return Err(Error::new("read the power mode", format!("error {r}")));
        }
        Ok(PowerMode::from_overlay(g.to_u128()))
    }

    fn capabilities(&self) -> Result<PowerCaps, Error> {
        // SAFETY: zeroed is a valid SYSTEM_POWER_CAPABILITIES (plain data).
        let mut c: SYSTEM_POWER_CAPABILITIES = unsafe { std::mem::zeroed() };
        // SAFETY: the output buffer is exactly the structure's size.
        let st = unsafe {
            CallNtPowerInformation(
                SystemPowerCapabilities,
                None,
                0,
                Some(&mut c as *mut _ as *mut c_void),
                size_of::<SYSTEM_POWER_CAPABILITIES>() as u32,
            )
        };
        if st.0 != 0 {
            return Err(Error::new(
                "read power capabilities",
                format!("NTSTATUS {}", st.0),
            ));
        }
        Ok(PowerCaps {
            sleep: c.SystemS3 || c.AoAc,
            hibernate: c.SystemS4 && c.HiberFilePresent,
            modern_standby: c.AoAc,
            lid: c.LidPresent,
            power_button: c.PowerButtonPresent,
            sleep_button: c.SleepButtonPresent,
            battery: c.SystemBatteriesPresent,
            fast_startup: c.Hiberboot,
        })
    }

    fn setting(&self, plan: PlanId, setting: PowerSetting) -> Result<Option<AcDc>, Error> {
        let (p, sub, set) = (guid(plan.0), guid(setting.subgroup()), guid(setting.guid()));
        let (mut ac, mut dc) = (0u32, 0u32);
        // SAFETY: all pointers outlive the calls. DC returns a bare u32 (0 = success).
        let ea = unsafe {
            PowerReadACValueIndex(
                None,
                Some(&p as *const GUID),
                Some(&sub as *const GUID),
                Some(&set as *const GUID),
                &mut ac,
            )
        };
        // SAFETY: all pointers are valid for the call; the GUIDs outlive it.
        let ed = unsafe {
            PowerReadDCValueIndex(
                None,
                Some(&p as *const GUID),
                Some(&sub as *const GUID),
                Some(&set as *const GUID),
                &mut dc,
            )
        };
        Ok((ea == ERROR_SUCCESS && ed == 0).then_some(AcDc { ac, dc }))
    }

    fn battery(&self) -> Result<Option<BatteryStatus>, Error> {
        let mut s = SYSTEM_POWER_STATUS::default();
        // SAFETY: `s` is a valid out structure.
        unsafe { GetSystemPowerStatus(&mut s) }
            .map_err(|e| Error::win("read battery status", e))?;
        if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 {
            return Ok(None);
        }
        Ok(Some(BatteryStatus {
            percent: (s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent),
            on_ac: s.ACLineStatus == 1,
            charging: s.BatteryFlag & 8 != 0,
            minutes_left: (s.BatteryLifeTime != u32::MAX).then_some(s.BatteryLifeTime / 60),
            saver_on: s.SystemStatusFlag & 1 != 0,
            health: battery_health(),
        }))
    }

    fn fast_startup(&self) -> Result<Option<bool>, Error> {
        Ok(
            Key::hklm(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power")
                .and_then(|k| k.dword("HiberbootEnabled"))
                .map(|v| v != 0),
        )
    }
}

/// Design and full-charge capacity through WinRT (no device IO). Unverified
/// on a PC with a battery: this desktop only exercises the absent path.
fn battery_health() -> Option<BatteryHealth> {
    use windows::Devices::Power::Battery;
    let r = Battery::AggregateBattery().ok()?.GetReport().ok()?;
    let design = r.DesignCapacityInMilliwattHours().ok()?.Value().ok()?;
    let full = r.FullChargeCapacityInMilliwattHours().ok()?.Value().ok()?;
    (design > 0 && full >= 0).then_some(BatteryHealth {
        design_mwh: design as u32,
        full_mwh: full as u32,
    })
}

impl PowerUserWrite for SystemPower {
    fn set_active_plan(&self, plan: PlanId) -> Result<(), PowerError> {
        let g = guid(plan.0);
        // SAFETY: `g` outlives the call. NOT EXERCISED in development.
        let e = unsafe { PowerSetActiveScheme(None, Some(&g as *const GUID)) };
        if e == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(os_err("switch the power plan", e.0))
        }
    }

    fn write_setting(
        &self,
        plan: PlanId,
        setting: PowerSetting,
        value: AcDc,
    ) -> Result<(), PowerError> {
        setting.validate(value.ac).map_err(PowerError::Invalid)?;
        setting.validate(value.dc).map_err(PowerError::Invalid)?;
        let (p, sub, set) = (guid(plan.0), guid(setting.subgroup()), guid(setting.guid()));
        // SAFETY: pointers outlive the calls. NOT EXERCISED in development.
        let ea = unsafe {
            PowerWriteACValueIndex(
                None,
                &p as *const GUID,
                Some(&sub as *const GUID),
                Some(&set as *const GUID),
                value.ac,
            )
        };
        if ea != ERROR_SUCCESS {
            return Err(os_err("save the power setting", ea.0));
        }
        // SAFETY: all pointers are valid for the call; the GUIDs outlive it.
        let ed = unsafe {
            PowerWriteDCValueIndex(
                None,
                &p as *const GUID,
                Some(&sub as *const GUID),
                Some(&set as *const GUID),
                value.dc,
            )
        };
        if ed != 0 {
            return Err(os_err("save the power setting", ed));
        }
        // Re-apply so a change to the active plan takes effect now.
        if self.active_plan().map(|a| a == plan).unwrap_or(false) {
            self.set_active_plan(plan)?;
        }
        Ok(())
    }
}

impl PowerMachineWrite for SystemPower {
    fn set_hibernate(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        Err(PowerError::NeedsHelper(Box::new(
            PowerHelperRequest::SetHibernation {
                enabled,
                expected_current,
            },
        )))
    }

    fn set_fast_startup(&self, enabled: bool, expected_current: bool) -> Result<(), PowerError> {
        Err(PowerError::NeedsHelper(Box::new(
            PowerHelperRequest::SetFastStartup {
                enabled,
                expected_current,
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_reads_work_and_machine_writes_never_run() {
        let p = SystemPower;
        let plans = p.plans().unwrap();
        assert!(plans.iter().any(|x| x.id == p.active_plan().unwrap()));
        p.capabilities().unwrap();
        assert!(
            p.setting(p.active_plan().unwrap(), PowerSetting::DisplayOff)
                .unwrap()
                .is_some()
        );
        assert!(p.set_hibernate(true, false).unwrap_err().needs_admin());
    }
}
