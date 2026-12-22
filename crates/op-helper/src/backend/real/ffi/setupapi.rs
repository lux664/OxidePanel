//! LOCAL SHIM (`Win32_Devices_DeviceAndDriverInstallation`): the SetupAPI
//! and configuration-manager calls for enabling or disabling a network
//! adapter. x64 layouts (the x86 ones are packed). See the module above.

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::HKEY;
use windows::core::{BOOL, GUID, PCWSTR};

/// `HDEVINFO`; `INVALID_HANDLE_VALUE` (-1) on failure.
pub type HDEVINFO = isize;
pub const INVALID_HDEVINFO: HDEVINFO = -1;

/// `GUID_DEVCLASS_NET`.
pub const GUID_DEVCLASS_NET: GUID = GUID::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318);
pub const DIF_PROPERTYCHANGE: u32 = 0x12;
pub const DICS_ENABLE: u32 = 1;
pub const DICS_DISABLE: u32 = 2;
pub const DICS_FLAG_GLOBAL: u32 = 1;
pub const DICS_FLAG_CONFIGSPECIFIC: u32 = 2;
pub const DIREG_DRV: u32 = 2;
pub const DI_NEEDRESTART: u32 = 0x80;
pub const DI_NEEDREBOOT: u32 = 0x100;
/// `CR_SUCCESS`.
pub const CR_SUCCESS: u32 = 0;
/// `CM_PROB_DISABLED`: the device was disabled by the user.
pub const CM_PROB_DISABLED: u32 = 22;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SP_DEVINFO_DATA {
    pub cbSize: u32,
    pub ClassGuid: GUID,
    pub DevInst: u32,
    pub Reserved: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SP_CLASSINSTALL_HEADER {
    pub cbSize: u32,
    pub InstallFunction: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SP_PROPCHANGE_PARAMS {
    pub ClassInstallHeader: SP_CLASSINSTALL_HEADER,
    pub StateChange: u32,
    pub Scope: u32,
    pub HwProfile: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SP_DEVINSTALL_PARAMS_W {
    pub cbSize: u32,
    pub Flags: u32,
    pub FlagsEx: u32,
    pub hwndParent: HWND,
    pub InstallMsgHandler: *mut c_void,
    pub InstallMsgHandlerContext: *mut c_void,
    pub FileQueue: *mut c_void,
    pub ClassInstallReserved: usize,
    pub Reserved: u32,
    pub DriverPath: [u16; 260],
}

impl Default for SP_DEVINSTALL_PARAMS_W {
    fn default() -> Self {
        // SAFETY: integers, null pointers and an array; all-zero is valid.
        unsafe { std::mem::zeroed() }
    }
}

windows::core::link!("setupapi.dll" "system" fn SetupDiGetClassDevsW(classguid : *const GUID, enumerator : PCWSTR, hwndparent : HWND, flags : u32) -> HDEVINFO);
windows::core::link!("setupapi.dll" "system" fn SetupDiEnumDeviceInfo(deviceinfoset : HDEVINFO, memberindex : u32, deviceinfodata : *mut SP_DEVINFO_DATA) -> BOOL);
windows::core::link!("setupapi.dll" "system" fn SetupDiOpenDevRegKey(deviceinfoset : HDEVINFO, deviceinfodata : *const SP_DEVINFO_DATA, scope : u32, hwprofile : u32, keytype : u32, samdesired : u32) -> HKEY);
windows::core::link!("setupapi.dll" "system" fn SetupDiSetClassInstallParamsW(deviceinfoset : HDEVINFO, deviceinfodata : *const SP_DEVINFO_DATA, classinstallparams : *const SP_CLASSINSTALL_HEADER, classinstallparamssize : u32) -> BOOL);
windows::core::link!("setupapi.dll" "system" fn SetupDiCallClassInstaller(installfunction : u32, deviceinfoset : HDEVINFO, deviceinfodata : *const SP_DEVINFO_DATA) -> BOOL);
windows::core::link!("setupapi.dll" "system" fn SetupDiGetDeviceInstallParamsW(deviceinfoset : HDEVINFO, deviceinfodata : *const SP_DEVINFO_DATA, deviceinstallparams : *mut SP_DEVINSTALL_PARAMS_W) -> BOOL);
windows::core::link!("setupapi.dll" "system" fn SetupDiDestroyDeviceInfoList(deviceinfoset : HDEVINFO) -> BOOL);
windows::core::link!("cfgmgr32.dll" "system" fn CM_Get_DevNode_Status(pulstatus : *mut u32, pulproblemnumber : *mut u32, dndevinst : u32, ulflags : u32) -> u32);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_sdk_on_x64() {
        assert_eq!(size_of::<SP_DEVINFO_DATA>(), 32);
        assert_eq!(size_of::<SP_CLASSINSTALL_HEADER>(), 8);
        assert_eq!(size_of::<SP_PROPCHANGE_PARAMS>(), 20);
        assert_eq!(size_of::<SP_DEVINSTALL_PARAMS_W>(), 584);
    }
}
