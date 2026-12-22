use super::{Button, TextInput, focus_ring, has_visible_focus, icon, key_cap};
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{App, Entity, Focusable, SharedString, Window, div, prelude::*, px};

/// A search field: magnifier, a bare [`TextInput`], and at the right edge a
/// clear button when there is text or, when empty, a key cap naming the
/// shortcut that focuses it. The owner creates the input with
/// `TextInput::new(cx).bare()` and subscribes to its events.
#[derive(IntoElement)]
pub struct SearchBox {
    input: Entity<TextInput>,
    shortcut: Option<SharedString>,
    compact: bool,
}

impl SearchBox {
    pub fn new(input: &Entity<TextInput>) -> SearchBox {
        SearchBox {
            input: input.clone(),
            shortcut: None,
            compact: false,
        }
    }

    /// As tall as a button or a segmented control and as round as a text
    /// field: the filter field of a list's toolbar.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    /// The shortcut that focuses this box, shown as a key cap while the box
    /// is empty ("Ctrl+F"). Pass the real binding; this only draws it.
    pub fn shortcut(mut self, label: impl Into<SharedString>) -> Self {
        self.shortcut = Some(label.into());
        self
    }
}

impl RenderOnce for SearchBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let focus = self.input.focus_handle(cx);
        let focused = focus.is_focused(window);
        let ring = has_visible_focus(&focus, window);
        let has_text = !self.input.read(cx).text().is_empty();
        let input = self.input.clone();
        let h = if self.compact {
            t.spacing.control_height
        } else {
            t.spacing.control_height + px(6.)
        };
        // Rounder than other fields: a pill where the theme is round. The
        // compact one is a field among other controls and matches them.
        let radius = if self.compact {
            t.radius.medium
        } else if t.radius.large < h / 2. {
            t.radius.large
        } else {
            h / 2.
        };
        div()
            .relative()
            .flex()
            .items_center()
            .gap(t.spacing.s)
            .w_full()
            .h(h)
            .pl(t.spacing.m)
            .pr(t.spacing.xs + px(2.))
            .rounded(radius)
            .bg(c.input)
            .border_1()
            .border_color(if focused { c.accent } else { c.outline })
            .text_color(if focused { c.accent } else { c.text_muted })
            .child(icon(icons::SEARCH, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(c.text)
                    .child(self.input),
            )
            .when(has_text, |el| {
                el.child(
                    Button::icon_only("search-clear", icons::CLOSE, "Clear search")
                        .subtle()
                        .on_click(move |_, window, cx| {
                            input.update(cx, |i, cx| i.set_text("", cx));
                            let f = input.focus_handle(cx);
                            window.focus(&f, cx);
                        }),
                )
            })
            .when(!has_text, |el| {
                el.when_some(self.shortcut, |el, s| {
                    el.child(div().pr(t.spacing.xs).child(key_cap(s, cx)))
                })
            })
            .when(ring, |el| el.child(focus_ring(radius, cx)))
    }
}
