use super::{Badge, Tooltip, focus_ring, has_visible_focus, icon, keyed_focus};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, Role, SharedString, Stateful, Window, div,
    prelude::*, px, relative,
};
use std::rc::Rc;

/// A rounded, slightly raised surface grouping related rows. Children stack
/// vertically with dividers between them, inset to the row padding.
#[derive(IntoElement)]
pub struct Card {
    id: Option<ElementId>,
    children: Vec<AnyElement>,
    padded: bool,
    footer: Option<AnyElement>,
}

impl Card {
    pub fn new() -> Card {
        Card {
            id: None,
            children: Vec::new(),
            padded: false,
            footer: None,
        }
    }

    /// A last row under the card's content, edge to edge below a divider
    /// whether or not the card is padded: where a [`LinkRow`] goes.
    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    /// An id, so a page can scroll to this card as an anchor.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Pad the content (for free-form content rather than setting rows).
    pub fn padded(mut self) -> Self {
        self.padded = true;
        self
    }
}

impl Default for Card {
    fn default() -> Self {
        Card::new()
    }
}

impl ParentElement for Card {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for Card {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let divider = t.colors.divider;
        let n = self.children.len();
        let padded = self.padded;
        let has_footer = self.footer.is_some();
        let gutter = t.spacing.l;
        let rule = move || div().mx(gutter).h(px(1.)).bg(divider);
        let content = div()
            .flex()
            .flex_col()
            .w_full()
            .when(padded, |el| el.p(t.spacing.l).gap(t.spacing.m))
            .children(
                self.children
                    .into_iter()
                    .enumerate()
                    .map(move |(i, child)| {
                        // The divider is the last pixel row of each child
                        // but the last, shorter than the card by the row
                        // padding on both sides.
                        div()
                            .child(child)
                            .when(!padded && i + 1 < n, |el| el.child(rule()))
                    }),
            );
        let card = div()
            .flex()
            .flex_col()
            .w_full()
            .rounded(t.radius.large)
            .bg(t.colors.surface)
            .border_1()
            .border_color(t.colors.border)
            .shadow(t.card_shadow())
            .child(content)
            .when(has_footer && n > 0, |el| el.child(rule()))
            .children(self.footer);
        match self.id {
            Some(id) => {
                // (Tests find a card by its id.)
                let name = id.to_string();
                div()
                    .id(id)
                    .debug_selector(move || name)
                    .w_full()
                    .child(card)
                    .into_any_element()
            }
            None => card.into_any_element(),
        }
    }
}

/// One setting: title, optional description and icon, and a trailing
/// control. Clicking the row does nothing by itself; the control is the
/// interactive part.
#[derive(IntoElement)]
pub struct SettingRow {
    id: Option<ElementId>,
    icon: Option<&'static str>,
    badge: Option<Hsla>,
    title: SharedString,
    description: Option<SharedString>,
    control: Option<AnyElement>,
    indent: bool,
    value: Option<SharedString>,
    mono: bool,
    one_line: bool,
}

impl SettingRow {
    pub fn new(title: impl Into<SharedString>) -> SettingRow {
        SettingRow {
            id: None,
            icon: None,
            badge: None,
            title: title.into(),
            description: None,
            control: None,
            indent: false,
            value: None,
            mono: false,
            one_line: false,
        }
    }

    /// Keeps the description on one line, cut with an ellipsis, with the
    /// whole text in a tooltip: for a list of rows whose descriptions vary
    /// in length (a command line, a path), so every row is one height.
    pub fn one_line(mut self) -> Self {
        self.one_line = true;
        self
    }

    /// Keeps the icon column free in a row without an icon, so its title
    /// starts where the titles of its card's rows with an icon start.
    pub fn indent(mut self) -> Self {
        self.indent = true;
        self
    }

    /// [`indent`](Self::indent) when `on`: for a card whose row with an
    /// icon is only there some of the time.
    pub fn indent_if(mut self, on: bool) -> Self {
        self.indent = on;
        self
    }

    /// A read-only value ("192.0.2.10", "Up to date"): the title is the
    /// label on the left, the value sits on the right in the normal text
    /// colour, before the control (a copy button, say). A value too long
    /// for the row is cut with an ellipsis and shown whole in a tooltip.
    pub fn value(mut self, text: impl Into<SharedString>) -> Self {
        self.value = Some(text.into());
        self
    }

    /// Shows the value in the monospace font: addresses and identifiers.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// An id, so search results can scroll to this row as an anchor.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }

    /// Draws the icon inside a badge of this tint (a `tint_N` token)
    /// instead of as a plain glyph.
    pub fn badge(mut self, tint: Hsla) -> Self {
        self.badge = Some(tint);
        self
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let has_value = self.value.is_some();
        let text = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(t.spacing.xs)
            // With a value the label keeps its own width (up to half the
            // row) and the value takes the rest.
            .when(has_value, |el| el.flex_none().max_w(relative(0.5)))
            .when(!has_value, |el| el.flex_1())
            .child(div().text_color(t.colors.text).child(self.title.clone()))
            // An empty description takes no line: the title of such a row
            // sits in the middle, as in a row without one.
            .when_some(self.description.filter(|d| !d.is_empty()), |el, d| {
                let line = div()
                    .id("description")
                    .text_size(t.font.caption)
                    .text_color(t.colors.text_muted);
                el.child(if self.one_line {
                    // A short description fits; a tooltip would only
                    // repeat it.
                    let long = d.chars().count() > 40;
                    line.truncate()
                        .when(long, |el| el.tooltip(Tooltip::text(d.clone())))
                        .child(d)
                } else {
                    line.child(d)
                })
            });
        let id = self
            .id
            .unwrap_or_else(|| ElementId::Name(self.title.clone()));
        let hover = t.colors.subtle_hover;
        let badge = self.badge;
        div()
            .id(id)
            .role(Role::Group)
            .aria_label(self.title)
            .group("setting-row")
            .relative()
            .flex()
            .items_center()
            .gap(t.spacing.l)
            .min_h(t.spacing.row_height + t.spacing.l)
            .px(t.spacing.l)
            .py(t.spacing.m)
            // The hover fill is an inset rounded shape behind the content,
            // so it never pokes out of the card's rounded corners and the
            // row's layout stays what it was.
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .bottom(px(3.))
                    .left(px(4.))
                    .right(px(4.))
                    .rounded(t.radius.medium)
                    .group_hover("setting-row", move |s| s.bg(hover)),
            )
            .when_some(self.icon, |el, g| match badge {
                Some(tint) => el.child(Badge::new(g).size(px(32.)).tint(tint)),
                // A box as wide as the glyph is tall, so every plain icon
                // (and `indent`) takes the same column.
                None => el.child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_center()
                        .w(icon_column(&t))
                        .child(
                            icon(g, cx)
                                .text_size(t.font.subtitle)
                                .line_height(t.font.subtitle)
                                .text_color(t.colors.text_muted),
                        ),
                ),
            })
            .when(self.icon.is_none() && self.indent, |el| {
                el.child(div().flex_none().w(icon_column(&t)))
            })
            .child(text)
            .when_some(self.value, |el, v| {
                let mono = self.mono;
                // Short values need no tooltip; it would only repeat them.
                let long = v.chars().count() > 24;
                el.child(
                    div()
                        .id("value")
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .justify_end()
                        .text_color(t.colors.text)
                        .when(mono, |el| el.font_family(t.font.mono.clone()))
                        .when(long, |el| el.tooltip(Tooltip::text(v.clone())))
                        .child(div().min_w_0().truncate().child(v)),
                )
            })
            .when_some(self.control, |el, c| el.child(div().flex_none().child(c)))
    }
}

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The width of a row's icon column.
fn icon_column(t: &crate::Theme) -> gpui::Pixels {
    t.font.subtitle
}

/// A row that opens something elsewhere ("Sound settings in Windows"): the
/// label on the left, the external-link glyph on the right, the whole row
/// one button. It goes last in the card it belongs to (see
/// [`Card::footer`]), so the link reads as part of that card instead of
/// floating between two.
#[derive(IntoElement)]
pub struct LinkRow {
    id: ElementId,
    label: SharedString,
    description: Option<SharedString>,
    indent: bool,
    on_click: Option<OnClick>,
}

impl LinkRow {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> LinkRow {
        LinkRow {
            id: id.into(),
            label: label.into(),
            description: None,
            indent: false,
            on_click: None,
        }
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// Keeps the icon column free (see [`SettingRow::indent`]).
    pub fn indent(mut self) -> Self {
        self.indent = true;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for LinkRow {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let hover = c.subtle_hover;
        div()
            .id(self.id)
            .track_focus(&focus)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .group("link-row")
            .relative()
            .flex()
            .items_center()
            .gap(t.spacing.l)
            .min_h(t.spacing.row_height + t.spacing.s)
            .px(t.spacing.l)
            .py(t.spacing.s)
            .cursor_pointer()
            // The same inset hover shape as a setting row.
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .bottom(px(3.))
                    .left(px(4.))
                    .right(px(4.))
                    .rounded(t.radius.medium)
                    .group_hover("link-row", move |s| s.bg(hover)),
            )
            .when(self.indent, |el| {
                el.child(div().flex_none().w(icon_column(&t)))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(t.spacing.xs)
                    .child(div().text_color(c.text).child(self.label))
                    .when_some(self.description, |el, d| {
                        el.child(
                            div()
                                .text_size(t.font.caption)
                                .text_color(c.text_muted)
                                .child(d),
                        )
                    }),
            )
            .child(icon(icons::OPEN_EXTERNAL, cx).text_color(c.text_muted))
            .when_some(self.on_click, |el, f| {
                el.on_click(move |e, window, cx| f(e, window, cx))
            })
            // The ring is drawn inside the row: the row is the last thing
            // in its card, and a ring around it would hang out of the card.
            .when(ring, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .bottom(px(6.))
                        .left(px(7.))
                        .right(px(7.))
                        .child(focus_ring(t.radius.medium, cx)),
                )
            })
    }
}

/// A small heading above a group of cards.
pub fn section_header(text: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let t = cx.theme();
    let text = text.into();
    div()
        .id(ElementId::Name(text.clone()))
        .role(Role::Heading)
        .pt(t.spacing.l)
        .pb(t.spacing.s)
        .pl(t.spacing.xs)
        .text_color(t.colors.text)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}
