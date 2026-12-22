//! Design tokens, theme files and the active theme.
//!
//! A theme file ([`ThemeFile`], TOML) names colours for a light and/or dark
//! variant plus radii, font and defaults for density and backdrop. Resolving
//! it with the user's [`ThemeOptions`] (light/dark/system, accent, density,
//! font, translucency) produces a concrete [`Theme`] of tokens. Controls read
//! only tokens, never literal colours.
//!
//! The resolved theme is a GPUI global ([`ActiveTheme`]); [`set_theme`]
//! swaps it and redraws every window, so switching is live.
//!
//! The file format is documented in `docs/THEMES.md`.

pub mod color;

use color::ColorSpec;
use gpui::{App, BoxShadow, Global, Hsla, Pixels, SharedString, point, px};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use std::path::{Path, PathBuf};
use std::sync::Arc;

macro_rules! color_tokens {
    ($($(#[doc = $doc:literal])* $name:ident),* $(,)?) => {
        /// Resolved colour tokens.
        #[derive(Clone, Debug, PartialEq)]
        pub struct Colors {
            $($(#[doc = $doc])* pub $name: Hsla,)*
        }

        /// Colour tokens as written in a theme file. Every token is
        /// optional; a missing token falls back to the built-in Glass theme
        /// in the same mode.
        #[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        pub struct ColorsFile {
            $(#[serde(default, skip_serializing_if = "Option::is_none")]
            pub $name: Option<String>,)*
            // Tokens of earlier versions (accent gradient, sidebar wash,
            // focus glow): still accepted in a theme file, and ignored.
            #[serde(default, skip_serializing, rename = "accent_top")]
            _accent_top: IgnoredAny,
            #[serde(default, skip_serializing, rename = "wash")]
            _wash: IgnoredAny,
            #[serde(default, skip_serializing, rename = "focus_glow")]
            _focus_glow: IgnoredAny,
        }

        impl ColorsFile {
            fn merged_over(&self, base: &ColorsFile) -> ColorsFile {
                ColorsFile {
                    $($name: self.$name.clone().or_else(|| base.$name.clone()),)*
                    ..Default::default()
                }
            }

            fn resolve(&self, accent: Hsla) -> Result<Colors, String> {
                Ok(Colors { $($name: resolve_token(stringify!($name), &self.$name, accent)?,)* })
            }

            fn check(&self) -> Result<(), String> {
                $(if let Some(v) = &self.$name {
                    ColorSpec::parse(v).map_err(|e| format!("{}: {e}", stringify!($name)))?;
                })*
                Ok(())
            }
        }

        /// Every colour token name, in declaration order.
        pub const COLOR_TOKENS: &[&str] = &[$(stringify!($name)),*];
    };
}

color_tokens! {
    /// Window background when the backdrop is off.
    window,
    /// Window background over a backdrop (usually transparent).
    window_backdrop,
    /// Sidebar background (usually transparent: the sidebar sits on the
    /// backdrop).
    sidebar,
    /// The main content panel, to the right of the sidebar.
    sheet,
    /// The sheet's one-pixel edge.
    sheet_border,
    /// Cards and sections.
    surface,
    surface_hover,
    surface_active,
    /// Menus, dialogs, toasts: opaque, above other content.
    surface_raised,
    /// Hover and press fills for flat items (nav items, list rows).
    subtle_hover,
    subtle_active,
    border,
    border_strong,
    divider,
    /// The boundary of inputs, checkboxes and switch tracks. Unlike
    /// `border` it must be visible on its own: 3:1 against what is around it.
    outline,
    text,
    text_muted,
    text_disabled,
    text_on_accent,
    accent,
    accent_hover,
    accent_active,
    /// Selected rows and items.
    accent_subtle,
    /// Buttons and other filled controls.
    control,
    control_hover,
    control_active,
    control_border,
    /// Text inputs.
    input,
    /// The selected segment of a segmented control: a chip raised off the
    /// track.
    segment,
    /// Keyboard focus ring.
    focus_ring,
    /// Selected text in inputs.
    selection,
    /// Search-match highlight in results.
    match_highlight,
    /// Dims content under a dialog.
    scrim,
    shadow,
    /// Destructive text and icons.
    danger,
    /// Fill of a destructive button; `danger_hover` is its hover and press.
    danger_fill,
    danger_hover,
    success,
    warning,
    /// Decorative colours for icon badges, one per category.
    tint_1,
    tint_2,
    tint_3,
    tint_4,
    tint_5,
    tint_6,
}

fn resolve_token(name: &str, v: &Option<String>, accent: Hsla) -> Result<Hsla, String> {
    let v = v
        .as_deref()
        .ok_or_else(|| format!("missing colour `{name}`"))?;
    ColorSpec::parse(v)
        .map(|c| c.resolve(accent))
        .map_err(|e| format!("{name}: {e}"))
}

/// Spacing scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Density {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Standard, Density::Comfortable];

    pub fn label(self) -> &'static str {
        match self {
            Density::Compact => "Compact",
            Density::Standard => "Standard",
            Density::Comfortable => "Comfortable",
        }
    }
}

/// The window backdrop material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Backdrop {
    /// Opaque window.
    None,
    #[default]
    Mica,
    MicaAlt,
    Acrylic,
}

impl Backdrop {
    /// The GPUI window background for this backdrop.
    pub fn window_background(self) -> gpui::WindowBackgroundAppearance {
        use gpui::WindowBackgroundAppearance as W;
        match self {
            Backdrop::None => W::Opaque,
            Backdrop::Mica => W::MicaBackdrop,
            Backdrop::MicaAlt => W::MicaAltBackdrop,
            Backdrop::Acrylic => W::Blurred,
        }
    }
}

/// Light, dark, or follow Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorMode {
    Light,
    Dark,
    #[default]
    System,
}

impl ColorMode {
    pub const ALL: [ColorMode; 3] = [ColorMode::Light, ColorMode::Dark, ColorMode::System];

    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Light => "Light",
            ColorMode::Dark => "Dark",
            ColorMode::System => "System",
        }
    }
}

/// `[font]` in a theme file.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FontFile {
    pub family: Option<String>,
    pub mono: Option<String>,
    pub size: Option<f32>,
}

/// `[radius]` in a theme file, in pixels.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RadiusFile {
    pub small: Option<f32>,
    pub medium: Option<f32>,
    pub large: Option<f32>,
}

/// `[effects]` in a theme file: how much depth and decoration the theme
/// wants. Everything here is optional; a missing value comes from Glass.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EffectsFile {
    /// Shadow strength, 0 to 2. 0 turns every shadow off.
    pub elevation: Option<f32>,
    /// A setting of earlier versions: still accepted, and ignored.
    #[serde(default, skip_serializing, rename = "gradients")]
    _gradients: IgnoredAny,
    /// Whether selected items get a thin accent bar at their left edge.
    pub selection_bar: Option<bool>,
}

/// A theme file.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeFile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Default density; the user's choice overrides it.
    pub density: Option<Density>,
    /// Default backdrop; turning translucency off overrides it.
    pub backdrop: Option<Backdrop>,
    #[serde(default)]
    pub font: FontFile,
    #[serde(default)]
    pub radius: RadiusFile,
    #[serde(default)]
    pub effects: EffectsFile,
    pub light: Option<ColorsFile>,
    pub dark: Option<ColorsFile>,
}

impl ThemeFile {
    /// Parses and checks a theme file.
    pub fn parse(toml_text: &str) -> Result<ThemeFile, String> {
        let file: ThemeFile = toml::from_str(toml_text).map_err(|e| e.to_string())?;
        if file.name.trim().is_empty() {
            return Err("theme `name` is empty".into());
        }
        if file.light.is_none() && file.dark.is_none() {
            return Err("theme needs a [light] or [dark] table".into());
        }
        for (mode, colors) in [("light", &file.light), ("dark", &file.dark)] {
            if let Some(c) = colors {
                c.check().map_err(|e| format!("[{mode}] {e}"))?;
            }
        }
        if let Some(size) = file.font.size
            && !(8.0..=32.0).contains(&size)
        {
            return Err("font.size must be between 8 and 32".into());
        }
        if let Some(e) = file.effects.elevation
            && !(0.0..=2.0).contains(&e)
        {
            return Err("effects.elevation must be between 0 and 2".into());
        }
        Ok(file)
    }

    /// True if the theme defines this mode itself (otherwise the other mode
    /// is used).
    pub fn has_mode(&self, dark: bool) -> bool {
        if dark {
            self.dark.is_some()
        } else {
            self.light.is_some()
        }
    }
}

/// The accent colour and its shades.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccentPalette {
    pub base: Hsla,
    /// `AccentLight1..3`.
    pub light: [Hsla; 3],
    /// `AccentDark1..3`.
    pub dark: [Hsla; 3],
}

impl AccentPalette {
    /// Derives shades from one colour (for a custom accent).
    pub fn from_base(base: Hsla) -> AccentPalette {
        let shade = |dl: f32| {
            let mut c = base;
            c.l = (c.l + dl).clamp(0.0, 1.0);
            c
        };
        AccentPalette {
            base,
            light: [shade(0.10), shade(0.22), shade(0.34)],
            dark: [shade(-0.08), shade(-0.16), shade(-0.24)],
        }
    }

    /// The shade Windows uses for accent fills in this mode: a darker shade
    /// on light backgrounds, a lighter one on dark, so text stays readable.
    pub fn for_mode(&self, dark: bool) -> Hsla {
        if dark { self.light[1] } else { self.dark[0] }
    }
}

impl Default for AccentPalette {
    fn default() -> Self {
        AccentPalette {
            base: color::hex(0x0078d4),
            light: [
                color::hex(0x4cc2ff),
                color::hex(0x60cdff),
                color::hex(0x99ebff),
            ],
            dark: [
                color::hex(0x005fb8),
                color::hex(0x004275),
                color::hex(0x002642),
            ],
        }
    }
}

/// The user's choices that shape the resolved theme.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeOptions {
    pub mode: ColorMode,
    /// Whether Windows is in dark mode (used when `mode` is `System`).
    pub system_dark: bool,
    pub accent: AccentPalette,
    /// Overrides the theme's default density.
    pub density: Option<Density>,
    /// Overrides the theme's font family.
    pub font_family: Option<String>,
    /// Overrides the theme's base font size.
    pub font_size: Option<f32>,
    /// If false the window is opaque regardless of the theme's backdrop.
    pub translucent: bool,
}

impl Default for ThemeOptions {
    fn default() -> Self {
        ThemeOptions {
            mode: ColorMode::System,
            system_dark: false,
            accent: AccentPalette::default(),
            density: None,
            font_family: None,
            font_size: None,
            translucent: true,
        }
    }
}

/// Corner radii.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radius {
    /// Small controls: checkboxes, tags.
    pub small: Pixels,
    /// Buttons, inputs, list rows.
    pub medium: Pixels,
    /// Cards, dialogs.
    pub large: Pixels,
}

/// Depth and decoration (`[effects]` in a theme file).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effects {
    /// Shadow strength; 0 means no shadows at all.
    pub elevation: f32,
    /// Whether selected items get a thin accent bar at their left edge.
    pub selection_bar: bool,
}

/// Spacing, scaled by density.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spacing {
    pub xs: Pixels,
    pub s: Pixels,
    pub m: Pixels,
    pub l: Pixels,
    pub xl: Pixels,
    /// Height of buttons, inputs, selects.
    pub control_height: Pixels,
    /// Height of list and table rows, nav items.
    pub row_height: Pixels,
    /// Padding around a page.
    pub page: Pixels,
}

impl Spacing {
    pub fn for_density(d: Density) -> Spacing {
        let (xs, s, m, l, xl, control, row, page) = match d {
            Density::Compact => (2., 6., 8., 12., 16., 28., 30., 20.),
            Density::Standard => (4., 8., 12., 16., 24., 32., 36., 28.),
            Density::Comfortable => (6., 10., 16., 20., 32., 36., 44., 36.),
        };
        Spacing {
            xs: px(xs),
            s: px(s),
            m: px(m),
            l: px(l),
            xl: px(xl),
            control_height: px(control),
            row_height: px(row),
            page: px(page),
        }
    }
}

/// Font families and the type ramp.
#[derive(Clone, Debug, PartialEq)]
pub struct Typography {
    pub family: SharedString,
    pub mono: SharedString,
    /// Fluent icon font (Segoe Fluent Icons ships with Windows 11).
    pub icons: SharedString,
    pub caption: Pixels,
    pub body: Pixels,
    pub subtitle: Pixels,
    pub title: Pixels,
    /// The home page's title.
    pub display: Pixels,
}

impl Typography {
    fn new(family: String, mono: String, size: f32) -> Typography {
        Typography {
            family: family.into(),
            mono: mono.into(),
            icons: "Segoe Fluent Icons".into(),
            caption: px((size - 2.0).max(8.0)),
            body: px(size),
            subtitle: px((size * 1.43).round()),
            title: px((size * 2.0).round()),
            display: px((size * 2.6).round()),
        }
    }
}

/// A fully resolved theme: what every control reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: SharedString,
    pub is_dark: bool,
    pub colors: Colors,
    pub radius: Radius,
    pub spacing: Spacing,
    pub density: Density,
    pub font: Typography,
    pub effects: Effects,
    /// The backdrop actually in effect (`None` when translucency is off).
    pub backdrop: Backdrop,
}

/// How strongly an icon badge is filled with its own tint, by mode.
const TINT_FILL_LIGHT: f32 = 0.14;
const TINT_FILL_DARK: f32 = 0.20;

impl Theme {
    /// Resolves `file` with `options`. Missing tokens come from `fallback`
    /// (the built-in Glass theme) in the same mode.
    pub fn resolve(
        file: &ThemeFile,
        fallback: &ThemeFile,
        options: &ThemeOptions,
    ) -> Result<Theme, String> {
        let want_dark = match options.mode {
            ColorMode::Light => false,
            ColorMode::Dark => true,
            ColorMode::System => options.system_dark,
        };
        // A theme with only one variant uses it for both modes.
        let is_dark = if file.has_mode(want_dark) {
            want_dark
        } else {
            !want_dark
        };
        let pick = |f: &ThemeFile, dark: bool| -> ColorsFile {
            let own = if dark { &f.dark } else { &f.light };
            let other = if dark { &f.light } else { &f.dark };
            own.clone().or_else(|| other.clone()).unwrap_or_default()
        };
        let own = pick(file, is_dark);
        let base = pick(fallback, is_dark);
        let colors_file = own.merged_over(&base);
        let accent = options.accent.for_mode(is_dark);
        let mut colors = colors_file.resolve(accent)?;

        // Tokens added after theme files were first written. A file from
        // before them must look as it did, so what it leaves out is worked
        // out from the file's own colours, not taken as Glass's value.
        //
        // A destructive button used to be filled with `danger` and hovered
        // with `danger_hover`. A file that sets either but no `danger_fill`
        // keeps that; taking Glass's fill would put its label colour over
        // the file's hover colour.
        if own.danger_fill.is_none() && (own.danger.is_some() || own.danger_hover.is_some()) {
            colors.danger_fill = colors.danger;
        }
        if own.danger_hover.is_none() && (own.danger.is_some() || own.danger_fill.is_some()) {
            colors.danger_hover = colors.danger_fill.opacity(0.9);
        }

        // The ring may follow the Windows accent, which can be anything: one
        // that falls under 3:1 on any ground a control sits on takes the
        // text colour instead, so keyboard focus never disappears.
        let c = &colors;
        let sheet = color::over(&[c.window, c.sheet]);
        let grounds = [
            color::over(&[c.window, c.sidebar]),
            sheet,
            color::over(&[sheet, c.surface]),
            color::over(&[sheet, c.surface_hover]),
            color::over(&[sheet, c.surface_raised]),
        ];
        if grounds
            .iter()
            .any(|&g| color::contrast(color::over(&[g, c.focus_ring]), g) < 3.2)
        {
            colors.focus_ring = colors.text;
        }

        let density = options.density.or(file.density).unwrap_or_default();
        let r = |v: Option<f32>, fb: Option<f32>, d: f32| px(v.or(fb).unwrap_or(d));
        let radius = Radius {
            small: r(file.radius.small, fallback.radius.small, 6.0),
            medium: r(file.radius.medium, fallback.radius.medium, 10.0),
            large: r(file.radius.large, fallback.radius.large, 14.0),
        };
        let (fx, fb) = (&file.effects, &fallback.effects);
        let effects = Effects {
            elevation: fx.elevation.or(fb.elevation).unwrap_or(1.0).clamp(0.0, 2.0),
            selection_bar: fx.selection_bar.or(fb.selection_bar).unwrap_or(false),
        };
        let family = options
            .font_family
            .clone()
            .or_else(|| file.font.family.clone())
            .or_else(|| fallback.font.family.clone())
            .unwrap_or_else(|| "Segoe UI".into());
        let mono = file
            .font
            .mono
            .clone()
            .or_else(|| fallback.font.mono.clone())
            .unwrap_or_else(|| "Cascadia Mono".into());
        let size = options
            .font_size
            .or(file.font.size)
            .unwrap_or(14.0)
            .clamp(8.0, 32.0);
        let backdrop = if options.translucent {
            file.backdrop.unwrap_or_default()
        } else {
            Backdrop::None
        };
        Ok(Theme {
            name: file.name.clone().into(),
            is_dark,
            colors,
            radius,
            spacing: Spacing::for_density(density),
            density,
            font: Typography::new(family, mono, size),
            effects,
            backdrop,
        })
    }

    /// The decorative tint for slot `i` (0-based; wraps after the sixth).
    pub fn tint(&self, i: usize) -> Hsla {
        let c = &self.colors;
        [c.tint_1, c.tint_2, c.tint_3, c.tint_4, c.tint_5, c.tint_6][i % 6]
    }

    /// The low-alpha fill of an icon badge whose glyph is drawn in `tint`.
    pub fn tint_fill(&self, tint: Hsla) -> Hsla {
        let k = if self.is_dark {
            TINT_FILL_DARK
        } else {
            TINT_FILL_LIGHT
        };
        let mut c = tint;
        c.a *= k;
        c
    }

    /// Shadow layers `(y offset, blur, strength)` in the `shadow` colour,
    /// scaled by the theme's elevation. Empty when elevation is 0.
    fn shadows(&self, layers: &[(f32, f32, f32)]) -> Vec<BoxShadow> {
        let e = self.effects.elevation;
        if e <= 0.0 {
            return Vec::new();
        }
        layers
            .iter()
            .map(|&(y, blur, strength)| {
                let mut color = self.colors.shadow;
                color.a = (color.a * strength * e).min(1.0);
                BoxShadow {
                    color,
                    offset: point(px(0.), px(y)),
                    blur_radius: px(blur),
                    spread_radius: px(0.),
                    inset: false,
                }
            })
            .collect()
    }

    /// A small control lifted just off its surface: switch thumbs, the
    /// selected segment.
    pub fn control_shadow(&self) -> Vec<BoxShadow> {
        self.shadows(&[(1., 2., 0.6)])
    }

    /// Whether a fill lets what is under it show. A shadow is painted under
    /// the whole element, so through such a fill it is seen as a darker
    /// rectangle inside the element, with a lighter band where it fades
    /// out along the edges. An element with such a fill gets no shadow; its
    /// border and fill carry the depth.
    fn see_through(fill: Hsla) -> bool {
        fill.a < 0.5
    }

    /// A card at rest. Empty when `surface` is see-through.
    pub fn card_shadow(&self) -> Vec<BoxShadow> {
        if Self::see_through(self.colors.surface) {
            return Vec::new();
        }
        self.shadows(&[(1., 2., 0.5), (4., 14., 0.5)])
    }

    /// A hovered tile, one step above a card. Empty when `surface_hover`
    /// is see-through.
    pub fn card_hover_shadow(&self) -> Vec<BoxShadow> {
        if Self::see_through(self.colors.surface_hover) {
            return Vec::new();
        }
        self.hover_shadow()
    }

    /// A small opaque thing that floats over a card: a slider thumb.
    pub fn knob_shadow(&self) -> Vec<BoxShadow> {
        self.shadows(&[(1., 2., 0.5), (4., 14., 0.5)])
    }

    /// One step above a card, for an opaque surface: a tooltip.
    pub fn hover_shadow(&self) -> Vec<BoxShadow> {
        self.shadows(&[(2., 4., 0.6), (10., 26., 0.8)])
    }

    /// Menus, dialogs and toasts.
    pub fn raised_shadow(&self) -> Vec<BoxShadow> {
        self.shadows(&[(2., 6., 0.8), (16., 40., 1.4)])
    }

    /// A status colour (`danger`, `success`, `warning`, the accent) made
    /// fit for tinting. On a light ground a status colour is dark enough to
    /// read as text, and a dark colour at low alpha looks muddy, so the
    /// tint uses the same hue at a brighter lightness.
    fn status_tint(&self, status: Hsla, alpha: f32) -> Hsla {
        let mut c = status;
        if !self.is_dark {
            c.l = c.l.max(0.5);
        }
        c.a *= alpha;
        c
    }

    /// The fill of a banner in a status colour. On a dark ground it is
    /// neutral: a low-alpha yellow or green over dark grey turns olive, so
    /// there the border and the badge carry the status.
    pub fn status_fill(&self, status: Hsla) -> Hsla {
        if self.is_dark {
            self.colors.subtle_hover
        } else {
            self.status_tint(status, 0.11)
        }
    }

    /// The outline of a button with a danger label, at rest: the danger
    /// colour, a little quieter than the label. (Hovered and pressed it is
    /// the full colour.)
    pub fn danger_outline(&self) -> Hsla {
        self.colors.danger.opacity(0.8)
    }

    /// The border of a banner in a status colour.
    pub fn status_border(&self, status: Hsla) -> Hsla {
        self.status_tint(status, if self.is_dark { 0.5 } else { 0.4 })
    }

    /// The colour to paint behind everything.
    pub fn window_background(&self) -> Hsla {
        if self.backdrop == Backdrop::None {
            self.colors.window
        } else {
            self.colors.window_backdrop
        }
    }

    /// The built-in Glass theme, resolved with default options. Handy in
    /// tests and previews.
    pub fn glass(dark: bool) -> Theme {
        let reg = ThemeRegistry::builtin();
        let opts = ThemeOptions {
            mode: if dark {
                ColorMode::Dark
            } else {
                ColorMode::Light
            },
            ..ThemeOptions::default()
        };
        Theme::resolve(reg.glass(), reg.glass(), &opts).expect("built-in Glass resolves")
    }
}

/// Where a theme came from.
#[derive(Clone, Debug, PartialEq)]
pub enum ThemeSource {
    BuiltIn,
    User(PathBuf),
}

/// All known themes: built-ins first, then user files.
#[derive(Clone, Debug)]
pub struct ThemeRegistry {
    themes: Vec<(ThemeFile, ThemeSource)>,
}

/// Name of the default theme.
pub const DEFAULT_THEME: &str = "Glass";

const BUILTIN_SOURCES: [&str; 3] = [
    include_str!("../../themes/glass.toml"),
    include_str!("../../themes/graphite.toml"),
    include_str!("../../themes/console.toml"),
];

impl ThemeRegistry {
    /// The built-in themes only.
    pub fn builtin() -> ThemeRegistry {
        let themes = BUILTIN_SOURCES
            .iter()
            .map(|src| {
                let file = ThemeFile::parse(src).expect("built-in theme parses");
                (file, ThemeSource::BuiltIn)
            })
            .collect();
        ThemeRegistry { themes }
    }

    /// Adds user themes. A user theme with a built-in's name is skipped.
    pub fn add_user(&mut self, themes: Vec<(PathBuf, ThemeFile)>) {
        for (path, file) in themes {
            if self.find(&file.name).is_none() {
                self.themes.push((file, ThemeSource::User(path)));
            }
        }
    }

    /// The Glass theme (always present).
    pub fn glass(&self) -> &ThemeFile {
        &self.themes[0].0
    }

    /// Finds a theme by name, ignoring case.
    pub fn find(&self, name: &str) -> Option<&ThemeFile> {
        self.themes
            .iter()
            .map(|(f, _)| f)
            .find(|f| f.name.eq_ignore_ascii_case(name))
    }

    /// Every theme with its source.
    pub fn all(&self) -> &[(ThemeFile, ThemeSource)] {
        &self.themes
    }

    /// Resolves the named theme (falling back to Glass if unknown).
    pub fn resolve(&self, name: &str, options: &ThemeOptions) -> Result<Theme, String> {
        let file = self.find(name).unwrap_or_else(|| self.glass());
        Theme::resolve(file, self.glass(), options)
    }
}

/// Themes that loaded, and `(path, error)` for each file that did not.
pub type LoadedThemes = (Vec<(PathBuf, ThemeFile)>, Vec<(PathBuf, String)>);

/// Loads every `*.toml` theme in `dir`. Returns the themes that parsed and
/// an error per file that did not. A missing directory is not an error.
/// Blocking file I/O: call off the UI thread.
pub fn load_theme_dir(dir: &Path) -> LoadedThemes {
    let mut ok = Vec::new();
    let mut errors = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return (ok, errors);
    };
    let mut paths: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("toml"))
        })
        .collect();
    paths.sort();
    for path in paths {
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| ThemeFile::parse(&s))
        {
            Ok(file) => ok.push((path, file)),
            Err(e) => errors.push((path, e)),
        }
    }
    (ok, errors)
}

/// The active theme, as a GPUI global.
#[derive(Clone, Debug)]
pub struct ActiveTheme(pub Arc<Theme>);

impl Global for ActiveTheme {}

/// `cx.theme()` for any GPUI context.
pub trait ActiveThemeExt {
    fn theme(&self) -> &Arc<Theme>;
}

impl ActiveThemeExt for App {
    fn theme(&self) -> &Arc<Theme> {
        &self.global::<ActiveTheme>().0
    }
}

/// Installs `theme` and redraws every window.
pub fn set_theme(theme: Theme, cx: &mut App) {
    cx.set_global(ActiveTheme(Arc::new(theme)));
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_parse_and_glass_is_complete() {
        let reg = ThemeRegistry::builtin();
        assert_eq!(reg.glass().name, DEFAULT_THEME);
        for dark in [false, true] {
            let colors = if dark {
                &reg.glass().dark
            } else {
                &reg.glass().light
            };
            let colors = colors.as_ref().expect("glass has both modes");
            // Glass is the fallback, so it must define every token itself.
            assert!(colors.resolve(color::hex(0x0078d4)).is_ok());
        }
        for (file, _) in reg.all() {
            for mode in ColorMode::ALL {
                for system_dark in [false, true] {
                    let opts = ThemeOptions {
                        mode,
                        system_dark,
                        ..Default::default()
                    };
                    Theme::resolve(file, reg.glass(), &opts)
                        .unwrap_or_else(|e| panic!("{}: {e}", file.name));
                }
            }
        }
    }

    #[test]
    fn mode_selection() {
        let reg = ThemeRegistry::builtin();
        let sys_dark = ThemeOptions {
            system_dark: true,
            ..Default::default()
        };
        assert!(reg.resolve("glass", &sys_dark).unwrap().is_dark);
        let light = ThemeOptions {
            mode: ColorMode::Light,
            system_dark: true,
            ..Default::default()
        };
        assert!(!reg.resolve("Glass", &light).unwrap().is_dark);
        // Graphite is dark-only, so light mode still resolves to dark.
        assert!(reg.resolve("Graphite", &light).unwrap().is_dark);
    }

    #[test]
    fn options_override_theme_defaults() {
        let reg = ThemeRegistry::builtin();
        let opts = ThemeOptions {
            density: Some(Density::Comfortable),
            font_family: Some("Bahnschrift".into()),
            font_size: Some(16.0),
            translucent: false,
            ..Default::default()
        };
        let t = reg.resolve("Graphite", &opts).unwrap();
        assert_eq!(t.density, Density::Comfortable);
        assert_eq!(t.font.family.as_ref(), "Bahnschrift");
        assert_eq!(t.font.body, px(16.));
        assert_eq!(t.backdrop, Backdrop::None);
        assert_eq!(t.window_background(), t.colors.window);
    }

    #[test]
    fn accent_follows_options() {
        let reg = ThemeRegistry::builtin();
        let red = AccentPalette::from_base(color::hex(0xc42b1c));
        let opts = ThemeOptions {
            mode: ColorMode::Light,
            accent: red,
            ..Default::default()
        };
        let t = reg.resolve("Glass", &opts).unwrap();
        assert_eq!(t.colors.accent, red.for_mode(false));
    }

    #[test]
    fn user_theme_partial_falls_back_to_glass() {
        let src = r##"
            name = "Mine"
            [dark]
            accent = "#ff00ff"
        "##;
        let file = ThemeFile::parse(src).unwrap();
        let mut reg = ThemeRegistry::builtin();
        reg.add_user(vec![("mine.toml".into(), file)]);
        let t = reg
            .resolve(
                "mine",
                &ThemeOptions {
                    mode: ColorMode::Dark,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(t.colors.accent, color::hex(0xff00ff));
        let glass = Theme::glass(true);
        assert_eq!(t.colors.text, glass.colors.text);
    }

    #[test]
    fn bad_theme_files_are_rejected() {
        assert!(ThemeFile::parse("name = \"x\"").is_err(), "no variants");
        assert!(
            ThemeFile::parse("name = \"\"\n[light]").is_err(),
            "empty name"
        );
        assert!(
            ThemeFile::parse("name = \"x\"\n[light]\ntext = \"red\"").is_err(),
            "bad colour"
        );
        assert!(
            ThemeFile::parse("name = \"x\"\n[light]\nnot_a_token = \"#fff\"").is_err(),
            "unknown token"
        );
        assert!(
            ThemeFile::parse("name = \"x\"\n[font]\nsize = 99\n[light]").is_err(),
            "font size"
        );
    }

    #[test]
    fn user_cannot_shadow_builtin() {
        let mut reg = ThemeRegistry::builtin();
        let n = reg.all().len();
        let file = ThemeFile::parse("name = \"GLASS\"\n[light]").unwrap();
        reg.add_user(vec![("g.toml".into(), file)]);
        assert_eq!(reg.all().len(), n);
    }

    #[test]
    fn text_contrast_is_readable_in_builtins() {
        let reg = ThemeRegistry::builtin();
        for (file, _) in reg.all() {
            for dark in [false, true] {
                let opts = ThemeOptions {
                    mode: if dark {
                        ColorMode::Dark
                    } else {
                        ColorMode::Light
                    },
                    translucent: false,
                    ..Default::default()
                };
                let t = Theme::resolve(file, reg.glass(), &opts).unwrap();
                let ratio = color::contrast(t.colors.text, t.colors.window);
                assert!(
                    ratio >= 7.0,
                    "{} dark={dark}: text contrast {ratio}",
                    file.name
                );
                let muted = color::contrast(t.colors.text_muted, t.colors.window);
                assert!(
                    muted >= 4.5,
                    "{} dark={dark}: muted contrast {muted}",
                    file.name
                );
            }
        }
    }

    #[test]
    fn load_dir_reports_bad_files() {
        let dir = std::env::temp_dir().join(format!("op-ui-themes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("good.toml"), "name = \"Good\"\n[light]\n").unwrap();
        std::fs::write(dir.join("bad.toml"), "name = 3").unwrap();
        std::fs::write(dir.join("ignored.txt"), "x").unwrap();
        let (ok, errors) = load_theme_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(errors.len(), 1);
        assert!(
            load_theme_dir(Path::new("Z:\\does\\not\\exist"))
                .0
                .is_empty()
        );
    }

    fn builtin(name: &str, dark: bool) -> Theme {
        let opts = ThemeOptions {
            mode: if dark {
                ColorMode::Dark
            } else {
                ColorMode::Light
            },
            ..Default::default()
        };
        ThemeRegistry::builtin().resolve(name, &opts).unwrap()
    }

    #[test]
    fn builtins_define_the_layering_tokens() {
        let reg = ThemeRegistry::builtin();
        // Graphite and Console must not inherit Glass's look: every new
        // token and effect setting is written out in their own files.
        for name in ["Graphite", "Console"] {
            let file = reg.find(name).unwrap();
            let dark = file.dark.as_ref().unwrap();
            for (token, value) in [
                ("sheet", &dark.sheet),
                ("sheet_border", &dark.sheet_border),
                ("outline", &dark.outline),
                ("segment", &dark.segment),
                ("danger_fill", &dark.danger_fill),
                ("danger_hover", &dark.danger_hover),
                ("tint_1", &dark.tint_1),
                ("tint_2", &dark.tint_2),
                ("tint_3", &dark.tint_3),
                ("tint_4", &dark.tint_4),
                ("tint_5", &dark.tint_5),
                ("tint_6", &dark.tint_6),
            ] {
                assert!(value.is_some(), "{name} leaves `{token}` to Glass");
            }
            let fx = &file.effects;
            assert!(
                fx.elevation.is_some() && fx.selection_bar.is_some(),
                "{name} leaves an effect setting to Glass"
            );
        }

        let glass = builtin("Glass", false);
        assert_eq!(glass.radius.large, px(14.));
        assert!(glass.effects.elevation > 0.0);
        assert!(!glass.card_shadow().is_empty());
        assert!(!glass.raised_shadow().is_empty());
        assert!(glass.font.display > glass.font.title);

        // Console is flat: one colour, no radius, no shadow, no gradient.
        let console = builtin("Console", true);
        assert_eq!(console.effects.elevation, 0.0);
        assert!(console.effects.selection_bar);
        assert_eq!(console.radius.large, px(0.));
        assert!(console.card_shadow().is_empty());
        assert!(console.hover_shadow().is_empty());
        assert!(console.raised_shadow().is_empty());
        assert!(console.control_shadow().is_empty());
        assert_eq!(console.colors.sheet, console.colors.window);
        for i in 0..6 {
            assert_eq!(console.tint(i), console.colors.accent);
        }
    }

    #[test]
    fn a_theme_file_from_before_the_new_tokens_still_resolves() {
        // Written against the old token list: no sheet, tints,
        // outline or [effects].
        let src = r##"
            name = "Old"
            density = "compact"
            backdrop = "none"
            [radius]
            small = 2
            [light]
            window = "#fafafa"
            surface = "#ffffff"
            text = "#101010"
            control_border = "#00000020"
        "##;
        let file = ThemeFile::parse(src).unwrap();
        let mut reg = ThemeRegistry::builtin();
        reg.add_user(vec![("old.toml".into(), file)]);
        for mode in [ColorMode::Light, ColorMode::Dark] {
            let opts = ThemeOptions {
                mode,
                ..Default::default()
            };
            let t = reg.resolve("Old", &opts).unwrap();
            let glass = Theme::glass(false);
            assert!(!t.is_dark, "a light-only theme stays light");
            assert_eq!(t.colors.window, color::hex(0xfafafa));
            // What it leaves out comes from Glass in the same mode.
            assert_eq!(t.colors.sheet, glass.colors.sheet);
            assert_eq!(t.colors.tint_3, glass.colors.tint_3);
            assert_eq!(t.colors.outline, glass.colors.outline);
            assert_eq!(t.effects, glass.effects);
            assert_eq!(t.radius.small, px(2.));
            assert_eq!(t.radius.large, glass.radius.large);
        }
    }

    #[test]
    fn an_old_theme_file_keeps_its_own_accent_and_danger_looks() {
        use color::{contrast, on_color, over};
        let resolve = |src: &str| {
            let mut reg = ThemeRegistry::builtin();
            reg.add_user(vec![("old.toml".into(), ThemeFile::parse(src).unwrap())]);
            let opts = ThemeOptions {
                mode: ColorMode::Dark,
                ..Default::default()
            };
            reg.resolve("Old", &opts).unwrap()
        };
        let glass = Theme::glass(true);
        let spec = |s: &str, accent: Hsla| ColorSpec::parse(s).unwrap().resolve(accent);

        // A dark file from before the redesign: its own accent, the old
        // light danger colour with its hover, no [effects].
        let t = resolve(
            r##"
            name = "Old"
            [dark]
            accent = "#d83b01"
            danger = "#ff99a4"
            danger_hover = "#ff99a4/90"
        "##,
        );
        let own = color::hex(0xd83b01);
        assert_eq!(t.colors.accent, own);
        assert_ne!(glass.colors.accent, own, "the user's accent is another");
        // The destructive button is as it was: filled with `danger`,
        // hovered with the file's `danger_hover`, one label colour that
        // reads on both.
        assert_eq!(t.colors.danger_fill, t.colors.danger);
        assert_eq!(t.colors.danger_hover, spec("#ff99a4/90", own));
        let label = on_color(t.colors.danger_fill);
        for fill in [t.colors.danger_fill, t.colors.danger_hover] {
            let bg = over(&[t.colors.window, fill]);
            assert!(contrast(label, bg) >= 4.5, "{:.2}", contrast(label, bg));
        }

        // `danger` alone: the hover is worked out from it, as Glass used to.
        let t = resolve("name = \"Old\"\n[dark]\ndanger = \"#ff99a4\"");
        assert_eq!(t.colors.danger_fill, t.colors.danger);
        assert_eq!(t.colors.danger_hover, t.colors.danger.opacity(0.9));

        // Nothing about danger, and no accent of its own: all from Glass.
        let t = resolve("name = \"Old\"\n[dark]\nwindow = \"#101010\"");
        assert_eq!(t.colors.danger_fill, glass.colors.danger_fill);
        assert_eq!(t.colors.danger_hover, glass.colors.danger_hover);

        // The gradient, wash and glow of earlier versions are gone. A file
        // that still sets them loads, whatever it wrote there, and they
        // are not written back out.
        let old = "name = \"Old\"\n[effects]\ngradients = true\n[dark]\nwash = \"accent/9\"\n\
                   accent_top = \"accent+6\"\nfocus_glow = 3";
        let file = ThemeFile::parse(old).unwrap();
        assert_eq!(resolve(old).colors, glass.colors);
        let written = toml::to_string(&file).unwrap();
        for key in ["gradients", "wash", "accent_top", "focus_glow"] {
            assert!(!written.contains(key), "{key} written back");
        }
    }

    #[test]
    fn effects_are_checked() {
        let bad = "name = \"x\"\n[effects]\nelevation = 5\n[light]";
        assert!(ThemeFile::parse(bad).is_err(), "elevation range");
        let unknown = "name = \"x\"\n[effects]\nglow = true\n[light]";
        assert!(ThemeFile::parse(unknown).is_err(), "unknown effect");
        let ok = "name = \"x\"\n[effects]\nelevation = 0\ngradients = false\n[light]";
        let file = ThemeFile::parse(ok).unwrap();
        let reg = ThemeRegistry::builtin();
        let t = Theme::resolve(&file, reg.glass(), &ThemeOptions::default()).unwrap();
        assert!(t.card_shadow().is_empty());
    }

    /// Text at 4.5:1 and glyphs and control boundaries at 3:1, measured on
    /// what is actually on screen: every translucent token composited, in
    /// paint order, over the opaque `window` colour. Default accent, every
    /// built-in, both modes.
    /// The sheet's colour on screen over `base` (the window).
    fn sheet_under(base: Hsla, c: &Colors) -> Hsla {
        color::over(&[base, c.sheet])
    }

    #[test]
    fn a_see_through_card_has_no_shadow() {
        // Glass dark cards are a few percent of white: a shadow under them
        // would show through as a dark rectangle inside the card.
        let dark = builtin("Glass", true);
        assert!(dark.colors.surface.a < 0.5);
        assert!(dark.card_shadow().is_empty());
        assert!(dark.card_hover_shadow().is_empty());
        // Opaque things in the same theme keep theirs.
        assert!(!dark.knob_shadow().is_empty());
        assert!(!dark.hover_shadow().is_empty());
        assert!(!dark.raised_shadow().is_empty());
        // Glass light cards are nearly opaque and keep their shadow, as do
        // Graphite's opaque ones.
        assert!(!builtin("Glass", false).card_shadow().is_empty());
        assert!(!builtin("Glass", false).card_hover_shadow().is_empty());
        assert!(!builtin("Graphite", true).card_shadow().is_empty());
        // A flat theme has none at all.
        assert!(builtin("Console", true).knob_shadow().is_empty());
    }

    /// Everything a control sits on, as it ends up on screen over the
    /// opaque `window` colour.
    fn screen_grounds(t: &Theme) -> Vec<(&'static str, Hsla)> {
        use color::over;
        let c = &t.colors;
        let base = c.window;
        let sheet = sheet_under(base, c);
        // A card's shadow is painted under the card as well as around it,
        // so it is part of what the card's fill is composited over. This is
        // the middle of the card, where every layer of the shadow is at
        // full strength.
        let shaded = |shadow: Vec<BoxShadow>, fill: Hsla| {
            let under = shadow.iter().fold(sheet, |bg, s| over(&[bg, s.color]));
            over(&[under, fill])
        };
        vec![
            ("sidebar", over(&[base, c.sidebar])),
            ("sheet", sheet),
            ("card", shaded(t.card_shadow(), c.surface)),
            ("card without its shadow", over(&[sheet, c.surface])),
            (
                "hovered card",
                shaded(t.card_hover_shadow(), c.surface_hover),
            ),
            ("raised surface", over(&[sheet, c.surface_raised])),
        ]
    }

    /// The accent follows Windows, so the focus ring must show on every
    /// ground whatever accent the user picked, not only the default one.
    #[test]
    fn the_focus_ring_shows_with_any_accent() {
        let reg = ThemeRegistry::builtin();
        let mut accents = vec![AccentPalette::default()];
        for h in (0..360).step_by(20) {
            for l in [0.15, 0.3, 0.45, 0.6, 0.75, 0.9] {
                for s in [0.0, 0.9] {
                    let base = gpui::hsla(h as f32 / 360.0, s, l, 1.0);
                    accents.push(AccentPalette::from_base(base));
                }
            }
        }
        let mut failures = Vec::new();
        for (file, _) in reg.all() {
            for dark in [false, true] {
                for accent in &accents {
                    let opts = ThemeOptions {
                        mode: if dark {
                            ColorMode::Dark
                        } else {
                            ColorMode::Light
                        },
                        accent: *accent,
                        ..Default::default()
                    };
                    let t = reg.resolve(&file.name, &opts).unwrap();
                    if *accent == AccentPalette::default() && file.name != "Glass" {
                        // The fallback is for odd accents only: the default
                        // keeps each theme's own accent ring.
                        assert_ne!(t.colors.focus_ring, t.colors.text, "{}", file.name);
                    }
                    for (name, bg) in screen_grounds(&t) {
                        let ring = color::over(&[bg, t.colors.focus_ring]);
                        let r = color::contrast(ring, bg);
                        if r < 3.0 {
                            failures.push(format!(
                                "{} dark={dark} accent {:?}: ring on {name}: {r:.2}",
                                file.name, accent.base
                            ));
                        }
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} failures, first: {}",
            failures.len(),
            failures
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn layered_contrast_in_builtins() {
        use color::{contrast, on_color, over};
        let reg = ThemeRegistry::builtin();
        // Every failing pair is collected, so one run shows them all.
        let failures = std::cell::RefCell::new(Vec::<String>::new());
        for (file, _) in reg.all() {
            for dark in [false, true] {
                let t = builtin(&file.name, dark);
                let c = &t.colors;
                let check = |fg: Hsla, bg: Hsla, need: f32, what: &str| {
                    let r = contrast(over(&[bg, fg]), bg);
                    if r < need {
                        failures.borrow_mut().push(format!(
                            "{} dark={}: {what}: {r:.2} < {need}",
                            file.name, t.is_dark
                        ));
                    }
                };
                let text = |fg: Hsla, bg: Hsla, what: &str| check(fg, bg, 4.5, what);
                let mark = |fg: Hsla, bg: Hsla, what: &str| check(fg, bg, 3.0, what);
                for (name, bg) in screen_grounds(&t) {
                    // A hovered card is a home tile: it holds text,
                    // badges and chips, but no rows and no status text.
                    let tile = name == "hovered card";
                    for (kind, fg) in [("text", c.text), ("muted", c.text_muted)] {
                        text(fg, bg, &format!("{kind} on {name}"));
                        // Rows: hovered, pressed, selected.
                        let states: &[(&str, Hsla)] = if tile {
                            &[]
                        } else {
                            &[
                                ("hover", c.subtle_hover),
                                ("press", c.subtle_active),
                                ("selected", c.accent_subtle),
                            ]
                        };
                        for &(state, fill) in states {
                            let row = over(&[bg, fill]);
                            text(fg, row, &format!("{kind} on {state} row on {name}"));
                        }
                        // A key cap, and a clickable chip's label.
                        text(
                            fg,
                            over(&[bg, c.control]),
                            &format!("{kind} on a key cap on {name}"),
                        );
                        // A segmented control: every label on the
                        // track (hovered ones take normal text); only
                        // normal text sits on the selected segment,
                        // with the accent mark that says it is the
                        // selected one.
                        let track = over(&[bg, c.subtle_hover]);
                        text(fg, track, &format!("{kind} on a segment track on {name}"));
                        if kind == "text" {
                            let chip = over(&[track, c.segment]);
                            text(
                                fg,
                                chip,
                                &format!("{kind} on the selected segment on {name}"),
                            );
                            // (No segmented control sits on a home
                            // tile, the only hovered card.)
                            if !tile {
                                mark(
                                    c.accent,
                                    chip,
                                    &format!("the selected segment's mark on {name}"),
                                );
                            }
                        }
                        // Text fields and neutral buttons.
                        text(
                            fg,
                            over(&[bg, c.input]),
                            &format!("{kind} in a field on {name}"),
                        );
                    }
                    for (state, fill) in [
                        ("rest", c.control),
                        ("hover", c.control_hover),
                        ("press", c.control_active),
                    ] {
                        let button = over(&[bg, fill]);
                        text(c.text, button, &format!("button ({state}) on {name}"));
                    }
                    // Status text lives in pages: on the sheet, on
                    // cards and in popups, never in the sidebar.
                    let status: &[(&str, Hsla)] = if tile || name == "sidebar" {
                        &[]
                    } else {
                        &[
                            ("danger", c.danger),
                            ("success", c.success),
                            ("warning", c.warning),
                        ]
                    };
                    // (A button with a danger label, "Delete" among other
                    // row actions, has no fill for this reason: on the
                    // neutral button fill the danger colour falls short
                    // of 4.5:1 in the dark themes. Its label sits on the
                    // ground, or on the hover fill of the row it is in.)
                    for &(kind, fg) in status {
                        text(fg, bg, &format!("{kind} text on {name}"));
                    }
                    // That button sits in a row, and the row's hover
                    // fill is under it while the pointer is there. Its
                    // outline is what tells it from its neighbours.
                    if !status.is_empty() {
                        mark(
                            over(&[bg, t.danger_outline()]),
                            bg,
                            &format!("a danger button's outline on {name}"),
                        );
                        text(
                            c.danger,
                            over(&[bg, c.subtle_hover]),
                            &format!("danger label on a hovered row on {name}"),
                        );
                    }
                    // Banners: normal text on the tinted fill, and the
                    // status glyph on its badge on that fill.
                    let banners: &[(&str, Hsla, Hsla)] = if tile || name == "sidebar" {
                        &[]
                    } else {
                        &[
                            // Info is neutral, as `Banner` draws it.
                            ("info", c.accent, c.subtle_hover),
                            ("danger", c.danger, t.status_fill(c.danger)),
                            ("success", c.success, t.status_fill(c.success)),
                            ("warning", c.warning, t.status_fill(c.warning)),
                        ]
                    };
                    for &(kind, status, fill) in banners {
                        let fill = over(&[bg, fill]);
                        text(c.text, fill, &format!("text on a {kind} banner on {name}"));
                        text(
                            c.text_muted,
                            fill,
                            &format!("muted on a {kind} banner on {name}"),
                        );
                        mark(
                            status,
                            over(&[fill, t.tint_fill(status)]),
                            &format!("{kind} banner glyph on {name}"),
                        );
                    }
                    // A destructive button: its label on the rest and
                    // hover fills.
                    if !tile {
                        let on = on_color(c.danger_fill);
                        for (state, fill) in [("rest", c.danger_fill), ("hover", c.danger_hover)] {
                            text(
                                on,
                                over(&[bg, fill]),
                                &format!("label on a danger button ({state}) on {name}"),
                            );
                        }
                    }
                    // The slider's unfilled track is drawn in `outline`
                    // (checked below); its thumb is a raised surface.
                    mark(
                        c.accent,
                        over(&[bg, c.surface_raised]),
                        &format!("slider thumb dot on {name}"),
                    );
                    // Control boundaries: fields, checkboxes and switch
                    // tracks against their surroundings and their fill.
                    mark(c.outline, bg, &format!("outline on {name}"));
                    mark(
                        c.outline,
                        over(&[bg, c.input]),
                        &format!("outline around a field on {name}"),
                    );
                    mark(
                        c.outline,
                        over(&[bg, c.control]),
                        &format!("outline around a switch on {name}"),
                    );
                    mark(c.focus_ring, bg, &format!("focus ring on {name}"));
                    // Accent as a shape: switch track, checkbox, the
                    // selected item's badge.
                    mark(c.accent, bg, &format!("accent on {name}"));
                    mark(
                        c.accent,
                        over(&[bg, c.accent_subtle]),
                        &format!("accent badge on a selected row on {name}"),
                    );
                    // Icon badges: the tinted glyph on its own fill.
                    for i in 0..6 {
                        let tint = t.tint(i);
                        let fill = over(&[bg, t.tint_fill(tint)]);
                        mark(tint, fill, &format!("tint_{} glyph on {name}", i + 1));
                    }
                }

                // Filled controls.
                for (name, bg) in [
                    ("accent", c.accent),
                    ("accent_hover", c.accent_hover),
                    ("accent_active", c.accent_active),
                ] {
                    text(c.text_on_accent, bg, &format!("text on {name}"));
                }
            }
        }
        let mut failures = failures.into_inner();
        failures.sort();
        failures.dedup();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
