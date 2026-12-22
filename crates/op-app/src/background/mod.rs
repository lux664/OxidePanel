//! Background mode: an optional tray icon and global shortcut that summon
//! the window. Off by default; with it off nothing here is constructed (no
//! tray window, no hotkey thread) and the app behaves as it always has.
//!
//! # How it is put together
//!
//! - [`Background`] is one entity, installed once ([`install`]). It watches
//!   [`AppState`] and **reconciles** what exists with what the settings ask
//!   for, instead of being driven by toggle callbacks. Undo, startup and the
//!   settings page therefore all take the same road.
//! - The OS parts are behind [`Backends`] (tray icon, hotkey), built only when
//!   needed, and the window is behind [`WindowHost`]. Tests use fakes for
//!   both, so no real tray icon, hotkey or window is ever touched by a test.
//! - Tray and hotkey threads only forward [`Event`]s over a channel; every
//!   decision is made here, on the UI thread.
//!
//! # Hidden means idle
//!
//! Hiding does not `SW_HIDE` the window. GPUI runs a `VSyncProvider` thread
//! that wakes at every display refresh and invalidates every window it knows,
//! hidden or not, for as long as the app is "windowed". So hiding closes the
//! window (remembering its place and page) and switches GPUI to headless,
//! which stops that thread and frees the GPU session; showing switches back
//! and opens a new window where the old one was (see `host.rs`). While hidden,
//! the process holds: the tray thread and the hotkey thread, each blocked in
//! `GetMessageW`; GPUI's main loop, blocked waiting for a message; no timers,
//! no polling, nothing rendering. Page timers (the clock's one-second repaint,
//! the display page's keep countdown) belong to page entities that end with
//! the window; the app's own timers are one-shot debounces (settings and
//! journal saves).
//!
//! **How this was verified:** by reading the GPUI 0.3.0 sources (vsync thread,
//! `request_windowing`, window removal) and grepping `op-app` for timers and
//! loops. It was not measured: nobody ran the app. Whether the event loop
//! still delivers tray and hotkey events while headless, and the process is
//! really idle, is on the owner's hand-check list.

mod host;
#[cfg(test)]
pub mod testing;

pub use host::{GpuiHost, SystemBackends};

use crate::registry;
use crate::settings::AppSettings;
use crate::state::{GlobalState, Services};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task};
use op_core::{ChangeId, PageId, Value};
use op_win::hotkey::{HotkeyError, Hotkeys, OnPress, Shortcut, ShortcutError};
use op_win::tray::{MAX_RECENT, OnTrayEvent, Tray, TrayEvent, TrayMenu};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// What the tray and hotkey threads tell the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// From the tray with this generation (see `Background::tray_gen`).
    Tray(u64, TrayEvent),
    HotkeyPressed,
}

/// Creates the OS pieces. Called only when background mode asks for them.
pub trait Backends: Send + Sync {
    fn tray(&self, on_event: OnTrayEvent) -> Result<Box<dyn Tray>, op_win::Error>;
    fn hotkeys(&self, on_press: OnPress) -> Result<Arc<dyn Hotkeys>, op_win::Error>;
}

/// The application window, as background mode sees it.
pub trait WindowHost {
    /// Whether a window exists (false while hidden).
    fn is_open(&self, cx: &mut App) -> bool;
    /// Whether the window is the foreground window. With `grace`, also true
    /// if it lost the foreground a moment ago: clicking the tray icon makes
    /// the window inactive before the click is delivered.
    fn is_foreground(&self, grace: bool, cx: &mut App) -> bool;
    /// Brings the window forward (restoring it if minimised), or opens it
    /// where it was if it is hidden; opens `page` when given; focuses the
    /// search box with its text selected.
    fn show(&self, page: Option<PageId>, cx: &mut App);
    /// Hides the window: remembers its place and page, closes it, and lets
    /// GPUI go idle.
    fn hide(&self, cx: &mut App);
}

/// What the settings page says about the shortcut.
#[derive(Clone, Debug, PartialEq)]
pub enum ShortcutStatus {
    /// No shortcut is wanted (background mode or the shortcut is off).
    Off,
    /// Registered and working.
    Active(Shortcut),
    /// Another program holds `wanted`. `active` is what is registered now.
    InUse {
        wanted: Shortcut,
        active: Option<Shortcut>,
    },
    /// The saved text is not an allowed shortcut (only a hand-edited file).
    Refused(ShortcutError),
    /// The OS refused for another reason, or the hotkey could not start.
    Failed {
        wanted: Shortcut,
        detail: String,
        active: Option<Shortcut>,
    },
}

/// The most recently opened pages, newest first. A plain global so the shell
/// can record a navigation without touching the controller entity.
#[derive(Default)]
struct RecentPages {
    pages: Vec<PageId>,
    /// A tray exists, so a change should refresh its menu.
    tray_live: bool,
}

impl Global for RecentPages {}

/// The controller as a global.
pub struct GlobalBackground(pub Entity<Background>);

impl Global for GlobalBackground {}

/// What callbacks that GPUI may run **while the controller is being updated**
/// need to know. Reading the controller entity from there panics ("already
/// being updated"), so these two facts live in plain cells instead: the
/// window-closed observer, for one, runs inside `remove_window`, which `hide`
/// calls from a controller update. The controller is the only writer.
#[derive(Default)]
struct Flags {
    /// The window is hidden (or about to be): do not quit when it closes.
    concealed: Cell<bool>,
    /// Something visible or reachable can bring the window back: a tray icon
    /// that is really there, or a registered shortcut.
    way_back: Cell<bool>,
    /// The tray icon is really there. Stricter than `way_back`: the icon is
    /// also the only place with a Quit while no window is open, so the close
    /// button and a failed reopen rely on this, not on a shortcut alone.
    icon: Cell<bool>,
}

struct GlobalFlags(Rc<Flags>);

impl Global for GlobalFlags {}

pub struct Background {
    backends: Arc<dyn Backends>,
    host: Rc<dyn WindowHost>,
    quit: Rc<dyn Fn(&mut App)>,
    events: mpsc::UnboundedSender<Event>,
    tray: Option<Box<dyn Tray>>,
    /// A tray is being created on the background executor.
    starting: Option<Arc<TrayStart>>,
    /// Names the current tray: events from an older one are dropped. One
    /// channel serves every tray, so a `Lost` or a click queued by a tray
    /// that has since been dropped must not reach its replacement.
    tray_gen: u64,
    /// Creating the tray failed; not retried until the mode is switched off
    /// and on again.
    tray_failed: bool,
    /// The tray icon is really in the notification area (false after an
    /// Explorer restart that could not put it back).
    icon_ok: bool,
    tray_error: Option<String>,
    hotkeys: Option<Arc<dyn Hotkeys>>,
    /// What the hotkey backend holds right now.
    active: Option<Shortcut>,
    /// A registration is in flight on the background executor.
    busy: bool,
    /// A shortcut the user finished recording while busy.
    pending_commit: Option<Shortcut>,
    /// The shortcut that last failed to register, so unrelated settings
    /// changes do not retry it.
    failed_for: Option<Shortcut>,
    recording: bool,
    status: ShortcutStatus,
    /// The recorder refused what was pressed.
    refused: Option<ShortcutError>,
    flags: Rc<Flags>,
    quitting: bool,
    undo: Option<(ChangeId, String)>,
    /// The pages the tray menu lists, in its order.
    menu_pages: Vec<PageId>,
    seen_journal: u64,
    _subs: Vec<Subscription>,
    _events_task: Task<()>,
}

/// Installs the controller as a global and reconciles once: with the
/// settings as loaded, background mode may start its tray at once.
pub fn install(
    backends: Arc<dyn Backends>,
    host: Rc<dyn WindowHost>,
    cx: &mut App,
) -> Entity<Background> {
    let (tx, mut rx) = mpsc::unbounded::<Event>();
    let state = cx.global::<GlobalState>().0.clone();
    cx.set_global(RecentPages::default());
    let flags = Rc::new(Flags::default());
    cx.set_global(GlobalFlags(flags.clone()));
    let bg = cx.new(|cx: &mut Context<Background>| {
        let task = cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                if this.update(cx, |b, cx| b.handle(ev, cx)).is_err() {
                    break;
                }
            }
        });
        let sub = cx.observe(&state, |b, _, cx| b.on_state(cx));
        Background {
            backends,
            host,
            quit: Rc::new(|cx| cx.quit()),
            events: tx,
            tray: None,
            starting: None,
            tray_gen: 0,
            tray_failed: false,
            icon_ok: false,
            tray_error: None,
            hotkeys: None,
            active: None,
            busy: false,
            pending_commit: None,
            failed_for: None,
            recording: false,
            status: ShortcutStatus::Off,
            refused: None,
            flags,
            quitting: false,
            undo: None,
            menu_pages: Vec::new(),
            seen_journal: 0,
            _subs: vec![sub],
            _events_task: task,
        }
    });
    cx.set_global(GlobalBackground(bg.clone()));
    bg.update(cx, |b, cx| b.reconcile(cx));
    bg
}

fn parse_shortcut(text: &str) -> Result<Shortcut, ShortcutError> {
    text.parse()
}

impl Background {
    fn settings(&self, cx: &App) -> AppSettings {
        cx.global::<GlobalState>().0.read(cx).settings.clone()
    }

    // --- What the settings page shows ------------------------------------

    /// The shortcut's registration state.
    pub fn status(&self) -> &ShortcutStatus {
        &self.status
    }

    /// What the shortcut recorder refused, if anything.
    pub fn refused(&self) -> Option<&ShortcutError> {
        self.refused.as_ref()
    }

    /// Why the tray icon could not be created, if it could not.
    pub fn tray_error(&self) -> Option<&str> {
        self.tray_error.as_deref()
    }

    /// Whether the recorder has the keyboard (the shortcut is released).
    #[cfg(test)]
    pub fn recording(&self) -> bool {
        self.recording
    }

    /// Whether the window is hidden.
    #[cfg(test)]
    pub fn concealed(&self) -> bool {
        self.flags.concealed.get()
    }

    // --- Reconciling ------------------------------------------------------

    fn on_state(&mut self, cx: &mut Context<Self>) {
        self.reconcile(cx);
        let journal = cx.global::<GlobalState>().0.read(cx).journal_count;
        if journal != self.seen_journal {
            self.seen_journal = journal;
            if self.tray.is_some() {
                self.refresh_undo(cx);
            }
        }
    }

    /// Whether anything can bring a hidden window back.
    fn way_back(&self) -> bool {
        self.icon_up() || self.active.is_some()
    }

    fn icon_up(&self) -> bool {
        self.tray.is_some() && self.icon_ok
    }

    fn sync_flags(&self) {
        self.flags.way_back.set(self.way_back());
        self.flags.icon.set(self.icon_up());
    }

    /// Makes what exists match the settings.
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        let s = self.settings(cx);
        match (s.keep_running, self.tray.is_some()) {
            (true, false) => self.start_tray(cx),
            (false, true) => {
                // Dropping the tray removes the icon (on another thread: it
                // joins the tray thread).
                if let Some(tray) = self.tray.take() {
                    discard(tray, cx);
                }
                self.tray_gen += 1;
                self.icon_ok = false;
                self.undo = None;
                self.menu_pages.clear();
                cx.default_global::<RecentPages>().tray_live = false;
            }
            _ => {}
        }
        if !s.keep_running {
            self.tray_failed = false;
            if self.starting.is_none() {
                self.tray_error = None;
            }
        }
        if !s.keep_running && self.flags.concealed.get() {
            // Turned off (or undone) while hidden: there would be no way
            // back, so bring the window back.
            self.flags.concealed.set(false);
            self.host.show(None, cx);
        }
        self.reconcile_hotkey(&s, cx);
        self.sync_flags();
        self.ensure_way_back(cx);
        cx.notify();
    }

    /// A hidden window with nothing to bring it back (the icon was lost, the
    /// shortcut went away) is shown at once.
    fn ensure_way_back(&mut self, cx: &mut Context<Self>) {
        if self.flags.concealed.get() && !self.way_back() && !self.quitting {
            self.flags.concealed.set(false);
            self.host.show(None, cx);
        }
    }

    /// Creates the tray off the UI thread: adding the icon talks to Explorer
    /// and can take a while.
    fn start_tray(&mut self, cx: &mut Context<Self>) {
        if self.starting.is_some() || self.tray_failed {
            return;
        }
        self.tray_gen += 1;
        let generation = self.tray_gen;
        let start = Arc::new(TrayStart::default());
        self.starting = Some(start.clone());
        let tx = self.events.clone();
        let on_event: OnTrayEvent = Arc::new(move |ev| {
            let _ = tx.unbounded_send(Event::Tray(generation, ev));
        });
        let backends = self.backends.clone();
        let task = cx.background_executor().spawn(async move {
            // Quit may already have begun: then there is nothing to create.
            if start.is_cancelled() {
                return Ok(());
            }
            // A tray made after quit began puts itself away (`place`): the
            // task below needs the main thread, which will not be there.
            backends.tray(on_event).map(|tray| start.place(tray))
        });
        let start = self.starting.clone();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |b, cx| b.tray_started(start, result, cx))
                .ok();
        })
        .detach();
    }

    fn tray_started(
        &mut self,
        start: Option<Arc<TrayStart>>,
        result: Result<(), op_win::Error>,
        cx: &mut Context<Self>,
    ) {
        self.starting = None;
        match result {
            Ok(()) => {
                // The tray, unless quit took it first.
                if let Some(tray) = start.and_then(|s| s.take()) {
                    if self.quitting || !self.settings(cx).keep_running {
                        // Not wanted any more by the time it was ready.
                        discard(tray, cx);
                    } else {
                        self.tray = Some(tray);
                        self.icon_ok = true;
                        self.tray_error = None;
                        cx.default_global::<RecentPages>().tray_live = true;
                        self.push_menu(cx);
                        self.refresh_undo(cx);
                    }
                }
            }
            Err(e) => {
                log::warn!("tray icon: {e}");
                self.tray_error = Some(e.to_string());
                self.tray_failed = true;
            }
        }
        self.reconcile(cx);
    }

    fn reconcile_hotkey(&mut self, s: &AppSettings, cx: &mut Context<Self>) {
        let (wanted, refused) = if s.keep_running && s.global_shortcut && !self.recording {
            match parse_shortcut(&s.shortcut) {
                Ok(sc) => (Some(sc), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, None)
        };
        if let Some(e) = refused {
            self.status = ShortcutStatus::Refused(e);
        }
        if self.busy {
            // `registered` reconciles again when it finishes.
            return;
        }
        if wanted.is_none() {
            self.failed_for = None;
        }
        if wanted == self.active {
            if wanted.is_none() {
                if !self.status_is_refused() {
                    self.status = ShortcutStatus::Off;
                }
                if !(s.keep_running && s.global_shortcut) {
                    // Nothing wants the hotkey thread any more.
                    if let Some(h) = self.hotkeys.take() {
                        discard(h, cx);
                    }
                }
            }
            return;
        }
        if wanted.is_some() && wanted == self.failed_for {
            return;
        }
        if self.hotkeys.is_none() && !self.ensure_hotkeys(wanted) {
            return;
        }
        self.register(wanted, None, cx);
    }

    fn status_is_refused(&self) -> bool {
        matches!(self.status, ShortcutStatus::Refused(_))
    }

    /// Creates the hotkey backend. On failure records the status and returns
    /// false.
    fn ensure_hotkeys(&mut self, wanted: Option<Shortcut>) -> bool {
        if self.hotkeys.is_some() {
            return true;
        }
        let tx = self.events.clone();
        let on_press: OnPress = Arc::new(move || {
            let _ = tx.unbounded_send(Event::HotkeyPressed);
        });
        match self.backends.hotkeys(on_press) {
            Ok(h) => {
                self.hotkeys = Some(h);
                true
            }
            Err(e) => {
                log::warn!("hotkey: {e}");
                if let Some(wanted) = wanted {
                    self.failed_for = Some(wanted);
                    self.status = ShortcutStatus::Failed {
                        wanted,
                        detail: e.to_string(),
                        active: None,
                    };
                }
                false
            }
        }
    }

    /// Registers `wanted` (or releases the hotkey) on the background
    /// executor. With `commit` = (new, previous), `wanted` is a shortcut the
    /// user just recorded: it is saved once it registers, and `previous` is
    /// registered again if it does not.
    fn register(
        &mut self,
        wanted: Option<Shortcut>,
        commit: Option<(Shortcut, Shortcut)>,
        cx: &mut Context<Self>,
    ) {
        let Some(hk) = self.hotkeys.clone() else {
            return;
        };
        self.busy = true;
        let task = cx.background_executor().spawn(async move {
            let result = hk.set(wanted);
            // A failed change of shortcut puts the previous one back.
            let restored = match (&result, commit) {
                (Err(_), Some((_, previous))) => hk.set(Some(previous)).is_ok(),
                _ => false,
            };
            (result, restored)
        });
        cx.spawn(async move |this, cx| {
            let (result, restored) = task.await;
            this.update(cx, |b, cx| {
                b.registered(wanted, commit, result, restored, cx)
            })
            .ok();
        })
        .detach();
    }

    fn registered(
        &mut self,
        wanted: Option<Shortcut>,
        commit: Option<(Shortcut, Shortcut)>,
        result: Result<(), HotkeyError>,
        restored: bool,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match result {
            Ok(()) => {
                self.active = wanted;
                self.failed_for = None;
                self.status = wanted.map_or(ShortcutStatus::Off, ShortcutStatus::Active);
                if let Some((new, _)) = commit {
                    self.refused = None;
                    self.store_shortcut(new, cx);
                }
            }
            Err(e) => {
                if let Some((_, previous)) = commit {
                    // The previous shortcut stays (put back above).
                    self.active = restored.then_some(previous);
                } else {
                    self.failed_for = wanted;
                }
                let target = wanted.or(self.active);
                self.status = match (e, target) {
                    (HotkeyError::InUse, Some(wanted)) => ShortcutStatus::InUse {
                        wanted,
                        active: self.active,
                    },
                    (HotkeyError::Invalid(err), _) => ShortcutStatus::Refused(err),
                    (e, Some(wanted)) => ShortcutStatus::Failed {
                        wanted,
                        detail: e.to_string(),
                        active: self.active,
                    },
                    (_, None) => ShortcutStatus::Off,
                };
            }
        }
        self.sync_flags();
        cx.notify();
        match self.pending_commit.take() {
            Some(sc) => self.commit_shortcut(sc, cx),
            // Also lets go of the hotkey thread once nothing wants it.
            None => self.reconcile(cx),
        }
    }

    fn store_shortcut(&mut self, sc: Shortcut, cx: &mut Context<Self>) {
        let state = cx.global::<GlobalState>().0.clone();
        state.update(cx, |s, cx| {
            s.change(
                "shortcut",
                Value::Text(sc.to_string()),
                format!("Global shortcut set to {sc}"),
                cx,
            )
        });
    }

    /// Whether the shortcut the settings ask for is not live: another program
    /// holds it, or it was refused or failed, and nothing is registered. The
    /// page then shows the switch as off, though the setting stays on (so it
    /// is tried again at the next start).
    pub fn shortcut_wanted_but_not_live(&self, cx: &App) -> bool {
        let s = self.settings(cx);
        s.keep_running
            && s.global_shortcut
            && match &self.status {
                ShortcutStatus::InUse { active, .. } | ShortcutStatus::Failed { active, .. } => {
                    active.is_none()
                }
                ShortcutStatus::Refused(_) => true,
                ShortcutStatus::Off | ShortcutStatus::Active(_) => false,
            }
    }

    /// The user clicked the switch that shows off though the setting is on:
    /// try the shortcut again (the other program may have let go of it).
    pub fn retry_shortcut(&mut self, cx: &mut Context<Self>) {
        self.failed_for = None;
        self.refused = None;
        self.reconcile(cx);
    }

    // --- The shortcut recorder -------------------------------------------

    /// The recorder has the keyboard: release the global shortcut, or it
    /// would swallow the combination being recorded.
    pub fn begin_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording {
            return;
        }
        self.recording = true;
        self.refused = None;
        self.reconcile(cx);
    }

    /// The recorder gave up: the shortcut comes back.
    pub fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        self.recording = false;
        self.reconcile(cx);
    }

    /// The recorder heard something that is not allowed.
    pub fn refuse_shortcut(&mut self, error: ShortcutError, cx: &mut Context<Self>) {
        self.recording = false;
        self.refused = Some(error);
        self.reconcile(cx);
    }

    /// The user recorded `sc`. If the shortcut is live it is registered
    /// first, and only saved if that works; if another program holds it, the
    /// previous shortcut stays and the status says so.
    pub fn commit_shortcut(&mut self, sc: Shortcut, cx: &mut Context<Self>) {
        self.recording = false;
        self.refused = None;
        if self.busy {
            self.pending_commit = Some(sc);
            return;
        }
        let s = self.settings(cx);
        let previous = parse_shortcut(&s.shortcut).unwrap_or(Shortcut::DEFAULT);
        let live = s.keep_running && s.global_shortcut;
        if sc == previous {
            // Unchanged: put back whatever the recording released.
            self.failed_for = None;
            self.reconcile(cx);
        } else if !live {
            // Nothing is registered, so there is nothing to conflict with
            // yet; it is checked when the shortcut is switched on.
            self.status = ShortcutStatus::Off;
            self.store_shortcut(sc, cx);
            cx.notify();
        } else if self.ensure_hotkeys(Some(sc)) {
            self.register(Some(sc), Some((sc, previous)), cx);
        }
    }

    // --- Summon, hide, quit ----------------------------------------------

    fn handle(&mut self, ev: Event, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        match ev {
            Event::HotkeyPressed => self.toggle(false, cx),
            // A tray that has been dropped since: its late events are void.
            Event::Tray(generation, _) if generation != self.tray_gen => {}
            Event::Tray(_, ev) => self.handle_tray(ev, cx),
        }
    }

    fn handle_tray(&mut self, ev: TrayEvent, cx: &mut Context<Self>) {
        match ev {
            TrayEvent::Toggle => self.toggle(true, cx),
            TrayEvent::Open => self.summon(None, cx),
            TrayEvent::Page(i) => {
                if let Some(id) = self.menu_pages.get(i).copied() {
                    self.summon(Some(id), cx);
                }
            }
            TrayEvent::Undo => {
                if let Some((id, _)) = self.undo.clone() {
                    crate::state::undo_change(id, cx);
                }
            }
            TrayEvent::Quit => self.request_quit(cx),
            TrayEvent::Lost => {
                // Explorer restarted and the icon could not be added again.
                if self.tray.is_none() {
                    return;
                }
                self.icon_ok = false;
                self.tray_error = Some(
                    "The tray icon was lost when Windows Explorer restarted and could not be \
                     added again. Switch background mode off and on to try again."
                        .into(),
                );
                self.sync_flags();
                self.ensure_way_back(cx);
                cx.notify();
            }
            TrayEvent::Restored => {
                if self.tray.is_some() {
                    self.icon_ok = true;
                    self.tray_error = None;
                    self.sync_flags();
                    cx.notify();
                }
            }
        }
    }

    /// Quits after the current update: the quit path updates this entity
    /// (`shutdown`), so it must not start inside one of its updates. (On
    /// Windows GPUI's `quit` only posts a message anyway.)
    fn request_quit(&mut self, cx: &mut Context<Self>) {
        let quit = self.quit.clone();
        cx.defer(move |cx| quit(cx));
    }

    /// The window could not be opened again. With the tray icon still there
    /// it stays hidden and the icon can try again (and has Quit). A shortcut
    /// alone is not enough: with no window and no icon there would be no Quit
    /// either, so the process would be running with no way to end it. Quit.
    fn window_lost(&mut self, cx: &mut Context<Self>) {
        if self.quitting || self.host.is_open(cx) {
            return;
        }
        if self.icon_up() {
            self.flags.concealed.set(true);
        } else {
            log::error!("the window could not be reopened and nothing can bring it back: quitting");
            self.request_quit(cx);
        }
    }

    /// The shortcut or a left click on the icon: hide the window if it is
    /// the one in front, otherwise bring it up.
    fn toggle(&mut self, from_tray: bool, cx: &mut Context<Self>) {
        let front = self.host.is_open(cx) && self.host.is_foreground(from_tray, cx);
        if front {
            self.hide(cx)
        } else {
            self.summon(None, cx)
        }
    }

    /// Shows the window (opening it if hidden), on `page` if given.
    pub fn summon(&mut self, page: Option<PageId>, cx: &mut Context<Self>) {
        self.flags.concealed.set(false);
        self.host.show(page, cx);
    }

    /// Hides the window.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        // With nothing to bring it back, hiding would strand the window.
        if self.quitting || !self.way_back() {
            return;
        }
        // The recorder goes with the window and its blur may never be seen:
        // take the keyboard back from it so the shortcut can summon again.
        let was_recording = std::mem::take(&mut self.recording);
        self.flags.concealed.set(true);
        self.host.hide(cx);
        if was_recording {
            self.reconcile(cx);
        }
    }

    /// Lets go of the OS pieces for good (the app is quitting): the tray icon
    /// is removed and the hotkey released when the returned value is dropped.
    fn take_backends(&mut self, cx: &mut Context<Self>) -> Teardown {
        self.quitting = true;
        self.flags.way_back.set(false);
        self.flags.icon.set(false);
        cx.default_global::<RecentPages>().tray_live = false;
        self.tray_gen += 1;
        let mut trays: Vec<Box<dyn Tray>> = self.tray.take().into_iter().collect();
        // A tray still being made: stop it, and take it if it is ready.
        if let Some(start) = self.starting.take() {
            trays.extend(start.cancel());
        }
        Teardown {
            _trays: trays,
            _hotkeys: self.hotkeys.take(),
        }
    }

    // --- The tray menu ----------------------------------------------------

    fn push_menu(&mut self, cx: &mut Context<Self>) {
        let Some(tray) = &self.tray else {
            return;
        };
        let recent = cx.default_global::<RecentPages>().pages.clone();
        let mut pages = Vec::new();
        let mut titles = Vec::new();
        for id in recent.into_iter().take(MAX_RECENT) {
            if let Some(p) = registry::page(id) {
                pages.push(id);
                titles.push(p.title.to_string());
            }
        }
        self.menu_pages = pages;
        tray.set_menu(TrayMenu {
            recent_pages: titles,
            undo: self.undo.as_ref().map(|(_, d)| d.clone()),
        });
    }

    /// Looks up the last undoable change on the background executor and
    /// refreshes the tray menu; the journal is never read on a click.
    fn refresh_undo(&mut self, cx: &mut Context<Self>) {
        let Some(services) = cx.try_global::<Services>() else {
            return;
        };
        let journal = services.journal.clone();
        let task = cx.background_executor().spawn(async move {
            let j = journal.lock().ok()?;
            let records = j.list().ok()?;
            records
                .into_iter()
                .find(|r| r.can_undo())
                .map(|r| (r.id, r.description))
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            this.update(cx, |b, cx| {
                if b.undo != found {
                    b.undo = found;
                    b.push_menu(cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

/// A tray being created on the background executor, shared with the task
/// that creates it. The tray goes through a slot under a lock so that exactly
/// one side ends up owning it, whichever of "quit began" and "the tray is
/// ready" comes first: a tray made after quit began is dropped (its icon
/// removed) by the thread that made it, because the main-thread task that
/// would receive it never runs once the message loop has ended.
#[derive(Default)]
struct TrayStart {
    state: std::sync::Mutex<TrayStartState>,
}

#[derive(Default)]
struct TrayStartState {
    cancelled: bool,
    tray: Option<Box<dyn Tray>>,
}

impl TrayStart {
    fn lock(&self) -> std::sync::MutexGuard<'_, TrayStartState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// The creating thread hands over the finished tray. If quit has begun
    /// the tray is dropped here, on this thread, removing its icon.
    fn place(&self, tray: Box<dyn Tray>) {
        let rejected = {
            let mut s = self.lock();
            if s.cancelled {
                Some(tray)
            } else {
                s.tray = Some(tray);
                None
            }
        };
        drop(rejected);
    }

    /// The main thread takes the tray, if there is one.
    fn take(&self) -> Option<Box<dyn Tray>> {
        self.lock().tray.take()
    }

    /// Quit has begun: nothing more is created, and a tray that is already
    /// waiting in the slot is returned to be torn down.
    fn cancel(&self) -> Option<Box<dyn Tray>> {
        let mut s = self.lock();
        s.cancelled = true;
        s.tray.take()
    }
}

/// The tray icon and hotkey on their way out.
struct Teardown {
    _trays: Vec<Box<dyn Tray>>,
    _hotkeys: Option<Arc<dyn Hotkeys>>,
}

// `Box<dyn Tray>` and `Arc<dyn Hotkeys>` are `Send` (both traits are
// `Send + Sync`), so a `Teardown` can be dropped on another thread.

// --- Entry points the rest of the app uses ----------------------------------

fn controller(cx: &App) -> Option<Entity<Background>> {
    cx.try_global::<GlobalBackground>().map(|g| g.0.clone())
}

/// Records that a page was opened (for the tray's recent pages). Cheap and
/// safe to call from anywhere, including inside a controller update: the
/// menu refresh is deferred.
pub fn note_page(id: PageId, cx: &mut App) {
    let recents = cx.default_global::<RecentPages>();
    if recents.pages.first() == Some(&id) {
        return;
    }
    recents.pages.retain(|p| *p != id);
    recents.pages.insert(0, id);
    recents.pages.truncate(MAX_RECENT * 2);
    if !recents.tray_live {
        return;
    }
    if let Some(bg) = controller(cx) {
        cx.defer(move |cx| bg.update(cx, |b, cx| b.push_menu(cx)));
    }
}

/// Brings the window forward: a second copy of the app was started on the
/// same settings folder. Falls back to plain activation without a controller.
pub fn summon(cx: &mut App) {
    match controller(cx) {
        Some(bg) => bg.update(cx, |b, cx| b.summon(None, cx)),
        None => {
            cx.activate(true);
            for w in cx.windows() {
                w.update(cx, |_, window, _| window.activate_window()).ok();
            }
        }
    }
}

/// Whether closing the last window should keep the app running: it was
/// hidden to the tray on purpose.
pub fn keep_alive(cx: &App) -> bool {
    // Not `controller(cx).read(cx)`: this runs inside `remove_window`, which
    // `hide` calls while the controller is being updated.
    cx.try_global::<GlobalFlags>()
        .is_some_and(|f| f.0.concealed.get())
}

/// Whether closing the last window quits the app (the window-closed observer
/// asks this; see `main.rs`).
pub fn quit_when_closed(cx: &App) -> bool {
    cx.windows().is_empty() && !keep_alive(cx)
}

/// The window could not be opened again (called by the real host). Decided
/// after the current update, outside whatever called this.
pub fn reopen_failed(cx: &mut App) {
    if let Some(bg) = controller(cx) {
        cx.defer(move |cx| bg.update(cx, |b, cx| b.window_lost(cx)));
    }
}

/// Moves a value to the background executor to be dropped there: the tray and
/// hotkey backends join their threads when dropped.
fn discard<T: Send + 'static>(value: T, cx: &mut App) {
    cx.background_executor()
        .spawn(async move { drop(value) })
        .detach();
}

/// The window's close button. Returns whether the window may close (and so
/// the app quit). With background mode on and "close hides" set it hides to
/// the tray instead; the hide runs after this returns, outside the close
/// message.
pub fn close_requested(cx: &mut App) -> bool {
    let Some(bg) = controller(cx) else {
        return true;
    };
    let hides = {
        let state = cx.global::<GlobalState>().0.read(cx);
        state.settings.keep_running && state.settings.close_hides
    };
    // Without the tray icon hiding would leave nothing to click (a shortcut
    // alone has no Quit), so the close button closes. The flag is a plain
    // cell, not a controller read.
    let icon = cx
        .try_global::<GlobalFlags>()
        .is_some_and(|f| f.0.icon.get());
    if !hides || !icon {
        return true;
    }
    cx.defer(move |cx| bg.update(cx, |b, cx| b.hide(cx)));
    false
}

/// Quit path: removes the tray icon and releases the hotkey. The returned
/// task finishes when they are gone; the app waits for it while quitting.
pub fn shutdown(cx: &mut App) -> Task<()> {
    let Some(bg) = controller(cx) else {
        return Task::ready(());
    };
    let teardown = bg.update(cx, |b, cx| b.take_backends(cx));
    cx.background_executor().spawn(async move {
        // Dropping stops the two threads (each unregisters on the way out).
        drop(teardown);
    })
}

#[cfg(test)]
mod tests;
