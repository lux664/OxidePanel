//! Light/dark mode, transparency, accent and wallpaper, for real.
//!
//! Per-user registry values plus one `ImmersiveColorSet` broadcast per
//! change; wallpaper through `IDesktopWallpaper` on its own STA thread.

use super::{broadcast_setting_change, on_sta};
use crate::Error;
use crate::appearance::{DEFAULT_ACCENT, Rgb};
use crate::personal::WriteError;
use crate::personal::reg::{self, Key, Root, read_dword};
use crate::personal::theme::{
    AccentChoice, AccentState, ColourSnapshot, PersonalizationRead, PersonalizationWrite,
    ThemeChange, ThemeState, WallpaperChange, WallpaperFit, WallpaperKind, WallpaperState,
    from_abgr, validate_picture_path,
};
use windows::Win32::Foundation::COLORREF;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{DESKTOP_WALLPAPER_POSITION, DesktopWallpaper, IDesktopWallpaper};
use windows::core::{PCWSTR, PWSTR};

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const DWM: &str = r"Software\Microsoft\Windows\DWM";
const ACCENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const DESKTOP: &str = r"Control Panel\Desktop";
const WALLPAPERS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers";

/// Reads and writes the real Windows personalisation. Cheap to clone.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPersonalization;

fn flag(root: Root, path: &str, name: &str, default: bool) -> bool {
    read_dword(root, path, name).map_or(default, |v| v != 0)
}

impl PersonalizationRead for SystemPersonalization {
    fn theme(&self) -> Result<ThemeState, Error> {
        let d = ThemeState::DEFAULT;
        Ok(ThemeState {
            apps_light: flag(Root::User, PERSONALIZE, "AppsUseLightTheme", d.apps_light),
            system_light: flag(
                Root::User,
                PERSONALIZE,
                "SystemUsesLightTheme",
                d.system_light,
            ),
            transparency: flag(
                Root::User,
                PERSONALIZE,
                "EnableTransparency",
                d.transparency,
            ),
            accent_on_surfaces: flag(Root::User, PERSONALIZE, "ColorPrevalence", false),
            accent_on_title_bars: flag(Root::User, DWM, "ColorPrevalence", false),
        })
    }

    fn accent(&self) -> Result<AccentState, Error> {
        let snap = self.colour_snapshot()?;
        Ok(AccentState {
            colour: snap.accent_color.map_or(DEFAULT_ACCENT, from_abgr),
            automatic: snap.auto_colorization == Some(1),
        })
    }

    fn colour_snapshot(&self) -> Result<ColourSnapshot, Error> {
        let dwm = Key::open(Root::User, DWM);
        let accent = Key::open(Root::User, ACCENT);
        let desktop = Key::open(Root::User, DESKTOP);
        Ok(ColourSnapshot {
            accent_color: dwm.as_ref().and_then(|k| k.dword("AccentColor")),
            colorization_color: dwm.as_ref().and_then(|k| k.dword("ColorizationColor")),
            accent_menu: accent.as_ref().and_then(|k| k.dword("AccentColorMenu")),
            start_menu: accent.as_ref().and_then(|k| k.dword("StartColorMenu")),
            palette: accent.as_ref().and_then(|k| k.binary("AccentPalette")),
            auto_colorization: desktop.as_ref().and_then(|k| k.dword("AutoColorization")),
        })
    }

    fn wallpaper(&self) -> Result<WallpaperState, Error> {
        let kind = WallpaperKind::from_raw(
            read_dword(Root::User, WALLPAPERS, "BackgroundType").unwrap_or(0),
        );
        let (picture, fit, colour) = on_sta(read_wallpaper)??;
        Ok(WallpaperState {
            kind,
            picture: picture.filter(|p| !p.is_empty()),
            fit,
            colour,
        })
    }
}

/// (picture of the first monitor, position, background colour).
fn read_wallpaper() -> Result<(Option<String>, WallpaperFit, Rgb), Error> {
    // SAFETY: CoCreateInstance on an initialised STA thread; the returned
    // interface is used only on this thread.
    let w: IDesktopWallpaper = unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }
        .map_err(|e| Error::win("create IDesktopWallpaper", e))?;
    // SAFETY: plain COM calls on a live interface.
    let (path, pos, colour) = unsafe {
        let n = w
            .GetMonitorDevicePathCount()
            .map_err(|e| Error::win("count monitors", e))?;
        let picture = if n > 0 {
            let id = w
                .GetMonitorDevicePathAt(0)
                .map_err(|e| Error::win("read monitor", e))?;
            let p = w
                .GetWallpaper(PCWSTR(id.0))
                .map_err(|e| Error::win("read wallpaper", e))?;
            let s = pwstr_to_string(p);
            CoTaskMemFree(Some(id.0 as *const _));
            Some(s)
        } else {
            None
        };
        let pos = w
            .GetPosition()
            .map_err(|e| Error::win("read wallpaper position", e))?;
        let colour = w
            .GetBackgroundColor()
            .map_err(|e| Error::win("read background colour", e))?;
        (picture, pos, colour)
    };
    Ok((
        path,
        WallpaperFit::from_raw(pos.0).unwrap_or(WallpaperFit::Fill),
        Rgb::new(
            colour.0 as u8,
            (colour.0 >> 8) as u8,
            (colour.0 >> 16) as u8,
        ),
    ))
}

/// Copies a COM-allocated wide string and frees it.
///
/// # Safety
/// `p` must be a valid NUL-terminated string allocated with `CoTaskMemAlloc`.
unsafe fn pwstr_to_string(p: PWSTR) -> String {
    // SAFETY: the caller guarantees `p` is valid and NUL-terminated.
    let s = unsafe { p.to_string() }.unwrap_or_default();
    // SAFETY: the caller guarantees the allocation came from CoTaskMemAlloc.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn colorref(c: Rgb) -> COLORREF {
    COLORREF(c.r as u32 | (c.g as u32) << 8 | (c.b as u32) << 16)
}

impl SystemPersonalization {
    fn write_colours(to: &ColourSnapshot) -> Result<(), Error> {
        const CTX: &str = "write accent colour";
        reg::write_dword(Root::User, DWM, "AccentColor", to.accent_color, CTX)?;
        reg::write_dword(
            Root::User,
            DWM,
            "ColorizationColor",
            to.colorization_color,
            CTX,
        )?;
        reg::write_dword(Root::User, ACCENT, "AccentColorMenu", to.accent_menu, CTX)?;
        reg::write_dword(Root::User, ACCENT, "StartColorMenu", to.start_menu, CTX)?;
        reg::write_binary(
            Root::User,
            ACCENT,
            "AccentPalette",
            to.palette.as_deref(),
            CTX,
        )?;
        reg::write_dword(
            Root::User,
            DESKTOP,
            "AutoColorization",
            to.auto_colorization,
            CTX,
        )?;
        Ok(())
    }
}

impl PersonalizationWrite for SystemPersonalization {
    fn set_theme(&self, change: ThemeChange) -> Result<ThemeState, WriteError> {
        const CTX: &str = "write colour mode";
        let before = self.theme()?;
        let after = before.with(change);
        let write = |path: &str, name: &str, old: bool, new: bool| -> Result<(), Error> {
            if old != new {
                reg::write_dword(Root::User, path, name, Some(u32::from(new)), CTX)?;
            }
            Ok(())
        };
        write(
            PERSONALIZE,
            "AppsUseLightTheme",
            before.apps_light,
            after.apps_light,
        )?;
        write(
            PERSONALIZE,
            "SystemUsesLightTheme",
            before.system_light,
            after.system_light,
        )?;
        write(
            PERSONALIZE,
            "EnableTransparency",
            before.transparency,
            after.transparency,
        )?;
        write(
            PERSONALIZE,
            "ColorPrevalence",
            before.accent_on_surfaces,
            after.accent_on_surfaces,
        )?;
        write(
            DWM,
            "ColorPrevalence",
            before.accent_on_title_bars,
            after.accent_on_title_bars,
        )?;
        if after != before {
            broadcast_setting_change("ImmersiveColorSet");
        }
        Ok(before)
    }

    fn set_accent(
        &self,
        choice: AccentChoice,
    ) -> Result<(ColourSnapshot, ColourSnapshot), WriteError> {
        let before = self.colour_snapshot()?;
        let after = before.after(choice);
        Self::write_colours(&after)?;
        broadcast_setting_change("ImmersiveColorSet");
        Ok((before, after))
    }

    fn restore_colours(&self, to: &ColourSnapshot) -> Result<(), WriteError> {
        Self::write_colours(to)?;
        broadcast_setting_change("ImmersiveColorSet");
        Ok(())
    }

    fn set_wallpaper(&self, change: WallpaperChange) -> Result<WallpaperState, WriteError> {
        if let WallpaperChange::Picture(p) = &change {
            validate_picture_path(p).map_err(WriteError::Invalid)?;
        }
        let before = self.wallpaper()?;
        on_sta(move || apply_wallpaper(&change))??;
        Ok(before)
    }

    fn restore_wallpaper(&self, to: &WallpaperState) -> Result<(), WriteError> {
        let to = to.clone();
        on_sta(move || -> Result<(), Error> {
            match (&to.kind, &to.picture) {
                (WallpaperKind::Picture, Some(p)) => {
                    apply_wallpaper(&WallpaperChange::Picture(p.clone()))?;
                }
                _ => apply_wallpaper(&WallpaperChange::SolidColour(to.colour))?,
            }
            apply_wallpaper(&WallpaperChange::Fit(to.fit))
        })??;
        Ok(())
    }
}

fn apply_wallpaper(change: &WallpaperChange) -> Result<(), Error> {
    // SAFETY: CoCreateInstance on an initialised STA thread; used only here.
    let w: IDesktopWallpaper = unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }
        .map_err(|e| Error::win("create IDesktopWallpaper", e))?;
    // SAFETY: plain COM calls on a live interface; the wide strings outlive
    // the calls.
    unsafe {
        match change {
            WallpaperChange::Fit(f) => w
                .SetPosition(DESKTOP_WALLPAPER_POSITION(f.to_raw()))
                .map_err(|e| Error::win("set wallpaper fit", e)),
            WallpaperChange::SolidColour(c) => {
                w.SetBackgroundColor(colorref(*c))
                    .map_err(|e| Error::win("set background colour", e))?;
                let empty = reg::wide("");
                w.SetWallpaper(PCWSTR::null(), PCWSTR(empty.as_ptr()))
                    .map_err(|e| Error::win("clear wallpaper", e))
            }
            WallpaperChange::Picture(p) => {
                let path = reg::wide(p);
                w.SetWallpaper(PCWSTR::null(), PCWSTR(path.as_ptr()))
                    .map_err(|e| Error::win("set wallpaper", e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads only: shape, never values.
    #[test]
    fn live_reads_work() {
        let s = SystemPersonalization;
        s.theme().expect("theme");
        s.accent().expect("accent");
        let snap = s.colour_snapshot().expect("snapshot");
        if let Some(p) = &snap.palette {
            assert_eq!(p.len(), 32);
        }
        let w = s.wallpaper().expect("wallpaper");
        assert!(w.picture_name().is_none_or(|n| !n.is_empty()));
    }
}
