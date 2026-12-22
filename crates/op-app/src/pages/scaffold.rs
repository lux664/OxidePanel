//! Shared page layout: a title, then a scrolling column of sections. Using
//! it keeps every page's spacing, width and anchor scrolling consistent.

use super::help;
use crate::{registry, shell};
use gpui::{
    AnyElement, App, Div, ElementId, Entity, Pixels, ScrollHandle, SharedString, Stateful, Window,
    div, prelude::*, px,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, ListState, Scrollbar, SearchBox, SettingRow, TextInput};
use op_ui::icons;

/// `--scroll-y <pixels>` (with `--view-only` only): a capture window shows
/// its page scrolled this far down, so a screenshot can reach what lies
/// below the first screen. 0 = off. A window somebody can use never has it:
/// `main` refuses the flag without `--view-only`.
pub static CAPTURE_SCROLL_Y: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Holds a capture window's page at [`CAPTURE_SCROLL_Y`]. Called on every
/// render: the first frames are shorter than the loaded page, and GPUI
/// clamps the offset to what the content allows.
fn hold_capture_scroll(scroll: &ScrollHandle) {
    let y = CAPTURE_SCROLL_Y.load(std::sync::atomic::Ordering::Relaxed);
    if y > 0 {
        scroll.set_offset(gpui::point(px(0.), -px(y as f32)));
    }
}

/// The widest a settings page grows.
const PAGE_MAX_WIDTH: Pixels = px(1000.);

/// The longest line of a page description: about 80 characters, so it
/// reads as a sentence and not as a banner across the window.
const DESCRIPTION_MAX_WIDTH: Pixels = px(640.);

fn title_line(title: SharedString, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .items_center()
        .gap(t.spacing.s)
        .child(
            div()
                .min_w_0()
                .text_size(t.font.title)
                .line_height(t.font.title * 1.2)
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(t.colors.text)
                .child(title),
        )
        .child(HelpButton)
}

/// The "?" beside a page's title: opens Help on that page's topics. Nothing
/// on a page without topics, on a category, or on Help itself.
///
/// A component of its own because it asks the shell which page is showing:
/// that works when it is laid out, not while the shell still builds its
/// view (a category's header).
#[derive(IntoElement)]
struct HelpButton;

impl RenderOnce for HelpButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let page = shell::current_page(cx)
            .filter(|id| *id != help::ID && help::has_topics(*id))
            .and_then(registry::page);
        div().flex_none().children(page.map(|p| {
            Button::icon_only("page-help", icons::HELP, format!("Help for {}", p.title))
                .subtle()
                .small()
                .on_click(move |_, window, cx| shell::open_help(p.id, window, cx))
        }))
    }
}

fn description_line(text: &'static str, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .max_w(DESCRIPTION_MAX_WIDTH)
        .text_color(t.colors.text_muted)
        .child(text)
}

/// The page title and an optional one-line description.
pub fn header(title: impl Into<SharedString>, description: Option<&'static str>, cx: &App) -> Div {
    let t = cx.theme();
    // Little space of its own below: the first section's heading brings
    // its own, and that is the same on every page.
    div()
        .flex()
        .flex_col()
        .gap(t.spacing.s)
        .pb(t.spacing.s)
        .child(title_line(title.into(), cx))
        .when_some(description, |el, d| el.child(description_line(d, cx)))
}

/// The page title and description with page-wide actions (Refresh, "Open
/// in Windows") at the top right. The actions share a row with the title
/// only: the description runs below at its full width, however many
/// actions there are. Children added to the result (a banner, say) go
/// below, full width; add them after `.pb_0()`, so a banner is as far from
/// the first heading as a card is from the next one.
pub fn header_with_actions(
    title: impl Into<SharedString>,
    description: Option<&'static str>,
    actions: impl IntoElement,
    cx: &App,
) -> Div {
    let t = cx.theme();
    // The same space under it as under the plain header, so the first
    // section starts at one height on every page. A banner added below the
    // title row gets a little more room above than a line of text would.
    div()
        .flex()
        .flex_col()
        .gap(t.spacing.m)
        .pb(t.spacing.s)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(t.spacing.s)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(t.spacing.m)
                        .child(title_line(title.into(), cx).flex_1().min_w_0())
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(t.spacing.s)
                                .child(actions),
                        ),
                )
                .when_some(description, |el, d| el.child(description_line(d, cx))),
        )
}

/// Links to the matching Windows pages ("More mouse options in Windows"),
/// placed directly under the card they belong to. The house style is
/// left-aligned, in one row that wraps: pass subtle buttons with the
/// open-external icon. (A button in a plain `div` stretches to the full
/// width and its label looks centred; this row keeps every page alike.)
pub fn link_row(links: impl IntoIterator<Item = impl IntoElement>, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(t.spacing.s)
        .pt(t.spacing.xs)
        .children(links)
}

/// The width of the label column of a [`form_row`].
pub const FORM_LABEL_WIDTH: Pixels = px(110.);

/// One field of a form inside a card ("Address" and its text field): the
/// label in a fixed column, the field taking the rest of the card's width,
/// the row as tall as a setting row. Put what belongs under the fields
/// (an error, the button) in [`form_tail`], so it starts where they do.
pub fn form_row(label: &'static str, field: impl IntoElement, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .items_center()
        .gap(t.spacing.m)
        .min_h(t.spacing.row_height + t.spacing.l)
        .child(
            div()
                .flex_none()
                .w(FORM_LABEL_WIDTH)
                .text_color(t.colors.text_muted)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(field))
}

/// A line under the fields of a form, starting at the fields' left edge.
pub fn form_tail(content: impl IntoElement, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .items_center()
        .pl(FORM_LABEL_WIDTH + t.spacing.m)
        .child(content)
}

/// A row that says what state a card's subject is in when there is nothing
/// to list ("No devices are paired", "Reading…"): a glyph, the sentence
/// and, if it helps, a second line. It is a row of a card, usually above
/// that card's link to Windows, so the page keeps its shape while empty.
pub fn state_row(
    glyph: &'static str,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
) -> SettingRow {
    let row = SettingRow::new(title).icon(glyph);
    match detail {
        Some(d) => row.description(d),
        None => row,
    }
}

/// The strip at the top of a list card: the filter field, how many rows
/// there are, and whatever narrows the list further (a segmented filter).
/// All three are one control height, so they sit on one line.
pub fn toolbar(
    filter: &Entity<TextInput>,
    status: impl Into<SharedString>,
    extra: Option<AnyElement>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(t.spacing.m)
        .gap_y(t.spacing.s)
        .child(
            div()
                .flex_1()
                .min_w(px(180.))
                .child(SearchBox::new(filter).compact()),
        )
        .child(
            div()
                .flex_none()
                .text_size(t.font.caption)
                .text_color(t.colors.text_muted)
                .child(status.into()),
        )
        .children(extra.map(|e| div().flex_none().child(e)))
}

/// A card for picking one of many (a time zone, a country): the search
/// field across the top as its first row, a rule, then `rows` rows of
/// `body` (a `virtual_list` over `list`, or a sentence when there is
/// nothing to show) scrolling inside the card. Give the list
/// `.px(t.spacing.xs).py(t.spacing.xs)` and build its rows with
/// `list_row`: their text then starts where the card's text starts, and
/// their hover fill stays clear of the card's edge.
pub fn pick_card(
    search: &Entity<TextInput>,
    list: &ListState,
    body: impl IntoElement,
    rows: f32,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let c = &t.colors;
    div()
        .flex()
        .flex_col()
        .rounded(t.radius.large)
        .bg(c.surface)
        .border_1()
        .border_color(c.border)
        .shadow(t.card_shadow())
        .child(
            div()
                .px(t.spacing.l)
                .py(t.spacing.m)
                .child(SearchBox::new(search).compact()),
        )
        .child(div().flex_none().mx(t.spacing.l).h(px(1.)).bg(c.divider))
        .child(
            div()
                .relative()
                .h(t.spacing.row_height * rows + t.spacing.xs * 2.)
                .overflow_hidden()
                .child(body)
                .child(Scrollbar::uniform("pick-bar", list.scroll_handle()).visible_at_rest()),
        )
}

/// A sentence in place of a [`pick_card`]'s rows.
pub fn pick_note(text: impl Into<SharedString>, color: gpui::Hsla, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .px(t.spacing.l)
        .py(t.spacing.m)
        .text_color(color)
        .child(text.into())
}

/// A card holding a list or a table under its toolbar: the strip, any
/// notes (a read error), a rule, then `body` filling the rest of the
/// card's height. Give it a table set to embedded, or rows of your own.
pub fn list_card(
    strip: impl IntoElement,
    notes: impl IntoIterator<Item = AnyElement>,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let c = &t.colors;
    div()
        .flex()
        .flex_col()
        .size_full()
        .min_h_0()
        .rounded(t.radius.large)
        .bg(c.surface)
        .border_1()
        .border_color(c.border)
        .shadow(t.card_shadow())
        .child(
            div()
                .flex_none()
                .px(t.spacing.l)
                .pt(t.spacing.m)
                .pb(t.spacing.m)
                .child(strip),
        )
        .children(
            notes
                .into_iter()
                .map(|n| div().flex_none().px(t.spacing.l).pb(t.spacing.m).child(n)),
        )
        .child(div().flex_none().mx(t.spacing.l).h(px(1.)).bg(c.divider))
        .child(div().flex_1().min_h_0().child(body))
}

/// The least height the main part of a [`fill_body`] page keeps (the
/// footer included): a toolbar, a table header, a handful of rows and the
/// card for the selected row.
const FILL_MIN_MAIN: Pixels = px(420.);

/// A page whose main part (a table) takes the height the window has left:
/// `header` on top, `main` filling, `footer` (what is selected in the
/// table) pinned under it, so the table scrolls inside itself and the
/// footer is on screen without scrolling the page. Only when the window is
/// too low for [`FILL_MIN_MAIN`] does the page scroll as a whole.
///
/// `slack` is the table's left-over height ([`Table::slack`]): it is kept
/// free under the footer, so the card ends under its last whole row.
pub fn fill_body(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    header: AnyElement,
    main: AnyElement,
    footer: Option<AnyElement>,
    slack: Pixels,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    let id = id.into();
    hold_capture_scroll(scroll);
    let column = div()
        .flex()
        .flex_col()
        .flex_grow_1()
        .flex_shrink_0()
        .gap(t.spacing.s)
        .w_full()
        .max_w(PAGE_MAX_WIDTH)
        .child(div().flex_none().child(header))
        // This part's height is what the window has left, whatever the
        // slack is: the table measures against it.
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap(t.spacing.s)
                .min_h(FILL_MIN_MAIN)
                .pb(slack)
                .child(div().flex().flex_col().flex_1().min_h_0().child(main))
                .children(footer.map(|f| {
                    div()
                        .debug_selector(|| "fill-footer".into())
                        .flex_none()
                        .child(f)
                })),
        );
    let content = div()
        .id("scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .px(t.spacing.page)
        .pb(t.spacing.page)
        .child(column);
    div()
        .id(id.clone())
        .relative()
        .size_full()
        .child(content)
        .child(Scrollbar::new(id, scroll))
}

/// The scrolling page body. `sections` are direct children of the scroll
/// container, so `scroll.scroll_to_item(i)` brings section `i` into view;
/// map anchors to section indices with [`anchor_index`]. A thin overlay
/// scrollbar shows on the right edge while the pointer is over the page or
/// it scrolls.
pub fn body(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    sections: Vec<AnyElement>,
    cx: &App,
) -> Stateful<Div> {
    body_wide(id, scroll, sections, PAGE_MAX_WIDTH, cx)
}

/// [`body`] for a page whose sections can be absent (a PC without a
/// battery has no battery section). `None` keeps its place among the
/// scroll container's children, so the indices anchors name stay put, but
/// takes no room: not even the gap that separates two sections.
pub fn body_sparse(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    sections: Vec<Option<AnyElement>>,
    cx: &App,
) -> Stateful<Div> {
    body_of(id, scroll, sections, PAGE_MAX_WIDTH, cx)
}

/// [`body`] with its own width limit, for a page that is a grid rather
/// than a column of settings (the home page).
pub fn body_wide(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    sections: Vec<AnyElement>,
    max_width: Pixels,
    cx: &App,
) -> Stateful<Div> {
    let sections = sections.into_iter().map(Some).collect();
    body_of(id, scroll, sections, max_width, cx)
}

fn body_of(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    sections: Vec<Option<AnyElement>>,
    max_width: Pixels,
    cx: &App,
) -> Stateful<Div> {
    let t = cx.theme();
    let id = id.into();
    hold_capture_scroll(scroll);
    let gap = t.spacing.s;
    let content = div()
        .id("scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .gap(gap)
        .px(t.spacing.page)
        .pb(t.spacing.page)
        .children(sections.into_iter().map(|s| match s {
            Some(s) => div().w_full().max_w(max_width).flex_none().child(s),
            // Nothing to show: give back the one gap it would add.
            None => div().w_full().flex_none().mt(-gap),
        }));
    div()
        .id(id.clone())
        .relative()
        .size_full()
        .child(content)
        .child(Scrollbar::new(id, scroll))
}

/// The section index for an anchor, given `(anchor, index)` pairs.
pub fn anchor_index(map: &[(&str, usize)], anchor: Option<&str>) -> Option<usize> {
    let a = anchor?;
    map.iter().find(|(k, _)| *k == a).map(|(_, i)| *i)
}
