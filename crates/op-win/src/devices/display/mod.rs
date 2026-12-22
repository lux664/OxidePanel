//! Displays: list, resolution and refresh rate, scale, orientation, HDR,
//! which one is primary, and where they sit relative to each other.
//!
//! # Shape
//!
//! * **Reads** (`DisplayRead`) query CCD (`QueryDisplayConfig`) for ids,
//!   names, HDR and scale, and GDI for the current mode. They never validate,
//!   test or set anything, so they may run live.
//! * **Decisions are pure.** A [`DisplayChange`] ("set this display to
//!   1920x1080 at 144 Hz") becomes a [`DisplayPlan`] (the complete target
//!   geometry of every display) in [`plan_change`], which is plain data and
//!   unit-tested. The FFI only applies a finished plan.
//! * **Keep or revert.** Resolution, refresh, orientation and arrangement
//!   changes can blank a screen, so [`DisplayWrite::apply`] arms a revert
//!   watchdog (see [`Guarded`]): unless [`DisplayWrite::confirm`] arrives
//!   within the window, the previous layout is restored. The watchdog lives
//!   with the backend, not the UI, so the revert does not depend on the UI
//!   surviving. The journal records a change only on confirm.
//! * **Scale and HDR** are separate calls. Scale rests on an undocumented
//!   request (`scale.rs`) and HDR on an unresolved one, so the real backend
//!   offers them only when the owner opts in ([`super::Unverified`]).
//!
//! The real write path is `ChangeDisplaySettingsExW` with a `DEVMODEW` per
//! display, staged with `CDS_NORESET` and committed once (the standard
//! multi-monitor pattern). It deliberately differs from the research's CCD
//! suggestion for modes: a `DEVMODEW` taken from the enumerated list needs
//! less hand-built state than rewriting CCD source and target modes.

#[cfg(windows)]
mod real;
#[cfg(windows)]
pub(crate) mod scale;

mod fake;
mod guard;
mod plan;

pub use fake::{FakeDisplays, FakeRaw};
pub use guard::{Guarded, RawDisplays, RevertStatus, RevertToken};
pub use plan::{DisplayPlan, PlanEntry, plan_change, validate_plan};
#[cfg(windows)]
pub use real::SystemDisplays;

use crate::Error;
use std::time::Duration;

/// A stable monitor id (the monitor's device path), not a `\\.\DISPLAYn` name
/// and not an adapter LUID, both of which can change across reboots.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DisplayId(pub String);

/// Screen orientation (GDI's `dmDisplayOrientation`, 0 to 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orientation {
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

impl Orientation {
    pub const ALL: [Orientation; 4] = [
        Orientation::Landscape,
        Orientation::Portrait,
        Orientation::LandscapeFlipped,
        Orientation::PortraitFlipped,
    ];

    /// GDI's value, 0 to 3. (CCD's rotation is 1 to 4: do not mix them.)
    pub const fn to_gdi(self) -> u32 {
        match self {
            Orientation::Landscape => 0,
            Orientation::Portrait => 1,
            Orientation::LandscapeFlipped => 2,
            Orientation::PortraitFlipped => 3,
        }
    }

    pub fn from_gdi(n: u32) -> Option<Orientation> {
        Orientation::ALL.into_iter().find(|o| o.to_gdi() == n)
    }

    pub const fn is_portrait(self) -> bool {
        matches!(self, Orientation::Portrait | Orientation::PortraitFlipped)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Orientation::Landscape => "Landscape",
            Orientation::Portrait => "Portrait",
            Orientation::LandscapeFlipped => "Landscape (flipped)",
            Orientation::PortraitFlipped => "Portrait (flipped)",
        }
    }
}

/// A display mode in the panel's native (landscape) terms, whatever the
/// current orientation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Whole hertz, as GDI reports it (59.94 Hz shows as 60).
    pub refresh_hz: u32,
}

/// Keeps the distinct modes of a raw `EnumDisplaySettingsExW` listing:
/// 32-bit colour only, de-duplicated, normalised to landscape (a rotated
/// display lists swapped sizes) and sorted largest first, then fastest.
pub fn distinct_modes(
    raw: impl IntoIterator<Item = (u32, u32, u32, u32)>,
    rotated: bool,
) -> Vec<Mode> {
    let mut v: Vec<Mode> = raw
        .into_iter()
        .filter(|&(_, _, hz, bpp)| bpp >= 32 && hz > 1)
        .map(|(w, h, hz, _)| {
            if rotated {
                Mode {
                    width: h,
                    height: w,
                    refresh_hz: hz,
                }
            } else {
                Mode {
                    width: w,
                    height: h,
                    refresh_hz: hz,
                }
            }
        })
        .collect();
    v.sort_by_key(|m| std::cmp::Reverse((m.width, m.height, m.refresh_hz)));
    v.dedup();
    v
}

/// The distinct `(width, height)` pairs of a mode list, largest first.
pub fn resolutions(modes: &[Mode]) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = Vec::new();
    for m in modes {
        if !v.contains(&(m.width, m.height)) {
            v.push((m.width, m.height));
        }
    }
    v.sort_by(|a, b| b.cmp(a));
    v
}

/// The refresh rates available at one resolution, fastest first.
pub fn refresh_rates(modes: &[Mode], width: u32, height: u32) -> Vec<u32> {
    let mut v: Vec<u32> = modes
        .iter()
        .filter(|m| m.width == width && m.height == height)
        .map(|m| m.refresh_hz)
        .collect();
    v.sort_by(|a, b| b.cmp(a));
    v.dedup();
    v
}

/// The refresh rate to use after switching resolution: the current one if the
/// new resolution offers it, else the closest one.
pub fn nearest_refresh(rates: &[u32], wanted: u32) -> Option<u32> {
    rates
        .iter()
        .copied()
        .min_by_key(|r| (r.abs_diff(wanted), std::cmp::Reverse(*r)))
}

/// Windows' scale ladder.
pub const SCALE_STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// The scale choices of one display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScaleInfo {
    pub current: u32,
    pub recommended: u32,
    /// Every percent the display accepts, ascending.
    pub steps: Vec<u32>,
}

impl ScaleInfo {
    /// From the three relative offsets the (undocumented) read returns:
    /// `recommended = STEPS[-min_rel]`, `current = STEPS[-min_rel + cur_rel]`,
    /// largest `STEPS[-min_rel + max_rel]`; the smallest is 100 %. `None` if
    /// they do not fit the ladder (the layout changed in a newer Windows): no
    /// scale control then.
    pub fn from_relative(min_rel: i32, cur_rel: i32, max_rel: i32) -> Option<ScaleInfo> {
        let rec = usize::try_from(-i64::from(min_rel)).ok()?;
        let at = |rel: i32| -> Option<usize> {
            usize::try_from(i64::try_from(rec).ok()? + i64::from(rel)).ok()
        };
        let (cur, max) = (at(cur_rel)?, at(max_rel)?);
        if rec >= SCALE_STEPS.len() || cur >= SCALE_STEPS.len() || max >= SCALE_STEPS.len() {
            return None;
        }
        // The ladder starts at 100 %: `min_rel` is how far the recommended
        // step sits above it.
        let steps = SCALE_STEPS[..=max].to_vec();
        if cur > max {
            return None;
        }
        Some(ScaleInfo {
            current: SCALE_STEPS[cur],
            recommended: SCALE_STEPS[rec],
            steps,
        })
    }

    /// The offset from the recommended step that selects `percent`, for the
    /// set request. `None` if the display does not accept it.
    pub fn relative_for(&self, percent: u32) -> Option<i32> {
        if !self.steps.contains(&percent) {
            return None;
        }
        let ix = |p: u32| SCALE_STEPS.iter().position(|s| *s == p).map(|i| i as i32);
        Some(ix(percent)? - ix(self.recommended)?)
    }
}

/// HDR / advanced colour. Windows' v1 request conflates HDR with wide colour
/// gamut, so "supported" can mean either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrState {
    Unsupported,
    Off,
    On,
}

/// Where a display is and how it is set up right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayState {
    pub id: DisplayId,
    /// `\\.\DISPLAY1` and so on; valid for this session only.
    pub gdi_name: String,
    pub name: String,
    /// Top-left of the display in virtual-desktop pixels. May be negative.
    pub x: i32,
    pub y: i32,
    /// Size in the current orientation.
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub orientation: Orientation,
    pub primary: bool,
    pub hdr: HdrState,
    pub scale: Option<ScaleInfo>,
}

impl DisplayState {
    pub fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }

    /// The current mode in landscape terms.
    pub fn mode(&self) -> Mode {
        let (width, height) = if self.orientation.is_portrait() {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Mode {
            width,
            height,
            refresh_hz: self.refresh_hz,
        }
    }
}

/// Every active display, primary first by position.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DisplayLayout {
    pub displays: Vec<DisplayState>,
}

impl DisplayLayout {
    pub fn get(&self, id: &DisplayId) -> Option<&DisplayState> {
        self.displays.iter().find(|d| &d.id == id)
    }

    pub fn primary(&self) -> Option<&DisplayState> {
        self.displays.iter().find(|d| d.primary)
    }

    /// The geometry of every display, as an applicable plan.
    pub fn plan(&self) -> DisplayPlan {
        DisplayPlan {
            entries: self
                .displays
                .iter()
                .map(|d| PlanEntry {
                    id: d.id.clone(),
                    width: d.width,
                    height: d.height,
                    refresh_hz: d.refresh_hz,
                    orientation: d.orientation,
                    x: d.x,
                    y: d.y,
                    primary: d.primary,
                })
                .collect(),
        }
    }

    /// Whether the displays are all separate (extended). A duplicate
    /// ("mirror") layout has two displays at one position and is left to
    /// Windows.
    pub fn is_extended(&self) -> bool {
        plan::overlaps(&self.plan()).is_none()
    }
}

/// What the user can ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayChange {
    /// A resolution and refresh rate, in landscape terms.
    SetMode {
        id: DisplayId,
        mode: Mode,
    },
    SetOrientation {
        id: DisplayId,
        orientation: Orientation,
    },
    SetPrimary {
        id: DisplayId,
    },
    /// Moves a non-primary display's top-left corner.
    SetPosition {
        id: DisplayId,
        x: i32,
        y: i32,
    },
}

/// Why a display call did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayError {
    /// The display is no longer connected (or its id changed).
    Gone(DisplayId),
    /// The request cannot be satisfied (bad size, overlap, a gap, not
    /// supported by the monitor).
    Invalid(String),
    /// Nothing would change.
    NoChange,
    /// A previous change is still waiting to be kept or reverted.
    Busy,
    /// The keep window already ended and the layout was reverted.
    Expired,
    /// The feature is not enabled (undocumented interface, opt-in).
    Unsupported(&'static str),
    /// Windows refused.
    Os(Error),
}

impl std::fmt::Display for DisplayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DisplayError::Gone(_) => f.write_str("the display is no longer connected"),
            DisplayError::Invalid(m) => f.write_str(m),
            DisplayError::NoChange => f.write_str("nothing to change"),
            DisplayError::Busy => f.write_str("keep or revert the last change first"),
            DisplayError::Expired => f.write_str("the change was already reverted"),
            DisplayError::Unsupported(m) => write!(f, "{m} is not available here"),
            DisplayError::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DisplayError {}

impl From<Error> for DisplayError {
    fn from(e: Error) -> Self {
        DisplayError::Os(e)
    }
}

/// Reads. Cheap except [`DisplayRead::modes`].
pub trait DisplayRead: Send + Sync {
    /// The active displays. About a millisecond. Blocking.
    fn layout(&self) -> Result<DisplayLayout, DisplayError>;

    /// The modes a display supports. 100 to 150 ms per display: load it only
    /// when the user opens a list, off the UI thread.
    fn modes(&self, id: &DisplayId) -> Result<Vec<Mode>, DisplayError>;
}

/// The result of an applied change that is waiting to be kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRevert {
    pub token: RevertToken,
    /// How long the user has to keep it.
    pub window: Duration,
    /// The layout that comes back if the window ends.
    pub before: DisplayPlan,
    /// What was applied.
    pub after: DisplayPlan,
}

/// What a kept change did, for the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub before: DisplayPlan,
    /// The layout Windows actually ended with (it may adjust a request).
    pub after: DisplayPlan,
}

/// Writes. Per-user; no elevation.
pub trait DisplayWrite: Send + Sync {
    /// Plans `change` against the current layout, applies it, and arms the
    /// revert watchdog for `window`. Fails with [`DisplayError::Busy`] while a
    /// previous change is pending.
    fn apply(
        &self,
        change: &DisplayChange,
        window: Duration,
    ) -> Result<PendingRevert, DisplayError>;

    /// Keeps the pending change and disarms the watchdog.
    fn confirm(&self, token: RevertToken) -> Result<ApplyOutcome, DisplayError>;

    /// Reverts now (the user pressed Revert).
    fn revert(&self, token: RevertToken) -> Result<(), DisplayError>;

    /// Where a change stands.
    fn status(&self, token: RevertToken) -> RevertStatus;

    /// Puts a previously kept layout back (undo). No keep window: it is a
    /// state the user already had. Fails with [`DisplayError::Gone`] if a
    /// display in `target` is missing.
    fn restore(&self, target: &DisplayPlan) -> Result<(), DisplayError>;

    /// Whether [`DisplayWrite::set_scale`] is available (undocumented).
    fn supports_scale(&self) -> bool;
    /// Whether [`DisplayWrite::set_hdr`] is available (unresolved).
    fn supports_hdr(&self) -> bool;

    /// Sets a scale percent that the display's [`ScaleInfo`] offers.
    fn set_scale(&self, id: &DisplayId, percent: u32) -> Result<(), DisplayError>;

    /// Turns HDR on or off, then re-reads: if Windows did not change it, the
    /// result is an error.
    fn set_hdr(&self, id: &DisplayId, on: bool) -> Result<(), DisplayError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_gdi_values_are_zero_based() {
        for (i, o) in Orientation::ALL.into_iter().enumerate() {
            assert_eq!(o.to_gdi(), i as u32);
            assert_eq!(Orientation::from_gdi(i as u32), Some(o));
        }
        assert_eq!(Orientation::from_gdi(4), None);
        assert!(Orientation::Portrait.is_portrait());
        assert!(!Orientation::LandscapeFlipped.is_portrait());
    }

    #[test]
    fn mode_lists_are_filtered_normalised_and_sorted() {
        let raw = [
            (1920, 1080, 60, 32),
            (1920, 1080, 60, 32), // duplicate
            (1920, 1080, 144, 32),
            (1920, 1080, 144, 16), // 16-bit: dropped
            (2560, 1440, 240, 32),
            (640, 480, 1, 32), // the "default" pseudo-rate: dropped
            (1280, 720, 60, 32),
        ];
        let m = distinct_modes(raw, false);
        assert_eq!(
            m,
            [
                Mode {
                    width: 2560,
                    height: 1440,
                    refresh_hz: 240
                },
                Mode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 144
                },
                Mode {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60
                },
                Mode {
                    width: 1280,
                    height: 720,
                    refresh_hz: 60
                },
            ]
        );
        assert_eq!(resolutions(&m), [(2560, 1440), (1920, 1080), (1280, 720)]);
        assert_eq!(refresh_rates(&m, 1920, 1080), [144, 60]);
        assert!(refresh_rates(&m, 800, 600).is_empty());
        // A rotated display lists swapped sizes; they come back landscape.
        let rotated = distinct_modes([(1080, 1920, 60, 32)], true);
        assert_eq!(
            rotated,
            [Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 60
            }]
        );
    }

    #[test]
    fn nearest_refresh_prefers_the_exact_then_the_closest_then_the_faster() {
        assert_eq!(nearest_refresh(&[144, 60], 60), Some(60));
        assert_eq!(nearest_refresh(&[144, 60], 120), Some(144));
        assert_eq!(
            nearest_refresh(&[100, 60], 80),
            Some(100),
            "tie goes faster"
        );
        assert_eq!(nearest_refresh(&[], 60), None);
    }

    #[test]
    fn scale_steps_from_the_relative_triple() {
        // The probe result: min 0, cur 0, max 5 -> 100 % recommended and
        // current, up to 225 %.
        let s = ScaleInfo::from_relative(0, 0, 5).unwrap();
        assert_eq!((s.current, s.recommended), (100, 100));
        assert_eq!(s.steps, [100, 125, 150, 175, 200, 225]);
        // A high-DPI panel recommends 150 %, user chose 200 %, can go to 300 %.
        let s = ScaleInfo::from_relative(-2, 2, 5).unwrap();
        assert_eq!((s.current, s.recommended), (200, 150));
        assert_eq!(s.steps.first(), Some(&100));
        assert_eq!(s.steps.last(), Some(&300));
        assert_eq!(s.relative_for(200), Some(2));
        assert_eq!(s.relative_for(150), Some(0));
        assert_eq!(
            s.relative_for(125),
            Some(-1),
            "below the recommended is offered"
        );
        assert_eq!(s.relative_for(350), None, "above the display's maximum");
        // Nonsense from a future Windows: no scale control.
        assert_eq!(ScaleInfo::from_relative(0, 0, 40), None);
        assert_eq!(ScaleInfo::from_relative(5, 0, 1), None);
        assert_eq!(ScaleInfo::from_relative(0, 3, 1), None, "current above max");
    }
}
