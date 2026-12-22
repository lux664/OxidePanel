//! The real display backend.
//!
//! **Reads** (`layout`, `modes`) use `QueryDisplayConfig` and
//! `DisplayConfigGetDeviceInfo` for ids, names, HDR and scale, and
//! `EnumDisplaySettingsExW` for the current mode. They change nothing.
//!
//! **Writes** (`apply_plan`, `set_scale`, `set_hdr`) are written for review
//! and were **never run** in development: the owner's two screens must not
//! flicker. `apply_plan` is the standard multi-monitor pattern: validate each
//! mode with `CDS_TEST` (only inside the apply, never on the read path), stage
//! every display with `CDS_UPDATEREGISTRY | CDS_NORESET`, then commit once.
//! If staging fails part way, the previous layout is staged and committed.

use super::guard::{Guarded, RawDisplays};
use super::{
    DisplayError, DisplayId, DisplayLayout, DisplayPlan, DisplayState, HdrState, Mode, Orientation,
    PlanEntry, distinct_modes, scale, validate_plan,
};
use crate::Error;
use crate::devices::Unverified;
use crate::startup::reg::from_wide;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
    QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_SET_PRIMARY, CDS_TEST, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW,
    DEVMODE_DISPLAY_ORIENTATION, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
    DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsExW,
};
use windows::core::PCWSTR;

/// The system backend behind [`SystemDisplays`].
#[derive(Debug, Default)]
pub struct RawSystem;

/// The real displays, with a watchdog thread for keep-or-revert.
pub type SystemDisplays = Guarded<RawSystem>;

impl Guarded<RawSystem> {
    /// Building it makes no system call.
    pub fn system() -> SystemDisplays {
        Guarded::with_watchdog(RawSystem)
    }
}

/// One active display path with the ids the calls need.
struct PathInfo {
    adapter: LUID,
    source_id: u32,
    target_id: u32,
    gdi_name: String,
    name: String,
    device_path: String,
}

fn query_paths() -> Result<Vec<PathInfo>, Error> {
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO>;
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO>;
    let (mut np, mut nm);
    let mut tries = 0;
    loop {
        np = 0u32;
        nm = 0u32;
        // SAFETY: both out pointers are live u32s.
        let r = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
        if r != ERROR_SUCCESS {
            return Err(Error::new(
                "read the display layout",
                format!("error {}", r.0),
            ));
        }
        paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        // SAFETY: the arrays have exactly the element counts passed, and the
        // topology out parameter is not requested.
        let r = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                None,
            )
        };
        if r == ERROR_SUCCESS {
            break;
        }
        tries += 1;
        if r != ERROR_INSUFFICIENT_BUFFER || tries >= 3 {
            return Err(Error::new(
                "read the display layout",
                format!("error {}", r.0),
            ));
        }
    }
    paths.truncate(np as usize);
    let mut out = Vec::new();
    for p in &paths {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: header(
                DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME.0,
                std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
                p.sourceInfo.adapterId,
                p.sourceInfo.id,
            ),
            ..Default::default()
        };
        // SAFETY: header `size` covers the live struct.
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
            continue;
        }
        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: header(
                DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME.0,
                std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(),
                p.targetInfo.adapterId,
                p.targetInfo.id,
            ),
            ..Default::default()
        };
        // SAFETY: as above.
        let have_target = unsafe { DisplayConfigGetDeviceInfo(&mut tgt.header) } == 0;
        let device_path = if have_target {
            from_wide(&tgt.monitorDevicePath)
        } else {
            String::new()
        };
        let name = if have_target {
            from_wide(&tgt.monitorFriendlyDeviceName)
        } else {
            String::new()
        };
        out.push(PathInfo {
            adapter: p.sourceInfo.adapterId,
            source_id: p.sourceInfo.id,
            target_id: p.targetInfo.id,
            gdi_name: from_wide(&src.viewGdiDeviceName),
            name,
            // A LUID changes across reboots, so it is only the last-resort id.
            device_path: if device_path.is_empty() {
                format!(
                    "path:{:x}:{}:{}",
                    p.targetInfo.adapterId.LowPart,
                    p.targetInfo.adapterId.HighPart,
                    p.targetInfo.id
                )
            } else {
                device_path
            },
        });
    }
    Ok(out)
}

fn header(kind: i32, size: usize, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_TYPE(kind),
        size: size as u32,
        adapterId: adapter,
        id,
    }
}

/// HDR state from the v1 advanced-colour bits: bit 0 supported, bit 1
/// enabled. (Windows' v1 request conflates HDR and wide colour gamut.)
fn hdr_from_bits(value: u32) -> HdrState {
    match (value & 1 != 0, value & 2 != 0) {
        (false, _) => HdrState::Unsupported,
        (true, false) => HdrState::Off,
        (true, true) => HdrState::On,
    }
}

fn read_hdr(p: &PathInfo, adapter: LUID) -> HdrState {
    let mut c = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: header(
            DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO.0,
            std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(),
            adapter,
            p.target_id,
        ),
        ..Default::default()
    };
    // SAFETY: header `size` covers the live struct.
    if unsafe { DisplayConfigGetDeviceInfo(&mut c.header) } != 0 {
        return HdrState::Unsupported;
    }
    // SAFETY: the union is plain u32 bits, written by the call above.
    hdr_from_bits(unsafe { c.Anonymous.value })
}

fn current_devmode(gdi: &str) -> Option<DEVMODEW> {
    let w: Vec<u16> = gdi.encode_utf16().chain(std::iter::once(0)).collect();
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: NUL-terminated name, a DEVMODEW with dmSize set.
    let ok = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(w.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
    };
    ok.as_bool().then_some(dm)
}

fn position_and_orientation(dm: &DEVMODEW) -> (i32, i32, u32) {
    // SAFETY: for a display DEVMODEW the position/orientation arm of the
    // union is the valid one.
    let d = unsafe { dm.Anonymous1.Anonymous2 };
    (d.dmPosition.x, d.dmPosition.y, d.dmDisplayOrientation.0)
}

impl RawDisplays for RawSystem {
    fn layout(&self) -> Result<DisplayLayout, DisplayError> {
        let mut displays = Vec::new();
        for p in query_paths()? {
            let Some(dm) = current_devmode(&p.gdi_name) else {
                continue;
            };
            let (x, y, o) = position_and_orientation(&dm);
            displays.push(DisplayState {
                id: DisplayId(p.device_path.clone()),
                gdi_name: p.gdi_name.clone(),
                name: if p.name.is_empty() {
                    "Display".into()
                } else {
                    p.name.clone()
                },
                x,
                y,
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                refresh_hz: dm.dmDisplayFrequency,
                orientation: Orientation::from_gdi(o).unwrap_or(Orientation::Landscape),
                primary: false,
                hdr: read_hdr(&p, p.adapter),
                scale: scale::read(p.adapter, p.source_id),
            });
        }
        // The main display is the one at the origin.
        if let Some(d) = displays.iter_mut().find(|d| (d.x, d.y) == (0, 0)) {
            d.primary = true;
        }
        displays.sort_by_key(|d| (!d.primary, d.x, d.y));
        Ok(DisplayLayout { displays })
    }

    fn modes(&self, id: &DisplayId) -> Result<Vec<Mode>, DisplayError> {
        let paths = query_paths()?;
        let p = paths
            .iter()
            .find(|p| p.device_path == id.0)
            .ok_or_else(|| DisplayError::Gone(id.clone()))?;
        let rotated = current_devmode(&p.gdi_name)
            .map(|dm| Orientation::from_gdi(position_and_orientation(&dm).2))
            .and_then(|o| o)
            .is_some_and(Orientation::is_portrait);
        let w: Vec<u16> = p
            .gdi_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut raw = Vec::new();
        for n in 0..4096u32 {
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            // SAFETY: NUL-terminated name and a DEVMODEW with dmSize set;
            // listing modes does not change anything.
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    PCWSTR(w.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(n),
                    &mut dm,
                    ENUM_DISPLAY_SETTINGS_FLAGS(0),
                )
            };
            if !ok.as_bool() {
                break;
            }
            raw.push((
                dm.dmPelsWidth,
                dm.dmPelsHeight,
                dm.dmDisplayFrequency,
                dm.dmBitsPerPel,
            ));
        }
        Ok(distinct_modes(raw, rotated))
    }

    fn apply_plan(&self, plan: &DisplayPlan) -> Result<(), DisplayError> {
        validate_plan(plan)?;
        let fresh = self.layout()?;
        // Re-resolve every id to this session's GDI name: names and adapter
        // LUIDs change across reboots, ids do not.
        let mut items = Vec::new();
        for e in &plan.entries {
            let d = fresh
                .get(&e.id)
                .ok_or_else(|| DisplayError::Gone(e.id.clone()))?;
            items.push((d.gdi_name.clone(), e.clone()));
        }
        // 1. Check every mode (no change is made).
        for (name, e) in &items {
            let dm = devmode(e, false);
            check(change(Some(name), Some(&dm), CDS_TEST))?;
        }
        // 2. Stage everything, then commit once.
        if let Err(err) = stage_and_commit(&items) {
            // Put the previous layout back.
            let prev: Vec<(String, PlanEntry)> = fresh
                .displays
                .iter()
                .map(|d| (d.gdi_name.clone(), plan_entry(d)))
                .collect();
            let _ = stage_and_commit(&prev);
            return Err(err);
        }
        Ok(())
    }

    fn supports_scale(&self) -> bool {
        Unverified::DisplayScale.enabled()
    }

    fn supports_hdr(&self) -> bool {
        Unverified::Hdr.enabled()
    }

    fn set_scale(&self, id: &DisplayId, percent: u32) -> Result<(), DisplayError> {
        let paths = query_paths()?;
        let p = paths
            .iter()
            .find(|p| p.device_path == id.0)
            .ok_or_else(|| DisplayError::Gone(id.clone()))?;
        let info = scale::read(p.adapter, p.source_id)
            .ok_or(DisplayError::Unsupported("changing the scale"))?;
        let rel = info
            .relative_for(percent)
            .ok_or_else(|| DisplayError::Invalid("that scale is not offered".into()))?;
        scale::write(p.adapter, p.source_id, rel)?;
        Ok(())
    }

    fn set_hdr(&self, id: &DisplayId, on: bool) -> Result<(), DisplayError> {
        let paths = query_paths()?;
        let p = paths
            .iter()
            .find(|p| p.device_path == id.0)
            .ok_or_else(|| DisplayError::Gone(id.clone()))?;
        let mut s = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
            header: header(
                DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE.0,
                std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>(),
                p.adapter,
                p.target_id,
            ),
            ..Default::default()
        };
        s.Anonymous.value = u32::from(on);
        // SAFETY: header `size` covers the live struct; the request only
        // reads it.
        let r = unsafe { DisplayConfigSetDeviceInfo(&s.header) };
        if r != 0 {
            return Err(Error::new("turn HDR on or off", format!("error {r}")).into());
        }
        // The call can succeed without a visible change: read it back.
        let want = if on { HdrState::On } else { HdrState::Off };
        if read_hdr(p, p.adapter) == want {
            Ok(())
        } else {
            Err(DisplayError::Invalid("Windows did not change HDR".into()))
        }
    }
}

fn plan_entry(d: &DisplayState) -> PlanEntry {
    PlanEntry {
        id: d.id.clone(),
        width: d.width,
        height: d.height,
        refresh_hz: d.refresh_hz,
        orientation: d.orientation,
        x: d.x,
        y: d.y,
        primary: d.primary,
    }
}

/// A `DEVMODEW` that asks for exactly one plan entry.
fn devmode(e: &PlanEntry, with_position: bool) -> DEVMODEW {
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_DISPLAYORIENTATION,
        dmPelsWidth: e.width,
        dmPelsHeight: e.height,
        dmDisplayFrequency: e.refresh_hz,
        ..Default::default()
    };
    dm.Anonymous1.Anonymous2.dmDisplayOrientation =
        DEVMODE_DISPLAY_ORIENTATION(e.orientation.to_gdi());
    if with_position {
        dm.dmFields |= DM_POSITION;
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: e.x, y: e.y };
    }
    dm
}

fn change(
    name: Option<&str>,
    dm: Option<&DEVMODEW>,
    flags: CDS_TYPE,
) -> windows::Win32::Graphics::Gdi::DISP_CHANGE {
    let w: Option<Vec<u16>> = name.map(|n| n.encode_utf16().chain(std::iter::once(0)).collect());
    let p = w.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    // SAFETY: `p` is null or NUL-terminated and outlives the call; `dm` is a
    // fully initialised DEVMODEW with dmSize set, or none.
    unsafe { ChangeDisplaySettingsExW(p, dm.map(|d| d as *const DEVMODEW), None, flags, None) }
}

fn check(r: windows::Win32::Graphics::Gdi::DISP_CHANGE) -> Result<(), DisplayError> {
    if r == DISP_CHANGE_SUCCESSFUL {
        Ok(())
    } else {
        Err(DisplayError::Invalid(format!(
            "Windows refused the display change (code {})",
            r.0
        )))
    }
}

fn stage_and_commit(items: &[(String, PlanEntry)]) -> Result<(), DisplayError> {
    for (name, e) in items {
        let dm = devmode(e, true);
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if e.primary {
            flags |= CDS_SET_PRIMARY;
        }
        check(change(Some(name), Some(&dm), flags))?;
    }
    // Commit everything staged.
    check(change(None, None, CDS_TYPE(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_bits() {
        assert_eq!(hdr_from_bits(0), HdrState::Unsupported);
        assert_eq!(
            hdr_from_bits(0b10),
            HdrState::Unsupported,
            "enabled but not supported"
        );
        assert_eq!(hdr_from_bits(0b01), HdrState::Off);
        assert_eq!(hdr_from_bits(0b11), HdrState::On);
        assert_eq!(
            hdr_from_bits(0b101),
            HdrState::Off,
            "wide-colour-enforced bit ignored"
        );
    }

    #[test]
    fn devmodes_ask_for_exactly_the_plan() {
        let e = PlanEntry {
            id: DisplayId("x".into()),
            width: 1080,
            height: 1920,
            refresh_hz: 75,
            orientation: Orientation::Portrait,
            x: -1080,
            y: 10,
            primary: false,
        };
        let dm = devmode(&e, true);
        assert_eq!(
            (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency),
            (1080, 1920, 75)
        );
        assert_eq!(position_and_orientation(&dm), (-1080, 10, 1));
        assert!(dm.dmFields.0 & DM_POSITION.0 != 0);
        let t = devmode(&e, false);
        assert!(
            t.dmFields.0 & DM_POSITION.0 == 0,
            "the mode check carries no position"
        );
    }
}
