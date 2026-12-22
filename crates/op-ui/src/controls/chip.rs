use super::{focus_ring, has_visible_focus, icon, keyed_focus};
use crate::theme::ActiveThemeExt;
use gpui::{
    App, ClickEvent, Div, ElementId, FontWeight, Hsla, Pixels, Role, SharedString, Window, div,
    prelude::*, px,
};
use std::rc::Rc;

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// An icon in a small rounded square: the glyph in a tint on a low-alpha
/// fill of the same tint, or (`solid`) on-accent on the accent.
#[derive(IntoElement)]
pub struct Badge {
    glyph: &'static str,
    tint: Option<Hsla>,
    size: Pixels,
    solid: bool,
}

impl Badge {
    /// A 28 px badge in the accent colour.
    pub fn new(glyph: &'static str) -> Badge {
        Badge {
            glyph,
            tint: None,
            size: px(28.),
            solid: false,
        }
    }

    /// The glyph colour; the fill is the same colour at low alpha. Use a
    /// `tint_N` token (`Theme::tint`) or a status colour.
    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = Some(tint);
        self
    }

    /// The side of the square.
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Solid accent fill with an on-accent glyph (the selected item).
    pub fn solid(mut self, solid: bool) -> Self {
        self.solid = solid;
        self
    }
}

impl RenderOnce for Badge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let tint = self.tint.unwrap_or(c.accent);
        let radius = if self.size >= px(34.) {
            t.radius.medium
        } else {
            t.radius.small
        };
        let glyph = px((f32::from(self.size) * 0.5).round().max(12.));
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(self.size)
            .rounded(radius)
            .when(self.solid, |el| {
                el.bg(c.accent).text_color(c.text_on_accent)
            })
            .when(!self.solid, |el| el.bg(t.tint_fill(tint)).text_color(tint))
            .child(icon(self.glyph, cx).text_size(glyph).line_height(glyph))
    }
}

/// A small pill. [`Chip::new`] is a quiet label ("opens in Windows",
/// "412 settings"); [`Chip::button`] is a compact button that is a tab stop
/// with a focus ring.
#[derive(IntoElement)]
pub struct Chip {
    id: Option<ElementId>,
    label: SharedString,
    icon: Option<&'static str>,
    tint: Option<Hsla>,
    aria_label: Option<SharedString>,
    on_click: Option<OnClick>,
}

impl Chip {
    /// A static label chip.
    pub fn new(label: impl Into<SharedString>) -> Chip {
        Chip {
            id: None,
            label: label.into(),
            icon: None,
            tint: None,
            aria_label: None,
            on_click: None,
        }
    }

    /// A clickable chip. Enter and Space activate it when focused. Its
    /// click does not reach an enclosing clickable element (a chip inside a
    /// tile opens the chip's target, not the tile's).
    pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Chip {
        Chip {
            id: Some(id.into()),
            ..Chip::new(label)
        }
    }

    pub fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }

    /// Colours the icon (the label keeps the text colour).
    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = Some(tint);
        self
    }

    /// The accessible name, if it should say more than the label.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Chip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let h = (t.spacing.control_height - px(6.)).max(px(22.));
        // A pill where the theme is round, square where it is square.
        let radius = if t.radius.large < h / 2. {
            t.radius.large
        } else {
            h / 2.
        };
        let icon_color = self.tint.unwrap_or(c.text_muted);
        let content = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(t.spacing.xs + px(2.))
            .h(h)
            .px(t.spacing.s + px(2.))
            .rounded(radius)
            .text_size(t.font.caption)
            .line_height(h - px(2.))
            .whitespace_nowrap()
            .when_some(self.icon, |el, g| {
                el.child(
                    icon(g, cx)
                        .text_size(t.font.caption)
                        .line_height(t.font.caption)
                        .text_color(icon_color),
                )
            })
            .child(self.label.clone());
        let Some(id) = self.id else {
            return content
                .bg(c.subtle_hover)
                .text_color(c.text_muted)
                .into_any_element();
        };
        let focus = keyed_focus(id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let (hover, active, strong) = (c.control_hover, c.control_active, c.border_strong);
        let on_click = self.on_click;
        let press_focus = focus.clone();
        content
            .id(id)
            .track_focus(&focus)
            // A press that starts on the chip belongs to the chip. Without
            // this an enclosing clickable (a home tile) is armed by the
            // same press, and releasing over it, off the chip, clicks it.
            // Stopping the press here also skips the automatic focus on
            // mouse-down, so the chip takes focus itself.
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                window.focus(&press_focus, cx);
                cx.stop_propagation();
            })
            .role(Role::Button)
            .aria_label(self.aria_label.unwrap_or(self.label))
            .bg(c.control)
            .border_1()
            .border_color(c.control_border)
            .text_color(c.text)
            .cursor_pointer()
            .hover(move |s| s.bg(hover).border_color(strong))
            .active(move |s| s.bg(active))
            .on_click(move |e, window, cx| {
                // The chip handles the click; an enclosing tile must not.
                cx.stop_propagation();
                if let Some(f) = &on_click {
                    f(e, window, cx);
                }
            })
            .when(ring, |el| el.child(focus_ring(radius, cx)))
            .into_any_element()
    }
}

/// A key cap: a keyboard key or shortcut drawn as a small key ("Ctrl+F",
/// "Enter"). Decoration only; say the shortcut in text too where it matters.
pub fn key_cap(label: impl Into<SharedString>, cx: &App) -> Div {
    let t = cx.theme();
    let c = &t.colors;
    let h = px(20.);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(h)
        .min_w(h)
        .px(px(6.))
        .rounded(t.radius.small)
        .bg(c.control)
        .border_1()
        .border_color(c.control_border)
        .text_size(t.font.caption)
        .line_height(h - px(2.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(c.text_muted)
        .whitespace_nowrap()
        .child(label.into())
}
