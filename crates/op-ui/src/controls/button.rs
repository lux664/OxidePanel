use super::{Tooltip, focus_ring, has_visible_focus, icon, keyed_focus};
use crate::theme::ActiveThemeExt;
use gpui::{App, ClickEvent, ElementId, Role, SharedString, Window, div, prelude::*, px};
use std::rc::Rc;

/// How prominent a button is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// The one main action: accent fill.
    Primary,
    /// Everything else: neutral fill and border.
    #[default]
    Secondary,
    /// No fill until hovered (toolbars, titlebar).
    Subtle,
    /// Destructive actions in confirmations.
    Danger,
}

type OnClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A push button. Enter and Space activate it when focused.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    variant: ButtonVariant,
    disabled: bool,
    aria_label: Option<SharedString>,
    small: bool,
    danger_text: bool,
    tooltip: Option<SharedString>,
    on_click: Option<OnClick>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
        Button {
            id: id.into(),
            label: Some(label.into()),
            icon: None,
            variant: ButtonVariant::default(),
            disabled: false,
            aria_label: None,
            small: false,
            danger_text: false,
            tooltip: None,
            on_click: None,
        }
    }

    /// An icon-only button; `label` becomes its accessible name.
    pub fn icon_only(
        id: impl Into<ElementId>,
        glyph: &'static str,
        label: impl Into<SharedString>,
    ) -> Button {
        Button {
            label: None,
            icon: Some(glyph),
            aria_label: Some(label.into()),
            ..Button::new(id, "")
        }
    }

    pub fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }

    pub fn variant(mut self, v: ButtonVariant) -> Self {
        self.variant = v;
        self
    }

    pub fn primary(self) -> Self {
        self.variant(ButtonVariant::Primary)
    }

    pub fn subtle(self) -> Self {
        self.variant(ButtonVariant::Subtle)
    }

    pub fn danger(self) -> Self {
        self.variant(ButtonVariant::Danger)
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// A lower button for an action inside a row ("Edit", "Copy"), so it
    /// does not make the row taller than its neighbours.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Draws the label and icon in the `danger` colour, outlined and
    /// without a fill: a destructive action that is one of several in a
    /// row ("Delete"). The filled [`Button::danger`] is for the one
    /// destructive answer of a confirmation.
    pub fn danger_text(mut self) -> Self {
        self.danger_text = true;
        self
    }

    /// The accessible name, when it should say more than the label ("Copy
    /// IPv4 address" for a button labelled "Copy").
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// A tooltip. An icon-only button should have one: it is the only
    /// visible text saying what the button does.
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(self.id.clone(), window, cx);
        let ring = has_visible_focus(&focus, window);
        let t = cx.theme().clone();
        let c = &t.colors;
        let clear = gpui::transparent_black();
        let (bg, hover, active, fg, border): (gpui::Background, _, _, _, _) = match self.variant {
            ButtonVariant::Primary => (
                c.accent.into(),
                c.accent_hover,
                c.accent_active,
                c.text_on_accent,
                c.accent,
            ),
            ButtonVariant::Secondary => (
                c.control.into(),
                c.control_hover,
                c.control_active,
                c.text,
                c.control_border,
            ),
            ButtonVariant::Subtle => (clear.into(), c.subtle_hover, c.subtle_active, c.text, clear),
            ButtonVariant::Danger => (
                c.danger_fill.into(),
                c.danger_hover,
                c.danger_hover,
                crate::theme::color::on_color(c.danger_fill),
                c.danger_fill,
            ),
        };
        let label = self
            .aria_label
            .clone()
            .or(self.label.clone())
            .unwrap_or_default();
        let icon_only = self.label.is_none();
        // An icon-only button says what it does in a tooltip: its name is
        // the only text it has.
        let tooltip = self
            .tooltip
            .or_else(|| (icon_only && !label.is_empty()).then(|| label.clone()));
        // Filled buttons sit a little above the surface; the neutral and
        // subtle ones stay quiet.
        let filled = matches!(self.variant, ButtonVariant::Primary | ButtonVariant::Danger);
        let strong = match self.variant {
            ButtonVariant::Secondary => c.border_strong,
            _ => border,
        };
        let quiet = matches!(
            self.variant,
            ButtonVariant::Secondary | ButtonVariant::Subtle
        );
        // A danger label has no fill under it in any state: the danger
        // colour is only readable (4.5:1) on the ground itself. Its
        // outline is a quieter danger tint, and the full colour when
        // hovered or pressed.
        let danger_label = self.danger_text && quiet;
        let (bg, hover, active, fg, border, strong) = if danger_label {
            (
                clear.into(),
                clear,
                clear,
                c.danger,
                t.danger_outline(),
                c.danger,
            )
        } else {
            (bg, hover, active, fg, border, strong)
        };
        let (height, pad, size) = if self.small {
            (
                (t.spacing.control_height - px(6.)).max(px(22.)),
                t.spacing.m,
                t.font.caption,
            )
        } else {
            (t.spacing.control_height, t.spacing.l, t.font.body)
        };
        let mut el = div()
            .id(self.id)
            .track_focus(&focus.tab_stop(!self.disabled))
            .role(Role::Button)
            .aria_label(label)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(t.spacing.s)
            .h(height)
            .when(icon_only, |el| el.w(height))
            .when(!icon_only, |el| el.px(pad))
            .rounded(t.radius.medium)
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(size)
            .when(filled, |el| el.font_weight(gpui::FontWeight::MEDIUM))
            .when_some(self.icon, |el, g| {
                el.child(icon(g, cx).text_size(size).line_height(size))
            })
            .when_some(self.label, |el, l| el.child(l))
            .when_some(tooltip, |el, text| el.tooltip(Tooltip::text(text)));
        if self.disabled {
            // Faded: no pointer, no hover.
            el = el.opacity(0.4);
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover).border_color(strong))
                .active(move |s| s.bg(active));
            if let Some(f) = self.on_click {
                el = el.on_click(move |e, w, cx| f(e, w, cx));
            }
        }
        el.when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}
