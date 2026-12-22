//! Fakes for background mode, shared by this module's tests and the settings
//! page's. No real tray icon, hotkey or window is ever created from here.

use super::{Backends, Background, WindowHost, install};
use gpui::{App, Entity};
use op_core::PageId;
use op_win::hotkey::{FakeHotkeys, Hotkeys, OnPress, Shortcut};
use op_win::tray::{FakeTray, OnTrayEvent, Tray};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Builds fake trays and hotkeys and keeps a handle to each, so a test can
/// click, press, hold a combination, or check that one was dropped.
#[derive(Default)]
pub struct FakeBackends {
    inner: Mutex<Made>,
}

#[derive(Default)]
struct Made {
    trays: Vec<FakeTray>,
    /// Set when the tray the controller holds is dropped (icon removed).
    tray_dropped: Vec<Arc<AtomicBool>>,
    hotkeys: Vec<FakeHotkeys>,
    /// Set when the hotkey backend the controller holds is dropped (thread
    /// stopped, shortcut released).
    hotkeys_dropped: Vec<Arc<AtomicBool>>,
    /// Combinations "another program" holds in every hotkey made.
    held: Vec<Shortcut>,
    fail_tray: bool,
    fail_hotkeys: bool,
}

impl FakeBackends {
    pub fn new() -> Arc<FakeBackends> {
        Arc::new(FakeBackends::default())
    }

    fn made(&self) -> std::sync::MutexGuard<'_, Made> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many trays were created over the whole test.
    pub fn trays_created(&self) -> usize {
        self.made().trays.len()
    }

    /// How many hotkey backends were created over the whole test.
    pub fn hotkeys_created(&self) -> usize {
        self.made().hotkeys.len()
    }

    pub fn tray(&self) -> FakeTray {
        self.made()
            .trays
            .last()
            .expect("no tray was created")
            .clone()
    }

    /// The `i`th tray created (0 is the first), for events from a tray that
    /// has since been dropped.
    pub fn tray_nth(&self, i: usize) -> FakeTray {
        self.made().trays[i].clone()
    }

    pub fn hotkeys(&self) -> FakeHotkeys {
        self.made()
            .hotkeys
            .last()
            .expect("no hotkey was created")
            .clone()
    }

    /// Another program holds `s` (for hotkeys created from now on, and the
    /// current one).
    pub fn hold_elsewhere(&self, s: Shortcut) {
        let mut m = self.made();
        m.held.push(s);
        for h in &m.hotkeys {
            h.hold_elsewhere(s);
        }
    }

    /// The other program lets go of `s`.
    pub fn release_elsewhere(&self, s: Shortcut) {
        let mut m = self.made();
        m.held.retain(|h| *h != s);
        for h in &m.hotkeys {
            h.release_elsewhere(s);
        }
    }

    /// Whether the last tray the controller created has been let go of.
    pub fn tray_removed(&self) -> bool {
        self.made()
            .tray_dropped
            .last()
            .is_some_and(|f| f.load(Ordering::SeqCst))
    }

    /// Whether the last hotkey backend the controller created is gone.
    pub fn hotkeys_dropped(&self) -> bool {
        self.made()
            .hotkeys_dropped
            .last()
            .is_some_and(|f| f.load(Ordering::SeqCst))
    }

    pub fn fail_tray(&self, fail: bool) {
        self.made().fail_tray = fail;
    }

    pub fn fail_hotkeys(&self, fail: bool) {
        self.made().fail_hotkeys = fail;
    }
}

impl Backends for FakeBackends {
    fn tray(&self, on_event: OnTrayEvent) -> Result<Box<dyn Tray>, op_win::Error> {
        let mut m = self.made();
        if m.fail_tray {
            return Err(op_win::Error::new("create the tray icon", "fake failure"));
        }
        let t = FakeTray::new(on_event);
        let dropped = Arc::new(AtomicBool::new(false));
        m.trays.push(t.clone());
        m.tray_dropped.push(dropped.clone());
        Ok(Box::new(HeldTray { tray: t, dropped }))
    }

    fn hotkeys(&self, on_press: OnPress) -> Result<Arc<dyn Hotkeys>, op_win::Error> {
        let mut m = self.made();
        if m.fail_hotkeys {
            return Err(op_win::Error::new("start the hotkey", "fake failure"));
        }
        let h = FakeHotkeys::new(on_press);
        for s in &m.held {
            h.hold_elsewhere(*s);
        }
        let dropped = Arc::new(AtomicBool::new(false));
        m.hotkeys.push(h.clone());
        m.hotkeys_dropped.push(dropped.clone());
        Ok(Arc::new(HeldHotkeys {
            hotkeys: h,
            dropped,
        }))
    }
}

/// What the controller holds: forwards to the fake and records its own drop.
struct HeldTray {
    tray: FakeTray,
    dropped: Arc<AtomicBool>,
}

impl Tray for HeldTray {
    fn set_menu(&self, menu: op_win::tray::TrayMenu) {
        self.tray.set_menu(menu);
    }
}

impl Drop for HeldTray {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

struct HeldHotkeys {
    hotkeys: FakeHotkeys,
    dropped: Arc<AtomicBool>,
}

impl Hotkeys for HeldHotkeys {
    fn set(&self, shortcut: Option<Shortcut>) -> Result<(), op_win::hotkey::HotkeyError> {
        self.hotkeys.set(shortcut)
    }
}

impl Drop for HeldHotkeys {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

/// A window that is only a few flags.
#[derive(Clone, Default)]
pub struct FakeHost {
    inner: Rc<RefCell<HostState>>,
}

#[derive(Default)]
pub struct HostState {
    pub open: bool,
    pub foreground: bool,
    /// True only for a tray click right after the window lost the
    /// foreground (the grace period).
    pub just_deactivated: bool,
    /// Every `show`, with the page asked for.
    pub shown: Vec<Option<PageId>>,
    pub hidden: usize,
    /// Opening the window fails (the real host reports it to the
    /// controller).
    pub fail_show: bool,
}

impl FakeHost {
    pub fn open() -> FakeHost {
        let h = FakeHost::default();
        {
            let mut s = h.inner.borrow_mut();
            s.open = true;
            s.foreground = true;
        }
        h
    }

    pub fn state(&self) -> std::cell::Ref<'_, HostState> {
        self.inner.borrow()
    }

    pub fn set(&self, f: impl FnOnce(&mut HostState)) {
        f(&mut self.inner.borrow_mut());
    }
}

impl WindowHost for FakeHost {
    fn is_open(&self, _: &mut App) -> bool {
        self.inner.borrow().open
    }

    fn is_foreground(&self, grace: bool, _: &mut App) -> bool {
        let s = self.inner.borrow();
        s.foreground || (grace && s.just_deactivated)
    }

    fn show(&self, page: Option<PageId>, cx: &mut App) {
        let mut s = self.inner.borrow_mut();
        s.shown.push(page);
        if s.fail_show {
            s.open = false;
            drop(s);
            super::reopen_failed(cx);
            return;
        }
        s.open = true;
        s.foreground = true;
    }

    fn hide(&self, _: &mut App) {
        let mut s = self.inner.borrow_mut();
        s.open = false;
        s.foreground = false;
        s.hidden += 1;
    }
}

/// Installs the controller with fakes. Needs the state and services globals
/// (see `test_support::setup`).
pub fn install_fakes(cx: &mut App) -> (Entity<Background>, Arc<FakeBackends>, FakeHost) {
    let backends = FakeBackends::new();
    let host = FakeHost::open();
    let bg = install(backends.clone(), Rc::new(host.clone()), cx);
    (bg, backends, host)
}
