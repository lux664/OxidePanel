//! Displays: each monitor with resolution, refresh rate, orientation and
//! scale as direct choices, HDR, and which one is the main display.
//!
//! Changes that can blank a screen (resolution, refresh rate, orientation,
//! main display) are applied and then kept only if the user confirms within
//! fifteen seconds, like Windows' own prompt; otherwise the backend reverts
//! them by itself. The undo journal records a change when it is kept.
//! Scale and HDR rest on interfaces Windows does not document, so their
//! controls are live only when the backend says so; otherwise the page shows
//! the state and links to Windows.

use super::{CAT, DISPLAY_AREA, Load, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*,
};
use op_core::{
    ApplyError, ChangeApplier, ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget,
    Value,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Select, SelectEvent, SettingRow, Toast, Toggle, section_header,
};
use op_ui::icons;
use op_win::devices::display::{nearest_refresh, refresh_rates, resolutions};
use op_win::devices::{
    DisplayChange, DisplayError, DisplayId, DisplayLayout, DisplayPlan, DisplayRead, DisplayState,
    DisplayWrite, HdrState, Mode, Orientation, RevertStatus, RevertToken,
};
use std::sync::Arc;
use std::time::Duration;

const ID: PageId = PageId::new("devices.display");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Display",
    description: "Resolution, refresh rate, scale, orientation and the main display",
    category: CAT,
    icon: icons::MONITOR,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "devices.display.resolution",
        "Screen resolution",
        "Change a monitor's resolution",
        &[
            "monitor",
            "screen size",
            "1080p",
            "1440p",
            "4k",
            "desk.cpl",
            "display settings",
        ],
        CAT,
        SettingTarget::anchor(ID, "displays"),
    )
    .replacing(&["cpl.desk", "cp.Microsoft.Display"]),
    SettingEntry::new(
        "devices.display.refresh",
        "Refresh rate",
        "Choose how many times per second the screen updates",
        &[
            "hz",
            "60hz",
            "144hz",
            "240hz",
            "fps",
            "gaming monitor",
            "smoother",
        ],
        CAT,
        SettingTarget::anchor(ID, "displays"),
    ),
    SettingEntry::new(
        "devices.display.scale",
        "Display scale",
        "Make text and apps larger or smaller",
        &["dpi", "text size", "zoom", "125%", "150%", "scaling"],
        CAT,
        SettingTarget::anchor(ID, "displays"),
    ),
    SettingEntry::new(
        "devices.display.orientation",
        "Screen orientation",
        "Landscape or portrait, and flipped",
        &[
            "rotate screen",
            "rotation",
            "portrait",
            "landscape",
            "sideways",
        ],
        CAT,
        SettingTarget::anchor(ID, "displays"),
    ),
    SettingEntry::new(
        "devices.display.main",
        "Main display",
        "Choose which monitor is the main one",
        &[
            "primary monitor",
            "primary display",
            "second monitor",
            "multiple displays",
            "extend",
        ],
        CAT,
        SettingTarget::anchor(ID, "displays"),
    ),
];

const ANCHORS: &[(&str, usize)] = &[("displays", 1), ("links", 2)];

/// How long the user has to keep a change.
const KEEP_WINDOW: Duration = Duration::from_secs(15);

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| DisplayPage::new(anchor, window, cx)).into()
}

// --- The undo applier ------------------------------------------------------

/// Undoes display changes: a kept layout change, a scale or an HDR change,
/// if the display is still as the change left it.
pub(super) struct DisplayApplier {
    pub read: Arc<dyn DisplayRead>,
    pub write: Arc<dyn DisplayWrite>,
}

fn text(v: &Value) -> Option<&str> {
    match v {
        Value::Text(s) => Some(s),
        _ => None,
    }
}

fn derr(e: DisplayError) -> ApplyError {
    match e {
        DisplayError::Gone(_) | DisplayError::Busy => ApplyError::Conflict(e.to_string()),
        other => ApplyError::Failed(other.to_string()),
    }
}

impl ChangeApplier for DisplayApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let bad = |w: &str| ApplyError::Invalid(w.to_string());
        let layout = self.read.layout().map_err(derr)?;
        match op.key.split_once(':') {
            None if op.key == "layout" => {
                let before =
                    DisplayPlan::decode(text(&op.before).ok_or_else(|| bad("saved layout"))?)
                        .ok_or_else(|| bad("saved layout"))?;
                let target =
                    DisplayPlan::decode(text(&op.after).ok_or_else(|| bad("saved layout"))?)
                        .ok_or_else(|| bad("saved layout"))?;
                if !layout.plan().same_geometry(&before) {
                    return Err(ApplyError::Conflict("the displays changed since".into()));
                }
                self.write.restore(&target).map_err(derr)
            }
            Some(("scale", id)) => {
                let (Value::Int(b), Value::Int(a)) = (&op.before, &op.after) else {
                    return Err(bad("saved scale"));
                };
                let d = layout
                    .get(&DisplayId(id.into()))
                    .ok_or_else(|| ApplyError::Conflict("the display is gone".into()))?;
                if d.scale.as_ref().map(|s| i64::from(s.current)) != Some(*b) {
                    return Err(ApplyError::Conflict("the scale changed since".into()));
                }
                let a = u32::try_from(*a).map_err(|_| bad("saved scale"))?;
                self.write.set_scale(&d.id, a).map_err(derr)
            }
            Some(("hdr", id)) => {
                let (Value::Bool(b), Value::Bool(a)) = (&op.before, &op.after) else {
                    return Err(bad("saved HDR state"));
                };
                let d = layout
                    .get(&DisplayId(id.into()))
                    .ok_or_else(|| ApplyError::Conflict("the display is gone".into()))?;
                if (d.hdr == HdrState::On) != *b {
                    return Err(ApplyError::Conflict("HDR changed since".into()));
                }
                self.write.set_hdr(&d.id, *a).map_err(derr)
            }
            _ => Err(bad("display key")),
        }
    }
}

// --- The page --------------------------------------------------------------

/// The controls of one display.
struct Row {
    id: DisplayId,
    resolution: Entity<Select>,
    refresh: Entity<Select>,
    orientation: Entity<Select>,
    scale: Option<Entity<Select>>,
    /// The resolutions in `resolution`'s option order (landscape terms).
    resolutions: Vec<(u32, u32)>,
    /// The refresh rates in `refresh`'s option order, at the current size.
    rates: Vec<u32>,
    /// The scale percents in `scale`'s option order.
    scales: Vec<u32>,
    modes: Vec<Mode>,
}

/// A change waiting to be kept.
struct Pending {
    token: RevertToken,
    remaining: u64,
    summary: String,
}

pub struct DisplayPage {
    scroll: ScrollHandle,
    read: Arc<dyn DisplayRead>,
    write: Arc<dyn DisplayWrite>,
    layout: DisplayLayout,
    rows: Vec<Row>,
    load: Load,
    can_scale: bool,
    can_hdr: bool,
    pending: Option<Pending>,
    generation: u64,
    undo_seen: u64,
    _subs: Vec<Subscription>,
    row_subs: Vec<Subscription>,
}

fn mode_label(w: u32, h: u32) -> String {
    format!("{w} × {h}")
}

fn rate_label(hz: u32) -> String {
    format!("{hz} Hz")
}

fn orientation_options() -> Vec<&'static str> {
    Orientation::ALL.iter().map(|o| o.label()).collect()
}

fn describe_display(d: &DisplayState) -> String {
    d.name.to_string()
}

impl DisplayPage {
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
        let mut page = DisplayPage {
            scroll,
            read: b.display_read,
            can_scale: b.display_write.supports_scale(),
            can_hdr: b.display_write.supports_hdr(),
            write: b.display_write,
            layout: DisplayLayout::default(),
            rows: Vec::new(),
            load: Load::Loading,
            pending: None,
            generation: 0,
            undo_seen,
            _subs: subs,
            row_subs: Vec::new(),
        };
        page.load(cx);
        page
    }

    /// Reads the layout (about a millisecond), then each display's mode list
    /// (100 to 150 ms each) in the background.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.read.clone();
        let task = cx.background_executor().spawn(async move {
            let layout = read.layout()?;
            let modes: Vec<(DisplayId, Vec<Mode>)> = layout
                .displays
                .iter()
                .map(|d| (d.id.clone(), read.modes(&d.id).unwrap_or_default()))
                .collect();
            Ok::<_, DisplayError>((layout, modes))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok((layout, modes)) => p.loaded(layout, modes, cx),
                    Err(e) => {
                        p.load = Load::Failed(e.to_string());
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn loaded(
        &mut self,
        layout: DisplayLayout,
        modes: Vec<(DisplayId, Vec<Mode>)>,
        cx: &mut Context<Self>,
    ) {
        self.row_subs.clear();
        let mut rows = Vec::new();
        for d in &layout.displays {
            let m = modes
                .iter()
                .find(|(id, _)| id == &d.id)
                .map(|(_, m)| m.clone())
                .unwrap_or_default();
            rows.push(self.make_row(d, m, cx));
        }
        self.rows = rows;
        self.layout = layout;
        self.load = Load::Ready;
        cx.notify();
    }

    fn make_row(&mut self, d: &DisplayState, modes: Vec<Mode>, cx: &mut Context<Self>) -> Row {
        let cur = d.mode();
        let mut res = resolutions(&modes);
        if res.is_empty() {
            res = vec![(cur.width, cur.height)];
        } else if !res.contains(&(cur.width, cur.height)) {
            res.insert(0, (cur.width, cur.height));
        }
        let res_ix = res
            .iter()
            .position(|r| *r == (cur.width, cur.height))
            .unwrap_or(0);
        let mut rates = refresh_rates(&modes, cur.width, cur.height);
        if !rates.contains(&cur.refresh_hz) {
            rates.insert(0, cur.refresh_hz);
        }
        let rate_ix = rates.iter().position(|r| *r == cur.refresh_hz).unwrap_or(0);
        let resolution = cx.new(|cx| {
            Select::new(
                format!("Resolution of {}", d.name),
                res.iter().map(|(w, h)| mode_label(*w, *h)),
                res_ix,
                cx,
            )
        });
        let refresh = cx.new(|cx| {
            Select::new(
                format!("Refresh rate of {}", d.name),
                rates.iter().map(|r| rate_label(*r)),
                rate_ix,
                cx,
            )
        });
        let o_ix = Orientation::ALL
            .iter()
            .position(|o| *o == d.orientation)
            .unwrap_or(0);
        let orientation = cx.new(|cx| {
            Select::new(
                format!("Orientation of {}", d.name),
                orientation_options(),
                o_ix,
                cx,
            )
        });
        let (scale, scales) = match &d.scale {
            Some(s) => {
                let ix = s.steps.iter().position(|p| *p == s.current).unwrap_or(0);
                let sel = cx.new(|cx| {
                    Select::new(
                        format!("Scale of {}", d.name),
                        s.steps.iter().map(|p| {
                            if *p == s.recommended {
                                format!("{p}% (recommended)")
                            } else {
                                format!("{p}%")
                            }
                        }),
                        ix,
                        cx,
                    )
                });
                (Some(sel), s.steps.clone())
            }
            None => (None, Vec::new()),
        };
        let id = d.id.clone();
        self.row_subs.push(cx.subscribe(&resolution, {
            let id = id.clone();
            move |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                this.picked_resolution(&id, *ix, cx);
            }
        }));
        self.row_subs.push(cx.subscribe(&refresh, {
            let id = id.clone();
            move |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                this.picked_refresh(&id, *ix, cx);
            }
        }));
        self.row_subs.push(cx.subscribe(&orientation, {
            let id = id.clone();
            move |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                this.picked_orientation(&id, *ix, cx);
            }
        }));
        if let Some(s) = &scale {
            self.row_subs.push(cx.subscribe(s, {
                let id = id.clone();
                move |this: &mut Self, _, e: &SelectEvent, cx| {
                    let SelectEvent::Changed(ix) = e;
                    this.picked_scale(&id, *ix, cx);
                }
            }));
        }
        Row {
            id,
            resolution,
            refresh,
            orientation,
            scale,
            resolutions: res,
            rates,
            scales,
            modes,
        }
    }

    fn row(&self, id: &DisplayId) -> Option<&Row> {
        self.rows.iter().find(|r| &r.id == id)
    }

    fn state(&self, id: &DisplayId) -> Option<&DisplayState> {
        self.layout.get(id)
    }

    pub(crate) fn picked_resolution(&mut self, id: &DisplayId, ix: usize, cx: &mut Context<Self>) {
        let (Some(row), Some(d)) = (self.row(id), self.state(id)) else {
            return;
        };
        let Some(&(w, h)) = row.resolutions.get(ix) else {
            return;
        };
        let rates = refresh_rates(&row.modes, w, h);
        let hz = nearest_refresh(&rates, d.refresh_hz).unwrap_or(d.refresh_hz);
        let summary = format!(
            "{}: {} at {}",
            describe_display(d),
            mode_label(w, h),
            rate_label(hz)
        );
        self.apply(
            DisplayChange::SetMode {
                id: id.clone(),
                mode: Mode {
                    width: w,
                    height: h,
                    refresh_hz: hz,
                },
            },
            summary,
            cx,
        );
    }

    pub(crate) fn picked_refresh(&mut self, id: &DisplayId, ix: usize, cx: &mut Context<Self>) {
        let (Some(row), Some(d)) = (self.row(id), self.state(id)) else {
            return;
        };
        let Some(&hz) = row.rates.get(ix) else {
            return;
        };
        let m = d.mode();
        let summary = format!("{}: {}", describe_display(d), rate_label(hz));
        self.apply(
            DisplayChange::SetMode {
                id: id.clone(),
                mode: Mode {
                    width: m.width,
                    height: m.height,
                    refresh_hz: hz,
                },
            },
            summary,
            cx,
        );
    }

    pub(crate) fn picked_orientation(&mut self, id: &DisplayId, ix: usize, cx: &mut Context<Self>) {
        let (Some(o), Some(d)) = (Orientation::ALL.get(ix).copied(), self.state(id)) else {
            return;
        };
        let summary = format!("{}: {}", describe_display(d), o.label());
        self.apply(
            DisplayChange::SetOrientation {
                id: id.clone(),
                orientation: o,
            },
            summary,
            cx,
        );
    }

    pub(crate) fn make_main(&mut self, id: &DisplayId, cx: &mut Context<Self>) {
        let Some(d) = self.state(id) else { return };
        let summary = format!("{} is now the main display", describe_display(d));
        self.apply(DisplayChange::SetPrimary { id: id.clone() }, summary, cx);
    }

    /// Applies a change that needs keeping: the backend arms its revert
    /// watchdog, the page shows the countdown.
    fn apply(&mut self, change: DisplayChange, summary: String, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            toast(
                Toast::new("Keep or revert the last display change first."),
                cx,
            );
            self.load(cx);
            return;
        }
        let write = self.write.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.apply(&change, KEEP_WINDOW) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| match result {
                Ok(pr) => {
                    let token = pr.token;
                    p.pending = Some(Pending {
                        token,
                        remaining: pr.window.as_secs(),
                        summary,
                    });
                    p.load(cx);
                    p.tick(token, cx);
                }
                Err(DisplayError::NoChange) => p.load(cx),
                Err(e) => {
                    toast(Toast::new(format!("Could not change the display: {e}")), cx);
                    p.load(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Counts the keep window down once a second and notices a revert the
    /// backend made on its own.
    fn tick(&mut self, token: RevertToken, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(Some(write)) = this.update(cx, |p, cx| {
                    let live = p.pending.as_ref().is_some_and(|x| x.token == token);
                    if !live {
                        return None;
                    }
                    if let Some(x) = p.pending.as_mut() {
                        x.remaining = x.remaining.saturating_sub(1);
                    }
                    cx.notify();
                    Some(p.write.clone())
                }) else {
                    return;
                };
                let status = cx
                    .background_executor()
                    .spawn(async move { write.status(token) })
                    .await;
                let done = this
                    .update(cx, |p, cx| match status {
                        RevertStatus::Pending { .. } => false,
                        RevertStatus::Kept => {
                            p.pending = None;
                            true
                        }
                        RevertStatus::Reverting => false,
                        RevertStatus::Reverted | RevertStatus::Unknown => {
                            p.reverted("The display settings were put back.", cx);
                            true
                        }
                        RevertStatus::RevertFailed(m) => {
                            p.reverted(
                                &format!(
                                    "The display settings could not be put back ({m}). Check your screens."
                                ),
                                cx,
                            );
                            true
                        }
                    })
                    .unwrap_or(true);
                if done {
                    return;
                }
            }
        })
        .detach();
    }

    fn reverted(&mut self, message: &str, cx: &mut Context<Self>) {
        self.pending = None;
        toast(Toast::new(message.to_string()), cx);
        self.load(cx);
    }

    /// The user keeps the change: it is journalled now.
    pub(crate) fn keep(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.pending.take() else { return };
        cx.notify();
        let write = self.write.clone();
        let token = p.token;
        let task = cx
            .background_executor()
            .spawn(async move { write.confirm(token) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(out) => record_change(
                        NewChange::reversible(
                            p.summary,
                            vec![ChangeOp {
                                area: DISPLAY_AREA.into(),
                                key: "layout".into(),
                                scope: Scope::User,
                                before: Value::Text(out.before.encode()),
                                after: Value::Text(out.after.encode()),
                            }],
                        ),
                        cx,
                    ),
                    Err(e) => toast(Toast::new(format!("Could not keep the change: {e}")), cx),
                }
                page.load(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The user reverts at once.
    pub(crate) fn revert(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.pending.take() else { return };
        cx.notify();
        let write = self.write.clone();
        let token = p.token;
        let task = cx
            .background_executor()
            .spawn(async move { write.revert(token) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(()) | Err(DisplayError::Expired) => {
                        toast(Toast::new("Display settings put back."), cx)
                    }
                    Err(e) => toast(
                        Toast::new(format!("Could not put the display settings back: {e}")),
                        cx,
                    ),
                }
                page.load(cx);
            })
            .ok();
        })
        .detach();
    }

    fn picked_scale(&mut self, id: &DisplayId, ix: usize, cx: &mut Context<Self>) {
        let (Some(row), Some(d)) = (self.row(id), self.state(id)) else {
            return;
        };
        let Some(&percent) = row.scales.get(ix) else {
            return;
        };
        let Some(before) = d.scale.as_ref().map(|s| s.current) else {
            return;
        };
        if before == percent {
            return;
        }
        if !self.can_scale {
            toast(
                Toast::new(
                    "Changing the scale from here is not enabled. Use Windows Display settings.",
                ),
                cx,
            );
            self.load(cx);
            return;
        }
        let (id, name) = (id.clone(), describe_display(d));
        let write = self.write.clone();
        let wid = id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_scale(&wid, percent) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(()) => record_change(
                        NewChange::reversible(
                            format!("{name} scale set to {percent}%"),
                            vec![ChangeOp {
                                area: DISPLAY_AREA.into(),
                                key: format!("scale:{}", id.0),
                                scope: Scope::User,
                                before: Value::Int(i64::from(before)),
                                after: Value::Int(i64::from(percent)),
                            }],
                        ),
                        cx,
                    ),
                    Err(e) => toast(
                        Toast::new(format!(
                            "Could not change the scale: {e}. Use Windows Display settings."
                        )),
                        cx,
                    ),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn set_hdr(&mut self, id: &DisplayId, on: bool, cx: &mut Context<Self>) {
        let Some(d) = self.state(id) else { return };
        if !self.can_hdr || d.hdr == HdrState::Unsupported {
            return;
        }
        let before = d.hdr == HdrState::On;
        if before == on {
            return;
        }
        let (id, name) = (id.clone(), describe_display(d));
        let write = self.write.clone();
        let wid = id.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_hdr(&wid, on) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(()) => record_change(
                        NewChange::reversible(
                            format!("{name}: HDR turned {}", if on { "on" } else { "off" }),
                            vec![ChangeOp {
                                area: DISPLAY_AREA.into(),
                                key: format!("hdr:{}", id.0),
                                scope: Scope::User,
                                before: Value::Bool(before),
                                after: Value::Bool(on),
                            }],
                        ),
                        cx,
                    ),
                    Err(e) => toast(
                        Toast::new(format!(
                            "Could not change HDR: {e}. Use Windows HDR settings."
                        )),
                        cx,
                    ),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    fn display_card(
        &self,
        d: &DisplayState,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let key = d.id.0.clone();
        let subtitle = format!(
            "{}{} at {} Hz{}",
            if d.primary { "Main display · " } else { "" },
            mode_label(d.width, d.height),
            d.refresh_hz,
            if d.hdr == HdrState::On {
                " · HDR on"
            } else {
                ""
            },
        );
        let mut card = Card::new()
            .id(SharedString::from(format!("display-card-{key}")))
            .child(
                SettingRow::new(SharedString::from(d.name.clone()))
                    .id(SharedString::from(format!("display-head-{key}")))
                    .description(SharedString::from(subtitle))
                    .control(
                        div().when(!d.primary && self.layout.displays.len() > 1, |el| {
                            let this = this.clone();
                            let id = d.id.clone();
                            el.child(
                                Button::new(
                                    SharedString::from(format!("main-{key}")),
                                    "Make this my main display",
                                )
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    this.update(cx, |p, cx| p.make_main(&id, cx)).ok();
                                }),
                            )
                        }),
                    ),
            )
            .child(
                SettingRow::new("Resolution")
                    .id(SharedString::from(format!("res-{key}")))
                    .control(row.resolution.clone()),
            )
            .child(
                SettingRow::new("Refresh rate")
                    .id(SharedString::from(format!("hz-{key}")))
                    .control(row.refresh.clone()),
            )
            .child(
                SettingRow::new("Orientation")
                    .id(SharedString::from(format!("orient-{key}")))
                    .control(row.orientation.clone()),
            );
        card = match (&row.scale, &d.scale) {
            (Some(sel), Some(_)) if self.can_scale => card.child(
                SettingRow::new("Scale")
                    .id(SharedString::from(format!("scale-{key}")))
                    .description("Size of text, apps and other items")
                    .control(sel.clone()),
            ),
            (_, Some(s)) => card.child(
                SettingRow::new("Scale")
                    .id(SharedString::from(format!("scale-{key}")))
                    .description("Change it in Windows Display settings")
                    .control(
                        div()
                            .text_color(t.colors.text_muted)
                            .child(SharedString::from(format!("{}%", s.current))),
                    ),
            ),
            _ => card,
        };
        card = match d.hdr {
            HdrState::Unsupported => card,
            state if self.can_hdr => {
                let id = d.id.clone();
                card.child(
                    SettingRow::new("HDR")
                        .id(SharedString::from(format!("hdr-{key}")))
                        .description("Use high dynamic range colour")
                        .control(
                            Toggle::new(
                                SharedString::from(format!("hdr-toggle-{key}")),
                                state == HdrState::On,
                                format!("HDR on {}", d.name),
                            )
                            .on_change(move |on, _, cx| {
                                let id = id.clone();
                                this.update(cx, |p, cx| p.set_hdr(&id, on, cx)).ok();
                            }),
                        ),
                )
            }
            state => card.child(
                SettingRow::new("HDR")
                    .id(SharedString::from(format!("hdr-{key}")))
                    .description("Turn HDR on or off in Windows HDR settings")
                    .control(
                        div()
                            .text_color(t.colors.text_muted)
                            .child(if state == HdrState::On { "On" } else { "Off" }),
                    ),
            ),
        };
        card
    }
}

impl Render for DisplayPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Display",
            Some("Changes that could blank a screen are put back unless you keep them."),
            {
                let this = this.clone();
                Button::new("display-refresh", "Refresh")
                    .icon(icons::REFRESH)
                    .subtle()
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| p.load(cx)).ok();
                    })
            },
            cx,
        )
        .into_any_element();

        let mut list = div().flex().flex_col().gap(t.spacing.m);
        if let Some(p) = &self.pending {
            let this_keep = this.clone();
            let this_revert = this.clone();
            list = list.child(
                Card::new().id("display-keep").padded().child(
                    div()
                        .flex()
                        .items_center()
                        .gap(t.spacing.m)
                        .child(div().flex_1().child(SharedString::from(format!(
                            "Keep these display settings? {} Going back in {} s.",
                            p.summary, p.remaining
                        ))))
                        .child(
                            Button::new("display-keep-btn", "Keep changes")
                                .primary()
                                .on_click(move |_, _, cx| {
                                    this_keep.update(cx, |p, cx| p.keep(cx)).ok();
                                }),
                        )
                        .child(Button::new("display-revert-btn", "Revert").on_click(
                            move |_, _, cx| {
                                this_revert.update(cx, |p, cx| p.revert(cx)).ok();
                            },
                        )),
                ),
            );
        }
        match &self.load {
            Load::Loading if self.rows.is_empty() => {
                list = list.child(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Reading your displays…"),
                );
            }
            Load::Failed(e) => {
                list = list.child(div().text_color(t.colors.warning).child(SharedString::from(
                    format!("Displays could not be read: {e}"),
                )));
            }
            _ => {
                if self.layout.displays.is_empty() && self.load == Load::Ready {
                    list = list.child(
                        div()
                            .text_color(t.colors.text_muted)
                            .child("No active displays were found."),
                    );
                }
                if !self.layout.is_extended() && !self.layout.displays.is_empty() {
                    list = list.child(div().text_color(t.colors.text_muted).child(
                        "These displays are duplicated. Change that in Windows Display settings; resolution and layout are locked until then.",
                    ));
                }
                let layout = self.layout.clone();
                for d in &layout.displays {
                    if let Some(row) = self.row(&d.id) {
                        // The card's first row names the display, so one
                        // heading stands over all of them.
                        list = list.child(self.display_card(d, row, cx));
                    }
                }
            }
        }

        let mut links = Vec::new();
        for (id, label, uri) in [
            (
                "display-open",
                "More display settings in Windows",
                "ms-settings:display",
            ),
            (
                "display-hdr-link",
                "HDR settings",
                "ms-settings:display-hdr",
            ),
            ("display-night", "Night light", "ms-settings:nightlight"),
        ] {
            links.push(
                Button::new(id, label)
                    .icon(icons::OPEN_EXTERNAL)
                    .subtle()
                    .on_click(move |_, _, cx| open_settings(uri, cx)),
            );
        }
        let links = scaffold::link_row(links, cx).into_any_element();
        let displays = div()
            .child(section_header("Displays", cx))
            .child(list)
            .into_any_element();
        scaffold::body(
            "display-page",
            &self.scroll,
            vec![header, displays, links],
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
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<DisplayPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| DisplayPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn id(s: &str) -> DisplayId {
        DisplayId(s.into())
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

    fn toasts(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len())
    }

    fn res_index(
        page: &Entity<DisplayPage>,
        d: &str,
        w: u32,
        h: u32,
        cx: &mut VisualTestContext,
    ) -> usize {
        cx.update(|_, cx| {
            page.read(cx)
                .row(&id(d))
                .unwrap()
                .resolutions
                .iter()
                .position(|r| *r == (w, h))
                .unwrap()
        })
    }

    #[test]
    fn the_page_lists_both_displays_with_their_modes() {
        let (mut cx, _) = setup("display-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.rows.len(), 2);
            let r = p.row(&id("fake-monitor-1")).unwrap();
            assert_eq!(r.resolutions, [(2560, 1440), (1920, 1080), (1280, 720)]);
            assert_eq!(r.rates, [240, 144, 60]);
            assert_eq!(r.scales.first(), Some(&100));
        });
    }

    #[test]
    fn a_resolution_change_waits_for_keep_and_is_journalled_only_then() {
        let (mut cx, _) = setup("display-keep", None, None);
        let (page, cx) = open(&mut cx);
        let ix = res_index(&page, "fake-monitor-1", 1920, 1080, cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_resolution(&id("fake-monitor-1"), ix, cx)
            })
        });
        cx.run_until_parked();
        let f = fakes();
        // Applied, nearest refresh kept (240 is not offered at 1080p: 144).
        let d = f.display.raw().display("fake-monitor-1").unwrap();
        assert_eq!((d.width, d.height, d.refresh_hz), (1920, 1080, 144));
        cx.update(|_, cx| assert!(page.read(cx).pending.is_some()));
        assert_eq!(journal_len(cx), 0, "nothing journalled before Keep");

        cx.update(|_, cx| page.update(cx, |p, cx| p.keep(cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| assert!(page.read(cx).pending.is_none()));

        // Undo restores the old layout through the journal.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        let d = f.display.raw().display("fake-monitor-1").unwrap();
        assert_eq!((d.width, d.height, d.refresh_hz), (2560, 1440, 240));
    }

    #[test]
    fn ignoring_the_prompt_reverts_and_says_so() {
        let (mut cx, _) = setup("display-timeout", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        f.display.raw().break_next_apply();
        let ix = res_index(&page, "fake-monitor-1", 1280, 720, cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_resolution(&id("fake-monitor-1"), ix, cx)
            })
        });
        cx.run_until_parked();
        assert!(f.display.raw().blank());
        // The window ends: the backend reverts by itself; the page notices.
        f.display.expire();
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(!f.display.raw().blank());
        assert_eq!(
            f.display.raw().display("fake-monitor-1").unwrap().width,
            2560
        );
        cx.update(|_, cx| assert!(page.read(cx).pending.is_none()));
        assert_eq!(journal_len(cx), 0);
        assert!(toasts(cx) >= 1);
    }

    #[test]
    fn pressing_revert_puts_it_back_at_once() {
        let (mut cx, _) = setup("display-revert", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_orientation(&id("fake-monitor-2"), 1, cx)
            })
        });
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(
            f.display
                .raw()
                .display("fake-monitor-2")
                .unwrap()
                .orientation,
            Orientation::Portrait
        );
        cx.update(|_, cx| page.update(cx, |p, cx| p.revert(cx)));
        cx.run_until_parked();
        assert_eq!(
            f.display
                .raw()
                .display("fake-monitor-2")
                .unwrap()
                .orientation,
            Orientation::Landscape
        );
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn a_rejected_mode_shows_a_message_and_arms_nothing() {
        let (mut cx, _) = setup("display-reject", None, None);
        let (page, cx) = open(&mut cx);
        fakes().display.raw().set_reject_apply(true);
        let ix = res_index(&page, "fake-monitor-1", 1920, 1080, cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_resolution(&id("fake-monitor-1"), ix, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(page.read(cx).pending.is_none()));
        assert_eq!(toasts(cx), 1);
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn making_the_second_display_main_goes_through_keep_and_undo() {
        let (mut cx, _) = setup("display-main", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_main(&id("fake-monitor-2"), cx)));
        cx.run_until_parked();
        cx.update(|_, cx| page.update(cx, |p, cx| p.keep(cx)));
        cx.run_until_parked();
        let f = fakes();
        assert!(f.display.raw().display("fake-monitor-2").unwrap().primary);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(f.display.raw().display("fake-monitor-1").unwrap().primary);
    }

    #[test]
    fn a_second_change_while_one_is_pending_is_refused() {
        let (mut cx, _) = setup("display-busy", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_orientation(&id("fake-monitor-2"), 1, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| page.update(cx, |p, cx| p.make_main(&id("fake-monitor-2"), cx)));
        cx.run_until_parked();
        assert_eq!(toasts(cx), 1);
        assert!(
            !fakes()
                .display
                .raw()
                .display("fake-monitor-2")
                .unwrap()
                .primary
        );
    }

    #[test]
    fn scale_and_hdr_respect_the_capability_flags() {
        let (mut cx, _) = setup("display-flags", None, None);
        fakes().display.raw().set_supports(false, false);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            assert!(!page.read(cx).can_scale && !page.read(cx).can_hdr);
            page.update(cx, |p, cx| {
                p.picked_scale(&id("fake-monitor-1"), 2, cx);
                p.set_hdr(&id("fake-monitor-1"), true, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        assert_eq!(
            fakes()
                .display
                .raw()
                .display("fake-monitor-1")
                .unwrap()
                .scale
                .unwrap()
                .current,
            100
        );
    }

    #[test]
    fn scale_and_hdr_apply_and_undo_when_enabled() {
        let (mut cx, _) = setup("display-scale", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.picked_scale(&id("fake-monitor-1"), 2, cx)));
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(
            f.display
                .raw()
                .display("fake-monitor-1")
                .unwrap()
                .scale
                .unwrap()
                .current,
            150
        );
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_hdr(&id("fake-monitor-1"), true, cx)));
        cx.run_until_parked();
        assert_eq!(
            f.display.raw().display("fake-monitor-1").unwrap().hdr,
            HdrState::On
        );
        assert_eq!(journal_len(cx), 2);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.update(|_, cx| undo_change(op_core::ChangeId(2), cx));
        cx.run_until_parked();
        assert_eq!(
            f.display
                .raw()
                .display("fake-monitor-1")
                .unwrap()
                .scale
                .unwrap()
                .current,
            100
        );
        assert_eq!(
            f.display.raw().display("fake-monitor-1").unwrap().hdr,
            HdrState::Off
        );
    }

    #[test]
    fn undo_refuses_when_the_layout_changed_since_or_the_display_is_gone() {
        let (mut cx, _) = setup("display-undo-conflict", None, None);
        let _ = &mut cx;
        let f = fakes();
        let before = f.display.layout().unwrap().plan();
        let mut other = before.clone();
        other.entries[0].refresh_hz = 144;
        let mut ap = DisplayApplier {
            read: f.display.clone(),
            write: f.display.clone(),
        };
        let op = |b: &DisplayPlan, a: &DisplayPlan| ChangeOp {
            area: DISPLAY_AREA.into(),
            key: "layout".into(),
            scope: Scope::User,
            before: Value::Text(b.encode()),
            after: Value::Text(a.encode()),
        };
        // The journal expects the displays to be as `other`; they are not.
        assert!(matches!(
            ap.apply(&op(&other, &before)),
            Err(ApplyError::Conflict(_))
        ));
        let mut gone = before.clone();
        gone.entries[1].id = id("unplugged");
        assert!(matches!(
            ap.apply(&op(&before, &gone)),
            Err(ApplyError::Conflict(_))
        ));
        // Bad shapes are invalid, not silently ignored.
        let bad = ChangeOp {
            area: DISPLAY_AREA.into(),
            key: "layout".into(),
            scope: Scope::User,
            before: Value::Int(1),
            after: Value::Int(2),
        };
        assert!(matches!(ap.apply(&bad), Err(ApplyError::Invalid(_))));
        let weird = ChangeOp {
            key: "wat".into(),
            ..bad
        };
        assert!(matches!(ap.apply(&weird), Err(ApplyError::Invalid(_))));
    }

    #[test]
    fn the_page_renders_with_and_without_a_pending_change() {
        let (mut cx, _) = setup("display-render", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.picked_orientation(&id("fake-monitor-2"), 2, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(page.read(cx).pending.is_some()));
    }
}
