use super::Button;
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{App, Context, Role, SharedString, Window, div, prelude::*, px};
use std::rc::Rc;
use std::time::Duration;

type UndoFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// A short message, optionally with an Undo action. Every reversible change
/// shows one, so the user can take it back without hunting for it.
#[derive(Clone)]
pub struct Toast {
    pub message: SharedString,
    pub undo: Option<UndoFn>,
    pub duration: Duration,
}

impl Toast {
    pub fn new(message: impl Into<SharedString>) -> Toast {
        Toast {
            message: message.into(),
            undo: None,
            duration: Duration::from_secs(6),
        }
    }

    /// Adds an Undo button that runs `f` and dismisses the toast.
    pub fn with_undo(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Toast {
        self.undo = Some(Rc::new(f));
        self.duration = Duration::from_secs(10);
        self
    }
}

/// The toast stack, bottom centre of the window. Keep one per window,
/// render it as a late child of the `relative()` root, and call
/// [`Toasts::show`].
#[derive(Default)]
pub struct Toasts {
    items: Vec<(u64, Toast)>,
    next: u64,
}

impl Toasts {
    pub fn new() -> Toasts {
        Toasts::default()
    }

    /// Shows a toast; it dismisses itself after its duration.
    pub fn show(&mut self, toast: Toast, cx: &mut Context<Self>) -> u64 {
        let id = self.next;
        self.next += 1;
        let duration = toast.duration;
        self.items.push((id, toast));
        // At most three on screen.
        if self.items.len() > 3 {
            self.items.remove(0);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update(cx, |this, cx| this.dismiss(id, cx)).ok();
        })
        .detach();
        cx.notify();
        id
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.items.retain(|(i, _)| *i != id);
        cx.notify();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The messages on screen, oldest first (for tests and checks).
    pub fn messages(&self) -> Vec<SharedString> {
        self.items.iter().map(|(_, t)| t.message.clone()).collect()
    }
}

impl Render for Toasts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        div()
            .absolute()
            .bottom(t.spacing.xl)
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(t.spacing.s)
            .children(self.items.iter().map(|(id, toast)| {
                let id = *id;
                let undo = toast.undo.clone();
                let entity = cx.entity();
                let entity2 = cx.entity();
                div()
                    .id(("toast", id as usize))
                    .role(Role::Alert)
                    .aria_label(toast.message.clone())
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(t.spacing.m)
                    .min_w(px(320.))
                    .max_w(px(560.))
                    .pl(t.spacing.l)
                    .pr(t.spacing.s)
                    .py(t.spacing.s)
                    .rounded(t.radius.large)
                    .bg(c.surface_raised)
                    .border_1()
                    .border_color(c.border_strong)
                    .shadow(t.raised_shadow())
                    .text_color(c.text)
                    // `min_w_0`: without it a flex child never gets narrower
                    // than its text, so a long message ran out of the toast
                    // (and the window) on one line and pushed the close
                    // button out of reach. With it the text wraps.
                    .child(div().flex_1().min_w_0().child(toast.message.clone()))
                    .when_some(undo, |el, undo| {
                        el.child(
                            Button::new(("toast-undo", id as usize), "Undo")
                                .icon(icons::UNDO)
                                .primary()
                                .on_click(move |_, w, cx| {
                                    undo(w, cx);
                                    entity.update(cx, |this, cx| this.dismiss(id, cx));
                                }),
                        )
                    })
                    .child(
                        Button::icon_only(("toast-close", id as usize), icons::CLOSE, "Dismiss")
                            .subtle()
                            .on_click(move |_, _, cx| {
                                entity2.update(cx, |this, cx| this.dismiss(id, cx))
                            }),
                    )
            }))
    }
}
