//! Region and formats: home location, first day of the week, measurement
//! system, the date, time, number and currency formats, with a live preview
//! and a reset to the region's defaults.
//!
//! Everything here is per-user and written by this process
//! (`SetLocaleInfoW` / `SetUserGeoName`); no helper is involved.

use super::{CAT, Load, REGION_AREA, current_backend, failed, open_settings, text_of, user_op};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, Subscription,
    Window, div, prelude::*, px,
};
use op_core::{
    ApplyError, ChangeApplier, ChangeOp, NewChange, PageId, SettingEntry, SettingTarget, Value,
};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, LinkRow, ListState, Segmented, Select, SelectEvent, SettingRow, TextInput,
    TextInputEvent, Toast, Toggle, list_row, list_row_rule, section_header, virtual_list,
};
use op_ui::icons;
use op_win::personal::region::{to_12_hour, to_24_hour, validate_format};
use op_win::personal::{
    FormatField, Formats, GeoLocation, LocalTime, Measurement, Preview, RegionNames, RegionRead,
    RegionWrite, WriteError, preview,
};
use std::sync::Arc;

const ID: PageId = PageId::new("personal.region");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Region and formats",
    description: "Home location, date, time, number and currency formats",
    category: CAT,
    icon: icons::TIME_LANGUAGE,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "personal.region.formats",
        "Regional format",
        "Date, time, number and currency formats, with a live preview",
        &[
            "region",
            "locale",
            "formats",
            "date format",
            "time format",
            "number format",
            "decimal",
            "currency",
            "short date",
            "long date",
            "regional settings",
        ],
        CAT,
        SettingTarget::anchor(ID, "preview"),
    )
    // The Windows Region page covers the same ground (location, formats).
    .replacing(&["ms.regionformatting"]),
    SettingEntry::new(
        "personal.region.home",
        "Home location",
        "The country or region Windows reports to apps",
        &["country", "geo", "location", "region", "home country"],
        CAT,
        SettingTarget::anchor(ID, "location"),
    ),
    SettingEntry::new(
        "personal.region.firstday",
        "First day of the week",
        "Choose the day calendars start the week on",
        &["monday", "sunday", "saturday", "calendar", "week start"],
        CAT,
        SettingTarget::anchor(ID, "formats"),
    ),
    SettingEntry::new(
        "personal.region.clock24",
        "24-hour clock",
        "Show times as 14:30 instead of 2:30 PM",
        &[
            "24 hour",
            "12 hour",
            "am pm",
            "military time",
            "time format",
        ],
        CAT,
        SettingTarget::anchor(ID, "formats"),
    ),
    SettingEntry::new(
        "personal.region.measurement",
        "Measurement system",
        "Metric or US units",
        &[
            "metric",
            "imperial",
            "units",
            "us customary",
            "miles",
            "kilometres",
        ],
        CAT,
        SettingTarget::anchor(ID, "formats"),
    ),
    SettingEntry::new(
        "personal.region.reset",
        "Reset formats to the region's defaults",
        "Undo every change to date, time, number and currency formats",
        &["reset formats", "restore defaults", "default formats"],
        CAT,
        SettingTarget::anchor(ID, "patterns"),
    ),
];

/// Section index of each anchor (index 0 is the header).
const ANCHORS: &[(&str, usize)] = &[
    ("preview", 1),
    ("location", 2),
    ("formats", 3),
    ("patterns", 4),
];

const WINDOWS_REGION_PAGE: &str = "ms-settings:regionformatting";

const HOME_KEY: &str = "home_location";

/// Fields edited as text, in display order.
const TEXT_FIELDS: [(FormatField, &str); 8] = [
    (FormatField::ShortDate, "Short date"),
    (FormatField::LongDate, "Long date"),
    (FormatField::ShortTime, "Short time"),
    (FormatField::LongTime, "Long time"),
    (FormatField::Decimal, "Decimal symbol"),
    (FormatField::Thousands, "Digit grouping symbol"),
    (FormatField::Currency, "Currency symbol"),
    (FormatField::ListSeparator, "List separator"),
];

const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// A fixed sample, so the preview shows every part of a pattern.
fn sample_time() -> LocalTime {
    LocalTime::new(2026, 12, 14, 15, 4, 5)
}

/// Undoes format and home location changes. Compare-and-set: the op's
/// `before` must still be what Windows has, then `after` is written.
pub(super) struct RegionApplier {
    pub read: Arc<dyn RegionRead>,
    pub write: Arc<dyn RegionWrite>,
}

impl ChangeApplier for RegionApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let invalid = |what: &str| ApplyError::Invalid(format!("saved {what}"));
        let target = text_of(&op.after).ok_or_else(|| invalid("value"))?;
        let expect = text_of(&op.before).ok_or_else(|| invalid("value"))?;
        if op.key == HOME_KEY {
            let now = self.read.home_location().map_err(failed)?;
            if now.code != expect {
                return Err(ApplyError::Conflict(
                    "the home location changed since".into(),
                ));
            }
            return self
                .write
                .set_home_location(target)
                .map(|_| ())
                .map_err(failed);
        }
        let field = FormatField::from_key(&op.key)
            .ok_or_else(|| ApplyError::Invalid(format!("region key {:?}", op.key)))?;
        validate_format(field, target).map_err(ApplyError::Invalid)?;
        let now = self.read.formats().map_err(failed)?;
        if now.get(field) != expect {
            return Err(ApplyError::Conflict(format!(
                "{} changed since",
                field.label()
            )));
        }
        self.write
            .set_format(field, target)
            .map(|_| ())
            .map_err(failed)
    }
}

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| RegionPage::new(anchor, window, cx)).into()
}

struct Loaded {
    formats: Formats,
    defaults: Formats,
    names: RegionNames,
    home: GeoLocation,
}

pub struct RegionPage {
    scroll: ScrollHandle,
    backend: super::PersonalBackend,
    loaded: Option<Loaded>,
    load: Load,
    locations: Vec<GeoLocation>,
    locations_load: Load,
    filtered: Vec<GeoLocation>,
    list: ListState,
    search: Entity<TextInput>,
    inputs: Vec<(FormatField, Entity<TextInput>)>,
    first_day: Entity<Select>,
    generation: u64,
    undo_seen: u64,
    _subs: Vec<Subscription>,
}

impl RegionPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let search = cx.new(|cx| {
            // (Framed by the search field it is shown in.)
            TextInput::new(cx)
                .placeholder("Search countries and regions")
                .label("Search countries and regions")
                .bare()
        });
        let first_day = cx.new(|cx| Select::new("First day of the week", DAYS, 0, cx));
        let mut subs = vec![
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
                        if let Some(l) = this.filtered.first().cloned() {
                            this.set_home(l.code, cx);
                        }
                    }
                },
            ),
            cx.subscribe(&first_day, |this: &mut Self, _, e: &SelectEvent, cx| {
                let SelectEvent::Changed(ix) = e;
                this.edit(
                    vec![(FormatField::FirstDay, ix.to_string())],
                    format!("First day of the week set to {}", DAYS[(*ix).min(6)]),
                    cx,
                );
            }),
        ];
        let mut inputs = Vec::new();
        for (field, label) in TEXT_FIELDS {
            let input = cx.new(|cx| TextInput::new(cx).label(label).placeholder(label));
            subs.push(cx.subscribe(
                &input,
                move |this: &mut Self, input, e: &TextInputEvent, cx| {
                    if *e == TextInputEvent::Submitted {
                        let value = input.read(cx).text().to_string();
                        this.edit(
                            vec![(field, value.clone())],
                            format!("{} set to {value}", field.label()),
                            cx,
                        );
                    }
                },
            ));
            inputs.push((field, input));
        }
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = RegionPage {
            scroll,
            backend: current_backend(),
            loaded: None,
            load: Load::Loading,
            locations: Vec::new(),
            locations_load: Load::Loading,
            filtered: Vec::new(),
            list: ListState::new(),
            search,
            inputs,
            first_day,
            generation: 0,
            undo_seen,
            _subs: subs,
        };
        page.load(cx);
        page.load_locations(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.region_read.clone();
        let task = cx.background_executor().spawn(async move {
            let formats = read.formats()?;
            let defaults = read.defaults()?;
            let home = read.home_location()?;
            // Names are only for the preview: English is a fair fallback.
            let names = read.names().unwrap_or_else(|_| RegionNames::english());
            Ok::<_, op_win::Error>(Loaded {
                formats,
                defaults,
                names,
                home,
            })
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match r {
                    Ok(l) => {
                        p.sync_controls(&l.formats, cx);
                        p.loaded = Some(l);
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

    /// Shows the loaded values in the inputs and the dropdown.
    fn sync_controls(&mut self, f: &Formats, cx: &mut Context<Self>) {
        for (field, input) in &self.inputs {
            let v = f.get(*field);
            input.update(cx, |i, cx| {
                if i.text() != v {
                    i.set_text(v, cx);
                }
            });
        }
        let ix = usize::from(f.first_day).min(6);
        self.first_day.update(cx, |s, cx| s.set_selected(ix, cx));
    }

    /// Windows lists a couple of hundred locations; read them once.
    fn load_locations(&mut self, cx: &mut Context<Self>) {
        let read = self.backend.region_read.clone();
        let task = cx
            .background_executor()
            .spawn(async move { read.locations() });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| {
                match r {
                    Ok(l) => {
                        p.locations = l;
                        p.locations_load = Load::Ready;
                    }
                    Err(e) => p.locations_load = Load::Failed(e.to_string()),
                }
                let q = p.search.read(cx).text().to_string();
                p.refilter(&q, cx);
            })
            .ok();
        })
        .detach();
    }

    fn refilter(&mut self, query: &str, cx: &mut Context<Self>) {
        let q = query.trim().to_lowercase();
        self.filtered = self
            .locations
            .iter()
            .filter(|l| {
                q.is_empty() || l.name.to_lowercase().contains(&q) || l.code.to_lowercase() == q
            })
            .cloned()
            .collect();
        self.list.set_len(self.filtered.len(), false);
        cx.notify();
    }

    fn refuse(&mut self, msg: String, cx: &mut Context<Self>) {
        toast(Toast::new(msg), cx);
        // Put the inputs back to what Windows has.
        self.load(cx);
    }

    /// Writes one or more format fields as one journalled step.
    fn edit(&mut self, edits: Vec<(FormatField, String)>, text: String, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        let mut todo = Vec::new();
        for (field, value) in edits {
            if let Err(e) = validate_format(field, &value) {
                self.refuse(format!("Could not change {}: {e}", field.label()), cx);
                return;
            }
            if l.formats.get(field) != value {
                todo.push((field, value));
            }
        }
        if todo.is_empty() {
            // Nothing differs; make sure the inputs show the real values.
            self.load(cx);
            return;
        }
        let write = self.backend.region_write.clone();
        let task = cx.background_executor().spawn(async move {
            let mut ops = Vec::new();
            let mut error = None;
            for (field, value) in todo {
                match write.set_format(field, &value) {
                    Ok(before) => ops.push(user_op(
                        REGION_AREA,
                        field.key(),
                        Value::Text(before),
                        Value::Text(value),
                    )),
                    Err(e) => {
                        error = Some(describe(&e, field.label()));
                        break;
                    }
                }
            }
            (ops, error)
        });
        cx.spawn(async move |this, cx| {
            let (ops, error) = task.await;
            this.update(cx, |p, cx| {
                if !ops.is_empty() {
                    record_change(NewChange::reversible(text, ops), cx);
                }
                match error {
                    Some(msg) => p.refuse(msg, cx),
                    None => p.load(cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_clock24(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        let conv = |s: &str| if on { to_24_hour(s) } else { to_12_hour(s) };
        let edits = vec![
            (FormatField::ShortTime, conv(&l.formats.short_time)),
            (FormatField::LongTime, conv(&l.formats.long_time)),
        ];
        self.edit(
            edits,
            format!("Clock set to {}-hour", if on { 24 } else { 12 }),
            cx,
        );
    }

    fn set_measurement(&mut self, m: Measurement, cx: &mut Context<Self>) {
        self.edit(
            vec![(FormatField::Measurement, m.raw().to_string())],
            format!("Measurement system set to {}", m.label()),
            cx,
        );
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        let edits: Vec<_> = FormatField::ALL
            .into_iter()
            .map(|f| (f, l.defaults.get(f)))
            .collect();
        self.edit(edits, "Formats reset to the region's defaults".into(), cx);
    }

    fn set_home(&mut self, code: String, cx: &mut Context<Self>) {
        let Some(l) = &self.loaded else { return };
        if l.home.code == code {
            return;
        }
        let name = self
            .locations
            .iter()
            .find(|g| g.code == code)
            .map_or_else(|| code.clone(), |g| g.name.clone());
        let write = self.backend.region_write.clone();
        let c = code.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.set_home_location(&c) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            this.update(cx, |p, cx| match r {
                Ok(before) => {
                    if before.code != code {
                        record_change(
                            NewChange::reversible(
                                format!("Home location set to {name}"),
                                vec![user_op(
                                    REGION_AREA,
                                    HOME_KEY,
                                    Value::Text(before.code),
                                    Value::Text(code),
                                )],
                            ),
                            cx,
                        );
                    }
                    p.load(cx);
                }
                Err(e) => p.refuse(describe(&e, "the home location"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn differs_from_defaults(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| {
            FormatField::ALL
                .into_iter()
                .any(|f| l.formats.get(f) != l.defaults.get(f))
        })
    }
}

fn describe(e: &WriteError, what: &str) -> String {
    match e {
        WriteError::Invalid(m) => format!("Could not change {what}: {m}"),
        other => format!("Could not change {what}: {other}"),
    }
}

impl Render for RegionPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        let mut sections = vec![
            scaffold::header(
                "Region and formats",
                Some("Changes apply at once and can be undone."),
                cx,
            )
            .into_any_element(),
        ];

        // --- Preview ---
        let mut prev = Card::new().id("card-preview").padded();
        match (&self.load, &self.loaded) {
            (Load::Failed(e), _) => {
                prev = prev.child(
                    div()
                        .text_color(t.colors.warning)
                        .child(format!("The regional formats could not be read: {e}")),
                );
            }
            (_, Some(l)) => {
                let p: Preview = preview(&l.formats, &l.names, &sample_time());
                let line = |label: &'static str, value: String| {
                    div()
                        .flex()
                        .gap(t.spacing.m)
                        .child(
                            div()
                                .w(px(120.))
                                .text_color(t.colors.text_muted)
                                .child(label),
                        )
                        .child(div().child(value))
                };
                prev = prev.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(t.spacing.xs)
                        .child(line("Short date", p.short_date))
                        .child(line("Long date", p.long_date))
                        .child(line("Short time", p.short_time))
                        .child(line("Long time", p.long_time))
                        .child(line("Number", p.number))
                        .child(line("Currency", p.currency)),
                );
            }
            _ => {
                prev = prev.child(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Reading formats…"),
                );
            }
        }
        sections.push(
            div()
                .child(section_header("Preview", cx))
                .child(
                    prev.footer(
                        LinkRow::new("open-region", "Open Windows region settings")
                            .on_click(|_, _, cx| open_settings(WINDOWS_REGION_PAGE, cx)),
                    ),
                )
                .into_any_element(),
        );

        // --- Home location ---
        let home_name = self
            .loaded
            .as_ref()
            .map_or_else(|| "Reading…".to_string(), |l| l.home.name.clone());
        let current_code = self.loaded.as_ref().map(|l| l.home.code.clone());
        let list_body = match (&self.locations_load, self.filtered.is_empty()) {
            (Load::Failed(e), _) => scaffold::pick_note(
                format!("The location list could not be read: {e}"),
                t.colors.warning,
                cx,
            )
            .into_any_element(),
            (Load::Loading, _) => {
                scaffold::pick_note("Reading locations…", t.colors.text_muted, cx)
                    .into_any_element()
            }
            (_, true) => scaffold::pick_note(
                "No country or region matches that search.",
                t.colors.text_muted,
                cx,
            )
            .into_any_element(),
            _ => virtual_list(
                "location-list",
                &self.list,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let current = current_code.clone();
                    let count = this.filtered.len();
                    range
                        .filter_map(|i| {
                            let g = this.filtered.get(i)?.clone();
                            let selected = current.as_deref() == Some(g.code.as_str());
                            let code = g.code.clone();
                            Some(
                                list_row(("location-row", i), selected, cx)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_home(code.clone(), cx);
                                    }))
                                    .child(g.name)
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
                .child(section_header("Home location", cx))
                .child(
                    Card::new().id("card-home").child(
                        SettingRow::new("Country or region")
                            .description(home_name)
                            .icon(icons::GLOBE),
                    ),
                )
                .child(div().pt(t.spacing.s).child(scaffold::pick_card(
                    &self.search,
                    &self.list,
                    list_body,
                    6.,
                    cx,
                )))
                .into_any_element(),
        );

        // --- Common choices ---
        let mut formats_card = Card::new().id("card-formats");
        if let Some(l) = &self.loaded {
            let t24 = l.formats.is_24_hour();
            let this24 = this.clone();
            let this_m = this.clone();
            formats_card = formats_card
                .child(SettingRow::new("First day of the week").control(self.first_day.clone()))
                .child(
                    SettingRow::new("24-hour clock")
                        .description("Changes the short and long time formats")
                        .control(Toggle::new("region-24h", t24, "24-hour clock").on_change(
                            move |on, _, cx| {
                                this24.update(cx, |p, cx| p.set_clock24(on, cx)).ok();
                            },
                        )),
                )
                .child(
                    SettingRow::new("Measurement system").control(
                        Segmented::new(
                            "region-measurement",
                            "Measurement system",
                            ["Metric", "US"],
                            usize::from(l.formats.measurement == Measurement::Us),
                        )
                        .on_select(move |i, _, cx| {
                            let m = if i == 0 {
                                Measurement::Metric
                            } else {
                                Measurement::Us
                            };
                            this_m.update(cx, |p, cx| p.set_measurement(m, cx)).ok();
                        }),
                    ),
                );
        }
        sections.push(
            div()
                .child(section_header("Formats", cx))
                .child(formats_card)
                .into_any_element(),
        );

        // --- Patterns and symbols ---
        let mut patterns = Card::new().id("card-patterns");
        for (field, input) in &self.inputs {
            let hint = match field {
                FormatField::ShortDate | FormatField::LongDate => "Use d, M and y; press Enter",
                FormatField::ShortTime | FormatField::LongTime => {
                    "Use H or h, m, s and t; press Enter"
                }
                _ => "Press Enter to apply",
            };
            patterns = patterns.child(
                SettingRow::new(field.label())
                    .description(hint)
                    .control(div().w(px(240.)).child(input.clone())),
            );
        }
        let can_reset = self.differs_from_defaults();
        let this_r = this.clone();
        sections.push(
            div()
                .child(section_header("Patterns and symbols", cx))
                .child(patterns)
                .child(
                    div().pt(t.spacing.s).child(
                        Button::new("region-reset", "Reset to the region's defaults")
                            .subtle()
                            .disabled(!can_reset)
                            .on_click(move |_, _, cx| {
                                this_r.update(cx, |p, cx| p.reset(cx)).ok();
                            }),
                    ),
                )
                .into_any_element(),
        );

        scaffold::body("region-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::personal::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<RegionPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| RegionPage::new(None, w, cx));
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

    #[test]
    fn page_loads_formats_and_fills_the_inputs() {
        let (mut cx, _) = setup("region-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.locations_load, Load::Ready);
            assert_eq!(p.loaded.as_ref().unwrap().home.code, "US");
            let short = p
                .inputs
                .iter()
                .find(|(f, _)| *f == FormatField::ShortDate)
                .unwrap()
                .1
                .read(cx)
                .text()
                .to_string();
            assert_eq!(short, "M/d/yyyy");
            assert_eq!(p.first_day.read(cx).selected(), 6);
            assert!(!p.differs_from_defaults());
        });
    }

    #[test]
    fn changing_a_pattern_is_one_step_and_undoes() {
        let (mut cx, _) = setup("region-pattern", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.edit(
                    vec![(FormatField::ShortDate, "yyyy-MM-dd".into())],
                    "Short date set".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let f = fakes();
        assert_eq!(f.region.current().short_date, "yyyy-MM-dd");
        assert_eq!(f.region.broadcasts(), 1);
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| assert!(page.read(cx).differs_from_defaults()));

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.region.current().short_date, "M/d/yyyy");
    }

    #[test]
    fn an_invalid_pattern_changes_nothing_and_says_so() {
        let (mut cx, _) = setup("region-invalid", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.edit(
                    vec![(FormatField::ShortDate, "'unclosed".into())],
                    "x".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(fakes().region.current().short_date, "M/d/yyyy");
        assert_eq!(fakes().region.broadcasts(), 0);
        assert_eq!(journal_len(cx), 0);
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
    }

    #[test]
    fn the_24_hour_switch_changes_both_time_formats_in_one_step() {
        let (mut cx, _) = setup("region-24h", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_clock24(true, cx)));
        cx.run_until_parked();
        let f = fakes();
        let now = f.region.current();
        assert!(now.is_24_hour());
        assert!(!now.long_time.contains("tt"));
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.region.current().short_time, "h:mm tt");
        assert_eq!(f.region.current().long_time, "h:mm:ss tt");
    }

    #[test]
    fn measurement_and_first_day_apply() {
        let (mut cx, _) = setup("region-misc", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_measurement(Measurement::Metric, cx)));
        cx.run_until_parked();
        assert_eq!(fakes().region.current().measurement, Measurement::Metric);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.first_day.update(cx, |s, cx| s.set_selected(0, cx));
                p.edit(
                    vec![(FormatField::FirstDay, "0".into())],
                    "First day".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(fakes().region.current().first_day, 0);
        assert_eq!(journal_len(cx), 2);
    }

    #[test]
    fn home_location_changes_and_undoes() {
        let (mut cx, _) = setup("region-home", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_home("JP".into(), cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).loaded.as_ref().unwrap().home.code, "JP");
        });
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).loaded.as_ref().unwrap().home.code, "US");
        });
    }

    #[test]
    fn an_unknown_location_is_refused() {
        let (mut cx, _) = setup("region-unknown", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_home("ZZ".into(), cx)));
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        cx.update(|_, cx| {
            assert_eq!(page.read(cx).loaded.as_ref().unwrap().home.code, "US");
        });
    }

    #[test]
    fn searching_filters_locations() {
        let (mut cx, _) = setup("region-search", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.refilter("ger", cx)));
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.filtered.len(), 1);
            assert_eq!(p.filtered[0].code, "DE");
        });
        cx.update(|_, cx| page.update(cx, |p, cx| p.refilter("jp", cx)));
        cx.update(|_, cx| assert_eq!(page.read(cx).filtered.len(), 1));
    }

    #[test]
    fn reset_restores_every_default_in_one_step() {
        let (mut cx, _) = setup("region-reset", None, None);
        let f = fakes();
        let mut changed = f.region.current();
        changed.short_date = "dd.MM.yyyy".into();
        changed.decimal = ",".into();
        changed.thousands = ".".into();
        changed.first_day = 0;
        f.region.set_current(changed);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(page.read(cx).differs_from_defaults()));
        cx.update(|_, cx| page.update(cx, |p, cx| p.reset(cx)));
        cx.run_until_parked();
        assert_eq!(f.region.current().short_date, "M/d/yyyy");
        assert_eq!(f.region.current().decimal, ".");
        assert_eq!(f.region.current().first_day, 6);
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| assert!(!page.read(cx).differs_from_defaults()));
        // And one undo brings the customised formats back.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.region.current().short_date, "dd.MM.yyyy");
        assert_eq!(f.region.current().decimal, ",");
    }

    #[test]
    fn a_failed_write_journals_nothing_and_reloads() {
        let (mut cx, _) = setup("region-fail", None, None);
        let (page, cx) = open(&mut cx);
        fakes().region.fail_next("boom");
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.edit(
                    vec![(FormatField::Decimal, ",".into())],
                    "Decimal set".into(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        assert_eq!(fakes().region.current().decimal, ".");
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
    }

    #[test]
    fn the_applier_conflicts_and_rejects() {
        let b = current_backend();
        let mut ap = RegionApplier {
            read: b.region_read.clone(),
            write: b.region_write.clone(),
        };
        let t = |s: &str| Value::Text(s.into());
        // Expecting a value Windows no longer has.
        let stale = user_op(REGION_AREA, "short_date", t("dd/MM/yyyy"), t("yyyy-MM-dd"));
        assert!(matches!(ap.apply(&stale), Err(ApplyError::Conflict(_))));
        // A valid undo.
        let ok = user_op(REGION_AREA, "short_date", t("M/d/yyyy"), t("yyyy-MM-dd"));
        assert!(ap.apply(&ok).is_ok());
        assert_eq!(fakes().region.current().short_date, "yyyy-MM-dd");
        // Bad shapes and keys.
        let bad = user_op(REGION_AREA, "short_date", Value::Bool(true), t("x"));
        assert!(matches!(ap.apply(&bad), Err(ApplyError::Invalid(_))));
        let key = user_op(REGION_AREA, "nope", t("a"), t("b"));
        assert!(matches!(ap.apply(&key), Err(ApplyError::Invalid(_))));
        let junk = user_op(REGION_AREA, "short_date", t("yyyy-MM-dd"), t("'open"));
        assert!(matches!(ap.apply(&junk), Err(ApplyError::Invalid(_))));
        // Home location.
        let home = user_op(REGION_AREA, HOME_KEY, t("US"), t("FR"));
        assert!(ap.apply(&home).is_ok());
        let stale_home = user_op(REGION_AREA, HOME_KEY, t("US"), t("DE"));
        assert!(matches!(
            ap.apply(&stale_home),
            Err(ApplyError::Conflict(_))
        ));
    }
}
