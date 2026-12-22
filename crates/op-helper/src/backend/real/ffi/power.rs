//! LOCAL SHIM (`Win32_System_Power`): `CallNtPowerInformation` and
//! `SYSTEM_POWER_CAPABILITIES`. See the module above.

use std::ffi::c_void;

/// `POWER_INFORMATION_LEVEL::SystemPowerCapabilities`.
pub const SystemPowerCapabilities: i32 = 4;
/// `POWER_INFORMATION_LEVEL::SystemReserveHiberFile`.
pub const SystemReserveHiberFile: i32 = 10;

windows::core::link!("powrprof.dll" "system" fn CallNtPowerInformation(informationlevel : i32, inputbuffer : *const c_void, inputbufferlength : u32, outputbuffer : *mut c_void, outputbufferlength : u32) -> i32);

// Plan settings (`powersetting.h` / `powrprof.h`). Every `HKEY` root is
// passed as null (the system's power store); every function returns a
// Win32 error code.
use windows::core::GUID;
windows::core::link!("powrprof.dll" "system" fn PowerReadACValueIndex(rootpowerkey : *mut c_void, schemeguid : *const GUID, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, acvalueindex : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerReadDCValueIndex(rootpowerkey : *mut c_void, schemeguid : *const GUID, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, dcvalueindex : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerWriteACValueIndex(rootpowerkey : *mut c_void, schemeguid : *const GUID, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, acvalueindex : u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerWriteDCValueIndex(rootpowerkey : *mut c_void, schemeguid : *const GUID, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, dcvalueindex : u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerReadValueMin(rootpowerkey : *mut c_void, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, valueminimum : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerReadValueMax(rootpowerkey : *mut c_void, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, valuemaximum : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerReadValueIncrement(rootpowerkey : *mut c_void, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, valueincrement : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerReadPossibleValue(rootpowerkey : *mut c_void, subgroupofpowersettingsguid : *const GUID, powersettingguid : *const GUID, r#type : *mut u32, possiblesettingindex : u32, buffer : *mut u8, buffersize : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerGetActiveScheme(userrootpowerkey : *mut c_void, activepolicyguid : *mut *mut GUID) -> u32);
/// `POWER_DATA_ACCESSOR::ACCESS_SCHEME`: enumerate the plans.
pub const ACCESS_SCHEME: u32 = 16;
/// `ERROR_NO_MORE_ITEMS`: the end of an enumeration.
pub const ERROR_NO_MORE_ITEMS: u32 = 259;
windows::core::link!("powrprof.dll" "system" fn PowerEnumerate(rootpowerkey : *mut c_void, schemeguid : *const GUID, subgroupofpowersettingsguid : *const GUID, accessflags : u32, index : u32, buffer : *mut u8, buffersize : *mut u32) -> u32);
windows::core::link!("powrprof.dll" "system" fn PowerSetActiveScheme(userrootpowerkey : *mut c_void, schemeguid : *const GUID) -> u32);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BATTERY_REPORTING_SCALE {
    pub Granularity: u32,
    pub Capacity: u32,
}

/// `SYSTEM_POWER_CAPABILITIES`, field for field (`BOOLEAN` is one byte;
/// `SYSTEM_POWER_STATE` is an `i32`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SYSTEM_POWER_CAPABILITIES {
    pub PowerButtonPresent: bool,
    pub SleepButtonPresent: bool,
    pub LidPresent: bool,
    pub SystemS1: bool,
    pub SystemS2: bool,
    pub SystemS3: bool,
    pub SystemS4: bool,
    pub SystemS5: bool,
    pub HiberFilePresent: bool,
    pub FullWake: bool,
    pub VideoDimPresent: bool,
    pub ApmPresent: bool,
    pub UpsPresent: bool,
    pub ThermalControl: bool,
    pub ProcessorThrottle: bool,
    pub ProcessorMinThrottle: u8,
    pub ProcessorMaxThrottle: u8,
    pub FastSystemS4: bool,
    pub Hiberboot: bool,
    pub WakeAlarmPresent: bool,
    pub AoAc: bool,
    pub DiskSpinDown: bool,
    pub HiberFileType: u8,
    pub AoAcConnectivitySupported: bool,
    pub spare3: [u8; 6],
    pub SystemBatteriesPresent: bool,
    pub BatteriesAreShortTerm: bool,
    pub BatteryScale: [BATTERY_REPORTING_SCALE; 3],
    pub AcOnLineWake: i32,
    pub SoftLidWake: i32,
    pub RtcWake: i32,
    pub MinDeviceWakeState: i32,
    pub DefaultLowLatencyWake: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_sdk() {
        assert_eq!(size_of::<SYSTEM_POWER_CAPABILITIES>(), 76);
        assert_eq!(
            std::mem::offset_of!(SYSTEM_POWER_CAPABILITIES, HiberFilePresent),
            8
        );
        assert_eq!(
            std::mem::offset_of!(SYSTEM_POWER_CAPABILITIES, BatteryScale),
            32
        );
    }

    /// Live, read-only: the capability query accepts this layout's size.
    #[test]
    fn capability_query_accepts_the_layout() {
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
        assert_eq!(st, 0, "NTSTATUS {st:#x}");
    }
}
