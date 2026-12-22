//! Windows light/dark mode, transparency, accent colour and wallpaper.
//!
//! Per-user state, written by the UI process: registry values under
//! `HKCU\...\Themes\Personalize`, `DWM` and `Explorer\Accent`, and the
//! documented `IDesktopWallpaper` COM object. There is no API to set the
//! theme; the registry write plus one `WM_SETTINGCHANGE` broadcast is what
//! Windows' own pages do.

use crate::Error;
use crate::appearance::Rgb;
use crate::personal::WriteError;

// --- Mode, transparency, where the accent shows ----------------------------

/// The five switches under `Themes\Personalize` and `DWM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeState {
    /// `AppsUseLightTheme`.
    pub apps_light: bool,
    /// `SystemUsesLightTheme` (taskbar, Start, system surfaces).
    pub system_light: bool,
    /// `EnableTransparency`.
    pub transparency: bool,
    /// `Personalize\ColorPrevalence`: accent on Start and the taskbar.
    pub accent_on_surfaces: bool,
    /// `DWM\ColorPrevalence`: accent on title bars and window borders.
    pub accent_on_title_bars: bool,
}

impl ThemeState {
    /// What Windows assumes for a missing value: light, transparent, no
    /// accent on surfaces.
    pub const DEFAULT: ThemeState = ThemeState {
        apps_light: true,
        system_light: true,
        transparency: true,
        accent_on_surfaces: false,
        accent_on_title_bars: false,
    };

    /// Applies a change, returning the new state.
    pub fn with(self, c: ThemeChange) -> ThemeState {
        ThemeState {
            apps_light: c.apps_light.unwrap_or(self.apps_light),
            system_light: c.system_light.unwrap_or(self.system_light),
            transparency: c.transparency.unwrap_or(self.transparency),
            accent_on_surfaces: c.accent_on_surfaces.unwrap_or(self.accent_on_surfaces),
            accent_on_title_bars: c.accent_on_title_bars.unwrap_or(self.accent_on_title_bars),
        }
    }
}

impl Default for ThemeState {
    fn default() -> ThemeState {
        ThemeState::DEFAULT
    }
}

/// A set of switches to change in one write (and one broadcast). `None`
/// leaves a switch alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThemeChange {
    pub apps_light: Option<bool>,
    pub system_light: Option<bool>,
    pub transparency: Option<bool>,
    pub accent_on_surfaces: Option<bool>,
    pub accent_on_title_bars: Option<bool>,
}

impl ThemeChange {
    /// Both app and system mode at once: the usual "Light" or "Dark".
    pub fn mode(light: bool) -> ThemeChange {
        ThemeChange {
            apps_light: Some(light),
            system_light: Some(light),
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == ThemeChange::default()
    }
}

// --- Accent -----------------------------------------------------------------

/// The accent as the page shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentState {
    pub colour: Rgb,
    /// Windows picks the accent from the wallpaper (`AutoColorization`).
    pub automatic: bool,
}

/// What to set the accent to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccentChoice {
    /// A fixed colour.
    Colour(Rgb),
    /// Let Windows pick it from the wallpaper.
    Automatic,
}

/// Every registry value the accent write touches, so one journal entry can
/// restore them together. `None` means the value does not exist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColourSnapshot {
    /// `DWM\AccentColor`, ABGR.
    pub accent_color: Option<u32>,
    /// `DWM\ColorizationColor`, ARGB.
    pub colorization_color: Option<u32>,
    /// `Explorer\Accent\AccentColorMenu`, ABGR.
    pub accent_menu: Option<u32>,
    /// `Explorer\Accent\StartColorMenu`, ABGR.
    pub start_menu: Option<u32>,
    /// `Explorer\Accent\AccentPalette`, 32 bytes (8 RGBA entries).
    pub palette: Option<Vec<u8>>,
    /// `Control Panel\Desktop\AutoColorization`.
    pub auto_colorization: Option<u32>,
}

/// The default 8th palette entry (the one Windows keeps beside the shades).
const PALETTE_TAIL: [u8; 4] = [0xF7, 0x63, 0x0C, 0x00];
/// `ColorizationColor` alpha Windows uses.
const COLORIZATION_ALPHA: u32 = 0xC4;

/// Windows stores accents as `0xAABBGGRR`.
pub fn to_abgr(c: Rgb) -> u32 {
    0xFF00_0000 | (c.b as u32) << 16 | (c.g as u32) << 8 | c.r as u32
}

/// Reads an `0xAABBGGRR` accent.
pub fn from_abgr(v: u32) -> Rgb {
    Rgb::new(v as u8, (v >> 8) as u8, (v >> 16) as u8)
}

/// `DWM\ColorizationColor` is `0xAARRGGBB`.
pub fn to_argb(c: Rgb, alpha: u32) -> u32 {
    (alpha & 0xFF) << 24 | c.to_u32()
}

/// HSL of a colour: hue 0..360, saturation and lightness 0..1.
pub fn to_hsl(c: Rgb) -> (f32, f32, f32) {
    let (r, g, b) = (c.r as f32 / 255., c.g as f32 / 255., c.b as f32 / 255.);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.;
    let d = max - min;
    if d < 1e-6 {
        return (0., 0., l);
    }
    let s = d / (1. - (2. * l - 1.).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h * 60., s, l)
}

/// The colour for an HSL triple (hue 0..360, saturation, lightness 0..1).
pub fn from_hsl(h: f32, s: f32, l: f32) -> Rgb {
    let s = s.clamp(0., 1.);
    let l = l.clamp(0., 1.);
    let c = (1. - (2. * l - 1.).abs()) * s;
    let hp = h.rem_euclid(360.) / 60.;
    let x = c * (1. - (hp.rem_euclid(2.) - 1.).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.),
        1 => (x, c, 0.),
        2 => (0., c, x),
        3 => (0., x, c),
        4 => (x, 0., c),
        _ => (c, 0., x),
    };
    let m = l - c / 2.;
    let q = |v: f32| ((v + m) * 255.).round().clamp(0., 255.) as u8;
    Rgb::new(q(r1), q(g1), q(b1))
}

/// The seven shades Windows keeps for an accent, in palette order: light 3,
/// light 2, light 1, the accent, dark 1, dark 2, dark 3.
///
/// **Approximation.** Windows' own algorithm is not documented. The lightness
/// steps are fitted to the shades `UISettings` reports for the default blue
/// (`#0078D4`); see the test. Colours elsewhere on the wheel will differ
/// slightly from what Windows would generate.
pub fn shades(accent: Rgb) -> [Rgb; 7] {
    let (h, s, l) = to_hsl(accent);
    let step = |dl: f32| from_hsl(h, s, l + dl);
    [
        step(0.38),
        step(0.235),
        step(0.07),
        accent,
        step(-0.04),
        step(-0.13),
        step(-0.21),
    ]
}

impl ColourSnapshot {
    /// What the registry holds after setting `choice` on top of `self`.
    /// Pure, so the real write, the fake and the tests agree.
    pub fn after(&self, choice: AccentChoice) -> ColourSnapshot {
        match choice {
            AccentChoice::Automatic => ColourSnapshot {
                auto_colorization: Some(1),
                ..self.clone()
            },
            AccentChoice::Colour(c) => {
                let abgr = to_abgr(c);
                let mut palette = Vec::with_capacity(32);
                for s in shades(c) {
                    palette.extend_from_slice(&[s.r, s.g, s.b, 0]);
                }
                let tail = self
                    .palette
                    .as_deref()
                    .filter(|p| p.len() == 32)
                    .map_or(PALETTE_TAIL.as_slice(), |p| &p[28..32]);
                palette.extend_from_slice(tail);
                ColourSnapshot {
                    accent_color: Some(abgr),
                    colorization_color: Some(to_argb(c, COLORIZATION_ALPHA)),
                    accent_menu: Some(abgr),
                    start_menu: Some(abgr),
                    palette: Some(palette),
                    auto_colorization: Some(0),
                }
            }
        }
    }

    /// The accent this snapshot describes, if it has one.
    pub fn state(&self) -> Option<AccentState> {
        Some(AccentState {
            colour: from_abgr(self.accent_color?),
            automatic: self.auto_colorization == Some(1),
        })
    }

    /// Journal encoding: `key=value` pairs joined by `;`, absent values left
    /// out. Hex throughout.
    pub fn to_text(&self) -> String {
        let mut parts = Vec::new();
        let mut num = |k: &str, v: Option<u32>| {
            if let Some(v) = v {
                parts.push(format!("{k}={v:08x}"));
            }
        };
        num("ac", self.accent_color);
        num("cc", self.colorization_color);
        num("am", self.accent_menu);
        num("sm", self.start_menu);
        num("au", self.auto_colorization);
        if let Some(p) = &self.palette {
            let hex: String = p.iter().map(|b| format!("{b:02x}")).collect();
            parts.push(format!("pal={hex}"));
        }
        parts.join(";")
    }

    /// Parses [`ColourSnapshot::to_text`]. `None` on anything malformed.
    pub fn from_text(s: &str) -> Option<ColourSnapshot> {
        let mut out = ColourSnapshot::default();
        for part in s.split(';').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=')?;
            let num = || u32::from_str_radix(v, 16).ok();
            match k {
                "ac" => out.accent_color = Some(num()?),
                "cc" => out.colorization_color = Some(num()?),
                "am" => out.accent_menu = Some(num()?),
                "sm" => out.start_menu = Some(num()?),
                "au" => out.auto_colorization = Some(num()?),
                "pal" => {
                    if v.len() != 64 || !v.is_ascii() {
                        return None;
                    }
                    let bytes: Option<Vec<u8>> = (0..32)
                        .map(|i| u8::from_str_radix(&v[i * 2..i * 2 + 2], 16).ok())
                        .collect();
                    out.palette = Some(bytes?);
                }
                _ => return None,
            }
        }
        Some(out)
    }
}

// --- Wallpaper --------------------------------------------------------------

/// Which kind of background Windows is set to (`Wallpapers\BackgroundType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperKind {
    Picture,
    SolidColour,
    Slideshow,
    /// Spotlight or anything this version does not know.
    Other(u32),
}

impl WallpaperKind {
    pub fn from_raw(v: u32) -> WallpaperKind {
        match v {
            0 => WallpaperKind::Picture,
            1 => WallpaperKind::SolidColour,
            2 => WallpaperKind::Slideshow,
            n => WallpaperKind::Other(n),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WallpaperKind::Picture => "Picture",
            WallpaperKind::SolidColour => "Solid colour",
            WallpaperKind::Slideshow => "Slideshow",
            WallpaperKind::Other(_) => "Windows Spotlight or another kind",
        }
    }
}

/// `DESKTOP_WALLPAPER_POSITION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperFit {
    Center,
    Tile,
    Stretch,
    Fit,
    Fill,
    Span,
}

impl WallpaperFit {
    pub const ALL: [WallpaperFit; 6] = [
        WallpaperFit::Fill,
        WallpaperFit::Fit,
        WallpaperFit::Stretch,
        WallpaperFit::Tile,
        WallpaperFit::Center,
        WallpaperFit::Span,
    ];

    pub fn from_raw(v: i32) -> Option<WallpaperFit> {
        Some(match v {
            0 => WallpaperFit::Center,
            1 => WallpaperFit::Tile,
            2 => WallpaperFit::Stretch,
            3 => WallpaperFit::Fit,
            4 => WallpaperFit::Fill,
            5 => WallpaperFit::Span,
            _ => return None,
        })
    }

    pub fn to_raw(self) -> i32 {
        match self {
            WallpaperFit::Center => 0,
            WallpaperFit::Tile => 1,
            WallpaperFit::Stretch => 2,
            WallpaperFit::Fit => 3,
            WallpaperFit::Fill => 4,
            WallpaperFit::Span => 5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WallpaperFit::Center => "Center",
            WallpaperFit::Tile => "Tile",
            WallpaperFit::Stretch => "Stretch",
            WallpaperFit::Fit => "Fit",
            WallpaperFit::Fill => "Fill",
            WallpaperFit::Span => "Span",
        }
    }

    /// Stable id for the journal.
    pub fn id(self) -> &'static str {
        match self {
            WallpaperFit::Center => "center",
            WallpaperFit::Tile => "tile",
            WallpaperFit::Stretch => "stretch",
            WallpaperFit::Fit => "fit",
            WallpaperFit::Fill => "fill",
            WallpaperFit::Span => "span",
        }
    }

    pub fn from_id(s: &str) -> Option<WallpaperFit> {
        WallpaperFit::ALL.into_iter().find(|f| f.id() == s)
    }
}

/// The desktop background, for one summary line. Monitor 1 (the first
/// listed) stands for all when every monitor shares a picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperState {
    pub kind: WallpaperKind,
    /// The picture's path, when there is one. Pages show the file name only.
    pub picture: Option<String>,
    pub fit: WallpaperFit,
    /// The solid background colour (shown behind a picture that does not
    /// cover the screen, or on its own).
    pub colour: Rgb,
}

impl WallpaperState {
    /// The picture's file name, without folders.
    pub fn picture_name(&self) -> Option<&str> {
        let p = self.picture.as_deref()?;
        p.rsplit(['\\', '/']).next().filter(|n| !n.is_empty())
    }

    /// Journal encoding of the part undo restores:
    /// `fit;#rrggbb;picture-path-or-empty`.
    pub fn to_text(&self) -> String {
        format!(
            "{};{:06x};{}",
            self.fit.id(),
            self.colour.to_u32(),
            self.picture.as_deref().unwrap_or("")
        )
    }
}

/// One wallpaper write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WallpaperChange {
    /// How the picture fills the screen.
    Fit(WallpaperFit),
    /// A solid colour background (no picture).
    SolidColour(Rgb),
    /// A picture, by absolute path of an existing image file.
    Picture(String),
}

/// Checks a picture path before it reaches Windows: absolute, not a UNC
/// path, a known image extension.
pub fn validate_picture_path(path: &str) -> Result<(), String> {
    let p = path.trim();
    let bytes = p.as_bytes();
    let drive = bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !drive {
        return Err("the picture path must be a full path on a local drive".into());
    }
    if p.len() > 259 || p.chars().any(|c| c.is_control() || "<>\"|?*".contains(c)) {
        return Err("the picture path is not valid".into());
    }
    let ext = p.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if ![
        "jpg", "jpeg", "png", "bmp", "gif", "tif", "tiff", "webp", "jxr",
    ]
    .contains(&ext.as_str())
    {
        return Err("not a picture file Windows can use as a background".into());
    }
    Ok(())
}

// --- Traits ------------------------------------------------------------------

/// Reads the personalisation state. Blocking; call off the UI thread.
pub trait PersonalizationRead: Send + Sync {
    fn theme(&self) -> Result<ThemeState, Error>;
    fn accent(&self) -> Result<AccentState, Error>;
    /// Every accent registry value, for undo's compare-and-set.
    fn colour_snapshot(&self) -> Result<ColourSnapshot, Error>;
    fn wallpaper(&self) -> Result<WallpaperState, Error>;
}

/// Changes the personalisation state. Blocking; call off the UI thread. Every
/// write returns the state it replaced. Per-user: no elevation.
pub trait PersonalizationWrite: Send + Sync {
    /// Writes the given switches and broadcasts the change once. Returns the
    /// state before.
    fn set_theme(&self, change: ThemeChange) -> Result<ThemeState, WriteError>;

    /// Sets the accent and broadcasts once. Returns the values before and
    /// after, for the journal.
    fn set_accent(
        &self,
        choice: AccentChoice,
    ) -> Result<(ColourSnapshot, ColourSnapshot), WriteError>;

    /// Puts accent values back exactly (undo). Broadcasts once.
    fn restore_colours(&self, to: &ColourSnapshot) -> Result<(), WriteError>;

    /// Changes the wallpaper. Returns the state before.
    fn set_wallpaper(&self, change: WallpaperChange) -> Result<WallpaperState, WriteError>;

    /// Puts the fit and (for a picture) the picture and colour back (undo).
    fn restore_wallpaper(&self, to: &WallpaperState) -> Result<(), WriteError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abgr_round_trips_and_matches_the_probe() {
        // The probe read DWM\AccentColor 0xFF981788 = RGB(136, 23, 152).
        assert_eq!(from_abgr(0xFF98_1788), Rgb::new(0x88, 0x17, 0x98));
        assert_eq!(to_abgr(Rgb::new(0x88, 0x17, 0x98)), 0xFF98_1788);
        for c in [
            Rgb::new(0, 0, 0),
            Rgb::new(255, 255, 255),
            Rgb::new(1, 2, 3),
        ] {
            assert_eq!(from_abgr(to_abgr(c)), c);
        }
    }

    #[test]
    fn argb_puts_alpha_first_and_red_in_the_middle() {
        assert_eq!(to_argb(Rgb::new(0x12, 0x34, 0x56), 0xC4), 0xC412_3456);
    }

    #[test]
    fn hsl_round_trips() {
        for c in [
            Rgb::new(0x00, 0x78, 0xD4),
            Rgb::new(0xE8, 0x11, 0x23),
            Rgb::new(0x76, 0x76, 0x76),
            Rgb::new(255, 255, 255),
            Rgb::new(0, 0, 0),
        ] {
            let (h, s, l) = to_hsl(c);
            let back = from_hsl(h, s, l);
            assert!(
                (back.r as i32 - c.r as i32).abs() <= 1
                    && (back.g as i32 - c.g as i32).abs() <= 1
                    && (back.b as i32 - c.b as i32).abs() <= 1,
                "{c:?} -> {back:?}"
            );
        }
    }

    /// The shades Windows reports for the default blue.
    #[test]
    fn shades_are_close_to_the_windows_ones_for_the_default_blue() {
        let want = [
            Rgb::new(0x99, 0xEB, 0xFF),
            Rgb::new(0x4C, 0xC2, 0xFF),
            Rgb::new(0x00, 0x91, 0xF8),
            Rgb::new(0x00, 0x78, 0xD4),
            Rgb::new(0x00, 0x67, 0xC0),
            Rgb::new(0x00, 0x3E, 0x92),
            Rgb::new(0x00, 0x1A, 0x68),
        ];
        let got = shades(Rgb::new(0x00, 0x78, 0xD4));
        // Windows also moves the hue a little; the approximation keeps the
        // hue, so compare lightness closely and hue loosely.
        for (g, w) in got.iter().zip(want) {
            let (gh, _, gl) = to_hsl(*g);
            let (wh, _, wl) = to_hsl(w);
            assert!((gl - wl).abs() < 0.04, "{g:?} vs {w:?}");
            assert!((gh - wh).abs() < 25., "{g:?} vs {w:?}");
        }
        assert_eq!(got[3], Rgb::new(0x00, 0x78, 0xD4));
        // Light shades are lighter, dark shades darker.
        assert!(to_hsl(got[0]).2 > to_hsl(got[1]).2 && to_hsl(got[1]).2 > to_hsl(got[2]).2);
        assert!(to_hsl(got[4]).2 > to_hsl(got[5]).2 && to_hsl(got[5]).2 > to_hsl(got[6]).2);
    }

    #[test]
    fn setting_a_colour_rewrites_every_accent_value() {
        let before = ColourSnapshot {
            palette: Some(vec![9; 32]),
            ..Default::default()
        };
        let c = Rgb::new(0x10, 0x7C, 0x10);
        let after = before.after(AccentChoice::Colour(c));
        assert_eq!(after.accent_color, Some(0xFF10_7C10));
        assert_eq!(after.accent_menu, after.accent_color);
        assert_eq!(after.start_menu, after.accent_color);
        assert_eq!(after.colorization_color, Some(0xC410_7C10));
        assert_eq!(after.auto_colorization, Some(0));
        let p = after.palette.clone().unwrap();
        assert_eq!(p.len(), 32);
        assert_eq!(&p[12..16], &[0x10, 0x7C, 0x10, 0]);
        // The 8th entry is kept from the old palette.
        assert_eq!(&p[28..32], &[9, 9, 9, 9]);
        assert_eq!(after.state().unwrap().colour, c);
        assert!(!after.state().unwrap().automatic);
    }

    #[test]
    fn automatic_only_flips_the_switch() {
        let before = ColourSnapshot {
            accent_color: Some(0xFF00_0001),
            auto_colorization: Some(0),
            ..Default::default()
        };
        let after = before.after(AccentChoice::Automatic);
        assert_eq!(after.auto_colorization, Some(1));
        assert_eq!(after.accent_color, before.accent_color);
        assert!(after.state().unwrap().automatic);
    }

    #[test]
    fn snapshot_text_round_trips_including_absent_values() {
        let full = ColourSnapshot::default().after(AccentChoice::Colour(Rgb::new(1, 2, 3)));
        assert_eq!(ColourSnapshot::from_text(&full.to_text()), Some(full));
        let sparse = ColourSnapshot {
            accent_color: Some(0xFF98_1788),
            ..Default::default()
        };
        assert_eq!(ColourSnapshot::from_text(&sparse.to_text()), Some(sparse));
        assert_eq!(
            ColourSnapshot::from_text(""),
            Some(ColourSnapshot::default())
        );
    }

    #[test]
    fn snapshot_text_rejects_garbage() {
        for bad in ["nope", "ac=zz", "x=1", "pal=00", "pal=é", "ac"] {
            assert_eq!(ColourSnapshot::from_text(bad), None, "{bad}");
        }
    }

    #[test]
    fn theme_change_applies_only_what_it_names() {
        let s = ThemeState::DEFAULT.with(ThemeChange::mode(false));
        assert!(!s.apps_light && !s.system_light && s.transparency);
        let s = s.with(ThemeChange {
            transparency: Some(false),
            ..Default::default()
        });
        assert!(!s.transparency && !s.apps_light);
        assert!(ThemeChange::default().is_empty());
        assert!(!ThemeChange::mode(true).is_empty());
    }

    #[test]
    fn wallpaper_fit_maps_to_the_com_enum() {
        for f in WallpaperFit::ALL {
            assert_eq!(WallpaperFit::from_raw(f.to_raw()), Some(f));
            assert_eq!(WallpaperFit::from_id(f.id()), Some(f));
        }
        assert_eq!(WallpaperFit::from_raw(4), Some(WallpaperFit::Fill));
        assert_eq!(WallpaperFit::from_raw(9), None);
        assert_eq!(WallpaperKind::from_raw(1), WallpaperKind::SolidColour);
        assert_eq!(WallpaperKind::from_raw(7), WallpaperKind::Other(7));
    }

    #[test]
    fn picture_path_validation() {
        assert!(validate_picture_path("C:\\Pictures\\a.PNG").is_ok());
        assert!(validate_picture_path("D:/x/y.jpg").is_ok());
        for bad in [
            "",
            "a.png",
            "\\\\server\\share\\a.png",
            "C:\\a\\b.txt",
            "C:\\a\\b",
            "C:\\a\\<b>.png",
            "C:\\a\\b\u{0}.png",
        ] {
            assert!(validate_picture_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn picture_name_hides_the_folders() {
        let s = WallpaperState {
            kind: WallpaperKind::Picture,
            picture: Some("C:\\Users\\someone\\Pictures\\sea.jpg".into()),
            fit: WallpaperFit::Fill,
            colour: Rgb::new(0, 0, 0),
        };
        assert_eq!(s.picture_name(), Some("sea.jpg"));
        let none = WallpaperState { picture: None, ..s };
        assert_eq!(none.picture_name(), None);
    }
}
