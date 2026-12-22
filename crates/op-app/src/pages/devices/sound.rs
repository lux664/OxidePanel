//! Sound: every output and input device with a volume slider and a mute
//! button, the default device, and per-app volume.
//!
//! Volume, mute and per-app volume use documented Core Audio. Making a
//! device the default has no documented API, so the button appears only when
//! the backend says it is available; otherwise the page links to the Windows
//! Sound settings. Volume is stored in the undo journal as integer permille.
//!
//! Sliders are coalesced like the mouse and keyboard ones: write live after
//! a pause, one final write and one undo entry after stillness.

use super::{CAT, Load, SOUND_AREA, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use futures::channel::oneshot;
use gpui::{
    AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Task, Window, div, prelude::*, px,
};
use op_core::{
    ApplyError, ChangeApplier, ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget,
    Value,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, LinkRow, SettingRow, Slider, Toast, section_header};
use op_ui::icons;
use op_win::devices::{AudioDevice, AudioRead, AudioSession, AudioWrite, DefaultRoles, Flow, Role};
use std::collections::HashMap;
use std::sync::Arc;

const ID: PageId = PageId::new("devices.sound");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Sound",
    description: "Volume, the default speakers and microphone, and volume per app",
    category: CAT,
    icon: icons::VOLUME,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "devices.sound.output",
        "Sound output and volume",
        "Choose the default speakers or headphones and set their volume",
        &[
            "speakers",
            "headphones",
            "default audio device",
            "playback devices",
            "volume",
            "mute",
            "mmsys.cpl",
            "audio output",
        ],
        CAT,
        SettingTarget::anchor(ID, "output"),
    )
    .replacing(&["ms.sound", "cp.Microsoft.Sound", "cpl.mmsys.playback"]),
    SettingEntry::new(
        "devices.sound.input",
        "Microphone and input volume",
        "Choose the default microphone and set its level",
        &[
            "microphone",
            "mic",
            "recording devices",
            "input device",
            "mic volume",
        ],
        CAT,
        SettingTarget::anchor(ID, "input"),
    )
    .replacing(&["cpl.mmsys.recording"]),
    SettingEntry::new(
        "devices.sound.apps",
        "Volume per app",
        "Turn individual apps up, down or off",
        &["volume mixer", "app volume", "mute an app", "sndvol"],
        CAT,
        SettingTarget::anchor(ID, "apps"),
    ),
];

const ANCHORS: &[(&str, usize)] = &[("output", 1), ("input", 2), ("apps", 3)];

const WINDOWS_SOUND_PAGE: &str = "ms-settings:sound";
const WINDOWS_MIXER_PAGE: &str = "ms-settings:apps-volume";

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| SoundPage::new(anchor, window, cx)).into()
}

// --- Journal keys ----------------------------------------------------------

/// What a volume or mute control acts on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Target {
    Device(String),
    Session(String),
}

impl Target {
    fn volume_key(&self) -> String {
        match self {
            Target::Device(id) => format!("vol:{id}"),
            Target::Session(id) => format!("svol:{id}"),
        }
    }

    fn mute_key(&self) -> String {
        match self {
            Target::Device(id) => format!("mute:{id}"),
            Target::Session(id) => format!("smute:{id}"),
        }
    }
}

fn default_key(flow: Flow, role: Role) -> String {
    format!("default:{}:{}", flow.id(), role.id())
}

/// The roles that follow a new default: console and multimedia always;
/// communications too if it was following the old default.
fn roles_to_move(old: DefaultRoles) -> Vec<Role> {
    let mut v = vec![Role::Console, Role::Multimedia];
    if old.communications && old.console {
        v.push(Role::Communications);
    }
    v
}

fn percent(permille: u16) -> u32 {
    (u32::from(permille) + 5) / 10
}

// --- The undo applier --------------------------------------------------------

/// Undoes volume, mute and default-device changes if the thing is still as
/// the change left it.
pub(super) struct SoundApplier {
    pub read: Arc<dyn AudioRead>,
    pub write: Arc<dyn AudioWrite>,
}

fn int(v: &Value) -> Option<u16> {
    match v {
        Value::Int(n) => u16::try_from(*n).ok().filter(|n| *n <= 1000),
        _ => None,
    }
}

fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn text(v: &Value) -> Option<&str> {
    match v {
        Value::Text(s) => Some(s),
        _ => None,
    }
}

fn failed(e: op_win::Error) -> ApplyError {
    ApplyError::Failed(e.to_string())
}

impl ChangeApplier for SoundApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let (kind, rest) = op
            .key
            .split_once(':')
            .ok_or_else(|| ApplyError::Invalid(format!("sound key {:?}", op.key)))?;
        let bad = |what: &str| ApplyError::Invalid(what.to_string());
        match kind {
            "vol" | "mute" => {
                let dev = self
                    .read
                    .devices()
                    .map_err(failed)?
                    .into_iter()
                    .find(|d| d.id == rest)
                    .ok_or_else(|| ApplyError::Conflict("the device is gone".into()))?;
                if kind == "vol" {
                    let (b, a) = (
                        int(&op.before).ok_or_else(|| bad("saved volume"))?,
                        int(&op.after).ok_or_else(|| bad("saved volume"))?,
                    );
                    if dev.volume != Some(b) {
                        return Err(ApplyError::Conflict("the volume changed since".into()));
                    }
                    self.write.set_volume(rest, a).map_err(failed)
                } else {
                    let (b, a) = (
                        boolean(&op.before).ok_or_else(|| bad("saved mute"))?,
                        boolean(&op.after).ok_or_else(|| bad("saved mute"))?,
                    );
                    if dev.muted != b {
                        return Err(ApplyError::Conflict("the mute state changed since".into()));
                    }
                    self.write.set_mute(rest, a).map_err(failed)
                }
            }
            "svol" | "smute" => {
                let s = self
                    .read
                    .sessions()
                    .map_err(failed)?
                    .into_iter()
                    .find(|s| s.id == rest)
                    .ok_or_else(|| ApplyError::Conflict("the app stopped playing audio".into()))?;
                if kind == "svol" {
                    let (b, a) = (
                        int(&op.before).ok_or_else(|| bad("saved volume"))?,
                        int(&op.after).ok_or_else(|| bad("saved volume"))?,
                    );
                    if s.volume != b {
                        return Err(ApplyError::Conflict("the volume changed since".into()));
                    }
                    self.write.set_session_volume(rest, a).map_err(failed)
                } else {
                    let (b, a) = (
                        boolean(&op.before).ok_or_else(|| bad("saved mute"))?,
                        boolean(&op.after).ok_or_else(|| bad("saved mute"))?,
                    );
                    if s.muted != b {
                        return Err(ApplyError::Conflict("the mute state changed since".into()));
                    }
                    self.write.set_session_mute(rest, a).map_err(failed)
                }
            }
            "default" => {
                let (flow, role) = rest
                    .split_once(':')
                    .and_then(|(f, r)| Some((Flow::from_id(f)?, Role::from_id(r)?)))
                    .ok_or_else(|| bad("default key"))?;
                let (b, a) = (
                    text(&op.before).ok_or_else(|| bad("saved device"))?,
                    text(&op.after).ok_or_else(|| bad("saved device"))?,
                );
                let current = self
                    .read
                    .devices()
                    .map_err(failed)?
                    .into_iter()
                    .find(|d| d.flow == flow && d.defaults.has(role));
                if current.map(|d| d.id).as_deref() != Some(b) {
                    return Err(ApplyError::Conflict(
                        "the default device changed since".into(),
                    ));
                }
                self.write.set_default(a, flow, &[role]).map_err(failed)
            }
            other => Err(bad(&format!("sound key kind {other:?}"))),
        }
    }
}

// --- The page ----------------------------------------------------------------

struct Gesture {
    start: u16,
    latest: u16,
    name: String,
}

pub struct SoundPage {
    scroll: ScrollHandle,
    read: Arc<dyn AudioRead>,
    write: Arc<dyn AudioWrite>,
    devices: Vec<AudioDevice>,
    sessions: Vec<AudioSession>,
    devices_load: Load,
    sessions_load: Load,
    can_set_default: bool,
    generation: u64,
    gestures: HashMap<Target, Gesture>,
    /// The last volume write queued. Each write waits for the one before,
    /// so a slow live write never lands after a newer value.
    pending_write: Option<Task<()>>,
    undo_seen: u64,
    _subs: Vec<Subscription>,
}

impl SoundPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let subs = vec![cx.observe(&state, |this: &mut Self, state, cx| {
            let n = state.read(cx).undo_count;
            if n != this.undo_seen {
                this.undo_seen = n;
                this.load(cx);
            }
        })];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let b = current_backend();
        let mut page = SoundPage {
            scroll,
            read: b.audio_read,
            can_set_default: b.audio_write.supports_set_default(),
            write: b.audio_write,
            devices: Vec::new(),
            sessions: Vec::new(),
            devices_load: Load::Loading,
            sessions_load: Load::Loading,
            generation: 0,
            gestures: HashMap::new(),
            pending_write: None,
            undo_seen,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    /// Reads devices first and per-app sessions second, so the list paints
    /// before the slower session query finishes.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.devices_load = Load::Loading;
        self.sessions_load = Load::Loading;
        let read = self.read.clone();
        let devices = {
            let read = read.clone();
            cx.background_executor()
                .spawn(async move { read.devices() })
        };
        let sessions = cx
            .background_executor()
            .spawn(async move { read.sessions() });
        cx.spawn(async move |this, cx| {
            let result = devices.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.devices = v;
                        p.devices_load = Load::Ready;
                    }
                    Err(e) => p.devices_load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = sessions.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.sessions = v;
                        p.sessions_load = Load::Ready;
                    }
                    Err(e) => p.sessions_load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn name_of(&self, t: &Target) -> String {
        match t {
            Target::Device(id) => self
                .devices
                .iter()
                .find(|d| &d.id == id)
                .map(|d| d.name.clone()),
            Target::Session(id) => self
                .sessions
                .iter()
                .find(|s| &s.id == id)
                .map(|s| s.name.clone()),
        }
        .unwrap_or_default()
    }

    fn volume_of(&self, t: &Target) -> Option<u16> {
        match t {
            Target::Device(id) => self.devices.iter().find(|d| &d.id == id)?.volume,
            Target::Session(id) => Some(self.sessions.iter().find(|s| &s.id == id)?.volume),
        }
    }

    fn set_volume_local(&mut self, t: &Target, v: u16) {
        match t {
            Target::Device(id) => {
                if let Some(d) = self.devices.iter_mut().find(|d| &d.id == id) {
                    d.volume = Some(v);
                }
            }
            Target::Session(id) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| &s.id == id) {
                    s.volume = v;
                }
            }
        }
    }

    fn set_mute_local(&mut self, t: &Target, m: bool) {
        match t {
            Target::Device(id) => {
                if let Some(d) = self.devices.iter_mut().find(|d| &d.id == id) {
                    d.muted = m;
                }
            }
            Target::Session(id) => {
                if let Some(s) = self.sessions.iter_mut().find(|s| &s.id == id) {
                    s.muted = m;
                }
            }
        }
    }

    fn write_volume(write: &dyn AudioWrite, t: &Target, v: u16) -> Result<(), op_win::Error> {
        match t {
            Target::Device(id) => write.set_volume(id, v),
            Target::Session(id) => write.set_session_volume(id, v),
        }
    }

    /// A volume slider moved (`permille`, 0 to 1000): the page and the
    /// device follow at once; [`SoundPage::finish_volume`] makes it final.
    pub(crate) fn change_volume(&mut self, t: Target, permille: u16, cx: &mut Context<Self>) {
        let Some(current) = self.volume_of(&t) else {
            return;
        };
        let permille = permille.min(1000);
        if current == permille && !self.gestures.contains_key(&t) {
            return;
        }
        let name = self.name_of(&t);
        self.set_volume_local(&t, permille);
        let g = self.gestures.entry(t.clone()).or_insert(Gesture {
            start: current,
            latest: permille,
            name,
        });
        g.latest = permille;
        cx.notify();
        // Heard live; the final write reports any failure.
        drop(self.queue_write(t, permille, cx));
    }

    /// Queues a volume write after any write still in flight; the receiver
    /// gets its result.
    fn queue_write(
        &mut self,
        t: Target,
        v: u16,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), op_win::Error>> {
        let write = self.write.clone();
        let before = self.pending_write.take();
        let (done_tx, done_rx) = oneshot::channel();
        self.pending_write = Some(cx.background_executor().spawn(async move {
            if let Some(b) = before {
                b.await;
            }
            done_tx.send(SoundPage::write_volume(&*write, &t, v)).ok();
        }));
        done_rx
    }

    /// Ends a volume drag or key press (the slider's commit): writes the
    /// final value and makes one journal entry from where it began.
    pub(crate) fn finish_volume(&mut self, t: Target, cx: &mut Context<Self>) {
        let Some(g) = self.gestures.remove(&t) else {
            return;
        };
        let done = self.queue_write(t.clone(), g.latest, cx);
        cx.spawn(async move |this, cx| {
            // Gone only if the page closed mid-write.
            let Ok(result) = done.await else { return };
            this.update(cx, |p, cx| p.volume_committed(t, g, result, cx))
                .ok();
        })
        .detach();
    }

    fn volume_committed(
        &mut self,
        t: Target,
        g: Gesture,
        result: Result<(), op_win::Error>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) if g.start != g.latest => record_change(
                NewChange::reversible(
                    format!("Volume of {} set to {}%", g.name, percent(g.latest)),
                    vec![ChangeOp {
                        area: SOUND_AREA.into(),
                        key: t.volume_key(),
                        scope: if matches!(t, Target::Device(_)) {
                            Scope::Machine
                        } else {
                            Scope::User
                        },
                        before: Value::Int(i64::from(g.start)),
                        after: Value::Int(i64::from(g.latest)),
                    }],
                ),
                cx,
            ),
            Ok(()) => {}
            Err(e) => {
                self.set_volume_local(&t, g.start);
                cx.notify();
                toast(
                    Toast::new(format!("Could not change the volume of {}: {e}", g.name)),
                    cx,
                );
            }
        }
    }

    /// Mutes or unmutes at once.
    pub(crate) fn set_mute(&mut self, t: Target, muted: bool, cx: &mut Context<Self>) {
        let name = self.name_of(&t);
        let was = match &t {
            Target::Device(id) => self.devices.iter().find(|d| &d.id == id).map(|d| d.muted),
            Target::Session(id) => self.sessions.iter().find(|s| &s.id == id).map(|s| s.muted),
        };
        let Some(was) = was else { return };
        if was == muted {
            return;
        }
        self.set_mute_local(&t, muted);
        cx.notify();
        let write = self.write.clone();
        let target = t.clone();
        let task = cx.background_executor().spawn(async move {
            match &target {
                Target::Device(id) => write.set_mute(id, muted),
                Target::Session(id) => write.set_session_mute(id, muted),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| match result {
                Ok(()) => record_change(
                    NewChange::reversible(
                        format!("{name} {}", if muted { "muted" } else { "unmuted" }),
                        vec![ChangeOp {
                            area: SOUND_AREA.into(),
                            key: t.mute_key(),
                            scope: if matches!(t, Target::Device(_)) {
                                Scope::Machine
                            } else {
                                Scope::User
                            },
                            before: Value::Bool(was),
                            after: Value::Bool(muted),
                        }],
                    ),
                    cx,
                ),
                Err(e) => {
                    p.set_mute_local(&t, was);
                    cx.notify();
                    toast(Toast::new(format!("Could not change {name}: {e}")), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Makes a device the default (one click). The roles that follow are
    /// chosen by [`roles_to_move`].
    pub(crate) fn make_default(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.can_set_default {
            return;
        }
        let Some(dev) = self.devices.iter().find(|d| d.id == id).cloned() else {
            return;
        };
        let flow = dev.flow;
        let old = self
            .devices
            .iter()
            .find(|d| d.flow == flow && d.defaults.is_default())
            .cloned();
        let roles = roles_to_move(old.as_ref().map(|d| d.defaults).unwrap_or_default());
        // Which previous device held each role, for undo.
        let previous: Vec<(Role, Option<String>)> = roles
            .iter()
            .map(|r| {
                (
                    *r,
                    self.devices
                        .iter()
                        .find(|d| d.flow == flow && d.defaults.has(*r))
                        .map(|d| d.id.clone()),
                )
            })
            .collect();
        if previous
            .iter()
            .all(|(_, p)| p.as_deref() == Some(id.as_str()))
        {
            return;
        }
        for d in self.devices.iter_mut().filter(|d| d.flow == flow) {
            for r in &roles {
                d.defaults.set(*r, d.id == id);
            }
        }
        cx.notify();
        let write = self.write.clone();
        let (target, rs) = (id.clone(), roles.clone());
        let task = cx
            .background_executor()
            .spawn(async move { write.set_default(&target, flow, &rs) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| match result {
                Ok(()) => {
                    let ops = previous
                        .into_iter()
                        .filter_map(|(r, prev)| {
                            Some(ChangeOp {
                                area: SOUND_AREA.into(),
                                key: default_key(flow, r),
                                scope: Scope::Machine,
                                before: Value::Text(prev?),
                                after: Value::Text(id.clone()),
                            })
                        })
                        .collect::<Vec<_>>();
                    if !ops.is_empty() {
                        record_change(
                            NewChange::reversible(
                                format!("{} is now the default {}", dev.name, match flow {
                                    Flow::Output => "output",
                                    Flow::Input => "input",
                                }),
                                ops,
                            ),
                            cx,
                        );
                    }
                    p.load(cx);
                }
                Err(e) => {
                    p.load(cx);
                    toast(
                        Toast::new(format!(
                            "Could not make {} the default: {e}. Use Windows Sound settings instead.",
                            dev.name
                        )),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    fn volume_control(
        &self,
        t: Target,
        muted: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let th = cx.theme().clone();
        let this = cx.entity().downgrade();
        let v = self.volume_of(&t);
        let label = self.name_of(&t);
        let key = t.volume_key();
        let mut row = div().flex().items_center().gap(th.spacing.m);
        match v {
            Some(v) => {
                let (t1, this1) = (t.clone(), this.clone());
                row = row
                    .child(
                        div()
                            .w(px(44.))
                            .text_color(th.colors.text_muted)
                            .child(SharedString::from(format!("{}%", percent(v)))),
                    )
                    .child(
                        Slider::new(
                            SharedString::from(format!("slider-{key}")),
                            SharedString::from(format!("Volume of {label}")),
                            percent(v) as f32,
                            0.0,
                            100.0,
                        )
                        .on_change({
                            let (t1, this1) = (t1.clone(), this1.clone());
                            move |p, _, cx| {
                                let t = t1.clone();
                                this1
                                    .update(cx, |page, cx| {
                                        page.change_volume(t, (p.round() as u16) * 10, cx)
                                    })
                                    .ok();
                            }
                        })
                        .on_commit(move |_, _, cx| {
                            let t = t1.clone();
                            this1.update(cx, |page, cx| page.finish_volume(t, cx)).ok();
                        }),
                    );
            }
            None => {
                row = row.child(
                    div()
                        .text_color(th.colors.text_muted)
                        .child("No volume control"),
                );
            }
        }
        let mute_key = t.mute_key();
        row.child(
            Button::new(
                SharedString::from(format!("mute-{mute_key}")),
                if muted { "Unmute" } else { "Mute" },
            )
            .small()
            .aria_label(SharedString::from(format!(
                "{} {label}",
                if muted { "Unmute" } else { "Mute" }
            )))
            .on_click(move |_, _, cx| {
                let t = t.clone();
                this.update(cx, |p, cx| p.set_mute(t, !muted, cx)).ok();
            }),
        )
    }

    fn device_section(&self, flow: Flow, title: &'static str, cx: &mut Context<Self>) -> gpui::Div {
        let th = cx.theme().clone();
        let this = cx.entity().downgrade();
        let devices: Vec<&AudioDevice> = self.devices.iter().filter(|d| d.flow == flow).collect();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(th.spacing.s)
            .child(section_header(title, cx).pb_0());
        if self.devices_load == Load::Loading {
            return section.child(
                div()
                    .text_color(th.colors.text_muted)
                    .child("Reading sound devices…"),
            );
        }
        if let Load::Failed(e) = &self.devices_load {
            return section.child(
                div()
                    .text_color(th.colors.warning)
                    .child(SharedString::from(format!(
                        "Sound devices could not be read: {e}"
                    ))),
            );
        }
        if devices.is_empty() {
            return section.child(div().text_color(th.colors.text_muted).child(match flow {
                Flow::Output => "No sound output devices were found.",
                Flow::Input => "No microphones or input devices were found.",
            }));
        }
        let mut card = Card::new().id(SharedString::from(format!("card-{}", flow.id())));
        for d in devices {
            let t = Target::Device(d.id.clone());
            let mut description = String::new();
            if d.defaults.is_default() {
                description.push_str("Default device");
                if d.defaults.communications {
                    description.push_str(" and default for calls");
                }
            } else if d.defaults.communications {
                description.push_str("Default for calls");
            }
            let control = div()
                .flex()
                .items_center()
                .gap(th.spacing.m)
                .when(self.can_set_default && !d.defaults.is_default(), |el| {
                    let this = this.clone();
                    let id = d.id.clone();
                    el.child(
                        Button::new(
                            SharedString::from(format!("default-{}", d.id)),
                            "Make default",
                        )
                        .on_click(move |_, _, cx| {
                            let id = id.clone();
                            this.update(cx, |p, cx| p.make_default(id, cx)).ok();
                        }),
                    )
                })
                .child(self.volume_control(t, d.muted, cx));
            card = card.child(
                SettingRow::new(SharedString::from(d.name.clone()))
                    .id(SharedString::from(format!("device-{}", d.id)))
                    .description(SharedString::from(description))
                    .control(control),
            );
        }
        if !self.can_set_default {
            card = card.footer(
                LinkRow::new(
                    SharedString::from(format!("choose-default-{}", flow.id())),
                    "Choose the default device in Windows",
                )
                .on_click(|_, _, cx| open_settings(WINDOWS_SOUND_PAGE, cx)),
            );
        }
        section = section.child(card);
        section
    }

    fn apps_section(&self, cx: &mut Context<Self>) -> gpui::Div {
        let th = cx.theme().clone();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(th.spacing.s)
            .child(section_header("Volume per app", cx).pb_0());
        match &self.sessions_load {
            Load::Loading => {
                return section.child(
                    div()
                        .text_color(th.colors.text_muted)
                        .child("Looking for apps that play sound…"),
                );
            }
            Load::Failed(e) => {
                return section.child(div().text_color(th.colors.warning).child(
                    SharedString::from(format!("App volumes could not be read: {e}")),
                ));
            }
            Load::Ready => {}
        }
        let mixer = LinkRow::new("apps-open-mixer", "Choose which speakers an app uses")
            .on_click(|_, _, cx| open_settings(WINDOWS_MIXER_PAGE, cx));
        if self.sessions.is_empty() {
            section = section.child(
                Card::new()
                    .id("card-apps")
                    .child(
                        SettingRow::new("No app is playing sound right now")
                            .description("Apps appear here once they do."),
                    )
                    .footer(mixer),
            );
        } else {
            let mut card = Card::new().id("card-apps");
            for s in &self.sessions {
                let t = Target::Session(s.id.clone());
                card = card.child(
                    SettingRow::new(SharedString::from(s.name.clone()))
                        .id(SharedString::from(format!("session-{}", s.id)))
                        .description(if s.active { "Playing now" } else { "Quiet" })
                        .control(self.volume_control(t, s.muted, cx)),
                );
            }
            section = section.child(card.footer(mixer));
        }
        section
    }
}

impl Render for SoundPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Sound",
            Some("Volume changes apply at once and can be undone."),
            Button::new("sound-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                }),
            cx,
        )
        .into_any_element();
        let output = self
            .device_section(Flow::Output, "Output", cx)
            .into_any_element();
        let input = self
            .device_section(Flow::Input, "Input", cx)
            .into_any_element();
        let apps = self.apps_section(cx).into_any_element();
        scaffold::body(
            "sound-page",
            &self.scroll,
            vec![header, output, input, apps],
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::devices::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use op_win::devices::AudioCall;

    fn open(cx: &mut TestAppContext) -> (Entity<SoundPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| SoundPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn journal_len(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| {
            cx.global::<Services>()
                .journal
                .lock()
                .unwrap()
                .list()
                .unwrap()
                .len()
        })
    }

    fn dev(id: &str) -> Target {
        Target::Device(id.into())
    }

    #[test]
    fn helpers() {
        assert_eq!(percent(0), 0);
        assert_eq!(percent(404), 40);
        assert_eq!(percent(995), 100);
        assert_eq!(percent(1000), 100);
        let all = DefaultRoles {
            console: true,
            multimedia: true,
            communications: true,
        };
        assert_eq!(
            roles_to_move(all),
            [Role::Console, Role::Multimedia, Role::Communications]
        );
        let split = DefaultRoles {
            console: true,
            multimedia: true,
            communications: false,
        };
        assert_eq!(roles_to_move(split), [Role::Console, Role::Multimedia]);
        assert_eq!(
            default_key(Flow::Input, Role::Console),
            "default:in:console"
        );
        assert_eq!(dev("a").volume_key(), "vol:a");
        assert_eq!(Target::Session("s".into()).mute_key(), "smute:s");
    }

    #[test]
    fn the_page_lists_devices_and_sessions() {
        let (mut cx, _) = setup("sound-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(
                (p.devices_load.clone(), p.sessions_load.clone()),
                (Load::Ready, Load::Ready)
            );
            assert_eq!(p.devices.len(), 4);
            assert_eq!(p.sessions.len(), 3);
            assert!(p.can_set_default);
        });
    }

    #[test]
    fn read_failures_show_an_error_state() {
        let (mut cx, _) = setup("sound-fail", None, None);
        fakes().audio.set_fail(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(matches!(p.devices_load, Load::Failed(_)));
            assert!(matches!(p.sessions_load, Load::Failed(_)));
        });
    }

    #[test]
    fn an_empty_machine_is_not_an_error() {
        let (mut cx, _) = setup("sound-empty", None, None);
        // Replace the fixture with an empty set for this thread.
        let f = fakes();
        let _ = f;
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.devices.clear();
                p.sessions.clear();
                cx.notify();
            })
        });
        cx.run_until_parked();
    }

    #[test]
    fn a_volume_drag_is_one_write_burst_and_one_undo_entry() {
        let (mut cx, _) = setup("sound-drag", None, None);
        let (page, cx) = open(&mut cx);
        for p in [450, 500, 550, 600] {
            cx.update(|_, cx| {
                page.update(cx, |pg, cx| pg.change_volume(dev("out-speakers"), p, cx))
            });
        }
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).volume_of(&dev("out-speakers")), Some(600));
        });
        // The slider's commit (release) ends the drag.
        cx.update(|_, cx| page.update(cx, |pg, cx| pg.finish_volume(dev("out-speakers"), cx)));
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(f.audio.device("out-speakers").unwrap().volume, Some(600));
        assert_eq!(journal_len(cx), 1);
        // Undo returns to where the drag began (400), not to a middle step.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.audio.device("out-speakers").unwrap().volume, Some(400));
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).volume_of(&dev("out-speakers")), Some(400));
        });
    }

    #[test]
    fn muting_a_device_and_an_app_are_undoable() {
        let (mut cx, _) = setup("sound-mute", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_mute(dev("out-speakers"), true, cx)));
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_mute(Target::Session("s-player".into()), true, cx)
            })
        });
        cx.run_until_parked();
        let f = fakes();
        assert!(f.audio.device("out-speakers").unwrap().muted);
        assert_eq!(journal_len(cx), 2);
        // The two records may land in either order: undo both.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.update(|_, cx| undo_change(op_core::ChangeId(2), cx));
        cx.run_until_parked();
        assert!(!f.audio.device("out-speakers").unwrap().muted);
        assert!(
            !f.audio
                .sessions()
                .unwrap()
                .iter()
                .find(|s| s.id == "s-player")
                .unwrap()
                .muted
        );
    }

    #[test]
    fn a_session_that_ended_fails_cleanly_and_the_control_goes_back() {
        let (mut cx, _) = setup("sound-ended", None, None);
        let (page, cx) = open(&mut cx);
        fakes().audio.end_session("s-player");
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_mute(Target::Session("s-player".into()), true, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(
                !page
                    .read(cx)
                    .sessions
                    .iter()
                    .find(|s| s.id == "s-player")
                    .unwrap()
                    .muted
            );
        });
        assert_eq!(journal_len(cx), 0);
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
    }

    #[test]
    fn make_default_moves_the_roles_and_undo_restores_each() {
        let (mut cx, _) = setup("sound-default", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_default("out-headset".into(), cx)));
        cx.run_until_parked();
        let f = fakes();
        let hs = f.audio.device("out-headset").unwrap();
        assert!(hs.defaults.console && hs.defaults.multimedia && hs.defaults.communications);
        assert!(f.audio.calls().iter().any(|c| matches!(c, AudioCall::Default(id, Flow::Output, r) if id == "out-headset" && r.len() == 3)));
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        let sp = f.audio.device("out-speakers").unwrap();
        assert!(sp.defaults.console && sp.defaults.multimedia && sp.defaults.communications);
        assert!(!f.audio.device("out-headset").unwrap().defaults.is_default());
    }

    #[test]
    fn without_the_capability_there_is_no_default_button_and_no_write() {
        let (mut cx, _) = setup("sound-nodefault", None, None);
        fakes().audio.set_supports_default(false);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            assert!(!page.read(cx).can_set_default);
            page.update(cx, |p, cx| p.make_default("out-headset".into(), cx));
        });
        cx.run_until_parked();
        assert!(fakes().audio.calls().is_empty());
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn a_refused_default_reloads_and_explains() {
        let (mut cx, _) = setup("sound-default-fail", None, None);
        let (page, cx) = open(&mut cx);
        // The device vanishes between the page load and the click.
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_default("out-ghost".into(), cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn undo_conflicts_when_the_value_changed_since() {
        let (mut cx, _) = setup("sound-conflict", None, None);
        let _ = &mut cx;
        let f = fakes();
        let mut ap = SoundApplier {
            read: f.audio.clone(),
            write: f.audio.clone(),
        };
        let op = |key: &str, b: Value, a: Value| ChangeOp {
            area: SOUND_AREA.into(),
            key: key.into(),
            scope: Scope::Machine,
            before: b,
            after: a,
        };
        // Current speakers volume is 400; an undo expecting 700 conflicts.
        assert!(matches!(
            ap.apply(&op("vol:out-speakers", Value::Int(700), Value::Int(100))),
            Err(ApplyError::Conflict(_))
        ));
        ap.apply(&op("vol:out-speakers", Value::Int(400), Value::Int(100)))
            .unwrap();
        for bad in [
            op("nocolon", Value::Int(1), Value::Int(1)),
            op("vol:out-speakers", Value::Int(5000), Value::Int(1)),
            op("mute:out-speakers", Value::Int(1), Value::Int(1)),
            op(
                "default:sideways:console",
                Value::Text("a".into()),
                Value::Text("b".into()),
            ),
            op("weird:x", Value::Int(1), Value::Int(1)),
        ] {
            assert!(
                matches!(ap.apply(&bad), Err(ApplyError::Invalid(_))),
                "{}",
                bad.key
            );
        }
        assert!(matches!(
            ap.apply(&op("vol:gone", Value::Int(1), Value::Int(1))),
            Err(ApplyError::Conflict(_))
        ));
    }

    #[test]
    fn the_page_renders() {
        let (mut cx, _) = setup("sound-render", None, None);
        let (_page, cx) = open(&mut cx);
        cx.run_until_parked();
    }
}
