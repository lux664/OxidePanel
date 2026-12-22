//! The Controls gallery: every in-house control in every state, on fake
//! data. Page workers use it to see what exists and how it behaves; the
//! visual check uses it to review all themes at once.

use super::scaffold;
use crate::page::{PageArgs, PageInfo};
use crate::shell::{close_dialog, show_dialog};
use crate::state::toast;
use gpui::{
    AnyView, App, AppContext, Context, Entity, FocusHandle, IntoElement, Render, ScrollHandle,
    Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, ButtonVariant, Card, Cell, Checkbox, Column, Confirm, Dialog, DialogAction, LinkRow,
    ListState, NavItem, Scrollbar, SearchBox, Segmented, Select, SelectFirst, SelectLast,
    SelectNext, SelectPageDown, SelectPageUp, SelectPrev, SettingRow, Slider, Table, TextInput,
    Toast, Toggle, focus_ring, has_visible_focus, list_row, section_header, virtual_list,
};
use op_ui::icons;

const ID: PageId = PageId::new("app.gallery");
const CAT: Category = Category::AppSettings;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Controls gallery",
    description: "Every OxidePanel control, for development and review",
    category: CAT,
    icon: icons::GRID,
    entries: ENTRIES,
    build,
}];

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "app.gallery.table",
        "Table demo",
        "A sortable table of 5,000 fake rows",
        &["grid", "columns"],
        CAT,
        SettingTarget::anchor(ID, "table"),
    ),
    SettingEntry::new(
        "app.gallery.dialogs",
        "Dialog and toast demo",
        "Confirmation dialogs and toasts with Undo",
        &["modal", "notification"],
        CAT,
        SettingTarget::anchor(ID, "dialogs"),
    ),
];

// (Section indices: "Rows" sits between "Buttons" and "Inputs".)
const ANCHORS: &[(&str, usize)] = &[("table", 7), ("dialogs", 8)];

const LIST_LEN: usize = 1_000;
/// Long enough that an open Select scrolls.
const LONG_SELECT_LEN: usize = 40;
const TABLE_LEN: usize = 5_000;

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| Gallery::new(anchor, window, cx)).into()
}

pub struct Gallery {
    scroll: ScrollHandle,
    toggle_on: bool,
    check_on: bool,
    segment: usize,
    slider: f32,
    /// The last value the slider committed, and how many commits so far:
    /// shows that a drag or held key commits once.
    slider_commit: Option<(f32, usize)>,
    nav: usize,
    select: Entity<Select>,
    long_select: Entity<Select>,
    input: Entity<TextInput>,
    search: Entity<TextInput>,
    list: ListState,
    list_focus: FocusHandle,
    table: Entity<Table>,
}

impl Gallery {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let select = cx.new(|cx| {
            Select::new(
                "Fruit",
                ["Apple", "Banana", "Cherry", "Damson", "Elderberry"],
                0,
                cx,
            )
        });
        let long_select = cx.new(|cx| {
            Select::new(
                "Long list",
                (1..=LONG_SELECT_LEN).map(|i| format!("Option {i}")),
                24,
                cx,
            )
        });
        let input = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Type here")
                .label("Sample text")
                .max_len(200)
        });
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search the gallery")
                .label("Search")
                .bare()
        });
        let table = cx.new(|cx| {
            Table::new(
                "Fake apps",
                vec![
                    Column::fill("Name"),
                    Column::fixed("Publisher", px(180.)),
                    Column::fixed("Size", px(100.)),
                    Column::fixed("Installed", px(120.)),
                ],
                cx,
            )
        });
        // Build the rows off the UI thread: the pattern every page uses for
        // data that takes more than a moment.
        let rows = cx
            .background_executor()
            .spawn(async { fake_rows(TABLE_LEN) });
        let weak_table = table.downgrade();
        cx.spawn(async move |_, cx| {
            let rows = rows.await;
            weak_table.update(cx, |t, cx| t.set_rows(rows, cx)).ok();
        })
        .detach();

        let mut list = ListState::new();
        list.set_len(LIST_LEN, false);
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        Gallery {
            scroll,
            toggle_on: true,
            check_on: false,
            segment: 1,
            slider: 40.,
            slider_commit: None,
            nav: 0,
            select,
            long_select,
            input,
            search,
            list,
            list_focus: cx.focus_handle().tab_stop(true),
            table,
        }
    }

    fn list_moved(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }
}

/// Deterministic fake rows (no randomness, no system data).
fn fake_rows(n: usize) -> Vec<Vec<Cell>> {
    const PUBLISHERS: &[&str] = &[
        "Contoso",
        "Fabrikam",
        "Northwind",
        "Adventure Works",
        "Tailspin",
        "Litware",
    ];
    const WORDS: &[&str] = &[
        "Studio", "Player", "Sync", "Notes", "Viewer", "Toolkit", "Runtime", "Manager",
    ];
    (0..n)
        .map(|i| {
            let size_mb = ((i * 7919) % 4096) as f64 + ((i * 31) % 10) as f64 / 10.0;
            let day = 1 + (i * 13) % 28;
            let month = 1 + (i * 5) % 12;
            vec![
                Cell::text(format!(
                    "{} {} {}",
                    PUBLISHERS[i % PUBLISHERS.len()],
                    WORDS[(i / 6) % WORDS.len()],
                    i
                )),
                Cell::text(PUBLISHERS[(i * 3) % PUBLISHERS.len()]),
                Cell::number(size_mb, format!("{size_mb:.1} MB")),
                Cell::text(format!("2026-{month:02}-{day:02}")),
            ]
        })
        .collect()
}

fn row(label: &'static str, el: impl IntoElement) -> SettingRow {
    SettingRow::new(label).control(el)
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        // Buttons.
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(t.spacing.s)
            .child(Button::new("b-primary", "Primary").primary())
            .child(Button::new("b-secondary", "Secondary"))
            .child(Button::new("b-subtle", "Subtle").subtle())
            .child(Button::new("b-danger", "Delete").danger())
            .child(Button::new("b-icon", "With icon").icon(icons::SETTINGS))
            // An icon-only button shows its name as a tooltip by itself.
            .child(Button::icon_only("b-icon-only", icons::INFO, "Information"))
            .child(Button::new("b-disabled", "Disabled").disabled(true))
            .child(
                Button::new("b-disabled-primary", "Disabled primary")
                    .primary()
                    .disabled(true),
            )
            // Row actions: small, and the destructive one among them with
            // a danger label.
            .child(Button::new("b-small", "Edit").small())
            .child(
                Button::new("b-small-icon", "Copy all")
                    .small()
                    .icon(icons::COPY),
            )
            .child(
                Button::new("b-small-danger", "Delete")
                    .small()
                    .danger_text(),
            );

        // Rows: an icon row, a row that keeps the icon column free, value
        // rows (the second in the monospace font, the third too long for
        // the row), and the link row as the card's footer.
        let rows_card = Card::new()
            .id("g-rows")
            .child(
                SettingRow::new("Row with an icon")
                    .icon(icons::GLOBE)
                    .description("Titles in this card start at one position."),
            )
            .child(
                SettingRow::new("Row without one")
                    .indent()
                    .description("It keeps the icon column free."),
            )
            .child(SettingRow::new("Status").indent().value("Up to date"))
            .child(
                SettingRow::new("Address")
                    .indent()
                    .value("192.0.2.10")
                    .mono()
                    .control(Button::icon_only("g-copy", icons::COPY, "Copy address").subtle()),
            )
            .child(SettingRow::new("A long value").indent().value(
                "An invented value that is far too long for one row and is cut \
                         with an ellipsis, with the whole text in a tooltip",
            ))
            .footer(LinkRow::new("g-link", "Open the matching page in Windows"));

        // Toggles and checkboxes.
        let w = this.clone();
        let toggle =
            Toggle::new("g-toggle", self.toggle_on, "Sample toggle").on_change(move |on, _, cx| {
                w.update(cx, |g, cx| {
                    g.toggle_on = on;
                    cx.notify();
                })
                .ok();
            });
        let w = this.clone();
        let check = Checkbox::new("g-check", self.check_on, "Sample checkbox").on_change(
            move |on, _, cx| {
                w.update(cx, |g, cx| {
                    g.check_on = on;
                    cx.notify();
                })
                .ok();
            },
        );
        let w = this.clone();
        let segmented = Segmented::new(
            "g-seg",
            "Sample choice",
            ["Small", "Medium", "Large"],
            self.segment,
        )
        .on_select(move |i, _, cx| {
            w.update(cx, |g, cx| {
                g.segment = i;
                cx.notify();
            })
            .ok();
        });
        let w = this.clone();
        let slider = Slider::new("g-slider", "Sample slider", self.slider, 0., 100.)
            .step(5.)
            .on_change(move |v, _, cx| {
                w.update(cx, |g, cx| {
                    g.slider = v;
                    cx.notify();
                })
                .ok();
            })
            .on_commit({
                let w = this.clone();
                move |v, _, cx| {
                    w.update(cx, |g, cx| {
                        let n = g.slider_commit.map_or(0, |(_, n)| n);
                        g.slider_commit = Some((v, n + 1));
                        cx.notify();
                    })
                    .ok();
                }
            });
        let slider_commit = match self.slider_commit {
            Some((v, 1)) => format!("Committed {v:.0} (once)"),
            Some((v, n)) => format!("Committed {v:.0} ({n} times)"),
            None => "Not committed yet".to_string(),
        };

        let inputs_card = Card::new()
            .id("g-inputs")
            .child(row("Toggle", toggle))
            .child(row(
                "Toggle (disabled)",
                Toggle::new("g-toggle-d", false, "Disabled toggle").disabled(true),
            ))
            .child(row("Checkbox", check))
            .child(row(
                "Checkbox (disabled)",
                Checkbox::new("g-check-d", true, "Disabled checkbox").disabled(true),
            ))
            .child(row("Segmented", segmented))
            .child(row(
                "Slider",
                div()
                    .flex()
                    .items_center()
                    .gap(t.spacing.s)
                    .child(slider)
                    .child(div().w(px(32.)).child(format!("{:.0}", self.slider)))
                    .child(div().text_color(t.colors.text_muted).child(slider_commit)),
            ))
            .child(row("Select", self.select.clone()))
            .child(row(
                "Select (40 options, scrolls)",
                self.long_select.clone(),
            ))
            .child(row(
                "Text input",
                div().w(px(260.)).child(self.input.clone()),
            ))
            .child(
                SettingRow::new("Setting row with everything")
                    .icon(icons::SETTINGS)
                    .description("An icon, a title, a description and a control.")
                    .control(Button::new("g-row-btn", "Action")),
            );

        // Navigation items.
        let nav = div()
            .flex()
            .flex_col()
            .w(px(240.))
            .gap(t.spacing.xs)
            .children(
                ["Network", "Apps and startup", "Power and system"]
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| {
                        let w = this.clone();
                        NavItem::new(("g-nav", i), label)
                            .icon(icons::CHEVRON_RIGHT)
                            .selected(self.nav == i)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |g, cx| {
                                    g.nav = i;
                                    cx.notify();
                                })
                                .ok();
                            })
                    }),
            );

        // Virtual list.
        let selected = self.list.selected();
        let list_ring = has_visible_focus(&self.list_focus, window);
        let list = div()
            .id("g-list")
            .key_context("List")
            .track_focus(&self.list_focus)
            .role(gpui::Role::List)
            .aria_label("Sample list")
            .relative()
            .h(px(280.))
            .p(t.spacing.xs)
            .rounded(t.radius.large)
            .bg(t.colors.surface)
            .border_1()
            .border_color(t.colors.border)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.list.select_next();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.list.select_prev();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
                this.list.select_first();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                this.list.select_last();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                this.list.page_up();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                this.list.page_down();
                this.list_moved(cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if let Some(i) = this.list.selected() {
                    toast(Toast::new(format!("Opened row {}", i + 1)), cx);
                }
            }))
            .child(
                virtual_list(
                    "g-list-rows",
                    &self.list,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|i| {
                                list_row(("g-row", i), selected == Some(i), cx)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.list_focus, cx);
                                        this.list.select(Some(i));
                                        cx.notify();
                                    }))
                                    .child(format!("Row {} of {LIST_LEN}", i + 1))
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full(),
            )
            .child(Scrollbar::uniform("g-list-bar", self.list.scroll_handle()))
            .when(list_ring, |el| el.child(focus_ring(t.radius.large, cx)));

        // Dialogs and toasts.
        let dialogs = div()
            .flex()
            .flex_wrap()
            .gap(t.spacing.s)
            .child(
                Button::new("g-dialog", "Open dialog").on_click(|_, window, cx| {
                    show_dialog(
                        |focus, _, _| {
                            Dialog::new(focus, "A dialog", |_, window, cx| close_dialog(window, cx))
                                .body("Dialogs trap the eye, not the keyboard: Esc closes them.")
                                .action(DialogAction::new(
                                    "g-dialog-ok",
                                    "OK",
                                    ButtonVariant::Primary,
                                    |_, window, cx| close_dialog(window, cx),
                                ))
                        },
                        window,
                        cx,
                    )
                }),
            )
            .child(
                Button::new("g-confirm", "Irreversible action…")
                    .danger()
                    .on_click(|_, window, cx| {
                        show_dialog(
                            |focus, _, _| {
                                Dialog::confirm(
                                    focus,
                                    "Delete the sample item?",
                                    "The sample item will be removed for good.",
                                    "Delete",
                                    |_, window, cx| {
                                        close_dialog(window, cx);
                                        toast(
                                            Toast::new(
                                                "Sample item deleted (nothing was really deleted)",
                                            ),
                                            cx,
                                        );
                                    },
                                    |_, window, cx| close_dialog(window, cx),
                                )
                            },
                            window,
                            cx,
                        )
                    }),
            )
            .child(
                Button::new("g-toast", "Show toast")
                    .on_click(|_, _, cx| toast(Toast::new("A plain toast"), cx)),
            )
            .child(
                Button::new("g-toast-undo", "Toast with Undo").on_click(|_, _, cx| {
                    toast(
                        Toast::new("Sample change applied")
                            .with_undo(|_, cx| toast(Toast::new("Sample change undone"), cx)),
                        cx,
                    )
                }),
            );

        let sections = vec![
            scaffold::header(
                "Controls gallery",
                Some("Every control on fake data. Nothing here changes Windows."),
                cx,
            )
            .into_any_element(),
            div()
                .child(section_header("Buttons", cx))
                .child(Card::new().padded().child(buttons))
                .into_any_element(),
            div()
                .child(section_header("Rows", cx))
                .child(rows_card)
                .into_any_element(),
            div()
                .child(section_header("Inputs", cx))
                .child(inputs_card)
                .into_any_element(),
            div()
                .child(section_header("Search box", cx))
                .child(div().w(px(420.)).child(SearchBox::new(&self.search)))
                .into_any_element(),
            div()
                .child(section_header("Navigation", cx))
                .child(nav)
                .into_any_element(),
            div()
                .child(section_header("Virtual list (1,000 rows)", cx))
                .child(list)
                .into_any_element(),
            div()
                .child(section_header("Sortable table (5,000 rows)", cx))
                .child(div().h(px(360.)).child(self.table.clone()))
                .into_any_element(),
            div()
                .child(section_header("Dialogs and toasts", cx))
                .child(Card::new().padded().child(dialogs))
                .into_any_element(),
        ];
        scaffold::body("gallery-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext, Context, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, Render, TestAppContext, Window, div, point, prelude::*, px,
    };
    use op_ui::controls::{SELECT_MENU_MAX_HEIGHT, Select, Slider};

    /// A slider that records every change and commit.
    struct Probe {
        value: f32,
        changes: Vec<f32>,
        commits: Vec<f32>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (a, b) = (cx.entity().downgrade(), cx.entity().downgrade());
            div().p(px(20.)).child(
                Slider::new("probe", "Probe", self.value, 0., 100.)
                    .on_change(move |v, _, cx| {
                        a.update(cx, |p, cx| {
                            p.value = v;
                            p.changes.push(v);
                            cx.notify();
                        })
                        .ok();
                    })
                    .on_commit(move |v, _, cx| {
                        b.update(cx, |p, _| p.commits.push(v)).ok();
                    }),
            )
        }
    }

    fn probe(cx: &mut TestAppContext) -> (gpui::Entity<Probe>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            op_ui::controls::bind_keys(cx);
            op_ui::theme::set_theme(op_ui::theme::Theme::glass(false), cx);
        });
        let (view, cx) = cx.add_window_view(|_, _| Probe {
            value: 50.,
            changes: Vec::new(),
            commits: Vec::new(),
        });
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    fn keys_change_live_and_commit_once_on_release(cx: &mut TestAppContext) {
        let (view, cx) = probe(cx);
        // Focus the slider (the only tab stop), then hold Right for three
        // repeats.
        cx.update(|w, cx| w.focus_next(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("right right right");
        view.read_with(cx, |p, _| {
            assert_eq!(p.changes, vec![51., 52., 53.]);
            assert!(p.commits.is_empty(), "no commit while the key is down");
        });
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("right").unwrap(),
        });
        view.read_with(cx, |p, _| assert_eq!(p.commits, vec![53.]));
        // Releasing a key that does not adjust commits nothing more.
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("a").unwrap(),
        });
        view.read_with(cx, |p, _| assert_eq!(p.commits.len(), 1));
    }

    /// Hosts one long Select.
    struct SelectHost(gpui::Entity<Select>);

    impl Render for SelectHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().p(px(20.)).child(self.0.clone())
        }
    }

    #[gpui::test]
    fn a_long_select_scrolls_and_keeps_the_highlight_in_view(cx: &mut TestAppContext) {
        cx.update(|cx| {
            op_ui::controls::bind_keys(cx);
            op_ui::theme::set_theme(op_ui::theme::Theme::glass(false), cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| {
            SelectHost(
                cx.new(|cx| Select::new("Long", (1..=40).map(|i| format!("Option {i}")), 0, cx)),
            )
        });
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(px(800.), px(700.)));
        let select = host.read_with(cx, |h, _| h.0.clone());
        cx.update(|w, cx| w.focus_next(cx));
        select.update(cx, |s, cx| s.open_menu(cx));
        cx.run_until_parked();

        let in_view = |cx: &mut gpui::VisualTestContext, i: usize| {
            let menu = cx.debug_bounds("select-menu").expect("menu painted");
            select.read_with(cx, |s, _| {
                let off = s.menu_scroll().offset().y;
                let b = s.menu_scroll().bounds_for_item(i).expect("option laid out");
                b.top() + off >= menu.top() - px(0.5) && b.bottom() + off <= menu.bottom() + px(0.5)
            })
        };
        let menu = cx.debug_bounds("select-menu").expect("menu painted");
        assert!(
            menu.size.height <= SELECT_MENU_MAX_HEIGHT + px(0.5),
            "menu capped: {:?}",
            menu.size
        );
        assert!(in_view(cx, 0));
        assert!(!in_view(cx, 39), "a 40-row list must not fit");

        // Arrow down past the bottom edge: the list follows.
        for _ in 0..30 {
            cx.simulate_keystrokes("down");
        }
        select.read_with(cx, |s, _| assert_eq!(s.highlighted(), 30));
        assert!(in_view(cx, 30), "highlight scrolled into view");
        assert!(!in_view(cx, 0));

        // End jumps to the last option and shows it; Home comes back.
        cx.simulate_keystrokes("end");
        assert!(in_view(cx, 39));
        cx.simulate_keystrokes("home");
        assert!(in_view(cx, 0));
    }

    #[gpui::test]
    fn a_small_window_caps_the_menu(cx: &mut TestAppContext) {
        cx.update(|cx| {
            op_ui::controls::bind_keys(cx);
            op_ui::theme::set_theme(op_ui::theme::Theme::glass(false), cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| {
            SelectHost(
                cx.new(|cx| Select::new("Long", (1..=40).map(|i| format!("Option {i}")), 0, cx)),
            )
        });
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(px(400.), px(240.)));
        let select = host.read_with(cx, |h, _| h.0.clone());
        // An open list closes when unfocused, so focus it first.
        cx.update(|w, cx| w.focus_next(cx));
        select.update(cx, |s, cx| s.open_menu(cx));
        cx.run_until_parked();
        let menu = cx.debug_bounds("select-menu").expect("menu painted");
        assert!(menu.size.height <= px(240. - 16. + 0.5), "{:?}", menu.size);
    }

    /// A page body of 40 tall sections, with its overlay scrollbar.
    struct PageHost(gpui::ScrollHandle);

    impl Render for PageHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let sections = (0..40)
                .map(|i| {
                    div()
                        .h(px(100.))
                        .child(format!("Section {i}"))
                        .into_any_element()
                })
                .collect();
            crate::pages::scaffold::body("probe-page", &self.0, sections, cx)
        }
    }

    #[gpui::test]
    fn the_page_scrollbar_drags_and_pages(cx: &mut TestAppContext) {
        use op_ui::controls::scrollbar_geometry;
        cx.update(|cx| op_ui::theme::set_theme(op_ui::theme::Theme::glass(false), cx));
        let scroll = gpui::ScrollHandle::new();
        let s = scroll.clone();
        let (_host, cx) = cx.add_window_view(move |_, _| PageHost(s));
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(px(800.), px(400.)));
        cx.run_until_parked();
        let viewport = scroll.bounds();
        assert!(scroll.max_offset().y > px(1000.), "content must overflow");
        let (track, thumb) = scrollbar_geometry(viewport, px(0.), scroll.max_offset().y)
            .expect("a long page has a bar");
        let x = track.center().x;
        let none = Modifiers::default();

        // Hovering the page shows the bar; dragging the thumb scrolls in
        // proportion.
        cx.simulate_mouse_move(point(x, thumb.top() + px(5.)), None, none);
        cx.simulate_mouse_down(point(x, thumb.top() + px(5.)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(x, thumb.top() + px(55.)), MouseButton::Left, none);
        cx.simulate_mouse_up(point(x, thumb.top() + px(55.)), MouseButton::Left, none);
        let travel = track.size.height - thumb.size.height;
        let want = -(px(50.) * (scroll.max_offset().y / travel));
        let got = scroll.offset().y;
        assert!(
            (got - want).abs() < px(1.),
            "dragged to {got:?}, want {want:?}"
        );

        // A click on the track below the thumb moves about a page.
        let before = scroll.offset().y;
        cx.simulate_click(point(x, track.bottom() - px(4.)), none);
        let moved = before - scroll.offset().y;
        assert!(
            (moved - viewport.size.height * 0.9).abs() < px(1.),
            "paged by {moved:?}"
        );
    }

    #[gpui::test]
    fn a_drag_changes_live_and_commits_once_on_release(cx: &mut TestAppContext) {
        let (view, cx) = probe(cx);
        let track = cx.debug_bounds("slider-track").expect("track painted");
        let y = track.center().y;
        let at = |f: f32| point(track.left() + track.size.width * f, y);
        cx.simulate_event(MouseDownEvent {
            position: at(0.25),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        for f in [0.3, 0.4, 0.6] {
            cx.simulate_event(MouseMoveEvent {
                position: at(f),
                modifiers: Modifiers::default(),
                pressed_button: Some(MouseButton::Left),
            });
        }
        view.read_with(cx, |p, _| {
            assert_eq!(p.changes.len(), 4, "{:?}", p.changes);
            assert!(p.commits.is_empty(), "no commit mid-drag");
        });
        cx.simulate_event(MouseUpEvent {
            position: at(0.6),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        view.read_with(cx, |p, _| {
            assert_eq!(p.commits, vec![60.]);
            assert_eq!(p.value, 60.);
        });
        // A stray move without the button commits and changes nothing.
        cx.simulate_event(MouseMoveEvent {
            position: at(0.9),
            modifiers: Modifiers::default(),
            pressed_button: None,
        });
        view.read_with(cx, |p, _| {
            assert_eq!(p.commits.len(), 1);
            assert_eq!(p.changes.len(), 4);
        });
    }
}
