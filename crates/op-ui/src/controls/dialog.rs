use super::{Button, ButtonVariant, Cancel, FocusNext, FocusPrev, icon};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, FocusHandle, Role, SharedString, Window, div,
    prelude::*, px,
};
use std::rc::Rc;

type Handler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A button in a dialog's footer.
pub struct DialogAction {
    id: ElementId,
    label: SharedString,
    variant: ButtonVariant,
    on_click: Handler,
}

impl DialogAction {
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> DialogAction {
        DialogAction {
            id: id.into(),
            label: label.into(),
            variant,
            on_click: Rc::new(on_click),
        }
    }
}

/// A modal dialog over a dimmed window.
///
/// The owner keeps "is it open" in its own state, renders the dialog as the
/// **last child of a `relative()` full-window root** while open, and focuses
/// `focus` when opening it. Esc (the `Cancel` action) calls `on_cancel`.
/// Mouse input to the content underneath is blocked.
///
/// Tab and Shift+Tab stay inside the dialog: focus cycles through its
/// controls and never reaches the page underneath.
///
/// Only irreversible actions get a confirmation; use [`Dialog::confirm`].
#[derive(IntoElement)]
pub struct Dialog {
    focus: FocusHandle,
    title: SharedString,
    body: Vec<AnyElement>,
    warning: Option<SharedString>,
    actions: Vec<DialogAction>,
    on_cancel: Handler,
}

impl Dialog {
    pub fn new(
        focus: &FocusHandle,
        title: impl Into<SharedString>,
        on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Dialog {
        Dialog {
            focus: focus.clone(),
            title: title.into(),
            body: Vec::new(),
            warning: None,
            actions: Vec::new(),
            on_cancel: Rc::new(on_cancel),
        }
    }

    /// The confirmation for an irreversible action: the message, the
    /// "This cannot be undone." warning, a Cancel button, and a danger button
    /// labelled `confirm_label`.
    pub fn confirm(
        focus: &FocusHandle,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Dialog {
        let on_cancel: Handler = Rc::new(on_cancel);
        let cancel = on_cancel.clone();
        let mut d = Dialog {
            on_cancel,
            ..Dialog::new(focus, title, |_, _, _| {})
        };
        d.warning = Some("This cannot be undone.".into());
        d.body.push(div().child(message.into()).into_any_element());
        d.actions.push(DialogAction::new(
            "dialog-cancel",
            "Cancel",
            ButtonVariant::Secondary,
            move |e, w, cx| cancel(e, w, cx),
        ));
        d.actions.push(DialogAction::new(
            "dialog-confirm",
            confirm_label,
            ButtonVariant::Danger,
            on_confirm,
        ));
        d
    }

    pub fn body(mut self, el: impl IntoElement) -> Self {
        self.body.push(el.into_any_element());
        self
    }

    pub fn action(mut self, a: DialogAction) -> Self {
        self.actions.push(a);
        self
    }
}

impl RenderOnce for Dialog {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let cancel = self.on_cancel.clone();
        let backdrop_cancel = self.on_cancel.clone();
        let (trap_next, trap_prev) = (self.focus.clone(), self.focus.clone());
        div()
            .id("dialog-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(c.scrim)
            .on_click(move |e, w, cx| backdrop_cancel(e, w, cx))
            .child(
                div()
                    .id("dialog")
                    .key_context("Dialog")
                    .track_focus(&self.focus)
                    .role(Role::AlertDialog)
                    .aria_label(self.title.clone())
                    .on_action(move |_: &Cancel, w, cx| cancel(&ClickEvent::default(), w, cx))
                    .on_action(move |_: &FocusNext, w, cx| cycle_focus(&trap_next, true, w, cx))
                    .on_action(move |_: &FocusPrev, w, cx| cycle_focus(&trap_prev, false, w, cx))
                    // Clicks inside the panel must not reach the scrim.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .w(px(440.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .rounded(t.radius.large)
                    .bg(c.surface_raised)
                    .border_1()
                    .border_color(c.border_strong)
                    .shadow(t.raised_shadow())
                    .text_color(c.text)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.spacing.m)
                            .p(t.spacing.xl)
                            .child(
                                div()
                                    .id("dialog-title")
                                    .role(Role::Heading)
                                    .text_size(t.font.subtitle)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(self.title),
                            )
                            .children(self.body)
                            .when_some(self.warning, |el, w| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(t.spacing.s)
                                        .text_color(c.danger)
                                        .child(icon(icons::WARNING, cx))
                                        .child(w),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(t.spacing.s)
                            .p(t.spacing.l)
                            .rounded_b(t.radius.large)
                            .bg(c.surface)
                            .border_t_1()
                            .border_color(c.divider)
                            .children(self.actions.into_iter().map(|a| {
                                let f = a.on_click.clone();
                                Button::new(a.id, a.label)
                                    .variant(a.variant)
                                    .on_click(move |e, w, cx| f(e, w, cx))
                            })),
                    ),
            )
    }
}

/// Moves focus to the next (or previous) tab stop inside `container`,
/// wrapping around, so focus never leaves it. The window's tab order is a
/// cycle, so stepping until focus lands inside again finds the next stop
/// inside; the bound only matters for a container with no tab stops, which
/// keeps focus on the container itself.
pub(crate) fn cycle_focus(
    container: &FocusHandle,
    forward: bool,
    window: &mut Window,
    cx: &mut App,
) {
    for _ in 0..1024 {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if container.contains_focused(window, cx) && !container.is_focused(window) {
            return;
        }
    }
    window.focus(container, cx);
}
