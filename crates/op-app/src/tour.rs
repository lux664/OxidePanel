//! The welcome tour: four small cards over the window, shown once on the
//! first plain start and again from the Help page.
//!
//! **Never twice, never in a loop.** "Seen" is written to the settings file
//! before the first card shows, and the cards show only if that worked: a
//! settings folder that cannot be written means no tour, not one at every
//! start. Skipping therefore counts as seen.

use crate::pages::appearance::{mode_control, set_theme};
use crate::redirect::{self, cpl};
use crate::shell::{close_dialog, show_dialog};
use crate::state::GlobalState;
use gpui::{AnyWindowHandle, App, Div, FocusHandle, SharedString, Window, div, prelude::*, px};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Badge, ButtonVariant, Dialog, DialogAction, Segmented};
use op_ui::icons;
use std::cell::Cell;
use std::rc::Rc;

struct Card {
    glyph: &'static str,
    title: &'static str,
    text: &'static str,
}

const CARDS: [Card; 4] = [
    Card {
        glyph: icons::SEARCH,
        title: "Find any setting",
        text: "Just start typing. The arrow keys pick a result and Enter opens it. Settings \
               without a page here open in Windows.",
    },
    Card {
        glyph: icons::UNDO,
        title: "Changes apply at once",
        text: "Most can be undone, right after the change or later in Undo history. Uninstalling \
               an app or forgetting a saved network cannot, so OxidePanel asks first.",
    },
    Card {
        glyph: icons::LOCK,
        title: "One administrator prompt",
        text: "Windows asks for permission when you first change a setting for the whole PC, then \
               not again until you quit OxidePanel. It says “Unknown publisher” because \
               OxidePanel is not signed yet. A portable copy cannot change these settings.",
    },
    Card {
        glyph: icons::PALETTE,
        title: "Pick a look",
        text: "Try them: the window changes at once. Graphite and Console are always dark. You \
               find this again on the Appearance page.",
    },
];

/// How many cards there are (`--tour <card>` takes 1 to this).
pub const STEPS: usize = CARDS.len();

const THEMES: [&str; 3] = ["Glass", "Graphite", "Console"];

/// Shows the tour from card `first` (0 is the first).
pub fn show(first: usize, window: &mut Window, cx: &mut App) {
    let step = Rc::new(Cell::new(first.min(STEPS - 1)));
    show_dialog(move |focus, _, cx| dialog(&step, focus, cx), window, cx);
}

/// The first start: shows the tour if it was never seen. `plain`: nothing on
/// the command line asked for a page, a search, a category or a view-only
/// window.
///
/// A redirected Control Panel start can come without any argument
/// (`oxide-redirect` opens the home page that way), so it looks like a plain
/// one. While this account's redirect is on, or cannot be read, there is no
/// tour, and it is not marked as seen.
pub fn on_start(plain: bool, window: AnyWindowHandle, cx: &mut App) {
    let state = cx.global::<GlobalState>().0.clone();
    let s = state.read(cx);
    // A settings file that could not be read is never written over from here.
    if !plain || s.settings.tour_seen || s.settings_error.is_some() {
        return;
    }
    let registry = redirect::current_backend().cpl;
    let redirected = cx.background_executor().spawn(async move {
        !registry.read().is_ok_and(|r| {
            matches!(
                cpl::classify(&r, None),
                cpl::CplKind::Off | cpl::CplKind::NotOurs
            )
        })
    });
    cx.spawn(async move |cx| {
        if redirected.await {
            return;
        }
        let saved = cx.update(|cx| state.update(cx, |s, cx| s.mark_tour_seen(cx)));
        if saved.await {
            window.update(cx, |_, window, cx| show(0, window, cx)).ok();
        }
    })
    .detach();
}

fn dialog(step: &Rc<Cell<usize>>, focus: &FocusHandle, cx: &App) -> Dialog {
    let at = step.get();
    let card = &CARDS[at];
    let last = at + 1 == STEPS;
    let go = |to: usize| {
        let (step, focus) = (step.clone(), focus.clone());
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            step.set(to);
            // The first card has no Back: focus on that button would be
            // lost, and Esc with it.
            if to == 0 {
                window.focus(&focus, cx);
            }
            window.refresh();
        }
    };
    let mut d = Dialog::new(focus, card.title, |_, window, cx| close_dialog(window, cx))
        .body(body(card, cx))
        .when(last, |d| d.body(look(cx)))
        .body(progress(at, cx));
    if !last {
        d = d.action(DialogAction::new(
            "tour-skip",
            "Skip",
            ButtonVariant::Subtle,
            |_, window, cx| close_dialog(window, cx),
        ));
    }
    if at > 0 {
        d = d.action(DialogAction::new(
            "tour-back",
            "Back",
            ButtonVariant::Secondary,
            go(at - 1),
        ));
    }
    // One id for Next and Done, so the keyboard stays on it from card to
    // card.
    if last {
        d.action(DialogAction::new(
            "tour-next",
            "Done",
            ButtonVariant::Primary,
            |_, window, cx| close_dialog(window, cx),
        ))
    } else {
        d.action(DialogAction::new(
            "tour-next",
            "Next",
            ButtonVariant::Primary,
            go(at + 1),
        ))
    }
}

fn body(card: &Card, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .debug_selector(|| "tour-card".into())
        .flex()
        .gap(t.spacing.m)
        .child(Badge::new(card.glyph).size(px(40.)))
        .child(div().flex_1().min_w_0().child(card.text))
}

/// Theme and mode, as on the Appearance page: applied live, saved, undoable.
fn look(cx: &App) -> Div {
    let t = cx.theme();
    let current = cx
        .global::<GlobalState>()
        .0
        .read(cx)
        .theme_name()
        .to_string();
    // A theme file of the user's own selects none of the three.
    let selected = THEMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(&current))
        .unwrap_or(THEMES.len());
    let row = |label: &'static str, control: Segmented| {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(t.spacing.m)
            .child(label)
            .child(control)
    };
    div()
        .flex()
        .flex_col()
        .gap(t.spacing.s)
        .child(row(
            "Theme",
            Segmented::new("tour-theme", "Theme", THEMES, selected)
                .on_select(|i, _, cx| set_theme(THEMES[i], cx)),
        ))
        .child(row("Mode", mode_control("tour-mode", cx)))
}

/// "Step 2 of 4", with a dot for each card.
fn progress(at: usize, cx: &App) -> Div {
    let t = cx.theme();
    let c = &t.colors;
    div()
        .debug_selector(move || format!("tour-step-{}", at + 1))
        .flex()
        .items_center()
        .gap(t.spacing.s)
        .text_size(t.font.caption)
        .text_color(c.text_muted)
        .children((0..STEPS).map(|i| {
            div()
                .size(px(6.))
                .rounded_full()
                .bg(if i == at { c.accent } else { c.border_strong })
        }))
        .child(SharedString::from(format!("Step {} of {STEPS}", at + 1)))
}

#[cfg(test)]
mod tests;
