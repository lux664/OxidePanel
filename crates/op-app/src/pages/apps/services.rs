//! Services: a filterable table with run state and start type, and start
//! and stop for the selected service. The list paints first (names and
//! state, about a millisecond); start types, descriptions and dependencies
//! follow. Changes are journalled with Undo. What the user's token may not
//! do is reported as "needs administrator" until the helper exists.

use super::{AppsBackend, CAT, Load, SERVICES_AREA, current_backend};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change_ids};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use op_core::{ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget, Value};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Cell, Column, Segmented, SettingRow, Table, TableEvent, TextInput,
    TextInputEvent, section_header,
};
use op_ui::icons;
use op_win::services::{
    ServiceInfo, ServiceState, StartMode, is_protected, matches_filter, merge_config,
};
use op_win::startup::WriteError;

const ID: PageId = PageId::new("apps.services");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Services",
    description: "Windows services: status, start type, start and stop",
    category: CAT,
    icon: icons::REPAIR,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "apps.services.control",
        "Start or stop a service",
        "Start, stop and see the status of Windows services",
        &[
            "services.msc",
            "restart service",
            "net start",
            "net stop",
            "background service",
        ],
        CAT,
        SettingTarget::anchor(ID, "list"),
    )
    .replacing(&["msc.services"]),
    SettingEntry::new(
        "apps.services.start-type",
        "Service start type",
        "Automatic, delayed, manual or disabled",
        &[
            "automatic",
            "manual",
            "disabled",
            "delayed start",
            "startup type",
        ],
        CAT,
        SettingTarget::anchor(ID, "details"),
    ),
    SettingEntry::new(
        "apps.services.dependencies",
        "Service dependencies",
        "Which other services a service needs",
        &["depends on", "dependency", "dependent services"],
        CAT,
        SettingTarget::anchor(ID, "details"),
    ),
];

// The page is one section that fills the window (the table scrolls inside
// itself and the details are pinned under it), so both anchors are the
// top of the page.
const ANCHORS: &[(&str, usize)] = &[("list", 0), ("details", 0)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| ServicesPage::new(anchor, window, cx)).into()
}

/// The run-state filter above the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateFilter {
    All,
    Running,
    Stopped,
}

impl StateFilter {
    const ALL: [StateFilter; 3] = [StateFilter::All, StateFilter::Running, StateFilter::Stopped];

    fn label(self) -> &'static str {
        match self {
            StateFilter::All => "All",
            StateFilter::Running => "Running",
            StateFilter::Stopped => "Stopped",
        }
    }

    fn admits(self, s: &ServiceInfo) -> bool {
        match self {
            StateFilter::All => true,
            StateFilter::Running => s.state.is_active(),
            StateFilter::Stopped => !s.state.is_active(),
        }
    }
}

/// Services passing both filters, sorted by display name.
fn visible(all: &[ServiceInfo], text: &str, state: StateFilter) -> Vec<ServiceInfo> {
    let mut v: Vec<ServiceInfo> = all
        .iter()
        .filter(|s| state.admits(s) && matches_filter(s, text))
        .cloned()
        .collect();
    v.sort_by_cached_key(|s| (s.display_name.to_lowercase(), s.name.to_lowercase()));
    v
}

fn rows_for(shown: &[ServiceInfo], config_loaded: bool) -> Vec<Vec<Cell>> {
    shown
        .iter()
        .map(|s| {
            vec![
                Cell::text(s.display_name.clone()),
                Cell::text(s.name.clone()),
                Cell::text(s.state.label()),
                Cell::text(match s.start {
                    Some(m) => m.label(),
                    None if config_loaded => "-",
                    None => "…",
                }),
            ]
        })
        .collect()
}

/// A journal op for a state change.
fn state_op(name: &str, before: ServiceState, after: ServiceState) -> ChangeOp {
    ChangeOp {
        area: SERVICES_AREA.into(),
        key: format!("{name}:state"),
        scope: Scope::Machine,
        before: Value::Text(before.journal_id().into()),
        after: Value::Text(after.journal_id().into()),
    }
}

fn start_op(name: &str, before: StartMode, after: StartMode) -> ChangeOp {
    ChangeOp {
        area: SERVICES_AREA.into(),
        key: format!("{name}:start"),
        scope: Scope::Machine,
        before: Value::Text(before.journal_id().into()),
        after: Value::Text(after.journal_id().into()),
    }
}

/// What to tell the user about a refused change.
fn refusal(display: &str, verb: &str, e: &WriteError) -> String {
    match e {
        WriteError::NeedsAdmin(_) => {
            format!("{display} can only be {verb} by an administrator. Not changed.")
        }
        other => format!("Could not change {display}: {other}"),
    }
}

pub struct ServicesPage {
    scroll: ScrollHandle,
    backend: AppsBackend,
    filter: Entity<TextInput>,
    table: Entity<Table>,
    services: Vec<ServiceInfo>,
    /// The filtered list; row `i` of the table is `shown[i]`.
    shown: Vec<ServiceInfo>,
    state_filter: StateFilter,
    list_state: Load,
    config_loaded: bool,
    busy: Option<String>,
    generation: u64,
    undo_seen: u64,
    _subs: Vec<Subscription>,
}

impl ServicesPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Filter by name or description")
                .label("Filter services")
                .bare()
        });
        let table = cx.new(|cx| {
            let mut table = Table::new(
                "Services",
                vec![
                    Column::fill("Name"),
                    Column::content("Service name", px(220.)).yields_first(),
                    Column::content("Status", px(110.)),
                    Column::content("Start type", px(190.)),
                ],
                cx,
            );
            // The page draws the card around the toolbar and the table.
            table.set_embedded(true, cx);
            table
        });
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let subs = vec![
            cx.subscribe(&filter, |this: &mut Self, _, e: &TextInputEvent, cx| {
                if matches!(e, TextInputEvent::Changed) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&table, |_, _, _: &TableEvent, cx| cx.notify()),
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.undo_seen {
                    this.undo_seen = n;
                    this.load(cx);
                }
            }),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = ServicesPage {
            scroll,
            backend: current_backend(),
            filter,
            table,
            services: Vec::new(),
            shown: Vec::new(),
            state_filter: StateFilter::All,
            list_state: Load::Loading,
            config_loaded: false,
            busy: None,
            generation: 0,
            undo_seen,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    /// The fast list first, then the slow configuration merged in.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.list_state = Load::Loading;
        self.config_loaded = false;
        let read = self.backend.services_read.clone();
        let list = {
            let read = read.clone();
            cx.background_executor().spawn(async move { read.list() })
        };
        let config = cx.background_executor().spawn(async move { read.config() });
        cx.spawn(async move |this, cx| {
            let result = list.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.services = v;
                        p.list_state = Load::Ready;
                    }
                    Err(e) => p.list_state = Load::Failed(e.to_string()),
                }
                p.rebuild(cx);
            })
            .ok();
            let result = config.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                if let Ok(cfg) = result {
                    merge_config(&mut p.services, cfg);
                }
                p.config_loaded = true;
                p.rebuild(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.read(cx).text().to_string();
        self.shown = visible(&self.services, &text, self.state_filter);
        let rows = rows_for(&self.shown, self.config_loaded);
        self.table.update(cx, |t, cx| t.set_rows(rows, cx));
        cx.notify();
    }

    fn selected<'a>(&'a self, cx: &'a App) -> Option<&'a ServiceInfo> {
        self.table
            .read(cx)
            .selected_row()
            .and_then(|i| self.shown.get(i))
    }

    fn update_service(&mut self, name: &str, f: impl FnOnce(&mut ServiceInfo)) {
        if let Some(s) = self.services.iter_mut().find(|s| s.name == name) {
            f(s);
        }
    }

    /// Starts (`start`) or stops a service off the UI thread. The change is
    /// journalled only when the state really changed.
    fn control(&mut self, name: String, start: bool, cx: &mut Context<Self>) {
        let Some(svc) = self.services.iter().find(|s| s.name == name).cloned() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(name.clone());
        cx.notify();
        let write = self.backend.services_write.clone();
        let read = self.backend.services_read.clone();
        let n = name.clone();
        let task = cx.background_executor().spawn(async move {
            // The helper's record says whether anything changed; only a
            // lost helper names none, and then this read before and after
            // decides whether History lists it.
            crate::helper::capture_write_probed(
                || read.state(&n).ok(),
                || {
                    if start {
                        write.start(&n)
                    } else {
                        write.stop(&n)
                    }
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let n = name.clone();
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| match result {
                Ok(after) => {
                    if after.journal_id() != svc.state.journal_id() {
                        record_change_ids(
                            NewChange::reversible(
                                format!(
                                    "{} {}",
                                    if start { "Started" } else { "Stopped" },
                                    svc.display_name
                                ),
                                vec![state_op(&n, svc.state, after)],
                            ),
                            &receipt.ids,
                            cx,
                        );
                    }
                    Some(after)
                }
                Err(e) => {
                    crate::helper::report_failure(
                        &receipt,
                        || {
                            refusal(
                                &svc.display_name,
                                if start { "started" } else { "stopped" },
                                &e,
                            )
                        },
                        cx,
                    );
                    let target = if start {
                        ServiceState::Running
                    } else {
                        ServiceState::Stopped
                    };
                    crate::helper::record_unsettled(
                        &format!(
                            "{} {}",
                            if start { "Started" } else { "Stopped" },
                            svc.display_name
                        ),
                        vec![state_op(&n, svc.state, target)],
                        "apps.services",
                        crate::helper::Undo::ByRecord,
                        &receipt,
                        cx,
                    );
                    None
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, after, cx| {
                p.busy = None;
                match after {
                    Some(after) => p.update_service(&name, |s| s.state = after),
                    // The service may be starting, stopped or stuck, or
                    // changed since: show what Windows says now.
                    None => p.load(cx),
                }
                p.rebuild(cx);
            });
        })
        .detach();
    }

    /// Changes the start type (always the helper's job).
    fn set_start(&mut self, name: String, mode: StartMode, cx: &mut Context<Self>) {
        let Some(svc) = self.services.iter().find(|s| s.name == name).cloned() else {
            return;
        };
        if self.busy.is_some() || svc.start == Some(mode) {
            return;
        }
        self.busy = Some(name.clone());
        cx.notify();
        let write = self.backend.services_write.clone();
        let read = self.backend.services_read.clone();
        let n = name.clone();
        let task = cx.background_executor().spawn(async move {
            crate::helper::capture_write_probed(
                || read.start_mode(&n).ok().flatten(),
                || write.set_start(&n, mode),
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let n = name.clone();
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| match result {
                Ok(previous) => {
                    if previous != mode {
                        record_change_ids(
                            NewChange::reversible(
                                format!("Set {} to {}", svc.display_name, mode.label()),
                                vec![start_op(&n, previous, mode)],
                            ),
                            &receipt.ids,
                            cx,
                        );
                    }
                    true
                }
                Err(e) => {
                    crate::helper::report_failure(
                        &receipt,
                        || refusal(&svc.display_name, "reconfigured", &e),
                        cx,
                    );
                    if let Some(previous) = svc.start {
                        crate::helper::record_unsettled(
                            &format!("Set {} to {}", svc.display_name, mode.label()),
                            vec![start_op(&n, previous, mode)],
                            "apps.services",
                            crate::helper::Undo::ByRecord,
                            &receipt,
                            cx,
                        );
                    }
                    false
                }
            };
            crate::helper::finish_write(&this, cx, journal, |p, ok, cx| {
                p.busy = None;
                if ok {
                    p.update_service(&name, |s| s.start = Some(mode));
                } else {
                    p.load(cx);
                }
                p.rebuild(cx);
            });
        })
        .detach();
    }
}

impl Render for ServicesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let n = self.shown.len();
        let filtering =
            !self.filter.read(cx).text().is_empty() || self.state_filter != StateFilter::All;
        let status: SharedString = match &self.list_state {
            Load::Loading => "Reading services…".into(),
            Load::Failed(_) => "Services could not be read.".into(),
            Load::Ready if n == 0 && filtering => "No service matches.".into(),
            Load::Ready if !self.config_loaded => format!("{n} services · reading details…").into(),
            Load::Ready if filtering => format!("{n} matching services").into(),
            Load::Ready => format!("{n} services").into(),
        };

        let state_ix = StateFilter::ALL
            .iter()
            .position(|f| *f == self.state_filter)
            .unwrap_or(0);
        let state_picker = {
            let this = this.clone();
            Segmented::new(
                "services-state",
                "Show services",
                StateFilter::ALL.map(StateFilter::label),
                state_ix,
            )
            .on_select(move |i, _, cx| {
                this.update(cx, |p, cx| {
                    p.state_filter = StateFilter::ALL[i];
                    p.rebuild(cx);
                })
                .ok();
            })
        };
        let refresh = {
            let this = this.clone();
            Button::new("services-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                })
        };
        // One card: the filter, the counter and the state filter in a
        // strip, then the table, which takes the height the window has left.
        let failed = match &self.list_state {
            Load::Failed(e) => Some(
                div()
                    .text_color(t.colors.warning)
                    .child(e.clone())
                    .into_any_element(),
            ),
            _ => None,
        };
        let list = scaffold::list_card(
            scaffold::toolbar(
                &self.filter,
                status,
                Some(state_picker.into_any_element()),
                cx,
            ),
            failed,
            self.table.clone(),
            cx,
        );

        let status = crate::helper::admin_status(cx).narrowed(self.backend.admin_available());
        let admin = status.usable;
        let details = match self.selected(cx).cloned() {
            None => Card::new().id("card-service").child(
                SettingRow::new("No service selected")
                    .description("Select a service in the list to see details, start or stop it."),
            ),
            Some(svc) => {
                let busy = self.busy.is_some();
                let this_busy = self.busy.as_deref() == Some(svc.name.as_str());
                let protected = is_protected(&svc.name);
                let running = svc.state.is_active();
                let name = svc.name.clone();
                let action = {
                    let this = this.clone();
                    let name = name.clone();
                    let label = match (this_busy, running) {
                        (true, _) => "Waiting\u{2026}",
                        (false, true) => "Stop",
                        (false, false) => "Start",
                    };
                    Button::new("service-action", label)
                        .disabled(busy || (running && (protected || !svc.accepts_stop)))
                        .on_click(move |_, _, cx| {
                            let name = name.clone();
                            this.update(cx, |p, cx| p.control(name, !running, cx)).ok();
                        })
                };
                let mut lines = vec![svc.state.label().to_string()];
                if this_busy {
                    lines.insert(
                        0,
                        "Waiting for Windows: a service can take up to half a minute.".into(),
                    );
                }
                if let Some(m) = svc.start {
                    lines.push(format!("start type: {}", m.label()));
                }
                if svc.trigger_start {
                    lines.push("started by events".into());
                }
                if !svc.account.is_empty() {
                    lines.push(format!("runs as {}", svc.account));
                }
                if !svc.dependencies.is_empty() {
                    lines.push(format!("needs {}", svc.dependencies.join(", ")));
                }
                if protected {
                    lines.push("core Windows service: stop and start type are locked".into());
                }
                let mut card = Card::new().id("card-service").child(
                    SettingRow::new(SharedString::from(svc.display_name.clone()))
                        .id("selected-service")
                        .description(SharedString::from(if svc.description.is_empty() {
                            lines.join(" · ")
                        } else {
                            format!("{}\n{}", svc.description, lines.join(" · "))
                        }))
                        .control(action),
                );
                // Start type: live only with the helper connected.
                let start_row = match (svc.start, admin && !protected) {
                    (Some(current), true) => {
                        let ix = StartMode::ALL
                            .iter()
                            .position(|m| *m == current)
                            .unwrap_or(0);
                        let this = this.clone();
                        let name = name.clone();
                        SettingRow::new("Start type")
                            .id("service-start-type")
                            .control(
                                Segmented::new(
                                    "service-start-mode",
                                    "Start type",
                                    StartMode::ALL.map(StartMode::label),
                                    ix,
                                )
                                .on_select(move |i, _, cx| {
                                    let name = name.clone();
                                    this.update(cx, |p, cx| {
                                        p.set_start(name, StartMode::ALL[i], cx)
                                    })
                                    .ok();
                                }),
                            )
                    }
                    (current, _) => SettingRow::new("Start type")
                        .id("service-start-type")
                        .description(SharedString::from(match (current, protected) {
                            (_, true) => "Locked for core Windows services.".to_string(),
                            (Some(m), false) => {
                                format!("{}. {}.", m.label(), status.label_or_default())
                            }
                            (None, false) => "Not readable without administrator.".to_string(),
                        })),
                };
                card = card.child(start_row);
                card
            }
        };

        scaffold::fill_body(
            "services-page",
            &self.scroll,
            scaffold::header_with_actions(
                "Services",
                Some("Background services Windows runs. Most changes here need administrator."),
                refresh,
                cx,
            )
            .into_any_element(),
            list.into_any_element(),
            Some(
                div()
                    .child(section_header("Selected service", cx))
                    .child(details)
                    .into_any_element(),
            ),
            self.table.read(cx).slack(cx),
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::apps::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};

    fn open(cx: &mut TestAppContext) -> (Entity<ServicesPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| ServicesPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn svc(page: &Entity<ServicesPage>, name: &str, cx: &mut VisualTestContext) -> ServiceInfo {
        cx.update(|_, cx| {
            page.read(cx)
                .services
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .clone()
        })
    }

    fn control(page: &Entity<ServicesPage>, name: &str, start: bool, cx: &mut VisualTestContext) {
        cx.update(|_, cx| page.update(cx, |p, cx| p.control(name.into(), start, cx)));
        cx.run_until_parked();
    }

    fn toasts(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len())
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
    fn filters_and_rows() {
        let f = op_win::services::FakeServices::with_fixture();
        let mut all = op_win::services::ServiceRead::list(&f).unwrap();
        merge_config(&mut all, op_win::services::ServiceRead::config(&f).unwrap());
        let v = visible(&all, "", StateFilter::All);
        assert_eq!(v.len(), 6);
        assert!(
            v.windows(2)
                .all(|w| w[0].display_name.to_lowercase() <= w[1].display_name.to_lowercase())
        );
        assert_eq!(visible(&all, "", StateFilter::Running).len(), 3);
        assert_eq!(visible(&all, "", StateFilter::Stopped).len(), 3);
        assert_eq!(visible(&all, "contoso", StateFilter::Running).len(), 2);
        assert_eq!(visible(&all, "contoso", StateFilter::Stopped).len(), 0);
        let rows = rows_for(&v, true);
        assert_eq!(rows[0][0], Cell::text("Contoso Base Service"));
        assert_eq!(rows[0][2], Cell::text("Running"));
        assert_eq!(rows[0][3], Cell::text("Automatic"));
        // Before the configuration arrives the start type column says so.
        let mut bare = v.clone();
        bare[0].start = None;
        assert_eq!(rows_for(&bare, false)[0][3], Cell::text("…"));
        assert_eq!(rows_for(&bare, true)[0][3], Cell::text("-"));
    }

    #[test]
    fn list_then_config_arrive() {
        let (mut cx, _) = setup("svc-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.list_state, Load::Ready);
            assert!(p.config_loaded);
            assert_eq!(p.shown.len(), 6);
        });
        assert_eq!(
            svc(&page, "FabrikamSync", cx).start,
            Some(StartMode::AutoDelayed)
        );
        assert_eq!(svc(&page, "ContosoUi", cx).dependencies, ["ContosoBase"]);
    }

    #[test]
    fn a_failed_read_is_an_error_state() {
        let (mut cx, _) = setup("svc-fail", None, None);
        fakes().services.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(matches!(p.list_state, Load::Failed(_)));
            assert!(p.shown.is_empty());
        });
    }

    #[test]
    fn the_filters_narrow_the_table() {
        let (mut cx, _) = setup("svc-filter", None, None);
        let (page, cx) = open(&mut cx);
        let filter = cx.update(|_, cx| page.read(cx).filter.clone());
        cx.update(|_, cx| filter.update(cx, |f, cx| f.set_text("contoso", cx)));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(page.read(cx).shown.len(), 2));
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.state_filter = StateFilter::Stopped;
                p.rebuild(cx);
            })
        });
        cx.update(|_, cx| assert_eq!(page.read(cx).shown.len(), 0));
    }

    #[test]
    fn start_and_stop_a_service_the_user_controls_with_undo() {
        let (mut cx, _) = setup("svc-start", None, None);
        let (page, cx) = open(&mut cx);
        control(&page, "LitwarePrint", true, cx);
        assert_eq!(svc(&page, "LitwarePrint", cx).state, ServiceState::Running);
        assert_eq!(
            fakes().services.get("LitwarePrint").unwrap().state,
            ServiceState::Running
        );
        assert_eq!(journal_len(cx), 1);
        // Undo stops it again and the page reloads.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            fakes().services.get("LitwarePrint").unwrap().state,
            ServiceState::Stopped
        );
        assert_eq!(svc(&page, "LitwarePrint", cx).state, ServiceState::Stopped);
    }

    #[test]
    fn services_the_user_cannot_control_report_needs_administrator() {
        let (mut cx, _) = setup("svc-admin", None, None);
        let (page, cx) = open(&mut cx);
        control(&page, "FabrikamSync", true, cx);
        assert_eq!(svc(&page, "FabrikamSync", cx).state, ServiceState::Stopped);
        assert_eq!(journal_len(cx), 0);
        assert_eq!(toasts(cx), 1);
        // With the helper connected the same click works.
        fakes().set_admin(true);
        control(&page, "FabrikamSync", true, cx);
        assert_eq!(svc(&page, "FabrikamSync", cx).state, ServiceState::Running);
        assert_eq!(journal_len(cx), 1);
    }

    #[test]
    fn stopping_a_service_with_running_dependents_is_refused() {
        let (mut cx, _) = setup("svc-deps", None, None);
        fakes().set_admin(true);
        let (page, cx) = open(&mut cx);
        control(&page, "ContosoBase", false, cx);
        assert_eq!(svc(&page, "ContosoBase", cx).state, ServiceState::Running);
        assert_eq!(journal_len(cx), 0);
        assert_eq!(toasts(cx), 1);
        control(&page, "ContosoUi", false, cx);
        control(&page, "ContosoBase", false, cx);
        assert_eq!(svc(&page, "ContosoBase", cx).state, ServiceState::Stopped);
        assert_eq!(journal_len(cx), 2);
    }

    #[test]
    fn core_services_are_never_stopped() {
        let (mut cx, _) = setup("svc-core", None, None);
        fakes().set_admin(true);
        let (page, cx) = open(&mut cx);
        control(&page, "RpcSs", false, cx);
        assert_eq!(svc(&page, "RpcSs", cx).state, ServiceState::Running);
        assert!(fakes().services.admin_requests().is_empty());
    }

    #[test]
    fn start_type_changes_need_the_helper_and_undo() {
        let (mut cx, _) = setup("svc-start-type", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_start("LitwarePrint".into(), StartMode::Disabled, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(
            svc(&page, "LitwarePrint", cx).start,
            Some(StartMode::Manual)
        );
        assert_eq!(toasts(cx), 1);
        fakes().set_admin(true);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_start("LitwarePrint".into(), StartMode::Disabled, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(
            svc(&page, "LitwarePrint", cx).start,
            Some(StartMode::Disabled)
        );
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            fakes().services.get("LitwarePrint").unwrap().start,
            Some(StartMode::Manual)
        );
    }

    #[test]
    fn the_page_renders_with_a_selection() {
        let (mut cx, _) = setup("svc-render", None, None);
        let (page, cx) = open(&mut cx);
        let table = cx.update(|_, cx| page.read(cx).table.clone());
        cx.update(|window, cx| {
            let h = gpui::Focusable::focus_handle(table.read(cx), cx);
            window.focus(&h, cx);
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                page.read(cx).selected(cx).unwrap().display_name,
                "Contoso Base Service"
            );
        });
        fakes().set_admin(true);
        cx.update(|_, cx| page.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
    }

    // ---- the helper's replies (scripted helper) --------------------------

    use crate::helper::channels::HelperAdmin;
    use crate::helper::testing::{Recorded, Scripted, os, recorded};
    use crate::state::shown_toasts;
    use op_proto::{HelperError, Request, os_code};
    use op_win::services::{FakeServices, ServiceWrite, StartMode as Mode};
    use op_win::startup::{AdminChannel, AdminRequest, WriteError};

    /// Reads from the fake; every write goes to the helper as the real
    /// service code sends it (with the state it read as the expected one).
    struct ViaHelper {
        fake: FakeServices,
        admin: HelperAdmin,
    }

    impl ViaHelper {
        fn submit(&self, req: AdminRequest) -> Result<(), WriteError> {
            self.admin
                .submit(&req)
                .map_err(|e| WriteError::from_admin(&req, e))
        }
    }

    impl ServiceWrite for ViaHelper {
        fn start(&self, name: &str) -> Result<ServiceState, WriteError> {
            let state = self.fake.get(name).unwrap().state;
            self.submit(AdminRequest::StartService {
                name: name.into(),
                expected_state: state,
            })?;
            Ok(self.fake.get(name).unwrap().state)
        }
        fn stop(&self, name: &str) -> Result<ServiceState, WriteError> {
            let state = self.fake.get(name).unwrap().state;
            self.submit(AdminRequest::StopService {
                name: name.into(),
                expected_state: state,
            })?;
            Ok(self.fake.get(name).unwrap().state)
        }
        fn set_start(&self, name: &str, mode: Mode) -> Result<Mode, WriteError> {
            let previous = self.fake.get(name).unwrap().start.unwrap();
            self.submit(AdminRequest::SetServiceStart {
                name: name.into(),
                start: mode,
                expected_current: previous,
            })?;
            Ok(previous)
        }
    }

    const SYNC: &str = "FabrikamSync";

    /// The page's writes go to a scripted helper whose answers see the fake.
    fn with_answer(
        answer: impl Fn(&FakeServices, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, TestAppContext) {
        let (mut cx, _) = setup("services-replies", None, None);
        let f = fakes();
        f.set_admin(true);
        let shared = f.services.clone();
        let h = Scripted::new(move |r| answer(&shared, r));
        *f.services_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.services.clone(),
            admin: HelperAdmin(h.session()),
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

    /// The fake starts the service, as if Windows did.
    fn lands(fake: &FakeServices) {
        ServiceWrite::start(fake, SYNC).unwrap();
    }

    #[test]
    fn a_start_that_was_not_confirmed_shows_what_windows_says_now() {
        let (_h, mut cx) = with_answer(|fake, _| {
            lands(fake);
            Err(os(os_code::UNCONFIRMED))
        });
        let (page, cx) = open(&mut cx);
        let before = journal_count(cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.control(SYNC.into(), true, cx)));
        page.read_with(cx, |p, _| {
            assert_eq!(p.busy.as_deref(), Some(SYNC), "waiting")
        });
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("could not be confirmed"),
            "{}",
            last_toast(cx)
        );
        // History has it, marked as not confirmed, with an Undo that goes
        // to the helper by the record the reply named.
        assert_eq!(
            recorded(cx),
            vec![Recorded {
                description: "Started Fabrikam Sync (sent to Windows, not confirmed when it \
                              was made)"
                    .into(),
                undoable: true,
                ids: vec![crate::helper::testing::RECORD],
            }]
        );
        assert!(journal_count(cx) > before, "History refreshed");
        assert!(
            svc(&page, SYNC, cx).state.is_active(),
            "re-read: it is running"
        );
        page.read_with(cx, |p, _| assert!(p.busy.is_none()));
    }

    #[test]
    fn a_service_wait_that_ran_out_may_still_finish() {
        let (_h, mut cx) = with_answer(|_, _| {
            Err(HelperError::TimedOut {
                last_seen: op_proto::Snapshot::ServiceState(op_proto::ServiceState::StartPending),
                record: op_proto::WriteRecord::Unknown { journal_id: 1 },
            })
        });
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        let t = last_toast(cx);
        assert!(
            t.contains("may still finish") && !t.contains("nothing was changed"),
            "{t}"
        );
    }

    #[test]
    fn start_type_replies_rollback_restart_and_reason() {
        let (h, mut cx) = with_answer(|_, _| Err(os(os_code::ROLLBACK_FAILED)));
        let (page, cx) = open(&mut cx);
        let set = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| p.set_start(SYNC.into(), Mode::Disabled, cx))
            });
            cx.run_until_parked();
        };
        set(cx);
        assert!(last_toast(cx).contains("could not be put back"));
        h.answer(|_| Err(os(os_code::RESTART_REQUIRED)));
        set(cx);
        let t = last_toast(cx);
        assert!(
            t.contains("takes effect after a restart") && !t.contains("Could not"),
            "{t}"
        );
        h.answer(|_| {
            Err(HelperError::policy(
                "running services depend on it: Contoso Interface",
            ))
        });
        set(cx);
        assert_eq!(
            last_toast(cx),
            "Running services depend on it: Contoso Interface."
        );
        // The failed rollback and the restart are in History; the refusal
        // changed nothing and is not.
        let r = recorded(cx);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(r[0].description.contains("after a restart"));
        assert!(r[1].description.contains("could not be put back"));
        assert!(
            r.iter()
                .all(|e| (e.ids == [crate::helper::testing::RECORD]) && e.undoable)
        );
        assert!(
            h.requests()
                .iter()
                .all(|r| matches!(r, Request::SetServiceStartType { .. }))
        );
    }

    #[test]
    fn an_unknown_start_is_undone_and_redone_by_its_record() {
        use crate::helper::testing::{RECORD, undone};
        use op_proto::refusal::NOT_YET;
        let (h, mut cx) = with_answer(|fake, r| match r {
            // The helper settles the record: not yet while the service
            // reads as before, else it undoes it.
            Request::UndoMachineChange { journal_id: RECORD } => {
                if fake.get(SYNC).unwrap().state.is_active() {
                    ServiceWrite::stop(fake, SYNC).unwrap();
                    Ok(undone(RECORD))
                } else {
                    Err(HelperError::policy(NOT_YET))
                }
            }
            Request::RedoMachineChange { journal_id: RECORD } => {
                lands(fake);
                Ok(undone(RECORD + 1000))
            }
            _ => Err(os(os_code::RESTART_REQUIRED)),
        });
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        let r = recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(r[0].ids == [RECORD] && r[0].undoable && r[0].description.contains("restart"));
        assert!(!svc(&page, SYNC, cx).state.is_active(), "not running yet");

        // Not in effect yet: the helper writes nothing and says why, calmly.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            h.requests().last(),
            Some(&Request::UndoMachineChange { journal_id: RECORD })
        );
        let t = last_toast(cx);
        assert!(
            t.starts_with("Not undone yet:") && t.contains("restart"),
            "{t}"
        );
        assert!(recorded(cx)[0].undoable, "still offered");
        assert!(!fakes().services.get(SYNC).unwrap().state.is_active());

        // After the restart it runs: Undo settles the record and stops it.
        lands(&fakes().services);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(!fakes().services.get(SYNC).unwrap().state.is_active());
        assert!(last_toast(cx).starts_with("Undone:"), "{}", last_toast(cx));
        assert!(!recorded(cx)[0].undoable, "undone");

        // Redo goes by the same record.
        cx.update(|_, cx| crate::state::redo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            h.requests().last(),
            Some(&Request::RedoMachineChange { journal_id: RECORD })
        );
        assert!(fakes().services.get(SYNC).unwrap().state.is_active());
        assert!(last_toast(cx).starts_with("Redone:"), "{}", last_toast(cx));
        assert!(recorded(cx)[0].undoable, "applied again");
    }

    #[test]
    fn a_conflict_re_reads_the_service() {
        let (_h, mut cx) = with_answer(|fake, _| {
            // Someone else started it meanwhile.
            lands(fake);
            Err(HelperError::Conflict {
                actual: op_proto::Snapshot::ServiceState(op_proto::ServiceState::Running),
            })
        });
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        assert!(last_toast(cx).contains("now shows what is set"));
        assert!(svc(&page, SYNC, cx).state.is_active(), "re-read: running");
        assert!(recorded(cx).is_empty());
    }

    #[test]
    fn an_error_code_part_way_re_reads_and_is_kept_in_history() {
        let (_h, mut cx) = with_answer(|fake, _| {
            lands(fake);
            Err(os(5))
        });
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        assert!(last_toast(cx).contains("may have been made in part"));
        assert!(svc(&page, SYNC, cx).state.is_active(), "re-read");
        let r = recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(
            (r[0].ids == [crate::helper::testing::RECORD])
                && r[0].description.contains("made in part")
        );
    }

    #[test]
    fn an_error_code_that_changed_nothing_is_a_plain_refusal() {
        // Windows refuses to start a disabled service: nothing moved.
        let (_h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::aborted(1058)));
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        let t = last_toast(cx);
        assert!(
            t.contains("error 1058") && t.contains("nothing was changed"),
            "{t}"
        );
        assert!(!svc(&page, SYNC, cx).state.is_active());
        assert!(recorded(cx).is_empty(), "no History entry for nothing");
    }

    #[test]
    fn an_error_with_no_record_is_a_plain_refusal() {
        // Refused before the write began: no record, nothing moved.
        let (_h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::not_recorded(1058)));
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        let t = last_toast(cx);
        assert!(
            t.contains("error 1058") && t.contains("nothing was changed"),
            "{t}"
        );
        assert!(!svc(&page, SYNC, cx).state.is_active());
        assert!(recorded(cx).is_empty(), "no History entry for nothing");
    }

    #[test]
    fn a_start_type_error_code_is_recorded_only_if_it_moved() {
        let (h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::aborted(5)));
        let (page, cx) = open(&mut cx);
        let set = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| p.set_start(SYNC.into(), Mode::Disabled, cx))
            });
            cx.run_until_parked();
        };
        set(cx);
        assert!(last_toast(cx).contains("nothing was changed"));
        assert!(recorded(cx).is_empty());
        let fake = fakes().services.clone();
        h.answer(move |_| {
            ServiceWrite::set_start(&fake, SYNC, Mode::Disabled).unwrap();
            Err(os(5))
        });
        set(cx);
        assert!(last_toast(cx).contains("made in part"));
        let r = recorded(cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!((r[0].ids == [crate::helper::testing::RECORD]) && r[0].undoable);
    }

    #[test]
    fn a_change_that_has_not_taken_effect_can_be_dismissed() {
        use crate::helper::testing::{RECORD, history_rows};
        use crate::pages::history::NOT_TAKEN_EFFECT;
        let (h, mut cx) = with_answer(|_, r| match r {
            Request::UndoMachineChange { .. } => {
                Err(HelperError::policy(op_proto::refusal::NOT_YET))
            }
            _ => Err(os(os_code::RESTART_REQUIRED)),
        });
        let (page, cx) = open(&mut cx);
        control(&page, SYNC, true, cx);
        let row = history_rows(cx)[0].clone();
        assert!(row.can_undo && !row.can_dismiss, "nothing asked yet");

        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        let row = history_rows(cx)[0].clone();
        assert_eq!(row.note.as_deref(), Some(NOT_TAKEN_EFFECT));
        assert!(
            row.can_undo && row.can_dismiss,
            "it may still land, or never"
        );

        let sent = h.requests().len();
        cx.update(|_, cx| crate::helper::dismiss_change(row.key.1, &row.description, cx));
        cx.run_until_parked();
        assert_eq!(h.requests().len(), sent, "nothing sent to the helper");
        let rows = history_rows(cx);
        assert_eq!(rows.len(), 1, "the marker is not listed: {rows:?}");
        let row = &rows[0];
        assert!(!row.can_undo && !row.can_redo && !row.can_dismiss);
        assert!(
            row.detail.ends_with("Not confirmed, dismissed"),
            "{}",
            row.detail
        );
        assert_eq!(recorded(cx).last().unwrap().ids, [RECORD], "kept with it");
    }

    /// Starts the service and leaves the page before the helper answers.
    fn start_then_leave(
        answer: impl Fn(&FakeServices, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, TestAppContext) {
        let (h, mut cx) = with_answer(answer);
        {
            let (page, vcx) = open(&mut cx);
            vcx.update(|_, cx| page.update(cx, |p, cx| p.control(SYNC.into(), true, cx)));
            crate::helper::testing::leave(page, vcx);
        }
        cx.run_until_parked();
        (h, cx)
    }

    #[test]
    fn a_confirmed_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{recorded, undo_newest, undone};
        let (h, mut cx) = start_then_leave(|fake, r| match r {
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            _ => {
                lands(fake);
                Ok(op_proto::Reply::Applied {
                    journal_id: 7,
                    before: op_proto::Snapshot::Enabled(false),
                    after: op_proto::Snapshot::Enabled(true),
                })
            }
        });
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [7], "{r:?}");
        undo_newest(&mut cx);
        assert!(
            h.requests()
                .contains(&Request::UndoMachineChange { journal_id: 7 }),
            "{:?}",
            h.requests()
        );
        assert!(!recorded(&mut cx)[0].undoable, "undone");
    }

    #[test]
    fn an_unknown_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{RECORD, newest_toast, recorded};
        let (_h, mut cx) = start_then_leave(|_, _| Err(os(os_code::UNCONFIRMED)));
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [RECORD], "{r:?}");
        assert!(newest_toast(&mut cx).contains("could not be confirmed"));
    }

    #[test]
    fn a_refusal_after_the_page_was_left_records_nothing() {
        use crate::helper::testing::{aborted, newest_toast, not_recorded, recorded};
        for e in [aborted(5), not_recorded(5)] {
            let (_h, mut cx) = start_then_leave(move |_, _| Err(e.clone()));
            assert!(recorded(&mut cx).is_empty());
            assert!(newest_toast(&mut cx).contains("nothing was changed"));
        }
    }

    /// An unconfirmed start, then Undo from History answered with `undo`.
    fn undo_answered(
        undo: impl Fn() -> HelperError + Send + Sync + 'static,
    ) -> crate::pages::history::EntryRow {
        use crate::helper::testing::{history_rows, undo_newest};
        let (_h, mut cx) = with_answer(move |_, r| match r {
            Request::UndoMachineChange { .. } => Err(undo()),
            _ => Err(os(os_code::UNCONFIRMED)),
        });
        {
            let (page, vcx) = open(&mut cx);
            control(&page, SYNC, true, vcx);
        }
        undo_newest(&mut cx);
        history_rows(&mut cx)[0].clone()
    }

    #[test]
    fn history_reads_the_helper_answers_as_the_file_journal_keeps_them() {
        // "Not undone yet" (its text also says "after a restart"): nothing
        // was sent, so not "was sent".
        let row = undo_answered(|| HelperError::policy(op_proto::refusal::UNDO_NOT_YET));
        let note = row.note.unwrap();
        assert!(note.starts_with("Not undone yet:"), "{note}");
        assert!(!note.contains("could not apply"), "{note}");
        // A refusal whose sentence ends "nothing was changed" is not a
        // conflict.
        let row = undo_answered(|| HelperError::invalid("journal_id", "out of range"));
        let note = row.note.unwrap();
        assert!(
            note.starts_with("The last undo failed: The request"),
            "{note}"
        );
        assert!(!row.can_dismiss);
    }

    #[test]
    fn an_undo_whose_target_is_gone_can_be_dismissed() {
        let row = undo_answered(|| HelperError::not_found("journal entry"));
        assert!(row.can_undo && row.can_dismiss, "{row:?}");
        let note = row.note.unwrap();
        assert!(
            note.starts_with("Nothing to undo while it is missing:"),
            "{note}"
        );
    }

    #[test]
    fn a_change_that_was_never_applied_is_undone_with_nothing_to_put_back() {
        let row = undo_answered(|| HelperError::policy(op_proto::refusal::NEVER_APPLIED));
        assert!(!row.can_undo && !row.can_dismiss, "{row:?}");
        assert!(row.detail.ends_with("Undone"), "{row:?}");
    }

    #[test]
    fn a_redo_that_waits_says_not_redone_yet() {
        use crate::helper::testing::{
            history_rows, newest_toast, redo_newest, undo_newest, undone,
        };
        let (_h, mut cx) = with_answer(|_, r| match r {
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            Request::RedoMachineChange { .. } => {
                Err(HelperError::policy(op_proto::refusal::UNDO_NOT_YET))
            }
            _ => Err(os(os_code::UNCONFIRMED)),
        });
        {
            let (page, vcx) = open(&mut cx);
            control(&page, SYNC, true, vcx);
        }
        undo_newest(&mut cx);
        redo_newest(&mut cx);
        let t = newest_toast(&mut cx);
        assert!(t.starts_with("Not redone yet:"), "{t}");
        let note = history_rows(&mut cx)[0].note.clone().unwrap();
        assert!(note.starts_with("Not redone yet:"), "{note}");
    }
}
