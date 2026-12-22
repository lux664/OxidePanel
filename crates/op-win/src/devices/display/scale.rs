//! **Undocumented.** Display scale (DPI scaling) through
//! `DisplayConfigGetDeviceInfo` / `DisplayConfigSetDeviceInfo` with the
//! request types -3 (get) and -4 (set).
//!
//! These types are not in the SDK headers or the `windows` crate; they are
//! what the Settings app uses, found by the community. Microsoft can change
//! them in any build, so:
//!
//! * this module is the only place that knows about them;
//! * [`read`] only queries (it was probed on build 26300 and gave sensible
//!   numbers) and returns `None` for anything that does not fit, which hides
//!   the scale control;
//! * [`write`] is called only when the owner opted in
//!   ([`crate::devices::Unverified::DisplayScale`]) and was **never run** in
//!   development; a failure becomes an error toast with a link to the
//!   Windows Display page.

use super::ScaleInfo;
use crate::Error;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DisplayConfigGetDeviceInfo,
    DisplayConfigSetDeviceInfo,
};
use windows::Win32::Foundation::LUID;

const GET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
const SET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);

/// The reply of the get request: the header, then three offsets relative to
/// the recommended step.
#[repr(C)]
struct GetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_rel: i32,
    cur_rel: i32,
    max_rel: i32,
}

/// The set request: the header and the wanted step relative to recommended.
#[repr(C)]
struct SetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    rel: i32,
}

/// Reads a display's scale choices. `adapter` and `source_id` come from the
/// display's CCD *source*. Read-only.
pub(crate) fn read(adapter: LUID, source_id: u32) -> Option<ScaleInfo> {
    let mut s = GetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: GET_DPI_SCALE,
            size: std::mem::size_of::<GetDpiScale>() as u32,
            adapterId: adapter,
            id: source_id,
        },
        min_rel: 0,
        cur_rel: 0,
        max_rel: 0,
    };
    // SAFETY: the packet starts with the standard header and its `size`
    // covers the whole live struct, so the OS writes within it.
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut s.header) };
    if r != 0 {
        return None;
    }
    ScaleInfo::from_relative(s.min_rel, s.cur_rel, s.max_rel)
}

/// Sets the scale step, relative to the recommended one. **Never run in
/// development.**
pub(crate) fn write(adapter: LUID, source_id: u32, rel: i32) -> Result<(), Error> {
    let s = SetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: SET_DPI_SCALE,
            size: std::mem::size_of::<SetDpiScale>() as u32,
            adapterId: adapter,
            id: source_id,
        },
        rel,
    };
    // SAFETY: the packet starts with the standard header and its `size`
    // covers the whole live struct.
    let r = unsafe { DisplayConfigSetDeviceInfo(&s.header) };
    if r == 0 {
        Ok(())
    } else {
        Err(Error::new("set the display scale", format!("error {r}")))
    }
}
