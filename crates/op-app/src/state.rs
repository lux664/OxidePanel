//! Application state shared by the shell and pages, and the services pages
//! use (launcher, journal, toasts).
//!
//! Both are GPUI globals: [`GlobalState`] holds the [`AppState`] entity
//! (observe it to react to settings changes), [`Services`] holds the rest.

use crate::settings::{self, AppSettings, DataDir};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{App, AppContext, Context, Entity, Global, Task};
use op_core::{
    ApplyError, ChangeApplier, ChangeId, ChangeOp, NewChange, Scope, SearchIndex, SettingEntry,
    Value,
};
use op_journal::{AreaRouter, Journal, JournalConfig, JournalError, LazyJournal, RecordOptions};
use op_ui::controls::{Toast, Toasts};
use op_ui::theme::{self, AccentPalette, ColorMode, ThemeFile, ThemeOptions, ThemeRegistry, color};
use op_win::WatchGuard;
use op_win::appearance::{AppMode, AppearanceRead, AppearanceSnapshot, Rgb, SystemAppearance};
use op_win::launcher::Launcher;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long after the last change to a key it is journalled.
const JOURNAL_DELAY: Duration = Duration::from_millis(500);

/// Everything read at startup, off the UI thread.
pub struct Loaded {
    pub data_dir: DataDir,
    pub settings: AppSettings,
    pub settings_error: Option<String>,
    pub user_themes: Vec<(PathBuf, ThemeFile)>,
    pub theme_errors: Vec<(PathBuf, String)>,
    pub system: Option<AppearanceSnapshot>,
    pub index: SearchIndex,
    pub watch: Option<(WatchGuard, mpsc::UnboundedReceiver<()>)>,
}

/// Blocking: reads settings, user themes and the system appearance, builds
/// the search index, and subscribes to accent changes. Run it on the
/// background executor.
pub fn load(data_dir: DataDir, entries: Vec<SettingEntry>) -> Loaded {
    let (settings, settings_error) = AppSettings::load(&data_dir);
    let (user_themes, theme_errors) = theme::load_theme_dir(&data_dir.themes_dir());
    let reader = SystemAppearance::new().map_err(|e| log::warn!("{e}")).ok();
    let system = reader
        .as_ref()
        .and_then(|r| r.snapshot().map_err(|e| log::warn!("{e}")).ok());
    let watch = reader.and_then(|r| {
        let (tx, rx) = mpsc::unbounded();
        r.watch(Box::new(move || {
            let _ = tx.unbounded_send(());
        }))
        .map_err(|e| log::warn!("{e}"))
        .ok()
        .map(|guard| (guard, rx))
    });
    Loaded {
        data_dir,
        settings,
        settings_error,
        user_themes,
        theme_errors,
        system,
        index: SearchIndex::new(entries),
        watch,
    }
}

fn rgb_to_hsla(c: Rgb) -> gpui::Hsla {
    color::hex(c.to_u32())
}

/// The shared application state.
pub struct AppState {
    pub data_dir: DataDir,
    pub settings: AppSettings,
    pub themes: ThemeRegistry,
    /// Theme files that failed to load, with the reason.
    pub theme_errors: Vec<(PathBuf, String)>,
    pub settings_error: Option<String>,
    pub system: Option<AppearanceSnapshot>,
    /// Whether Windows is in dark mode (from GPUI's window appearance, which
    /// is updated live, falling back to the snapshot).
    pub system_dark: bool,
    pub index: Arc<SearchIndex>,
    /// Theme and mode for this run only (command line); never saved.
    /// Cleared when the user picks a theme or mode.
    pub run_theme: Option<String>,
    pub run_mode: Option<ColorMode>,
    /// Changes waiting to be journalled, by key: the value before the first
    /// of a burst, the description, and the timer. Dragging a slider makes
    /// one journal entry, not one per step.
    pending: HashMap<String, (Value, String, Task<()>)>,
    /// Bumped after every successful undo or redo (any area). A page
    /// showing system state observes `AppState` and reloads when this
    /// changes.
    pub undo_count: u64,
    /// Bumped after every change recorded in the journal, so the history
    /// page can reload.
    pub journal_count: u64,
    /// Where the undo journal lives. `None`: `<data dir>\journal` (tests and
    /// `--data-dir` runs). The app sets `%LOCALAPPDATA%\OxidePanel\journal`
    /// for normal runs, because undo history belongs to one PC and must not
    /// roam with `%APPDATA%`.
    pub journal_dir: Option<PathBuf>,
    save_task: Option<Task<()>>,
    _watch: Option<WatchGuard>,
    _watch_task: Option<Task<()>>,
}

impl AppState {
    pub fn new(mut loaded: Loaded, cx: &mut Context<Self>) -> AppState {
        let mut themes = ThemeRegistry::builtin();
        themes.add_user(std::mem::take(&mut loaded.user_themes));
        let system_dark = loaded.system.is_some_and(|s| s.app_mode == AppMode::Dark);
        let (guard, watch_task) = match loaded.watch.take() {
            Some((guard, mut rx)) => {
                let task = cx.spawn(async move |this, cx| {
                    while rx.next().await.is_some() {
                        // Coalesce bursts (Windows sends several at once).
                        cx.background_executor()
                            .timer(Duration::from_millis(150))
                            .await;
                        while rx.try_recv().is_ok() {}
                        let snap = cx
                            .background_executor()
                            .spawn(async {
                                SystemAppearance::new().and_then(|r| r.snapshot()).ok()
                            })
                            .await;
                        if this
                            .update(cx, |this, cx| {
                                if snap.is_some() && snap != this.system {
                                    this.system = snap;
                                    this.apply_theme(cx);
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                (Some(guard), Some(task))
            }
            None => (None, None),
        };
        AppState {
            data_dir: loaded.data_dir,
            settings: loaded.settings,
            themes,
            theme_errors: loaded.theme_errors,
            settings_error: loaded.settings_error,
            system: loaded.system,
            system_dark,
            index: Arc::new(loaded.index),
            run_theme: None,
            run_mode: None,
            pending: HashMap::new(),
            undo_count: 0,
            journal_count: 0,
            journal_dir: None,
            save_task: None,
            _watch: guard,
            _watch_task: watch_task,
        }
    }

    /// The undo journal's directory (see [`AppState::journal_dir`]). Test
    /// builds add a fresh sub-folder per app when none is set, so tests
    /// never share (and so never lock each other out of) a journal.
    pub fn journal_location(&self) -> PathBuf {
        if let Some(d) = &self.journal_dir {
            return d.clone();
        }
        let dir = self.data_dir.root().join("journal");
        #[cfg(test)]
        let dir = {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            dir.join(format!(
                "t{nanos:x}-{}",
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
        };
        dir
    }

    /// The accent the theme uses: the custom one, or Windows'.
    pub fn accent(&self) -> AccentPalette {
        match settings::parse_accent(&self.settings.accent) {
            Some(Some(hex)) => AccentPalette::from_base(color::hex(hex)),
            _ => match self.system {
                Some(s) => AccentPalette {
                    base: rgb_to_hsla(s.accent),
                    light: s.accent_light.map(rgb_to_hsla),
                    dark: s.accent_dark.map(rgb_to_hsla),
                },
                None => AccentPalette::default(),
            },
        }
    }

    pub fn theme_options(&self) -> ThemeOptions {
        ThemeOptions {
            mode: self.run_mode.unwrap_or(self.settings.mode),
            system_dark: self.system_dark,
            accent: self.accent(),
            density: self.settings.density,
            font_family: self.settings.font_family.clone(),
            font_size: self.settings.font_size,
            translucent: self.settings.translucent,
        }
    }

    /// Resolves and installs the theme. Every window redraws.
    pub fn apply_theme(&self, cx: &mut App) {
        let name = self.theme_name();
        match self.themes.resolve(name, &self.theme_options()) {
            Ok(t) => theme::set_theme(t, cx),
            Err(e) => log::error!("theme `{name}`: {e}"),
        }
    }

    /// The theme in use: the run override, or the saved one.
    pub fn theme_name(&self) -> &str {
        self.run_theme.as_deref().unwrap_or(&self.settings.theme)
    }

    pub fn set_system_dark(&mut self, dark: bool, cx: &mut Context<Self>) {
        if self.system_dark != dark {
            self.system_dark = dark;
            self.apply_theme(cx);
            cx.notify();
        }
    }

    /// Changes one setting: applies it instantly and saves it. The journal
    /// entry (and its toast with Undo) follows half a second after the last
    /// change to the same key, so a burst (a slider drag) is one entry.
    pub fn change(
        &mut self,
        key: &str,
        value: Value,
        description: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = self.settings.get(key) else {
            return;
        };
        // Picking a theme or mode ends a command-line override, even when
        // the pick equals the saved value.
        let had_override = match key {
            "theme" => self.run_theme.take().is_some(),
            "mode" => self.run_mode.take().is_some(),
            _ => false,
        };
        if before == value {
            if had_override {
                self.apply_theme(cx);
                cx.notify();
            }
            return;
        }
        if let Err(e) = self.settings.set(key, &value) {
            log::error!("{e}");
            return;
        }
        self.after_change(cx);
        let before = match self.pending.remove(key) {
            Some((first, _, _timer)) => first,
            None => before,
        };
        let k = key.to_string();
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(JOURNAL_DELAY).await;
            this.update(cx, |this, cx| this.flush_change(&k, cx)).ok();
        });
        self.pending
            .insert(key.into(), (before, description.into(), timer));
    }

    /// Journals a pending change now.
    fn flush_change(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some((before, description, timer)) = self.pending.remove(key) else {
            return;
        };
        // We may be running inside this timer: let it finish.
        timer.detach();
        let Some(after) = self.settings.get(key) else {
            return;
        };
        if before == after {
            return;
        }
        record_change(
            NewChange::reversible(
                description,
                vec![ChangeOp {
                    area: settings::AREA.into(),
                    key: key.into(),
                    scope: Scope::User,
                    before,
                    after,
                }],
            ),
            cx,
        );
    }

    /// Changes a stored-only flag (no journal; nothing to undo in Windows).
    /// Tests only since the stored-only Replace Control Panel toggle went.
    #[cfg(test)]
    pub fn set_flag(&mut self, f: impl FnOnce(&mut AppSettings), cx: &mut Context<Self>) {
        f(&mut self.settings);
        self.after_change(cx);
    }

    /// Applies ops coming back from an undo.
    pub fn apply_ops(&mut self, ops: &[ChangeOp], cx: &mut Context<Self>) {
        for op in ops {
            self.pending.remove(&op.key);
            if let Err(e) = self.settings.set(&op.key, &op.after) {
                log::error!("undo: {e}");
            }
        }
        self.after_change(cx);
    }

    fn after_change(&mut self, cx: &mut Context<Self>) {
        self.apply_theme(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Saves after a short pause, on the background executor, so dragging a
    /// slider writes the file once.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        let dir = self.data_dir.clone();
        self.save_task = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move { settings.save(&dir) })
                .await;
            if let Err(e) = result {
                log::error!("saving settings: {e}");
            }
        }));
    }

    /// Remembers that the welcome tour was shown. Saves now, and answers
    /// whether the file took it. (A save still waiting holds the settings
    /// without the mark: this one, with everything in it, replaces it.)
    pub fn mark_tour_seen(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        self.settings.tour_seen = true;
        self.save_task = None;
        let settings = self.settings.clone();
        let dir = self.data_dir.clone();
        let save = cx
            .background_executor()
            .spawn(async move { settings.save(&dir) });
        cx.spawn(async move |this, cx| {
            let result = save.await;
            if let Err(e) = &result {
                log::error!("saving settings: {e}");
                // Not shown, so a later save must not say it was.
                this.update(cx, |s, _| s.settings.tour_seen = false).ok();
            }
            result.is_ok()
        })
    }

    /// Re-reads the user theme folder (off the UI thread).
    pub fn reload_themes(&mut self, cx: &mut Context<Self>) {
        let dir = self.data_dir.themes_dir();
        cx.spawn(async move |this, cx| {
            let (themes, errors) = cx
                .background_executor()
                .spawn(async move { theme::load_theme_dir(&dir) })
                .await;
            this.update(cx, |this, cx| {
                let mut reg = ThemeRegistry::builtin();
                reg.add_user(themes);
                this.themes = reg;
                this.theme_errors = errors;
                this.apply_theme(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// The app state as a global.
pub struct GlobalState(pub Entity<AppState>);

impl Global for GlobalState {}

/// Services pages use. A global.
pub struct Services {
    pub launcher: Arc<dyn Launcher>,
    /// The undo journal (on disk, opened on first use). Journal calls touch
    /// disk: only call them on the background executor (see
    /// [`record_change`], [`undo_change`] and [`redo_change`]).
    pub journal: Arc<Mutex<Box<dyn Journal + Send>>>,
    /// Appliers for system areas, registered by pages. Used off the UI
    /// thread during undo.
    pub appliers: Arc<Mutex<AreaRouter>>,
    pub toasts: Entity<Toasts>,
    /// The elevated helper session. Changes it made are undone through it
    /// (by the helper journal ids stored with the entry), never through the
    /// page appliers.
    pub helper: Arc<crate::helper::HelperSession>,
}

impl Global for Services {}

/// Shows a toast.
pub fn toast(t: Toast, cx: &mut App) {
    #[cfg(test)]
    cx.default_global::<ToastLog>()
        .0
        .push(t.message.to_string());
    let toasts = cx.global::<Services>().toasts.clone();
    toasts.update(cx, |ts, cx| {
        ts.show(t, cx);
    });
}

/// Every toast message shown, oldest first (tests only: the toast list
/// itself has no reader and drops toasts after their duration).
#[cfg(test)]
#[derive(Default)]
pub struct ToastLog(pub Vec<String>);

#[cfg(test)]
impl Global for ToastLog {}

/// The toast messages shown so far (tests only).
#[cfg(test)]
pub fn shown_toasts(cx: &App) -> Vec<String> {
    cx.try_global::<ToastLog>()
        .map(|l| l.0.clone())
        .unwrap_or_default()
}

/// Records an applied change in the journal (off the UI thread) and shows a
/// toast; reversible changes get an Undo button. If the journal cannot
/// record it, the toast says the change was made but cannot be undone.
pub fn record_change(change: NewChange, cx: &mut App) {
    record_change_with(change, RecordOptions::default(), cx);
}

/// [`record_change`] for a change the elevated helper made: `ids` are its
/// journal ids (from [`crate::helper::capture`]), stored with the entry so
/// undo and redo go through the helper. With no ids this is
/// [`record_change`].
pub fn record_change_ids(change: NewChange, ids: &[u64], cx: &mut App) {
    record_change_with(
        change,
        RecordOptions {
            ext: crate::helper::encode_ids(ids),
            ..RecordOptions::default()
        },
        cx,
    );
}

/// [`record_change`] with journal options (area, scope, opaque data).
pub fn record_change_with(change: NewChange, opts: RecordOptions, cx: &mut App) {
    let journal = cx.global::<Services>().journal.clone();
    let description = change.description.clone();
    let task = cx.background_executor().spawn(async move {
        journal
            .lock()
            .map_err(|e| e.to_string())?
            .record_with_options(change, opts)
            .map_err(|e| e.to_string())
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| match result {
            Ok(record) => {
                let mut t = Toast::new(record.description.clone());
                if record.can_undo() {
                    let id = record.id;
                    t = t.with_undo(move |_, cx| undo_change(id, cx));
                }
                toast(t, cx);
                bump_journal(cx);
            }
            Err(e) => {
                log::error!("journal: {e}");
                toast(
                    Toast::new(format!(
                        "{description}. This change could not be saved to the undo \
                         history ({e}), so it cannot be undone here."
                    )),
                    cx,
                );
            }
        })
    })
    .detach();
}

fn bump_journal(cx: &mut App) {
    let state = cx.global::<GlobalState>().0.clone();
    state.update(cx, |s, cx| {
        s.journal_count += 1;
        cx.notify();
    });
}

/// The message for a failed undo (`redo: false`) or redo. "Changed since"
/// is the calm, common case: nothing was written over the newer value.
pub fn undo_error_message(redo: bool, e: &JournalError) -> String {
    let (verb, done) = if redo {
        ("redo", "redone")
    } else {
        ("undo", "undone")
    };
    match e {
        JournalError::StateChanged { .. }
        | JournalError::ApplyFailed {
            error: ApplyError::Conflict(_),
            rolled_back: true,
        } => format!(
            "This setting has changed since, so nothing was {done}: OxidePanel does not \
             overwrite a newer value."
        ),
        JournalError::ApplyFailed {
            rolled_back: false, ..
        } => {
            format!("Could not {verb} it: {e}. Part of it may have been {done}; check the setting.")
        }
        // The applier's own sentence, without the error type's prefix
        // ("invalid change: ", "could not apply change: ").
        JournalError::ApplyFailed {
            error: ApplyError::Invalid(m) | ApplyError::Failed(m),
            rolled_back: true,
        } => format!("Could not {verb}: {}.", m.trim_end_matches('.')),
        _ => format!("Could not {verb}: {e}"),
    }
}

/// Undoes a journalled change. System-area ops are applied off the UI
/// thread by the registered appliers; app-settings ops are collected and
/// applied to [`AppState`] on the UI thread.
pub fn undo_change(id: ChangeId, cx: &mut App) {
    run_journal_op(id, JournalOp::Undo, cx);
}

/// Redoes an undone change (the history page's Redo).
pub fn redo_change(id: ChangeId, cx: &mut App) {
    run_journal_op(id, JournalOp::Redo, cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JournalOp {
    Undo,
    Redo,
}

fn run_journal_op(id: ChangeId, op: JournalOp, cx: &mut App) {
    let services = cx.global::<Services>();
    let journal = services.journal.clone();
    let appliers = services.appliers.clone();
    let helper = services.helper.clone();
    // Set when an undo or redo of a system environment variable failed after
    // a request went to the helper: the value may have moved, so running
    // programs are told all the same.
    let env_maybe_moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let env_flag = env_maybe_moved.clone();
    let task = cx.background_executor().spawn(async move {
        let storage = |e: std::sync::PoisonError<_>| (JournalError::Storage(format!("{e}")), None);
        // Routed by the helper journal ids stored with the entry, never by
        // its scope: machine-wide changes the UI made itself (power plans,
        // the time zone) undo through their page appliers.
        // `env_area`: a system (all users) environment variable. After its
        // undo or redo this process tells running programs, whether or not
        // the Environment page is open (design A.10).
        let (ids, env_area) = {
            let j = journal.lock().map_err(storage)?;
            let entry = j.entry(id).ok();
            let env_area = entry.as_ref().is_some_and(|e| {
                e.ops
                    .iter()
                    .any(|o| o.area == op_win::environment::AREA_ENV)
            });
            let ext = entry.and_then(|e| e.ext);
            (crate::helper::decode_ids(ext.as_deref()), env_area)
        };
        if let Some(ids) = ids {
            // Start the helper (the one prompt) before taking the journal
            // lock, so a slow prompt never blocks recording other changes.
            helper
                .send(op_proto::Request::Ping)
                .map_err(|f| (JournalError::Storage(f.message()), Some(f.message())))?;
            let mut applier = HelperUndo {
                session: helper,
                ids,
                redo: op == JournalOp::Redo,
                sent: false,
                message: None,
                settled: false,
                never_applied: 0,
            };
            let mut j = journal.lock().map_err(storage)?;
            let result = match op {
                JournalOp::Undo => j.undo(id, &mut applier),
                JournalOp::Redo => j.redo(id, &mut applier),
            };
            if result.is_err() && env_area && applier.sent {
                env_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            return result
                .map(|r| (r.description, Vec::new(), applier.note(op), env_area))
                .map_err(|e| (e, applier.message));
        }
        let mut applier = UndoApplier {
            router: appliers,
            ui_ops: Vec::new(),
        };
        let mut j = journal.lock().map_err(storage)?;
        let record = match op {
            JournalOp::Undo => j.undo(id, &mut applier),
            JournalOp::Redo => j.redo(id, &mut applier),
        }
        .map_err(|e| (e, None))?;
        Ok::<_, (JournalError, Option<String>)>((record.description, applier.ui_ops, None, false))
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| match result {
            Ok((description, ops, note, tell_programs)) => {
                let state = cx.global::<GlobalState>().0.clone();
                state.update(cx, |s, cx| {
                    if !ops.is_empty() {
                        s.apply_ops(&ops, cx);
                    }
                    // Pages observe `AppState` and re-read their data when
                    // this changes.
                    s.undo_count += 1;
                    s.journal_count += 1;
                    cx.notify();
                });
                if tell_programs {
                    // Shared with the page's own call when it is open: calls
                    // close together make one broadcast.
                    crate::pages::system::machine_env::schedule_broadcast(cx);
                }
                let verb = match op {
                    JournalOp::Undo => "Undone",
                    JournalOp::Redo => "Redone",
                };
                // What the helper's answers added (`HelperUndo::note`).
                let text = match note {
                    Some(note) => format!("{verb}: {description}. {note}"),
                    None => format!("{verb}: {description}"),
                };
                toast(Toast::new(text), cx);
            }
            Err((e, message)) => {
                // A helper failure explains itself (`HelperUndo::message`),
                // except a plain conflict, which reads like any other
                // "changed since".
                let message =
                    message.unwrap_or_else(|| undo_error_message(op == JournalOp::Redo, &e));
                toast(Toast::new(message), cx);
                if env_maybe_moved.load(std::sync::atomic::Ordering::SeqCst) {
                    crate::pages::system::machine_env::schedule_broadcast(cx);
                }
                // The setting may have moved (a helper answer that it may
                // have changed, a conflict): open pages read it again.
                let state = cx.global::<GlobalState>().0.clone();
                state.update(cx, |s, cx| {
                    s.undo_count += 1;
                    cx.notify();
                });
                bump_journal(cx);
            }
        })
    })
    .detach();
}

/// Undoes (or redoes) a helper-made change through the helper's journal.
/// The UI journal calls `apply` once per op; the helper is asked once, on
/// the first call, for every id. If one is refused (nothing moved), those
/// already done are put back, so the entry is all or nothing. If one may
/// have changed (sent but not confirmed, a restart needed, an error
/// part-way), nothing is put back on top of it: the entry stays applied
/// with that answer as its last undo, which History shows as sent, and the
/// next Undo settles it from the helper's answer.
struct HelperUndo {
    session: Arc<crate::helper::HelperSession>,
    ids: Vec<u64>,
    redo: bool,
    sent: bool,
    /// What to tell the owner when the helper refused or failed: its own
    /// sentence, and whether a part already done could not be put back.
    /// `None` for a plain conflict (the generic "changed since" reads
    /// better).
    message: Option<String>,
    /// Some id was found already undone (or redone) by an earlier request
    /// that had not been confirmed.
    settled: bool,
    /// How many ids the helper answered "never applied" for: records its
    /// write closed as aborted (Windows accepted nothing), so there is
    /// nothing to undo or redo for them.
    never_applied: usize,
}

/// True when `f` says the request for this id is already done: an earlier
/// undo (or redo) that was not confirmed has landed. For a redo, "not
/// undone" means the change is in effect again.
fn already_done(f: &crate::helper::Failure, redo: bool) -> bool {
    use op_proto::refusal::{ALREADY_UNDONE, NOT_UNDONE};
    match f {
        crate::helper::Failure::Refused(op_proto::HelperError::PolicyDenied { reason }) => {
            reason == ALREADY_UNDONE || (redo && reason == NOT_UNDONE)
        }
        _ => false,
    }
}

/// True when the helper answered that this record never took effect: its
/// write was closed as aborted because Windows accepted nothing (a pending
/// record that reads as before is reconciled as not yet, never as this),
/// so an undo or a redo of it has nothing to do.
fn never_applied(f: &crate::helper::Failure) -> bool {
    matches!(
        f,
        crate::helper::Failure::Refused(op_proto::HelperError::PolicyDenied { reason })
            if reason == op_proto::refusal::NEVER_APPLIED
    )
}

/// True when the helper answered that what this record changed (or the
/// record itself) no longer exists.
fn gone(f: &crate::helper::Failure) -> bool {
    matches!(
        f,
        crate::helper::Failure::Refused(op_proto::HelperError::NotFound { .. })
    )
}

impl HelperUndo {
    /// What a failed run adds when an earlier request for one part landed
    /// after all: that part stays as it is now (empty if none did).
    fn stays(&self) -> String {
        if !self.settled {
            return String::new();
        }
        format!(
            " {}",
            if self.redo {
                crate::helper::EARLIER_REDO_STAYS
            } else {
                crate::helper::EARLIER_UNDO_STAYS
            }
        )
    }

    /// Redoes (or, on a redo, undoes again) the parts in `done`, newest
    /// first, after a later part was refused with nothing moved. False if
    /// one could not be put back.
    fn put_back(&self, done: &[u64]) -> bool {
        let mut ok = true;
        for d in done.iter().rev() {
            if let Err(e) = self.session.send(self.request(*d, !self.redo)) {
                log::error!("could not put back helper change {d}: {e:?}");
                ok = false;
            }
        }
        ok
    }

    /// What the helper's answers add to the "Undone" or "Redone" toast, if
    /// anything.
    fn note(&self, op: JournalOp) -> Option<String> {
        if self.never_applied == self.ids.len() {
            return Some(format!(
                "Windows showed no sign of it, so nothing needed {}.",
                if op == JournalOp::Redo {
                    "redoing"
                } else {
                    "putting back"
                }
            ));
        }
        if self.never_applied > 0 {
            return Some(
                "One part had never taken effect, as far as Windows showed, so it needed nothing."
                    .into(),
            );
        }
        self.settled.then(|| {
            format!(
                "Windows had already made the earlier {}, which was not confirmed when it \
                 was sent.",
                if op == JournalOp::Redo {
                    "redo"
                } else {
                    "undo"
                }
            )
        })
    }

    fn request(&self, id: u64, forward: bool) -> op_proto::Request {
        if forward {
            op_proto::Request::RedoMachineChange { journal_id: id }
        } else {
            op_proto::Request::UndoMachineChange { journal_id: id }
        }
    }
}

impl ChangeApplier for HelperUndo {
    fn apply(&mut self, _: &ChangeOp) -> Result<(), ApplyError> {
        if self.sent {
            return Ok(());
        }
        self.sent = true;
        let order: Vec<u64> = if self.redo {
            self.ids.clone()
        } else {
            self.ids.iter().rev().copied().collect()
        };
        let mut done = Vec::new();
        // The newest part (on an undo) whose target is gone: its sentence.
        let mut missing: Option<String> = None;
        for id in order {
            match self.session.send(self.request(id, self.redo)) {
                Ok(_) => done.push(id),
                // An earlier request for this id landed after all: done, and
                // not ours to put back.
                Err(f) if already_done(&f, self.redo) => self.settled = true,
                // A part that never took effect: nothing to undo or redo for
                // it (nothing before, nothing again), so the other parts are
                // asked too (a part still in effect is never left behind as
                // settled).
                Err(f) if never_applied(&f) => self.never_applied += 1,
                // A part whose target is gone: nothing to undo for it while
                // it is missing. The other parts are still asked, so the
                // answer says whether every part is gone or never applied.
                Err(f) if !self.redo && gone(&f) => {
                    // The helper's lost record says more than a lost target:
                    // the change may still be in effect.
                    let said = f.message_for(false);
                    if missing.is_none() || said.starts_with(crate::helper::RECORD_GONE) {
                        missing = Some(said);
                    }
                }
                Err(f) => {
                    // Put back only after an answer that guarantees nothing
                    // moved; never on top of a change that may still land.
                    let stuck = !f.settle().may_have_changed() && !self.put_back(&done);
                    let conflict = matches!(
                        f,
                        crate::helper::Failure::Refused(op_proto::HelperError::Conflict { .. })
                    );
                    // Not "Nothing was changed." when a part stays undone.
                    let why = if stuck && f == crate::helper::Failure::Unsent {
                        crate::helper::status::HELPER_STOPPED.into()
                    } else {
                        f.message_for(self.redo)
                    };
                    let said = format!("{why}{}", self.stays());
                    let (error, message) = if stuck {
                        // Not all or nothing after all: said in the toast
                        // and kept in History, not only in the log.
                        let m = format!(
                            "{said} {}",
                            if self.redo {
                                crate::helper::REDONE_NOT_PUT_BACK
                            } else {
                                crate::helper::UNDONE_NOT_PUT_BACK
                            }
                        );
                        (ApplyError::Failed(m.clone()), Some(m))
                    } else if conflict {
                        (ApplyError::Conflict(said), None)
                    } else {
                        (ApplyError::Failed(said.clone()), Some(said))
                    };
                    self.message = message;
                    return Err(error);
                }
            }
        }
        if let Some(said) = missing {
            // Every part is gone or never applied: History may offer
            // Dismiss (the sentence ends as the helper's "gone" answer).
            if done.is_empty() {
                self.message = Some(said.clone());
                return Err(ApplyError::Failed(said));
            }
            // Another part was in effect: all or nothing, so it is put back
            // and the entry stays as it is (not offered for dismissal).
            let m = if self.put_back(&done) {
                format!(
                    "{said} Another part was still in effect, so it was not undone.{}",
                    self.stays()
                )
            } else {
                format!(
                    "{said} Another part was in effect, was undone and could not be put \
                     back; check the setting.{}",
                    self.stays()
                )
            };
            self.message = Some(m.clone());
            return Err(ApplyError::Failed(m));
        }
        Ok(())
    }
}

struct UndoApplier {
    router: Arc<Mutex<AreaRouter>>,
    ui_ops: Vec<ChangeOp>,
}

impl ChangeApplier for UndoApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if op.area == settings::AREA {
            if !settings::KEYS.contains(&op.key.as_str()) {
                return Err(ApplyError::Invalid(op.key.clone()));
            }
            self.ui_ops.push(op.clone());
            Ok(())
        } else {
            self.router
                .lock()
                .map_err(|e| ApplyError::Failed(e.to_string()))?
                .apply(op)
        }
    }
}

/// Installs [`Services`]: the given launcher (the real one in the app, a
/// fake in tests), the on-disk journal (opened on first use, in the
/// background), every page's appliers, and toasts. Needs [`GlobalState`].
pub fn install_services(launcher: Arc<dyn Launcher>, cx: &mut App) {
    let mut router = AreaRouter::new();
    for (area, applier) in crate::registry::appliers() {
        router.register(area, applier);
    }
    let toasts = cx.new(|_| Toasts::new());
    let dir = cx.global::<GlobalState>().0.read(cx).journal_location();
    // No I/O here: the journal opens at its first call, below. Values are
    // sealed with the user's Windows account (DPAPI) before they reach disk;
    // tests use a fake key, so no test goes through the real API.
    #[cfg(not(test))]
    let protector: Arc<dyn op_journal::Protector> = Arc::new(op_journal::FnProtector::new(
        op_win::protect::seal_for_user,
        op_win::protect::open_for_user,
    ));
    #[cfg(test)]
    let protector: Arc<dyn op_journal::Protector> = Arc::new(op_journal::FakeProtector::new(1));
    let journal: Arc<Mutex<Box<dyn Journal + Send>>> = Arc::new(Mutex::new(Box::new(
        LazyJournal::new(
            dir,
            JournalConfig {
                create_dir: true,
                ..JournalConfig::user()
            },
        )
        .with_protector(protector),
    )));
    cx.set_global(Services {
        launcher,
        journal: journal.clone(),
        appliers: Arc::new(Mutex::new(router)),
        toasts,
        helper: crate::helper::session(),
    });
    warm_journal(journal, cx);
    warm_helper(crate::helper::session(), cx);
}

/// Asks `helper` once, off the UI thread, whether it could start: that
/// looks at the disk (and the program folder's permissions), which pages
/// never do (until it answers they get the quick answer). Never launches.
/// When it answers, open windows are drawn again once, so a page built
/// before it picks the answer up. No toast: the pages with administrator
/// controls say it in their banner and beside each control.
pub(crate) fn warm_helper(helper: Arc<crate::helper::HelperSession>, cx: &mut App) {
    let task = cx
        .background_executor()
        .spawn(async move { helper.check() });
    cx.spawn(async move |cx| {
        let (_, fresh) = task.await;
        if fresh {
            cx.update(refresh_for_availability);
        }
    })
    .detach();
}

/// Draws the open windows again: the helper's availability is known.
fn refresh_for_availability(cx: &mut App) {
    #[cfg(test)]
    {
        cx.default_global::<AvailabilityRefreshes>().0 += 1;
    }
    cx.refresh_windows();
}

/// How often the windows were drawn again for the helper's availability
/// (tests only).
#[cfg(test)]
#[derive(Default)]
pub struct AvailabilityRefreshes(pub u32);

#[cfg(test)]
impl Global for AvailabilityRefreshes {}

/// Opens the journal in the background now, so a damaged or locked history
/// is reported at start rather than at the first change.
fn warm_journal(journal: Arc<Mutex<Box<dyn Journal + Send>>>, cx: &mut App) {
    let task = cx.background_executor().spawn(async move {
        let j = journal
            .lock()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        let read_only = j.read_only()?;
        // Files it could not erase or tidy (names only, no values): logged
        // here; the History page shows them as a notice.
        if let Some(problem) = j.maintenance_problem() {
            log::warn!("undo history: {problem}");
        }
        Ok::<_, JournalError>(read_only)
    });
    cx.spawn(async move |cx| {
        let message = match task.await {
            Ok(false) => return,
            Ok(true) => "Another OxidePanel window is using this settings folder. Changes made \
                         here still apply, but only that window can undo them."
                .to_string(),
            Err(e) => format!(
                "The undo history could not be opened ({e}). Changes still apply, but \
                 cannot be undone until this is fixed."
            ),
        };
        log::warn!("{message}");
        cx.update(|cx| toast(Toast::new(message), cx));
    })
    .detach();
}

/// Creates a new entity of `AppState` and installs it as the global.
pub fn install_state(loaded: Loaded, cx: &mut App) -> Entity<AppState> {
    let state = cx.new(|cx| AppState::new(loaded, cx));
    cx.set_global(GlobalState(state.clone()));
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry;
    use gpui::TestAppContext;
    use op_core::SearchIndex;
    use op_win::launcher::FakeLauncher;

    /// Real DPAPI and the on-disk journal together, as `install_services`
    /// wires them outside tests. An invented value in a temporary folder:
    /// no system state is read or changed.
    #[test]
    fn the_journal_seals_values_with_the_real_windows_account_key() {
        use op_core::{ChangeOp, NewChange, Scope, Value};
        use op_journal::{FakeApplier, FileJournal, FnProtector, Protector};
        const INVENTED: &str = "invented-value-7f3a-not-a-real-key";
        let dir = std::env::temp_dir().join(format!(
            "oxidepanel-dpapi-journal-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let protector = || -> Arc<dyn Protector> {
            Arc::new(FnProtector::new(
                op_win::protect::seal_for_user,
                op_win::protect::open_for_user,
            ))
        };
        let config = || JournalConfig {
            create_dir: true,
            ..JournalConfig::user()
        };
        let op = ChangeOp {
            area: "test.env".into(),
            key: "user:CONTOSO_TOKEN".into(),
            scope: Scope::User,
            before: Value::Absent,
            after: Value::Text(INVENTED.into()),
        };
        let slot = (op.area.clone(), op.key.clone());
        let on_disk = |needle: &[u8]| {
            std::fs::read_dir(&dir).unwrap().any(|e| {
                let bytes = std::fs::read(e.unwrap().path()).unwrap_or_default();
                bytes.windows(needle.len()).any(|w| w == needle)
            })
        };
        let utf16: Vec<u8> = INVENTED
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();

        let id = {
            let mut j = FileJournal::open_protected(&dir, config(), protector()).unwrap();
            j.record(NewChange::reversible(
                "Added user variable CONTOSO_TOKEN",
                vec![op.clone()],
            ))
            .unwrap()
            .id
        };
        assert!(!on_disk(INVENTED.as_bytes()), "plain value on disk");
        assert!(!on_disk(&utf16), "plain UTF-16 value on disk");
        // The name stays readable: History lists entries without the key.
        assert!(on_disk(b"CONTOSO_TOKEN"));

        // A new open decrypts it, and undo puts the old state back.
        let mut j = FileJournal::open_protected(&dir, config(), protector()).unwrap();
        assert_eq!(j.entry(id).unwrap().ops[0].after, op.after);
        assert_eq!(j.values_unavailable(id).unwrap(), None);
        let mut applier = FakeApplier::default();
        applier.values.insert(slot.clone(), op.after.clone());
        j.undo(id, &mut applier).unwrap();
        assert_eq!(applier.values[&slot], Value::Absent);
        drop(j);
        assert!(!on_disk(INVENTED.as_bytes()), "plain value after undo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn app(dir: &std::path::Path, journal: &std::path::Path) -> TestAppContext {
        let cx = TestAppContext::single();
        let (dir, journal) = (dir.to_path_buf(), journal.to_path_buf());
        cx.update(|cx| {
            op_ui::theme::set_theme(op_ui::theme::Theme::glass(false), cx);
            let loaded = Loaded {
                data_dir: DataDir::at(dir),
                settings: AppSettings::default(),
                settings_error: None,
                user_themes: Vec::new(),
                theme_errors: Vec::new(),
                system: None,
                index: SearchIndex::new(registry::entries()),
                watch: None,
            };
            let st = install_state(loaded, cx);
            st.update(cx, |s, _| s.journal_dir = Some(journal));
            install_services(Arc::new(FakeLauncher::new()), cx);
        });
        cx
    }

    fn toasts(cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| shown_toasts(cx))
    }

    fn change(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let st = cx.global::<GlobalState>().0.clone();
            st.update(cx, |s, cx| {
                s.change(
                    "translucent",
                    Value::Bool(false),
                    "Turned off translucency",
                    cx,
                )
            });
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    /// History survives a restart; a second app on the same folder (while
    /// the first is open) reads it but cannot write, and says so.
    #[test]
    fn journal_is_durable_and_a_second_instance_is_read_only() {
        let root = std::env::temp_dir().join(format!(
            "oxidepanel-durable-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let journal = root.join("journal");
        let mut first = app(&root, &journal);
        first.run_until_parked();
        assert!(toasts(&mut first).is_empty(), "{:?}", toasts(&mut first));
        change(&mut first);
        assert_eq!(
            toasts(&mut first),
            vec!["Turned off translucency".to_string()]
        );

        let mut second = app(&root, &journal);
        second.run_until_parked();
        let t = toasts(&mut second);
        assert!(t[0].contains("Another OxidePanel window"), "{t:?}");
        let listed = second.update(|cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
        });
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].description, "Turned off translucency");
        // Its own change applies, but is not journalled: the toast says so.
        change(&mut second);
        let t = toasts(&mut second);
        assert!(
            t.iter()
                .any(|m| m.contains("could not be saved to the undo history")),
            "{t:?}"
        );
        drop(first);
        drop(second);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_since_is_a_calm_message() {
        let e = JournalError::ApplyFailed {
            error: ApplyError::Conflict("x".into()),
            rolled_back: true,
        };
        assert!(undo_error_message(false, &e).contains("has changed since"));
        assert!(undo_error_message(true, &e).contains("nothing was redone"));
        let e = JournalError::Storage("disk".into());
        assert_eq!(
            undo_error_message(false, &e),
            "Could not undo: journal storage error: disk"
        );
    }
}
