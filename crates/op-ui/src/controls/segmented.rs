use super::{focus_ring, has_visible_focus, keyed_focus};
use crate::theme::ActiveThemeExt;
use gpui::{
    App, ElementId, FontWeight, KeyDownEvent, Role, SharedString, Window, div, prelude::*, px,
};
use std::rc::Rc;

type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A row of mutually exclusive options (a radio group). One tab stop; Left
/// and Right move the selection, which applies instantly. The options sit
/// on a quiet track; the selected one is a chip raised off it, with a short
/// accent mark under its label (the chip's edge alone is too faint to say
/// which option is on).
#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    label: SharedString,
    options: Vec<SharedString>,
    selected: usize,
    on_select: Option<OnSelect>,
}

impl Segmented {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
    ) -> Segmented {
        Segmented {
            id: id.into(),
            label: label.into(),
            options: options.into_iter().map(Into::into).collect(),
            selected,
            on_select: None,
        }
    }

    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let n = self.options.len();
        let selected = self.selected;
        let on_key = self.on_select.clone();
        let id = self.id.clone();
        // Track padding, and the chip's radius nested inside the track's.
        let inset = px(3.);
        let chip_radius = (t.radius.medium - inset).max(px(0.));
        let clear = gpui::transparent_black();
        let chip_height = t.spacing.control_height - inset * 2. - px(2.);
        // Thinner where the chip is short, so it stays clear of the label.
        let mark_height = if chip_height >= px(24.) {
            px(3.)
        } else {
            px(2.)
        };
        let mark_radius = if t.radius.small > px(0.) {
            mark_height / 2.
        } else {
            px(0.)
        };
        div()
            .id(self.id)
            .track_focus(&focus)
            .role(Role::RadioGroup)
            .aria_label(self.label)
            .relative()
            .flex()
            .flex_none()
            .p(inset)
            .gap(px(2.))
            .rounded(t.radius.medium)
            .bg(c.subtle_hover)
            .border_1()
            .border_color(c.control_border)
            .on_key_down(move |e: &KeyDownEvent, w, cx| {
                let next = match e.keystroke.key.as_str() {
                    "left" | "up" => selected.checked_sub(1),
                    "right" | "down" => (selected + 1 < n).then_some(selected + 1),
                    _ => None,
                };
                if let (Some(i), Some(f)) = (next, on_key.as_ref()) {
                    f(i, w, cx);
                    cx.stop_propagation();
                }
            })
            .children(self.options.into_iter().enumerate().map(|(i, label)| {
                let is_sel = i == selected;
                let f = self.on_select.clone();
                div()
                    .id((SharedString::from(format!("{id:?}")), i))
                    .role(Role::RadioButton)
                    .aria_label(label.clone())
                    .aria_selected(is_sel)
                    .relative()
                    .px(t.spacing.m)
                    .h(chip_height)
                    .flex()
                    .items_center()
                    .rounded(chip_radius)
                    .cursor_pointer()
                    // Every segment has a border so none changes size when
                    // the selection moves; only the chip's is visible.
                    .border_1()
                    .when(is_sel, |el| {
                        el.bg(c.segment)
                            .border_color(c.border_strong)
                            .shadow(t.control_shadow())
                            .text_color(c.text)
                            .font_weight(FontWeight::MEDIUM)
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom(px(1.))
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .w(px(16.))
                                            .h(mark_height)
                                            .rounded(mark_radius)
                                            .bg(c.accent),
                                    ),
                            )
                    })
                    .when(!is_sel, |el| {
                        el.border_color(clear)
                            .text_color(c.text_muted)
                            .hover(|s| s.bg(c.subtle_hover).text_color(c.text))
                    })
                    .on_click(move |_, w, cx| {
                        if let Some(f) = &f {
                            f(i, w, cx);
                        }
                    })
                    .child(label)
            }))
            .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}
