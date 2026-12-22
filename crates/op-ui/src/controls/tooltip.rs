use crate::theme::ActiveThemeExt;
use gpui::{AnyView, App, Context, SharedString, Window, div, prelude::*};

/// A text tooltip. Attach with
/// `.tooltip(Tooltip::text("Opens Windows Settings"))` on any element with
/// an id.
pub struct Tooltip {
    text: SharedString,
}

impl Tooltip {
    pub fn text(
        text: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let text = text.into();
        move |_, cx| cx.new(|_| Tooltip { text: text.clone() }).into()
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        div()
            .max_w(gpui::px(320.))
            .px(t.spacing.s + gpui::px(2.))
            .py(t.spacing.xs + gpui::px(1.))
            .rounded(t.radius.medium)
            .bg(t.colors.surface_raised)
            .border_1()
            .border_color(t.colors.border_strong)
            .shadow(t.hover_shadow())
            .text_size(t.font.caption)
            .text_color(t.colors.text)
            .font_family(t.font.family.clone())
            .child(self.text.clone())
    }
}
