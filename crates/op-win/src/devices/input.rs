//! Mouse and keyboard settings: pointer speed, pointer precision, button
//! swap, scroll lines, double-click time, key repeat delay and rate.
//!
//! All are per-user and documented (`SystemParametersInfoW`). A change is a
//! typed [`InputSetting`] (a key and a validated value), which is also what
//! the undo journal stores. Sliders fire on every drag step, so a write says
//! whether to broadcast `WM_SETTINGCHANGE` ([`InputWrite::set`]'s `notify`):
//! the page writes every step without it and sends one final write with it.

use crate::Error;
use op_core::Value;
use std::sync::Mutex;

/// Which setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputKey {
    /// 1 to 20.
    PointerSpeed,
    /// "Enhance pointer precision": 0 or 1.
    EnhancePrecision,
    /// Primary button is the right one: 0 or 1.
    SwapButtons,
    /// Lines per wheel notch, 1 to 100, or [`WHEEL_PAGE`] for one page.
    WheelLines,
    /// Milliseconds, 200 to 900.
    DoubleClickMs,
    /// 0 to 3 (250, 500, 750, 1000 ms).
    RepeatDelay,
    /// 0 (slow) to 31 (fast).
    RepeatRate,
}

/// The [`InputKey::WheelLines`] value meaning "one screen at a time".
pub const WHEEL_PAGE: i64 = -1;

impl InputKey {
    pub const ALL: [InputKey; 7] = [
        InputKey::PointerSpeed,
        InputKey::EnhancePrecision,
        InputKey::SwapButtons,
        InputKey::WheelLines,
        InputKey::DoubleClickMs,
        InputKey::RepeatDelay,
        InputKey::RepeatRate,
    ];

    /// The journal key.
    pub const fn id(self) -> &'static str {
        match self {
            InputKey::PointerSpeed => "mouse.speed",
            InputKey::EnhancePrecision => "mouse.precision",
            InputKey::SwapButtons => "mouse.swap",
            InputKey::WheelLines => "mouse.wheel",
            InputKey::DoubleClickMs => "mouse.doubleclick",
            InputKey::RepeatDelay => "keyboard.delay",
            InputKey::RepeatRate => "keyboard.rate",
        }
    }

    pub fn from_id(id: &str) -> Option<InputKey> {
        InputKey::ALL.into_iter().find(|k| k.id() == id)
    }

    /// The inclusive range of valid values (wheel: plus [`WHEEL_PAGE`]).
    pub const fn range(self) -> (i64, i64) {
        match self {
            InputKey::PointerSpeed => (1, 20),
            InputKey::EnhancePrecision | InputKey::SwapButtons => (0, 1),
            InputKey::WheelLines => (1, 100),
            InputKey::DoubleClickMs => (200, 900),
            InputKey::RepeatDelay => (0, 3),
            InputKey::RepeatRate => (0, 31),
        }
    }

    /// A short name for sentences in the journal ("Pointer speed").
    pub const fn label(self) -> &'static str {
        match self {
            InputKey::PointerSpeed => "Pointer speed",
            InputKey::EnhancePrecision => "Enhance pointer precision",
            InputKey::SwapButtons => "Primary mouse button",
            InputKey::WheelLines => "Scroll lines",
            InputKey::DoubleClickMs => "Double-click speed",
            InputKey::RepeatDelay => "Key repeat delay",
            InputKey::RepeatRate => "Key repeat rate",
        }
    }
}

/// A validated value for one [`InputKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSetting {
    key: InputKey,
    value: i64,
}

impl InputSetting {
    /// Validates `value` against the key's range.
    pub fn new(key: InputKey, value: i64) -> Result<InputSetting, Error> {
        let (lo, hi) = key.range();
        let ok = (lo..=hi).contains(&value) || (key == InputKey::WheelLines && value == WHEEL_PAGE);
        if ok {
            Ok(InputSetting { key, value })
        } else {
            Err(Error::new(
                "validate a mouse or keyboard setting",
                format!("{} out of range", key.label()),
            ))
        }
    }

    pub fn key(&self) -> InputKey {
        self.key
    }

    pub fn value(&self) -> i64 {
        self.value
    }

    /// The journal value.
    pub fn to_value(&self) -> Value {
        Value::Int(self.value)
    }

    /// Parses a journal key and value back.
    pub fn from_journal(key: &str, v: &Value) -> Option<InputSetting> {
        let Value::Int(n) = v else { return None };
        InputSetting::new(InputKey::from_id(key)?, *n).ok()
    }
}

/// The mouse settings Windows holds for this user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseSettings {
    pub pointer_speed: u32,
    pub enhance_precision: bool,
    pub swap_buttons: bool,
    /// Lines per notch; [`WHEEL_PAGE`] as a negative means a page.
    pub wheel_lines: i64,
    pub double_click_ms: u32,
}

/// The keyboard settings Windows holds for this user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardSettings {
    pub repeat_delay: u32,
    pub repeat_rate: u32,
}

impl MouseSettings {
    /// The Windows defaults.
    pub const DEFAULT: MouseSettings = MouseSettings {
        pointer_speed: 10,
        enhance_precision: true,
        swap_buttons: false,
        wheel_lines: 3,
        double_click_ms: 500,
    };
}

impl KeyboardSettings {
    /// The Windows defaults.
    pub const DEFAULT: KeyboardSettings = KeyboardSettings {
        repeat_delay: 1,
        repeat_rate: 31,
    };
}

/// Reads. Cheap (microseconds) but still blocking.
pub trait InputRead: Send + Sync {
    fn mouse(&self) -> Result<MouseSettings, Error>;
    fn keyboard(&self) -> Result<KeyboardSettings, Error>;

    /// The current value of one setting.
    fn get(&self, key: InputKey) -> Result<InputSetting, Error> {
        let m = self.mouse()?;
        let k = self.keyboard()?;
        let v = match key {
            InputKey::PointerSpeed => i64::from(m.pointer_speed),
            InputKey::EnhancePrecision => i64::from(m.enhance_precision),
            InputKey::SwapButtons => i64::from(m.swap_buttons),
            InputKey::WheelLines => m.wheel_lines,
            InputKey::DoubleClickMs => i64::from(m.double_click_ms),
            InputKey::RepeatDelay => i64::from(k.repeat_delay),
            InputKey::RepeatRate => i64::from(k.repeat_rate),
        };
        // A value Windows reports outside our range (a registry edit) is
        // clamped for display; writing it back is still our own validation.
        let (lo, hi) = key.range();
        let v = if key == InputKey::WheelLines && v == WHEEL_PAGE {
            v
        } else {
            v.clamp(lo, hi)
        };
        InputSetting::new(key, v)
    }
}

/// Writes. Per-user; no elevation.
pub trait InputWrite: Send + Sync {
    /// Persists one setting to the user's profile. With `notify`, also
    /// broadcasts `WM_SETTINGCHANGE` (synchronous, can stall on a hung
    /// window: only on the final write of a gesture).
    fn set(&self, setting: InputSetting, notify: bool) -> Result<(), Error>;
}

// --- Fake -----------------------------------------------------------------

/// In-memory settings with a log of every write.
#[derive(Debug)]
pub struct FakeInput {
    state: Mutex<FakeState>,
}

#[derive(Debug)]
struct FakeState {
    mouse: MouseSettings,
    keyboard: KeyboardSettings,
    writes: Vec<(InputSetting, bool)>,
    fail: bool,
}

impl FakeInput {
    /// Windows defaults, except pointer speed 8 so tests see a non-default.
    pub fn new() -> FakeInput {
        FakeInput {
            state: Mutex::new(FakeState {
                mouse: MouseSettings {
                    pointer_speed: 8,
                    ..MouseSettings::DEFAULT
                },
                keyboard: KeyboardSettings::DEFAULT,
                writes: Vec::new(),
                fail: false,
            }),
        }
    }

    /// Makes every write fail (reads still work).
    pub fn set_fail_writes(&self, fail: bool) {
        self.lock().fail = fail;
    }

    /// Every write so far, in order, with its `notify` flag.
    pub fn writes(&self) -> Vec<(InputSetting, bool)> {
        self.lock().writes.clone()
    }

    /// How many writes asked for a `WM_SETTINGCHANGE` broadcast.
    pub fn broadcasts(&self) -> usize {
        self.lock().writes.iter().filter(|(_, n)| *n).count()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for FakeInput {
    fn default() -> Self {
        FakeInput::new()
    }
}

impl InputRead for FakeInput {
    fn mouse(&self) -> Result<MouseSettings, Error> {
        Ok(self.lock().mouse)
    }

    fn keyboard(&self) -> Result<KeyboardSettings, Error> {
        Ok(self.lock().keyboard)
    }
}

impl InputWrite for FakeInput {
    fn set(&self, s: InputSetting, notify: bool) -> Result<(), Error> {
        let mut st = self.lock();
        if st.fail {
            return Err(Error::new("write a mouse or keyboard setting", "injected"));
        }
        let v = s.value();
        match s.key() {
            InputKey::PointerSpeed => st.mouse.pointer_speed = v as u32,
            InputKey::EnhancePrecision => st.mouse.enhance_precision = v != 0,
            InputKey::SwapButtons => st.mouse.swap_buttons = v != 0,
            InputKey::WheelLines => st.mouse.wheel_lines = v,
            InputKey::DoubleClickMs => st.mouse.double_click_ms = v as u32,
            InputKey::RepeatDelay => st.keyboard.repeat_delay = v as u32,
            InputKey::RepeatRate => st.keyboard.repeat_rate = v as u32,
        }
        st.writes.push((s, notify));
        Ok(())
    }
}

// --- Real -----------------------------------------------------------------

/// The real settings, over `SystemParametersInfoW`. Reads may run live;
/// [`InputWrite::set`] is written for review and never run in development.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemInput;

#[cfg(windows)]
mod real {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_SWAPBUTTON, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED, SPI_GETMOUSE,
        SPI_GETMOUSESPEED, SPI_GETWHEELSCROLLLINES, SPI_SETDOUBLECLICKTIME, SPI_SETKEYBOARDDELAY,
        SPI_SETKEYBOARDSPEED, SPI_SETMOUSE, SPI_SETMOUSEBUTTONSWAP, SPI_SETMOUSESPEED,
        SPI_SETWHEELSCROLLLINES, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
        SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };

    /// `WHEEL_PAGESCROLL`: the crate has no constant for it.
    const WHEEL_PAGESCROLL: u32 = u32::MAX;

    fn get_u32(action: SYSTEM_PARAMETERS_INFO_ACTION, what: &'static str) -> Result<u32, Error> {
        let mut v: u32 = 0;
        // SAFETY: the getters for these actions write one UINT through
        // `pvparam`, which points at a live u32; `uiparam` is unused.
        unsafe {
            SystemParametersInfoW(
                action,
                0,
                Some((&mut v as *mut u32).cast::<c_void>()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .map_err(|e| Error::win(what, e))?;
        Ok(v)
    }

    fn get_mouse_triple() -> Result<[i32; 3], Error> {
        let mut v = [0i32; 3];
        // SAFETY: SPI_GETMOUSE writes exactly three INTs to `pvparam`.
        unsafe {
            SystemParametersInfoW(
                SPI_GETMOUSE,
                0,
                Some(v.as_mut_ptr().cast::<c_void>()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .map_err(|e| Error::win("read pointer precision", e))?;
        Ok(v)
    }

    impl InputRead for SystemInput {
        fn mouse(&self) -> Result<MouseSettings, Error> {
            let lines = get_u32(SPI_GETWHEELSCROLLLINES, "read scroll lines")?;
            // SAFETY: plain getters with no arguments.
            let (swap, dbl) = unsafe { (GetSystemMetrics(SM_SWAPBUTTON), GetDoubleClickTime()) };
            Ok(MouseSettings {
                pointer_speed: get_u32(SPI_GETMOUSESPEED, "read pointer speed")?,
                enhance_precision: get_mouse_triple()?[2] != 0,
                swap_buttons: swap != 0,
                wheel_lines: if lines == WHEEL_PAGESCROLL {
                    WHEEL_PAGE
                } else {
                    i64::from(lines)
                },
                double_click_ms: dbl,
            })
        }

        fn keyboard(&self) -> Result<KeyboardSettings, Error> {
            Ok(KeyboardSettings {
                repeat_delay: get_u32(SPI_GETKEYBOARDDELAY, "read key repeat delay")?,
                repeat_rate: get_u32(SPI_GETKEYBOARDSPEED, "read key repeat rate")?,
            })
        }
    }

    impl InputWrite for SystemInput {
        /// **Never run in development.** Each branch is one documented
        /// `SPI_SET*` call with `SPIF_UPDATEINIFILE` (persist to HKCU), plus
        /// `SPIF_SENDCHANGE` (broadcast) only when `notify`.
        fn set(&self, s: InputSetting, notify: bool) -> Result<(), Error> {
            let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(
                SPIF_UPDATEINIFILE.0 | if notify { SPIF_SENDCHANGE.0 } else { 0 },
            );
            let v = s.value();
            let (action, uiparam, pv, what): (_, u32, Option<*mut c_void>, &'static str) =
                match s.key() {
                    // The speed travels *by value* in `pvparam`.
                    InputKey::PointerSpeed => (
                        SPI_SETMOUSESPEED,
                        0,
                        Some(v as usize as *mut c_void),
                        "set pointer speed",
                    ),
                    InputKey::SwapButtons => {
                        (SPI_SETMOUSEBUTTONSWAP, v as u32, None, "swap mouse buttons")
                    }
                    InputKey::WheelLines => (
                        SPI_SETWHEELSCROLLLINES,
                        if v == WHEEL_PAGE {
                            WHEEL_PAGESCROLL
                        } else {
                            v as u32
                        },
                        None,
                        "set scroll lines",
                    ),
                    InputKey::DoubleClickMs => (
                        SPI_SETDOUBLECLICKTIME,
                        v as u32,
                        None,
                        "set double-click time",
                    ),
                    InputKey::RepeatDelay => {
                        (SPI_SETKEYBOARDDELAY, v as u32, None, "set key repeat delay")
                    }
                    InputKey::RepeatRate => {
                        (SPI_SETKEYBOARDSPEED, v as u32, None, "set key repeat rate")
                    }
                    InputKey::EnhancePrecision => return set_precision(v != 0, flags),
                };
            // SAFETY: each action above takes its argument in `uiparam` or
            // by value in `pvparam`, exactly as built here; no pointer is
            // dereferenced by the OS for these actions.
            unsafe { SystemParametersInfoW(action, uiparam, pv, flags) }
                .map_err(|e| Error::win(what, e))
        }
    }

    /// "Enhance pointer precision" is the third element of the mouse triple.
    /// Enabling uses Windows' own `[6, 10, 1]`; disabling `[0, 0, 0]`.
    fn set_precision(on: bool, flags: SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS) -> Result<(), Error> {
        let mut v: [i32; 3] = if on { [6, 10, 1] } else { [0, 0, 0] };
        // SAFETY: SPI_SETMOUSE reads exactly three INTs from `pvparam`.
        unsafe {
            SystemParametersInfoW(
                SPI_SETMOUSE,
                0,
                Some(v.as_mut_ptr().cast::<c_void>()),
                flags,
            )
        }
        .map_err(|e| Error::win("set pointer precision", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(key: InputKey, v: i64) -> InputSetting {
        InputSetting::new(key, v).unwrap()
    }

    #[test]
    fn values_are_validated() {
        assert!(InputSetting::new(InputKey::PointerSpeed, 0).is_err());
        assert!(InputSetting::new(InputKey::PointerSpeed, 21).is_err());
        assert!(InputSetting::new(InputKey::PointerSpeed, 20).is_ok());
        assert!(InputSetting::new(InputKey::RepeatDelay, 4).is_err());
        assert!(InputSetting::new(InputKey::RepeatRate, 31).is_ok());
        assert!(InputSetting::new(InputKey::WheelLines, WHEEL_PAGE).is_ok());
        assert!(InputSetting::new(InputKey::WheelLines, 0).is_err());
        assert!(InputSetting::new(InputKey::SwapButtons, 2).is_err());
        assert!(InputSetting::new(InputKey::DoubleClickMs, 100).is_err());
        // Only the wheel accepts the page marker.
        assert!(InputSetting::new(InputKey::RepeatRate, WHEEL_PAGE).is_err());
    }

    #[test]
    fn journal_round_trip_and_rejects_garbage() {
        for k in InputKey::ALL {
            assert_eq!(InputKey::from_id(k.id()), Some(k));
            let (lo, _) = k.range();
            let st = s(k, lo);
            assert_eq!(InputSetting::from_journal(k.id(), &st.to_value()), Some(st));
        }
        assert_eq!(InputSetting::from_journal("nope", &Value::Int(1)), None);
        assert_eq!(
            InputSetting::from_journal("mouse.speed", &Value::Text("1".into())),
            None
        );
        assert_eq!(
            InputSetting::from_journal("mouse.speed", &Value::Int(99)),
            None
        );
    }

    #[test]
    fn fake_applies_each_key_and_counts_broadcasts() {
        let f = FakeInput::new();
        assert_eq!(f.get(InputKey::PointerSpeed).unwrap().value(), 8);
        for step in [9, 10, 11] {
            f.set(s(InputKey::PointerSpeed, step), false).unwrap();
        }
        f.set(s(InputKey::PointerSpeed, 12), true).unwrap();
        assert_eq!(f.get(InputKey::PointerSpeed).unwrap().value(), 12);
        assert_eq!(f.writes().len(), 4);
        assert_eq!(f.broadcasts(), 1, "one broadcast per gesture");

        f.set(s(InputKey::WheelLines, WHEEL_PAGE), true).unwrap();
        assert_eq!(f.mouse().unwrap().wheel_lines, WHEEL_PAGE);
        f.set(s(InputKey::SwapButtons, 1), true).unwrap();
        f.set(s(InputKey::EnhancePrecision, 0), true).unwrap();
        f.set(s(InputKey::DoubleClickMs, 400), true).unwrap();
        let m = f.mouse().unwrap();
        assert!(m.swap_buttons && !m.enhance_precision);
        assert_eq!(m.double_click_ms, 400);
        f.set(s(InputKey::RepeatDelay, 3), true).unwrap();
        f.set(s(InputKey::RepeatRate, 10), true).unwrap();
        assert_eq!(
            f.keyboard().unwrap(),
            KeyboardSettings {
                repeat_delay: 3,
                repeat_rate: 10
            }
        );
    }

    #[test]
    fn failed_writes_change_nothing() {
        let f = FakeInput::new();
        f.set_fail_writes(true);
        assert!(f.set(s(InputKey::RepeatRate, 1), true).is_err());
        assert_eq!(f.keyboard().unwrap(), KeyboardSettings::DEFAULT);
        assert!(f.writes().is_empty());
    }
}
