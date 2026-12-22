use super::Badge;
use crate::icons;
use crate::theme::ActiveThemeExt;
use gpui::{App, Hsla, Role, SharedString, Window, div, prelude::*, px};

/// How serious a [`Banner`] is: it sets the icon and the tint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Info,
    Success,
    Warning,
    Error,
}

/// A full-width message above the content it is about: a tinted fill and
/// border from the status colour, the status icon in a badge, and the text
/// in the normal text colour (status colours are too saturated for reading
/// a sentence). An info banner is neutral, with the accent in its badge
/// only. The text wraps; the banner grows in height instead of clipping.
///
/// ```ignore
/// Banner::warning("Changing adapters needs the administrator helper.")
/// ```
#[derive(IntoElement)]
pub struct Banner {
    kind: BannerKind,
    title: Option<SharedString>,
    text: SharedString,
}

impl Banner {
    pub fn new(kind: BannerKind, text: impl Into<SharedString>) -> Banner {
        Banner {
            kind,
            title: None,
            text: text.into(),
        }
    }

    pub fn info(text: impl Into<SharedString>) -> Banner {
        Banner::new(BannerKind::Info, text)
    }

    pub fn success(text: impl Into<SharedString>) -> Banner {
        Banner::new(BannerKind::Success, text)
    }

    pub fn warning(text: impl Into<SharedString>) -> Banner {
        Banner::new(BannerKind::Warning, text)
    }

    pub fn error(text: impl Into<SharedString>) -> Banner {
        Banner::new(BannerKind::Error, text)
    }

    /// A short bold lead-in shown before the text.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }
}

impl RenderOnce for Banner {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let (status, glyph): (Hsla, &'static str) = match self.kind {
            BannerKind::Info => (c.accent, icons::INFO),
            BannerKind::Success => (c.success, icons::CHECK),
            BannerKind::Warning => (c.warning, icons::WARNING),
            BannerKind::Error => (c.danger, icons::WARNING),
        };
        let label = match &self.title {
            Some(title) => SharedString::from(format!("{title}. {}", self.text)),
            None => self.text.clone(),
        };
        // An info banner is neutral: the accent is in its badge only.
        let (fill, border) = match self.kind {
            BannerKind::Info => (c.subtle_hover, c.border_strong),
            _ => (t.status_fill(status), t.status_border(status)),
        };
        let badge = px(26.);
        let line = t.font.body * 1.4;
        div()
            .id("banner")
            .role(Role::Alert)
            .aria_label(label)
            .flex()
            .items_start()
            .gap(t.spacing.m)
            .w_full()
            .min_w_0()
            .pl(t.spacing.m)
            .pr(t.spacing.l)
            .py(t.spacing.s + px(2.))
            .rounded(t.radius.large)
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(c.text)
            .child(Badge::new(glyph).size(badge).tint(status))
            .child(
                // `min_w_0` lets the text box shrink to the banner, so the
                // text wraps instead of running past the edge. The padding
                // centres the first line on the badge.
                div()
                    .flex_1()
                    .min_w_0()
                    .pt(((badge - line) / 2.).max(px(0.)))
                    .line_height(line)
                    .when_some(self.title, |el, title| {
                        el.child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    })
                    .child(div().w_full().child(self.text)),
            )
    }
}
