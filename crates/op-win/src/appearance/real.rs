//! The real appearance reader, over WinRT `UISettings`.
//!
//! Light/dark is derived the way Microsoft documents it: the foreground
//! colour is light in dark mode. `ColorValuesChanged` fires on a background
//! thread when the accent or the app mode changes.

use super::{AppMode, AppearanceRead, AppearanceSnapshot, Rgb};
use crate::{Error, WatchGuard};
use windows::Foundation::TypedEventHandler;
use windows::UI::Color;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::core::IInspectable;

/// Reads the live system appearance. Cheap to clone.
#[derive(Clone, Debug)]
pub struct SystemAppearance {
    settings: UISettings,
}

impl SystemAppearance {
    /// Creates the reader. Activates a WinRT object; call off the UI thread.
    pub fn new() -> Result<SystemAppearance, Error> {
        let settings = UISettings::new().map_err(|e| Error::win("create UISettings", e))?;
        Ok(SystemAppearance { settings })
    }

    fn color(&self, kind: UIColorType) -> Result<Rgb, Error> {
        let Color { R, G, B, .. } = self
            .settings
            .GetColorValue(kind)
            .map_err(|e| Error::win("read UI colour", e))?;
        Ok(Rgb::new(R, G, B))
    }
}

fn is_light(c: Rgb) -> bool {
    // Same weighting as the Windows sample `IsColorLight`.
    (5 * c.g as u32 + 2 * c.r as u32 + c.b as u32) > 8 * 128
}

impl AppearanceRead for SystemAppearance {
    fn snapshot(&self) -> Result<AppearanceSnapshot, Error> {
        let foreground = self.color(UIColorType::Foreground)?;
        Ok(AppearanceSnapshot {
            accent: self.color(UIColorType::Accent)?,
            accent_light: [
                self.color(UIColorType::AccentLight1)?,
                self.color(UIColorType::AccentLight2)?,
                self.color(UIColorType::AccentLight3)?,
            ],
            accent_dark: [
                self.color(UIColorType::AccentDark1)?,
                self.color(UIColorType::AccentDark2)?,
                self.color(UIColorType::AccentDark3)?,
            ],
            app_mode: if is_light(foreground) {
                AppMode::Dark
            } else {
                AppMode::Light
            },
        })
    }

    fn watch(&self, on_change: Box<dyn Fn() + Send + Sync>) -> Result<WatchGuard, Error> {
        let handler = TypedEventHandler::<UISettings, IInspectable>::new(move |_, _| {
            on_change();
            Ok(())
        });
        let token = self
            .settings
            .ColorValuesChanged(&handler)
            .map_err(|e| Error::win("subscribe to colour changes", e))?;
        // The guard owns a reference to the UISettings object, which keeps
        // the subscription alive until it is dropped.
        let settings = self.settings.clone();
        Ok(WatchGuard::new(move || {
            let _ = settings.RemoveColorValuesChanged(token);
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightness() {
        assert!(is_light(Rgb::new(255, 255, 255)));
        assert!(!is_light(Rgb::new(0, 0, 0)));
    }

    /// Read-only and side-effect free, so it runs live.
    #[test]
    fn live_snapshot_reads() {
        let sys = SystemAppearance::new().expect("UISettings");
        let snap = sys.snapshot().expect("snapshot");
        assert_ne!(snap.accent, snap.accent_dark[2]);
        let guard = sys.watch(Box::new(|| {})).expect("watch");
        drop(guard);
    }
}
