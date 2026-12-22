use super::{focus_ring, has_visible_focus, icon, keyed_focus};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{App, ElementId, Role, SharedString, Toggled, Window, div, prelude::*, px};
use std::rc::Rc;

type OnChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// An on/off switch. Space or Enter flips it. Changes apply instantly, so a
/// toggle never needs a confirmation.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    on: bool,
    label: SharedString,
    show_state_text: bool,
    disabled: bool,
    on_change: Option<OnChange>,
}

impl Toggle {
    /// `label` is the accessible name (the setting row shows the visible one).
    pub fn new(id: impl Into<ElementId>, on: bool, label: impl Into<SharedString>) -> Toggle {
        Toggle {
            id: id.into(),
            on,
            label: label.into(),
            show_state_text: true,
            disabled: false,
            on_change: None,
        }
    }

    /// Hide the "On"/"Off" text next to the switch.
    pub fn without_state_text(mut self) -> Self {
        self.show_state_text = false;
        self
    }

    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }

    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let (w, h) = (px(44.), px(24.));
        let knob = if self.on { px(16.) } else { px(12.) };
        let pad = (h - knob) / 2. - px(1.);
        // A pill and a round knob where the theme is round; a square track
        // and knob where it has no corners (Console).
        let round = t.radius.small > px(0.);
        let corner = |side: gpui::Pixels| if round { side / 2. } else { px(0.) };
        let track = div()
            .relative()
            .flex_none()
            .w(w)
            .h(h)
            .rounded(corner(h))
            .border_1()
            .when(self.on, |el| el.bg(c.accent).border_color(c.accent))
            .when(!self.on, |el| el.bg(c.control).border_color(c.outline))
            .child(
                div()
                    .absolute()
                    .top(pad)
                    .left(if self.on {
                        w - knob - pad - px(2.)
                    } else {
                        pad + px(1.)
                    })
                    .size(knob)
                    .rounded(corner(knob))
                    .when(self.on, |el| {
                        el.bg(c.text_on_accent).shadow(t.control_shadow())
                    })
                    .when(!self.on, |el| el.bg(c.text_muted)),
            )
            .when(ring, |el| el.child(focus_ring(corner(h), cx)));
        let on = self.on;
        let mut el = div()
            .id(self.id)
            .track_focus(&focus.tab_stop(!self.disabled))
            .role(Role::Switch)
            .aria_label(self.label)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex()
            .items_center()
            .gap(t.spacing.m)
            .text_color(c.text)
            .when(self.show_state_text, |el| {
                el.child(div().min_w(px(24.)).child(if on { "On" } else { "Off" }))
            })
            .child(track);
        if self.disabled {
            el = el.opacity(0.45);
        } else {
            el = el.cursor_pointer();
            if let Some(f) = self.on_change {
                el = el.on_click(move |_, w, cx| f(!on, w, cx));
            }
        }
        el
    }
}

/// A checkbox with a visible label. Space or Enter toggles it.
#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    checked: bool,
    label: SharedString,
    disabled: bool,
    on_change: Option<OnChange>,
}

impl Checkbox {
    pub fn new(
        id: impl Into<ElementId>,
        checked: bool,
        label: impl Into<SharedString>,
    ) -> Checkbox {
        Checkbox {
            id: id.into(),
            checked,
            label: label.into(),
            disabled: false,
            on_change: None,
        }
    }

    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }

    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let size = px(20.);
        let checked = self.checked;
        let mut el = div()
            .id(self.id)
            .track_focus(&focus.tab_stop(!self.disabled))
            .role(Role::CheckBox)
            .aria_label(self.label.clone())
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .items_center()
            .gap(t.spacing.s)
            .text_color(c.text)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(size)
                    .rounded(t.radius.small)
                    .border_1()
                    .when(checked, |el| {
                        el.bg(c.accent)
                            .border_color(c.accent)
                            .text_color(c.text_on_accent)
                            .child(icon(icons::CHECK, cx).text_size(px(12.)))
                    })
                    .when(!checked, |el| el.bg(c.control).border_color(c.outline))
                    .when(ring, |el| el.child(focus_ring(t.radius.small, cx))),
            )
            .child(self.label);
        if self.disabled {
            el = el.opacity(0.45);
        } else {
            el = el.cursor_pointer();
            if let Some(f) = self.on_change {
                el = el.on_click(move |_, w, cx| f(!checked, w, cx));
            }
        }
        el
    }
}
