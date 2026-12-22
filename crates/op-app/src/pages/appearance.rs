//! The Appearance page: OxidePanel's own look. Every change applies
//! instantly, is saved, and lands in the undo journal (toast with Undo).
//!
//! This is the reference page for page workers: it shows the scaffold,
//! anchors, entity-backed controls (Select), stateless controls (Toggle,
//! Segmented, Slider), and how a change is applied and journalled.

use super::scaffold;
use crate::page::{PageArgs, PageInfo};
use crate::state::{AppState, GlobalState, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget, Value};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Segmented, Select, SelectEvent, SettingRow, Slider, Toast, Toggle, focus_ring,
    has_visible_focus, keyed_focus, section_header,
};
use op_ui::icons;
use op_ui::theme::{ColorMode, Density, color};

const ID: PageId = PageId::new("app.appearance");
const CAT: Category = Category::AppSettings;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Appearance",
    description: "Theme, colours, accent, density and font for OxidePanel",
    category: CAT,
    icon: icons::PERSONALIZE,
    entries: ENTRIES,
    build,
}];

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "app.appearance.theme",
        "OxidePanel theme",
        "Glass, Graphite, Console or a theme file",
        &["look", "style", "skin", "glass", "graphite", "console"],
        CAT,
        SettingTarget::anchor(ID, "theme"),
    ),
    SettingEntry::new(
        "app.appearance.mode",
        "OxidePanel light or dark mode",
        "Light, dark, or follow Windows",
        &["dark mode", "light mode", "night", "colour mode"],
        CAT,
        SettingTarget::anchor(ID, "mode"),
    ),
    SettingEntry::new(
        "app.appearance.accent",
        "OxidePanel accent colour",
        "Use the Windows accent or pick your own",
        &["accent", "color", "colour", "highlight"],
        CAT,
        SettingTarget::anchor(ID, "accent"),
    ),
    SettingEntry::new(
        "app.appearance.backdrop",
        "Translucent window",
        "Mica backdrop on or off",
        &["mica", "transparency", "backdrop", "blur"],
        CAT,
        SettingTarget::anchor(ID, "backdrop"),
    ),
    SettingEntry::new(
        "app.appearance.density",
        "Density",
        "Compact, standard or comfortable spacing",
        &["spacing", "compact", "dense", "padding"],
        CAT,
        SettingTarget::anchor(ID, "density"),
    ),
    SettingEntry::new(
        "app.appearance.font",
        "Font and text size",
        "The typeface and size OxidePanel uses",
        &["font", "typeface", "text size", "zoom"],
        CAT,
        SettingTarget::anchor(ID, "font"),
    ),
    SettingEntry::new(
        "app.appearance.theme-files",
        "Theme files",
        "Edit or add your own themes",
        &["custom theme", "toml", "theme folder"],
        CAT,
        SettingTarget::anchor(ID, "theme-files"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[
    ("theme", 1),
    ("mode", 1),
    ("accent", 1),
    ("backdrop", 2),
    ("density", 2),
    ("font", 2),
    ("theme-files", 3),
];

/// Fonts offered besides the theme's own. All ship with Windows 11.
const FONTS: &[&str] = &[
    "Segoe UI",
    "Segoe UI Variable Text",
    "Cascadia Mono",
    "Consolas",
    "Calibri",
    "Arial",
];

/// Accent presets (Windows' own palette).
const ACCENTS: &[(u32, &str)] = &[
    (0x0078D4, "Blue"),
    (0x0099BC, "Teal"),
    (0x107C10, "Green"),
    (0xCA5010, "Orange"),
    (0xE81123, "Red"),
    (0xC239B3, "Pink"),
    (0x8764B8, "Purple"),
    (0x767676, "Grey"),
];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| AppearancePage::new(anchor, window, cx)).into()
}

pub struct AppearancePage {
    state: Entity<AppState>,
    scroll: ScrollHandle,
    theme_select: Entity<Select>,
    font_select: Entity<Select>,
    /// Theme names in `theme_select` order.
    theme_names: Vec<SharedString>,
    _subs: Vec<Subscription>,
}

impl AppearancePage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let (theme_names, theme_ix) = theme_choices(state.read(cx));
        let theme_select = cx.new(|cx| Select::new("Theme", theme_names.clone(), theme_ix, cx));
        let font_select =
            cx.new(|cx| Select::new("Font", font_choices(), font_index(state.read(cx)), cx));

        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                // Reflect changes made elsewhere (undo, theme reload).
                let (names, ix) = theme_choices(state.read(cx));
                let font_ix = font_index(state.read(cx));
                if names != this.theme_names {
                    this.theme_names = names.clone();
                    this.theme_select
                        .update(cx, |s, cx| s.set_options(names, ix, cx));
                } else {
                    this.theme_select.update(cx, |s, cx| s.set_selected(ix, cx));
                }
                this.font_select
                    .update(cx, |s, cx| s.set_selected(font_ix, cx));
                cx.notify();
            }),
            cx.subscribe(&theme_select, |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                if let Some(name) = this.theme_names.get(*ix).cloned() {
                    set_theme(&name, cx);
                }
            }),
            cx.subscribe(&font_select, |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                let (value, label) = match ix.checked_sub(1).and_then(|i| FONTS.get(i)) {
                    Some(f) => (Value::Text((*f).into()), format!("Font set to {f}")),
                    None => (Value::Absent, "Font set to the theme's".to_string()),
                };
                this.state
                    .update(cx, |s, cx| s.change("font_family", value, label, cx));
            }),
        ];

        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        AppearancePage {
            state,
            scroll,
            theme_select,
            font_select,
            theme_names,
            _subs: subs,
        }
    }
}

fn theme_choices(s: &AppState) -> (Vec<SharedString>, usize) {
    let names: Vec<SharedString> = s
        .themes
        .all()
        .iter()
        .map(|(f, _)| SharedString::from(f.name.clone()))
        .collect();
    let ix = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(s.theme_name()))
        .unwrap_or(0);
    (names, ix)
}

fn font_choices() -> Vec<SharedString> {
    std::iter::once("Theme default")
        .chain(FONTS.iter().copied())
        .map(SharedString::from)
        .collect()
}

fn font_index(s: &AppState) -> usize {
    s.settings
        .font_family
        .as_deref()
        .and_then(|f| FONTS.iter().position(|x| x.eq_ignore_ascii_case(f)))
        .map_or(0, |i| i + 1)
}

/// Runs `f` on the app state from a control callback.
fn with_state(cx: &mut App, f: impl FnOnce(&mut AppState, &mut Context<AppState>)) {
    let state = cx.global::<GlobalState>().0.clone();
    state.update(cx, f);
}

/// Applies a theme by name (also from the welcome tour).
pub(crate) fn set_theme(name: &str, cx: &mut App) {
    with_state(cx, |s, cx| {
        s.change(
            "theme",
            Value::Text(name.into()),
            format!("Theme set to {name}"),
            cx,
        )
    });
}

/// The light, dark or system choice (also in the welcome tour).
pub(crate) fn mode_control(id: &'static str, cx: &App) -> Segmented {
    let s = cx.global::<GlobalState>().0.read(cx);
    let mode = s.run_mode.unwrap_or(s.settings.mode);
    let selected = ColorMode::ALL.iter().position(|m| *m == mode).unwrap_or(2);
    Segmented::new(
        id,
        "Colour mode",
        ColorMode::ALL.map(|m| m.label()),
        selected,
    )
    .on_select(|i, _, cx| {
        let m = ColorMode::ALL[i];
        let v = match m {
            ColorMode::Light => "light",
            ColorMode::Dark => "dark",
            ColorMode::System => "system",
        };
        with_state(cx, |s, cx| {
            s.change(
                "mode",
                Value::Text(v.into()),
                format!("Mode set to {}", m.label()),
                cx,
            )
        });
    })
}

impl Render for AppearancePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.state.read(cx);
        let settings = s.settings.clone();
        let settings_error = s.settings_error.clone();
        let theme_errors = s.theme_errors.clone();
        let themes_dir = s.data_dir.themes_dir();
        let has_system_accent = s.system.is_some();
        let t = cx.theme().clone();

        // --- Theme, mode, accent ---------------------------------------
        let mode = mode_control("mode", cx);

        let custom_accent = settings.accent != "system";
        let mut dots = Vec::with_capacity(ACCENTS.len());
        for &(hex, name) in ACCENTS {
            dots.push(swatch(hex, name, &settings.accent, window, cx));
        }
        // The Windows-accent button and the dots are the row's control, level
        // with its title like every other setting.
        let swatches = div()
            .debug_selector(|| "accent-swatches".into())
            .flex()
            .items_center()
            .gap(t.spacing.s)
            .child(
                Button::new("accent-system", "Windows accent")
                    .variant(if custom_accent {
                        op_ui::controls::ButtonVariant::Secondary
                    } else {
                        op_ui::controls::ButtonVariant::Primary
                    })
                    .disabled(!has_system_accent && !custom_accent)
                    .on_click(|_, _, cx| {
                        with_state(cx, |s, cx| {
                            s.change(
                                "accent",
                                Value::Text("system".into()),
                                "Accent set to the Windows accent",
                                cx,
                            )
                        })
                    }),
            )
            .children(dots);

        let theme_card = Card::new()
            .id("card-theme")
            .child(
                SettingRow::new("Theme")
                    .icon(icons::PALETTE)
                    .description(
                        "Glass follows Windows' look; Graphite and Console are dark and dense.",
                    )
                    .control(self.theme_select.clone()),
            )
            .child(
                SettingRow::new("Mode")
                    .indent()
                    .description(
                        "Light, dark, or follow Windows. Themes with one mode ignore this.",
                    )
                    .control(mode),
            )
            .child(
                div().debug_selector(|| "accent-row".into()).child(
                    SettingRow::new("Accent colour")
                        .indent()
                        .description("Used for selection, focus and primary buttons.")
                        .control(swatches),
                ),
            );

        // --- Window, density, font -------------------------------------
        let translucent = Toggle::new("translucent", settings.translucent, "Translucent window")
            .on_change(|on, _, cx| {
                let label = if on {
                    "Translucent window on"
                } else {
                    "Translucent window off"
                };
                with_state(cx, |s, cx| {
                    s.change("translucent", Value::Bool(on), label, cx)
                });
            });
        let density_ix = settings.density.map_or(0, |d| {
            Density::ALL.iter().position(|x| *x == d).unwrap_or(0) + 1
        });
        let density = Segmented::new(
            "density",
            "Density",
            std::iter::once("Theme default").chain(Density::ALL.iter().map(|d| d.label())),
            density_ix,
        )
        .on_select(|i, _, cx| {
            let (v, label) = match i.checked_sub(1).map(|i| Density::ALL[i]) {
                Some(d) => (
                    Value::Text(d.label().to_lowercase()),
                    format!("Density set to {}", d.label()),
                ),
                None => (Value::Absent, "Density set to the theme's".to_string()),
            };
            with_state(cx, |s, cx| s.change("density", v, label, cx));
        });
        let size = settings.font_size.unwrap_or(f32::from(t.font.body)).round();
        let font_size = div()
            .flex()
            .items_center()
            .gap(t.spacing.s)
            // The value stands before the slider, as on every page.
            .child(
                div()
                    .w(px(28.))
                    .text_color(t.colors.text_muted)
                    .child(format!("{size}")),
            )
            .child(
                Slider::new("font-size", "Text size", size, 11., 18.)
                    .step(1.)
                    .on_change(|v, _, cx| {
                        let n = v.round() as i64;
                        with_state(cx, |s, cx| {
                            s.change(
                                "font_size",
                                Value::Int(n),
                                format!("Text size set to {n}"),
                                cx,
                            )
                        });
                    }),
            )
            .child(
                Button::new("font-size-default", "Default")
                    .subtle()
                    .disabled(settings.font_size.is_none())
                    .on_click(|_, _, cx| {
                        with_state(cx, |s, cx| {
                            s.change(
                                "font_size",
                                Value::Absent,
                                "Text size set to the theme's",
                                cx,
                            )
                        })
                    }),
            );
        let window_card = Card::new()
            .id("card-window")
            .child(
                SettingRow::new("Translucent window")
                    .indent()
                    .description("Mica backdrop. Off is opaque and slightly lighter on the GPU.")
                    .control(translucent),
            )
            .child(
                SettingRow::new("Density")
                    .indent()
                    .description("Spacing and control size.")
                    .control(density),
            )
            .child(
                SettingRow::new("Font")
                    .icon(icons::FONT)
                    .control(self.font_select.clone()),
            )
            .child(SettingRow::new("Text size").indent().control(font_size));

        // --- Theme files -----------------------------------------------
        let dir_for_open = themes_dir.clone();
        let files_card = Card::new()
            .id("card-files")
            .child(
                SettingRow::new("Theme folder")
                    .icon(icons::FOLDER)
                    .description(SharedString::from(themes_dir.display().to_string()))
                    .control(
                        div()
                            .flex()
                            .gap(t.spacing.s)
                            .child(
                                Button::new("themes-open", "Open folder")
                                    .icon(icons::FOLDER)
                                    .on_click(move |_, _, cx| {
                                        let dir = dir_for_open.clone();
                                        let task = cx.background_executor().spawn(async move {
                                            std::fs::create_dir_all(&dir).map(|_| dir)
                                        });
                                        cx.spawn(async move |cx| match task.await {
                                            Ok(dir) => cx.update(|cx| cx.open_with_system(&dir)),
                                            Err(e) => cx.update(|cx| {
                                                toast(
                                                    Toast::new(format!("Could not open: {e}")),
                                                    cx,
                                                )
                                            }),
                                        })
                                        .detach();
                                    }),
                            )
                            .child(
                                Button::new("themes-reload", "Reload")
                                    .icon(icons::REFRESH)
                                    .on_click(|_, _, cx| {
                                        with_state(cx, |s, cx| s.reload_themes(cx))
                                    }),
                            ),
                    ),
            )
            .children(theme_errors.into_iter().map(|(path, err)| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                SettingRow::new(SharedString::from(name.clone()))
                    .id(SharedString::from(format!("theme-error-{name}")))
                    .icon(icons::WARNING)
                    .description(SharedString::from(err))
            }));

        // (Background mode, the tray icon, the global shortcut and the
        // Control Panel redirect have their own page: `behaviour.rs`.)

        let mut header = scaffold::header(
            "Appearance",
            Some("How OxidePanel looks. Changes apply at once."),
            cx,
        );
        if let Some(err) = settings_error {
            header = header
                .pb_0()
                .child(div().text_color(t.colors.warning).child(format!(
                    "Settings could not be read, defaults are in use: {err}"
                )));
        }

        scaffold::body(
            "appearance-page",
            &self.scroll,
            vec![
                header.into_any_element(),
                div()
                    .child(section_header("Theme", cx))
                    .child(theme_card)
                    .into_any_element(),
                div()
                    .child(section_header("Window and text", cx))
                    .child(window_card)
                    .into_any_element(),
                div()
                    .child(section_header("Theme files", cx))
                    .child(files_card)
                    .into_any_element(),
            ],
            cx,
        )
    }
}

/// One accent swatch: a focusable colour dot.
fn swatch(
    hex: u32,
    name: &'static str,
    current: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let id = SharedString::from(format!("accent-{hex:06x}"));
    let focus = keyed_focus(id.clone(), window, cx);
    let ring = has_visible_focus(&focus, window);
    let value = format!("#{hex:06x}");
    let selected = current.eq_ignore_ascii_case(&value);
    let t = cx.theme().clone();
    div()
        .id(id)
        .track_focus(&focus)
        .role(gpui::Role::RadioButton)
        .aria_label(SharedString::from(format!("{name} accent")))
        .aria_selected(selected)
        .relative()
        .size(px(28.))
        // The shape of the swatches on the colours page.
        .rounded(t.radius.medium)
        .bg(color::hex(hex))
        .border_2()
        .border_color(if selected {
            t.colors.text
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .tooltip(op_ui::controls::Tooltip::text(name))
        .on_click(move |_, _, cx| {
            let v = value.clone();
            with_state(cx, |s, cx| {
                s.change(
                    "accent",
                    Value::Text(v),
                    format!("Accent set to {name}"),
                    cx,
                )
            });
        })
        .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
}

#[cfg(test)]
mod tests {
    /// The Control Panel redirect has no row here any more: searching for
    /// it lands on the Behaviour page's section.
    #[test]
    fn a_search_for_replacing_control_panel_lands_on_the_behaviour_page() {
        let index = op_core::SearchIndex::new(crate::registry::entries());
        for query in ["replace control panel", "redirect", "control.exe"] {
            let hits = index.search(query, 8);
            assert_eq!(
                hits.first().map(|h| h.entry.id),
                Some("app.background.control-panel"),
                "`{query}`"
            );
            assert!(
                hits.iter()
                    .all(|h| !h.entry.id.starts_with("app.appearance"))
            );
        }
    }

    use super::ID;
    use crate::shell::{Shell, Start};

    #[test]
    fn accent_swatches_sit_in_the_setting_row() {
        let (mut cx, _launcher) = crate::test_support::setup("appearance-accent", None, None);
        let (_shell, cx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(ID),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(900.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("accent-row").expect("accent row painted");
        let dots = cx
            .debug_bounds("accent-swatches")
            .expect("swatches painted");
        // Inside the row, on its right, vertically centred: one row, not a
        // second block under it.
        assert!(
            dots.top() >= row.top() && dots.bottom() <= row.bottom(),
            "{dots:?} in {row:?}"
        );
        assert!(
            dots.left() > row.center().x,
            "control on the right: {dots:?}"
        );
        let mid = (dots.center().y - row.center().y).abs();
        assert!(mid < gpui::px(1.5), "centred, off by {mid:?}");
    }
}
