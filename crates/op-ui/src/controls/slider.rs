use super::{focus_ring, has_visible_focus, keyed_focus};
use crate::theme::ActiveThemeExt;
use gpui::{
    App, Bounds, ElementId, KeyDownEvent, KeyUpEvent, MouseButton, Pixels, Role, SharedString,
    Window, canvas, div, prelude::*, px,
};
use std::cell::Cell;
use std::rc::Rc;

type OnChange = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// A horizontal slider. Left/Right step, PageUp/PageDown step by ten,
/// Home/End jump to the ends; clicking or dragging on the track sets the
/// value.
///
/// Two callbacks:
/// - [`Slider::on_change`] fires live, for every step of a drag and every
///   key press (including key repeat): update what the user sees.
/// - [`Slider::on_commit`] fires once when an adjustment ends: on mouse
///   release after a click or drag, and on key release after one or more
///   steps (a held key commits once, when let go). Write to the system and
///   record the change here, instead of debouncing `on_change` with a timer.
#[derive(IntoElement)]
pub struct Slider {
    id: ElementId,
    label: SharedString,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    on_change: Option<OnChange>,
    on_commit: Option<OnChange>,
}

/// Keys that adjust a slider.
fn step_for(key: &str, value: f32, min: f32, max: f32, step: f32) -> Option<f32> {
    Some(match key {
        "left" | "down" => value - step,
        "right" | "up" => value + step,
        "pageup" => value + step * 10.0,
        "pagedown" => value - step * 10.0,
        "home" => min,
        "end" => max,
        _ => return None,
    })
}

impl Slider {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        value: f32,
        min: f32,
        max: f32,
    ) -> Slider {
        Slider {
            id: id.into(),
            label: label.into(),
            value,
            min,
            max: max.max(min),
            step: 1.0,
            on_change: None,
            on_commit: None,
        }
    }

    /// Called once with the final value when a drag, click or key
    /// adjustment ends. See the type's documentation.
    pub fn on_commit(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_commit = Some(Rc::new(f));
        self
    }

    pub fn step(mut self, step: f32) -> Self {
        self.step = step.max(f32::EPSILON);
        self
    }

    pub fn on_change(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

/// Snaps `v` to the step grid inside `[min, max]`.
pub(crate) fn snap(v: f32, min: f32, max: f32, step: f32) -> f32 {
    let s = ((v - min) / step).round() * step + min;
    s.clamp(min, max)
}

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let (min, max, step, value) = (self.min, self.max, self.step, self.value);
        let frac = if max > min {
            (value - min) / (max - min)
        } else {
            0.0
        };
        let width = px(160.);
        let thumb = px(20.);
        // Track bounds from the last paint, for mouse positioning.
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = window
            .use_keyed_state(
                (SharedString::from(format!("{:?}-bounds", self.id)), 0usize),
                cx,
                |_, _| Rc::new(Cell::new(None)),
            )
            .read(cx)
            .clone();
        let value_at = {
            let bounds = bounds.clone();
            move |x: Pixels| -> Option<f32> {
                let b = bounds.get()?;
                let f = ((x - b.left()) / b.size.width).clamp(0.0, 1.0);
                Some(snap(min + f * (max - min), min, max, step))
            }
        };
        // The value of an adjustment in progress (a drag or held keys),
        // committed when it ends.
        let pending: Rc<Cell<Option<f32>>> = window
            .use_keyed_state(
                (SharedString::from(format!("{:?}-pending", self.id)), 0usize),
                cx,
                |_, _| Rc::new(Cell::new(None)),
            )
            .read(cx)
            .clone();
        let on_key = self.on_change.clone();
        let on_down = self.on_change.clone();
        let on_move = self.on_change.clone();
        let value_at_move = value_at.clone();
        let (pending_key, pending_down, pending_move) =
            (pending.clone(), pending.clone(), pending.clone());
        let (pending_key_up, pending_up, pending_up_out) =
            (pending.clone(), pending.clone(), pending);
        let (commit_key, commit_up, commit_up_out) = (
            self.on_commit.clone(),
            self.on_commit.clone(),
            self.on_commit.clone(),
        );
        div()
            .id(self.id)
            .track_focus(&focus)
            .role(Role::Slider)
            .aria_label(self.label)
            .aria_numeric_value(value as f64)
            .aria_min_numeric_value(min as f64)
            .aria_max_numeric_value(max as f64)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w(width)
            .h(t.spacing.control_height)
            .cursor_pointer()
            .on_key_down(move |e: &KeyDownEvent, w, cx| {
                // While keys repeat, step from the latest value, not the one
                // this frame was rendered with.
                let from = pending_key.get().unwrap_or(value);
                let Some(next) = step_for(e.keystroke.key.as_str(), from, min, max, step) else {
                    return;
                };
                let v = snap(next, min, max, step);
                pending_key.set(Some(v));
                if let Some(f) = &on_key {
                    f(v, w, cx);
                }
                cx.stop_propagation();
            })
            .on_key_up(move |e: &KeyUpEvent, w, cx| {
                if step_for(e.keystroke.key.as_str(), value, min, max, step).is_none() {
                    return;
                }
                if let Some(v) = pending_key_up.take()
                    && let Some(f) = &commit_key
                {
                    f(v, w, cx);
                }
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Left, move |e, w, cx| {
                if let Some(v) = value_at(e.position.x) {
                    pending_down.set(Some(v));
                    if let Some(f) = &on_down {
                        f(v, w, cx);
                    }
                }
            })
            .on_mouse_move(move |e, w, cx| {
                if e.pressed_button == Some(MouseButton::Left)
                    && pending_move.get().is_some()
                    && let Some(v) = value_at_move(e.position.x)
                    && pending_move.get() != Some(v)
                {
                    pending_move.set(Some(v));
                    if let Some(f) = &on_move {
                        f(v, w, cx);
                    }
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, w, cx| {
                if let Some(v) = pending_up.take()
                    && let Some(f) = &commit_up
                {
                    f(v, w, cx);
                }
            })
            // A drag released outside the slider still ends the adjustment.
            .on_mouse_up_out(MouseButton::Left, move |_, w, cx| {
                if let Some(v) = pending_up_out.take()
                    && let Some(f) = &commit_up_out
                {
                    f(v, w, cx);
                }
            })
            .child(
                div()
                    .debug_selector(|| "slider-track".into())
                    .relative()
                    .w_full()
                    .h(px(4.))
                    .rounded(t.radius.small.min(px(2.)))
                    .bg(c.outline)
                    .child(
                        canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .h_full()
                            .w(width * frac)
                            .rounded(t.radius.small.min(px(2.)))
                            .bg(t.colors.accent),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(2.) - thumb / 2.)
                            .left(width * frac - thumb / 2.)
                            .size(thumb)
                            // Round where the theme is round, square where
                            // it is square.
                            .rounded(if t.radius.medium > px(0.) {
                                thumb / 2.
                            } else {
                                px(0.)
                            })
                            .bg(c.surface_raised)
                            .border_1()
                            .border_color(c.border_strong)
                            .shadow(t.knob_shadow())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .size(px(10.))
                                    .rounded(t.radius.small.min(px(5.)))
                                    .bg(c.accent),
                            ),
                    ),
            )
            .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::snap;

    #[test]
    fn snapping() {
        assert_eq!(snap(4.4, 0.0, 10.0, 1.0), 4.0);
        assert_eq!(snap(4.6, 0.0, 10.0, 1.0), 5.0);
        assert_eq!(snap(-3.0, 0.0, 10.0, 1.0), 0.0);
        assert_eq!(snap(13.0, 0.0, 10.0, 5.0), 10.0);
        assert_eq!(snap(7.0, 2.0, 12.0, 5.0), 7.0);
    }
}
