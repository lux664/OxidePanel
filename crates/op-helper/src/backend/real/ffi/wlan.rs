//! LOCAL SHIM (`Win32_NetworkManagement_WiFi`): the Native Wifi calls for
//! reading, deleting and restoring an all-user profile. See the module above.

use std::ffi::c_void;

use windows::Win32::Foundation::HANDLE;
use windows::core::{BOOL, GUID, PCWSTR, PWSTR};

/// `WLAN_PROFILE_GROUP_POLICY`: the profile comes from Group Policy.
pub const WLAN_PROFILE_GROUP_POLICY: u32 = 1;
/// `WLAN_PROFILE_USER`: a per-user profile.
pub const WLAN_PROFILE_USER: u32 = 2;
/// `WlanOpenHandle` client version for Vista and later.
pub const WLAN_CLIENT_VERSION: u32 = 2;

windows::core::link!("wlanapi.dll" "system" fn WlanOpenHandle(dwclientversion : u32, preserved : *const c_void, pdwnegotiatedversion : *mut u32, phclienthandle : *mut HANDLE) -> u32);
windows::core::link!("wlanapi.dll" "system" fn WlanCloseHandle(hclienthandle : HANDLE, preserved : *const c_void) -> u32);
windows::core::link!("wlanapi.dll" "system" fn WlanGetProfile(hclienthandle : HANDLE, pinterfaceguid : *const GUID, strprofilename : PCWSTR, preserved : *const c_void, pstrprofilexml : *mut PWSTR, pdwflags : *mut u32, pdwgrantedaccess : *mut u32) -> u32);
windows::core::link!("wlanapi.dll" "system" fn WlanDeleteProfile(hclienthandle : HANDLE, pinterfaceguid : *const GUID, strprofilename : PCWSTR, preserved : *const c_void) -> u32);
windows::core::link!("wlanapi.dll" "system" fn WlanSetProfile(hclienthandle : HANDLE, pinterfaceguid : *const GUID, dwflags : u32, strprofilexml : PCWSTR, stralluserprofilesecurity : PCWSTR, boverwrite : BOOL, preserved : *const c_void, pdwreasoncode : *mut u32) -> u32);
windows::core::link!("wlanapi.dll" "system" fn WlanFreeMemory(pmemory : *const c_void));
