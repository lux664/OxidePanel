//! Date and time: the clock, the time zone (with search) and its daylight
//! saving switch, and the automatic-time state.
//!
//! The **time zone** is changed by this process (no helper; see `mod.rs`).
//! Setting the clock, automatic time, automatic time zone and "sync now" need
//! the elevated helper: until it is connected they are shown read-only, with
//! a link to the Windows page.

use super::{CAT, DATETIME_AREA, Load, bool_of, current_backend, failed, open_settings, text_of};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change_ids, toast};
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
    Button, Card, LinkRow, ListState, SettingRow, TextInput, TextInputEvent, Toast, Toggle,
    list_row, list_row_rule, section_header, virtual_list,
};
use op_ui::icons;
use op_win::personal::clock::{filter_zones, format_offset};
use op_win::personal::region::format_pattern;
use op_win::personal::{
    ClockRead, ClockSnapshot, ClockWrite, CurrentZone, Formats, RegionNames, SyncService,
    SyncState, WriteError, ZoneInfo, ZoneKey, ZoneSelection,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ID: PageId = PageId::new("personal.datetime");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Date and time",
    description: "The clock, time zone, daylight saving and automatic time",
    category: CAT,
    icon: icons::DATE_TIME,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "personal.datetime.zone",
        "Time zone",
        "Choose the time zone, with search",
        &[
            "timezone",
            "utc",
            "gmt",
            "change time zone",
            "clock zone",
            "pacific",
            "eastern",
            "central",
            "europe",
        ],
        CAT,
        SettingTarget::anchor(ID, "zone"),
    )
    // The Windows Date & time page: zone, DST and sync are all on this page.
    .replacing(&["ms.dateandtime"]),
    SettingEntry::new(
        "personal.datetime.dst",
        "Adjust for daylight saving time automatically",
        "Turn automatic daylight saving changes on or off",
        &["dst", "summer time", "clocks change", "daylight savings"],
        CAT,
        SettingTarget::anchor(ID, "zone"),
    ),
    SettingEntry::new(
        "personal.datetime.clock",
        "Current date and time",
        "See the clock with your date and time formats",
        &["clock", "what time is it", "today", "date"],
        CAT,
        SettingTarget::anchor(ID, "clock"),
    ),
    SettingEntry::new(
        "personal.datetime.auto",
        "Set time automatically",
        "Whether Windows keeps the clock right from a time server",
        &[
            "ntp",
            "time server",
            "internet time",
            "sync",
            "w32time",
            "time.windows.com",
        ],
        CAT,
        SettingTarget::anchor(ID, "sync"),
    ),
    SettingEntry::new(
        "personal.datetime.autozone",
        "Set time zone automatically",
        "Whether Windows picks the time zone from your location",
        &["location", "automatic zone", "tzautoupdate"],
        CAT,
        SettingTarget::anchor(ID, "sync"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[("clock", 1), ("zone", 2), ("sync", 3)];

const WINDOWS_DATETIME_PAGE: &str = "ms-settings:dateandtime";

/// The journal op for a zone change. The zone is machine-wide state, so the
/// scope is `Machine`, though this process writes it without the helper.
fn zone_op(before: &ZoneSelection, after: &ZoneSelection) -> ChangeOp {
    ChangeOp {
        area: DATETIME_AREA.into(),
        key: "zone".into(),
        scope: Scope::Machine,
        before: Value::Text(before.to_text()),
        after: Value::Text(after.to_text()),
    }
}

fn zone_text(z: &ZoneInfo) -> String {
    format!("{} · {}", z.name, format_offset(z.utc_offset_minutes))
}

/// Undoes zone changes the UI made itself. Entries that carry helper journal
/// ids (the automatic switches, a zone set through the helper fallback) are
/// undone through the helper instead and never reach this applier; the
/// switch arm serves entries recorded without ids.
pub(super) struct DatetimeApplier {
    pub read: Arc<dyn ClockRead>,
    pub write: Arc<dyn ClockWrite>,
}

impl ChangeApplier for DatetimeApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let invalid = |what: &str| ApplyError::Invalid(format!("saved {what}"));
        match op.key.as_str() {
            "zone" => {
                let before = text_of(&op.before)
                    .and_then(ZoneSelection::from_text)
                    .ok_or_else(|| invalid("time zone"))?;
                let after = text_of(&op.after)
                    .and_then(ZoneSelection::from_text)
                    .ok_or_else(|| invalid("time zone"))?;
                let now = self.read.zone().map_err(failed)?;
                if now.key != before.key || now.auto_dst != before.auto_dst {
                    return Err(ApplyError::Conflict("the time zone changed since".into()));
                }
                self.write
                    .set_zone(&after.key, after.auto_dst)
                    .map(|_| ())
                    .map_err(failed)
            }
            "auto_time" | "auto_zone" => {
                let before = bool_of(&op.before).ok_or_else(|| invalid("switch"))?;
                let after = bool_of(&op.after).ok_or_else(|| invalid("switch"))?;
                let s = self.read.sync_state().map_err(failed)?;
                let now = if op.key == "auto_time" {
                    s.auto_time
                } else {
                    s.auto_zone
                };
                if now != Some(before) {
                    return Err(ApplyError::Conflict(format!("{} changed since", op.key)));
                }
                if op.key == "auto_time" {
                    self.write.set_auto_time(after).map(|_| ()).map_err(failed)
                } else {
                    self.write.set_auto_zone(after).map(|_| ()).map_err(failed)
                }
            }
            other => Err(ApplyError::Invalid(format!("date and time key {other:?}"))),
        }
    }
}

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| DatetimePage::new(anchor, window, cx)).into()
}

/// Everything the page reads, in one background pass.
struct Loaded {
    clock: ClockSnapshot,
    zone: CurrentZone,
    sync: SyncState,
    formats: Formats,
    names: RegionNames,
}

pub struct DatetimePage {
    scroll: ScrollHandle,
    backend: super::PersonalBackend,
    loaded: Option<Loaded>,
    load: Load,
    zones: Vec<ZoneInfo>,
    zones_load: Load,
    filtered: Vec<ZoneInfo>,
    list: ListState,
    search: Entity<TextInput>,
    /// When `loaded.clock` was read, to tick without calling the system.
    read_at: Instant,
    generation: u64,
    undo_seen: u64,
    /// The control whose change is with Windows (`auto_time`, `auto_zone`,
    /// `zone` or `sync`); the others wait too.
    busy: Option<&'static str>,
    /// What the helper's last answer meant when it was neither a plain
    /// success nor a plain refusal (sent but not confirmed, a restart
    /// needed, a failed rollback).
    note: Option<String>,
    /// The note is a warning: the previous setting could not be put back.
    note_warn: bool,
    _subs: Vec<Subscription>,
}

impl DatetimePage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let search = cx.new(|cx| {
            // (Framed by the search field it is shown in.)
            TextInput::new(cx)
                .placeholder("Search time zones")
                .label("Search time zones")
                .bare()
        });
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.undo_seen {
                    this.undo_seen = n;
                    this.load(cx);
                }
            }),
            cx.subscribe(
                &search,
                |this: &mut Self, input, e: &TextInputEvent, cx| match e {
                    TextInputEvent::Changed => {
                        let q = input.read(cx).text().to_string();
                        this.refilter(&q, cx);
                    }
                    TextInputEvent::Submitted => {
                        if let Some(z) = this.filtered.first().cloned() {
                            this.pick_zone(z.key, cx);
                        }
                    }
                },
            ),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = DatetimePage {
            scroll,
            backend: current_backend(),
            loaded: None,
            load: Load::Loading,
            zones: Vec::new(),
            zones_load: Load::Loading,
            filtered: Vec::new(),
            list: ListState::new(),
            search,
            read_at: Instant::now(),
            generation: 0,
            undo_seen,
            busy: None,
            note: None,
            note_warn: false,
            _subs: subs,
        };
        page.load(cx);
        page.load_zones(cx);
        page.start_ticking(cx);
        page
    }

    /// Repaints once a second so the clock moves.
    fn start_ticking(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let clock = self.backend.clock_read.clone();
        let region = self.backend.region_read.clone();
        let task = cx.background_executor().spawn(async move {
            let clock_now = clock.now()?;
            let zone = clock.zone()?;
            let sync = clock.sync_state()?;
            // Formats are cosmetic: fall back to plain ones if unreadable.
            let (formats, names) = match (region.formats(), region.names()) {
                (Ok(f), Ok(n)) => (Some(f), n),
                _ => (None, RegionNames::english()),
            };
            Ok::<_, op_win::Error>((clock_now, zone, sync, formats, names))
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match r {
                    Ok((clock, zone, sync, formats, names)) => {
                        p.loaded = Some(Loaded {
                            clock,
                            zone,
                            sync,
                            formats: formats.unwrap_or_else(plain_formats),
                            names,
                        });
                        p.read_at = Instant::now();
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The zone list comes from the registry and display-name resolution:
    /// slow the first time, so it loads on its own.
    fn load_zones(&mut self, cx: &mut Context<Self>) {
        let clock = self.backend.clock_read.clone();
        let task = cx.background_executor().spawn(async move { clock.zones() });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| {
                match r {
                    Ok(z) => {
                        p.zones = z;
                        p.zones_load = Load::Ready;
                    }
                    Err(e) => p.zones_load = Load::Failed(e.to_string()),
                }
                let q = p.search.read(cx).text().to_string();
                p.refilter(&q, cx);
            })
            .ok();
        })
        .detach();
    }

    fn refilter(&mut self, query: &str, cx: &mut Context<Self>) {
        self.filtered = filter_zones(&self.zones, query)
            .into_iter()
            .cloned()
            .collect();
        self.list.set_len(self.filtered.len(), false);
        cx.notify();
    }

    fn now_local(&self) -> Option<op_win::personal::LocalTime> {
        let l = self.loaded.as_ref()?;
        Some(
            l.clock
                .time
                .plus_seconds(self.read_at.elapsed().as_secs() as i64),
        )
    }

    /// The page side of a refused change: the note when it may have
    /// changed, and a read of what is set now.
    fn refused(&mut self, note: Option<(String, bool)>, cx: &mut Context<Self>) {
        self.busy = None;
        if let Some((note, warn)) = note {
            self.note = Some(note);
            self.note_warn = warn;
        }
        // Either way, show what is set now.
        self.load(cx);
    }

    /// Marks a change as under way; false if one already is.
    fn start(&mut self, which: &'static str, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        self.busy = Some(which);
        self.note = None;
        cx.notify();
        true
    }

    /// Sets the time zone (and keeps the daylight saving switch).
    fn pick_zone(&mut self, key: ZoneKey, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        if l.zone.key == key {
            return;
        }
        let auto_dst = l.zone.auto_dst;
        self.set_zone(key, auto_dst, cx);
    }

    fn set_dst(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        let key = l.zone.key.clone();
        self.set_zone(key, on, cx);
    }

    fn set_zone(&mut self, key: ZoneKey, auto_dst: bool, cx: &mut Context<Self>) {
        if !self.start("zone", cx) {
            return;
        }
        // What the page showed, for a History entry if Windows does not
        // confirm the change.
        let shown = self.loaded.as_ref().map(|l| ZoneSelection {
            key: l.zone.key.clone(),
            auto_dst: l.zone.auto_dst,
        });
        let name = self
            .zones
            .iter()
            .find(|z| z.key == key)
            .map_or_else(|| key.to_string(), |z| z.name.clone());
        if let Some(l) = &mut self.loaded {
            l.zone.key = key.clone();
            l.zone.auto_dst = auto_dst;
            l.zone.name = name.clone();
        }
        cx.notify();
        let write = self.backend.clock_write.clone();
        let read = self.backend.clock_read.clone();
        let k = key.clone();
        let task = cx.background_executor().spawn(async move {
            // The helper's record says whether anything changed; only a
            // lost helper names none, and then this read before and after
            // decides whether History lists it.
            crate::helper::capture_write_probed(
                || read.zone().ok().map(|z| (z.key, z.auto_dst)),
                || write.set_zone(&k, auto_dst),
            )
        });
        cx.spawn(async move |this, cx| {
            let (r, receipt) = task.await;
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| {
                let after = ZoneSelection { key, auto_dst };
                match r {
                    Ok(before) => {
                        if before != after {
                            // Ids only if Windows denied the zone write and
                            // the helper made it instead.
                            record_change_ids(
                                NewChange::reversible(
                                    change_title(&before, &after, &name),
                                    vec![zone_op(&before, &after)],
                                ),
                                &receipt.ids,
                                cx,
                            );
                        }
                        Ok(())
                    }
                    Err(e) => {
                        let unsettled = shown.filter(|b| *b != after).map(|before| {
                            NewChange::reversible(
                                change_title(&before, &after, &name),
                                vec![zone_op(&before, &after)],
                            )
                        });
                        Err(record_refusal("the time zone", e, &receipt, unsettled, cx))
                    }
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, done, cx| match done {
                Ok(()) => {
                    p.busy = None;
                    // The effective offset may have changed.
                    p.load(cx);
                }
                Err(note) => p.refused(note, cx),
            });
        })
        .detach();
    }

    fn set_auto(&mut self, which: &'static str, on: bool, cx: &mut Context<Self>) {
        if !self.start(which, cx) {
            return;
        }
        let write = self.backend.clock_write.clone();
        let read = self.backend.clock_read.clone();
        let task = cx.background_executor().spawn(async move {
            let probe = || {
                read.sync_state().ok().map(|s| {
                    if which == "auto_time" {
                        s.auto_time
                    } else {
                        s.auto_zone
                    }
                })
            };
            crate::helper::capture_write_probed(probe, || {
                if which == "auto_time" {
                    write.set_auto_time(on)
                } else {
                    write.set_auto_zone(on)
                }
            })
        });
        cx.spawn(async move |this, cx| {
            let (r, receipt) = task.await;
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| match r {
                Ok(before) => {
                    if before != on {
                        let what = if which == "auto_time" {
                            "Automatic time"
                        } else {
                            "Automatic time zone"
                        };
                        record_change_ids(
                            NewChange::reversible(
                                format!("{what} turned {}", if on { "on" } else { "off" }),
                                vec![ChangeOp {
                                    area: DATETIME_AREA.into(),
                                    key: which.into(),
                                    scope: Scope::Machine,
                                    before: Value::Bool(before),
                                    after: Value::Bool(on),
                                }],
                            ),
                            &receipt.ids,
                            cx,
                        );
                    }
                    Ok(())
                }
                Err(e) => {
                    let what = if which == "auto_time" {
                        "Automatic time"
                    } else {
                        "Automatic time zone"
                    };
                    let unsettled = NewChange::reversible(
                        format!("{what} turned {}", if on { "on" } else { "off" }),
                        vec![ChangeOp {
                            area: DATETIME_AREA.into(),
                            key: which.into(),
                            scope: Scope::Machine,
                            before: Value::Bool(!on),
                            after: Value::Bool(on),
                        }],
                    );
                    Err(record_refusal(
                        "this setting",
                        e,
                        &receipt,
                        Some(unsettled),
                        cx,
                    ))
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, done, cx| match done {
                Ok(()) => {
                    p.busy = None;
                    p.load(cx);
                }
                Err(note) => p.refused(note, cx),
            });
        })
        .detach();
    }

    fn sync_now(&mut self, cx: &mut Context<Self>) {
        if !self.start("sync", cx) {
            return;
        }
        let write = self.backend.clock_write.clone();
        let task = cx
            .background_executor()
            .spawn(async move { crate::helper::capture_write(|| write.sync_now()) });
        cx.spawn(async move |this, cx| {
            let (r, receipt) = task.await;
            // The toast and History first, page or no page.
            let journal = move |cx: &mut App| match r {
                Ok(()) => {
                    // The helper may answer "asked, not confirmed" (it may
                    // still finish): never shown as a finished sync.
                    toast(
                        Toast::new(if receipt.requested {
                            SYNC_REQUESTED
                        } else {
                            SYNC_DONE
                        }),
                        cx,
                    );
                    Ok(())
                }
                Err(e) => Err(record_refusal("the clock", e, &receipt, None, cx)),
            };
            crate::helper::finish_write(&this, cx, journal, |p, done, cx| match done {
                Ok(()) => {
                    p.busy = None;
                    p.load(cx);
                }
                Err(note) => p.refused(note, cx),
            });
        })
        .detach();
    }
}

/// Windows was asked to sync the clock and has not confirmed it yet.
const SYNC_REQUESTED: &str = "Asked Windows to sync the clock; it has not confirmed it yet.";

/// Windows synced the clock.
const SYNC_DONE: &str = "Windows synced the clock.";

/// Used only if the regional formats cannot be read.
fn plain_formats() -> Formats {
    Formats {
        locale: String::new(),
        short_date: "yyyy-MM-dd".into(),
        long_date: "dddd, MMMM d, yyyy".into(),
        short_time: "HH:mm".into(),
        long_time: "HH:mm:ss".into(),
        first_day: 0,
        decimal: ".".into(),
        thousands: ",".into(),
        grouping: vec![3, 0],
        currency_symbol: String::new(),
        currency_position: 0,
        currency_digits: 2,
        measurement: op_win::personal::Measurement::Metric,
        list_separator: ",".into(),
    }
}

fn service_text(s: SyncService) -> &'static str {
    match s {
        SyncService::Running => "Running",
        SyncService::Stopped => "Stopped",
        SyncService::Missing => "Not installed",
    }
}

/// The journal side of a refused change, done whether or not the page is
/// still open: the unsettled entry (when the helper answered "may have
/// changed"), the toast and History. Returns the page's note and whether it
/// is a warning.
fn record_refusal(
    what: &str,
    e: WriteError,
    receipt: &crate::helper::Receipt,
    unsettled: Option<NewChange>,
    cx: &mut App,
) -> Option<(String, bool)> {
    if let Some(change) = unsettled {
        crate::helper::record_unsettled(
            &change.description,
            change.ops,
            DATETIME_AREA,
            crate::helper::Undo::ByRecord,
            receipt,
            cx,
        );
    }
    crate::helper::report_failure(
        receipt,
        || match &e {
            WriteError::NeedsAdmin(_) => format!(
                "{what} needs the administrator helper, which cannot start here. Use \
                 Windows' page."
            ),
            other => format!("Could not change {what}: {other}"),
        },
        cx,
    );
    receipt.may_have_changed().then(|| {
        (
            receipt.message_or(String::new),
            receipt
                .settle()
                .is_some_and(crate::helper::Settle::is_warning),
        )
    })
}

/// How History names a time zone change: daylight saving alone, or the zone.
fn change_title(before: &ZoneSelection, after: &ZoneSelection, name: &str) -> String {
    if before.key == after.key {
        format!(
            "Automatic daylight saving turned {}",
            if after.auto_dst { "on" } else { "off" }
        )
    } else {
        format!("Time zone set to {name}")
    }
}

impl Render for DatetimePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let status = crate::helper::admin_status(cx).narrowed(self.backend.admin_available());
        let admin = status.usable;
        let muted = |text: SharedString| {
            div()
                .text_size(t.font.caption)
                .text_color(t.colors.text_muted)
                .child(text)
        };

        let mut sections = vec![
            scaffold::header(
                "Date and time",
                Some("The time zone changes at once and can be undone."),
                cx,
            )
            .into_any_element(),
        ];

        // --- Clock ---
        let mut clock = Card::new().id("card-clock").padded();
        match (&self.load, &self.loaded, self.now_local()) {
            (Load::Failed(e), _, _) => {
                clock = clock.child(
                    div()
                        .text_color(t.colors.warning)
                        .child(format!("The clock could not be read: {e}")),
                );
            }
            (_, Some(l), Some(now)) => {
                clock = clock.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(t.spacing.xs)
                        .child(
                            div()
                                .text_size(t.font.title)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format_pattern(&l.formats.long_time, &l.names, &now)),
                        )
                        .child(div().text_color(t.colors.text_muted).child(format_pattern(
                            &l.formats.long_date,
                            &l.names,
                            &now,
                        )))
                        .child(muted(
                            format!(
                                "{} · {}",
                                l.zone.name,
                                format_offset(l.zone.utc_offset_minutes)
                            )
                            .into(),
                        )),
                );
            }
            _ => {
                clock = clock.child(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Reading the clock…"),
                );
            }
        }
        sections.push(
            div()
                .child(section_header("Now", cx))
                .child(
                    clock.footer(
                        LinkRow::new("open-datetime", "Set the date and time in Windows")
                            .on_click(|_, _, cx| open_settings(WINDOWS_DATETIME_PAGE, cx)),
                    ),
                )
                .into_any_element(),
        );

        // --- Zone ---
        let mut zone_card = Card::new().id("card-zone");
        if let Some(l) = &self.loaded {
            zone_card = zone_card.child(
                SettingRow::new("Time zone")
                    .description(zone_text_current(&l.zone))
                    .icon(icons::GLOBE),
            );
            let dst_row = SettingRow::new("Adjust for daylight saving time automatically").indent();
            zone_card = zone_card.child(if l.zone.has_dst {
                let this = this.clone();
                dst_row.control(
                    Toggle::new(
                        "zone-dst",
                        l.zone.auto_dst,
                        "Adjust for daylight saving time",
                    )
                    .on_change(move |on, _, cx| {
                        this.update(cx, |p, cx| p.set_dst(on, cx)).ok();
                    }),
                )
            } else {
                dst_row.description("This time zone does not use daylight saving time")
            });
        }
        let current_key = self.loaded.as_ref().map(|l| l.zone.key.clone());
        let list_body = match (&self.zones_load, self.filtered.is_empty()) {
            (Load::Failed(e), _) => scaffold::pick_note(
                format!("The time zone list could not be read: {e}"),
                t.colors.warning,
                cx,
            )
            .into_any_element(),
            (Load::Loading, _) => {
                scaffold::pick_note("Reading time zones…", t.colors.text_muted, cx)
                    .into_any_element()
            }
            (_, true) => {
                scaffold::pick_note("No time zone matches that search.", t.colors.text_muted, cx)
                    .into_any_element()
            }
            _ => virtual_list(
                "zone-list",
                &self.list,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let current = current_key.clone();
                    let count = this.filtered.len();
                    range
                        .filter_map(|i| {
                            let z = this.filtered.get(i)?.clone();
                            let selected = current.as_ref() == Some(&z.key);
                            let key = z.key.clone();
                            Some(
                                list_row(("zone-row", i), selected, cx)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_zone(key.clone(), cx);
                                    }))
                                    .child(zone_text(&z))
                                    .when(i + 1 < count, |el| el.child(list_row_rule(cx)))
                                    .into_any_element(),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(t.spacing.xs)
            .py(t.spacing.xs)
            .into_any_element(),
        };
        sections.push(
            div()
                .child(section_header("Time zone", cx))
                .child(zone_card)
                .child(div().pt(t.spacing.s).child(scaffold::pick_card(
                    &self.search,
                    &self.list,
                    list_body,
                    7.,
                    cx,
                )))
                .into_any_element(),
        );

        // --- Sync ---
        let mut sync = Card::new().id("card-sync");
        match &self.loaded {
            None => {
                sync = sync.child(SettingRow::new("Automatic time").description("Reading…"));
            }
            Some(l) => {
                let s = &l.sync;
                let busy = self.busy;
                let state_toggle = |id: &'static str,
                                    label: &'static str,
                                    value: Option<bool>,
                                    which: &'static str| {
                    let this = this.clone();
                    match value {
                        Some(v) => div()
                            .flex()
                            .items_center()
                            .gap(t.spacing.m)
                            .when(!admin, |el| {
                                el.child(muted(status.label_or_default().into()))
                            })
                            .when(busy == Some(which), |el| {
                                el.child(muted("Applying\u{2026}".into()))
                            })
                            .child(
                                Toggle::new(id, v, label)
                                    .disabled(!admin || busy.is_some())
                                    .on_change(move |on, _, cx| {
                                        this.update(cx, |p, cx| p.set_auto(which, on, cx)).ok();
                                    }),
                            )
                            .into_any_element(),
                        None => muted("Unknown".into()).into_any_element(),
                    }
                };
                sync = sync
                    .child(
                        SettingRow::new("Set time automatically")
                            .description(match &s.server {
                                Some(h) => format!("Time server: {h}"),
                                None => "No time server is configured".to_string(),
                            })
                            .control(state_toggle(
                                "sync-auto-time",
                                "Set time automatically",
                                s.auto_time,
                                "auto_time",
                            )),
                    )
                    .child(
                        SettingRow::new("Set time zone automatically")
                            .description("Uses your location")
                            .control(state_toggle(
                                "sync-auto-zone",
                                "Set time zone automatically",
                                s.auto_zone,
                                "auto_zone",
                            )),
                    )
                    .child(
                        SettingRow::new("Windows Time service")
                            .description(service_text(s.service))
                            .control({
                                let this = this.clone();
                                Button::new(
                                    "sync-now",
                                    if busy == Some("sync") {
                                        "Syncing\u{2026}"
                                    } else {
                                        "Sync now"
                                    },
                                )
                                .subtle()
                                .disabled(!admin || busy.is_some())
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |p, cx| p.sync_now(cx)).ok();
                                })
                            }),
                    );
            }
        }
        let mut automatic = div().child(section_header("Automatic time", cx));
        if let Some(n) = &self.note {
            automatic = automatic.child(if self.note_warn {
                op_ui::controls::Banner::warning(n.clone())
            } else {
                op_ui::controls::Banner::info(n.clone())
            });
        }
        sections.push(
            automatic
                .child(sync)
                .child(div().pt(t.spacing.s).child(muted(SharedString::from(
                    match (admin, status.note) {
                        (true, None) => {
                            "Changes to these settings are recorded and can be undone.".to_string()
                        }
                        (true, Some(also)) => format!(
                            "Changes to these settings are recorded and can be undone. {also}"
                        ),
                        (false, Some(why)) => why.to_string(),
                        (false, None) => "Changing these needs administrator rights.".to_string(),
                    },
                ))))
                .into_any_element(),
        );

        scaffold::body("datetime-page", &self.scroll, sections, cx)
    }
}

fn zone_text_current(z: &CurrentZone) -> String {
    format!(
        "{} · {}{}",
        z.name,
        format_offset(z.utc_offset_minutes),
        if z.dst_active {
            " (daylight saving)"
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::personal::{fakes, user_op};
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<DatetimePage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| DatetimePage::new(None, w, cx));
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

    fn key(s: &str) -> ZoneKey {
        ZoneKey::new(s).unwrap()
    }

    #[test]
    fn zone_ops_use_the_machine_scope_and_round_trip() {
        let a = ZoneSelection {
            key: key("UTC"),
            auto_dst: true,
        };
        let b = ZoneSelection {
            key: key("Tokyo Standard Time"),
            auto_dst: false,
        };
        let op = zone_op(&a, &b);
        assert_eq!(op.scope, Scope::Machine);
        assert_eq!(
            text_of(&op.before).and_then(ZoneSelection::from_text),
            Some(a)
        );
        assert_eq!(
            text_of(&op.after).and_then(ZoneSelection::from_text),
            Some(b)
        );
    }

    #[test]
    fn page_loads_clock_zone_and_list() {
        let (mut cx, _) = setup("datetime-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.zones_load, Load::Ready);
            let l = p.loaded.as_ref().unwrap();
            assert_eq!(l.zone.key.as_str(), "Pacific Standard Time");
            assert_eq!(p.filtered.len(), p.zones.len());
            assert!(p.now_local().is_some());
        });
    }

    #[test]
    fn searching_filters_the_zone_list() {
        let (mut cx, _) = setup("datetime-search", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.refilter("tokyo", cx)));
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.filtered.len(), 1);
            assert_eq!(p.filtered[0].key.as_str(), "Tokyo Standard Time");
        });
        cx.update(|_, cx| page.update(cx, |p, cx| p.refilter("zzz", cx)));
        cx.update(|_, cx| assert!(page.read(cx).filtered.is_empty()));
    }

    #[test]
    fn picking_a_zone_is_one_step_with_undo() {
        let (mut cx, _) = setup("datetime-pick", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.pick_zone(key("Tokyo Standard Time"), cx)));
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(f.clock.selection().key, key("Tokyo Standard Time"));
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| {
            let l = page
                .read(cx)
                .loaded
                .as_ref()
                .unwrap()
                .zone
                .utc_offset_minutes;
            assert_eq!(l, 540);
        });

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.clock.selection().key, key("Pacific Standard Time"));
        cx.update(|_, cx| {
            let z = &page.read(cx).loaded.as_ref().unwrap().zone;
            assert_eq!(z.key.as_str(), "Pacific Standard Time");
        });
    }

    #[test]
    fn the_dst_switch_keeps_the_zone_and_undoes() {
        let (mut cx, _) = setup("datetime-dst", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_dst(false, cx)));
        cx.run_until_parked();
        let f = fakes();
        assert!(!f.clock.selection().auto_dst);
        assert_eq!(f.clock.selection().key, key("Pacific Standard Time"));
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(f.clock.selection().auto_dst);
    }

    #[test]
    fn picking_the_current_zone_does_nothing() {
        let (mut cx, _) = setup("datetime-same", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.pick_zone(key("Pacific Standard Time"), cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn machine_wide_switches_are_refused_without_the_helper() {
        let (mut cx, _) = setup("datetime-admin", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_auto("auto_time", false, cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        assert_eq!(fakes().clock.sync().auto_time, Some(true));
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        assert!(fakes().clock.requests().is_empty());
    }

    #[test]
    fn with_the_helper_connected_the_switches_apply_and_undo() {
        let (mut cx, _) = setup("datetime-helper", None, None);
        let f = fakes();
        f.set_admin(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_auto("auto_time", false, cx)));
        cx.run_until_parked();
        assert_eq!(f.clock.sync().auto_time, Some(false));
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.clock.sync().auto_time, Some(true));
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        assert!(
            f.clock
                .requests()
                .contains(&op_win::personal::PersonalAdminRequest::SyncNow)
        );
    }

    #[test]
    fn the_applier_conflicts_and_rejects() {
        let b = current_backend();
        let mut ap = DatetimeApplier {
            read: b.clock_read.clone(),
            write: b.clock_write.clone(),
        };
        let a = ZoneSelection {
            key: key("UTC"),
            auto_dst: true,
        };
        let c = ZoneSelection {
            key: key("Tokyo Standard Time"),
            auto_dst: false,
        };
        // The fixture is in Pacific time, so an op expecting UTC conflicts.
        assert!(matches!(
            ap.apply(&zone_op(&a, &c)),
            Err(ApplyError::Conflict(_))
        ));
        let bad = user_op(
            DATETIME_AREA,
            "zone",
            Value::Text("x".into()),
            Value::Text("y".into()),
        );
        assert!(matches!(ap.apply(&bad), Err(ApplyError::Invalid(_))));
        let other = user_op(DATETIME_AREA, "nope", Value::Absent, Value::Absent);
        assert!(matches!(ap.apply(&other), Err(ApplyError::Invalid(_))));
        // An unknown zone in a saved op is refused by the write, not applied.
        let ghost = ZoneSelection {
            key: key("Nowhere Standard Time"),
            auto_dst: true,
        };
        let now = fakes().clock.selection();
        assert!(ap.apply(&zone_op(&now, &ghost)).is_err());
        assert_eq!(fakes().clock.selection(), now);
    }

    // ---- the helper's replies (scripted helper) --------------------------

    use crate::helper::channels::HelperPersonal;
    use crate::helper::testing::{Scripted, os};
    use crate::state::shown_toasts;
    use op_proto::{HelperError, Request, os_code};
    use op_win::personal::{
        ClockRead, FakeClock, PersonalAdminChannel, PersonalAdminRequest as Ask,
    };

    /// Reads from the fake; every helper write goes to the helper as the
    /// real clock code sends it (with what it read as the expected value).
    struct ViaHelper {
        fake: FakeClock,
        admin: HelperPersonal,
    }

    impl ViaHelper {
        fn submit(&self, req: Ask) -> Result<(), WriteError> {
            self.admin
                .submit(&req)
                .map_err(|e| WriteError::from_admin(&req, e))
        }
    }

    impl ClockWrite for ViaHelper {
        fn set_zone(&self, key: &ZoneKey, auto_dst: bool) -> Result<ZoneSelection, WriteError> {
            ClockWrite::set_zone(&self.fake, key, auto_dst)
        }
        fn set_auto_time(&self, enabled: bool) -> Result<bool, WriteError> {
            let before = self.fake.sync_state().unwrap().auto_time.unwrap_or(false);
            self.submit(Ask::SetAutoTime {
                enabled,
                expected_current: before,
            })?;
            Ok(before)
        }
        fn set_auto_zone(&self, enabled: bool) -> Result<bool, WriteError> {
            let before = self.fake.sync_state().unwrap().auto_zone.unwrap_or(false);
            self.submit(Ask::SetAutoTimeZone {
                enabled,
                expected_current: before,
            })?;
            Ok(before)
        }
        fn set_system_time(&self, unix_seconds: i64) -> Result<(), WriteError> {
            self.submit(Ask::SetSystemTime { unix_seconds })
        }
        fn sync_now(&self) -> Result<(), WriteError> {
            self.submit(Ask::SyncNow)
        }
    }

    fn with_answer(
        answer: impl Fn(&FakeClock, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, TestAppContext) {
        let (mut cx, _) = setup("datetime-replies", None, None);
        let f = fakes();
        f.set_admin(true);
        let shared = f.clock.clone();
        let h = Scripted::new(move |r| answer(&shared, r));
        *f.clock_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.clock.clone(),
            admin: HelperPersonal(h.session()),
        }));
        h.serve_history(&mut cx);
        (h, cx)
    }

    fn last_toast(cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    fn journal_count(cx: &mut VisualTestContext) -> u64 {
        cx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).journal_count)
    }

    fn auto_time(page: &Entity<DatetimePage>, cx: &mut VisualTestContext) -> Option<bool> {
        cx.update(|_, cx| page.read(cx).loaded.as_ref().unwrap().sync.auto_time)
    }

    fn turn_off(page: &Entity<DatetimePage>, cx: &mut VisualTestContext) {
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_auto("auto_time", false, cx)));
    }

    #[test]
    fn a_sync_windows_has_not_confirmed_says_so_and_a_confirmed_one_succeeds() {
        let (h, mut cx) = with_answer(|_, r| match r {
            Request::SyncTimeNow => Ok(op_proto::Reply::Requested),
            other => panic!("unexpected {other:?}"),
        });
        let (page, cx) = open(&mut cx);
        let before = journal_count(cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        assert_eq!(h.requests(), [Request::SyncTimeNow]);
        assert_eq!(last_toast(cx), SYNC_REQUESTED);
        page.read_with(cx, |p, _| {
            assert_eq!(p.busy, None, "no failure state");
            assert!(p.note.is_none());
        });
        assert_eq!(journal_count(cx), before, "nothing to undo");

        h.answer(|_| Ok(op_proto::Reply::Done));
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        assert_eq!(last_toast(cx), SYNC_DONE);
    }

    #[test]
    fn unconfirmed_automatic_time_is_neither_success_nor_failure() {
        let (h, mut cx) = with_answer(|fake, _| {
            // It did land; Windows just did not confirm in time.
            ClockWrite::set_auto_time(fake, false).unwrap();
            Err(os(os_code::UNCONFIRMED))
        });
        let (page, cx) = open(&mut cx);
        assert_eq!(auto_time(&page, cx), Some(true));
        let before = journal_count(cx);
        turn_off(&page, cx);
        page.read_with(cx, |p, _| assert_eq!(p.busy, Some("auto_time"), "waiting"));
        // A second change while Windows confirms is ignored.
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        assert_eq!(h.requests().len(), 1, "{:?}", h.requests());
        let t = last_toast(cx);
        assert!(
            t.contains("could not be confirmed") && !t.contains("Could not"),
            "{t}"
        );
        assert_eq!(
            crate::helper::testing::recorded(cx),
            vec![crate::helper::testing::Recorded {
                description:
                    "Automatic time turned off (sent to Windows, not confirmed when it was made)"
                        .into(),
                undoable: true,
                ids: vec![crate::helper::testing::RECORD],
            }],
            "in History, marked as not confirmed"
        );
        assert!(journal_count(cx) > before, "History refreshed");
        assert_eq!(auto_time(&page, cx), Some(false), "re-read: it is off");
        page.read_with(cx, |p, _| {
            assert!(p.busy.is_none());
            assert!(
                p.note
                    .as_deref()
                    .unwrap()
                    .contains("could not be confirmed")
            );
        });
    }

    #[test]
    fn a_failed_rollback_says_so_and_shows_what_is_left() {
        let (_h, mut cx) = with_answer(|_, _| Err(os(os_code::ROLLBACK_FAILED)));
        let (page, cx) = open(&mut cx);
        turn_off(&page, cx);
        cx.run_until_parked();
        assert!(last_toast(cx).contains("could not be put back"));
        page.read_with(cx, |p, _| {
            assert!(p.note.as_deref().unwrap().contains("could not be put back"));
            assert!(p.note_warn, "shown as a warning");
        });
        assert_eq!(auto_time(&page, cx), Some(true), "what Windows reads");
    }

    #[test]
    fn restart_needed_is_not_a_failure() {
        let (_h, mut cx) = with_answer(|_, _| Err(os(os_code::RESTART_REQUIRED)));
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.sync_now(cx)));
        cx.run_until_parked();
        let t = last_toast(cx);
        assert!(
            t.contains("takes effect after a restart") && !t.contains("Could not"),
            "{t}"
        );
    }

    #[test]
    fn a_refusal_shows_the_helpers_reason_as_it_is() {
        let (h, mut cx) = with_answer(|_, _| {
            Err(HelperError::policy(
                "automatic time changed since it was read",
            ))
        });
        let (page, cx) = open(&mut cx);
        turn_off(&page, cx);
        cx.run_until_parked();
        assert_eq!(last_toast(cx), "Automatic time changed since it was read.");
        page.read_with(cx, |p, _| assert!(p.note.is_none() && p.busy.is_none()));
        assert_eq!(journal_len(cx), 0);
        assert!(matches!(
            h.requests()[0],
            Request::SetAutoTime {
                enabled: false,
                expected_current: true
            }
        ));
    }

    #[test]
    fn an_error_code_that_changed_nothing_records_nothing() {
        let (_h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::aborted(5)));
        let (page, cx) = open(&mut cx);
        turn_off(&page, cx);
        cx.run_until_parked();
        let t = last_toast(cx);
        assert!(
            t.contains("error 5") && t.contains("nothing was changed"),
            "{t}"
        );
        assert_eq!(auto_time(&page, cx), Some(true));
        assert!(crate::helper::testing::recorded(cx).is_empty());
    }

    #[test]
    fn an_error_with_no_record_records_nothing() {
        let (_h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::not_recorded(5)));
        let (page, cx) = open(&mut cx);
        turn_off(&page, cx);
        cx.run_until_parked();
        let t = last_toast(cx);
        assert!(
            t.contains("error 5") && t.contains("nothing was changed"),
            "{t}"
        );
        assert_eq!(auto_time(&page, cx), Some(true));
        assert!(crate::helper::testing::recorded(cx).is_empty());
    }

    #[test]
    fn an_error_code_after_which_it_moved_is_kept_in_history() {
        let (_h, mut cx) = with_answer(|fake, _| {
            ClockWrite::set_auto_time(fake, false).unwrap();
            Err(os(5))
        });
        let (page, cx) = open(&mut cx);
        turn_off(&page, cx);
        cx.run_until_parked();
        assert!(last_toast(cx).contains("made in part"));
        assert_eq!(auto_time(&page, cx), Some(false));
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!((r[0].ids == [crate::helper::testing::RECORD]) && r[0].undoable);
    }

    /// Turns automatic time off and leaves the page before the helper
    /// answers.
    fn turn_off_then_leave(
        answer: impl Fn(&FakeClock, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, TestAppContext) {
        let (h, mut cx) = with_answer(answer);
        {
            let (page, vcx) = open(&mut cx);
            turn_off(&page, vcx);
            crate::helper::testing::leave(page, vcx);
        }
        cx.run_until_parked();
        (h, cx)
    }

    #[test]
    fn a_confirmed_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{recorded, undo_newest, undone};
        let (h, mut cx) = turn_off_then_leave(|fake, r| match r {
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            _ => {
                ClockWrite::set_auto_time(fake, false).unwrap();
                Ok(op_proto::Reply::Applied {
                    journal_id: 7,
                    before: op_proto::Snapshot::Enabled(true),
                    after: op_proto::Snapshot::Enabled(false),
                })
            }
        });
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [7], "{r:?}");
        undo_newest(&mut cx);
        assert!(
            h.requests()
                .contains(&Request::UndoMachineChange { journal_id: 7 })
        );
        assert!(!recorded(&mut cx)[0].undoable, "undone");
    }

    #[test]
    fn an_unknown_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{RECORD, recorded};
        let (_h, mut cx) = turn_off_then_leave(|_, _| Err(os(os_code::UNCONFIRMED)));
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [RECORD], "{r:?}");
    }

    #[test]
    fn a_refusal_after_the_page_was_left_records_nothing() {
        use crate::helper::testing::{aborted, newest_toast, not_recorded, recorded};
        for e in [aborted(5), not_recorded(5)] {
            let (_h, mut cx) = turn_off_then_leave(move |_, _| Err(e.clone()));
            assert!(recorded(&mut cx).is_empty());
            assert!(newest_toast(&mut cx).contains("nothing was changed"));
        }
    }

    #[test]
    fn a_daylight_saving_change_is_not_called_a_zone_change() {
        let shown = ZoneSelection {
            key: ZoneKey::new("Invented Standard Time").unwrap(),
            auto_dst: true,
        };
        let dst_only = ZoneSelection {
            auto_dst: false,
            ..shown.clone()
        };
        assert_eq!(
            change_title(&shown, &dst_only, "Invented Time"),
            "Automatic daylight saving turned off"
        );
        let other = ZoneSelection {
            key: ZoneKey::new("Other Invented Time").unwrap(),
            auto_dst: true,
        };
        assert_eq!(
            change_title(&shown, &other, "Other Invented Time"),
            "Time zone set to Other Invented Time"
        );
    }
}
