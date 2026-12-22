//! Startup apps: one list across every source (Run keys, Startup folders,
//! sign-in scheduled tasks, Store apps' startup tasks, policy entries) with
//! a toggle per entry. Disabling is one click and an Undo toast. Entries
//! only an administrator can change say so; Store apps' tasks link to
//! Windows Settings, because Windows has no supported way to change them
//! from another program.

use super::{AppsBackend, CAT, Load, STARTUP_AREA, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, record_change_ids};
use gpui::{
    AnyView, App, AppContext, Context, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*,
};
use op_core::{ChangeOp, NewChange, PageId, Scope, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, SettingRow, Toggle, section_header};
use op_ui::icons;
use op_win::startup::{Access, ReadOnlyReason, StartupId, StartupItem, WriteError};

const ID: PageId = PageId::new("apps.startup");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Startup apps",
    description: "Everything that starts when you sign in, with a switch for each",
    category: CAT,
    icon: icons::PLAY,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "apps.startup.toggle",
        "Turn startup apps on or off",
        "Stop an app from starting when you sign in",
        &[
            "autorun",
            "boot",
            "login",
            "sign in",
            "run at startup",
            "disable startup",
            "msconfig",
            "task manager startup",
            "slow startup",
        ],
        CAT,
        SettingTarget::anchor(ID, "list"),
    )
    .replacing(&["ms.startupapps"]),
    SettingEntry::new(
        "apps.startup.tasks",
        "Scheduled tasks that run at sign-in",
        "Tasks Task Manager does not list in its Startup tab",
        &["task scheduler", "logon", "scheduled task", "taskschd"],
        CAT,
        SettingTarget::anchor(ID, "list"),
    ),
    SettingEntry::new(
        "apps.startup.folder",
        "Startup folder",
        "Shortcuts in your Startup folder and the all-users one",
        &["shell:startup", "shortcuts", "run key"],
        CAT,
        SettingTarget::anchor(ID, "list"),
    ),
];

const ANCHORS: &[(&str, usize)] = &[("list", 1)];

const WINDOWS_STARTUP_PAGE: &str = "ms-settings:startupapps";

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| StartupPage::new(anchor, window, cx)).into()
}

/// The groups the list is split into, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Yours,
    AllUsers,
    Tasks,
    Store,
    Policy,
}

impl Group {
    const ALL: [Group; 5] = [
        Group::Yours,
        Group::AllUsers,
        Group::Tasks,
        Group::Store,
        Group::Policy,
    ];

    fn of(item: &StartupItem) -> Group {
        match (&item.id, item.access) {
            (StartupId::Task { .. }, _) => Group::Tasks,
            (_, Access::User) => Group::Yours,
            (_, Access::NeedsAdmin) => Group::AllUsers,
            (_, Access::ReadOnly(ReadOnlyReason::Packaged)) => Group::Store,
            (_, Access::ReadOnly(ReadOnlyReason::Policy)) => Group::Policy,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Group::Yours => "Your startup apps",
            Group::AllUsers => "All users (changing these needs administrator)",
            Group::Tasks => "Scheduled at sign-in (changing these needs administrator)",
            Group::Store => "Store apps (change these in Windows Settings)",
            Group::Policy => "Set by policy",
        }
    }
}

/// Splits items into display groups, keeping each group's order.
fn grouped(items: &[StartupItem]) -> Vec<(Group, Vec<&StartupItem>)> {
    Group::ALL
        .into_iter()
        .filter_map(|g| {
            let v: Vec<&StartupItem> = items.iter().filter(|i| Group::of(i) == g).collect();
            (!v.is_empty()).then_some((g, v))
        })
        .collect()
}

/// The journal sentence for a toggle.
fn change_text(name: &str, enabled: bool) -> String {
    if enabled {
        format!("Turned on startup for {name}")
    } else {
        format!("Turned off startup for {name}")
    }
}

pub struct StartupPage {
    scroll: ScrollHandle,
    backend: AppsBackend,
    fast: Vec<StartupItem>,
    tasks: Vec<StartupItem>,
    fast_state: Load,
    tasks_state: Load,
    generation: u64,
    undo_seen: u64,
    /// Keys of entries whose change is with Windows: their switch waits.
    pending: Vec<String>,
    _subs: Vec<Subscription>,
}

impl StartupPage {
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
        let mut page = StartupPage {
            scroll,
            backend: current_backend(),
            fast: Vec::new(),
            tasks: Vec::new(),
            fast_state: Load::Loading,
            tasks_state: Load::Loading,
            generation: 0,
            undo_seen,
            pending: Vec::new(),
            _subs: subs,
        };
        page.load(cx);
        page
    }

    /// Reads the quick sources and the slower Task Scheduler separately, so
    /// the list paints with the registry entries first.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.fast_state = Load::Loading;
        self.tasks_state = Load::Loading;
        let read = self.backend.startup_read.clone();
        let fast = {
            let read = read.clone();
            cx.background_executor()
                .spawn(async move { read.list_fast() })
        };
        let tasks = cx
            .background_executor()
            .spawn(async move { read.list_tasks() });
        cx.spawn(async move |this, cx| {
            let result = fast.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.fast = v;
                        p.fast_state = Load::Ready;
                    }
                    Err(e) => p.fast_state = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = tasks.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.tasks = v;
                        p.tasks_state = Load::Ready;
                    }
                    Err(e) => p.tasks_state = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn all_items(&self) -> Vec<StartupItem> {
        let mut all: Vec<StartupItem> =
            self.fast.iter().chain(self.tasks.iter()).cloned().collect();
        all.sort_by_cached_key(|i| (i.name.to_lowercase(), i.id.to_key()));
        all
    }

    fn set_local(&mut self, id: &StartupId, enabled: bool) {
        for i in self.fast.iter_mut().chain(self.tasks.iter_mut()) {
            if &i.id == id {
                i.enabled = enabled;
            }
        }
    }

    /// Turns an entry on or off: the switch moves at once, the write runs
    /// off the UI thread, and a reversible change goes in the journal (the
    /// toast offers Undo). A refusal puts the switch back and says why.
    fn set_enabled(&mut self, id: StartupId, enabled: bool, cx: &mut Context<Self>) {
        let Some(item) = self.all_items().into_iter().find(|i| i.id == id) else {
            return;
        };
        if item.enabled == enabled || self.pending.contains(&id.to_key()) {
            return;
        }
        self.pending.push(id.to_key());
        self.set_local(&id, enabled);
        cx.notify();
        let write = self.backend.startup_write.clone();
        let read = self.backend.startup_read.clone();
        let write_id = id.clone();
        let task = cx.background_executor().spawn(async move {
            // The helper's record says whether anything changed; only a
            // lost helper names none, and then this read before and after
            // decides whether History lists it.
            crate::helper::capture_write_probed(
                || read.state(&write_id).ok(),
                || write.set_enabled(&write_id, enabled),
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let key = item.id.to_key();
            let id = item.id.clone();
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| record_toggle(item, enabled, result, receipt, cx);
            crate::helper::finish_write(&this, cx, journal, |p, ok, cx| {
                p.pending.retain(|k| *k != key);
                if !ok {
                    // Until the read below answers, show the switch as it
                    // was; then show what Windows reads now (it may have
                    // changed after all, or changed since: a conflict).
                    p.set_local(&id, !enabled);
                    p.load(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// The journal side of a startup switch's answer: the entry, the toast and
/// History. True when the switch is now as the owner set it.
fn record_toggle(
    item: StartupItem,
    enabled: bool,
    result: Result<op_win::startup::StartupToggle, WriteError>,
    receipt: crate::helper::Receipt,
    cx: &mut App,
) -> bool {
    match result {
        Ok(t) => {
            let scope = match item.access {
                Access::User => Scope::User,
                _ => Scope::Machine,
            };
            record_change_ids(
                NewChange::reversible(
                    change_text(&item.name, enabled),
                    vec![ChangeOp {
                        area: STARTUP_AREA.into(),
                        key: item.id.to_key(),
                        scope,
                        before: t.before.to_value(),
                        after: t.after.to_value(),
                    }],
                ),
                &receipt.ids,
                cx,
            );
            true
        }
        Err(e) => {
            crate::helper::report_failure(
                &receipt,
                || match &e {
                    WriteError::NeedsAdmin(_) => format!(
                        "{} can only be changed by an administrator. Not changed.",
                        item.name
                    ),
                    other => format!("Could not change {}: {other}", item.name),
                },
                cx,
            );
            // A machine entry the helper answered "may have changed": a
            // History entry whose Undo goes to the helper by its record.
            // The startup-approved bytes are op-win's own encoding, so
            // the entry names the setting (op-win's key for it), not the
            // bytes. Per-user entries never reach the helper and are not
            // recorded here.
            crate::helper::record_unsettled(
                &change_text(&item.name, enabled),
                crate::helper::setting_ops(STARTUP_AREA, [item.id.to_key()]),
                STARTUP_AREA,
                crate::helper::Undo::ByRecord,
                &receipt,
                cx,
            );
            false
        }
    }
}

impl StartupPage {
    fn row(&self, item: &StartupItem, cx: &mut Context<Self>) -> SettingRow {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let key = item.id.to_key();
        let status = crate::helper::admin_status(cx).narrowed(self.backend.admin_available());
        let admin = status.usable;
        let muted = |text: &'static str| {
            div()
                .text_size(t.font.caption)
                .text_color(t.colors.text_muted)
                .child(text)
        };
        let toggle = |disabled: bool| {
            let id = item.id.clone();
            let this = this.clone();
            Toggle::new(
                SharedString::from(format!("startup-toggle-{key}")),
                item.enabled,
                SharedString::from(format!("{} starts at sign-in", item.name)),
            )
            .disabled(disabled)
            .on_change(move |on, _, cx| {
                let id = id.clone();
                this.update(cx, |p, cx| p.set_enabled(id, on, cx)).ok();
            })
        };
        let waiting = self.pending.contains(&key);
        let control = match item.access {
            Access::User => div().child(toggle(waiting)),
            Access::NeedsAdmin if admin && waiting => div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(muted("Applying\u{2026}"))
                .child(toggle(true)),
            Access::NeedsAdmin if admin => div().child(toggle(false)),
            Access::NeedsAdmin => div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(muted(status.label_or_default()))
                .child(toggle(true)),
            Access::ReadOnly(ReadOnlyReason::Packaged) => div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(muted(if item.enabled {
                    "On, managed in Windows Settings"
                } else {
                    "Off, managed in Windows Settings"
                })),
            Access::ReadOnly(ReadOnlyReason::Policy) => {
                div().child(muted("Enforced by your organisation"))
            }
        };
        SettingRow::new(SharedString::from(item.name.clone()))
            .id(SharedString::from(format!("startup-{key}")))
            .description(SharedString::from(format!(
                "{} · {}",
                item.source.label(),
                item.command
            )))
            // Command lines vary a lot in length: one line each, so the
            // rows are one height.
            .one_line()
            .control(control)
    }
}

impl Render for StartupPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let items = self.all_items();
        let on = items.iter().filter(|i| i.enabled).count();

        let status: SharedString = match (&self.fast_state, &self.tasks_state) {
            (Load::Loading, _) => "Reading startup entries…".into(),
            (_, Load::Loading) => {
                format!("{} entries · reading scheduled tasks…", items.len()).into()
            }
            _ if items.is_empty() => "No startup entries were found.".into(),
            _ => format!("{} entries, {on} turned on", items.len()).into(),
        };
        let mut errors = Vec::new();
        if let Load::Failed(e) = &self.fast_state {
            errors.push(format!("Startup entries could not be read: {e}"));
        }
        if let Load::Failed(e) = &self.tasks_state {
            errors.push(format!("Scheduled tasks could not be read: {e}"));
        }
        // Refresh and the Windows page sit in the title row, as on the
        // other pages; the counter is a quiet line above the groups.
        let actions = div()
            .flex()
            .items_center()
            .gap(t.spacing.s)
            .child({
                let this = this.clone();
                Button::new("startup-refresh", "Refresh")
                    .icon(icons::REFRESH)
                    .subtle()
                    .on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| p.load(cx)).ok();
                    })
            })
            .child(
                Button::new("startup-open-windows", "Open in Windows")
                    .icon(icons::OPEN_EXTERNAL)
                    .subtle()
                    .on_click(|_, _, cx| open_settings(WINDOWS_STARTUP_PAGE, cx)),
            );
        let top = div()
            .text_size(t.font.caption)
            .text_color(t.colors.text_muted)
            .child(status);

        let mut list = div().flex().flex_col().gap(t.spacing.s).child(top);
        for e in errors {
            list = list.child(div().text_color(t.colors.warning).child(e));
        }
        for (group, members) in grouped(&items) {
            let mut card = Card::new().id(SharedString::from(format!("card-{group:?}")));
            for item in members {
                card = card.child(self.row(item, cx));
            }
            list = list
                .child(section_header(group.title(), cx).pb_0())
                .child(card);
        }

        scaffold::body(
            "startup-page",
            &self.scroll,
            vec![
                scaffold::header_with_actions(
                    "Startup apps",
                    Some("Turn off what you do not need at sign-in. Changes apply at once and can be undone."),
                    actions,
                    cx,
                )
                .into_any_element(),
                list.into_any_element(),
            ],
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
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use op_win::startup::{RegView, Scope as WinScope, approved_enabled};

    fn open(cx: &mut TestAppContext) -> (Entity<StartupPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| StartupPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn user(name: &str) -> StartupId {
        StartupId::Run {
            scope: WinScope::User,
            view: RegView::Native,
            name: name.into(),
        }
    }

    fn enabled(page: &Entity<StartupPage>, id: &StartupId, cx: &mut VisualTestContext) -> bool {
        cx.update(|_, cx| {
            page.read(cx)
                .all_items()
                .iter()
                .find(|i| &i.id == id)
                .unwrap()
                .enabled
        })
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
    fn items_are_grouped_by_who_can_change_them() {
        let f = op_win::startup::FakeStartup::with_fixture();
        let mut all = op_win::startup::StartupRead::list_fast(&f).unwrap();
        all.extend(op_win::startup::StartupRead::list_tasks(&f).unwrap());
        let groups = grouped(&all);
        let titles: Vec<_> = groups.iter().map(|(g, v)| (*g, v.len())).collect();
        assert_eq!(
            titles,
            [
                (Group::Yours, 3),    // two Run values and a Startup-folder shortcut
                (Group::AllUsers, 2), // machine Run and Run32
                (Group::Tasks, 1),
                (Group::Store, 1),
                (Group::Policy, 1)
            ]
        );
        assert_eq!(change_text("X", false), "Turned off startup for X");
        assert_eq!(change_text("X", true), "Turned on startup for X");
    }

    #[test]
    fn list_fills_in_from_both_sources() {
        let (mut cx, _) = setup("startup-list", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.fast_state, Load::Ready);
            assert_eq!(p.tasks_state, Load::Ready);
            // 7 registry/folder/policy/packaged entries + 1 task.
            assert_eq!(p.all_items().len(), 8);
        });
        assert!(
            !enabled(&page, &user("Fabrikam Updater"), cx),
            "already off"
        );
        assert!(enabled(&page, &user("Contoso Sync"), cx));
    }

    #[test]
    fn a_read_failure_shows_an_error_state() {
        let (mut cx, _) = setup("startup-fail", None, None);
        fakes().startup.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(matches!(p.fast_state, Load::Failed(_)));
            assert!(matches!(p.tasks_state, Load::Failed(_)));
            assert!(p.all_items().is_empty());
        });
    }

    #[test]
    fn turning_off_a_user_entry_is_one_step_with_undo() {
        let (mut cx, _) = setup("startup-toggle", None, None);
        let (page, cx) = open(&mut cx);
        let id = user("Contoso Sync");
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(id.clone(), false, cx)));
        // The switch moves before the write finishes.
        assert!(!enabled(&page, &id, cx));
        cx.run_until_parked();
        let f = fakes();
        let written = f.startup.approved_value(&id).expect("a record was written");
        assert!(!approved_enabled(Some(&written)));
        assert_eq!(journal_len(cx), 1);
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1, "the Undo toast");

        // Undo through the journal restores the exact prior state.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.startup.approved_value(&id), None);
        assert!(enabled(&page, &id, cx), "the page reloads after an undo");
    }

    #[test]
    fn turning_a_disabled_entry_back_on_restores_on_undo() {
        let (mut cx, _) = setup("startup-reenable", None, None);
        let (page, cx) = open(&mut cx);
        let id = user("Fabrikam Updater");
        let f = fakes();
        let original = f.startup.approved_value(&id).unwrap();
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(id.clone(), true, cx)));
        cx.run_until_parked();
        assert!(approved_enabled(f.startup.approved_value(&id).as_deref()));
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.startup.approved_value(&id), Some(original));
    }

    #[test]
    fn machine_entries_are_refused_without_the_helper_and_switch_back() {
        let (mut cx, _) = setup("startup-admin", None, None);
        let (page, cx) = open(&mut cx);
        let id = StartupId::Run {
            scope: WinScope::Machine,
            view: RegView::Native,
            name: "Northwind Agent".into(),
        };
        assert!(enabled(&page, &id, cx));
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(id.clone(), false, cx)));
        cx.run_until_parked();
        assert!(enabled(&page, &id, cx), "put back after the refusal");
        assert_eq!(journal_len(cx), 0, "nothing changed, nothing journalled");
        assert_eq!(fakes().startup.approved_value(&id), None);
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1, "the user is told why");
    }

    #[test]
    fn machine_entries_work_once_the_helper_is_connected() {
        let (mut cx, _) = setup("startup-admin-ok", None, None);
        let f = fakes();
        f.set_admin(true);
        let (page, cx) = open(&mut cx);
        let id = StartupId::Run {
            scope: WinScope::Machine,
            view: RegView::Native,
            name: "Northwind Agent".into(),
        };
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(id.clone(), false, cx)));
        cx.run_until_parked();
        assert!(!enabled(&page, &id, cx));
        assert_eq!(f.startup.admin_requests().len(), 1);
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(enabled(&page, &id, cx));
        assert_eq!(f.startup.admin_requests().len(), 2);
    }

    #[test]
    fn store_and_policy_entries_cannot_be_toggled() {
        let (mut cx, _) = setup("startup-readonly", None, None);
        let (page, cx) = open(&mut cx);
        let store = StartupId::Packaged {
            family: "Wingtip.Player_8wekyb3d8bbwe".into(),
            task: "PlayerStartup".into(),
        };
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(store.clone(), false, cx)));
        cx.run_until_parked();
        assert!(enabled(&page, &store, cx), "switch restored");
        assert_eq!(journal_len(cx), 0);
    }

    #[test]
    fn a_task_toggle_needs_the_helper() {
        let (mut cx, _) = setup("startup-task", None, None);
        let (page, cx) = open(&mut cx);
        let id = StartupId::Task {
            path: r"\Adventure Works\Backup".into(),
        };
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(id.clone(), false, cx)));
        cx.run_until_parked();
        assert!(enabled(&page, &id, cx));
        assert_eq!(
            fakes().startup.task_enabled(r"\Adventure Works\Backup"),
            Some(true)
        );
    }

    #[test]
    fn the_page_renders() {
        let (mut cx, _) = setup("startup-render", None, None);
        let (_page, cx) = open(&mut cx);
        cx.run_until_parked();
    }

    // ---- the helper's replies (scripted helper) --------------------------

    use crate::helper::channels::HelperAdmin;
    use crate::helper::testing::{Scripted, recorded};
    use op_proto::HelperError;
    use op_win::startup::{
        AdminChannel, AdminRequest, ApprovedList, FakeStartup, StartupState, StartupToggle,
        StartupWrite, WriteError,
    };

    /// Machine Run entries go to the helper as the real code sends them;
    /// the fake makes the change when the helper says it applied.
    struct ViaHelper {
        fake: FakeStartup,
        admin: HelperAdmin,
    }

    impl StartupWrite for ViaHelper {
        fn set_enabled(&self, id: &StartupId, enabled: bool) -> Result<StartupToggle, WriteError> {
            let StartupId::Run { name, .. } = id else {
                return self.fake.set_enabled(id, enabled);
            };
            let req = AdminRequest::SetMachineStartupApproved {
                list: ApprovedList::Run,
                name: name.clone(),
                enabled,
                expected_current: !enabled,
            };
            self.admin
                .submit(&req)
                .map_err(|e| WriteError::from_admin(&req, e))?;
            self.fake.set_enabled(id, enabled)
        }
        fn restore(&self, id: &StartupId, state: &StartupState) -> Result<(), WriteError> {
            self.fake.restore(id, state)
        }
    }

    fn agent() -> StartupId {
        StartupId::Run {
            scope: WinScope::Machine,
            view: RegView::Native,
            name: "Northwind Agent".into(),
        }
    }

    #[test]
    fn a_conflict_shows_what_is_set_now_not_the_old_value() {
        let (mut cx, _) = setup("startup-conflict", None, None);
        let f = fakes();
        f.set_admin(true);
        let shared = f.startup.clone();
        // Someone else turned it off meanwhile: the helper refuses.
        let h = Scripted::new(move |_| {
            shared.set_enabled(&agent(), false).unwrap();
            Err(HelperError::Conflict {
                actual: op_proto::Snapshot::Enabled(false),
            })
        });
        *f.startup_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.startup.clone(),
            admin: HelperAdmin(h.session()),
        }));
        let (page, cx) = open(&mut cx);
        assert!(enabled(&page, &agent(), cx));
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), false, cx)));
        cx.run_until_parked();
        let t = cx.update(|_, cx| crate::state::shown_toasts(cx).last().cloned().unwrap());
        assert!(
            t.contains("changed since") && t.contains("now shows what is set"),
            "{t}"
        );
        assert!(!enabled(&page, &agent(), cx), "re-read: it is off now");
        assert!(recorded(cx).is_empty(), "nothing changed by OxidePanel");
    }

    #[test]
    fn an_unconfirmed_machine_entry_is_re_read_and_kept_in_history() {
        let (mut cx, _) = setup("startup-unconfirmed", None, None);
        let f = fakes();
        f.set_admin(true);
        let shared = f.startup.clone();
        let h = Scripted::new(move |r| match r {
            // The helper settles the record and puts the entry back.
            op_proto::Request::UndoMachineChange { journal_id } => {
                shared.set_enabled(&agent(), true).unwrap();
                Ok(crate::helper::testing::undone(*journal_id))
            }
            _ => {
                shared.set_enabled(&agent(), false).unwrap();
                Err(crate::helper::testing::os(op_proto::os_code::UNCONFIRMED))
            }
        });
        h.serve_history(&mut cx);
        *f.startup_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.startup.clone(),
            admin: HelperAdmin(h.session()),
        }));
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), false, cx)));
        page.read_with(cx, |p, _| assert!(p.pending.contains(&agent().to_key())));
        cx.run_until_parked();
        assert!(!enabled(&page, &agent(), cx), "re-read: it landed");
        let r = recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(r[0].description.contains("not confirmed") && r[0].undoable);
        assert_eq!(r[0].ids, [crate::helper::testing::RECORD]);
        // Undo goes to the helper by that record.
        cx.update(|_, cx| crate::state::undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            h.requests().last(),
            Some(&op_proto::Request::UndoMachineChange {
                journal_id: crate::helper::testing::RECORD
            })
        );
        assert!(enabled(&page, &agent(), cx), "re-read: back on");
        assert!(!recorded(cx)[0].undoable, "undone");
    }

    #[test]
    fn an_error_code_is_recorded_only_if_the_entry_moved() {
        let (mut cx, _) = setup("startup-error-code", None, None);
        let f = fakes();
        f.set_admin(true);
        let h = Scripted::new(|_| Err(crate::helper::testing::aborted(5)));
        *f.startup_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.startup.clone(),
            admin: HelperAdmin(h.session()),
        }));
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), false, cx)));
        cx.run_until_parked();
        let t = cx.update(|_, cx| crate::state::shown_toasts(cx).last().cloned().unwrap());
        assert!(t.contains("nothing was changed"), "{t}");
        assert!(enabled(&page, &agent(), cx));
        assert!(recorded(cx).is_empty());

        let shared = f.startup.clone();
        h.answer(move |_| {
            shared.set_enabled(&agent(), false).unwrap();
            Err(crate::helper::testing::os(5))
        });
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), false, cx)));
        cx.run_until_parked();
        assert!(!enabled(&page, &agent(), cx), "re-read: it moved");
        let r = recorded(cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].description.contains("made in part") && r[0].undoable);
        assert_eq!(r[0].ids, [crate::helper::testing::RECORD]);

        h.answer(|_| Err(crate::helper::testing::not_recorded(5)));
        cx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), true, cx)));
        cx.run_until_parked();
        let t = cx.update(|_, cx| crate::state::shown_toasts(cx).last().cloned().unwrap());
        assert!(t.contains("nothing was changed"), "no record: {t}");
        assert_eq!(recorded(cx).len(), 1, "nothing more recorded");
    }

    /// Turns the machine entry off and leaves the page before the helper
    /// answers.
    fn toggle_then_leave(
        answer: impl Fn(&FakeStartup, &op_proto::Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, TestAppContext) {
        let (mut cx, _) = setup("startup-left", None, None);
        let f = fakes();
        f.set_admin(true);
        let shared = f.startup.clone();
        let h = Scripted::new(move |r| answer(&shared, r));
        h.serve_history(&mut cx);
        *f.startup_write.lock().unwrap() = Some(std::sync::Arc::new(ViaHelper {
            fake: f.startup.clone(),
            admin: HelperAdmin(h.session()),
        }));
        {
            let (page, vcx) = open(&mut cx);
            vcx.update(|_, cx| page.update(cx, |p, cx| p.set_enabled(agent(), false, cx)));
            crate::helper::testing::leave(page, vcx);
        }
        cx.run_until_parked();
        (h, cx)
    }

    #[test]
    fn answers_after_the_page_was_left_reach_history() {
        use crate::helper::testing::{undo_newest, undone};
        // Confirmed: the entry keeps the helper's id, and Undo works.
        let (h, mut cx) = toggle_then_leave(|fake, r| match r {
            op_proto::Request::UndoMachineChange { journal_id } => {
                fake.set_enabled(&agent(), true).unwrap();
                Ok(undone(*journal_id))
            }
            _ => Ok(op_proto::Reply::Applied {
                journal_id: 7,
                before: op_proto::Snapshot::Enabled(true),
                after: op_proto::Snapshot::Enabled(false),
            }),
        });
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [7], "{r:?}");
        undo_newest(&mut cx);
        assert!(
            h.requests()
                .contains(&op_proto::Request::UndoMachineChange { journal_id: 7 })
        );
        assert!(!recorded(&mut cx)[0].undoable, "undone");
    }

    #[test]
    fn an_unknown_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{RECORD, os};
        let (_h, mut cx) = toggle_then_leave(|fake, _| {
            fake.set_enabled(&agent(), false).unwrap();
            Err(os(op_proto::os_code::UNCONFIRMED))
        });
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [RECORD], "{r:?}");
    }

    #[test]
    fn a_refused_answer_after_the_page_was_left_records_nothing() {
        use crate::helper::testing::{aborted, newest_toast};
        let (_h, mut cx) = toggle_then_leave(|_, _| Err(aborted(5)));
        assert!(recorded(&mut cx).is_empty());
        assert!(newest_toast(&mut cx).contains("nothing was changed"));
    }

    #[test]
    fn an_unrecorded_answer_after_the_page_was_left_records_nothing() {
        use crate::helper::testing::{newest_toast, not_recorded};
        let (_h, mut cx) = toggle_then_leave(|_, _| Err(not_recorded(5)));
        assert!(recorded(&mut cx).is_empty());
        assert!(newest_toast(&mut cx).contains("nothing was changed"));
    }
}
