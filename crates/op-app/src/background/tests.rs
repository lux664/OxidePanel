//! Every transition of background mode, against fakes: no real tray icon,
//! hotkey or window is ever created here.

use super::testing::{FakeBackends, FakeHost, install_fakes};
use super::*;
use crate::state::GlobalState;
use gpui::TestAppContext;
use op_core::{PageId, Value};
use op_win::hotkey::{Shortcut, ShortcutError};
use op_win::tray::{FakeTray, ID_OPEN, ID_PAGE_BASE, ID_QUIT, ID_UNDO};
use std::cell::Cell;
use std::time::Duration;

struct T {
    cx: TestAppContext,
    bg: Entity<Background>,
    backends: Arc<FakeBackends>,
    host: FakeHost,
}

fn app(name: &str) -> T {
    let (cx, _launcher) = crate::test_support::setup(&format!("bg-{name}"), None, None);
    let (bg, backends, host) = cx.update(install_fakes);
    cx.run_until_parked();
    T {
        cx,
        bg,
        backends,
        host,
    }
}

fn sc(s: &str) -> Shortcut {
    s.parse().unwrap()
}

impl T {
    fn change(&mut self, key: &'static str, value: Value) {
        self.cx.update(|cx| {
            let st = cx.global::<GlobalState>().0.clone();
            st.update(cx, |s, cx| s.change(key, value, format!("t {key}"), cx));
        });
        self.settle();
    }

    /// Lets timers (journal, save) and background tasks finish.
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
    }

    fn mode_on(&mut self) {
        self.change("keep_running", Value::Bool(true));
    }

    fn shortcut_on(&mut self) {
        self.mode_on();
        self.change("global_shortcut", Value::Bool(true));
    }

    fn settings(&mut self) -> crate::settings::AppSettings {
        self.cx
            .update(|cx| cx.global::<GlobalState>().0.read(cx).settings.clone())
    }

    fn status(&mut self) -> ShortcutStatus {
        let bg = self.bg.clone();
        self.cx.update(|cx| bg.read(cx).status().clone())
    }

    fn with_bg<R>(&mut self, f: impl FnOnce(&mut Background, &mut Context<Background>) -> R) -> R {
        let bg = self.bg.clone();
        self.cx.update(|cx| bg.update(cx, f))
    }

    fn commit(&mut self, s: Shortcut) {
        self.with_bg(|b, cx| b.commit_shortcut(s, cx));
        self.settle();
    }
}

#[test]
fn with_the_mode_off_nothing_is_created() {
    let mut t = app("off");
    // Settings that only matter in the mode do nothing without it.
    t.change("global_shortcut", Value::Bool(true));
    t.change("close_hides", Value::Bool(true));
    t.with_bg(|b, cx| b.begin_recording(cx));
    t.settle();
    t.with_bg(|b, cx| b.cancel_recording(cx));
    t.cx.update(|cx| note_page(PageId::new("app.appearance"), cx));
    t.settle();
    assert_eq!(t.backends.trays_created(), 0, "no tray icon");
    assert_eq!(t.backends.hotkeys_created(), 0, "no hotkey");
    assert!(t.with_bg(|b, _| b.tray.is_none() && b.hotkeys.is_none()));
    assert_eq!(t.status(), ShortcutStatus::Off);
    assert!(!t.with_bg(|b, _| b.concealed()));
    // The window's close button just closes: the app quits as always.
    assert!(t.cx.update(close_requested));
    assert_eq!(t.host.state().hidden, 0);
}

#[test]
fn turning_the_mode_on_and_off_adds_and_removes_the_tray() {
    let mut t = app("tray");
    t.mode_on();
    assert_eq!(t.backends.trays_created(), 1);
    assert_eq!(
        t.backends.hotkeys_created(),
        0,
        "no shortcut unless it is switched on"
    );
    assert!(!t.backends.tray_removed());
    t.change("keep_running", Value::Bool(false));
    assert!(t.backends.tray_removed(), "the icon goes with the mode");
    assert!(t.with_bg(|b, _| b.tray.is_none()));
    // Turning it on again makes a new one.
    t.mode_on();
    assert_eq!(t.backends.trays_created(), 2);
    assert!(!t.backends.tray_removed());
}

#[test]
fn the_shortcut_follows_its_switch_and_the_mode() {
    let mut t = app("shortcut");
    t.shortcut_on();
    assert_eq!(t.backends.hotkeys_created(), 1);
    assert_eq!(t.backends.hotkeys().current(), Some(Shortcut::DEFAULT));
    assert_eq!(t.status(), ShortcutStatus::Active(Shortcut::DEFAULT));

    t.change("global_shortcut", Value::Bool(false));
    assert_eq!(t.backends.hotkeys().current(), None);
    assert_eq!(t.status(), ShortcutStatus::Off);
    assert!(
        t.with_bg(|b, _| b.hotkeys.is_none()),
        "the hotkey thread is let go once nothing wants it"
    );
    assert!(t.backends.hotkeys_dropped());

    t.change("global_shortcut", Value::Bool(true));
    assert_eq!(t.backends.hotkeys_created(), 2);
    assert_eq!(t.backends.hotkeys().current(), Some(Shortcut::DEFAULT));

    t.change("keep_running", Value::Bool(false));
    assert_eq!(t.backends.hotkeys().current(), None);
    assert!(t.with_bg(|b, _| b.hotkeys.is_none()));
    assert!(t.with_bg(|b, _| b.tray.is_none()));
}

#[test]
fn a_saved_shortcut_is_registered_at_startup() {
    let (cx, _l) = crate::test_support::setup("bg-startup", None, None);
    cx.update(|cx| {
        let st = cx.global::<GlobalState>().0.clone();
        st.update(cx, |s, _| {
            s.settings.keep_running = true;
            s.settings.global_shortcut = true;
            s.settings.shortcut = "Ctrl+Shift+J".into();
        });
    });
    let (bg, backends, _host) = cx.update(install_fakes);
    cx.run_until_parked();
    assert_eq!(backends.trays_created(), 1);
    assert_eq!(backends.hotkeys().current(), Some(sc("Ctrl+Shift+J")));
    let status = cx.update(|cx| bg.read(cx).status().clone());
    assert_eq!(status, ShortcutStatus::Active(sc("Ctrl+Shift+J")));
}

#[test]
fn changing_the_shortcut_registers_saves_and_undoes() {
    let mut t = app("change");
    t.shortcut_on();
    let new = sc("Ctrl+Shift+J");
    t.commit(new);
    assert_eq!(t.backends.hotkeys().current(), Some(new));
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+J");
    assert_eq!(t.status(), ShortcutStatus::Active(new));
    // The old one was released after the new one, in one `set` call each.
    assert_eq!(
        t.backends.hotkeys().calls(),
        vec![Some(Shortcut::DEFAULT), Some(new)]
    );
    // It is a journalled change: undo puts the old one back and re-registers.
    let id = t.cx.update(|cx| {
        cx.global::<Services>()
            .journal
            .lock()
            .unwrap()
            .list()
            .unwrap()[0]
            .id
    });
    t.cx.update(|cx| crate::state::undo_change(id, cx));
    t.settle();
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+Space");
    assert_eq!(t.backends.hotkeys().current(), Some(Shortcut::DEFAULT));
    assert_eq!(t.status(), ShortcutStatus::Active(Shortcut::DEFAULT));
}

#[test]
fn a_shortcut_another_program_holds_is_reported_and_the_old_one_kept() {
    let mut t = app("conflict");
    t.shortcut_on();
    let taken = sc("Ctrl+Shift+J");
    t.backends.hold_elsewhere(taken);
    t.commit(taken);
    assert_eq!(
        t.status(),
        ShortcutStatus::InUse {
            wanted: taken,
            active: Some(Shortcut::DEFAULT)
        }
    );
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+Space", "not saved");
    assert_eq!(
        t.backends.hotkeys().current(),
        Some(Shortcut::DEFAULT),
        "the previous shortcut is registered again"
    );
    // A later good choice clears the notice.
    let free = sc("Ctrl+Shift+K");
    t.commit(free);
    assert_eq!(t.status(), ShortcutStatus::Active(free));
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+K");
}

#[test]
fn a_conflict_at_startup_is_reported_once_and_not_retried_by_unrelated_changes() {
    let mut t = app("startup-conflict");
    t.backends.hold_elsewhere(Shortcut::DEFAULT);
    t.shortcut_on();
    assert_eq!(
        t.status(),
        ShortcutStatus::InUse {
            wanted: Shortcut::DEFAULT,
            active: None
        }
    );
    assert_eq!(t.backends.hotkeys().current(), None);
    let calls = t.backends.hotkeys().calls().len();
    // Nothing else about the settings changes the answer: no retry loop.
    t.change("translucent", Value::Bool(false));
    t.change("font_size", Value::Int(14));
    assert_eq!(t.backends.hotkeys().calls().len(), calls);
    // Switching the shortcut off and on again tries again.
    t.change("global_shortcut", Value::Bool(false));
    t.change("global_shortcut", Value::Bool(true));
    assert!(matches!(t.status(), ShortcutStatus::InUse { .. }));
}

#[test]
fn a_combination_windows_reserves_is_refused_not_registered() {
    let mut t = app("reserved");
    // The recorder reports what `Shortcut::new` refuses.
    t.shortcut_on();
    t.with_bg(|b, cx| {
        b.begin_recording(cx);
        b.refuse_shortcut(ShortcutError::WindowsKey { win_i: true }, cx)
    });
    t.settle();
    assert_eq!(
        t.with_bg(|b, _| b.refused().cloned()),
        Some(ShortcutError::WindowsKey { win_i: true })
    );
    // Recording ended and the previous shortcut came back.
    assert_eq!(t.backends.hotkeys().current(), Some(Shortcut::DEFAULT));
    assert!(!t.with_bg(|b, _| b.recording()));
    // A hand-edited file with a reserved shortcut is refused too.
    t.cx.update(|cx| {
        let st = cx.global::<GlobalState>().0.clone();
        st.update(cx, |s, cx| {
            s.set_flag(|st| st.shortcut = "Win+I".into(), cx)
        });
    });
    t.settle();
    assert!(matches!(
        t.status(),
        ShortcutStatus::Refused(ShortcutError::WindowsKey { win_i: true })
    ));
    assert_eq!(t.backends.hotkeys().current(), None);
}

#[test]
fn recording_releases_the_shortcut_and_cancelling_restores_it() {
    let mut t = app("recording");
    t.shortcut_on();
    let hk = t.backends.hotkeys();
    t.with_bg(|b, cx| b.begin_recording(cx));
    t.settle();
    assert!(t.with_bg(|b, _| b.recording()));
    assert_eq!(
        hk.current(),
        None,
        "a registered combination would never reach the recorder"
    );
    t.with_bg(|b, cx| b.cancel_recording(cx));
    t.settle();
    assert_eq!(hk.current(), Some(Shortcut::DEFAULT));
    assert_eq!(
        hk.calls(),
        vec![Some(Shortcut::DEFAULT), None, Some(Shortcut::DEFAULT)]
    );
    assert_eq!(t.status(), ShortcutStatus::Active(Shortcut::DEFAULT));
}

#[test]
fn hiding_while_the_recorder_listens_gives_the_shortcut_back() {
    // The recorder goes with the window; its blur may never be seen, and a
    // shortcut left released could never summon the window again.
    let mut t = app("hide-recording");
    t.shortcut_on();
    let hk = t.backends.hotkeys();
    t.with_bg(|b, cx| b.begin_recording(cx));
    t.settle();
    assert_eq!(hk.current(), None);
    t.with_bg(|b, cx| b.hide(cx));
    t.settle();
    assert!(!t.with_bg(|b, _| b.recording()));
    assert_eq!(hk.current(), Some(Shortcut::DEFAULT));
    assert!(hk.press());
    t.settle();
    assert!(t.host.state().open, "and it summons the window");
}

#[test]
fn finishing_a_recording_straight_away_still_works() {
    // Begin and commit with no waiting in between: the release is still in
    // flight when the new shortcut arrives.
    let mut t = app("recording-fast");
    t.shortcut_on();
    let new = sc("Ctrl+Shift+K");
    t.with_bg(|b, cx| {
        b.begin_recording(cx);
        b.commit_shortcut(new, cx);
    });
    t.settle();
    assert_eq!(t.backends.hotkeys().current(), Some(new));
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+K");
}

#[test]
fn recording_with_the_shortcut_off_saves_without_registering() {
    let mut t = app("recording-off");
    t.mode_on();
    let new = sc("Ctrl+Shift+K");
    t.commit(new);
    assert_eq!(t.settings().shortcut, "Ctrl+Shift+K");
    assert_eq!(t.backends.hotkeys_created(), 0);
    // Switching it on registers the saved one.
    t.change("global_shortcut", Value::Bool(true));
    assert_eq!(t.backends.hotkeys().current(), Some(new));
}

#[test]
fn the_hotkey_hides_the_window_in_front_and_summons_it_otherwise() {
    let mut t = app("hotkey");
    t.shortcut_on();
    let hk = t.backends.hotkeys();
    // The window is open and in front: the shortcut hides it.
    assert!(hk.press());
    t.settle();
    assert_eq!(t.host.state().hidden, 1);
    assert!(!t.host.state().open);
    assert!(t.with_bg(|b, _| b.concealed()));
    assert!(t.cx.update(|cx| keep_alive(cx)), "closing it must not quit");
    // Hidden: the shortcut summons it.
    assert!(hk.press());
    t.settle();
    assert_eq!(t.host.state().shown, vec![None]);
    assert!(t.host.state().open);
    assert!(!t.with_bg(|b, _| b.concealed()));
    // Open but behind another window, or minimised: it comes forward
    // instead of hiding.
    t.host.set(|s| s.foreground = false);
    assert!(hk.press());
    t.settle();
    assert_eq!(t.host.state().shown.len(), 2);
    assert_eq!(t.host.state().hidden, 1);
    assert!(t.host.state().foreground);
}

#[test]
fn a_left_click_on_the_tray_icon_toggles_with_a_short_grace() {
    let mut t = app("tray-click");
    t.mode_on();
    let tray = t.backends.tray();
    // The click took the foreground from the window a moment ago: it was in
    // front, so the click hides it.
    t.host.set(|s| {
        s.foreground = false;
        s.just_deactivated = true;
    });
    tray.click();
    t.settle();
    assert_eq!(t.host.state().hidden, 1);
    // Hidden: a click shows it.
    t.host.set(|s| s.just_deactivated = false);
    tray.click();
    t.settle();
    assert_eq!(t.host.state().shown.len(), 1);
    // Open but long behind other windows: a click brings it forward.
    t.host.set(|s| s.foreground = false);
    tray.click();
    t.settle();
    assert_eq!(t.host.state().shown.len(), 2);
    assert_eq!(t.host.state().hidden, 1);
}

#[test]
fn the_tray_menu_opens_pages_and_undoes() {
    let mut t = app("tray-menu");
    t.mode_on();
    let tray = t.backends.tray();
    let (appearance, gallery) = (PageId::new("app.appearance"), PageId::new("app.gallery"));
    t.cx.update(|cx| {
        note_page(appearance, cx);
        note_page(gallery, cx);
        note_page(appearance, cx);
    });
    t.settle();
    // Newest first, no repeats.
    assert_eq!(
        tray.menu().recent_pages,
        vec!["Appearance".to_string(), "Controls gallery".to_string()]
    );
    // The last undoable change is the one that turned the mode on.
    assert_eq!(tray.menu().undo.as_deref(), Some("t keep_running"));

    assert_eq!(tray.choose(ID_OPEN), Some(TrayEvent::Open));
    t.settle();
    assert_eq!(t.host.state().shown, vec![None]);

    assert_eq!(tray.choose(ID_PAGE_BASE + 1), Some(TrayEvent::Page(1)));
    t.settle();
    assert_eq!(t.host.state().shown.last(), Some(&Some(gallery)));

    // Undo reaches the journal through the usual road: here it turns the mode
    // back off, which removes the tray icon.
    assert_eq!(tray.choose(ID_UNDO), Some(TrayEvent::Undo));
    t.settle();
    assert!(!t.settings().keep_running);
    assert!(t.with_bg(|b, _| b.tray.is_none()));
}

#[test]
fn quit_from_the_tray_runs_the_quit_path() {
    let mut t = app("quit");
    t.mode_on();
    let quits = Rc::new(Cell::new(0));
    let q = quits.clone();
    t.with_bg(move |b, _| b.quit = Rc::new(move |_| q.set(q.get() + 1)));
    assert_eq!(t.backends.tray().choose(ID_QUIT), Some(TrayEvent::Quit));
    t.settle();
    assert_eq!(quits.get(), 1);
}

#[test]
fn close_hides_only_with_the_mode_and_the_setting() {
    let mut t = app("close");
    // Mode off: closes.
    t.change("close_hides", Value::Bool(true));
    assert!(t.cx.update(close_requested));
    // Mode on but "close hides" off: closes (and so quits).
    t.change("close_hides", Value::Bool(false));
    t.mode_on();
    assert!(t.cx.update(close_requested));
    assert_eq!(t.host.state().hidden, 0);
    // Both on: the close is refused and the window hides instead.
    t.change("close_hides", Value::Bool(true));
    assert!(!t.cx.update(close_requested));
    t.settle();
    assert_eq!(t.host.state().hidden, 1);
    assert!(t.cx.update(|cx| keep_alive(cx)));
    // Summoning it again ends the keep-alive.
    t.cx.update(summon);
    t.settle();
    assert!(!t.cx.update(|cx| keep_alive(cx)));
}

#[test]
fn quitting_removes_the_tray_and_releases_the_hotkey() {
    let mut t = app("shutdown");
    t.shortcut_on();
    let task = t.cx.update(shutdown);
    t.cx.run_until_parked();
    drop(task);
    assert!(t.with_bg(|b, _| b.tray.is_none() && b.hotkeys.is_none()));
    assert!(t.backends.tray_removed(), "the icon is removed on quit");
    assert!(t.backends.hotkeys_dropped(), "the shortcut is released");
    // Nothing is started again once the app is quitting, and a late press
    // or click does nothing.
    t.change("keep_running", Value::Bool(false));
    t.change("keep_running", Value::Bool(true));
    assert_eq!(t.backends.trays_created(), 1);
    assert_eq!(t.backends.hotkeys_created(), 1);
}

#[test]
fn turning_the_mode_off_while_hidden_brings_the_window_back() {
    let mut t = app("off-while-hidden");
    t.shortcut_on();
    assert!(t.backends.hotkeys().press());
    t.settle();
    assert!(!t.host.state().open);
    // Undo of "Background mode on" through the tray's own menu is one way
    // this happens; changing the setting directly is the same transition.
    t.change("keep_running", Value::Bool(false));
    assert!(t.host.state().open, "no tray left to get back with");
    assert!(!t.with_bg(|b, _| b.concealed()));
}

#[test]
fn a_second_launch_summons_the_window_even_with_the_mode_off() {
    let mut t = app("second-launch");
    t.host.set(|s| s.foreground = false);
    t.cx.update(summon);
    t.settle();
    assert_eq!(t.host.state().shown, vec![None]);
    assert_eq!(t.backends.trays_created(), 0);
    // Hidden by the shortcut, then a second launch brings it back.
    t.shortcut_on();
    assert!(t.backends.hotkeys().press());
    t.settle();
    assert!(!t.host.state().open);
    t.cx.update(summon);
    t.settle();
    assert!(t.host.state().open);
}

#[test]
fn a_tray_that_cannot_be_created_is_reported_and_the_shortcut_still_works() {
    let mut t = app("tray-fails");
    t.backends.fail_tray(true);
    t.shortcut_on();
    assert!(t.with_bg(|b, _| b.tray_error().is_some()));
    assert_eq!(t.backends.hotkeys().current(), Some(Shortcut::DEFAULT));
}

#[test]
fn a_hotkey_that_cannot_start_is_reported() {
    let mut t = app("hotkey-fails");
    t.backends.fail_hotkeys(true);
    t.shortcut_on();
    assert!(matches!(t.status(), ShortcutStatus::Failed { .. }));
    assert_eq!(t.backends.trays_created(), 1, "the tray is unaffected");
}

// --- Lost icons, failed reopens and the real window ---------------------------

impl T {
    /// Counts what `quit` is asked to do.
    fn count_quits(&mut self) -> Rc<Cell<u32>> {
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        self.with_bg(move |b, _| b.quit = Rc::new(move |_| q.set(q.get() + 1)));
        quits
    }

    fn close_button(&mut self) -> bool {
        self.cx.update(close_requested)
    }
}

#[test]
fn a_lost_icon_while_hidden_with_the_shortcut_off_brings_the_window_back() {
    let mut t = app("lost-icon");
    t.mode_on();
    let tray = t.backends.tray();
    tray.click();
    t.settle();
    assert!(!t.host.state().open, "hidden through the tray");
    // Explorer restarts and the icon cannot be added again: nothing can bring
    // the window back, so it comes back by itself.
    tray.lose_icon();
    t.settle();
    assert!(t.host.state().open);
    assert!(!t.with_bg(|b, _| b.concealed()));
    assert!(t.with_bg(|b, _| b.tray_error().is_some()), "and says so");
    // With no icon the close button closes instead of hiding.
    t.change("close_hides", Value::Bool(true));
    assert!(t.close_button());
}

#[test]
fn with_the_shortcut_on_a_lost_icon_leaves_the_window_hidden_and_a_restored_icon_clears_the_error()
{
    let mut t = app("lost-icon-shortcut");
    t.shortcut_on();
    t.change("close_hides", Value::Bool(true));
    let tray = t.backends.tray();
    tray.click();
    t.settle();
    assert!(!t.host.state().open);
    tray.lose_icon();
    t.settle();
    assert!(!t.host.state().open, "the shortcut still brings it back");
    assert!(t.with_bg(|b, _| b.tray_error().is_some()));
    assert!(t.backends.hotkeys().press());
    t.settle();
    assert!(t.host.state().open);
    tray.restore_icon();
    t.settle();
    assert!(t.with_bg(|b, _| b.tray_error().is_none()));
    assert!(!t.close_button(), "close hides again");
}

#[test]
fn a_failed_icon_add_is_reported_and_nothing_hides_the_window() {
    let mut t = app("add-fails");
    t.backends.fail_tray(true);
    t.mode_on();
    t.change("close_hides", Value::Bool(true));
    assert!(t.with_bg(|b, _| b.tray_error().is_some()));
    assert!(t.close_button(), "no icon: the close button closes");
    t.with_bg(|b, cx| b.hide(cx));
    t.settle();
    assert_eq!(t.host.state().hidden, 0, "nothing to bring it back");
    // Switching off and on tries again (the tray is not retried otherwise).
    t.backends.fail_tray(false);
    t.change("keep_running", Value::Bool(false));
    assert!(t.with_bg(|b, _| b.tray_error().is_none()));
    t.mode_on();
    assert_eq!(t.backends.trays_created(), 1);
    assert!(!t.close_button());
}

#[test]
fn a_tray_that_is_ready_after_the_mode_went_off_is_let_go_of() {
    let mut t = app("late-tray");
    // On, then off again before the background executor has made the tray.
    for on in [true, false] {
        // Separate updates, so each change is seen; nothing runs in between.
        t.cx.update(|cx| {
            let st = cx.global::<GlobalState>().0.clone();
            st.update(cx, |s, cx| {
                s.change("keep_running", Value::Bool(on), "t".to_string(), cx)
            });
        });
    }
    t.settle();
    assert_eq!(t.backends.trays_created(), 1);
    assert!(t.backends.tray_removed());
    assert!(!t.with_bg(|b, _| b.way_back()));
}

#[test]
fn undoing_the_mode_while_hidden_and_failing_to_reopen_quits() {
    let mut t = app("stranded-undo");
    t.mode_on();
    let quits = t.count_quits();
    t.backends.tray().click();
    t.settle();
    assert!(!t.host.state().open);
    t.host.set(|s| s.fail_show = true);
    t.change("keep_running", Value::Bool(false));
    assert_eq!(
        quits.get(),
        1,
        "no tray, no shortcut, no window: nobody could ever bring it back"
    );
}

#[test]
fn a_lost_icon_while_hidden_and_a_failed_reopen_quits() {
    let mut t = app("stranded-lost");
    t.mode_on();
    let quits = t.count_quits();
    let tray = t.backends.tray();
    tray.click();
    t.settle();
    t.host.set(|s| s.fail_show = true);
    tray.lose_icon();
    t.settle();
    assert_eq!(quits.get(), 1);
}

#[test]
fn a_failed_reopen_with_a_tray_icon_stays_hidden_and_can_be_retried() {
    let mut t = app("reopen-fails");
    t.mode_on();
    let quits = t.count_quits();
    let tray = t.backends.tray();
    tray.click();
    t.settle();
    t.host.set(|s| s.fail_show = true);
    tray.choose(ID_OPEN);
    t.settle();
    assert_eq!(quits.get(), 0, "the icon is still there to try again");
    assert!(t.with_bg(|b, _| b.concealed()), "and it is still hidden");
    assert!(t.cx.update(|cx| keep_alive(cx)));
    t.host.set(|s| s.fail_show = false);
    tray.choose(ID_OPEN);
    t.settle();
    assert!(t.host.state().open);
    assert_eq!(quits.get(), 0);
}

#[test]
fn a_shortcut_alone_is_not_enough_to_stay_alive_after_a_failed_reopen() {
    // The tray icon could not be added; the shortcut hides the window; the
    // window then cannot reopen. A shortcut has no Quit: the process would
    // run with no window, no icon and no way to end it.
    let mut t = app("shortcut-only");
    t.backends.fail_tray(true);
    t.shortcut_on();
    t.change("close_hides", Value::Bool(true));
    assert!(t.close_button(), "the close button closes without an icon");
    let quits = t.count_quits();
    let hk = t.backends.hotkeys();
    assert!(hk.press());
    t.settle();
    assert!(
        !t.host.state().open,
        "the shortcut may hide: it can bring it back"
    );
    t.host.set(|s| s.fail_show = true);
    assert!(hk.press());
    t.settle();
    assert_eq!(quits.get(), 1);
}

#[test]
fn a_failed_reopen_after_the_shortcut_went_away_too_quits() {
    // Shortcut switched off while hidden (the tray menu's undo can do this),
    // then the tray icon lost, then the window cannot reopen.
    let mut t = app("stranded-both");
    t.shortcut_on();
    let quits = t.count_quits();
    let tray = t.backends.tray();
    tray.click();
    t.settle();
    t.host.set(|s| s.fail_show = true);
    t.change("global_shortcut", Value::Bool(false));
    assert_eq!(quits.get(), 0, "the icon is still a way back");
    tray.lose_icon();
    t.settle();
    assert_eq!(quits.get(), 1);
}

#[test]
fn events_from_a_dropped_tray_do_not_reach_its_replacement() {
    let mut t = app("stale-events");
    t.mode_on();
    let old = t.backends.tray();
    t.change("keep_running", Value::Bool(false));
    assert!(t.backends.tray_removed());
    t.mode_on();
    assert_eq!(t.backends.trays_created(), 2);
    // The old tray's thread had queued these before it went away.
    old.lose_icon();
    old.click();
    old.choose(ID_QUIT);
    let quits = t.count_quits();
    t.settle();
    assert_eq!(quits.get(), 0, "a stale Quit does nothing");
    assert!(
        t.with_bg(|b, _| b.tray_error().is_none()),
        "a stale Lost does not mark the new tray lost"
    );
    assert!(t.with_bg(|b, _| b.way_back()));
    assert_eq!(t.host.state().hidden, 0, "a stale click does not hide");
    // The new tray's own events still work.
    t.backends.tray().click();
    t.settle();
    assert_eq!(t.host.state().hidden, 1);
    // And with the mode off, a late event has no tray to be about.
    t.change("keep_running", Value::Bool(false));
    t.backends.tray_nth(1).lose_icon();
    t.settle();
    assert!(t.with_bg(|b, _| b.tray_error().is_none()));
}

#[test]
fn quitting_while_the_tray_is_still_being_made_leaves_no_tray() {
    let t = app("quit-while-starting");
    // The mode goes on, and quit begins before the background executor has
    // started the tray.
    t.cx.update(|cx| {
        let st = cx.global::<GlobalState>().0.clone();
        st.update(cx, |s, cx| {
            s.change("keep_running", Value::Bool(true), "t".to_string(), cx)
        });
    });
    let teardown = t.cx.update(shutdown);
    t.cx.run_until_parked();
    drop(teardown);
    // Either the tray was never made, or it was made and put away by the
    // thread that made it: none is left running.
    let made = t.backends.trays_created();
    assert!(made == 0 || t.backends.tray_removed());
}

#[test]
fn a_tray_made_after_quit_began_removes_itself_and_one_made_before_is_torn_down() {
    let probe_of = || {
        let tray = FakeTray::new(Arc::new(|_| {}));
        (tray.probe(), tray)
    };
    // Cancelled first: the creating thread drops the tray itself.
    let start = TrayStart::default();
    assert!(start.cancel().is_none());
    let (probe, tray) = probe_of();
    start.place(Box::new(tray));
    assert!(probe.removed(), "a late tray puts its own icon away");
    assert!(start.take().is_none());
    // Ready first: cancelling hands it to the teardown instead.
    let start = TrayStart::default();
    let (probe, tray) = probe_of();
    start.place(Box::new(tray));
    assert!(!probe.removed());
    let taken = start.cancel().expect("the waiting tray is returned");
    drop(taken);
    assert!(probe.removed());
    // Exactly one owner: taken by the main thread, cancel finds nothing.
    let start = TrayStart::default();
    let (probe, tray) = probe_of();
    start.place(Box::new(tray));
    let mine = start.take().unwrap();
    assert!(start.cancel().is_none());
    assert!(!probe.removed());
    drop(mine);
    assert!(probe.removed());
}

// The real window, the real observer from `main.rs`, the real host. The fakes
// above never go through GPUI's window-closed callbacks, which is how a hide
// that read the controller from inside its own update got through them.
mod real_window {
    use super::*;
    use crate::background::GpuiHost;
    use crate::shell::Start;

    struct W {
        cx: TestAppContext,
        bg: Entity<Background>,
        backends: Arc<FakeBackends>,
        quits: Rc<Cell<u32>>,
    }

    fn window(name: &str) -> W {
        let (cx, _l) = crate::test_support::setup(&format!("bgreal-{name}"), None, None);
        let backends = FakeBackends::new();
        let quits = Rc::new(Cell::new(0));
        let host = Rc::new(GpuiHost::new());
        let q = quits.clone();
        let (bg, h2) = cx.update(|cx| {
            let bg = install(backends.clone(), host.clone(), cx);
            // The very observer `main` installs, counting instead of quitting.
            crate::watch_last_window(cx, move |_| q.set(q.get() + 1));
            (bg, host)
        });
        let mut w = W {
            cx,
            bg,
            backends,
            quits,
        };
        w.change("keep_running", Value::Bool(true));
        w.change("close_hides", Value::Bool(true));
        let opening = w.cx.update(|cx| {
            crate::open_main_window(
                Start {
                    page: None,
                    query: None,
                },
                None,
                cx,
            )
        });
        w.cx.update(|cx| {
            cx.spawn(async move |cx| {
                let handle = opening.await.expect("the test window opens");
                cx.update(|cx| h2.attach(handle.into(), cx));
            })
            .detach();
        });
        w.settle();
        w
    }

    impl W {
        fn change(&mut self, key: &'static str, value: Value) {
            self.cx.update(|cx| {
                let st = cx.global::<GlobalState>().0.clone();
                st.update(cx, |s, cx| s.change(key, value, format!("t {key}"), cx));
            });
            self.settle();
        }

        fn settle(&mut self) {
            self.cx.executor().advance_clock(Duration::from_secs(1));
            self.cx.run_until_parked();
        }

        fn bounds(&mut self) -> gpui::WindowBounds {
            let handle = self.cx.update(|cx| cx.windows()[0]);
            self.cx.update(|cx| {
                handle
                    .update(cx, |_, window, _| window.window_bounds())
                    .unwrap()
            })
        }

        fn windows(&mut self) -> usize {
            self.cx.update(|cx| cx.windows().len())
        }
    }

    #[test]
    fn hide_and_summon_through_a_real_window_survive_the_window_closed_observer() {
        let mut w = window("hide");
        assert_eq!(w.windows(), 1);
        // Hiding straight from the controller, as the tray and the hotkey do:
        // the window is removed inside the controller's own update, and the
        // observer runs before that update ends.
        let bg = w.bg.clone();
        let bounds_before = w.bounds();
        w.cx.update(|cx| bg.update(cx, |b, cx| b.hide(cx)));
        w.settle();
        assert_eq!(w.windows(), 0);
        assert_eq!(w.quits.get(), 0, "hidden on purpose: the app stays");
        w.cx.update(|cx| bg.update(cx, |b, cx| b.summon(None, cx)));
        w.settle();
        assert_eq!(w.windows(), 1, "and it comes back");
        assert_eq!(w.bounds(), bounds_before, "in the same place and size");
        // Summoning a page while the window is open runs `open_page` and
        // `focus_search_selected` through the real shell, inside the
        // controller's update.
        let page = crate::registry::pages().nth(3).expect("pages exist").id;
        w.cx.update(|cx| bg.update(cx, |b, cx| b.summon(Some(page), cx)));
        w.settle();
        assert_eq!(w.cx.update(|cx| crate::shell::current_page(cx)), Some(page));
        // The close button: refused, then hidden after the close message.
        assert!(!w.cx.update(close_requested));
        w.settle();
        assert_eq!(w.windows(), 0);
        assert_eq!(w.quits.get(), 0);
        // Again, three times over, as the owner's hand check does.
        for _ in 0..3 {
            w.cx.update(|cx| bg.update(cx, |b, cx| b.summon(None, cx)));
            w.settle();
            assert_eq!(w.windows(), 1);
            w.cx.update(|cx| bg.update(cx, |b, cx| b.hide(cx)));
            w.settle();
            assert_eq!(w.windows(), 0);
        }
        assert_eq!(w.quits.get(), 0);
        // After all that hiding, it comes back on the page it was on.
        w.cx.update(|cx| bg.update(cx, |b, cx| b.summon(None, cx)));
        w.settle();
        assert_eq!(
            w.cx.update(|cx| crate::shell::current_page(cx)),
            Some(page),
            "the page the window was showing when it was hidden"
        );
    }

    #[test]
    fn a_window_closed_for_real_quits_unless_it_was_hidden() {
        let mut w = window("close");
        w.change("close_hides", Value::Bool(false));
        assert!(
            w.cx.update(close_requested),
            "with close-hides off the close goes through"
        );
        let handle = w.cx.update(|cx| cx.windows()[0]);
        w.cx.update(|cx| {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap()
        });
        w.settle();
        assert_eq!(w.windows(), 0);
        assert_eq!(w.quits.get(), 1, "the quit path runs");
        assert!(w.backends.trays_created() >= 1);
    }
}
