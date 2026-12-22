use super::{Badge, focus_ring, has_visible_focus, keyed_focus};
use crate::theme::ActiveThemeExt;
use gpui::{
    App, ClickEvent, ElementId, FontWeight, Hsla, Role, SharedString, Window, div, prelude::*, px,
};
use std::rc::Rc;

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A sidebar navigation item: an icon badge and a label. The selected item
/// has an accent-tinted fill, a solid accent badge and a semibold label
/// (plus an accent bar in themes that ask for one).
#[derive(IntoElement)]
pub struct NavItem {
    id: ElementId,
    icon: Option<&'static str>,
    label: SharedString,
    tint: Option<Hsla>,
    selected: bool,
    on_click: Option<OnClick>,
}

impl NavItem {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> NavItem {
        NavItem {
            id: id.into(),
            icon: None,
            label: label.into(),
            tint: None,
            selected: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }

    /// The colour of the icon badge (a `tint_N` token). The accent if unset.
    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = Some(tint);
        self
    }

    pub fn selected(mut self, s: bool) -> Self {
        self.selected = s;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for NavItem {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let hover = c.subtle_hover;
        let active = c.subtle_active;
        let selected = self.selected;
        let h = t.spacing.row_height;
        let badge = h - px(10.);
        div()
            .id(self.id)
            .track_focus(&focus)
            .role(Role::Tab)
            .aria_label(self.label.clone())
            .aria_selected(selected)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(t.spacing.m)
            .h(h)
            .pl(px(5.))
            .pr(t.spacing.m)
            .rounded(t.radius.medium)
            .cursor_pointer()
            .text_color(c.text)
            .when(selected, |el| {
                el.bg(c.accent_subtle).font_weight(FontWeight::SEMIBOLD)
            })
            .when(!selected, |el| {
                el.hover(move |s| s.bg(hover)).active(move |s| s.bg(active))
            })
            .when(selected && t.effects.selection_bar, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(h / 2. - px(8.))
                        .w(px(3.))
                        .h(px(16.))
                        .rounded(t.radius.small)
                        .bg(c.accent),
                )
            })
            .when_some(self.icon, |el, g| {
                let b = Badge::new(g).size(badge).solid(selected);
                el.child(match self.tint {
                    Some(tint) => b.tint(tint),
                    None => b,
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(self.label),
            )
            .when_some(self.on_click, |el, f| {
                el.on_click(move |e, w, cx| f(e, w, cx))
            })
            .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}
