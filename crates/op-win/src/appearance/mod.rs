//! Windows accent colour and light/dark app mode. Read-only.
//!
//! The reference area: types, a read trait with change notification, a real
//! implementation and a fake. There is no write trait because OxidePanel
//! never changes the system's appearance (the Windows "Colours" page does).

mod fake;
#[cfg(windows)]
mod real;

pub use fake::FakeAppearance;
#[cfg(windows)]
pub use real::SystemAppearance;

use crate::{Error, WatchGuard};

/// An sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    /// `0xRRGGBB`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }
}

/// The app colour mode chosen in Windows Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppMode {
    Light,
    Dark,
}

/// Everything the theme needs from Windows, read in one go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppearanceSnapshot {
    pub accent: Rgb,
    /// The system's lighter accent shades (`AccentLight1..3`).
    pub accent_light: [Rgb; 3],
    /// The system's darker accent shades (`AccentDark1..3`).
    pub accent_dark: [Rgb; 3],
    pub app_mode: AppMode,
}

/// Reads the system appearance.
pub trait AppearanceRead: Send + Sync {
    /// The current accent colours and app mode. Blocking; call off the UI
    /// thread.
    fn snapshot(&self) -> Result<AppearanceSnapshot, Error>;

    /// Calls `on_change` (on an arbitrary thread) whenever the accent colour
    /// or app mode may have changed. Callers re-read [`Self::snapshot`].
    /// Notifications stop when the guard is dropped.
    fn watch(&self, on_change: Box<dyn Fn() + Send + Sync>) -> Result<WatchGuard, Error>;
}

/// The Windows 11 default blue, used when the accent cannot be read.
pub const DEFAULT_ACCENT: Rgb = Rgb::new(0x00, 0x5F, 0xB8);
