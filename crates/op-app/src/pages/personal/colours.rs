//! Colours and theme: Windows' light/dark mode as one choice, the accent
//! (Windows' own 48 colours, automatic, or any colour) and where it shows,
//! transparency effects, and a wallpaper summary with its fit.
//!
//! Everything here is per-user state written by this process (see the module
//! docs in `mod.rs`); each change is one journal entry with Undo.

use super::{
    CAT, COLOURS_AREA, Load, bool_of, current_backend, failed, open_settings, text_of, user_op,
};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use op_core::{
    ApplyError, ChangeApplier, ChangeOp, NewChange, PageId, SettingEntry, SettingTarget, Value,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Segmented, Select, SelectEvent, SettingRow, TextInput, TextInputEvent, Toast,
    Toggle, focus_ring, has_visible_focus, keyed_focus, section_header,
};
use op_ui::icons;
use op_ui::theme::color;
use op_win::appearance::Rgb;
use op_win::personal::{
    AccentChoice, AccentState, ColourSnapshot, PersonalizationRead, PersonalizationWrite,
    ThemeChange, ThemeState, WallpaperChange, WallpaperFit, WallpaperKind, WallpaperState,
    WriteError,
};
use std::sync::Arc;

const ID: PageId = PageId::new("personal.colours");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Colours and theme",
    description: "Windows light or dark mode, accent colour, transparency and wallpaper",
    category: CAT,
    icon: icons::PALETTE,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "personal.colours.mode",
        "Light or dark mode",
        "Choose light or dark for Windows and apps",
        &[
            "dark mode",
            "light mode",
            "dark theme",
            "night mode",
            "app mode",
            "windows mode",
            "theme",
            "colors",
            "colours",
            "personalization",
        ],
        CAT,
        SettingTarget::anchor(ID, "mode"),
    )
    // The Windows Colors page: mode, accent and transparency are all here.
    .replacing(&["ms.personalization-colors"]),
    SettingEntry::new(
        "personal.colours.accent",
        "Accent colour",
        "The colour Windows uses for highlights, buttons and selections",
        &[
            "accent color",
            "highlight",
            "windows color",
            "custom color",
            "automatic accent",
            "hex",
        ],
        CAT,
        SettingTarget::anchor(ID, "accent"),
    ),
    SettingEntry::new(
        "personal.colours.surfaces",
        "Accent colour on Start, taskbar and title bars",
        "Show the accent colour on Windows surfaces",
        &[
            "title bar color",
            "taskbar color",
            "start color",
            "window borders",
        ],
        CAT,
        SettingTarget::anchor(ID, "accent"),
    ),
    SettingEntry::new(
        "personal.colours.transparency",
        "Transparency effects",
        "Turn Windows translucent surfaces on or off",
        &[
            "acrylic",
            "mica",
            "blur",
            "translucent",
            "transparent",
            "glass",
        ],
        CAT,
        SettingTarget::anchor(ID, "transparency"),
    ),
    SettingEntry::new(
        "personal.colours.wallpaper",
        "Wallpaper and how it fits",
        "See your desktop background and choose Fill, Fit, Stretch, Tile, Center or Span",
        &[
            "background",
            "desktop background",
            "wallpaper fit",
            "picture",
            "fill",
            "stretch",
            "tile",
            "center",
            "span",
        ],
        CAT,
        SettingTarget::anchor(ID, "wallpaper"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[
    ("mode", 1),
    ("transparency", 1),
    ("accent", 2),
    ("wallpaper", 3),
];

const WINDOWS_COLOURS_PAGE: &str = "ms-settings:personalization-colors";
const WINDOWS_BACKGROUND_PAGE: &str = "ms-settings:personalization-background";

/// The 48 colours Windows offers, in its order (rows of eight).
const PALETTE: [u32; 48] = [
    0xFFB900, 0xFF8C00, 0xF7630C, 0xCA5010, 0xDA3B01, 0xEF6950, 0xD13438, 0xFF4343, 0xE74856,
    0xE81123, 0xEA005E, 0xC30052, 0xE3008C, 0xBF0077, 0xC239B3, 0x9A0089, 0x0078D7, 0x0063B1,
    0x8E8CD8, 0x6B69D6, 0x8764B8, 0x744DA9, 0xB146C2, 0x881798, 0x0099BC, 0x2D7D9A, 0x00B7C3,
    0x038387, 0x00B294, 0x018574, 0x00CC6A, 0x10893E, 0x7A7574, 0x5D5A58, 0x68768A, 0x515C6B,
    0x567C73, 0x486860, 0x498205, 0x107C10, 0x767676, 0x4C4A48, 0x69797E, 0x4A5459, 0x647C64,
    0x525E54, 0x847545, 0x7E735F,
];

fn rgb(hex: u32) -> Rgb {
    Rgb::new((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Parses `#rrggbb`, `rrggbb` or `#rgb`.
pub(super) fn parse_hex(s: &str) -> Option<Rgb> {
    let s = s.trim().trim_start_matches('#');
    if !s.is_ascii() {
        return None;
    }
    match s.len() {
        6 => u32::from_str_radix(s, 16).ok().map(rgb),
        3 => {
            let v = u32::from_str_radix(s, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
            Some(Rgb::new((r * 17) as u8, (g * 17) as u8, (b * 17) as u8))
        }
        _ => None,
    }
}

fn hex_text(c: Rgb) -> String {
    format!("#{:06x}", c.to_u32())
}

// --- Journal ----------------------------------------------------------------------

/// The journal keys of the theme switches.
const THEME_KEYS: [&str; 5] = [
    "apps_light",
    "system_light",
    "transparency",
    "accent_surfaces",
    "accent_titlebars",
];

fn theme_field(s: &ThemeState, key: &str) -> Option<bool> {
    Some(match key {
        "apps_light" => s.apps_light,
        "system_light" => s.system_light,
        "transparency" => s.transparency,
        "accent_surfaces" => s.accent_on_surfaces,
        "accent_titlebars" => s.accent_on_title_bars,
        _ => return None,
    })
}

fn theme_change(key: &str, v: bool) -> Option<ThemeChange> {
    let mut c = ThemeChange::default();
    match key {
        "apps_light" => c.apps_light = Some(v),
        "system_light" => c.system_light = Some(v),
        "transparency" => c.transparency = Some(v),
        "accent_surfaces" => c.accent_on_surfaces = Some(v),
        "accent_titlebars" => c.accent_on_title_bars = Some(v),
        _ => return None,
    }
    Some(c)
}

/// One op per switch that actually changed.
fn theme_ops(before: ThemeState, change: ThemeChange) -> Vec<ChangeOp> {
    let after = before.with(change);
    THEME_KEYS
        .iter()
        .filter_map(|k| {
            let (b, a) = (theme_field(&before, k)?, theme_field(&after, k)?);
            (b != a).then(|| user_op(COLOURS_AREA, k, Value::Bool(b), Value::Bool(a)))
        })
        .collect()
}

/// Undoes colour, accent and wallpaper-fit changes: compare-and-set on the
/// value the change left.
pub(super) struct ColoursApplier {
    pub read: Arc<dyn PersonalizationRead>,
    pub write: Arc<dyn PersonalizationWrite>,
}

impl ChangeApplier for ColoursApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let invalid = |what: &str| ApplyError::Invalid(format!("saved {what}"));
        let conflict = || ApplyError::Conflict(format!("{} changed since", op.key));
        match op.key.as_str() {
            k if THEME_KEYS.contains(&k) => {
                let before = bool_of(&op.before).ok_or_else(|| invalid("switch"))?;
                let after = bool_of(&op.after).ok_or_else(|| invalid("switch"))?;
                let now = self.read.theme().map_err(failed)?;
                if theme_field(&now, k) != Some(before) {
                    return Err(conflict());
                }
                let change = theme_change(k, after).ok_or_else(|| invalid("key"))?;
                self.write.set_theme(change).map(|_| ()).map_err(failed)
            }
            "accent" => {
                let before = text_of(&op.before)
                    .and_then(ColourSnapshot::from_text)
                    .ok_or_else(|| invalid("accent"))?;
                let after = text_of(&op.after)
                    .and_then(ColourSnapshot::from_text)
                    .ok_or_else(|| invalid("accent"))?;
                if self.read.colour_snapshot().map_err(failed)? != before {
                    return Err(conflict());
                }
                self.write.restore_colours(&after).map_err(failed)
            }
            "wallpaper_fit" => {
                let before = text_of(&op.before)
                    .and_then(WallpaperFit::from_id)
                    .ok_or_else(|| invalid("fit"))?;
                let after = text_of(&op.after)
                    .and_then(WallpaperFit::from_id)
                    .ok_or_else(|| invalid("fit"))?;
                if self.read.wallpaper().map_err(failed)?.fit != before {
                    return Err(conflict());
                }
                self.write
                    .set_wallpaper(WallpaperChange::Fit(after))
                    .map(|_| ())
                    .map_err(failed)
            }
            other => Err(ApplyError::Invalid(format!("colour key {other:?}"))),
        }
    }
}

// --- The page ------------------------------------------------------------------------

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| ColoursPage::new(anchor, window, cx)).into()
}

fn fit_labels() -> Vec<&'static str> {
    WallpaperFit::ALL.iter().map(|f| f.label()).collect()
}

pub struct ColoursPage {
    scroll: ScrollHandle,
    backend: super::PersonalBackend,
    theme: Option<ThemeState>,
    accent: Option<AccentState>,
    wallpaper: Option<WallpaperState>,
    theme_load: Load,
    wallpaper_load: Load,
    generation: u64,
    undo_seen: u64,
    fit_select: Entity<Select>,
    hex_input: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl ColoursPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let fit_select = cx.new(|cx| Select::new("Wallpaper fit", fit_labels(), 0, cx));
        let hex_input = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("#rrggbb")
                .label("Custom accent colour")
                .max_len(7)
        });
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.undo_seen {
                    this.undo_seen = n;
                    this.load(cx);
                }
            }),
            cx.subscribe(&fit_select, |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                if let Some(f) = WallpaperFit::ALL.get(*ix) {
                    this.set_fit(*f, cx);
                }
            }),
            cx.subscribe(
                &hex_input,
                |this: &mut Self, input, e: &TextInputEvent, cx| {
                    if *e == TextInputEvent::Submitted {
                        let text = input.read(cx).text().to_string();
                        this.apply_hex(&text, cx);
                    }
                },
            ),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = ColoursPage {
            scroll,
            backend: current_backend(),
            theme: None,
            accent: None,
            wallpaper: None,
            theme_load: Load::Loading,
            wallpaper_load: Load::Loading,
            generation: 0,
            undo_seen,
            fit_select,
            hex_input,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    /// Reads the quick state first and the wallpaper (a COM call) separately,
    /// so the controls paint before the wallpaper arrives.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.pers_read.clone();
        let quick = {
            let read = read.clone();
            cx.background_executor()
                .spawn(async move { read.theme().and_then(|t| read.accent().map(|a| (t, a))) })
        };
        let wall = cx
            .background_executor()
            .spawn(async move { read.wallpaper() });
        cx.spawn(async move |this, cx| {
            let r = quick.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match r {
                    Ok((t, a)) => {
                        p.theme = Some(t);
                        p.accent = Some(a);
                        p.theme_load = Load::Ready;
                    }
                    Err(e) => p.theme_load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let r = wall.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match r {
                    Ok(w) => {
                        let ix = WallpaperFit::ALL
                            .iter()
                            .position(|f| *f == w.fit)
                            .unwrap_or(0);
                        p.fit_select.update(cx, |s, cx| s.set_selected(ix, cx));
                        p.wallpaper = Some(w);
                        p.wallpaper_load = Load::Ready;
                    }
                    Err(e) => p.wallpaper_load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refuse(&mut self, what: &str, e: WriteError, cx: &mut Context<Self>) {
        toast(Toast::new(format!("Could not change {what}: {e}")), cx);
        self.load(cx);
    }

    /// Changes theme switches: they move at once, one write and one
    /// broadcast run in the background, and the change is journalled.
    fn change_theme(&mut self, change: ThemeChange, text: String, cx: &mut Context<Self>) {
        if let Some(t) = self.theme {
            self.theme = Some(t.with(change));
            cx.notify();
        }
        let write = self.backend.pers_write.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_theme(change) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| match r {
                Ok(before) => {
                    let ops = theme_ops(before, change);
                    if !ops.is_empty() {
                        record_change(NewChange::reversible(text, ops), cx);
                    }
                }
                Err(e) => p.refuse("the colour settings", e, cx),
            })
            .ok();
        })
        .detach();
    }

    fn set_accent(&mut self, choice: AccentChoice, name: String, cx: &mut Context<Self>) {
        if let AccentChoice::Colour(c) = choice {
            self.accent = Some(AccentState {
                colour: c,
                automatic: false,
            });
        } else if let Some(a) = &mut self.accent {
            a.automatic = true;
        }
        cx.notify();
        let write = self.backend.pers_write.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_accent(choice) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| match r {
                Ok((before, after)) => {
                    if before != after {
                        record_change(
                            NewChange::reversible(
                                format!("Accent set to {name}"),
                                vec![user_op(
                                    COLOURS_AREA,
                                    "accent",
                                    Value::Text(before.to_text()),
                                    Value::Text(after.to_text()),
                                )],
                            ),
                            cx,
                        );
                    }
                }
                Err(e) => p.refuse("the accent colour", e, cx),
            })
            .ok();
        })
        .detach();
    }

    fn apply_hex(&mut self, text: &str, cx: &mut Context<Self>) {
        match parse_hex(text) {
            Some(c) => {
                let name = hex_text(c);
                self.set_accent(AccentChoice::Colour(c), name, cx);
            }
            None => toast(
                Toast::new("Enter a colour like #0078d4 (six hex digits)."),
                cx,
            ),
        }
    }

    fn set_fit(&mut self, fit: WallpaperFit, cx: &mut Context<Self>) {
        if let Some(w) = &mut self.wallpaper {
            if w.fit == fit {
                return;
            }
            w.fit = fit;
        }
        cx.notify();
        let write = self.backend.pers_write.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_wallpaper(WallpaperChange::Fit(fit)) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| match r {
                Ok(before) if before.fit != fit => record_change(
                    NewChange::reversible(
                        format!("Wallpaper fit set to {}", fit.label()),
                        vec![user_op(
                            COLOURS_AREA,
                            "wallpaper_fit",
                            Value::Text(before.fit.id().into()),
                            Value::Text(fit.id().into()),
                        )],
                    ),
                    cx,
                ),
                Ok(_) => {}
                Err(e) => p.refuse("the wallpaper", e, cx),
            })
            .ok();
        })
        .detach();
    }
}

/// Swatches per palette row: 48 / 12 gives four even rows.
const PALETTE_COLUMNS: usize = 12;

/// One section: heading, cards and links, with the standard gap between
/// them so cards never touch.
fn section(t: &op_ui::Theme) -> gpui::Div {
    div().flex().flex_col().gap(t.spacing.s)
}

fn swatch(
    hex: u32,
    selected: bool,
    this: gpui::WeakEntity<ColoursPage>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let id = SharedString::from(format!("accent-{hex:06x}"));
    let focus = keyed_focus(id.clone(), window, cx);
    let ring = has_visible_focus(&focus, window);
    let t = cx.theme().clone();
    let name = hex_text(rgb(hex));
    div()
        .id(id)
        .track_focus(&focus)
        .role(gpui::Role::RadioButton)
        .aria_label(SharedString::from(format!("Accent {name}")))
        .aria_selected(selected)
        .relative()
        // As wide as its share of the card, so the grid fills it; the
        // corners are the theme's, as for the swatches on the appearance
        // page.
        .flex_1()
        .min_w(px(28.))
        .h(px(28.))
        .rounded(t.radius.medium)
        .bg(color::hex(hex))
        .border_2()
        .border_color(if selected {
            t.colors.text
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let name = name.clone();
            this.update(cx, |p, cx| {
                p.set_accent(AccentChoice::Colour(rgb(hex)), name, cx)
            })
            .ok();
        })
        .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
}

fn wallpaper_summary(w: &WallpaperState) -> String {
    match (w.kind, w.picture_name()) {
        (WallpaperKind::Picture, Some(n)) => format!("Picture: {n}"),
        (WallpaperKind::Picture, None) => "Picture (none chosen)".into(),
        (WallpaperKind::SolidColour, _) => format!("Solid colour {}", hex_text(w.colour)),
        (k, _) => k.label().to_string(),
    }
}

impl Render for ColoursPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        let mut sections = vec![
            scaffold::header(
                "Colours and theme",
                Some("Windows' own colours. Changes apply at once and can be undone."),
                cx,
            )
            .into_any_element(),
        ];

        // --- Mode, transparency ---
        let mut mode_card = Card::new().id("card-mode");
        // What stands under the card while there is nothing to set. (Only
        // then: an empty element would still take a gap.)
        let mut note = None;
        match (&self.theme_load, self.theme) {
            (Load::Failed(e), _) => {
                note = Some(
                    div()
                        .text_color(t.colors.warning)
                        .child(format!("The colour settings could not be read: {e}")),
                );
            }
            (_, None) => {
                note = Some(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Reading the colour settings…"),
                );
            }
            (_, Some(th)) => {
                let on_mode = this.clone();
                let mixed = th.apps_light != th.system_light;
                mode_card = mode_card
                    .child(
                        SettingRow::new("Mode")
                            .icon(icons::PALETTE)
                            .description(if mixed {
                                "Apps and Windows use different modes. Pick one to set both."
                            } else {
                                "Light or dark, for Windows and apps"
                            })
                            .control(
                                Segmented::new(
                                    "win-mode",
                                    "Windows colour mode",
                                    ["Light", "Dark"],
                                    usize::from(!th.apps_light),
                                )
                                .on_select(move |i, _, cx| {
                                    let light = i == 0;
                                    on_mode
                                        .update(cx, |p, cx| {
                                            p.change_theme(
                                                ThemeChange::mode(light),
                                                format!(
                                                    "Windows set to {} mode",
                                                    if light { "light" } else { "dark" }
                                                ),
                                                cx,
                                            )
                                        })
                                        .ok();
                                }),
                            ),
                    )
                    .child({
                        let this = this.clone();
                        SettingRow::new("Transparency effects")
                            .indent()
                            .description("Translucent window and menu surfaces")
                            .control(
                                Toggle::new(
                                    "win-transparency",
                                    th.transparency,
                                    "Transparency effects",
                                )
                                .on_change(move |on, _, cx| {
                                    this.update(cx, |p, cx| {
                                        p.change_theme(
                                            ThemeChange {
                                                transparency: Some(on),
                                                ..Default::default()
                                            },
                                            format!(
                                                "Transparency effects turned {}",
                                                if on { "on" } else { "off" }
                                            ),
                                            cx,
                                        )
                                    })
                                    .ok();
                                }),
                            )
                    });
            }
        }
        sections.push(
            section(&t)
                .child(section_header("Mode", cx).pb_0())
                .child(mode_card)
                .children(note)
                .into_any_element(),
        );

        // --- Accent ---
        let mut accent_col = div().flex().flex_col().gap(t.spacing.s);
        if let Some(a) = self.accent {
            // Windows' 48 accent colours as an even grid: four rows of 12.
            let mut grid = div().flex().flex_col().gap(t.spacing.s);
            for row in PALETTE.chunks(PALETTE_COLUMNS) {
                let mut line = div().flex().gap(t.spacing.s);
                for &hex in row {
                    let sel = !a.automatic && a.colour.to_u32() == hex;
                    line = line.child(swatch(hex, sel, this.clone(), window, cx));
                }
                grid = grid.child(line);
            }
            let hex_input = self.hex_input.clone();
            let this_apply = this.clone();
            let this_auto = this.clone();
            let auto_button = Button::new("accent-auto", "Automatic")
                .variant(if a.automatic {
                    op_ui::controls::ButtonVariant::Primary
                } else {
                    op_ui::controls::ButtonVariant::Secondary
                })
                .on_click(move |_, _, cx| {
                    this_auto
                        .update(cx, |p, cx| {
                            p.set_accent(AccentChoice::Automatic, "automatic".into(), cx)
                        })
                        .ok();
                });
            accent_col = accent_col
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(t.spacing.m)
                        .child(
                            div()
                                .size(px(40.))
                                .rounded(t.radius.medium)
                                .bg(color::hex(a.colour.to_u32())),
                        )
                        .child(div().flex_1().child(format!(
                            "{}{}",
                            hex_text(a.colour),
                            if a.automatic {
                                " (from your wallpaper)"
                            } else {
                                ""
                            }
                        )))
                        .child(auto_button),
                )
                .child(grid)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(t.spacing.s)
                        .child(div().w(px(160.)).child(hex_input.clone()))
                        .child(Button::new("accent-custom", "Use custom colour").on_click(
                            move |_, _, cx| {
                                let text = hex_input.read(cx).text().to_string();
                                this_apply.update(cx, |p, cx| p.apply_hex(&text, cx)).ok();
                            },
                        )),
                );
        }
        let accent_card = Card::new().id("card-accent").padded().child(accent_col);
        if let Some(th) = self.theme {
            let (a, b) = (this.clone(), this.clone());
            sections.push(
                section(&t)
                    .child(section_header("Accent colour", cx).pb_0())
                    .child(accent_card)
                    .child(
                        Card::new()
                            .id("card-accent-where")
                            .child(
                                SettingRow::new("Show accent on Start and taskbar").control(
                                    Toggle::new(
                                        "accent-surfaces",
                                        th.accent_on_surfaces,
                                        "Accent colour on Start and taskbar",
                                    )
                                    .on_change(
                                        move |on, _, cx| {
                                            a.update(cx, |p, cx| {
                                                p.change_theme(
                                                    ThemeChange {
                                                        accent_on_surfaces: Some(on),
                                                        ..Default::default()
                                                    },
                                                    format!(
                                                        "Accent on Start and taskbar turned {}",
                                                        if on { "on" } else { "off" }
                                                    ),
                                                    cx,
                                                )
                                            })
                                            .ok();
                                        },
                                    ),
                                ),
                            )
                            .child(
                                SettingRow::new("Show accent on title bars and borders").control(
                                    Toggle::new(
                                        "accent-titlebars",
                                        th.accent_on_title_bars,
                                        "Accent colour on title bars and window borders",
                                    )
                                    .on_change(
                                        move |on, _, cx| {
                                            b.update(cx, |p, cx| {
                                                p.change_theme(
                                                    ThemeChange {
                                                        accent_on_title_bars: Some(on),
                                                        ..Default::default()
                                                    },
                                                    format!(
                                                        "Accent on title bars turned {}",
                                                        if on { "on" } else { "off" }
                                                    ),
                                                    cx,
                                                )
                                            })
                                            .ok();
                                        },
                                    ),
                                ),
                            ),
                    )
                    .into_any_element(),
            );
        } else {
            sections.push(
                section(&t)
                    .child(section_header("Accent colour", cx).pb_0())
                    .child(accent_card)
                    .into_any_element(),
            );
        }

        // --- Wallpaper ---
        let mut wall = Card::new().id("card-wallpaper");
        match (&self.wallpaper_load, &self.wallpaper) {
            (Load::Failed(e), _) => {
                wall = wall.child(
                    SettingRow::new("Wallpaper")
                        .description(format!("The wallpaper could not be read: {e}")),
                );
            }
            (_, None) => {
                wall = wall.child(SettingRow::new("Wallpaper").description("Reading…"));
            }
            (_, Some(w)) => {
                wall = wall
                    .child(SettingRow::new("Desktop background").description(wallpaper_summary(w)));
                if w.kind == WallpaperKind::Picture {
                    wall = wall.child(
                        SettingRow::new("Fit")
                            .description("How the picture fills the screen")
                            .control(self.fit_select.clone()),
                    );
                }
            }
        }
        wall = wall.child(
            SettingRow::new("Choose a picture, colour or slideshow")
                .description("Picking pictures stays in Windows Settings")
                .control(
                    Button::new("open-background", "Open in Windows")
                        .icon(icons::OPEN_EXTERNAL)
                        .subtle()
                        .on_click(|_, _, cx| open_settings(WINDOWS_BACKGROUND_PAGE, cx)),
                ),
        );
        sections.push(
            section(&t)
                .child(section_header("Wallpaper", cx).pb_0())
                .child(wall)
                .child(scaffold::link_row(
                    [Button::new("open-colours", "Open Colors in Windows")
                        .icon(icons::OPEN_EXTERNAL)
                        .subtle()
                        .on_click(|_, _, cx| open_settings(WINDOWS_COLOURS_PAGE, cx))],
                    cx,
                ))
                .into_any_element(),
        );

        scaffold::body("colours-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::personal::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<ColoursPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| ColoursPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn journal_len(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
                .len()
        })
    }

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("#0078d4"), Some(Rgb::new(0, 0x78, 0xD4)));
        assert_eq!(parse_hex("0078D4"), Some(Rgb::new(0, 0x78, 0xD4)));
        assert_eq!(parse_hex(" #fa0 "), Some(Rgb::new(0xFF, 0xAA, 0)));
        for bad in ["", "#12345", "#gggggg", "#1234567", "é12345"] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
        assert_eq!(hex_text(Rgb::new(1, 2, 3)), "#010203");
    }

    #[test]
    fn the_palette_has_48_distinct_colours() {
        let mut v = PALETTE.to_vec();
        v.sort_unstable();
        v.dedup();
        assert_eq!(v.len(), 48);
    }

    #[test]
    fn theme_ops_list_only_what_changed() {
        let before = ThemeState {
            apps_light: false,
            system_light: true,
            ..ThemeState::DEFAULT
        };
        let ops = theme_ops(before, ThemeChange::mode(true));
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].key, "apps_light");
        assert_eq!(ops[0].before, Value::Bool(false));
        assert_eq!(ops[0].after, Value::Bool(true));
        assert!(theme_ops(before, ThemeChange::default()).is_empty());
    }

    #[test]
    fn page_loads_state_and_wallpaper() {
        let (mut cx, _) = setup("colours-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.theme_load, Load::Ready);
            assert_eq!(p.wallpaper_load, Load::Ready);
            assert!(!p.theme.unwrap().apps_light);
            assert_eq!(p.accent.unwrap().colour, Rgb::new(0x10, 0x7C, 0x10));
            assert_eq!(
                p.wallpaper.as_ref().unwrap().picture_name(),
                Some("dunes.jpg")
            );
        });
    }

    #[test]
    fn switching_to_light_is_one_journalled_step_with_one_broadcast_and_undo() {
        let (mut cx, _) = setup("colours-mode", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.change_theme(
                    ThemeChange::mode(true),
                    "Windows set to light mode".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let f = fakes();
        assert!(f.pers.theme_state().apps_light && f.pers.theme_state().system_light);
        assert_eq!(f.pers.broadcasts(), 1);
        assert_eq!(journal_len(cx), 1);

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(!f.pers.theme_state().apps_light && !f.pers.theme_state().system_light);
        cx.update(|_, cx| assert!(!page.read(cx).theme.unwrap().apps_light, "page reloads"));
    }

    #[test]
    fn accent_change_and_undo_restore_every_value() {
        let (mut cx, _) = setup("colours-accent", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        let start = f.pers.colour_snapshot().unwrap();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_accent(
                    AccentChoice::Colour(Rgb::new(0xE8, 0x11, 0x23)),
                    "#e81123".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(f.pers.accent().unwrap().colour, Rgb::new(0xE8, 0x11, 0x23));
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.pers.colour_snapshot().unwrap(), start);
    }

    #[test]
    fn a_bad_custom_colour_changes_nothing() {
        let (mut cx, _) = setup("colours-badhex", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.apply_hex("not a colour", cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        assert_eq!(fakes().pers.broadcasts(), 0);
    }

    #[test]
    fn wallpaper_fit_change_and_undo() {
        let (mut cx, _) = setup("colours-fit", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_fit(WallpaperFit::Tile, cx)));
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(f.pers.wallpaper_state().fit, WallpaperFit::Tile);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.pers.wallpaper_state().fit, WallpaperFit::Fill);
    }

    #[test]
    fn a_failed_write_reverts_the_page_and_journals_nothing() {
        let (mut cx, _) = setup("colours-fail", None, None);
        let (page, cx) = open(&mut cx);
        fakes().pers.fail_next("denied");
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.change_theme(ThemeChange::mode(true), "x".into(), cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        cx.update(|_, cx| assert!(!page.read(cx).theme.unwrap().apps_light));
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
    }

    #[test]
    fn undo_conflicts_when_windows_changed_it_meanwhile() {
        let b = current_backend();
        let mut ap = ColoursApplier {
            read: b.pers_read.clone(),
            write: b.pers_write.clone(),
        };
        let op = user_op(
            COLOURS_AREA,
            "apps_light",
            Value::Bool(true),
            Value::Bool(false),
        );
        // Currently dark (false): the op says it expects light, so it conflicts.
        assert!(matches!(ap.apply(&op), Err(ApplyError::Conflict(_))));
        let ok = user_op(
            COLOURS_AREA,
            "apps_light",
            Value::Bool(false),
            Value::Bool(true),
        );
        ap.apply(&ok).unwrap();
        assert!(fakes().pers.theme_state().apps_light);
    }

    #[test]
    fn the_applier_rejects_bad_input() {
        let b = current_backend();
        let mut ap = ColoursApplier {
            read: b.pers_read.clone(),
            write: b.pers_write.clone(),
        };
        let t = |s: &str| Value::Text(s.into());
        for (key, before, after) in [
            ("nonsense", Value::Bool(true), Value::Bool(false)),
            ("apps_light", t("x"), Value::Bool(true)),
            ("accent", t("garbage"), t("")),
            ("wallpaper_fit", t("sideways"), t("fill")),
        ] {
            let o = user_op(COLOURS_AREA, key, before, after);
            assert!(matches!(ap.apply(&o), Err(ApplyError::Invalid(_))), "{key}");
        }
    }
}
