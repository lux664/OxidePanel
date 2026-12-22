//! The Background page: keep OxidePanel running in the notification area and
//! summon it with a global shortcut. Every change applies at once, is saved,
//! and lands in the undo journal (see `background.rs` for what each setting
//! does). Off by default; with background mode off nothing runs.
//!
//! The shortcut recorder is local to this page (no other page records keys).
//!
//! The "Control Panel" section draws the Control Panel redirect's two
//! switches from [`crate::redirect::status::status`]. Both are off by
//! default; only the owner's click changes one (instantly, undoable from
//! History). Opening the page only reads: no prompt, no write.

use super::scaffold;
use crate::background::{Background, GlobalBackground, ShortcutStatus};
use crate::helper::status::AdminStatus;
use crate::page::{PageArgs, PageInfo};
use crate::redirect::status::{Kind, Status, SwitchStatus, text as rtext};
use crate::redirect::{self, RedirectBackend};
use crate::state::{AppState, GlobalState};
use crate::state::{Services, record_change, record_change_ids, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, FocusHandle, Focusable, IntoElement, KeystrokeEvent,
    Render, ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget, Value};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Banner, Button, Card, SettingRow, Toast, Toggle, focus_ring, has_visible_focus, section_header,
};
use op_ui::icons;
use op_win::hotkey::{Key, Modifiers, Shortcut, ShortcutError};

const ID: PageId = PageId::new("app.background");
const CAT: Category = Category::AppSettings;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Behaviour",
    description: "Background mode, the global shortcut, and opening Control Panel items here",
    category: CAT,
    icon: icons::PIN,
    entries: ENTRIES,
    build,
}];

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "app.background.keep-running",
        "Keep running in the background",
        "Stay in the notification area with a tray icon",
        &[
            "tray",
            "system tray",
            "notification area",
            "background",
            "minimize to tray",
            "icon",
        ],
        CAT,
        SettingTarget::anchor(ID, "keep-running"),
    ),
    SettingEntry::new(
        "app.background.shortcut",
        "Global shortcut",
        "A key combination that opens OxidePanel from anywhere",
        &[
            "hotkey",
            "keyboard shortcut",
            "summon",
            "key combination",
            "ctrl alt space",
        ],
        CAT,
        SettingTarget::anchor(ID, "shortcut"),
    ),
    SettingEntry::new(
        "app.background.close-hides",
        "Close button hides to tray",
        "The close button hides the window instead of quitting",
        &["close", "exit", "quit", "minimize to tray"],
        CAT,
        SettingTarget::anchor(ID, "close-hides"),
    ),
    SettingEntry::new(
        "app.background.control-panel",
        "Open Control Panel items in OxidePanel",
        "Replace Control Panel: coming with a later version",
        &[
            "control panel",
            "replace control panel",
            "redirect",
            "default",
            "default control panel",
            "cpl",
            "control.exe",
        ],
        CAT,
        SettingTarget::anchor(ID, "control-panel"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[
    ("keep-running", 1),
    ("close-hides", 1),
    ("shortcut", 2),
    ("control-panel", 3),
];

// --- The Control Panel section ------------------------------------------------

/// One switch as the page draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SwitchView {
    /// The switch shows on (on, or partly on).
    pub on: bool,
    /// A click may change it.
    pub enabled: bool,
    /// The sentence under it: every state has one.
    pub sentence: &'static str,
    /// The short reason beside a switch that cannot be used.
    pub reason: Option<&'static str>,
    /// Offer a "Switch off" button (a stale value, or one that cannot be
    /// read, while the switch shows off).
    pub offer_off: bool,
}

/// Why the second switch cannot be used before the first is on.
pub(crate) const NEEDS_FIRST: &str = "Needs the first switch";

/// Both switches as drawn, from the redirect's status, whether this is a
/// development build, and the administrator helper's status. Pure.
pub(crate) fn redirect_view(
    status: &Status,
    dev_build: bool,
    admin: AdminStatus,
) -> (SwitchView, SwitchView) {
    fn base(s: &SwitchStatus) -> SwitchView {
        let on = matches!(s.kind, Kind::On | Kind::PartlyOn);
        SwitchView {
            on,
            enabled: if on {
                s.can_switch_off
            } else {
                s.can_switch_on
            },
            sentence: s.sentence,
            reason: None,
            offer_off: !on && s.can_switch_off,
        }
    }
    let off_here = |mut v: SwitchView, reason: &'static str| {
        v.enabled = false;
        v.offer_off = false;
        v.reason = Some(reason);
        v
    };
    let mut cpl = base(&status.cpl);
    let mut control = base(&status.control);
    if dev_build {
        cpl = off_here(cpl, "Off in this build");
        cpl.sentence = rtext::DEV_BUILD;
        control = off_here(control, "Off in this build");
        control.sentence = rtext::DEV_BUILD;
        return (cpl, control);
    }
    if !admin.usable {
        control = off_here(control, admin.label_or_default());
    } else if !control.on && !control.enabled && status.cpl.kind != Kind::On {
        control.reason = Some(NEEDS_FIRST);
    }
    if !cpl.enabled && !cpl.offer_off && cpl.reason.is_none() && status.cpl.kind == Kind::NotOurs {
        cpl.reason = Some("Left alone");
    }
    (cpl, control)
}

/// The History line of a change to the machine-wide switch.
fn control_description(on: bool) -> &'static str {
    if on {
        "Control Panel (control.exe) opens in OxidePanel for this computer"
    } else {
        "Control Panel (control.exe) no longer opens in OxidePanel"
    }
}

/// The section's own state.
struct RedirectSection {
    backend: RedirectBackend,
    /// `None` until the first read has come back.
    status: Option<Status>,
    busy: bool,
}

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| BackgroundPage::new(anchor, window, cx)).into()
}

pub struct BackgroundPage {
    state: Entity<AppState>,
    redirect: RedirectSection,
    /// `None` only in a run where background mode was never installed.
    background: Option<Entity<Background>>,
    scroll: ScrollHandle,
    recorder: Entity<ShortcutRecorder>,
    _subs: Vec<Subscription>,
}

impl BackgroundPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let background = cx.try_global::<GlobalBackground>().map(|g| g.0.clone());
        let recorder = cx.new(|cx| ShortcutRecorder::new(background.clone(), cx));
        let mut subs = vec![cx.observe(&state, |_, _, cx| cx.notify())];
        if let Some(bg) = &background {
            subs.push(cx.observe(bg, |_, _, cx| cx.notify()));
        }
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = BackgroundPage {
            state,
            redirect: RedirectSection {
                backend: redirect::current_backend(),
                status: None,
                busy: false,
            },
            background,
            scroll,
            recorder,
            _subs: subs,
        };
        page.load_redirect(cx);
        page
    }

    /// Reads both switches off the UI thread. Reads only: the helper is
    /// asked only if it is already running, so opening the page never
    /// raises a prompt.
    fn load_redirect(&mut self, cx: &mut Context<Self>) {
        let backend = self.redirect.backend.clone();
        let session = cx.global::<Services>().helper.clone();
        let task = cx.background_executor().spawn(async move {
            let helper = redirect::machine::helper_status(&session);
            redirect::status::status(&backend.snapshot(helper))
        });
        cx.spawn(async move |this, cx| {
            let status = task.await;
            this.update(cx, |p, cx| {
                p.redirect.status = Some(status);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The owner's click on the per-user switch (or its "Switch off").
    fn set_cpl(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.redirect.busy {
            return;
        }
        self.redirect.busy = true;
        cx.notify();
        let backend = self.redirect.backend.clone();
        let task = cx
            .background_executor()
            .spawn(async move { backend.switch_cpl(on) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            cx.update(|cx| match result {
                Ok(Some(change)) => record_change(change, cx),
                Ok(None) => {}
                Err(redirect::cpl::SwitchError::Refused(why)) => {
                    toast(Toast::new(format!("Nothing was changed: {why}.")), cx)
                }
                Err(redirect::cpl::SwitchError::Failed(e)) => toast(
                    Toast::new(format!(
                        "Could not change how .cpl files open ({e}). Nothing was changed."
                    )),
                    cx,
                ),
            });
            this.update(cx, |p, cx| {
                p.redirect.busy = false;
                p.load_redirect(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The owner's click on the machine-wide switch (or its "Switch
    /// off"). Goes through the administrator helper; its journal ids are
    /// kept so History's Undo goes back through it.
    fn set_control(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(status) = self.redirect.status else {
            return;
        };
        if self.redirect.busy || self.redirect.backend.dev_build {
            return;
        }
        if !crate::helper::admin_status(cx).usable {
            return;
        }
        self.redirect.busy = true;
        cx.notify();
        let backend = self.redirect.backend.clone();
        let session = cx.global::<Services>().helper.clone();
        let cpl_on = status.cpl.kind == Kind::On;
        // The stub present and protected, as the status worked it out.
        let usable = status.control.can_switch_on;
        let task = cx.background_executor().spawn(async move {
            crate::helper::capture_write(|| backend.switch_control(&session, on, cpl_on, usable))
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let journal = move |cx: &mut App| match result {
                Ok(op_proto::Reply::Applied { .. }) => record_change_ids(
                    op_core::NewChange::reversible(control_description(on), vec![control_op(on)]),
                    &receipt.ids,
                    cx,
                ),
                Ok(_) => {}
                Err(redirect::machine::ControlError::Refused(why)) => {
                    toast(Toast::new(format!("Nothing was changed: {why}.")), cx)
                }
                Err(e) => {
                    crate::helper::report_failure(
                        &receipt,
                        || match &e {
                            redirect::machine::ControlError::Helper(f) => f.message(),
                            _ => "The administrator helper answered something unexpected, so \
                                  the page now shows what is set."
                                .into(),
                        },
                        cx,
                    );
                    crate::helper::record_unsettled(
                        control_description(on),
                        vec![control_op(on)],
                        CONTROL_AREA,
                        crate::helper::Undo::ByRecord,
                        &receipt,
                        cx,
                    );
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, (), cx| {
                p.redirect.busy = false;
                p.load_redirect(cx);
            });
        })
        .detach();
    }
}

/// The History area of the machine-wide switch. Its undo and redo go
/// through the helper by record id, never through a page applier.
const CONTROL_AREA: &str = "redirect.control";

fn control_op(on: bool) -> op_core::ChangeOp {
    op_core::ChangeOp {
        area: CONTROL_AREA.into(),
        key: "control.exe".into(),
        scope: op_core::Scope::Machine,
        before: Value::Bool(!on),
        after: Value::Bool(on),
    }
}

/// Runs `f` on the app state from a control callback.
fn with_state(cx: &mut App, f: impl FnOnce(&mut AppState, &mut Context<AppState>)) {
    let state = cx.global::<GlobalState>().0.clone();
    state.update(cx, f);
}

/// The sentence under the shortcut: what is wrong with it, if anything.
fn shortcut_notice(bg: &Background) -> Option<String> {
    if let Some(e) = bg.refused() {
        return Some(e.message());
    }
    match bg.status() {
        ShortcutStatus::Off | ShortcutStatus::Active(_) => None,
        ShortcutStatus::InUse { wanted, active } => Some(match active {
            Some(a) => format!(
                "{wanted} is already used by another program, so it was not set. {a} stays \
                 your shortcut."
            ),
            None => format!(
                "{wanted} is already used by another program, so the shortcut is not active. \
                 Record a different one, or click the switch to try again."
            ),
        }),
        ShortcutStatus::Refused(e) => Some(e.message()),
        ShortcutStatus::Failed {
            wanted,
            detail,
            active,
        } => Some(match active {
            Some(a) => format!("{wanted} could not be set ({detail}). {a} stays your shortcut."),
            None => format!(
                "The shortcut {wanted} could not be set: {detail}. Click the switch to try again."
            ),
        }),
    }
}

impl Render for BackgroundPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = self.state.read(cx).settings.clone();
        let t = cx.theme().clone();
        let available = self.background.is_some();
        let (notice, tray_error, not_live) = match &self.background {
            Some(bg) => {
                let b = bg.read(cx);
                (
                    shortcut_notice(b),
                    b.tray_error().map(str::to_string),
                    b.shortcut_wanted_but_not_live(cx),
                )
            }
            None => (None, None, false),
        };
        let mode_on = settings.keep_running;

        let keep = Toggle::new("keep-running", mode_on, "Keep running in the background")
            .disabled(!available)
            .on_change(|on, _, cx| {
                let label = if on {
                    "Background mode on"
                } else {
                    "Background mode off"
                };
                with_state(cx, |s, cx| {
                    s.change("keep_running", Value::Bool(on), label, cx)
                });
            });
        let close = Toggle::new(
            "close-hides",
            settings.close_hides,
            "Close button hides to tray",
        )
        .disabled(!mode_on)
        .on_change(|on, _, cx| {
            let label = if on {
                "The close button now hides OxidePanel to the tray"
            } else {
                "The close button now quits OxidePanel"
            };
            with_state(cx, |s, cx| {
                s.change("close_hides", Value::Bool(on), label, cx)
            });
        });
        // A shortcut nobody holds (another program has it) must not look on.
        // The setting stays on; clicking the switch then tries again.
        let global_bg = self.background.clone();
        let global = Toggle::new(
            "global-shortcut",
            settings.global_shortcut && !not_live,
            "Global shortcut",
        )
        .disabled(!mode_on)
        .on_change(move |on, _, cx| {
            if not_live {
                if let Some(bg) = &global_bg {
                    bg.update(cx, |b, cx| b.retry_shortcut(cx));
                }
                return;
            }
            let label = if on {
                "Global shortcut on"
            } else {
                "Global shortcut off"
            };
            with_state(cx, |s, cx| {
                s.change("global_shortcut", Value::Bool(on), label, cx)
            });
        });
        let is_default = settings.shortcut == Shortcut::DEFAULT.to_string();
        let reset = Button::new("shortcut-reset", "Default")
            .subtle()
            .disabled(!mode_on || is_default)
            .on_click({
                let bg = self.background.clone();
                move |_, _, cx| {
                    if let Some(bg) = &bg {
                        bg.update(cx, |b, cx| b.commit_shortcut(Shortcut::DEFAULT, cx));
                    }
                }
            });

        let background_card = Card::new()
            .id("card-background")
            .child(
                div().id("row-keep-running").child(
                    SettingRow::new("Keep running in the background")
                        .icon(icons::PIN)
                        .description(
                            "A small icon stays in the notification area after the window \
                             is hidden. While hidden, OxidePanel does no work.",
                        )
                        .control(
                            div()
                                .debug_selector(|| "toggle-keep-running".into())
                                .child(keep),
                        ),
                ),
            )
            .child(
                div().id("row-close-hides").child(
                    SettingRow::new("Close button hides to tray")
                        .indent()
                        .description(if mode_on {
                            "Off: the close button quits, as it does without background mode."
                        } else {
                            "Needs background mode."
                        })
                        .control(
                            div()
                                .debug_selector(|| "toggle-close-hides".into())
                                .child(close),
                        ),
                ),
            )
            .when(mode_on, |card| {
                card.child(
                    SettingRow::new("Quit OxidePanel")
                        .indent()
                        .description("Removes the tray icon and releases the shortcut.")
                        .control(Button::new("quit-now", "Quit").on_click(|_, _, cx| cx.quit())),
                )
            });

        let shortcut_card = Card::new()
            .id("card-shortcut")
            .child(
                div().id("row-global-shortcut").child(
                    SettingRow::new("Global shortcut")
                        .description(if mode_on {
                            "Opens OxidePanel with the search box ready from any program; \
                             press it again to hide the window."
                        } else {
                            "Needs background mode."
                        })
                        .control(
                            div()
                                .debug_selector(move || {
                                    if not_live {
                                        "toggle-global-shortcut-stale"
                                    } else {
                                        "toggle-global-shortcut"
                                    }
                                    .into()
                                })
                                .child(global),
                        ),
                ),
            )
            .child(
                div().id("row-shortcut").child(
                    SettingRow::new("Shortcut")
                        .description(
                            "Click it, then press the keys. Use two of Ctrl, Alt and Shift; \
                             the Windows key is Windows'.",
                        )
                        .control(
                            div()
                                .flex()
                                .items_center()
                                .gap(t.spacing.s)
                                .child(self.recorder.clone())
                                .child(
                                    div()
                                        .debug_selector(|| "shortcut-reset".into())
                                        .child(reset),
                                ),
                        ),
                ),
            );

        let mut sections = vec![
            scaffold::header(
                "Behaviour",
                Some("How OxidePanel stays around, and what opens it."),
                cx,
            )
            .into_any_element(),
            div()
                .child(section_header("Tray", cx))
                .child(background_card)
                .when_some(tray_error, |d, e| {
                    d.child(div().pt(t.spacing.s).child(Banner::warning(format!(
                        "The tray icon could not be created: {e}"
                    ))))
                })
                .into_any_element(),
            div()
                .child(section_header("Shortcut", cx))
                .child(shortcut_card)
                .when_some(notice, |d, n| {
                    d.child(
                        div()
                            .pt(t.spacing.s)
                            .debug_selector(|| "shortcut-notice".into())
                            .child(Banner::warning(n)),
                    )
                })
                .into_any_element(),
        ];
        sections.push(self.render_redirect(cx).into_any_element());
        if !available {
            sections.insert(
                1,
                Banner::info("Background mode is not available in this run.").into_any_element(),
            );
        }
        scaffold::body("background-page", &self.scroll, sections, cx)
    }
}

impl BackgroundPage {
    /// The "Control Panel" section: a paragraph, the two switches, a
    /// sentence under each, and the helper's note when it has one.
    fn render_redirect(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let admin = crate::helper::admin_status(cx);
        let busy = self.redirect.busy;
        let dev = self.redirect.backend.dev_build;
        let weak = cx.entity().downgrade();
        // Locked, and nothing left over that could be switched off.
        let soon = self.redirect.backend.coming_soon
            && self
                .redirect
                .status
                .is_none_or(|s| !s.cpl.can_switch_off && !s.control.can_switch_off);
        if soon {
            return div().child(section_header("Control Panel", cx)).child(
                Card::new().id("card-control-panel").child(
                    SettingRow::new("Open Control Panel items in OxidePanel")
                        .description(
                            "A later version can take the place of Control Panel. Until \
                                 then the two work side by side.",
                        )
                        .control(
                            div()
                                .debug_selector(|| "control-panel-soon".into())
                                .text_color(t.colors.text_muted)
                                .child("Coming soon"),
                        ),
                ),
            );
        }
        let intro = "OxidePanel can open the Control Panel items it has a page for. The first \
                     switch does it for .cpl files you open (this account only). The second \
                     also catches control.exe itself, however it is started; it is set for \
                     the whole PC through the administrator helper, and OxidePanel opens \
                     only for accounts that switched the first one on. Windows' own Control Panel stays reachable: \
                     \"Open in Windows\" on a page, and everything OxidePanel has no page \
                     for, still opens there.";
        let card = match self.redirect.status {
            None => Card::new()
                .id("card-control-panel")
                .child(SettingRow::new("Control Panel").description("Reading…")),
            Some(status) => {
                let (cpl, control) = redirect_view(&status, dev, admin);
                let row = |id: &'static str,
                           title: &'static str,
                           v: SwitchView,
                           indent: bool,
                           set: fn(&mut BackgroundPage, bool, &mut Context<BackgroundPage>)| {
                    let w = weak.clone();
                    let toggle = Toggle::new(id, v.on, title)
                        .disabled(!v.enabled || busy)
                        .on_change(move |on, _, cx| {
                            w.update(cx, |p, cx| set(p, on, cx)).ok();
                        });
                    let w = weak.clone();
                    let off_id: &'static str = if id == "toggle-cpl-redirect" {
                        "cpl-switch-off"
                    } else {
                        "control-switch-off"
                    };
                    let off = Button::new(off_id, "Switch off")
                        .subtle()
                        .disabled(busy)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |p, cx| set(p, false, cx)).ok();
                        });
                    div().id(SharedString::from(format!("row-{id}"))).child(
                        SettingRow::new(title)
                            .indent_if(indent)
                            .description(v.sentence)
                            .control(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(t.spacing.s)
                                    .when_some(v.reason, |d, r| {
                                        d.child(
                                            div()
                                                .text_color(t.colors.text_muted)
                                                .debug_selector(move || format!("{id}-reason"))
                                                .child(r),
                                        )
                                    })
                                    .when(v.offer_off, |d| {
                                        d.child(div().debug_selector(move || off_id.into()).child(off))
                                    })
                                    .child(
                                        div()
                                            .debug_selector(move || {
                                                if v.enabled { id.to_string() } else { format!("{id}-off") }
                                            })
                                            .child(toggle),
                                    ),
                            ),
                    )
                };
                Card::new()
                    .id("card-control-panel")
                    .child(row(
                        "toggle-cpl-redirect",
                        "Open Control Panel items in OxidePanel",
                        cpl,
                        false,
                        BackgroundPage::set_cpl,
                    ))
                    .child(row(
                        "toggle-control-redirect",
                        "Also catch control.exe",
                        control,
                        true,
                        BackgroundPage::set_control,
                    ))
            }
        };
        let note = (!dev).then_some(admin.note).flatten();
        div()
            .child(section_header("Control Panel", cx))
            .child(
                div()
                    .pb(t.spacing.s)
                    .text_color(t.colors.text_muted)
                    .child(intro),
            )
            .child(card)
            .when_some(note, |d, n| {
                d.child(
                    div()
                        .pt(t.spacing.s)
                        .debug_selector(|| "control-panel-admin-note".into())
                        .child(Banner::info(n)),
                )
            })
    }
}

// --- The shortcut recorder ---------------------------------------------------

/// A control showing the saved shortcut. Click it (or press Enter) and it
/// listens: the global shortcut is released so the combination reaches it,
/// the next allowed combination is taken, Esc cancels, anything else that is
/// not allowed is explained under the setting.
pub struct ShortcutRecorder {
    background: Option<Entity<Background>>,
    focus: FocusHandle,
    recording: bool,
    /// The keystroke interceptor, alive only while recording.
    capture: Option<Subscription>,
    _blur: Option<Subscription>,
}

impl ShortcutRecorder {
    fn new(background: Option<Entity<Background>>, cx: &mut Context<Self>) -> Self {
        ShortcutRecorder {
            background,
            focus: cx.focus_handle().tab_stop(true),
            recording: false,
            capture: None,
            _blur: None,
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bg) = self.background.clone() else {
            return;
        };
        if self.recording {
            return;
        }
        self.recording = true;
        bg.update(cx, |b, cx| b.begin_recording(cx));
        window.focus(&self.focus, cx);
        let weak = cx.entity().downgrade();
        self.capture = Some(cx.intercept_keystrokes(move |e, window, cx| {
            if let Some(this) = weak.upgrade() {
                this.update(cx, |r, cx| r.heard(e, window, cx));
            }
        }));
        // Leaving the control cancels: the shortcut must not stay released.
        self._blur = Some(cx.on_blur(&self.focus.clone(), window, |this, _, cx| {
            this.cancel(cx);
        }));
        cx.notify();
    }

    fn finish(&mut self) {
        self.recording = false;
        self.capture = None;
        self._blur = None;
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        self.finish();
        if let Some(bg) = self.background.clone() {
            bg.update(cx, |b, cx| b.cancel_recording(cx));
        }
        cx.notify();
    }

    /// A key went down while recording.
    fn heard(&mut self, e: &KeystrokeEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        // Everything is the recorder's while it listens: nothing else (the
        // shell's Esc and typing, focus keys) may act on these keys.
        cx.stop_propagation();
        let k = &e.keystroke;
        let m = k.modifiers;
        // A modifier on its own: keep waiting for the rest.
        if matches!(
            k.key.as_str(),
            "control" | "shift" | "alt" | "platform" | "function"
        ) {
            return;
        }
        if k.key == "escape" && !(m.control || m.alt || m.shift || m.platform) {
            self.cancel(cx);
            return;
        }
        let mods = Modifiers {
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
            win: m.platform,
        };
        let result = match Key::from_name(&k.key) {
            Some(key) => Shortcut::new(mods, key),
            None => Err(ShortcutError::UnknownKey(k.key.clone())),
        };
        self.finish();
        if let Some(bg) = self.background.clone() {
            bg.update(cx, |b, cx| match result {
                Ok(sc) => b.commit_shortcut(sc, cx),
                Err(e) => b.refuse_shortcut(e, cx),
            });
        }
        cx.notify();
    }
}

impl Focusable for ShortcutRecorder {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ShortcutRecorder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let c = &t.colors;
        let (text, enabled) = {
            let s = &cx.global::<GlobalState>().0.read(cx).settings;
            (
                s.shortcut.clone(),
                self.background.is_some() && s.keep_running,
            )
        };
        let recording = self.recording;
        let ring = has_visible_focus(&self.focus, window);
        let label: SharedString = if recording {
            "Press the new shortcut. Esc cancels.".into()
        } else {
            text.into()
        };
        div()
            .id("shortcut-recorder")
            .debug_selector(|| "shortcut-recorder".into())
            .track_focus(&self.focus)
            .when(recording, |el| el.key_context("ShortcutRecorder"))
            .role(gpui::Role::Button)
            .aria_label(if recording {
                "Recording a shortcut".to_string()
            } else {
                "Change the global shortcut".to_string()
            })
            .relative()
            .flex()
            .items_center()
            // The look of a text field: its height, fill, outline and
            // corners. While its feature is off it is a flat, faint box
            // with muted text, so it does not look like something to
            // click.
            .min_w(px(220.))
            .h(t.spacing.control_height)
            .px(t.spacing.m)
            .rounded(t.radius.medium)
            .border_1()
            .border_color(if recording {
                c.accent
            } else if enabled {
                c.outline
            } else {
                c.border
            })
            .bg(if enabled { c.input } else { c.surface })
            .text_color(if enabled { c.text } else { c.text_muted })
            .when(enabled, |el| el.cursor_pointer())
            .on_click(cx.listener(move |this, _, window, cx| {
                if enabled {
                    this.start(window, cx);
                }
            }))
            .child(label)
            .when(ring, |el| el.child(focus_ring(t.radius.medium, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::testing::{FakeBackends, FakeHost, install_fakes};
    use crate::shell::{Shell, Start};
    use gpui::{Modifiers as KeyMods, TestAppContext, VisualTestContext};
    use std::sync::Arc;
    use std::time::Duration;

    struct Rig {
        cx: TestAppContext,
        backends: Arc<FakeBackends>,
        host: FakeHost,
    }

    fn rig(name: &str) -> Rig {
        let (cx, _launcher) = crate::test_support::setup(&format!("behaviour-{name}"), None, None);
        let (_bg, backends, host) = cx.update(install_fakes);
        Rig { cx, backends, host }
    }

    fn open(r: &mut Rig) -> &mut VisualTestContext {
        let (_shell, cx) = r.cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(ID),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(1100.), px(900.)));
        cx.run_until_parked();
        cx
    }

    fn settings(cx: &mut VisualTestContext) -> crate::settings::AppSettings {
        cx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).settings.clone())
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let b = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not drawn"));
        cx.simulate_click(b.center(), KeyMods::default());
        cx.run_until_parked();
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    #[test]
    fn the_page_is_registered_and_its_settings_are_searchable() {
        let index = op_core::SearchIndex::new(crate::registry::entries());
        for (query, id) in [
            ("tray icon", "app.background.keep-running"),
            ("global shortcut", "app.background.shortcut"),
            ("hotkey", "app.background.shortcut"),
            ("close button hides", "app.background.close-hides"),
        ] {
            let hits = index.search(query, 8);
            assert!(
                hits.iter().any(|h| h.entry.id == id),
                "`{query}` should find {id}: {:?}",
                hits.iter().map(|h| h.entry.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn everything_is_off_until_the_toggle_is_flipped() {
        let mut r = rig("off");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        assert_eq!(backends.trays_created(), 0);
        assert_eq!(backends.hotkeys_created(), 0);
        let s = settings(cx);
        assert!(!s.keep_running && !s.global_shortcut && !s.close_hides);
        // The dependent toggles are drawn but inert, and so is the recorder.
        for sel in [
            "toggle-close-hides",
            "toggle-global-shortcut",
            "shortcut-recorder",
        ] {
            assert!(cx.debug_bounds(sel).is_some(), "{sel}");
        }
        click(cx, "toggle-global-shortcut");
        click(cx, "toggle-close-hides");
        click(cx, "shortcut-recorder");
        settle(cx);
        let s = settings(cx);
        assert!(!s.global_shortcut && !s.close_hides);
        assert_eq!(backends.hotkeys_created(), 0);

        // Flip the mode: the tray appears, nothing else.
        click(cx, "toggle-keep-running");
        settle(cx);
        assert!(settings(cx).keep_running);
        assert_eq!(backends.trays_created(), 1);
        assert_eq!(backends.hotkeys_created(), 0);
        // And back: the tray goes.
        click(cx, "toggle-keep-running");
        settle(cx);
        assert!(!settings(cx).keep_running);
        assert!(backends.tray_removed());
    }

    #[test]
    fn the_switches_drive_the_shortcut_and_close_behaviour() {
        let mut r = rig("switches");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        settle(cx);
        click(cx, "toggle-global-shortcut");
        settle(cx);
        assert!(settings(cx).global_shortcut);
        assert_eq!(
            backends.hotkeys().current().map(|s| s.to_string()),
            Some("Ctrl+Shift+Space".to_string())
        );
        click(cx, "toggle-close-hides");
        settle(cx);
        assert!(settings(cx).close_hides);
        assert!(!cx.update(|_, cx| crate::background::close_requested(cx)));
    }

    #[test]
    fn recording_a_shortcut_saves_it_and_registers_it() {
        let mut r = rig("record");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        let hk = backends.hotkeys();

        click(cx, "shortcut-recorder");
        settle(cx);
        assert_eq!(hk.current(), None, "released while the recorder listens");
        // Modifiers alone, then a refused combination (too few modifiers),
        // do not finish the recording unless they are a whole combination.
        cx.simulate_keystrokes("ctrl-shift-j");
        settle(cx);
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+J");
        assert_eq!(
            hk.current().map(|s| s.to_string()),
            Some("Ctrl+Shift+J".to_string())
        );
        // The typed letter did not leak into the search box.
        let typed = cx.update(|_, cx| crate::shell::current_page(cx).is_some());
        assert!(typed, "still on the page");
    }

    #[test]
    fn escape_cancels_a_recording_and_the_old_shortcut_returns() {
        let mut r = rig("cancel");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        let hk = backends.hotkeys();
        click(cx, "shortcut-recorder");
        settle(cx);
        assert_eq!(hk.current(), None);
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert_eq!(
            hk.current().map(|s| s.to_string()),
            Some("Ctrl+Shift+Space".into())
        );
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+Space");
        // Escape did not also navigate back out of the page.
        assert!(cx.update(|_, cx| crate::shell::current_page(cx).is_some()));
    }

    #[test]
    fn a_refused_combination_is_explained_next_to_the_setting() {
        let mut r = rig("refused");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        click(cx, "shortcut-recorder");
        settle(cx);
        // Win+I: never. (GPUI's `platform` modifier is the Windows key.)
        cx.simulate_keystrokes("win-i");
        settle(cx);
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+Space");
        assert_eq!(
            backends.hotkeys().current().map(|s| s.to_string()),
            Some("Ctrl+Shift+Space".to_string()),
            "the previous shortcut is back"
        );
        let notice = cx.update(|_, cx| {
            let bg = cx.global::<GlobalBackground>().0.clone();
            shortcut_notice(bg.read(cx))
        });
        assert!(notice.unwrap().contains("Settings"));
        assert!(
            cx.debug_bounds("shortcut-notice").is_some(),
            "the refusal is drawn next to the setting"
        );
        // A combination Windows reserves, and one with too few modifiers.
        click(cx, "shortcut-recorder");
        cx.simulate_keystrokes("ctrl-alt-delete");
        settle(cx);
        let notice = cx.update(|_, cx| {
            let bg = cx.global::<GlobalBackground>().0.clone();
            shortcut_notice(bg.read(cx))
        });
        assert!(notice.unwrap().contains("Ctrl+Alt+Delete"));
        click(cx, "shortcut-recorder");
        cx.simulate_keystrokes("ctrl-k");
        settle(cx);
        let notice = cx.update(|_, cx| {
            let bg = cx.global::<GlobalBackground>().0.clone();
            shortcut_notice(bg.read(cx))
        });
        assert!(notice.unwrap().contains("two of Ctrl, Alt and Shift"));
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+Space");
    }

    #[test]
    fn a_shortcut_another_program_holds_is_reported_and_not_saved() {
        let mut r = rig("conflict");
        let backends = r.backends.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        backends.hold_elsewhere("Ctrl+Shift+J".parse().unwrap());
        click(cx, "shortcut-recorder");
        settle(cx);
        cx.simulate_keystrokes("ctrl-shift-j");
        settle(cx);
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+Space", "not saved");
        assert_eq!(
            backends.hotkeys().current().map(|s| s.to_string()),
            Some("Ctrl+Shift+Space".to_string()),
            "the previous shortcut stays"
        );
        let notice = cx.update(|_, cx| {
            let bg = cx.global::<GlobalBackground>().0.clone();
            shortcut_notice(bg.read(cx))
        });
        let notice = notice.expect("the page says so");
        assert!(notice.contains("Ctrl+Shift+J"), "{notice}");
        assert!(
            notice.contains("already used by another program"),
            "{notice}"
        );
        assert!(notice.contains("Ctrl+Shift+Space"), "{notice}");
        assert!(
            cx.debug_bounds("shortcut-notice").is_some(),
            "the conflict is drawn next to the setting"
        );
    }

    #[test]
    fn a_default_another_program_holds_is_said_so_next_to_the_switch_and_the_switch_is_not_on() {
        let mut r = rig("held-default");
        let backends = r.backends.clone();
        // Another program (the Claude desktop app, on the owner's PC) has it.
        backends.hold_elsewhere(Shortcut::DEFAULT);
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        assert!(settings(cx).global_shortcut, "the choice is kept");
        assert!(
            cx.debug_bounds("toggle-global-shortcut").is_none(),
            "but the switch does not look on"
        );
        assert!(cx.debug_bounds("toggle-global-shortcut-stale").is_some());
        let notice = cx
            .update(|_, cx| {
                let bg = cx.global::<GlobalBackground>().0.clone();
                shortcut_notice(bg.read(cx))
            })
            .expect("the page says so");
        assert!(
            notice.contains("Ctrl+Shift+Space")
                && notice.contains("already used by another program"),
            "{notice}"
        );
        assert!(
            cx.debug_bounds("shortcut-notice").is_some(),
            "the sentence is drawn next to the shortcut"
        );
        assert_eq!(backends.hotkeys().current(), None);
        // Clicking it while the other program still holds it changes nothing.
        click(cx, "toggle-global-shortcut-stale");
        settle(cx);
        assert!(cx.debug_bounds("toggle-global-shortcut-stale").is_some());
        // Once the other program lets go, the same click makes it live.
        backends.release_elsewhere(Shortcut::DEFAULT);
        click(cx, "toggle-global-shortcut-stale");
        settle(cx);
        assert_eq!(backends.hotkeys().current(), Some(Shortcut::DEFAULT));
        assert!(cx.debug_bounds("toggle-global-shortcut").is_some());
        assert!(cx.debug_bounds("shortcut-notice").is_none());
    }

    #[test]
    fn the_default_button_restores_the_default() {
        let mut r = rig("default");
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        click(cx, "toggle-global-shortcut");
        settle(cx);
        click(cx, "shortcut-recorder");
        cx.simulate_keystrokes("ctrl-shift-k");
        settle(cx);
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+K");
        click(cx, "shortcut-reset");
        settle(cx);
        assert_eq!(settings(cx).shortcut, "Ctrl+Shift+Space");
    }

    #[test]
    fn the_page_renders_without_a_controller() {
        // Other tests render every page without installing background mode.
        let (mut cx, _l) = crate::test_support::setup("behaviour-bare", None, None);
        let (_shell, cx) = cx.add_window_view(|w, cx| {
            Shell::new(
                Start {
                    page: Some(ID),
                    query: None,
                },
                w,
                cx,
            )
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("shortcut-recorder").is_some());
        click(cx, "shortcut-recorder");
    }

    // --- The Control Panel section --------------------------------------

    use crate::helper::status::AdminState;
    use crate::redirect::cpl::{self, Command};
    use crate::redirect::ifeo::RawView;
    use crate::redirect::machine_log::Interrupted;
    use crate::redirect::status::{Snapshot, status};

    const STUB: &str = r"C:\Program Files\OxidePanel\oxide-redirect.exe";
    const OLD: &str = r"D:\Old\OxidePanel\oxide-redirect.exe";

    fn snap() -> Snapshot {
        Snapshot {
            cpl: Ok(cpl::CplRead::CLEAN),
            native: Ok(RawView::default()),
            wow32: Ok(RawView::default()),
            stub: Some((STUB.into(), true)),
            stub_protected: true,
            interrupted: Interrupted::No,
            helper: None,
        }
    }

    fn cpl_text(t: &str) -> Result<cpl::CplRead, String> {
        Ok(cpl::CplRead {
            depth: 4,
            command: Command::Text(t.into()),
            command_extra: false,
        })
    }

    fn debugger(t: &str) -> Result<RawView, String> {
        let mut b: Vec<u8> = t.encode_utf16().flat_map(u16::to_le_bytes).collect();
        b.extend([0, 0]);
        Ok(RawView {
            key_present: true,
            debugger: Some((1, b)),
            foreign: false,
        })
    }

    fn ready() -> AdminStatus {
        AdminState::NotAsked.status()
    }

    fn view(s: &Snapshot) -> (SwitchView, SwitchView) {
        redirect_view(&status(s), false, ready())
    }

    /// Every state of both switches has its sentence, and the switch is
    /// usable exactly where it should be.
    #[test]
    fn every_state_has_a_sentence() {
        let ours_a = cpl::command_for(STUB);
        let ours_b = redirect::ifeo::debugger_for(STUB);
        // Off.
        let (a, b) = view(&snap());
        assert_eq!((a.on, a.enabled, a.sentence), (false, true, rtext::CPL_OFF));
        assert_eq!(
            (b.on, b.enabled, b.sentence),
            (false, false, rtext::CONTROL_OFF_NEEDS_CPL)
        );
        assert_eq!(b.reason, Some(NEEDS_FIRST));
        // A on; B off, then on, then partly on.
        let mut s = snap();
        s.cpl = cpl_text(&ours_a);
        let (a, b) = view(&s);
        assert_eq!((a.on, a.enabled, a.sentence), (true, true, rtext::CPL_ON));
        assert_eq!(
            (b.on, b.enabled, b.sentence, b.reason),
            (false, true, rtext::CONTROL_OFF, None)
        );
        s.native = debugger(&ours_b);
        s.wow32 = debugger(&ours_b);
        let (_, b) = view(&s);
        assert_eq!(
            (b.on, b.enabled, b.sentence),
            (true, true, rtext::CONTROL_ON)
        );
        s.wow32 = Ok(RawView::default());
        let (_, b) = view(&s);
        assert_eq!(
            (b.on, b.enabled, b.sentence),
            (true, true, rtext::CONTROL_PARTLY)
        );
        // An interrupted change: said so, and can be switched off.
        s.interrupted = Interrupted::Yes;
        let (_, b) = view(&s);
        assert_eq!(
            (b.on, b.enabled, b.sentence),
            (true, true, rtext::CONTROL_INTERRUPTED)
        );
        // Stale values: a "Switch off" action on both.
        let mut s = snap();
        s.cpl = cpl_text(&cpl::command_for(OLD));
        s.native = debugger(&redirect::ifeo::debugger_for(OLD));
        let (a, b) = view(&s);
        assert_eq!(
            (a.on, a.enabled, a.offer_off, a.sentence),
            (false, false, true, rtext::CPL_STALE)
        );
        assert_eq!(
            (b.on, b.enabled, b.offer_off, b.sentence),
            (false, false, true, rtext::CONTROL_STALE)
        );
        // Not ours: left alone, said so, no action.
        let mut s = snap();
        s.cpl = cpl_text(r#""C:\Tools\cpl.exe" "%1""#);
        s.native = debugger(r#""C:\Tools\viewer.exe""#);
        let (a, b) = view(&s);
        assert_eq!(
            (a.enabled, a.offer_off, a.sentence),
            (false, false, rtext::CPL_NOT_OURS)
        );
        assert_eq!(a.reason, Some("Left alone"));
        assert_eq!(
            (b.enabled, b.offer_off, b.sentence),
            (false, false, rtext::CONTROL_NOT_OURS)
        );
        // A copy not in a protected folder (a build folder): R4's
        // sentence for A, the helper's words for B.
        let mut s = snap();
        s.stub_protected = false;
        let not_installed = AdminState::Off(crate::helper::Unavailable::NotProtected).status();
        let (a, b) = redirect_view(&status(&s), false, not_installed);
        assert_eq!((a.enabled, a.sentence), (false, rtext::CPL_OFF_UNPROTECTED));
        assert!(!b.enabled);
        assert_eq!(b.reason, Some("Needs the installed version"));
        // Unreadable: offered a switch-off only.
        let mut s = snap();
        s.cpl = Err("denied".into());
        s.wow32 = Err("denied".into());
        let (a, b) = view(&s);
        assert_eq!(
            (a.on, a.enabled, a.offer_off, a.sentence),
            (false, false, true, rtext::CPL_UNKNOWN)
        );
        assert_eq!((b.offer_off, b.sentence), (true, rtext::CONTROL_UNKNOWN));
        // A development build: both visibly unusable, whatever the state.
        let mut s = snap();
        s.cpl = cpl_text(&ours_a);
        s.native = debugger(&ours_b);
        s.wow32 = debugger(&ours_b);
        let (a, b) = redirect_view(&status(&s), true, ready());
        for v in [a, b] {
            assert!(!v.enabled && !v.offer_off);
            assert_eq!(
                (v.sentence, v.reason),
                (rtext::DEV_BUILD, Some("Off in this build"))
            );
        }
    }

    #[test]
    fn the_section_is_found_by_its_words() {
        let index = op_core::SearchIndex::new(crate::registry::entries());
        for query in [
            "control panel",
            "replace",
            "redirect",
            "default control panel",
        ] {
            let hits = index.search(query, 8);
            assert!(
                hits.iter()
                    .any(|h| h.entry.id == "app.background.control-panel"),
                "`{query}`: {:?}",
                hits.iter().map(|h| h.entry.id).collect::<Vec<_>>()
            );
        }
        let hits = index.search("default", 20);
        assert!(
            hits.iter()
                .any(|h| h.entry.id == "app.background.control-panel")
        );
    }

    fn open_tall(r: &mut Rig) -> &mut VisualTestContext {
        let cx = open(r);
        cx.simulate_resize(gpui::size(px(1100.), px(2400.)));
        cx.run_until_parked();
        cx
    }

    fn helper_over(
        cx: &mut TestAppContext,
    ) -> (
        crate::helper::testing::InProcess,
        op_helper::backend::fake::SharedFake,
    ) {
        let sys: op_helper::backend::fake::SharedFake = Default::default();
        let h = crate::helper::testing::InProcess::new(sys.clone());
        let session = h.session();
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        (h, sys)
    }

    fn cpl_now() -> Option<Command> {
        redirect::fakes().0.state.lock().unwrap().command.clone()
    }

    fn reg_writes() -> u32 {
        redirect::fakes().0.state.lock().unwrap().writes
    }

    fn helper_debugger(sys: &op_helper::backend::fake::SharedFake) -> bool {
        use op_helper::backend::ifeo::IfeoBitness;
        let mut s = sys.lock().unwrap();
        s.ifeo.key(IfeoBitness::Native).debugger.is_some()
    }

    #[test]
    fn opening_the_page_reads_only_and_never_prompts() {
        let mut r = rig("cp-open");
        let (h, sys) = helper_over(&mut r.cx);
        let cx = open_tall(&mut r);
        assert_eq!(h.launches(), 0, "opening the page raised a prompt");
        assert_eq!(reg_writes(), 0);
        assert!(!helper_debugger(&sys));
        // Both off; the first usable, the second waits for it.
        assert!(cx.debug_bounds("toggle-cpl-redirect").is_some());
        assert!(cx.debug_bounds("toggle-control-redirect-off").is_some());
        assert!(cx.debug_bounds("toggle-control-redirect-reason").is_some());
        click(cx, "toggle-control-redirect-off");
        assert_eq!(h.launches(), 0);
    }

    #[test]
    fn a_locked_switch_can_be_turned_off_but_not_on() {
        redirect::set_coming_soon(true);
        let mut r = rig("cp-soon");
        let cx = open_tall(&mut r);
        assert!(cx.debug_bounds("control-panel-soon").is_some());
        assert!(cx.debug_bounds("toggle-cpl-redirect").is_none());
        let b = redirect::current_backend();
        assert!(matches!(
            b.switch_cpl(true),
            Err(cpl::SwitchError::Refused(rtext::COMING_SOON))
        ));
        assert_eq!(reg_writes(), 0);
        // One that is on already keeps its switch, and can go off.
        {
            let (c, _, _, _) = redirect::fakes();
            let mut s = c.state.lock().unwrap();
            s.depth = 4;
            s.command = Some(Command::Text(cpl::command_for(STUB)));
        }
        b.switch_cpl(false).unwrap();
        redirect::set_coming_soon(false);
        assert_eq!(cpl_now(), None);
    }

    #[test]
    fn the_per_user_switch_is_instant_and_undoable() {
        let mut r = rig("cp-a");
        let cx = open_tall(&mut r);
        click(cx, "toggle-cpl-redirect");
        settle(cx);
        assert_eq!(cpl_now(), Some(Command::Text(cpl::command_for(STUB))));
        let rows = crate::helper::testing::history_rows(&mut r.cx);
        assert_eq!(rows[0].description, cpl::ON_TEXT);
        crate::helper::testing::undo_newest(&mut r.cx);
        assert_eq!(cpl_now(), None, "undone from History");
        crate::helper::testing::redo_newest(&mut r.cx);
        assert_eq!(cpl_now(), Some(Command::Text(cpl::command_for(STUB))));
    }

    #[test]
    fn the_machine_wide_switch_goes_through_the_helper_and_is_undoable() {
        let mut r = rig("cp-b");
        let (h, sys) = helper_over(&mut r.cx);
        let cx = open_tall(&mut r);
        click(cx, "toggle-cpl-redirect");
        settle(cx);
        assert_eq!(h.launches(), 0, "the per-user switch needs no prompt");
        click(cx, "toggle-control-redirect");
        settle(cx);
        assert_eq!(h.launches(), 1, "one prompt for the session");
        assert!(helper_debugger(&sys), "the helper wrote it");
        assert_eq!(h.journal.records().len(), 1, "one helper record");
        let rows = crate::helper::testing::history_rows(&mut r.cx);
        assert_eq!(rows[0].description, control_description(true));
        crate::helper::testing::undo_newest(&mut r.cx);
        assert!(!helper_debugger(&sys), "undone through the helper");
    }

    #[test]
    fn a_stale_value_has_a_switch_off_and_a_refusal_is_said() {
        let mut r = rig("cp-stale");
        {
            let (c, _, _, _) = redirect::fakes();
            let mut s = c.state.lock().unwrap();
            s.depth = 4;
            s.command = Some(Command::Text(cpl::command_for(OLD)));
        }
        let cx = open_tall(&mut r);
        assert!(cx.debug_bounds("toggle-cpl-redirect-off").is_some());
        click(cx, "cpl-switch-off");
        settle(cx);
        assert_eq!(cpl_now(), None, "removed");
    }

    /// A folder that became unprotected between the read and the click:
    /// refused, said so, nothing written.
    #[test]
    fn a_refusal_is_said_and_writes_nothing() {
        let (mut cx, _l) = crate::test_support::setup("cp-refused", None, None);
        let (page, cx) = cx.add_window_view(|w, cx| BackgroundPage::new(None, w, cx));
        cx.run_until_parked();
        redirect::fakes().2.unprotect(true);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_cpl(true, cx)));
        settle(cx);
        assert_eq!(reg_writes(), 0);
        assert_eq!(cpl_now(), None);
        let toasts = cx.update(|_, cx| crate::state::shown_toasts(cx));
        assert!(
            toasts.iter().any(|t| t.contains(cpl::STUB_UNPROTECTED)),
            "{toasts:?}"
        );
    }

    #[test]
    fn a_development_build_cannot_write_either_switch() {
        redirect::set_dev_build(true);
        let mut r = rig("cp-dev");
        let (h, _sys) = helper_over(&mut r.cx);
        let cx = open_tall(&mut r);
        assert!(cx.debug_bounds("toggle-cpl-redirect-off").is_some());
        assert!(cx.debug_bounds("toggle-control-redirect-off").is_some());
        assert!(cx.debug_bounds("toggle-cpl-redirect-reason").is_some());
        click(cx, "toggle-cpl-redirect-off");
        click(cx, "toggle-control-redirect-off");
        settle(cx);
        assert_eq!(reg_writes(), 0);
        assert_eq!(h.launches(), 0);
        // Even a call that got past the page is refused before any write.
        let b = redirect::current_backend();
        assert_eq!(
            b.switch_cpl(true),
            Err(cpl::SwitchError::Refused(rtext::DEV_BUILD))
        );
        assert_eq!(
            b.switch_cpl(false),
            Err(cpl::SwitchError::Refused(rtext::DEV_BUILD))
        );
        assert_eq!(reg_writes(), 0);
        redirect::set_dev_build(false);
    }

    /// Nothing on the page, in a toast, in History or in the log names the
    /// install folder or an account.
    #[test]
    fn the_section_shows_no_path_or_account() {
        let mut r = rig("cp-secret");
        let cx = open_tall(&mut r);
        click(cx, "toggle-cpl-redirect");
        settle(cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("an accessibility tree");
        assert!(tree.contains("Open Control Panel items in OxidePanel"));
        let mut all = vec![tree];
        all.extend(cx.update(|_, cx| crate::state::shown_toasts(cx)));
        all.extend(
            crate::helper::testing::history_rows(&mut r.cx)
                .iter()
                .map(|e| format!("{} {}", e.description, e.detail)),
        );
        all.extend(crate::logger::take_captured().iter().map(|e| e.text()));
        for text in all {
            assert!(!text.contains("Program Files"), "{text}");
            assert!(!text.contains("oxide-redirect.exe"), "{text}");
            assert!(!text.contains("S-1-5-21"), "{text}");
        }
    }

    #[test]
    fn the_host_is_not_touched_by_the_page_alone() {
        let mut r = rig("host");
        let host = r.host.clone();
        let cx = open(&mut r);
        click(cx, "toggle-keep-running");
        settle(cx);
        assert_eq!(host.state().hidden, 0);
        assert!(host.state().shown.is_empty());
    }
}
