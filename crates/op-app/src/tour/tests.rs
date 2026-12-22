use super::*;
use crate::redirect::cpl::CplRegistry;
use crate::settings::{AppSettings, DataDir};
use crate::shell::{Route, Shell, Start};
use crate::test_support::setup;
use gpui::{Entity, TestAppContext, VisualTestContext};

const STEP: [&str; 4] = ["tour-step-1", "tour-step-2", "tour-step-3", "tour-step-4"];

/// The card on screen (1 to 4), if any.
fn card(cx: &mut VisualTestContext) -> Option<usize> {
    cx.run_until_parked();
    (0..STEPS)
        .find(|i| cx.debug_bounds(STEP[*i]).is_some())
        .map(|i| i + 1)
}

fn press(key: &'static str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
    cx.run_until_parked();
}

/// A window with an empty settings folder of its own.
fn open<'a>(name: &str, cx: &'a mut TestAppContext) -> (Entity<Shell>, &'a mut VisualTestContext) {
    let dir = std::env::temp_dir().join(format!("oxidepanel-tour-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = cx.update(|cx| cx.global::<GlobalState>().0.clone());
    state.update(cx, |s, _| s.data_dir = DataDir::at(dir));
    let (shell, cx) = cx.add_window_view(|w, cx| Shell::new(Start::default(), w, cx));
    cx.simulate_resize(gpui::size(px(1120.), px(760.)));
    cx.run_until_parked();
    (shell, cx)
}

fn start(plain: bool, cx: &mut VisualTestContext) {
    let window = cx.update(|w, _| w.window_handle());
    cx.update(|_, cx| on_start(plain, window, cx));
}

fn data_dir(cx: &mut VisualTestContext) -> DataDir {
    cx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).data_dir.clone())
}

fn seen(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).settings.tour_seen)
}

#[test]
fn it_shows_on_the_first_plain_start_only_and_skipping_counts() {
    let (mut cx, _) = setup("tour-once", None, None);
    let (_, cx) = open("once", &mut cx);
    // A start with --page, --query, --category or --view-only.
    start(false, cx);
    assert_eq!(card(cx), None);
    assert!(!seen(cx));

    start(true, cx);
    assert_eq!(card(cx), Some(1));
    // Saved before it is answered: closing the program now is enough.
    let dir = data_dir(cx);
    let (saved, error) = AppSettings::load(&dir);
    assert!(saved.tour_seen && error.is_none());

    cx.simulate_keystrokes("escape");
    assert_eq!(card(cx), None);
    start(true, cx);
    assert_eq!(card(cx), None, "not a second time");
    std::fs::remove_dir_all(dir.root()).unwrap();
}

#[test]
fn it_does_not_show_when_it_could_not_be_remembered() {
    let (mut cx, _) = setup("tour-readonly", None, None);
    let (_, cx) = open("readonly", &mut cx);
    let state = cx.update(|_, cx| cx.global::<GlobalState>().0.clone());
    // A file stands where the settings folder should be.
    let dir = data_dir(cx);
    std::fs::write(dir.root(), "").unwrap();
    start(true, cx);
    assert_eq!(card(cx), None);
    assert!(!seen(cx), "a later save must not say it was shown");
    std::fs::remove_file(dir.root()).unwrap();

    // A settings file that could not be read stays as it is.
    state.update(cx, |s, _| {
        s.settings_error = Some("settings.toml: broken".into());
    });
    start(true, cx);
    assert_eq!(card(cx), None);
    assert!(!dir.settings_file().exists());
}

#[test]
fn it_stays_away_while_control_panel_items_open_here() {
    let (mut cx, _) = setup("tour-redirect", None, None);
    let (_, cx) = open("redirect", &mut cx);
    let cpl = crate::redirect::fakes().0;
    let stub = r"C:\Program Files\OxidePanel\oxide-redirect.exe";
    cpl.write(&cpl::command_for(stub)).unwrap();
    start(true, cx);
    assert_eq!(card(cx), None);
    assert!(!seen(cx), "it may still show once the redirect is off");
}

#[test]
fn the_keyboard_walks_the_cards_and_stays_inside() {
    let (mut cx, _) = setup("tour-keys", None, None);
    let (shell, cx) = open("keys", &mut cx);
    cx.update(|w, cx| show(0, w, cx));
    assert_eq!(card(cx), Some(1));
    // Neither the search box, Help nor typing gets out of it.
    for key in ["ctrl-f", "f1", "alt-left", "x"] {
        cx.simulate_keystrokes(key);
        assert_eq!(card(cx), Some(1), "{key}");
        assert_eq!(cx.update(|_, cx| shell.read(cx).route()), Route::Home);
    }
    // Skip, Next; then Next keeps the focus from card to card.
    press("tab", cx);
    press("tab", cx);
    press("enter", cx);
    assert_eq!(card(cx), Some(2));
    press("enter", cx);
    assert_eq!(card(cx), Some(3));
    // Back to the first card, whose Back button is gone: Esc still works.
    press("shift-tab", cx);
    press("enter", cx);
    assert_eq!(card(cx), Some(2));
    press("enter", cx);
    assert_eq!(card(cx), Some(1));
    // Tab goes round: Skip, Next, Skip.
    for _ in 0..3 {
        press("tab", cx);
    }
    press("enter", cx);
    assert_eq!(card(cx), None, "Skip closes it");

    cx.update(|w, cx| show(0, w, cx));
    assert_eq!(card(cx), Some(1));
    press("shift-tab", cx);
    for n in 2..=4 {
        press("enter", cx);
        assert_eq!(card(cx), Some(n));
    }
    press("enter", cx);
    assert_eq!(card(cx), None, "Done closes it");
}

#[test]
fn the_first_card_after_back_still_answers_esc() {
    let (mut cx, _) = setup("tour-back", None, None);
    let (_, cx) = open("back", &mut cx);
    cx.update(|w, cx| show(1, w, cx));
    assert_eq!(card(cx), Some(2));
    // Skip, Back.
    press("tab", cx);
    press("tab", cx);
    press("enter", cx);
    assert_eq!(card(cx), Some(1));
    cx.simulate_keystrokes("escape");
    assert_eq!(card(cx), None);
}

#[test]
fn the_last_card_changes_the_look_at_once() {
    let (mut cx, _) = setup("tour-look", None, None);
    let (_, cx) = open("look", &mut cx);
    cx.update(|w, cx| show(9, w, cx));
    assert_eq!(card(cx), Some(4), "past the end is the last card");
    let look = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let s = &cx.global::<GlobalState>().0.read(cx).settings;
            (s.theme.clone(), s.mode)
        })
    };
    use op_ui::theme::ColorMode;
    assert_eq!(look(cx), ("Glass".into(), ColorMode::System));
    press("tab", cx);
    press("right", cx);
    press("tab", cx);
    press("left", cx);
    assert_eq!(look(cx), ("Graphite".into(), ColorMode::Dark));
    assert_eq!(cx.update(|_, cx| cx.theme().name.to_string()), "Graphite");
    assert_eq!(card(cx), Some(4));
}
