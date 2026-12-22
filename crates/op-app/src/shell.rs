//! The window shell: search box, category sidebar, page area, toasts and
//! the dialog host.
//!
//! Keyboard model:
//! - Typing anywhere (outside a text field) goes to the search box.
//! - Up/Down/PageUp/PageDown move through results while the search box has
//!   focus; Enter opens the selected result.
//! - Esc clears the search, then goes back; Alt+Left goes back.
//! - Ctrl+F (or Ctrl+E) focuses the search box. Tab/Shift+Tab move focus.
//! - F1 opens Help.
//! - While a dialog is open, none of these leaves it.

use crate::page::PageArgs;
use crate::pages::help;
use crate::registry;
use crate::state::{AppState, GlobalState, Services, toast};
use gpui::{
    AnyElement, AnyView, App, AppContext, ClickEvent, Context, Entity, FocusHandle, Focusable,
    FontWeight, Global, HighlightStyle, InputPreference, IntoElement, KeyBinding, KeystrokeEvent,
    Render, ScrollHandle, SharedString, StyledText, Subscription, WeakEntity, Window,
    WindowAppearance, actions, div, prelude::*, px,
};
use op_core::{
    Category, PRODUCT_NAME, PageId, SearchHit, SearchIndex, SettingEntry, SettingTarget,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Badge, Button, Card, Chip, Dialog, FocusNext, FocusPrev, ListState, NavItem, Scrollbar,
    SearchBox, SelectNext, SelectPageDown, SelectPageUp, SelectPrev, SettingRow, TextInput,
    TextInputEvent, Toast, focus_ring, has_visible_focus, icon, key_cap, keyed_focus, list_row,
    list_row_rule, section_header, virtual_list,
};
use op_ui::icons;
use op_ui::theme::ActiveTheme;
use op_win::launcher::External;
use std::rc::Rc;

actions!(shell, [Back, FocusSearch, ShowHelp]);

/// How many search results to show.
const MAX_RESULTS: usize = 60;

/// Width of the right-hand "where it opens" column in search results.
const RESULT_KIND_WIDTH: gpui::Pixels = px(240.);
/// The height of a search result's row: a title and a description.
const RESULT_ROW_HEIGHT: gpui::Pixels = px(56.);
/// The search results' card is as wide as a page's content column.
const RESULTS_MAX_WIDTH: gpui::Pixels = px(1000.);

/// Width of the sidebar.
const SIDEBAR_WIDTH: gpui::Pixels = px(272.);

/// The home page may grow wider than a settings page: its tiles are a grid.
const HOME_MAX_WIDTH: gpui::Pixels = px(1280.);

/// Installs the shell's key bindings (after `op_ui::controls::bind_keys`).
pub fn bind_keys(cx: &mut App) {
    const SHELL: Option<&str> = Some("Shell");
    const SEARCH: Option<&str> = Some("ShellSearch");
    cx.bind_keys([
        KeyBinding::new("escape", Back, SHELL),
        KeyBinding::new("alt-left", Back, SHELL),
        KeyBinding::new("ctrl-f", FocusSearch, SHELL),
        KeyBinding::new("ctrl-e", FocusSearch, SHELL),
        KeyBinding::new("f1", ShowHelp, SHELL),
        KeyBinding::new("up", SelectPrev, SEARCH),
        KeyBinding::new("down", SelectNext, SEARCH),
        KeyBinding::new("pageup", SelectPageUp, SEARCH),
        KeyBinding::new("pagedown", SelectPageDown, SEARCH),
    ]);
}

/// Where the shell is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Category(Category),
    Page(PageId, Option<&'static str>),
}

/// What to show first (from the command line).
#[derive(Clone, Debug, Default)]
pub struct Start {
    pub page: Option<PageId>,
    pub query: Option<String>,
}

/// The category view to open in the first window (`--category <id>`), as a
/// global: the first shell takes it and removes it, so a window opened
/// later starts as usual. A start page wins over it.
///
/// It cannot outlive the start: `main` sets it right before it opens the
/// first window, the shell built for that window removes it whether or not
/// it uses it, and when that window cannot be opened the app quits.
pub struct StartCategory(pub Category);

impl Global for StartCategory {}

type DialogBuilder = Rc<dyn Fn(&FocusHandle, &mut Window, &mut App) -> Dialog>;

/// The shell entity, as a global, so pages can open dialogs.
struct ShellHandle(WeakEntity<Shell>);

impl Global for ShellHandle {}

/// Opens a modal dialog over the whole window. `build` runs on every
/// render, so it can read live state; the dialog stays until
/// [`close_dialog`]. Focus moves into the dialog and returns afterwards.
pub fn show_dialog(
    build: impl Fn(&FocusHandle, &mut Window, &mut App) -> Dialog + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(shell) = cx.try_global::<ShellHandle>().and_then(|h| h.0.upgrade()) else {
        return;
    };
    let restore = window.focused(cx);
    shell.update(cx, |s, cx| {
        s.dialog = Some(Rc::new(build));
        s.dialog_restore = restore;
        window.focus(&s.dialog_focus, cx);
        cx.notify();
    });
}

/// Closes the open dialog, if any.
pub fn close_dialog(window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<ShellHandle>().and_then(|h| h.0.upgrade()) else {
        return;
    };
    shell.update(cx, |s, cx| {
        s.dialog = None;
        if let Some(f) = s.dialog_restore.take() {
            window.focus(&f, cx);
        }
        cx.notify();
    });
}

/// The page the window is showing, if it is showing one (background mode
/// remembers it across hide and show).
pub fn current_page(cx: &App) -> Option<PageId> {
    let shell = cx.try_global::<ShellHandle>()?.0.upgrade()?;
    match shell.read(cx).route {
        Route::Page(id, _) => Some(id),
        _ => None,
    }
}

/// Opens a page in the live window (a recent page chosen in the tray, or a
/// link on the Help page).
pub fn open_page(id: PageId, window: &mut Window, cx: &mut App) {
    go_to(Route::Page(id, None), window, cx);
}

/// Opens Help on one page's topics (the "?" in that page's header).
pub fn open_help(page: PageId, window: &mut Window, cx: &mut App) {
    go_to(Route::Page(help::ID, Some(page.as_str())), window, cx);
}

fn go_to(route: Route, window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<ShellHandle>().and_then(|h| h.0.upgrade()) else {
        return;
    };
    shell.update(cx, |s, cx| {
        s.clear_search(cx);
        s.navigate(route, window, cx);
    });
}

/// Puts focus in the search box with its text selected, so typing replaces
/// the old query (summoning the window).
pub fn focus_search_selected(window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<ShellHandle>().and_then(|h| h.0.upgrade()) else {
        return;
    };
    if shell.read(cx).dialog.is_some() {
        return;
    }
    let focus = shell.read(cx).search.focus_handle(cx);
    window.focus(&focus, cx);
    window.dispatch_action(Box::new(op_ui::controls::SelectAll), cx);
}

pub struct Shell {
    state: Entity<AppState>,
    search: Entity<TextInput>,
    query: String,
    hits: Vec<SearchHit>,
    results: ListState,
    route: Route,
    back: Vec<Route>,
    page: Option<AnyView>,
    home_scroll: ScrollHandle,
    /// Tracks the content area. Not a tab stop: focusing it after a
    /// navigation takes focus out of the search box (so Up/Down/Enter stop
    /// driving results), and the next Tab lands on the page's first control.
    content_focus: FocusHandle,
    dialog: Option<DialogBuilder>,
    dialog_focus: FocusHandle,
    /// What was last set on the window's frame, so that a theme change
    /// that leaves it alone (density, font) makes no system call.
    frame: Option<FrameLook>,
    dialog_restore: Option<FocusHandle>,
    _subs: Vec<Subscription>,
}

impl Shell {
    pub fn new(start: Start, window: &mut Window, cx: &mut Context<Self>) -> Shell {
        let state = cx.global::<GlobalState>().0.clone();
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search settings")
                .label("Search settings")
                .max_len(120)
                .bare()
        });
        let subs = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, _, e: &TextInputEvent, window, cx| match e {
                    TextInputEvent::Changed => this.update_search(cx),
                    TextInputEvent::Submitted => {
                        if let Some(i) = this.results.selected() {
                            this.open_hit(i, window, cx);
                        }
                    }
                },
            ),
            cx.observe_window_appearance(window, |this, window, cx| {
                let dark = is_dark(window.appearance());
                this.state.update(cx, |s, cx| s.set_system_dark(dark, cx));
                // GPUI resets the frame colour on system changes, so set
                // it again whatever was set before.
                this.frame = Some(sync_window(window, cx, None));
            }),
            cx.observe_global_in::<ActiveTheme>(window, |this, window, cx| {
                this.frame = Some(sync_window(window, cx, this.frame));
            }),
            cx.observe(&state, |this, _, cx| {
                // The index does not change today, but the theme names in
                // results might; re-run cheaply.
                if !this.query.is_empty() {
                    this.update_search(cx);
                }
            }),
        ];
        let weak = cx.entity().downgrade();
        let mut subs = subs;
        subs.push(cx.intercept_keystrokes(move |e, window, cx| {
            if let Some(shell) = weak.upgrade() {
                shell.update(cx, |s, cx| s.type_anywhere(e, window, cx));
            }
        }));
        cx.set_global(ShellHandle(cx.entity().downgrade()));

        let dark = is_dark(window.appearance());
        state.update(cx, |s, cx| s.set_system_dark(dark, cx));
        let frame = sync_window(window, cx, None);

        let mut shell = Shell {
            state,
            search,
            query: String::new(),
            hits: Vec::new(),
            results: ListState::new(),
            route: Route::Home,
            back: Vec::new(),
            page: None,
            home_scroll: ScrollHandle::new(),
            content_focus: cx.focus_handle(),
            dialog: None,
            dialog_focus: cx.focus_handle(),
            dialog_restore: None,
            frame: Some(frame),
            _subs: subs,
        };
        let category = cx.try_global::<StartCategory>().map(|c| c.0);
        if category.is_some() {
            cx.remove_global::<StartCategory>();
        }
        if let Some(id) = start.page {
            shell.show(Route::Page(id, None), window, cx);
        } else if let Some(c) = category {
            // The same view as clicking the category in the sidebar.
            shell.show(Route::Category(c), window, cx);
        }
        let focus = shell.search.focus_handle(cx);
        window.focus(&focus, cx);
        if let Some(q) = start.query {
            shell.search.update(cx, |s, cx| s.set_text(q, cx));
            shell.update_search(cx);
        }
        shell
    }

    fn update_search(&mut self, cx: &mut Context<Self>) {
        let q = self.search.read(cx).text().trim().to_string();
        // Searching a few hundred entries takes microseconds; it stays on
        // the UI thread. Move it to the background executor if the index
        // ever grows to tens of thousands.
        self.hits = if q.is_empty() {
            Vec::new()
        } else {
            search_hits(&self.state.read(cx).index, &q)
        };
        self.query = q;
        self.results.set_len(self.hits.len(), true);
        cx.notify();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_text("", cx));
        self.update_search(cx);
    }

    fn open_hit(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = self.hits.get(i) {
            let entry = hit.entry;
            self.open_entry(&entry, window, cx);
        }
    }

    fn open_entry(&mut self, e: &SettingEntry, window: &mut Window, cx: &mut Context<Self>) {
        match e.target {
            SettingTarget::Page { page, anchor } => {
                self.clear_search(cx);
                self.navigate(Route::Page(page, anchor), window, cx);
            }
            other => {
                if let Some(ext) = External::from_target(other) {
                    launch(ext, e.title, cx);
                }
            }
        }
    }

    fn navigate(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        if route != self.route {
            self.back.push(self.route);
        }
        self.show(route, window, cx);
    }

    fn show(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        self.home_scroll = ScrollHandle::new();
        self.page = match route {
            Route::Page(id, anchor) => {
                registry::page(id).map(|p| (p.build)(&PageArgs { anchor }, window, cx))
            }
            _ => None,
        };
        // An unknown page id (a stale command line) falls back to Home.
        self.route = if matches!(route, Route::Page(..)) && self.page.is_none() {
            Route::Home
        } else {
            route
        };
        if let Route::Page(id, _) = self.route {
            // Background mode lists the most recent pages in the tray menu.
            crate::background::note_page(id, cx);
        }
        // Focus follows the navigation into the content. Typing still goes
        // to the search box (`type_anywhere`). An open dialog keeps it.
        if self.dialog.is_none() {
            window.focus(&self.content_focus, cx);
        }
        cx.notify();
    }

    fn go_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        if !self.query.is_empty() {
            self.clear_search(cx);
        } else if let Some(r) = self.back.pop() {
            self.show(r, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn show_help(&mut self, _: &ShowHelp, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_none() {
            self.clear_search(cx);
            self.navigate(Route::Page(help::ID, None), window, cx);
        }
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let f = self.search.focus_handle(cx);
        window.focus(&f, cx);
    }

    /// Typing from anywhere: a printable key pressed outside a text field
    /// goes to the search box. Space and Enter are left alone so they still
    /// activate the focused control. Runs as a keystroke interceptor, so it
    /// works even when nothing (or a vanished element) has focus.
    fn type_anywhere(&mut self, e: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let m = &e.keystroke.modifiers;
        // AltGr arrives as Ctrl+Alt; GPUI only flags it as text when a text
        // field has focus, so outside one a Ctrl+Alt key that types a
        // character (`€`, `@` on many layouts) is taken as text here too.
        let char_input = e.input_preference == InputPreference::CharacterInput
            || (m.control && m.alt && e.keystroke.key_char.is_some());
        if ((m.control || m.alt) && !char_input) || m.platform || m.function {
            return;
        }
        let Some(text) = e.keystroke.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return;
        }
        // A text field, or the shortcut recorder (which wants every key).
        if e.context_stack
            .iter()
            .any(|c| c.contains("TextInput") || c.contains("ShortcutRecorder"))
        {
            return;
        }
        let focus = self.search.focus_handle(cx);
        window.focus(&focus, cx);
        let text = text.to_string();
        self.search.update(cx, |s, cx| s.insert(&text, cx));
        cx.stop_propagation();
    }

    /// The breadcrumb as `(category, current)`: the muted lead-in, if any,
    /// and where the shell is.
    fn breadcrumb(&self) -> (Option<&'static str>, &'static str) {
        if !self.query.is_empty() {
            return (None, "Search");
        }
        match self.route {
            Route::Home => (None, PRODUCT_NAME),
            Route::Category(c) => (None, c.label()),
            Route::Page(id, _) => registry::page(id)
                .map(|p| crumb(p.category.label(), p.title))
                .unwrap_or((None, "")),
        }
    }

    #[cfg(test)]
    pub(crate) fn route(&self) -> Route {
        self.route
    }

    #[cfg(test)]
    pub(crate) fn page_view(&self) -> Option<AnyView> {
        self.page.clone()
    }

    // --- Rendering ------------------------------------------------------

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        // Help has its own item under the OxidePanel one.
        let on_help = matches!(self.route, Route::Page(help::ID, _));
        let current_cat = match self.route {
            _ if on_help => None,
            Route::Category(c) => Some(c),
            Route::Page(id, _) => registry::page(id).map(|p| p.category),
            Route::Home => None,
        };
        let searching = !self.query.is_empty();
        let nav = |c: Category, cx: &mut Context<Self>| {
            NavItem::new(SharedString::from(format!("nav-{}", c.id())), c.label())
                .icon(c.icon())
                .tint(category_tint(c, &t))
                .selected(!searching && current_cat == Some(c))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.clear_search(cx);
                    this.navigate(Route::Category(c), window, cx);
                }))
        };
        let mut search = SearchBox::new(&self.search);
        if let Some(keys) = focus_search_shortcut(cx) {
            search = search.shortcut(keys);
        }
        // The app's own settings sit apart, pinned to the bottom.
        let (own, categories): (Vec<Category>, Vec<Category>) = Category::ALL
            .into_iter()
            .partition(|c| *c == Category::AppSettings);
        let categories: Vec<_> = categories.into_iter().map(|c| nav(c, cx)).collect();
        let own: Vec<_> = own.into_iter().map(|c| nav(c, cx)).collect();
        div()
            .id("sidebar")
            .role(gpui::Role::Navigation)
            .aria_label("Categories")
            .flex()
            .flex_col()
            .flex_none()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .bg(t.colors.sidebar)
            .p(t.spacing.m)
            .gap(px(2.))
            .child(
                div()
                    .key_context("ShellSearch")
                    .pb(t.spacing.m)
                    .child(search),
            )
            .child(
                NavItem::new("nav-home", "Home")
                    .icon(icons::HOME)
                    .selected(!searching && self.route == Route::Home)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.clear_search(cx);
                        this.navigate(Route::Home, window, cx);
                    })),
            )
            .children(categories)
            .child(div().flex_1().min_h(t.spacing.m))
            .child(
                div()
                    .flex_none()
                    .h(px(1.))
                    .mx(t.spacing.xs)
                    .mb(t.spacing.s)
                    .bg(t.colors.divider),
            )
            .children(own)
            .child(
                NavItem::new("nav-help", "Help")
                    .icon(icons::HELP)
                    .selected(!searching && on_help)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.show_help(&ShowHelp, window, cx)
                    })),
            )
    }

    fn render_hit(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let hit = &self.hits[i];
        let e = &hit.entry;
        let selected = self.results.selected() == Some(i);
        let (kind, external) = match e.target.external_label() {
            None => (e.category.label(), false),
            Some(label) => (label, true),
        };
        // Other routes to the same setting, shown under the label:
        // "also Control Panel".
        let mut also: Vec<&str> = Vec::new();
        for label in hit
            .alternates
            .iter()
            .filter_map(|a| a.target.external_label())
        {
            if label != kind && !also.contains(&label) {
                also.push(label);
            }
        }
        let also = (!also.is_empty()).then(|| format!("also {}", also.join(", ")));
        let mark = match_style(&hit.highlights, c.match_highlight);
        let title = StyledText::new(SharedString::from(e.title)).with_highlights(
            hit.highlights
                .iter()
                .map(|r| (r.clone(), mark))
                .collect::<Vec<_>>(),
        );
        let last = i + 1 == self.hits.len();
        list_row(("hit", i), selected, cx)
            .h(RESULT_ROW_HEIGHT)
            .when(!last, |el| el.child(list_row_rule(cx)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.results.select(Some(i));
                this.open_hit(i, window, cx);
            }))
            .child(
                Badge::new(e.category.icon())
                    .size(px(32.))
                    .tint(category_tint(e.category, &t)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(t.font.caption)
                            .text_color(c.text_muted)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(e.description),
                    ),
            )
            // Where it opens: a fixed right-hand column, right-aligned, so
            // labels line up from row to row whatever the title's length.
            .child(
                div()
                    .debug_selector(|| format!("hit-kind-{i}"))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_end()
                    .gap(t.spacing.s)
                    .w(RESULT_KIND_WIDTH)
                    .text_size(t.font.caption)
                    .text_color(c.text_muted)
                    // A second place it opens stands before the chip, on
                    // the chip's line: both are on the row's centre line
                    // and inside the row, in the last row too.
                    .when_some(also, |el, a| {
                        el.child(
                            div()
                                .debug_selector(|| format!("hit-also-{i}"))
                                .min_w_0()
                                .truncate()
                                .child(a),
                        )
                    })
                    // Where it opens, on a chip in every row: the category
                    // of a native page, "Windows Settings" or "Control
                    // Panel" for a Windows one (the trailing mark tells
                    // the two kinds apart).
                    .child(
                        div()
                            .debug_selector(|| format!("hit-chip-{i}"))
                            .flex_none()
                            .child(Chip::new(kind)),
                    ),
            )
            // The trailing mark has its own slot so the label column does
            // not shift: a chevron for a native page, the external-link
            // mark for a Windows one.
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .w(px(16.))
                    .text_color(c.text_muted)
                    .child(
                        icon(
                            if external {
                                icons::OPEN_EXTERNAL
                            } else {
                                icons::CHEVRON_RIGHT
                            },
                            cx,
                        )
                        .text_size(t.font.caption)
                        .line_height(t.font.caption),
                    ),
            )
            .into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        if self.hits.is_empty() {
            return div()
                .p(t.spacing.page)
                .text_color(t.colors.text_muted)
                .child(format!("No settings match “{}”.", self.query))
                .into_any_element();
        }
        let n = self.hits.len();
        let c = &t.colors;
        // The rows sit in a card inside the content column, like a page's
        // settings: as tall as its rows, and scrolling inside itself when
        // there are more than fit.
        // (Rows, the list's inset, and the card's own border: one pixel
        // short and the list would scroll by that pixel.)
        let rows_height = RESULT_ROW_HEIGHT * n as f32 + t.spacing.xs * 2. + px(2.);
        div()
            .id("results")
            .role(gpui::Role::List)
            .aria_label("Search results")
            .flex()
            .flex_col()
            .size_full()
            .px(t.spacing.page)
            .pb(t.spacing.page)
            .child(
                div()
                    .w_full()
                    .max_w(RESULTS_MAX_WIDTH)
                    .pb(t.spacing.s)
                    .text_size(t.font.caption)
                    .text_color(t.colors.text_muted)
                    .child(if n == MAX_RESULTS {
                        format!("Top {n} results. Enter opens the highlighted one.")
                    } else {
                        format!(
                            "{n} result{}. Enter opens the highlighted one.",
                            if n == 1 { "" } else { "s" }
                        )
                    }),
            )
            .child(
                // The list and its overlay scrollbar share one box.
                div()
                    .debug_selector(|| "results-card".into())
                    .relative()
                    .w_full()
                    .max_w(RESULTS_MAX_WIDTH)
                    .h(rows_height)
                    .flex_shrink_1()
                    .min_h_0()
                    .rounded(t.radius.large)
                    .bg(c.surface)
                    .border_1()
                    .border_color(c.border)
                    .shadow(t.card_shadow())
                    .child(
                        virtual_list(
                            "result-rows",
                            &self.results,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|i| this.render_hit(i, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .size_full()
                        .px(t.spacing.xs)
                        .py(t.spacing.xs),
                    )
                    .child(
                        Scrollbar::uniform("result-bar", self.results.scroll_handle())
                            .visible_at_rest(),
                    ),
            )
            .into_any_element()
    }

    fn render_home(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let index = self.state.read(cx).index.clone();
        // Help answers are found by the search but are not settings.
        let total = index.len() - help::TOPICS.len();
        let native = registry::pages().count();
        let tiles: Vec<_> = Category::ALL
            .into_iter()
            .map(|cat| {
                let pages = registry::pages().filter(|p| p.category == cat).count();
                let windows = index
                    .entries()
                    .filter(|e| e.category == cat && !e.target.is_native())
                    .count();
                tile(cat, tile_summary(pages, windows), window, cx)
            })
            .collect();

        // The tiles fill the width in equal columns: three when there is
        // room, two when narrow, one in a very small window.
        let width = (window.viewport_size().width - SIDEBAR_WIDTH - t.spacing.page * 2.)
            .min(HOME_MAX_WIDTH);
        let columns = home_columns(width);

        let hint = |keys: Vec<gpui::Div>, what: &'static str| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(t.spacing.xs + px(2.))
                .children(keys)
                .child(what)
        };
        // The hero is kept short, so that all six tiles fit under it in the
        // default window: the title with its line beside the badge, then
        // one row holding the counts and the keyboard hints.
        let hero = div()
            .flex()
            .flex_col()
            .gap(t.spacing.m)
            .pt(t.spacing.s)
            .pb(t.spacing.l)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(t.spacing.l)
                    .child(
                        Badge::new(Category::AppSettings.icon())
                            .size(px(52.))
                            .solid(true),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(t.font.display)
                                    .line_height(t.font.display * 1.15)
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(c.text)
                                    .child(PRODUCT_NAME),
                            )
                            .child(
                                div()
                                    .text_size(t.font.body + px(1.))
                                    .text_color(c.text_muted)
                                    .truncate()
                                    .child(HOME_DESCRIPTION),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(t.spacing.l)
                    .gap_y(t.spacing.s)
                    .text_size(t.font.caption)
                    .text_color(c.text_muted)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(t.spacing.s)
                            .child(
                                Chip::new(format!("{total} settings indexed")).icon(icons::SEARCH),
                            )
                            .child(Chip::new(format!("{native} native pages")).icon(icons::GRID)),
                    )
                    .child(
                        // The key caps are decoration: the words beside
                        // them and the group's name say it in text.
                        div()
                            .id("home-hints")
                            .role(gpui::Role::Group)
                            .aria_label(HOME_HINT)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x(t.spacing.l)
                            .gap_y(t.spacing.s)
                            .child(hint(vec![key_cap("A\u{2013}Z", cx)], "to search"))
                            .child(hint(
                                vec![key_cap("\u{2191}", cx), key_cap("\u{2193}", cx)],
                                "to pick",
                            ))
                            .child(hint(vec![key_cap("Enter", cx)], "to open")),
                    ),
            );
        let sections = vec![
            hero.into_any_element(),
            div()
                .grid()
                .grid_cols(columns)
                .gap(t.spacing.l)
                .children(tiles)
                .into_any_element(),
        ];
        crate::pages::scaffold::body_wide("home", &self.home_scroll, sections, HOME_MAX_WIDTH, cx)
            .into_any_element()
    }

    fn render_category(&self, cat: Category, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let index = self.state.read(cx).index.clone();
        let mut pages = Card::new().id("cat-pages");
        let mut any_page = false;
        for p in registry::pages().filter(|p| p.category == cat) {
            any_page = true;
            let id = p.id;
            pages = pages.child(
                SettingRow::new(p.title)
                    .id(SharedString::from(format!("page-{}", p.id.as_str())))
                    .icon(p.icon)
                    .badge(category_tint(cat, &t))
                    .description(p.description)
                    .control(
                        Button::new(
                            SharedString::from(format!("open-{}", p.id.as_str())),
                            "Open",
                        )
                        .icon(icons::CHEVRON_RIGHT)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                this.navigate(Route::Page(id, None), window, cx)
                            },
                        )),
                    ),
            );
        }
        let mut external = Card::new().id("cat-windows");
        let mut any_external = false;
        for e in index
            .entries()
            .filter(|e| e.category == cat && !e.target.is_native())
        {
            any_external = true;
            let entry = *e;
            external = external.child(
                SettingRow::new(e.title)
                    .id(SharedString::from(format!("entry-{}", e.id)))
                    .description(e.description)
                    .control(
                        Button::new(SharedString::from(format!("open-{}", e.id)), "Open")
                            .icon(icons::OPEN_EXTERNAL)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_entry(&entry, window, cx)
                            })),
                    ),
            );
        }
        let mut sections = vec![
            div()
                .flex()
                .items_center()
                .gap(t.spacing.l)
                .pt(t.spacing.xl)
                .pb(t.spacing.s)
                .child(
                    Badge::new(cat.icon())
                        .size(px(40.))
                        .tint(category_tint(cat, &t)),
                )
                .child(crate::pages::scaffold::header(cat.label(), None, cx).pb_0())
                .into_any_element(),
        ];
        if any_page {
            sections.push(
                div()
                    .child(section_header("Pages", cx))
                    .child(pages)
                    .into_any_element(),
            );
        }
        if any_external {
            sections.push(
                div()
                    .child(section_header("In Windows (opens the Windows page)", cx))
                    .child(external)
                    .into_any_element(),
            );
        }
        if !any_page && !any_external {
            sections.push(
                div()
                    .text_color(t.colors.text_muted)
                    .child("Nothing here yet.")
                    .into_any_element(),
            );
        }
        crate::pages::scaffold::body(
            SharedString::from(format!("cat-{}", cat.id())),
            &self.home_scroll,
            sections,
            cx,
        )
        .into_any_element()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let content = if !self.query.is_empty() {
            self.render_results(cx)
        } else {
            match (self.route, self.page.clone()) {
                (Route::Page(..), Some(view)) => div().size_full().child(view).into_any_element(),
                (Route::Category(cat), _) => self.render_category(cat, cx),
                _ => self.render_home(window, cx),
            }
        };
        let can_go_back = !self.query.is_empty() || !self.back.is_empty();
        let top_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(t.spacing.s)
            .h(px(48.))
            .px(t.spacing.m)
            .child(
                Button::icon_only("back", icons::BACK, "Back")
                    .subtle()
                    .disabled(!can_go_back)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go_back(&Back, window, cx)
                    })),
            )
            .child(breadcrumb(self.breadcrumb(), cx));
        let toasts = cx.global::<Services>().toasts.clone();
        let dialog = self
            .dialog
            .clone()
            .map(|build| build(&self.dialog_focus, window, cx));

        div()
            .id("shell")
            .key_context("Shell")
            .relative()
            .flex()
            .size_full()
            .bg(t.window_background())
            .text_color(c.text)
            .font_family(t.font.family.clone())
            .text_size(t.font.body)
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::show_help))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                this.results.select_next();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                this.results.select_prev();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                this.results.page_down();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                this.results.page_up();
                cx.notify();
            }))
            .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &FocusPrev, window, cx| window.focus_prev(cx))
            .child(self.render_sidebar(cx))
            .child(
                // The sheet: the content panel, running to the right and
                // bottom edges of the window.
                div()
                    .id("main")
                    .role(gpui::Role::Main)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(c.sheet)
                    .border_color(c.sheet_border)
                    .border_l_1()
                    // A rounded theme gets a top edge and a rounded corner;
                    // a square one (Console) only the divider on the left.
                    .when(t.radius.large > px(0.), |el| {
                        el.border_t_1().rounded_tl(t.radius.large)
                    })
                    .child(top_bar)
                    .child(
                        div()
                            .id("content")
                            .track_focus(&self.content_focus)
                            .flex_1()
                            .min_h_0()
                            .child(content),
                    ),
            )
            .child(toasts)
            .when_some(dialog, |el, d| el.child(d))
    }
}

/// The line under the home page's title.
const HOME_DESCRIPTION: &str =
    "Search every Windows setting. The most used ones open as fast native pages.";

/// What the home page's key hints say, in words.
const HOME_HINT: &str = "Start typing to search every setting. Arrows to pick, Enter to open.";

/// The most chips one home tile shows. A category with more pages shows
/// one fewer and ends with a "+N more" chip that opens the category.
const TILE_CHIPS: usize = 6;

/// The line under a tile's title: how many native pages the category has
/// and how many more settings open in Windows. Short enough for one line.
fn tile_summary(pages: usize, windows: usize) -> String {
    match pages {
        0 => format!("{windows} Windows settings"),
        1 => format!("1 page \u{b7} {windows} in Windows"),
        n => format!("{n} pages \u{b7} {windows} in Windows"),
    }
}

/// How many columns of tiles fit the home page at this content width.
fn home_columns(width: gpui::Pixels) -> u16 {
    if width >= px(760.) {
        3
    } else if width >= px(440.) {
        2
    } else {
        1
    }
}

/// The badge colour of a category: `tint_1`..`tint_6` in sidebar order.
fn category_tint(c: Category, t: &op_ui::Theme) -> gpui::Hsla {
    let slot = Category::ALL.iter().position(|x| *x == c).unwrap_or(0);
    t.tint(slot)
}

/// A category tile on the home page: badge, title and summary, a chevron,
/// and a chip per native page (at most [`TILE_CHIPS`]). The tile opens the
/// category; a chip opens its page directly. Chips are text only: most
/// pages share one glyph, which says nothing next to the title.
fn tile(
    c: Category,
    summary: String,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> impl IntoElement + use<> {
    let t = cx.theme().clone();
    let id = SharedString::from(format!("tile-{}", c.id()));
    let focus = keyed_focus(id.clone(), window, cx);
    let ring = has_visible_focus(&focus, window);
    let tint = category_tint(c, &t);
    let (hover, strong) = (t.colors.surface_hover, t.colors.border_strong);
    let lifted = t.card_hover_shadow();
    let pages: Vec<_> = registry::pages().filter(|p| p.category == c).collect();
    let shown = if pages.len() > TILE_CHIPS {
        TILE_CHIPS - 1
    } else {
        pages.len()
    };
    let more = pages.len() - shown;
    let mut chips: Vec<_> = pages[..shown]
        .iter()
        .map(|p| {
            let page = p.id;
            div()
                .debug_selector(|| format!("home-chip-{}", page.as_str()))
                .child(
                    Chip::button(
                        SharedString::from(format!("chip-{}", page.as_str())),
                        p.title,
                    )
                    .aria_label(format!("Open {}", p.title))
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.navigate(Route::Page(page, None), window, cx)
                        },
                    )),
                )
        })
        .collect();
    if more > 0 {
        chips.push(
            div()
                .debug_selector(|| format!("home-more-{}", c.id()))
                .child(
                    Chip::button(
                        SharedString::from(format!("chip-more-{}", c.id())),
                        format!("+{more} more"),
                    )
                    .aria_label(format!("{more} more pages in {}", c.label()))
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.navigate(Route::Category(c), window, cx)
                        },
                    )),
                ),
        );
    }
    div()
        .id(id)
        .debug_selector(|| format!("home-tile-{}", c.id()))
        .track_focus(&focus)
        .role(gpui::Role::Button)
        .aria_label(c.label())
        .relative()
        .flex()
        .flex_col()
        .gap(t.spacing.m)
        .min_w_0()
        .p(t.spacing.l)
        .rounded(t.radius.large)
        .bg(t.colors.surface)
        .border_1()
        .border_color(t.colors.border)
        .shadow(t.card_shadow())
        .cursor_pointer()
        .hover(move |s| s.bg(hover).border_color(strong).shadow(lifted))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.navigate(Route::Category(c), window, cx)
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(Badge::new(c.icon()).size(px(40.)).tint(tint))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(t.font.body + px(2.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(c.label()),
                        )
                        .child(
                            div()
                                .text_size(t.font.caption)
                                .text_color(t.colors.text_muted)
                                .truncate()
                                .child(summary),
                        ),
                )
                .child(
                    icon(icons::CHEVRON_RIGHT, cx)
                        .text_size(t.font.caption)
                        .line_height(t.font.caption)
                        .text_color(t.colors.text_muted),
                ),
        )
        .when(!chips.is_empty(), |el| {
            el.child(div().flex().flex_wrap().gap(t.spacing.s).children(chips))
        })
        .when(ring, |el| el.child(focus_ring(t.radius.large, cx)))
}

/// The breadcrumb: the category muted, a chevron, then the current place
/// in the normal text colour and semibold.
fn breadcrumb(
    (category, current): (Option<&'static str>, &'static str),
    cx: &App,
) -> impl IntoElement + use<> {
    let t = cx.theme();
    let c = &t.colors;
    div()
        .flex()
        .items_center()
        .gap(t.spacing.s)
        .min_w_0()
        .when_some(category, |el, category| {
            el.child(div().flex_none().text_color(c.text_muted).child(category))
                .child(
                    icon(icons::CHEVRON_RIGHT, cx)
                        .text_size(px(10.))
                        .line_height(px(10.))
                        .text_color(c.text_muted),
                )
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.text)
                .child(current),
        )
}

/// The first key bound to [`FocusSearch`] as a key-cap label ("Ctrl+F").
/// Read from the keymap, so it is the real binding; the first one bound is
/// the primary shortcut.
fn focus_search_shortcut(cx: &App) -> Option<SharedString> {
    let first = action_keys(&FocusSearch, cx).into_iter().next()?;
    Some(first.into())
}

/// Every key bound to `action`, as key-cap labels, in the order they were
/// bound. Read from the keymap, so it is what the keys really do.
pub(crate) fn action_keys(action: &dyn gpui::Action, cx: &App) -> Vec<String> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    keymap
        .bindings_for_action(action)
        .map(|b| key_label(b.keystrokes().iter().map(|k| (*k.modifiers(), k.key()))))
        .filter(|label| !label.is_empty())
        .collect()
}

/// "Ctrl+F" for a keystroke, chords separated by spaces.
fn key_label<'a>(keys: impl Iterator<Item = (gpui::Modifiers, &'a str)>) -> String {
    let mut chords = Vec::new();
    for (m, key) in keys {
        let mut parts: Vec<String> = Vec::new();
        for (on, name) in [
            (m.control, "Ctrl"),
            (m.alt, "Alt"),
            (m.shift, "Shift"),
            (m.platform, "Win"),
        ] {
            if on {
                parts.push(name.into());
            }
        }
        // The names on the keys, where GPUI's differ.
        let key = match key {
            "escape" => "esc",
            "pageup" => "page Up",
            "pagedown" => "page Down",
            k => k,
        };
        let mut chars = key.chars();
        if let Some(first) = chars.next() {
            parts.push(first.to_uppercase().chain(chars).collect());
        }
        chords.push(parts.join("+"));
    }
    chords.join(" ")
}

/// The parts of "Category › Page": the category, then the page. The
/// category is left out when the page is named like it (the Network
/// overview is titled "Network": "Network › Network" says nothing twice).
fn crumb<'a>(category: &'a str, page: &'a str) -> (Option<&'a str>, &'a str) {
    if category.eq_ignore_ascii_case(page) {
        (None, page)
    } else {
        (Some(category), page)
    }
}

/// How matched letters in a result title are marked. Emphasis, not a block:
/// semibold always, plus a soft accent wash (`match_highlight`) only when
/// the match is one contiguous run of two or more characters. A scattered
/// fuzzy match ("dns" in "Density") gets weight alone; tinting single
/// letters reads as a rendering glitch.
fn match_style(ranges: &[std::ops::Range<usize>], wash: gpui::Hsla) -> HighlightStyle {
    let contiguous = matches!(ranges, [r] if r.len() >= 2);
    HighlightStyle {
        font_weight: Some(FontWeight::SEMIBOLD),
        background_color: contiguous.then_some(wash),
        ..Default::default()
    }
}

/// The search results as listed: settings first, help answers after them. A
/// question shares its words with the setting it is about, and Enter on a
/// setting's name must open the setting.
pub(crate) fn search_hits(index: &SearchIndex, query: &str) -> Vec<SearchHit> {
    let mut hits = dedupe_hits(index.search(query, MAX_RESULTS));
    hits.sort_by_key(|h| help::is_topic(h.entry.id)); // stable: ranks stay
    hits
}

/// Drops a hit whose title repeats an earlier (better) hit's title and that
/// opens the same native page: two rows both reading "Hosts file" that land
/// on the same page are one result to the user. Order is kept.
fn dedupe_hits(hits: Vec<SearchHit>) -> Vec<SearchHit> {
    let mut seen: Vec<(&'static str, PageId)> = Vec::new();
    hits.into_iter()
        .filter(|h| match h.entry.target {
            SettingTarget::Page { page, .. } => {
                let key = (h.entry.title, page);
                let dup = seen
                    .iter()
                    .any(|(t, p)| *p == page && t.eq_ignore_ascii_case(key.0));
                if !dup {
                    seen.push(key);
                }
                !dup
            }
            _ => true,
        })
        .collect()
}

fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// Opens a Windows page on the background executor (ShellExecute can block).
fn launch(target: External, title: &'static str, cx: &mut App) {
    let launcher = cx.global::<Services>().launcher.clone();
    let task = cx
        .background_executor()
        .spawn(async move { launcher.open(target) });
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            log::error!("opening {title}: {e}");
            cx.update(|cx| toast(Toast::new(format!("Could not open {title}")), cx));
        }
    })
    .detach();
}

/// Everything a theme sets on the window itself: the backdrop, the dark
/// frame and the title-bar colours (as `COLORREF`s).
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameLook {
    background: gpui::WindowBackgroundAppearance,
    dark: bool,
    caption: u32,
    caption_text: u32,
    border: u32,
}

impl FrameLook {
    fn of(t: &op_ui::Theme) -> FrameLook {
        use op_ui::theme::color::{colorref, over};
        let c = &t.colors;
        // DWM takes opaque colours: flatten whatever the theme wrote.
        let ground = if t.is_dark {
            gpui::black()
        } else {
            gpui::white()
        };
        let caption = over(&[ground, c.window]);
        FrameLook {
            background: t.backdrop.window_background(),
            dark: t.is_dark,
            caption: colorref(caption),
            caption_text: colorref(over(&[caption, c.text])),
            border: colorref(over(&[caption, c.sheet_border])),
        }
    }
}

/// Applies the active theme's backdrop, dark frame and title-bar colours
/// to the window, and returns what it set. The native title bar is painted
/// in the theme's window colour, so it blends into the app instead of
/// showing the system's accent; the caption buttons stay native.
///
/// `last` is what the window already has: when the theme asks for the same
/// again, nothing is called. The theme is applied on every settings change
/// (each step of a slider drag), and these are synchronous system calls.
fn sync_window(window: &mut Window, cx: &App, last: Option<FrameLook>) -> FrameLook {
    let look = FrameLook::of(cx.theme());
    if last == Some(look) {
        return look;
    }
    window.set_background_appearance(look.background);
    #[cfg(windows)]
    if let Some(hwnd) = hwnd(window) {
        use op_win::window as w;
        for result in [
            w::set_dark_frame(hwnd, look.dark),
            w::set_caption_color(hwnd, look.caption),
            w::set_caption_text_color(hwnd, look.caption_text),
            w::set_border_color(hwnd, look.border),
        ] {
            // Cosmetic only: a failure is logged and ignored.
            if let Err(e) = result {
                log::warn!("{e}");
            }
        }
    }
    look
}

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Headless smoke tests on GPUI's test platform: no real window opens, the
/// launcher is a fake, and settings go to a temp directory.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::state;
    use crate::test_support::setup;
    use gpui::VisualTestContext;
    use op_core::Value;
    use op_ui::theme::ColorMode;
    use std::time::Duration;

    fn route(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Route {
        cx.update(|_, cx| shell.read(cx).route)
    }

    #[test]
    fn search_opens_native_pages_and_windows_pages() {
        let (mut cx, launcher) = setup("search", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Home);

        cx.simulate_input("gallery");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| !shell.read(cx).hits.is_empty()));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            route(&shell, cx),
            Route::Page(PageId::new("app.gallery"), None)
        );
        assert!(cx.update(|_, cx| shell.read(cx).query.is_empty()));

        // Esc goes back.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Home);

        // A Windows entry launches (the fake) and stays on the current route.
        cx.simulate_input("bluetooth");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(launcher.opened().len(), 1);
        assert_eq!(route(&shell, cx), Route::Home);

        // Esc with a query clears it first, then goes back.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).query.is_empty()));
    }

    #[test]
    fn the_results_list_has_a_draggable_scrollbar() {
        let (mut cx, _) = setup("results-bar", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.update(|w, _| w.activate_window());
        cx.simulate_resize(gpui::size(px(1000.), px(500.)));
        cx.run_until_parked();
        // A broad query: more results than fit.
        cx.simulate_input("e");
        cx.run_until_parked();
        let handle = cx.update(|_, cx| {
            shell
                .read(cx)
                .results
                .scroll_handle()
                .0
                .borrow()
                .base_handle
                .clone()
        });
        let max = handle.max_offset().y;
        assert!(max > px(0.), "the results must overflow for this test");
        let (track, thumb) = op_ui::controls::scrollbar_geometry(handle.bounds(), px(0.), max)
            .expect("an overflowing list has a bar");
        let x = track.center().x;
        let y = thumb.top() + px(4.);
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_move(gpui::point(x, y), None, none);
        cx.simulate_mouse_down(gpui::point(x, y), gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(gpui::point(x, y + px(40.)), gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(gpui::point(x, y + px(40.)), gpui::MouseButton::Left, none);
        assert!(
            handle.offset().y < px(0.),
            "dragging the thumb scrolls the results"
        );
    }

    #[test]
    fn anchored_entry_opens_its_page() {
        let (mut cx, _) = setup("anchor", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        cx.simulate_input("translucent window");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            route(&shell, cx),
            Route::Page(PageId::new("app.appearance"), Some("backdrop"))
        );
    }

    #[test]
    fn typing_from_anywhere_goes_to_search() {
        let (mut cx, _) = setup("typing", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        // Move focus off the search box onto a control, then type.
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let in_text = cx.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|c| c.contains("TextInput"))
        });
        assert!(!in_text, "focus should have left the search box");
        // `key->char` is GPUI's test syntax for a key that types a character.
        cx.simulate_keystrokes("d->d n->n s->s");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| shell.read(cx).query.clone()), "dns");

        // With nothing focused at all, typing still reaches the search box.
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| s.clear_search(cx));
            window.blur(cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("x->x");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| shell.read(cx).query.clone()), "x");

        // AltGr (Ctrl+Alt) characters outside a text field are typed too,
        // and a Ctrl+Alt key that types nothing is not.
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| s.clear_search(cx));
            window.blur(cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-alt-e->€ ctrl-alt-j");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| shell.read(cx).query.clone()), "€");
    }

    #[test]
    fn every_page_renders_in_every_builtin_theme() {
        for (theme, mode) in [
            ("Glass", ColorMode::Light),
            ("Glass", ColorMode::Dark),
            ("Graphite", ColorMode::Dark),
            ("Console", ColorMode::Dark),
        ] {
            let (mut cx, _) = setup("pages", Some(theme), Some(mode));
            for p in registry::pages() {
                let start = Start {
                    page: Some(p.id),
                    query: None,
                };
                let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(start, w, cx));
                cx.run_until_parked();
                assert_eq!(
                    route(&shell, cx),
                    Route::Page(p.id, None),
                    "{theme}: {}",
                    p.id.as_str()
                );
                // Tab through the page without panicking.
                for _ in 0..12 {
                    cx.simulate_keystrokes("tab");
                }
                cx.run_until_parked();
            }
            // Every category view, and home.
            let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
            for c in Category::ALL {
                cx.update(|window, cx| {
                    shell.update(cx, |s, cx| s.navigate(Route::Category(c), window, cx))
                });
                cx.run_until_parked();
            }
        }
    }

    #[test]
    fn picking_the_saved_theme_ends_a_run_override() {
        let (mut cx, _) = setup("override", Some("Graphite"), Some(ColorMode::Dark));
        let (_shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        let (name, saved) = cx.update(|_, cx| {
            let st = cx.global::<GlobalState>().0.clone();
            st.update(cx, |s, cx| {
                s.change("theme", Value::Text("Glass".into()), "Glass", cx);
                s.change("mode", Value::Text("system".into()), "System", cx);
            });
            let s = st.read(cx);
            (s.theme_name().to_string(), s.run_mode)
        });
        assert_eq!(name, "Glass");
        assert_eq!(saved, None);
        assert_eq!(cx.update(|_, cx| cx.theme().name.clone()), "Glass");
    }

    #[test]
    fn dialogs_open_and_close_with_escape() {
        let (mut cx, _) = setup("dialog", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            show_dialog(
                |focus, _, _| {
                    Dialog::confirm(
                        focus,
                        "Delete?",
                        "Test",
                        "Delete",
                        |_, w, cx| close_dialog(w, cx),
                        |_, w, cx| close_dialog(w, cx),
                    )
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).dialog.is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).dialog.is_none()));
    }

    #[test]
    fn appearance_changes_coalesce_into_one_undoable_entry() {
        let (mut cx, _) = setup("undo", None, None);
        let executor = cx.executor();
        let (_shell, cx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(PageId::new("app.appearance")),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.run_until_parked();
        let set = |cx: &mut VisualTestContext, n: i64| {
            cx.update(|_, cx| {
                let st = cx.global::<GlobalState>().0.clone();
                st.update(cx, |s, cx| {
                    s.change("font_size", Value::Int(n), format!("size {n}"), cx)
                });
            })
        };
        // A drag: three steps in quick succession.
        set(cx, 15);
        set(cx, 16);
        set(cx, 17);
        executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let records = cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
        });
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].ops[0].before, Value::Absent);
        assert_eq!(records[0].ops[0].after, Value::Int(17));

        let id = records[0].id;
        cx.update(|_, cx| state::undo_change(id, cx));
        executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let (size, undos) = cx.update(|_, cx| {
            let s = cx.global::<GlobalState>().0.read(cx);
            (s.settings.font_size, s.undo_count)
        });
        assert_eq!(size, None);
        assert_eq!(undos, 1);
    }

    /// Hosts one control in a test window.
    struct Host(gpui::AnyView);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().p(px(16.)).child(self.0.clone())
        }
    }

    const HEADERS: [&str; 4] = [
        "table-header-0",
        "table-header-1",
        "table-header-2",
        "table-header-3",
    ];
    const CELLS: [&str; 4] = [
        "table-cell-0-0",
        "table-cell-0-1",
        "table-cell-0-2",
        "table-cell-0-3",
    ];

    #[test]
    fn table_cells_line_up_under_their_headers_at_any_width() {
        use op_ui::controls::{Cell, Column, Table};
        let (mut cx, _) = setup("table", None, None);
        let (_host, cx) = cx.add_window_view(|_, cx| {
            let table = cx.new(|cx| {
                let mut t = Table::new(
                    "Apps",
                    vec![
                        Column::fill("Name"),
                        Column::proportional("Publisher", 0.5),
                        Column::fixed("Size", px(90.)),
                        Column::fixed("Installed", px(110.)),
                    ],
                    cx,
                );
                t.set_rows(
                    vec![
                        vec![
                            Cell::text("A rather long application name that must clip"),
                            Cell::text("Publisher"),
                            Cell::number(1.0, "1 MB"),
                            Cell::text("2026-01-01"),
                        ],
                        vec![
                            Cell::text("B"),
                            Cell::text("P"),
                            Cell::text("-"),
                            Cell::text("2026-02-02"),
                        ],
                    ],
                    cx,
                );
                t
            });
            Host(table.into())
        });
        for (w, h) in [(1200., 700.), (640., 480.), (360., 400.)] {
            cx.simulate_resize(gpui::size(px(w), px(h)));
            cx.run_until_parked();
            let mut right = None;
            for i in 0..4 {
                let head = cx.debug_bounds(HEADERS[i]).expect("header drawn");
                let cell = cx.debug_bounds(CELLS[i]).expect("cell drawn");
                let at = format!("column {i} at {w}px");
                assert!(
                    (head.left() - cell.left()).abs() < px(0.5),
                    "{at}: header x {:?}, cell x {:?}",
                    head.left(),
                    cell.left()
                );
                assert!(
                    (head.size.width - cell.size.width).abs() < px(0.5),
                    "{at}: header w {:?}, cell w {:?}",
                    head.size.width,
                    cell.size.width
                );
                // Columns follow each other without overlapping.
                if let Some(r) = right {
                    assert!(
                        cell.left() >= r - px(0.5),
                        "{at}: overlaps the previous column"
                    );
                }
                right = Some(cell.right());
            }
            // At a comfortable width the fill column is the widest.
            if w >= 1000. {
                let name = cx.debug_bounds(CELLS[0]).unwrap().size.width;
                let size = cx.debug_bounds(CELLS[2]).unwrap().size.width;
                assert!(name > size * 2., "fill column should take the spare width");
            }
        }
    }

    fn in_text_input(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|c| c.contains("TextInput"))
        })
    }

    #[test]
    fn opening_a_page_from_search_moves_focus_into_the_page() {
        let (mut cx, _) = setup("focus", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        assert!(in_text_input(cx), "search box has focus at start");
        cx.simulate_input("gallery");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(matches!(route(&shell, cx), Route::Page(..)));
        assert!(!in_text_input(cx), "focus should have left the search box");
        let content = cx.update(|window, cx| shell.read(cx).content_focus.is_focused(window));
        assert!(content, "the content area has focus");

        // Tab goes into the page, not back to the sidebar.
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let in_content =
            cx.update(|window, cx| shell.read(cx).content_focus.contains_focused(window, cx));
        assert!(in_content, "Tab lands on a control in the page");

        // Typing still searches.
        cx.simulate_keystrokes("x->x");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| shell.read(cx).query.clone()), "x");
    }

    #[test]
    fn tab_stays_inside_an_open_dialog() {
        let (mut cx, _) = setup("trap", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(PageId::new("app.gallery")),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            show_dialog(
                |focus, _, _| {
                    Dialog::confirm(
                        focus,
                        "Delete?",
                        "Test",
                        "Delete",
                        |_, w, cx| close_dialog(w, cx),
                        |_, w, cx| close_dialog(w, cx),
                    )
                },
                window,
                cx,
            )
        });
        cx.run_until_parked();
        let inside = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let s = shell.read(cx);
                s.dialog_focus.contains_focused(window, cx) && !s.dialog_focus.is_focused(window)
            })
        };
        for key in [
            "tab",
            "tab",
            "tab",
            "tab",
            "tab",
            "shift-tab",
            "shift-tab",
            "shift-tab",
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            assert!(inside(cx), "focus left the dialog after {key}");
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| shell.read(cx).dialog.is_none()));
    }

    #[test]
    fn caret_blinks_while_focused_and_is_solid_while_typing() {
        let (mut cx, _) = setup("caret", None, None);
        let executor = cx.executor();
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        // Test windows start inactive, and the caret only blinks in the
        // active window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let search = cx.update(|_, cx| shell.read(cx).search.clone());
        let visible =
            |cx: &mut VisualTestContext| cx.update(|_, cx| search.read(cx).caret_visible());
        assert!(visible(cx));
        executor.advance_clock(op_ui::controls::CARET_BLINK + Duration::from_millis(20));
        cx.run_until_parked();
        assert!(!visible(cx), "caret should blink off");
        executor.advance_clock(op_ui::controls::CARET_BLINK);
        cx.run_until_parked();
        assert!(visible(cx), "and on again");
        executor.advance_clock(op_ui::controls::CARET_BLINK);
        cx.run_until_parked();
        cx.simulate_input("d");
        cx.run_until_parked();
        assert!(visible(cx), "typing shows the caret");
    }

    #[test]
    // One range is the point of the test: one contiguous match.
    #[allow(clippy::single_range_in_vec_init)]
    fn scattered_matches_get_weight_but_no_wash() {
        let wash = gpui::red();
        assert_eq!(match_style(&[0..3], wash).background_color, Some(wash));
        assert_eq!(match_style(&[0..1, 4..6], wash).background_color, None);
        assert_eq!(match_style(&[2..3], wash).background_color, None);
        assert!(match_style(&[0..1, 4..6], wash).font_weight.is_some());
    }

    #[test]
    fn breadcrumb_does_not_repeat_a_page_named_like_its_category() {
        assert_eq!(crumb("Network", "Network"), (None, "Network"));
        assert_eq!(crumb("Network", "DNS"), (Some("Network"), "DNS"));
    }

    #[test]
    fn the_search_key_cap_shows_the_real_binding() {
        let (cx, _) = setup("keycap", None, None);
        let label = cx.update(|cx| focus_search_shortcut(cx));
        assert_eq!(label.as_deref(), Some("Ctrl+F"));
        let m = gpui::Modifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(key_label([(m, "left")].into_iter()), "Ctrl+Shift+Left");
        // The label is a binding that really focuses the search box.
        let (mut cx, _) = setup("keycap-focus", None, None);
        let (_shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert!(!in_text_input(cx));
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        assert!(in_text_input(cx), "Ctrl+F focuses the search box");
    }

    fn tile_bounds(cx: &mut VisualTestContext) -> Vec<gpui::Bounds<gpui::Pixels>> {
        const TILES: [&str; 6] = [
            "home-tile-network",
            "home-tile-apps",
            "home-tile-system",
            "home-tile-personal",
            "home-tile-other",
            "home-tile-app",
        ];
        // The selectors above are the category ids, in sidebar order.
        for (sel, c) in TILES.iter().zip(Category::ALL) {
            assert_eq!(*sel, format!("home-tile-{}", c.id()));
        }
        TILES
            .iter()
            .map(|sel| cx.debug_bounds(sel).expect("tile drawn"))
            .collect()
    }

    #[test]
    fn home_tiles_fill_the_width_in_equal_columns() {
        assert_eq!(home_columns(px(1200.)), 3);
        assert_eq!(home_columns(px(760.)), 3);
        assert_eq!(home_columns(px(600.)), 2);
        assert_eq!(home_columns(px(380.)), 1);

        let (mut cx, _) = setup("home-grid", None, None);
        let (_shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        let page = cx.update(|_, cx| cx.theme().spacing.page);
        for (width, columns) in [(1400., 3), (900., 2)] {
            cx.simulate_resize(gpui::size(px(width), px(1400.)));
            cx.run_until_parked();
            let b = tile_bounds(cx);
            // One row holds `columns` tiles, all the same width.
            let first_row = b.iter().filter(|t| t.top() == b[0].top()).count();
            assert_eq!(first_row, columns, "at {width}px");
            for t in &b {
                assert!(
                    (t.size.width - b[0].size.width).abs() < px(1.),
                    "at {width}px: tile widths differ"
                );
            }
            // Together they span the content width: nothing fixed at 300.
            let span = b[columns - 1].right() - b[0].left();
            let content = (px(width) - SIDEBAR_WIDTH - page * 2.).min(HOME_MAX_WIDTH);
            assert!(
                span > content - px(4.),
                "at {width}px: tiles span {span:?} of {content:?}"
            );
        }
    }

    #[test]
    fn the_home_page_fits_the_default_window() {
        // The client area of the default 1120 x 760 window, less the title
        // bar and the frame, rounded down.
        let (w, h) = (1104., 712.);
        let (mut cx, _) = setup("home-fit", None, None);
        let (_shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(w), px(h)));
        cx.run_until_parked();
        let b = tile_bounds(cx);
        assert_eq!(
            b.iter().filter(|t| t.top() == b[0].top()).count(),
            3,
            "three columns"
        );
        for (t, c) in b.iter().zip(Category::ALL) {
            assert!(
                t.bottom() <= px(h) && t.right() <= px(w),
                "the {} tile runs off the window: {t:?}",
                c.id()
            );
        }
    }

    #[test]
    fn a_tile_caps_its_chips_and_the_last_one_opens_the_category() {
        assert_eq!(tile_summary(0, 12), "12 Windows settings");
        assert_eq!(tile_summary(1, 3), "1 page \u{b7} 3 in Windows");
        assert_eq!(tile_summary(4, 30), "4 pages \u{b7} 30 in Windows");

        let (mut cx, _) = setup("home-more", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(1200.), px(1400.)));
        cx.run_until_parked();
        let mut crowded = 0;
        for c in Category::ALL {
            let pages: Vec<_> = registry::pages().filter(|p| p.category == c).collect();
            let drawn = pages
                .iter()
                .filter(|p| {
                    cx.debug_bounds(Box::leak(
                        format!("home-chip-{}", p.id.as_str()).into_boxed_str(),
                    ))
                    .is_some()
                })
                .count();
            let more = cx.debug_bounds(Box::leak(format!("home-more-{}", c.id()).into_boxed_str()));
            if pages.len() > TILE_CHIPS {
                crowded += 1;
                assert_eq!(drawn, TILE_CHIPS - 1, "{}", c.id());
                // The last chip opens the category, once.
                cx.simulate_click(more.expect("more chip").center(), gpui::Modifiers::none());
                cx.run_until_parked();
                assert_eq!(route(&shell, cx), Route::Category(c));
                assert_eq!(
                    shell.read_with(cx, |s, _| s.back.clone()),
                    vec![Route::Home]
                );
                shell.update_in(cx, |s, window, cx| s.navigate(Route::Home, window, cx));
                cx.run_until_parked();
                shell.update(cx, |s, _| s.back.clear());
            } else {
                assert_eq!(drawn, pages.len(), "{}", c.id());
                assert!(more.is_none(), "{}", c.id());
            }
        }
        assert!(crowded > 0, "no category has more than {TILE_CHIPS} pages");
    }

    #[test]
    fn a_press_on_a_chip_released_on_its_tile_opens_nothing() {
        let (mut cx, _) = setup("home-chip-slide", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(1200.), px(1400.)));
        cx.run_until_parked();
        let chip = cx.debug_bounds("home-chip-app.gallery").expect("chip");
        let tile = cx.debug_bounds("home-tile-app").expect("tile");
        // A point of the tile that is not on a chip: beside its badge.
        let off = gpui::point(tile.left() + px(60.), tile.top() + px(30.));
        assert!(tile.contains(&off) && !chip.contains(&off));

        let none = gpui::Modifiers::default();
        cx.simulate_mouse_down(chip.center(), gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(off, gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(off, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        // Neither the chip's page nor the tile's category.
        assert_eq!(route(&shell, cx), Route::Home);
        assert!(cx.update(|_, cx| shell.read(cx).back.is_empty()));

        // The same release point, pressed there too, does open the tile.
        cx.simulate_click(off, none);
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Category(Category::AppSettings));
    }

    #[test]
    fn the_window_frame_is_set_again_only_when_its_look_changes() {
        use op_ui::theme::{Density, ThemeOptions, ThemeRegistry};
        let reg = ThemeRegistry::builtin();
        let look =
            |name: &str, opts: &ThemeOptions| FrameLook::of(&reg.resolve(name, opts).unwrap());
        let dark = ThemeOptions {
            mode: ColorMode::Dark,
            ..Default::default()
        };
        // Density and font size are what the appearance sliders change.
        for density in Density::ALL {
            let opts = ThemeOptions {
                density: Some(density),
                font_size: Some(17.),
                ..dark.clone()
            };
            assert_eq!(look("Glass", &opts), look("Glass", &dark));
        }
        // The mode, the theme and the backdrop do change it.
        let light = ThemeOptions {
            mode: ColorMode::Light,
            ..dark.clone()
        };
        assert_ne!(look("Glass", &light), look("Glass", &dark));
        assert_ne!(look("Graphite", &dark), look("Glass", &dark));
        let opaque = ThemeOptions {
            translucent: false,
            ..dark.clone()
        };
        assert_ne!(look("Glass", &opaque), look("Glass", &dark));
    }

    #[test]
    fn search_results_sit_in_a_card_inside_the_content_column() {
        let (mut cx, _) = setup("results-card", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        // Wider than the content column, and too low for every result.
        cx.simulate_resize(gpui::size(px(1700.), px(520.)));
        cx.run_until_parked();
        cx.simulate_input("e");
        cx.run_until_parked();
        let hits = cx.update(|_, cx| shell.read(cx).hits.len());
        assert!(hits > 8, "{hits} results");
        let card = cx
            .debug_bounds("results-card")
            .expect("the card is painted");
        assert!(card.size.width <= RESULTS_MAX_WIDTH + px(0.5), "{card:?}");
        assert!(
            card.bottom() <= px(520.),
            "the card stays in the window: {card:?}"
        );
        // The selected row, and what says where each row opens, are inside.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        for i in 0..3 {
            let kind = cx
                .debug_bounds(format!("hit-kind-{i}").leak())
                .expect("the row is painted");
            assert!(kind.right() <= card.right(), "{kind:?} in {card:?}");
            assert!(kind.left() >= card.left());
        }
        // The chip is on its row's centre line, with or without a second
        // place named before it.
        let top = cx.debug_bounds("hit-chip-0").unwrap().top();
        for i in 0..8 {
            let chip = cx
                .debug_bounds(format!("hit-chip-{i}").leak())
                .expect("the row is painted");
            let off =
                chip.center().y - (top + RESULT_ROW_HEIGHT * i as f32 + chip.size.height / 2.);
            assert!(off.abs() < px(0.5), "row {i}: {off:?} off centre");
        }

        // A few results: the card is as tall as its rows.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.simulate_input("gallery");
        cx.run_until_parked();
        let hits = cx.update(|_, cx| shell.read(cx).hits.len());
        let card = cx
            .debug_bounds("results-card")
            .expect("the card is painted");
        let rows = RESULT_ROW_HEIGHT * hits as f32;
        assert!(
            (card.size.height - rows).abs() < px(12.),
            "{hits} rows in {:?}",
            card.size.height
        );
        // Nothing to scroll, so no thumb at rest either.
        let overflow = cx.update(|_, cx| {
            let handle = shell.read(cx).results.scroll_handle();
            handle.0.borrow().base_handle.max_offset().y
        });
        assert!(overflow <= px(0.5), "{overflow:?} to scroll though all fit");

        // What says where a row opens is part of the row: a click on it
        // opens the row.
        let kind = cx.debug_bounds("hit-kind-0").unwrap();
        cx.simulate_click(kind.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            route(&shell, cx),
            Route::Page(PageId::new("app.gallery"), None)
        );
    }

    #[test]
    fn a_second_place_stands_beside_the_chip_inside_its_row() {
        let (mut cx, _) = setup("results-also", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(1120.), px(760.)));
        cx.run_until_parked();
        // Settings that Windows offers in two places.
        let mut seen = 0;
        for query in ["mouse", "sound", "power", "date"] {
            cx.simulate_input(query);
            cx.run_until_parked();
            let card = cx
                .debug_bounds("results-card")
                .expect("the card is painted");
            let hits = cx.update(|_, cx| shell.read(cx).hits.len()).min(6);
            for i in 0..hits {
                let Some(also) = cx.debug_bounds(format!("hit-also-{i}").leak()) else {
                    continue;
                };
                seen += 1;
                let chip = cx.debug_bounds(format!("hit-chip-{i}").leak()).unwrap();
                let kind = cx.debug_bounds(format!("hit-kind-{i}").leak()).unwrap();
                // On the chip's line, before it, inside the column.
                assert!((also.center().y - chip.center().y).abs() < px(0.5));
                assert!(also.right() <= chip.left());
                assert!(also.left() >= kind.left());
                // Well inside its own row, so inside the card in the last
                // row too.
                let row_top = card.top() + px(1.) + px(4.) + RESULT_ROW_HEIGHT * i as f32;
                assert!(also.top() >= row_top + px(8.), "{query} row {i}: {also:?}");
                assert!(
                    also.bottom() <= row_top + RESULT_ROW_HEIGHT - px(8.),
                    "{query} row {i}: {also:?}"
                );
            }
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        assert!(seen > 0, "no result names a second place in these searches");
    }

    #[test]
    fn a_start_category_opens_its_view_once() {
        let (mut cx, _) = setup("start-category", None, None);
        cx.update(|cx| cx.set_global(StartCategory(Category::Network)));
        let (shell, vcx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        vcx.run_until_parked();
        assert_eq!(route(&shell, vcx), Route::Category(Category::Network));
        // It was for that window only.
        assert!(vcx.update(|_, cx| cx.try_global::<StartCategory>().is_none()));

        // A start page wins over it.
        let (mut cx, _) = setup("start-category-page", None, None);
        let page = PageId::new("app.gallery");
        cx.update(|cx| cx.set_global(StartCategory(Category::Network)));
        let (shell, vcx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(page),
                    query: None,
                },
                w,
                cx,
            )
        });
        vcx.run_until_parked();
        assert_eq!(route(&shell, vcx), Route::Page(page, None));
        assert!(vcx.update(|_, cx| cx.try_global::<StartCategory>().is_none()));
    }

    #[test]
    fn every_page_has_its_own_glyph() {
        let mut seen = std::collections::HashMap::new();
        for p in registry::pages() {
            // A bare dash is not a picture of anything.
            assert_ne!(p.icon, icons::MINIMIZE, "{}", p.id.as_str());
            // The gallery is a development page; it may share one.
            if p.id.as_str() == "app.gallery" {
                continue;
            }
            assert_ne!(
                p.icon,
                icons::SETTINGS,
                "{} has the generic gear",
                p.id.as_str()
            );
            if let Some(other) = seen.insert(p.icon, p.id) {
                panic!("{} and {} share a glyph", other.as_str(), p.id.as_str());
            }
        }
    }

    #[test]
    fn a_home_chip_opens_its_page_and_not_the_category() {
        let page = PageId::new("app.gallery");
        let (mut cx, _) = setup("home-chip", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(1200.), px(1400.)));
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Home);

        // A real click in the middle of the chip, which sits inside the
        // clickable tile.
        let chip = cx
            .debug_bounds("home-chip-app.gallery")
            .expect("the gallery chip is drawn");
        let tile = cx.debug_bounds("home-tile-app").expect("its tile is drawn");
        assert!(tile.contains(&chip.center()), "the chip is inside the tile");
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Page(page, None));
        // One navigation, not two: the tile did not also open its category.
        let back = cx.update(|_, cx| shell.read(cx).back.clone());
        assert_eq!(back, vec![Route::Home]);

        // The tile itself still opens the category.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Home);
        let tile = cx.debug_bounds("home-tile-app").unwrap();
        cx.simulate_click(
            gpui::point(tile.left() + px(60.), tile.top() + px(30.)),
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Category(Category::AppSettings));
        let back = cx.update(|_, cx| shell.read(cx).back.clone());
        assert_eq!(back, vec![Route::Home]);
    }

    #[test]
    fn a_home_chip_is_a_tab_stop_that_enter_activates() {
        let (mut cx, _) = setup("home-chip-keys", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.simulate_resize(gpui::size(px(1200.), px(1400.)));
        cx.run_until_parked();
        // Tab order from the search box: Home, one item per category, Help,
        // the first tile, then that tile's first chip. (The Back button is
        // disabled on the home page, so it is not a stop.)
        let to_first_tile = 1 + Category::ALL.len() + 1 + 1;
        for _ in 0..to_first_tile {
            cx.simulate_keystrokes("tab");
        }
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(route(&shell, cx), Route::Home, "Tab alone opens nothing");
        // Enter on the chip (a key press is a down and an up) opens the
        // chip's page, and no category.
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        let opened = Some(route(&shell, cx));
        let first = registry::pages()
            .find(|p| p.category == Category::ALL[0])
            .expect("the first category has a page");
        assert_eq!(opened, Some(Route::Page(first.id, None)));
        let back = cx.update(|_, cx| shell.read(cx).back.clone());
        assert_eq!(back, vec![Route::Home]);
    }

    #[test]
    fn duplicate_titles_for_one_page_show_once() {
        let (mut cx, _) = setup("dedupe", None, None);
        let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
        cx.run_until_parked();
        cx.simulate_input("hosts");
        cx.run_until_parked();
        let titles: Vec<&str> =
            cx.update(|_, cx| shell.read(cx).hits.iter().map(|h| h.entry.title).collect());
        let n = titles.iter().filter(|t| **t == "Hosts file").count();
        assert_eq!(n, 1, "{titles:?}");
    }
}
