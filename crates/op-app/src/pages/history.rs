//! Undo history: every change OxidePanel made, newest first, grouped by day,
//! with Undo and Redo where they are allowed.
//!
//! The rows come from the per-user journal (`state::Services::journal`),
//! read on the background executor and flattened into day headings and
//! entries for a virtualised list. Machine-wide changes appear here too:
//! they are recorded in this journal with the elevated helper's journal ids,
//! and their Undo goes through the helper (`state::undo_change`).
//!
//! Rows are keyed by `(journal uid, change id)`, so a second journal (the
//! helper's, read-only) can be merged later without id clashes.

use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, Services, redo_change, undo_change};
use gpui::{
    AnyElement, AnyView, App, Context, IntoElement, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use op_core::{Category, ChangeId, PageId, Reversibility, Scope, SettingEntry, SettingTarget};
use op_journal::{EntryStatus, Failure, JournalEntry, Operation, Query, TransitionKind};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Banner, Button, Card, ListState, virtual_list};
use op_ui::icons;
use std::collections::HashMap;

pub const ID: PageId = PageId::new("app.history");
const CAT: Category = Category::AppSettings;

/// How many entries the page reads at most (the journal's retention keeps
/// far fewer).
const MAX_ENTRIES: usize = 10_000;

pub static PAGES: &[PageInfo] = &[PageInfo {
    id: ID,
    title: "Undo history",
    description: "Every change OxidePanel made, with undo and redo",
    category: CAT,
    icon: icons::UNDO,
    entries: ENTRIES,
    build,
}];

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "app.history.changes",
        "Recent changes",
        "What OxidePanel changed on this PC, newest first",
        &["undo", "redo", "journal", "log", "changes", "revert"],
        CAT,
        SettingTarget::page(ID),
    ),
    SettingEntry::new(
        "app.history.machine",
        "Changes for the whole PC",
        "Machine-wide changes made through the administrator helper",
        &["admin", "administrator", "elevated", "machine", "undo"],
        CAT,
        SettingTarget::page(ID),
    ),
];

fn build(_args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| HistoryPage::new(window, cx)).into()
}

// ---------------------------------------------------------------- model

/// One row of the list: a day heading or an entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Day(String),
    Entry(EntryRow),
}

/// What the page shows for one journal entry.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryRow {
    /// `(journal uid, change id)`.
    pub key: (u64, ChangeId),
    pub description: String,
    /// "14:05 · Network · Whole PC · Applied".
    pub detail: String,
    /// Why Undo or Redo is not offered, or what the last attempt found.
    pub note: Option<String>,
    pub can_undo: bool,
    pub can_redo: bool,
    /// The helper answered that the change has not taken effect: it may
    /// never, so the entry can be taken off the changes to undo.
    pub can_dismiss: bool,
}

/// A local date and time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    /// 0 = Monday.
    pub weekday: u32,
}

/// Days since 1970-01-01 to a civil date (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A civil date to days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix milliseconds in UTC.
pub fn utc_time(ms: u64) -> LocalTime {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    LocalTime {
        year,
        month,
        day,
        hour: (rem / 3600) as u32,
        minute: ((rem % 3600) / 60) as u32,
        weekday: (days + 3).rem_euclid(7) as u32,
    }
}

/// Unix milliseconds in this PC's time zone (with the daylight-saving rule
/// in force on that date). Falls back to UTC.
#[cfg(windows)]
pub fn local_time(ms: u64) -> LocalTime {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let u = utc_time(ms);
    let Ok(year) = u16::try_from(u.year) else {
        return u;
    };
    let utc = SYSTEMTIME {
        wYear: year,
        wMonth: u.month as u16,
        wDayOfWeek: 0,
        wDay: u.day as u16,
        wHour: u.hour as u16,
        wMinute: u.minute as u16,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut local = SYSTEMTIME::default();
    // SAFETY: both pointers are to valid SYSTEMTIMEs; no time zone given
    // means the current one.
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut local) }.is_err() {
        return u;
    }
    let days = days_from_civil(
        i64::from(local.wYear),
        u32::from(local.wMonth),
        u32::from(local.wDay),
    );
    LocalTime {
        year: i64::from(local.wYear),
        month: u32::from(local.wMonth),
        day: u32::from(local.wDay),
        hour: u32::from(local.wHour),
        minute: u32::from(local.wMinute),
        weekday: (days + 3).rem_euclid(7) as u32,
    }
}

#[cfg(not(windows))]
pub fn local_time(ms: u64) -> LocalTime {
    utc_time(ms)
}

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// "Today", "Yesterday", or "Monday 14 December 2026".
pub fn day_label(t: LocalTime, today: LocalTime) -> String {
    let d = days_from_civil(t.year, t.month, t.day);
    let n = days_from_civil(today.year, today.month, today.day);
    match n - d {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => format!(
            "{} {} {} {}",
            WEEKDAYS[t.weekday as usize % 7],
            t.day,
            MONTHS[(t.month as usize + 11) % 12],
            t.year
        ),
    }
}

/// A readable name for a journal area.
pub fn area_label(area: &str) -> &str {
    let top = area.split('.').next().unwrap_or(area);
    match (top, area) {
        (_, "app.settings") => "Appearance",
        ("net", _) => "Network",
        (_, "apps.startup") => "Startup apps",
        (_, "apps.services") => "Services",
        ("apps", _) => "Apps",
        ("power", _) => "Power",
        ("system" | "env", _) => "System",
        ("personal", _) => "Personalisation",
        ("devices", _) => "Devices",
        _ => area,
    }
}

fn entry_area(e: &JournalEntry) -> Option<&str> {
    e.area
        .as_deref()
        .or_else(|| e.ops.first().map(|o| o.area.as_str()))
}

fn status_label(e: &JournalEntry) -> &'static str {
    if let Some(op) = e.in_flight {
        return match op {
            Operation::Undo => "Undo interrupted",
            Operation::Redo => "Redo interrupted",
        };
    }
    match e.status {
        EntryStatus::Pending => "In progress",
        EntryStatus::Applied => "Applied",
        EntryStatus::Aborted => "Not applied",
        EntryStatus::Undone { .. } => "Undone",
        EntryStatus::Unknown => "Outcome unknown",
    }
}

/// The sentence a failed undo or redo left, as the applier said it: the
/// journal stores `ApplyError::to_string()`, which puts "could not apply
/// change: " or "invalid change: " in front of it.
fn said(message: &str) -> &str {
    use op_core::ApplyError::{Failed, Invalid};
    [Failed(String::new()), Invalid(String::new())]
        .iter()
        .find_map(|p| message.strip_prefix(p.to_string().as_str()))
        .unwrap_or(message)
}

/// The last failed undo's sentence, if that was the last thing that
/// happened to the entry.
fn last_undo_failure(e: &JournalEntry) -> Option<&str> {
    match e.history.last().map(|t| &t.kind) {
        Some(TransitionKind::UndoFailed {
            failure: Failure::Apply { message, .. },
        }) => Some(said(message)),
        _ => None,
    }
}

/// What the latest failed undo or redo found, if that was the last thing
/// that happened to the entry.
fn last_failure(e: &JournalEntry) -> Option<String> {
    let last = e.history.last()?;
    let (verb, failure) = match &last.kind {
        TransitionKind::UndoFailed { failure } => ("undo", failure),
        TransitionKind::RedoFailed { failure } => ("redo", failure),
        _ => return None,
    };
    Some(match failure {
        // A conflict is typed: the journal keeps it as a state change.
        Failure::StateChanged { .. } => {
            format!("Changed since: the last {verb} found a newer value and wrote nothing over it.")
        }
        Failure::Apply { message, .. } => {
            let message = said(message);
            if message.starts_with(crate::helper::NOT_UNDONE_YET)
                || message.starts_with(crate::helper::NOT_REDONE_YET)
            {
                // The helper will not run it yet: nothing was sent, and it
                // is not a failure; its own words say why.
                message.to_string()
            } else if crate::helper::SENT_NOT_SETTLED
                .iter()
                .any(|s| message.starts_with(s))
            {
                // Sent, but its outcome is not known yet, or it waits for a
                // restart.
                format!("The last {verb} was sent: {message}")
            } else {
                format!("The last {verb} failed: {message}")
            }
        }
    })
}

/// The note on an entry whose last undo the helper answered "not taken
/// effect": calm, and says it may never.
pub const NOT_TAKEN_EFFECT: &str = "Not taken effect: Windows has not applied this change. It \
    may still (for example after a restart), or it may never. Undo works once it shows; \
    Dismiss takes it off the changes to undo.";

/// The note on an entry of several parts whose newest part the helper
/// answered "not taken effect": the parts before it are in effect, so it is
/// not offered for dismissal.
pub const PART_NOT_TAKEN_EFFECT: &str = "Not taken effect: one part of this change has not \
    shown in Windows yet, so it was not undone. Undo can be tried again once it shows; or change \
    the setting again on its page.";

/// The note for a one-part change whose earlier undo has not taken effect:
/// the helper will not send it again, and it may never land.
pub const UNDO_NOT_TAKEN_EFFECT: &str = "Not undone yet: an earlier undo of this change has not \
    taken effect in Windows, and the setting still reads as changed. The undo may still take \
    effect (for example after a restart), or it may never; it is not sent again. Change the \
    setting on its page, or Dismiss takes this off the changes to undo.";

/// The note for a change whose undo found the helper's own record of it
/// gone: it cannot be undone here, and the change may still be in effect.
pub const RECORD_GONE_NOTE: &str = "Nothing to undo while it is missing: the administrator \
    helper's record of this change is gone, so it cannot be undone here, and the setting may \
    still be as changed; check it on its page. Dismiss takes it off the changes to undo.";

/// True when the last undo of this change was refused because an earlier
/// undo of it has not taken effect (the helper does not send it again).
fn undo_not_taken_effect(e: &JournalEntry) -> bool {
    last_undo_failure(e).is_some_and(|m| {
        m.starts_with(crate::helper::NOT_UNDONE_YET) && m.contains(crate::helper::UNDO_NOT_YET)
    })
}

/// What the last failed undo added about parts left as they are (an
/// earlier undo had landed, or a part could not be put back), for a note
/// that replaces the helper's sentence.
fn parts_left(e: &JournalEntry) -> String {
    let Some(m) = last_undo_failure(e) else {
        return String::new();
    };
    [
        crate::helper::EARLIER_UNDO_STAYS,
        crate::helper::UNDONE_NOT_PUT_BACK,
    ]
    .iter()
    .filter(|s| m.contains(**s))
    .map(|s| format!(" {s}"))
    .collect()
}

/// True when the entry's last undo was answered "not taken effect yet" by
/// the helper (the change itself, not an earlier undo of it).
fn not_taken_effect(e: &JournalEntry) -> bool {
    last_undo_failure(e).is_some_and(|m| {
        m.starts_with(crate::helper::NOT_UNDONE_YET) && m.contains(op_proto::refusal::NOT_YET)
    })
}

/// The helper's answer when the entry's last undo found what it changed
/// (or the helper's record of it) gone, for every part: History's undo
/// asks every part, and keeps that sentence as it is only when no part was
/// in effect (each was gone or never took effect). (A record that never
/// took effect is not asked about here: undo counts it as nothing to put
/// back and goes on.)
fn target_gone(e: &JournalEntry) -> Option<&str> {
    last_undo_failure(e).filter(|m| m.ends_with(crate::helper::NO_LONGER_EXISTS))
}

/// True when the entry keeps exactly one helper record: the one the last
/// undo asked about. Only such an entry may be dismissed; one with more
/// keeps parts that undo did not reach, which may be in effect.
fn one_record(e: &JournalEntry) -> bool {
    crate::helper::decode_ids(e.ext.as_deref()).is_some_and(|ids| ids.len() == 1)
}

/// Builds the rows from entries (newest first). `now` decides "Today".
/// Marks the entries whose saved values cannot be read (`reasons`, from
/// `Journal::values_unavailable`): neither Undo nor Redo is offered, and the
/// note says why. The reason never contains a value.
pub fn mark_unavailable(rows: &mut [Row], reasons: &HashMap<ChangeId, String>) {
    if reasons.is_empty() {
        return;
    }
    for row in rows {
        if let Row::Entry(e) = row
            && let Some(reason) = reasons.get(&e.key.1)
        {
            e.can_undo = false;
            e.can_redo = false;
            e.note = Some(format!("This change cannot be undone here: {reason}."));
        }
    }
}

/// An entry whose keys a newer applied entry also changed is marked: undoing
/// (or redoing) it would overwrite that newer value, so it is not offered.
pub fn build_rows(
    uid: u64,
    entries: &[JournalEntry],
    now_ms: u64,
    to_local: fn(u64) -> LocalTime,
) -> Vec<Row> {
    let today = to_local(now_ms);
    // Entries taken off the changes to undo (SHIM, see
    // `crate::helper::dismiss_change`); the markers themselves are not shown.
    let dismissed: std::collections::HashSet<ChangeId> = entries
        .iter()
        .filter_map(|e| crate::helper::dismissed_target(e.ext.as_deref()))
        .collect();
    // (area, key) -> touched by a newer entry that is in effect.
    let mut newer: HashMap<(&str, &str), ()> = HashMap::new();
    let mut rows = Vec::with_capacity(entries.len() + 8);
    let mut last_day: Option<String> = None;
    for e in entries {
        if crate::helper::dismissed_target(e.ext.as_deref()).is_some() {
            continue;
        }
        let is_dismissed = dismissed.contains(&e.id);
        let t = to_local(e.timestamp.0);
        let day = day_label(t, today);
        if last_day.as_deref() != Some(day.as_str()) {
            rows.push(Row::Day(day.clone()));
            last_day = Some(day);
        }
        let superseded = e
            .ops
            .iter()
            .any(|o| newer.contains_key(&(o.area.as_str(), o.key.as_str())));
        let reversible = e.reversibility == Reversibility::Reversible;
        let scope = match e.scope {
            Scope::User => "This user",
            Scope::Machine => "Whole PC",
        };
        let area = entry_area(e).map(area_label).unwrap_or("OxidePanel");
        let state = if is_dismissed {
            "Not confirmed, dismissed"
        } else if reversible {
            status_label(e)
        } else {
            match e.status {
                EntryStatus::Applied => "Done, cannot be undone",
                _ => status_label(e),
            }
        };
        let detail = format!("{:02}:{:02} · {area} · {scope} · {state}", t.hour, t.minute);
        let mut can_undo = e.can_undo() && !is_dismissed;
        let mut can_redo = e.can_redo() && !is_dismissed;
        let mut can_dismiss = false;
        let note = if is_dismissed {
            None
        } else if !reversible {
            Some("This kind of change cannot be undone.".to_string())
        } else if superseded && (can_undo || can_redo) {
            can_undo = false;
            can_redo = false;
            Some(
                "Changed since by a newer change: undoing this would overwrite it. \
                 Undo the newer change first."
                    .to_string(),
            )
        } else if !e.is_settled() {
            Some(
                "OxidePanel stopped before it knew how this ended. Check the setting; \
                 retrying is safe."
                    .to_string(),
            )
        } else if can_undo && not_taken_effect(e) {
            if one_record(e) {
                can_dismiss = true;
                Some(NOT_TAKEN_EFFECT.to_string())
            } else {
                Some(format!("{PART_NOT_TAKEN_EFFECT}{}", parts_left(e)))
            }
        } else if can_undo && one_record(e) && undo_not_taken_effect(e) {
            can_dismiss = true;
            Some(UNDO_NOT_TAKEN_EFFECT.to_string())
        } else if let Some(why) = target_gone(e).filter(|_| can_undo) {
            can_dismiss = true;
            Some(if why.starts_with(crate::helper::RECORD_GONE) {
                RECORD_GONE_NOTE.to_string()
            } else {
                format!(
                    "Nothing to undo while it is missing: {why} Dismiss takes it off the \
                     changes to undo."
                )
            })
        } else {
            last_failure(e)
        };
        rows.push(Row::Entry(EntryRow {
            key: (uid, e.id),
            description: e.description.clone(),
            detail,
            note,
            can_undo,
            can_redo,
            can_dismiss,
        }));
        // A dismissed entry is taken off the changes to undo: it does not
        // stand in the way of an older one.
        if !is_dismissed
            && (matches!(e.status, EntryStatus::Applied | EntryStatus::Unknown)
                || e.in_flight.is_some())
        {
            for o in &e.ops {
                newer.insert((o.area.as_str(), o.key.as_str()), ());
            }
        }
    }
    rows
}

// ---------------------------------------------------------------- view

enum Load {
    Loading,
    Ready,
    Failed(String),
}

pub struct HistoryPage {
    load: Load,
    rows: Vec<Row>,
    entries: usize,
    /// Files the history could not erase or tidy (names only, no values),
    /// from `Journal::maintenance_problem`, read with the rows.
    notice: Option<String>,
    list: ListState,
    seen: u64,
    generation: u64,
    _subs: Vec<Subscription>,
}

impl HistoryPage {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen = state.read(cx).journal_count;
        let subs = vec![cx.observe(&state, |this: &mut Self, state, cx| {
            let n = state.read(cx).journal_count;
            if n != this.seen {
                this.seen = n;
                this.reload(cx);
            }
        })];
        let mut page = HistoryPage {
            load: Load::Loading,
            rows: Vec::new(),
            entries: 0,
            notice: None,
            list: ListState::new(),
            seen,
            generation: 0,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    /// Reads the journal on the background executor.
    fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let journal = cx.global::<Services>().journal.clone();
        let task = cx.background_executor().spawn(async move {
            let j = journal.lock().map_err(|e| e.to_string())?;
            let uid = j.uid().map_err(|e| e.to_string())?;
            let mut all = Vec::new();
            let mut q = Query {
                limit: 500,
                ..Query::default()
            };
            loop {
                let page = j.query(&q).map_err(|e| e.to_string())?;
                all.extend(page.entries);
                match page.next {
                    Some(next) if all.len() < MAX_ENTRIES => q.before = Some(next),
                    _ => break,
                }
            }
            // Entries whose saved values cannot be decrypted (another account,
            // a copied history): say why instead of the generic note.
            let mut unavailable = HashMap::new();
            for e in &all {
                if let Ok(Some(reason)) = j.values_unavailable(e.id) {
                    unavailable.insert(e.id, reason.to_string());
                }
            }
            // Already open for the query above: this never opens it.
            let notice = j.maintenance_problem();
            drop(j);
            let n = all.len();
            let mut rows = build_rows(uid, &all, op_core::Timestamp::now().0, local_time);
            mark_unavailable(&mut rows, &unavailable);
            Ok::<_, String>((rows, n, notice))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok((rows, n, notice)) => {
                        this.notice = notice;
                        this.rows = rows;
                        this.entries = n;
                        this.list.set_len(this.rows.len(), false);
                        this.load = Load::Ready;
                    }
                    Err(e) => this.load = Load::Failed(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The maintenance notice shown above the list, for tests.
    #[cfg(test)]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The rows, for tests.
    #[cfg(test)]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
}

fn render_row(row: &Row, ix: usize, cx: &App) -> AnyElement {
    let t = cx.theme();
    let c = &t.colors;
    let height = t.spacing.row_height * 2.;
    match row {
        Row::Day(label) => div()
            .id(("history-day", ix))
            .h(height)
            .flex()
            .items_end()
            .pb(t.spacing.s)
            .px(t.spacing.m)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(c.text)
            .child(label.clone())
            .into_any_element(),
        Row::Entry(e) => {
            let (uid, id) = e.key;
            let mut buttons = div().flex().gap(t.spacing.s).flex_none();
            if e.can_undo {
                buttons = buttons.child(
                    Button::new(("history-undo", (uid ^ id.0) as usize), "Undo")
                        .icon(icons::UNDO)
                        .on_click(move |_, _, cx| undo_change(id, cx)),
                );
            }
            if e.can_redo {
                buttons = buttons.child(
                    Button::new(("history-redo", (uid ^ id.0) as usize), "Redo")
                        .subtle()
                        .on_click(move |_, _, cx| redo_change(id, cx)),
                );
            }
            if e.can_dismiss {
                let description = e.description.clone();
                buttons = buttons.child(
                    Button::new(("history-dismiss", (uid ^ id.0) as usize), "Dismiss")
                        .subtle()
                        .on_click(move |_, _, cx| {
                            crate::helper::dismiss_change(id, &description, cx)
                        }),
                );
            }
            let detail: SharedString = match &e.note {
                Some(n) => format!("{} — {n}", e.detail).into(),
                None => e.detail.clone().into(),
            };
            div()
                .id(("history-entry", ix))
                .h(height)
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .px(t.spacing.m)
                .rounded(t.radius.medium)
                .bg(c.surface)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(t.spacing.xs)
                        .child(
                            div()
                                .text_color(c.text)
                                .truncate()
                                .child(e.description.clone()),
                        )
                        .child(
                            div()
                                .text_size(t.font.caption)
                                .text_color(if e.note.is_some() {
                                    c.warning
                                } else {
                                    c.text_muted
                                })
                                .truncate()
                                .child(detail),
                        ),
                )
                .child(buttons)
                .into_any_element()
        }
    }
}

impl Render for HistoryPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        // Refresh sits in the title row, as on every page.
        let header = scaffold::header_with_actions(
            "Undo history",
            Some(
                "Every change OxidePanel made, newest first. Undo and redo check first that nothing has changed since.",
            ),
            Button::new("history-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            cx,
        );
        let body: AnyElement = match &self.load {
            Load::Loading => div()
                .text_color(t.colors.text_muted)
                .child("Reading the history…")
                .into_any_element(),
            Load::Failed(e) => Card::new()
                .child(
                    scaffold::state_row(
                        icons::WARNING,
                        "The undo history could not be read",
                        Some(SharedString::from(e.clone())),
                    )
                    .control(
                        Button::new("history-retry", "Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
                )
                .into_any_element(),
            Load::Ready if self.rows.is_empty() => Card::new()
                .child(scaffold::state_row(
                    icons::INFO,
                    "No changes yet",
                    Some(
                        "Changes you make in OxidePanel appear here, and can be undone from here."
                            .into(),
                    ),
                ))
                .into_any_element(),
            Load::Ready => {
                let rows = self.rows.clone();
                virtual_list("history-rows", &self.list, move |range, _, cx| {
                    range
                        .map(|i| render_row(&rows[i], i, cx))
                        .collect::<Vec<_>>()
                })
                .size_full()
                .into_any_element()
            }
        };
        let count = match self.load {
            Load::Ready => format!(
                "{} change{}",
                self.entries,
                if self.entries == 1 { "" } else { "s" }
            ),
            _ => String::new(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .px(t.spacing.page)
            .pb(t.spacing.page)
            .child(div().max_w(px(1000.)).child(header))
            .child(
                div()
                    .pb(t.spacing.s)
                    .text_color(t.colors.text_muted)
                    .child(count),
            )
            .children(self.notice.clone().map(|n| {
                div()
                    .pb(t.spacing.s)
                    .max_w(px(1000.))
                    .debug_selector(|| "history-notice".into())
                    .child(Banner::info(n))
            }))
            .child(div().flex_1().min_h(px(120.)).max_w(px(1000.)).child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_core::{ChangeOp, Timestamp, Value};
    use op_journal::Transition;

    const DAY: u64 = 86_400_000;
    // 2026-12-14 12:00 UTC, a Monday.
    const NOW: u64 = 1_797_249_600_000;

    fn entry(id: u64, at: u64, key: &str, status: EntryStatus) -> JournalEntry {
        JournalEntry {
            id: ChangeId(id),
            timestamp: Timestamp(at),
            description: format!("change {id}"),
            reversibility: Reversibility::Reversible,
            ops: vec![ChangeOp {
                area: "net.dns".into(),
                key: key.into(),
                scope: Scope::Machine,
                before: Value::Int(0),
                after: Value::Int(1),
            }],
            scope: Scope::Machine,
            area: None,
            ext: None,
            status,
            in_flight: None,
            history: Vec::new(),
        }
    }

    fn entries_of(rows: &[Row]) -> Vec<&EntryRow> {
        rows.iter()
            .filter_map(|r| match r {
                Row::Entry(e) => Some(e),
                Row::Day(_) => None,
            })
            .collect()
    }

    #[test]
    fn civil_dates_round_trip() {
        let t = utc_time(NOW);
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.weekday),
            (2026, 12, 14, 12, 0)
        );
        assert_eq!(utc_time(0).weekday, 3, "1970-01-01 was a Thursday");
        for days in [-1000i64, 0, 59, 60, 365, 10_957, 20_000, 50_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn days_are_labelled() {
        let now = utc_time(NOW);
        assert_eq!(day_label(utc_time(NOW - 3_600_000), now), "Today");
        assert_eq!(day_label(utc_time(NOW - DAY), now), "Yesterday");
        assert_eq!(
            day_label(utc_time(NOW - 3 * DAY), now),
            "Friday 11 December 2026"
        );
    }

    #[test]
    fn rows_are_grouped_by_day_newest_first() {
        let es = vec![
            entry(3, NOW - 1000, "a", EntryStatus::Applied),
            entry(2, NOW - DAY, "b", EntryStatus::Applied),
            entry(
                1,
                NOW - DAY - 1000,
                "c",
                EntryStatus::Undone { at: Timestamp(NOW) },
            ),
        ];
        let rows = build_rows(7, &es, NOW, utc_time);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], Row::Day("Today".into()));
        assert_eq!(rows[2], Row::Day("Yesterday".into()));
        let e = entries_of(&rows);
        assert_eq!(e[0].key, (7, ChangeId(3)));
        assert!(
            e[0].detail.contains("Network · Whole PC · Applied"),
            "{}",
            e[0].detail
        );
        assert!(e[0].can_undo && !e[0].can_redo);
        assert!(e[2].can_redo && !e[2].can_undo);
        assert!(e[2].detail.ends_with("Undone"));
    }

    #[test]
    fn an_entry_whose_values_cannot_be_read_says_why_and_offers_nothing() {
        let es = vec![
            entry(2, NOW - 1000, "a", EntryStatus::Applied),
            entry(1, NOW - 2000, "b", EntryStatus::Applied),
        ];
        let mut rows = build_rows(0, &es, NOW, utc_time);
        let reasons = HashMap::from([(ChangeId(1), "saved by another account".to_string())]);
        mark_unavailable(&mut rows, &reasons);
        let e = entries_of(&rows);
        assert!(e[0].can_undo && e[0].note.is_none());
        assert!(!e[1].can_undo && !e[1].can_redo);
        assert_eq!(
            e[1].note.as_deref(),
            Some("This change cannot be undone here: saved by another account.")
        );
    }

    #[test]
    fn older_change_overwritten_by_a_newer_one_is_not_offered() {
        let es = vec![
            entry(2, NOW - 1000, "same", EntryStatus::Applied),
            entry(1, NOW - 2000, "same", EntryStatus::Applied),
        ];
        let rows = build_rows(0, &es, NOW, utc_time);
        let e = entries_of(&rows);
        assert!(e[0].can_undo);
        assert!(!e[1].can_undo);
        assert!(e[1].note.as_deref().unwrap().contains("would overwrite"));
        // Once the newer one is undone, the older one is offered again.
        let es = vec![
            entry(
                2,
                NOW - 1000,
                "same",
                EntryStatus::Undone { at: Timestamp(NOW) },
            ),
            entry(1, NOW - 2000, "same", EntryStatus::Applied),
        ];
        let rows = build_rows(0, &es, NOW, utc_time);
        assert!(entries_of(&rows)[1].can_undo);
    }

    #[test]
    fn irreversible_and_unsettled_entries_are_shown_not_offered() {
        let mut gone = entry(2, NOW, "x", EntryStatus::Applied);
        gone.reversibility = Reversibility::Irreversible;
        gone.ops.clear();
        gone.area = Some("apps.uninstall".into());
        gone.scope = Scope::User;
        let mut cut = entry(1, NOW - 10, "y", EntryStatus::Applied);
        cut.in_flight = Some(Operation::Undo);
        let rows = build_rows(0, &[gone, cut], NOW, utc_time);
        let e = entries_of(&rows);
        assert!(!e[0].can_undo && !e[0].can_redo);
        assert!(
            e[0].detail
                .contains("Apps · This user · Done, cannot be undone")
        );
        assert!(e[1].detail.ends_with("Undo interrupted"));
        assert!(e[1].note.as_deref().unwrap().contains("retrying is safe"));
    }

    #[test]
    fn a_failed_undo_that_found_a_newer_value_says_so() {
        let mut e = entry(1, NOW, "x", EntryStatus::Applied);
        e.history.push(Transition {
            at: Timestamp(NOW),
            kind: TransitionKind::UndoFailed {
                failure: Failure::StateChanged {
                    keys: vec!["x".into()],
                },
            },
        });
        let rows = build_rows(0, &[e], NOW, utc_time);
        let r = entries_of(&rows)[0];
        assert!(r.can_undo, "retry stays possible");
        assert!(r.note.as_deref().unwrap().starts_with("Changed since"));
    }

    #[test]
    fn an_undo_the_helper_will_not_run_yet_is_not_called_a_failure() {
        let not_yet = crate::helper::Failure::Refused(op_proto::HelperError::policy(
            crate::helper::UNDO_NOT_YET,
        ))
        .message();
        let unconfirmed = crate::helper::Failure::Refused(op_proto::HelperError::Os {
            code: op_proto::os_code::UNCONFIRMED,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
        .message();
        for (message, want) in [
            (not_yet, "Not undone yet: an earlier undo"),
            (unconfirmed, "The last undo was sent: The change was sent"),
        ] {
            let mut e = entry(1, NOW, "x", EntryStatus::Applied);
            e.history.push(Transition {
                at: Timestamp(NOW),
                kind: TransitionKind::UndoFailed {
                    failure: Failure::Apply {
                        // As the file journal stores it.
                        message: op_core::ApplyError::Failed(message).to_string(),
                        rolled_back: true,
                    },
                },
            });
            let rows = build_rows(0, &[e], NOW, utc_time);
            let note = entries_of(&rows)[0].note.clone().unwrap();
            assert!(note.starts_with(want), "{note}");
            assert!(!note.contains("failed"), "{note}");
            assert!(!note.contains("could not apply"), "{note}");
        }
    }

    #[test]
    fn areas_have_readable_names() {
        assert_eq!(area_label("app.settings"), "Appearance");
        assert_eq!(area_label("net.proxy"), "Network");
        assert_eq!(area_label("apps.services"), "Services");
        assert_eq!(area_label("weird.area"), "weird.area");
    }

    #[test]
    fn the_page_lists_a_change_and_follows_undo_and_redo() {
        use crate::state::{GlobalState, shown_toasts};
        let (mut cx, _l) = crate::test_support::setup("history", None, None);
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
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let (page, vcx) = cx.add_window_view(HistoryPage::new);
        vcx.run_until_parked();
        let first = |vcx: &mut gpui::VisualTestContext| {
            page.read_with(vcx, |p, _| {
                let rows = p.rows().to_vec();
                assert_eq!(rows[0], Row::Day("Today".into()));
                match &rows[1] {
                    Row::Entry(e) => e.clone(),
                    other => panic!("{other:?}"),
                }
            })
        };
        let e = first(vcx);
        assert_eq!(e.description, "Turned off translucency");
        assert!(
            e.detail.contains("Appearance · This user · Applied"),
            "{}",
            e.detail
        );
        assert!(e.can_undo);

        vcx.update(|_, cx| undo_change(e.key.1, cx));
        vcx.run_until_parked();
        let e = first(vcx);
        assert!(e.can_redo && !e.can_undo, "{e:?}");
        assert!(vcx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).settings.translucent));

        vcx.update(|_, cx| redo_change(e.key.1, cx));
        vcx.run_until_parked();
        let e = first(vcx);
        assert!(e.can_undo, "{e:?}");
        assert!(!vcx.update(|_, cx| cx.global::<GlobalState>().0.read(cx).settings.translucent));
        let toasts = vcx.update(|_, cx| shown_toasts(cx));
        assert!(
            toasts
                .iter()
                .any(|t| t == "Redone: Turned off translucency"),
            "{toasts:?}"
        );
        assert_eq!(
            page.read_with(vcx, |p, _| p.notice().map(str::to_owned)),
            None
        );
    }

    /// The app's journal, reporting a file it could not tidy.
    struct WithProblem(Box<dyn op_journal::Journal + Send>);

    const PROBLEM: &str = "some old undo-history files could not be removed: \
                           journal-0000000000000003.oxj (invented error)";

    impl op_journal::Journal for WithProblem {
        fn record(
            &mut self,
            change: op_core::NewChange,
        ) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            self.0.record(change)
        }
        fn list(&self) -> Result<Vec<op_core::ChangeRecord>, op_journal::JournalError> {
            self.0.list()
        }
        fn get(&self, id: ChangeId) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            self.0.get(id)
        }
        fn undo(
            &mut self,
            id: ChangeId,
            applier: &mut dyn op_core::ChangeApplier,
        ) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            self.0.undo(id, applier)
        }
        fn query(&self, q: &Query) -> Result<op_journal::Page, op_journal::JournalError> {
            self.0.query(q)
        }
        fn uid(&self) -> Result<u64, op_journal::JournalError> {
            self.0.uid()
        }
        fn maintenance_problem(&self) -> Option<String> {
            Some(PROBLEM.into())
        }
    }

    #[test]
    fn a_maintenance_problem_is_shown_as_a_notice() {
        let (mut cx, _l) = crate::test_support::setup("history-notice", None, None);
        cx.update(|cx| {
            let journal = cx.global::<Services>().journal.clone();
            let mut j = journal.lock().unwrap();
            let inner = std::mem::replace(&mut *j, Box::new(WithProblem(Box::new(Nothing))));
            *j = Box::new(WithProblem(inner));
        });
        let (page, vcx) = cx.add_window_view(HistoryPage::new);
        vcx.run_until_parked();
        let notice = page.read_with(vcx, |p, _| p.notice().map(str::to_owned));
        assert_eq!(notice.as_deref(), Some(PROBLEM));
        assert!(page.read_with(vcx, |p, _| matches!(p.load, Load::Ready)));
    }

    /// A placeholder while the real journal is moved into the wrapper.
    struct Nothing;

    impl op_journal::Journal for Nothing {
        fn record(
            &mut self,
            _: op_core::NewChange,
        ) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            Err(op_journal::JournalError::ReadOnly)
        }
        fn list(&self) -> Result<Vec<op_core::ChangeRecord>, op_journal::JournalError> {
            Ok(Vec::new())
        }
        fn get(&self, id: ChangeId) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            Err(op_journal::JournalError::NotFound(id))
        }
        fn undo(
            &mut self,
            id: ChangeId,
            _: &mut dyn op_core::ChangeApplier,
        ) -> Result<op_core::ChangeRecord, op_journal::JournalError> {
            Err(op_journal::JournalError::NotFound(id))
        }
    }

    #[test]
    fn a_dismissed_change_does_not_stand_in_the_way_of_an_older_one() {
        let older = entry(1, NOW - 2000, "dns", EntryStatus::Applied);
        let dismissed = entry(2, NOW - 1000, "dns", EntryStatus::Applied);
        let mut marker = entry(3, NOW, "none", EntryStatus::Applied);
        marker.ops.clear();
        marker.reversibility = Reversibility::Irreversible;
        let mut ext = b"OPD1".to_vec();
        ext.extend_from_slice(&2u64.to_le_bytes());
        marker.ext = Some(ext);
        let rows = build_rows(0, &[marker, dismissed, older], NOW, utc_time);
        let e = entries_of(&rows);
        assert_eq!(e.len(), 2, "the marker is not listed");
        assert!(!e[0].can_undo, "dismissed");
        assert!(e[1].can_undo, "not superseded by a dismissed change");
    }
}
