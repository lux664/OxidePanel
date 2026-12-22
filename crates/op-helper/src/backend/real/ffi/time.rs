//! LOCAL SHIM (`Win32_System_Time`): the dynamic time zone calls and
//! `DYNAMIC_TIME_ZONE_INFORMATION`. See the module above.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::core::BOOL;

/// `GetDynamicTimeZoneInformation`'s failure value.
pub const TIME_ZONE_ID_INVALID: u32 = u32::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DYNAMIC_TIME_ZONE_INFORMATION {
    pub Bias: i32,
    pub StandardName: [u16; 32],
    pub StandardDate: SYSTEMTIME,
    pub StandardBias: i32,
    pub DaylightName: [u16; 32],
    pub DaylightDate: SYSTEMTIME,
    pub DaylightBias: i32,
    pub TimeZoneKeyName: [u16; 128],
    pub DynamicDaylightTimeDisabled: bool,
}

impl Default for DYNAMIC_TIME_ZONE_INFORMATION {
    fn default() -> Self {
        // SAFETY: plain integers and arrays; all-zero is a valid value.
        unsafe { std::mem::zeroed() }
    }
}

windows::core::link!("advapi32.dll" "system" fn EnumDynamicTimeZoneInformation(dwindex : u32, lptimezoneinformation : *mut DYNAMIC_TIME_ZONE_INFORMATION) -> u32);
windows::core::link!("kernel32.dll" "system" fn GetDynamicTimeZoneInformation(ptimezoneinformation : *mut DYNAMIC_TIME_ZONE_INFORMATION) -> u32);
windows::core::link!("kernel32.dll" "system" fn SetDynamicTimeZoneInformation(lptimezoneinformation : *const DYNAMIC_TIME_ZONE_INFORMATION) -> BOOL);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_sdk() {
        assert_eq!(size_of::<DYNAMIC_TIME_ZONE_INFORMATION>(), 432);
        assert_eq!(
            std::mem::offset_of!(DYNAMIC_TIME_ZONE_INFORMATION, TimeZoneKeyName),
            172
        );
        assert_eq!(
            std::mem::offset_of!(DYNAMIC_TIME_ZONE_INFORMATION, DynamicDaylightTimeDisabled),
            428
        );
    }

    /// Live, read-only: the current zone and the first listed zone read
    /// into this layout with a non-empty key name.
    #[test]
    fn reads_fill_the_key_name() {
        let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: `d` is a valid out structure.
        let id = unsafe { GetDynamicTimeZoneInformation(&mut d) };
        assert_ne!(id, TIME_ZONE_ID_INVALID);
        assert_ne!(d.TimeZoneKeyName[0], 0);
        let mut e = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: as above.
        assert_eq!(unsafe { EnumDynamicTimeZoneInformation(0, &mut e) }, 0);
        assert_ne!(e.TimeZoneKeyName[0], 0);
    }
}
