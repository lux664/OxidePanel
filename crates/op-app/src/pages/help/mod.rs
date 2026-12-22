//! The Help page: short answers to the questions people ask, grouped by
//! area, with technical detail behind a button and a link to the page each
//! one is about. The texts live in [`topics`].
//!
//! What it opens on is its anchor: a page's id shows that page's topics
//! (the "?" in a page header), a topic's id shows that topic with its
//! detail open (a search result), anything else shows everything (F1, the
//! sidebar).

mod topics;

pub use topics::{SHORTCUTS, TOPICS, Topic};

use super::scaffold;
use crate::page::{PageArgs, PageInfo};
use crate::registry;
use crate::shell::{self, action_keys};
use crate::state::GlobalState;
use gpui::{
    Action, AnyElement, AnyView, App, AppContext, Context, Div, Entity, Focusable, FontWeight,
    IntoElement, Render, ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Cancel, Card, Confirm, FocusNext, FocusPrev, SelectFirst, SelectLast, SelectNext,
    SelectPageDown, SelectPageUp, SelectPrev, Submit, TextInput, TextInputEvent, key_cap,
    section_header,
};
use op_ui::icons;
use std::collections::HashSet;

pub const ID: PageId = PageId::new("app.help");
const CAT: Category = Category::AppSettings;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Help",
    description: "Short answers about OxidePanel and its pages",
    category: CAT,
    icon: icons::HELP,
    entries: &[],
    build,
}];

/// The heading over the topics about OxidePanel as a whole.
const GENERAL: &str = "The basics";

/// Longest line of an answer, so it reads as text and not as a banner.
const ANSWER_MAX_WIDTH: gpui::Pixels = px(680.);

/// One search entry per topic, for the main search.
pub fn entries() -> impl Iterator<Item = SettingEntry> {
    TOPICS.iter().map(|t| {
        SettingEntry::new(
            t.id,
            t.question,
            t.answer,
            t.words,
            CAT,
            SettingTarget::anchor(ID, t.id),
        )
    })
}

/// Whether a search entry is a help answer, not a setting.
pub fn is_topic(entry: &str) -> bool {
    TOPICS.iter().any(|t| t.id == entry)
}

/// Whether a page has a topic, so its header shows the "?".
pub fn has_topics(page: PageId) -> bool {
    TOPICS.iter().any(|t| t.page == Some(page))
}

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| HelpPage::new(anchor, window, cx)).into()
}

/// What the page is narrowed to before any filter text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Page(PageId),
    Topic(&'static str),
}

impl Scope {
    fn of(anchor: Option<&'static str>) -> Scope {
        let Some(a) = anchor else {
            return Scope::All;
        };
        if TOPICS.iter().any(|t| t.id == a) {
            return Scope::Topic(a);
        }
        registry::pages()
            .find(|p| p.id.as_str() == a)
            .map_or(Scope::All, |p| Scope::Page(p.id))
    }

    fn holds(self, t: &Topic) -> bool {
        match self {
            Scope::All => true,
            Scope::Page(p) => t.page == Some(p),
            Scope::Topic(id) => t.id == id,
        }
    }
}

/// Whether every word of `query` (lowercase) is somewhere in the topic or
/// in its page's title.
fn matches(t: &Topic, query: &str) -> bool {
    let page = t.page.and_then(registry::page).map_or("", |p| p.title);
    let hay = [t.question, t.answer, t.detail.unwrap_or(""), page]
        .into_iter()
        .chain(t.words.iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    query.split_whitespace().all(|w| hay.contains(w))
}

pub struct HelpPage {
    scroll: ScrollHandle,
    filter: Entity<TextInput>,
    scope: Scope,
    /// Topics whose technical detail is open.
    open: HashSet<&'static str>,
    _subs: Vec<Subscription>,
}

impl HelpPage {
    fn new(anchor: Option<&'static str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Filter help")
                .label("Filter help")
                .max_len(120)
                .bare()
        });
        let subs = vec![
            cx.subscribe_in(&filter, window, |this: &mut Self, _, e, _, cx| {
                if matches!(e, TextInputEvent::Changed) {
                    // Filtering is over everything: a narrower view would
                    // hide the answer without saying so.
                    this.scope = Scope::All;
                    this.scroll.set_offset(gpui::Point::default());
                    cx.notify();
                }
            }),
            // The shortcut list names the global shortcut while it is on.
            cx.observe(&cx.global::<GlobalState>().0.clone(), |_, _, cx| {
                cx.notify()
            }),
        ];
        let scope = Scope::of(anchor);
        HelpPage {
            scroll: ScrollHandle::new(),
            filter,
            scope,
            open: match scope {
                Scope::Topic(id) => HashSet::from([id]),
                _ => HashSet::new(),
            },
            _subs: subs,
        }
    }

    /// The topics shown now, in table order.
    pub(crate) fn shown(&self, cx: &App) -> Vec<&'static Topic> {
        let query = self.filter.read(cx).text().trim().to_lowercase();
        TOPICS
            .iter()
            .filter(|t| self.scope.holds(t) && matches(t, &query))
            .collect()
    }

    fn row(&self, topic: &'static Topic, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let id = topic.id;
        let open = self.open.contains(id);
        let page = topic.page.filter(|p| *p != ID).and_then(registry::page);
        let has_buttons = topic.detail.is_some() || page.is_some();
        div()
            .debug_selector(|| id.into())
            .flex()
            .flex_col()
            .gap(t.spacing.xs)
            .px(t.spacing.l)
            .py(t.spacing.m)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(topic.question),
            )
            .child(
                div()
                    .max_w(ANSWER_MAX_WIDTH)
                    .text_color(t.colors.text_muted)
                    .child(topic.answer),
            )
            .when(id == SHORTCUTS, |el| el.child(shortcut_list(cx)))
            .when_some(topic.detail.filter(|_| open), |el, d| {
                el.child(
                    div()
                        .debug_selector(|| format!("{id}-detail"))
                        .max_w(ANSWER_MAX_WIDTH)
                        .mt(t.spacing.xs)
                        .pl(t.spacing.m)
                        .border_l_1()
                        .border_color(t.colors.divider)
                        .text_size(t.font.caption)
                        .text_color(t.colors.text_muted)
                        .child(d),
                )
            })
            .when(has_buttons, |el| {
                el.child(
                    // The buttons' labels start where the text above starts.
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(t.spacing.xs)
                        .ml(-t.spacing.m)
                        .when(topic.detail.is_some(), |el| {
                            let (verb, glyph) = if open {
                                ("Hide", icons::CHEVRON_UP)
                            } else {
                                ("Show", icons::CHEVRON_DOWN)
                            };
                            el.child(
                                Button::new(
                                    SharedString::from(format!("detail-{id}")),
                                    format!("{verb} technical detail"),
                                )
                                .aria_label(format!("{verb} technical detail: {}", topic.question))
                                .icon(glyph)
                                .subtle()
                                .small()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if !this.open.remove(id) {
                                            this.open.insert(id);
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .when_some(page, |el, p| {
                            el.child(
                                Button::new(
                                    SharedString::from(format!("open-{id}")),
                                    format!("Open {}", p.title),
                                )
                                .icon(icons::CHEVRON_RIGHT)
                                .subtle()
                                .small()
                                .on_click(move |_, window, cx| shell::open_page(p.id, window, cx)),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    /// What the page is narrowed to, and the way back to everything.
    fn scope_line(&self, cx: &mut Context<Self>) -> Option<Div> {
        let t = cx.theme().clone();
        let text = match self.scope {
            Scope::All => return None,
            Scope::Page(p) => format!("Showing help for {}.", registry::page(p)?.title),
            Scope::Topic(_) => "Showing one answer.".to_string(),
        };
        Some(
            div()
                .debug_selector(|| "help-scope".into())
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(div().text_color(t.colors.text_muted).child(text))
                .child(
                    Button::new("help-all", "Show all help")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.scope = Scope::All;
                            // This button goes away: keep the keyboard on
                            // the page.
                            window.focus(&this.filter.focus_handle(cx), cx);
                            cx.notify();
                        })),
                ),
        )
    }
}

impl Render for HelpPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let shown = self.shown(cx);
        let n = shown.len();
        let mut sections = vec![
            scaffold::header_with_actions(
                "Help",
                Some("Short answers first, technical detail when you want it."),
                Button::new("help-tour", "Show the welcome tour again")
                    .on_click(|_, window, cx| crate::tour::show(0, window, cx)),
                cx,
            )
            .into_any_element(),
            div()
                .flex()
                .flex_col()
                .gap(t.spacing.m)
                .child(scaffold::toolbar(
                    &self.filter,
                    format!("{n} answer{}", if n == 1 { "" } else { "s" }),
                    None,
                    cx,
                ))
                .children(self.scope_line(cx))
                .into_any_element(),
        ];
        // OxidePanel as a whole first, then the pages in sidebar order.
        for group in std::iter::once(None).chain(Category::ALL.into_iter().map(Some)) {
            let rows: Vec<_> = shown
                .iter()
                .filter(|x| x.page.and_then(registry::page).map(|p| p.category) == group)
                .map(|x| self.row(x, cx))
                .collect();
            if rows.is_empty() {
                continue;
            }
            sections.push(
                div()
                    .child(section_header(group.map_or(GENERAL, |c| c.label()), cx))
                    .child(Card::new().children(rows))
                    .into_any_element(),
            );
        }
        if n == 0 {
            sections.push(
                div()
                    .text_color(t.colors.text_muted)
                    .child("No answer matches. Try fewer or other words.")
                    .into_any_element(),
            );
        }
        scaffold::body("help-page", &self.scroll, sections, cx)
    }
}

/// The key bindings the list shows: actions and what they do. (A test
/// checks that every binding outside text fields is here.)
fn bound() -> [(&'static [&'static dyn Action], &'static str); 9] {
    [
        (&[&shell::FocusSearch], "Go to the search box"),
        (
            &[&SelectPrev, &SelectNext],
            "Move through search results and lists",
        ),
        (
            &[&SelectPageUp, &SelectPageDown],
            "Move by a page in results and lists",
        ),
        (
            &[&SelectFirst, &SelectLast],
            "Go to the first or last row of a list",
        ),
        (&[&Submit, &Confirm], "Open the selected result or row"),
        (
            &[&FocusNext, &FocusPrev],
            "Go to the next or previous control",
        ),
        (&[&shell::Back], "Clear the search, then go back"),
        (&[&Cancel], "Close a dialog or an open list"),
        (&[&shell::ShowHelp], "Open Help"),
    ]
}

/// The keys a person can press, each read from the key bindings themselves.
fn shortcuts(cx: &App) -> Vec<(Vec<String>, &'static str)> {
    let mut all: Vec<(Vec<String>, &'static str)> = bound()
        .into_iter()
        .map(|(actions, what)| {
            let mut keys: Vec<String> = Vec::new();
            for k in actions.iter().flat_map(|a| action_keys(*a, cx)) {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            (keys, what)
        })
        .collect();
    // Not a binding: every focused control handles these itself.
    all.push((
        vec!["Space".into(), "Enter".into()],
        "Use the focused control",
    ));
    let s = &cx.global::<GlobalState>().0.read(cx).settings;
    if s.keep_running && s.global_shortcut {
        all.push((
            vec![s.shortcut.clone()],
            "Open or hide OxidePanel from any program",
        ));
    }
    all
}

fn shortcut_list(cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .flex_col()
        .gap(t.spacing.s)
        .pt(t.spacing.s)
        .children(shortcuts(cx).into_iter().map(|(keys, what)| {
            div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(t.spacing.xs)
                        .w(px(190.))
                        .children(keys.into_iter().map(|k| key_cap(k, cx))),
                )
                .child(div().min_w_0().child(what))
        }))
}

#[cfg(test)]
mod tests;
