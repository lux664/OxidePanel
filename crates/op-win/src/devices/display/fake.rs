//! An in-memory display backend: invented monitors, a mode list per display,
//! and switches to exercise the failure and auto-revert paths.

use super::guard::{Guarded, RawDisplays};
use super::{
    DisplayError, DisplayId, DisplayLayout, DisplayPlan, DisplayState, HdrState, Mode, Orientation,
    ScaleInfo, validate_plan,
};
use std::sync::{Mutex, MutexGuard};

/// The fake backend behind [`FakeDisplays`].
#[derive(Debug)]
pub struct FakeRaw {
    state: Mutex<FakeState>,
}

#[derive(Debug)]
struct FakeState {
    layout: DisplayLayout,
    modes: Vec<Mode>,
    applied: Vec<DisplayPlan>,
    supports_scale: bool,
    supports_hdr: bool,
    reject_apply: bool,
    break_next_apply: bool,
    blank: bool,
    fail_apply: bool,
}

/// A guarded fake. Manual mode: tests play the timeout with
/// `expire()`. The fixture shape is the owner's desk with invented names: a
/// 2560x1440 240 Hz main display and a 1920x1080 one to its left, lower.
pub type FakeDisplays = Guarded<FakeRaw>;

impl Guarded<FakeRaw> {
    pub fn with_fixture() -> FakeDisplays {
        Guarded::manual(FakeRaw::fixture())
    }

    /// Same, with a real watchdog thread (for one timing test).
    pub fn with_fixture_and_watchdog() -> FakeDisplays {
        Guarded::with_watchdog(FakeRaw::fixture())
    }
}

impl FakeRaw {
    fn fixture() -> FakeRaw {
        let modes = vec![
            Mode {
                width: 2560,
                height: 1440,
                refresh_hz: 240,
            },
            Mode {
                width: 2560,
                height: 1440,
                refresh_hz: 144,
            },
            Mode {
                width: 2560,
                height: 1440,
                refresh_hz: 60,
            },
            Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 144,
            },
            Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            },
            Mode {
                width: 1280,
                height: 720,
                refresh_hz: 60,
            },
        ];
        let scale = |cur| ScaleInfo::from_relative(0, cur, 5);
        FakeRaw {
            state: Mutex::new(FakeState {
                layout: DisplayLayout {
                    displays: vec![
                        DisplayState {
                            id: DisplayId("fake-monitor-1".into()),
                            gdi_name: r"\\.\DISPLAY1".into(),
                            name: "Contoso 27 inch".into(),
                            x: 0,
                            y: 0,
                            width: 2560,
                            height: 1440,
                            refresh_hz: 240,
                            orientation: Orientation::Landscape,
                            primary: true,
                            hdr: HdrState::Off,
                            scale: scale(0),
                        },
                        DisplayState {
                            id: DisplayId("fake-monitor-2".into()),
                            gdi_name: r"\\.\DISPLAY2".into(),
                            name: "Fabrikam 24 inch".into(),
                            x: -1920,
                            y: 182,
                            width: 1920,
                            height: 1080,
                            refresh_hz: 60,
                            orientation: Orientation::Landscape,
                            primary: false,
                            hdr: HdrState::Unsupported,
                            scale: scale(0),
                        },
                    ],
                },
                modes,
                applied: Vec::new(),
                supports_scale: true,
                supports_hdr: true,
                reject_apply: false,
                break_next_apply: false,
                blank: false,
                fail_apply: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Windows refuses every apply (the monitor rejects the mode).
    pub fn set_reject_apply(&self, on: bool) {
        self.lock().reject_apply = on;
    }

    /// Every apply fails, including a revert (the worst case).
    pub fn set_fail_apply(&self, on: bool) {
        self.lock().fail_apply = on;
    }

    /// The next apply "succeeds" but leaves the screen blank, so the user
    /// can never confirm: only the revert watchdog can recover.
    pub fn break_next_apply(&self) {
        self.lock().break_next_apply = true;
    }

    /// Whether the screen is blank right now.
    pub fn blank(&self) -> bool {
        self.lock().blank
    }

    pub fn set_supports(&self, scale: bool, hdr: bool) {
        let mut s = self.lock();
        s.supports_scale = scale;
        s.supports_hdr = hdr;
    }

    /// Every plan applied so far, in order.
    pub fn applied(&self) -> Vec<DisplayPlan> {
        self.lock().applied.clone()
    }

    /// A display's current state.
    pub fn display(&self, id: &str) -> Option<DisplayState> {
        self.lock()
            .layout
            .displays
            .iter()
            .find(|d| d.id.0 == id)
            .cloned()
    }
}

impl RawDisplays for FakeRaw {
    fn layout(&self) -> Result<DisplayLayout, DisplayError> {
        Ok(self.lock().layout.clone())
    }

    fn modes(&self, id: &DisplayId) -> Result<Vec<Mode>, DisplayError> {
        let s = self.lock();
        if s.layout.get(id).is_none() {
            return Err(DisplayError::Gone(id.clone()));
        }
        Ok(s.modes.clone())
    }

    fn apply_plan(&self, plan: &DisplayPlan) -> Result<(), DisplayError> {
        let mut s = self.lock();
        if s.fail_apply {
            return Err(DisplayError::Invalid("injected failure".into()));
        }
        // Validate everything before changing anything.
        validate_plan(plan)?;
        for e in &plan.entries {
            let d = s
                .layout
                .get(&e.id)
                .ok_or_else(|| DisplayError::Gone(e.id.clone()))?;
            let _ = d;
            let landscape = if e.orientation.is_portrait() {
                Mode {
                    width: e.height,
                    height: e.width,
                    refresh_hz: e.refresh_hz,
                }
            } else {
                Mode {
                    width: e.width,
                    height: e.height,
                    refresh_hz: e.refresh_hz,
                }
            };
            if !s.modes.contains(&landscape) {
                return Err(DisplayError::Invalid(
                    "the monitor does not support that mode".into(),
                ));
            }
        }
        if s.reject_apply {
            return Err(DisplayError::Invalid("the monitor refused the mode".into()));
        }
        for e in &plan.entries {
            if let Some(d) = s.layout.displays.iter_mut().find(|d| d.id == e.id) {
                d.x = e.x;
                d.y = e.y;
                d.width = e.width;
                d.height = e.height;
                d.refresh_hz = e.refresh_hz;
                d.orientation = e.orientation;
                d.primary = e.primary;
            }
        }
        s.blank = std::mem::take(&mut s.break_next_apply);
        s.applied.push(plan.clone());
        Ok(())
    }

    fn supports_scale(&self) -> bool {
        self.lock().supports_scale
    }

    fn supports_hdr(&self) -> bool {
        self.lock().supports_hdr
    }

    fn set_scale(&self, id: &DisplayId, percent: u32) -> Result<(), DisplayError> {
        let mut s = self.lock();
        let d = s
            .layout
            .displays
            .iter_mut()
            .find(|d| &d.id == id)
            .ok_or_else(|| DisplayError::Gone(id.clone()))?;
        let info = d
            .scale
            .as_mut()
            .ok_or(DisplayError::Unsupported("changing the scale"))?;
        if !info.steps.contains(&percent) {
            return Err(DisplayError::Invalid("that scale is not offered".into()));
        }
        info.current = percent;
        Ok(())
    }

    fn set_hdr(&self, id: &DisplayId, on: bool) -> Result<(), DisplayError> {
        let mut s = self.lock();
        let d = s
            .layout
            .displays
            .iter_mut()
            .find(|d| &d.id == id)
            .ok_or_else(|| DisplayError::Gone(id.clone()))?;
        if d.hdr == HdrState::Unsupported {
            return Err(DisplayError::Unsupported("HDR on this display"));
        }
        d.hdr = if on { HdrState::On } else { HdrState::Off };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DisplayChange, DisplayRead, DisplayWrite, RevertStatus, plan_change};
    use super::*;
    use std::time::Duration;

    const W: Duration = Duration::from_secs(15);

    fn id(s: &str) -> DisplayId {
        DisplayId(s.into())
    }

    fn mode(w: u32, h: u32, hz: u32) -> Mode {
        Mode {
            width: w,
            height: h,
            refresh_hz: hz,
        }
    }

    fn set_mode(
        f: &FakeDisplays,
        d: &str,
        m: Mode,
    ) -> Result<super::super::PendingRevert, DisplayError> {
        f.apply(&DisplayChange::SetMode { id: id(d), mode: m }, W)
    }

    #[test]
    fn kept_change_is_returned_for_the_journal() {
        let f = FakeDisplays::with_fixture();
        let p = set_mode(&f, "fake-monitor-1", mode(1920, 1080, 144)).unwrap();
        assert!(matches!(f.status(p.token), RevertStatus::Pending { .. }));
        let out = f.confirm(p.token).unwrap();
        assert_eq!(out.before, p.before);
        assert_eq!(
            out.after.get(&id("fake-monitor-1")).unwrap().refresh_hz,
            144
        );
        assert_eq!(f.status(p.token), RevertStatus::Kept);
        assert_eq!(f.raw().display("fake-monitor-1").unwrap().width, 1920);
        // Confirming twice is refused.
        assert_eq!(f.confirm(p.token), Err(DisplayError::Expired));
    }

    #[test]
    fn an_unconfirmed_change_reverts_when_the_window_ends() {
        let f = FakeDisplays::with_fixture();
        let before = f.layout().unwrap();
        f.raw().break_next_apply();
        let p = set_mode(&f, "fake-monitor-1", mode(1280, 720, 60)).unwrap();
        assert!(f.raw().blank(), "the user cannot see anything to confirm");
        f.expire();
        assert_eq!(f.status(p.token), RevertStatus::Reverted);
        assert!(!f.raw().blank());
        assert_eq!(f.layout().unwrap(), before);
        assert_eq!(f.confirm(p.token), Err(DisplayError::Expired));
    }

    #[test]
    fn a_pending_change_blocks_the_next_one_and_undo() {
        let f = FakeDisplays::with_fixture();
        let p = set_mode(&f, "fake-monitor-2", mode(1280, 720, 60)).unwrap();
        assert_eq!(
            set_mode(&f, "fake-monitor-1", mode(1920, 1080, 60)).unwrap_err(),
            DisplayError::Busy
        );
        assert_eq!(f.restore(&p.before), Err(DisplayError::Busy));
        f.revert(p.token).unwrap();
        assert_eq!(f.status(p.token), RevertStatus::Reverted);
        set_mode(&f, "fake-monitor-1", mode(1920, 1080, 60)).unwrap();
    }

    #[test]
    fn a_refused_or_invalid_apply_changes_nothing_and_arms_nothing() {
        let f = FakeDisplays::with_fixture();
        f.raw().set_reject_apply(true);
        assert!(set_mode(&f, "fake-monitor-1", mode(1920, 1080, 144)).is_err());
        f.raw().set_reject_apply(false);
        // A mode the monitor does not offer.
        assert!(set_mode(&f, "fake-monitor-1", mode(1600, 900, 60)).is_err());
        assert!(f.raw().applied().is_empty());
        // Not busy afterwards.
        set_mode(&f, "fake-monitor-1", mode(1920, 1080, 144)).unwrap();
    }

    #[test]
    fn a_failed_revert_is_reported_not_hidden() {
        let f = FakeDisplays::with_fixture();
        let p = set_mode(&f, "fake-monitor-1", mode(1920, 1080, 144)).unwrap();
        f.raw().set_fail_apply(true);
        f.expire();
        assert!(matches!(f.status(p.token), RevertStatus::RevertFailed(_)));
    }

    #[test]
    fn watchdog_thread_reverts_on_its_own() {
        let f = FakeDisplays::with_fixture_and_watchdog();
        let before = f.layout().unwrap();
        let p = f
            .apply(
                &DisplayChange::SetMode {
                    id: id("fake-monitor-1"),
                    mode: mode(1920, 1080, 60),
                },
                Duration::from_millis(40),
            )
            .unwrap();
        for _ in 0..200 {
            if f.status(p.token) == RevertStatus::Reverted {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(f.status(p.token), RevertStatus::Reverted);
        assert_eq!(f.layout().unwrap(), before);
    }

    #[test]
    fn watchdog_leaves_a_confirmed_change_alone() {
        let f = FakeDisplays::with_fixture_and_watchdog();
        let p = f
            .apply(
                &DisplayChange::SetMode {
                    id: id("fake-monitor-1"),
                    mode: mode(1920, 1080, 60),
                },
                Duration::from_millis(60),
            )
            .unwrap();
        f.confirm(p.token).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(f.status(p.token), RevertStatus::Kept);
        assert_eq!(f.raw().display("fake-monitor-1").unwrap().width, 1920);
    }

    #[test]
    fn restore_puts_a_kept_layout_back_and_checks_displays_exist() {
        let f = FakeDisplays::with_fixture();
        let p = set_mode(&f, "fake-monitor-1", mode(1920, 1080, 144)).unwrap();
        let out = f.confirm(p.token).unwrap();
        f.restore(&out.before).unwrap();
        assert_eq!(f.raw().display("fake-monitor-1").unwrap().refresh_hz, 240);
        let mut gone = out.before.clone();
        gone.entries[1].id = id("unplugged");
        assert_eq!(f.restore(&gone), Err(DisplayError::Gone(id("unplugged"))));
        // A plan Windows would reject is refused before anything changes.
        let mut bad = out.before.clone();
        bad.entries[1].x = -5000;
        assert!(matches!(f.restore(&bad), Err(DisplayError::Invalid(_))));
    }

    #[test]
    fn primary_and_rotation_go_through_the_same_guard() {
        let f = FakeDisplays::with_fixture();
        let p = f
            .apply(
                &DisplayChange::SetPrimary {
                    id: id("fake-monitor-2"),
                },
                W,
            )
            .unwrap();
        f.confirm(p.token).unwrap();
        assert!(f.raw().display("fake-monitor-2").unwrap().primary);
        let p = f
            .apply(
                &DisplayChange::SetOrientation {
                    id: id("fake-monitor-2"),
                    orientation: Orientation::Portrait,
                },
                W,
            )
            .unwrap();
        f.expire();
        assert_eq!(f.status(p.token), RevertStatus::Reverted);
        assert_eq!(
            f.raw().display("fake-monitor-2").unwrap().orientation,
            Orientation::Landscape
        );
        // The planner and the fake agree on the geometry of a valid plan.
        let before = f.layout().unwrap().plan();
        assert!(
            plan_change(
                &before,
                &DisplayChange::SetPrimary {
                    id: id("fake-monitor-2")
                }
            )
            .is_err()
        );
    }

    #[test]
    fn scale_and_hdr_respect_capability_and_support() {
        let f = FakeDisplays::with_fixture();
        f.set_scale(&id("fake-monitor-1"), 150).unwrap();
        assert_eq!(
            f.raw()
                .display("fake-monitor-1")
                .unwrap()
                .scale
                .unwrap()
                .current,
            150
        );
        assert!(matches!(
            f.set_scale(&id("fake-monitor-1"), 400),
            Err(DisplayError::Invalid(_))
        ));
        f.set_hdr(&id("fake-monitor-1"), true).unwrap();
        assert_eq!(f.raw().display("fake-monitor-1").unwrap().hdr, HdrState::On);
        assert!(matches!(
            f.set_hdr(&id("fake-monitor-2"), true),
            Err(DisplayError::Unsupported(_))
        ));
        f.raw().set_supports(false, false);
        assert!(!f.supports_scale() && !f.supports_hdr());
        assert!(matches!(
            f.set_scale(&id("fake-monitor-1"), 100),
            Err(DisplayError::Unsupported(_))
        ));
        assert!(matches!(
            f.set_hdr(&id("fake-monitor-1"), false),
            Err(DisplayError::Unsupported(_))
        ));
    }

    #[test]
    fn modes_are_read_per_display() {
        let f = FakeDisplays::with_fixture();
        assert_eq!(f.modes(&id("fake-monitor-1")).unwrap().len(), 6);
        assert_eq!(f.modes(&id("nope")), Err(DisplayError::Gone(id("nope"))));
    }
}
