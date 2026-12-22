//! Installed apps: one fast, sortable, filterable list of desktop programs,
//! Windows Installer products and Store apps. The list fills in as sources
//! arrive (registry first, Store packages a moment later); sizes are
//! measured lazily for the selected row; uninstalling asks first.

use super::{AppsBackend, CAT, Load, current_backend, open_settings};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::shell::{close_dialog, show_dialog};
use crate::state::{record_change, toast};
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use op_core::{NewChange, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Cell, Column, Dialog, SettingRow, Table, TableEvent, TextInput, TextInputEvent,
    Toast, section_header,
};
use op_ui::icons;
use op_win::apps::{
    AppEntry, AppId, AppKind, UninstallError, UninstallOutcome, format_size, matches_filter,
    merge_apps,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const ID: PageId = PageId::new("apps.installed");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Installed apps",
    description: "Every installed app in one list: filter, sort, see sizes, uninstall",
    category: CAT,
    icon: icons::PACKAGE,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "apps.installed.uninstall",
        "Uninstall a program",
        "Remove an installed app or program",
        &[
            "remove app",
            "delete program",
            "appwiz",
            "programs and features",
            "add or remove programs",
        ],
        CAT,
        SettingTarget::anchor(ID, "list"),
    )
    .replacing(&[
        "ms.appsfeatures",
        "ms.installed-apps",
        "cp.Microsoft.ProgramsAndFeatures",
        "cpl.appwiz",
    ]),
    SettingEntry::new(
        "apps.installed.store",
        "Store apps",
        "Microsoft Store apps and packages, with their publishers",
        &["uwp", "msix", "appx", "packages", "microsoft store"],
        CAT,
        SettingTarget::anchor(ID, "list"),
    ),
    SettingEntry::new(
        "apps.installed.details",
        "App size, version and install date",
        "How big an app is, which version, when it was installed",
        &["disk space", "how big", "storage", "publisher", "version"],
        CAT,
        SettingTarget::anchor(ID, "details"),
    ),
];

/// Section index of each anchor (index 0 is the header).
// The page is one section that fills the window (the table scrolls inside
// itself and the details are pinned under it), so both anchors are the
// top of the page.
const ANCHORS: &[(&str, usize)] = &[("list", 0), ("details", 0)];

const WINDOWS_APPS_PAGE: &str = "ms-settings:appsfeatures";

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| InstalledPage::new(anchor, window, cx)).into()
}

/// Table cells for the apps in `shown`.
fn rows_for(shown: &[AppEntry], measured: &HashMap<AppId, u64>) -> Vec<Vec<Cell>> {
    shown
        .iter()
        .map(|e| {
            let size = e.size_bytes().or_else(|| measured.get(&e.id).copied());
            vec![
                Cell::text(e.name.clone()),
                Cell::text(e.version.clone().unwrap_or_default()),
                Cell::text(e.publisher.clone().unwrap_or_default()),
                match size {
                    Some(b) => Cell::number(b as f64, format_size(Some(b))),
                    None => Cell::text("-"),
                },
                Cell::text(e.install_date.map(|d| d.to_string()).unwrap_or_default()),
            ]
        })
        .collect()
}

/// The one-line description under the selected app's name.
fn details_line(e: &AppEntry, measured: Option<u64>) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(e.kind.label().to_string());
    if let Some(v) = &e.version {
        parts.push(format!("version {v}"));
    }
    if let Some(p) = &e.publisher {
        parts.push(p.clone());
    }
    match e.size_bytes().or(measured) {
        Some(b) if e.size_kib.is_some() => parts.push(format!("about {}", format_size(Some(b)))),
        Some(b) => parts.push(format_size(Some(b))),
        None => {}
    }
    if let Some(d) = e.install_date {
        if e.install_date_approximate {
            parts.push(format!("last changed {d}"));
        } else {
            parts.push(format!("installed {d}"));
        }
    }
    if let Some(l) = &e.install_location {
        parts.push(l.clone());
    }
    parts.join(" · ")
}

fn confirm_message(e: &AppEntry) -> String {
    match e.kind {
        AppKind::Msix => format!(
            "{} will be removed from your account. Its data goes with it.",
            e.name
        ),
        AppKind::Msi => format!(
            "{} will be removed with Windows Installer. Windows may ask for administrator approval.",
            e.name
        ),
        AppKind::Win32 => format!(
            "{} will be removed with its own uninstaller. It may ask for administrator approval or show its own steps.",
            e.name
        ),
    }
}

pub struct InstalledPage {
    scroll: ScrollHandle,
    backend: AppsBackend,
    filter: Entity<TextInput>,
    table: Entity<Table>,
    programs: Vec<AppEntry>,
    packages: Vec<AppEntry>,
    /// The filtered, merged list; row `i` of the table is `shown[i]`.
    shown: Vec<AppEntry>,
    measured: HashMap<AppId, u64>,
    measuring: HashSet<AppId>,
    programs_state: Load,
    packages_state: Load,
    generation: u64,
    _subs: Vec<Subscription>,
}

impl InstalledPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Filter by name, publisher or version")
                .label("Filter apps")
                .bare()
        });
        let table = cx.new(|cx| {
            let mut table = Table::new(
                "Installed apps",
                vec![
                    Column::fill("Name"),
                    // (A four-part version number fits.)
                    Column::content("Version", px(160.)),
                    // The publisher uses the room the table has to spare
                    // (the name keeps to its own text), and in a narrow
                    // window it is the one that is cut: the name keeps
                    // room for a typical name, the short columns what
                    // their text takes.
                    Column::content("Publisher", px(360.))
                        .takes_slack()
                        .yields_first(),
                    Column::content("Size", px(100.)),
                    Column::content("Installed", px(110.)),
                ],
                cx,
            );
            // The page draws the card around the toolbar and the table.
            table.set_embedded(true, cx);
            table
        });
        let subs = vec![
            cx.subscribe(&filter, |this: &mut Self, _, e: &TextInputEvent, cx| {
                if matches!(e, TextInputEvent::Changed) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&table, |this: &mut Self, _, e: &TableEvent, cx| match e {
                TableEvent::SelectionChanged(_) | TableEvent::Activated(_) => {
                    this.selection_changed(cx)
                }
            }),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = InstalledPage {
            scroll,
            backend: current_backend(),
            filter,
            table,
            programs: Vec::new(),
            packages: Vec::new(),
            shown: Vec::new(),
            measured: HashMap::new(),
            measuring: HashSet::new(),
            programs_state: Load::Loading,
            packages_state: Load::Loading,
            generation: 0,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    /// Reads both sources off the UI thread; each fills in when it is done.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.programs_state = Load::Loading;
        self.packages_state = Load::Loading;
        let read = self.backend.apps_read.clone();
        let programs = {
            let read = read.clone();
            cx.background_executor()
                .spawn(async move { read.list_programs() })
        };
        let packages = cx
            .background_executor()
            .spawn(async move { read.list_packages(false) });
        cx.spawn(async move |this, cx| {
            let result = programs.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.programs = v;
                        p.programs_state = Load::Ready;
                    }
                    Err(e) => {
                        p.programs.clear();
                        p.programs_state = Load::Failed(e.to_string());
                    }
                }
                p.rebuild(cx);
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = packages.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(v) => {
                        p.packages = v;
                        p.packages_state = Load::Ready;
                    }
                    Err(e) => {
                        p.packages.clear();
                        p.packages_state = Load::Failed(e.to_string());
                    }
                }
                p.rebuild(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Re-applies the filter to the merged list and refreshes the table.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let all = merge_apps(self.programs.clone(), self.packages.clone());
        let filter = self.filter.read(cx).text().to_string();
        self.shown = all
            .into_iter()
            .filter(|e| matches_filter(e, &filter))
            .collect();
        let rows = rows_for(&self.shown, &self.measured);
        self.table.update(cx, |t, cx| t.set_rows(rows, cx));
        self.selection_changed(cx);
    }

    fn selected<'a>(&'a self, cx: &'a App) -> Option<&'a AppEntry> {
        self.table
            .read(cx)
            .selected_row()
            .and_then(|i| self.shown.get(i))
    }

    /// Measures the selected app's folder when the installer gave no size.
    fn selection_changed(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected(cx).cloned() else {
            cx.notify();
            return;
        };
        if entry.size_kib.is_none()
            && entry.install_location.is_some()
            && !self.measured.contains_key(&entry.id)
            && self.measuring.insert(entry.id.clone())
        {
            let read = self.backend.apps_read.clone();
            let e = entry.clone();
            let task = cx
                .background_executor()
                .spawn(async move { read.measure_size(&e) });
            cx.spawn(async move |this, cx| {
                let size = task.await;
                this.update(cx, |p, cx| {
                    p.measuring.remove(&entry.id);
                    if let Ok(Some(bytes)) = size {
                        p.measured.insert(entry.id.clone(), bytes);
                        let rows = rows_for(&p.shown, &p.measured);
                        p.table.update(cx, |t, cx| t.set_rows(rows, cx));
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    /// Runs the uninstall off the UI thread, then reports. Irreversible, so
    /// it is journalled for history only (no Undo).
    fn uninstall(&mut self, entry: AppEntry, cx: &mut Context<Self>) {
        let write = self.backend.apps_write.clone();
        let e = entry.clone();
        let task = cx
            .background_executor()
            .spawn(async move { write.uninstall(&e, false) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| p.uninstall_finished(entry, result, cx))
                .ok();
        })
        .detach();
    }

    fn uninstall_finished(
        &mut self,
        entry: AppEntry,
        result: Result<UninstallOutcome, UninstallError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(UninstallOutcome::Removed) => {
                record_change(
                    NewChange::irreversible(format!("Uninstalled {}", entry.name)),
                    cx,
                );
                self.load(cx);
            }
            Ok(UninstallOutcome::Launched) => {
                record_change(
                    NewChange::irreversible(format!("Started the uninstaller for {}", entry.name)),
                    cx,
                );
                // The uninstaller runs on its own: look again shortly.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(4)).await;
                    this.update(cx, |p, cx| p.load(cx)).ok();
                })
                .detach();
            }
            Err(e) => toast(
                Toast::new(format!("Could not uninstall {}: {e}", entry.name)),
                cx,
            ),
        }
    }
}

impl Render for InstalledPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        let n = self.shown.len();
        let filtering = !self.filter.read(cx).text().is_empty();
        let status: SharedString = match (&self.programs_state, &self.packages_state) {
            (Load::Loading, _) => "Reading installed apps…".into(),
            (_, Load::Loading) => format!("{n} apps · reading Store apps…").into(),
            _ if n == 0 && filtering => "No app matches that filter.".into(),
            _ if n == 0 => "No installed apps were found.".into(),
            _ if filtering => format!("{n} matching apps").into(),
            _ => format!("{n} apps").into(),
        };
        let mut errors = Vec::new();
        if let Load::Failed(e) = &self.programs_state {
            errors.push(format!("Desktop apps could not be read: {e}"));
        }
        if let Load::Failed(e) = &self.packages_state {
            errors.push(format!("Store apps could not be read: {e}"));
        }
        let reload = {
            let this = this.clone();
            Button::new("apps-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                })
        };

        // One card: the filter and the counter in a strip, then the table,
        // which takes the height the window has left.
        let list = scaffold::list_card(
            scaffold::toolbar(&self.filter, status, None, cx),
            errors.into_iter().map(|e| {
                div()
                    .flex()
                    .gap(t.spacing.s)
                    .text_color(t.colors.warning)
                    .child(e)
                    .into_any_element()
            }),
            self.table.clone(),
            cx,
        );

        let details = match self.selected(cx).cloned() {
            None => Card::new().id("card-details").child(
                SettingRow::new("No app selected")
                    .description("Select an app in the list to see its details or uninstall it."),
            ),
            Some(entry) => {
                let measured = self.measured.get(&entry.id).copied();
                let can = entry.can_uninstall();
                let uninstall = {
                    let this = this.clone();
                    let entry = entry.clone();
                    Button::new("apps-uninstall", "Uninstall")
                        .icon(icons::CLOSE)
                        .danger()
                        .disabled(!can)
                        .on_click(move |_, window, cx| {
                            let (this, entry) = (this.clone(), entry.clone());
                            show_dialog(
                                move |focus, _, _| {
                                    let (this, entry) = (this.clone(), entry.clone());
                                    Dialog::confirm(
                                        focus,
                                        format!("Uninstall {}?", entry.name),
                                        confirm_message(&entry),
                                        "Uninstall",
                                        move |_, window, cx| {
                                            close_dialog(window, cx);
                                            let entry = entry.clone();
                                            this.update(cx, |p, cx| p.uninstall(entry, cx)).ok();
                                        },
                                        |_, window, cx| close_dialog(window, cx),
                                    )
                                },
                                window,
                                cx,
                            )
                        })
                };
                let windows_page = Button::new("apps-open-windows", "Open in Windows")
                    .icon(icons::OPEN_EXTERNAL)
                    .subtle()
                    .on_click(|_, _, cx| open_settings(WINDOWS_APPS_PAGE, cx));
                let mut row = SettingRow::new(SharedString::from(entry.name.clone()))
                    .id("selected-app")
                    .description(SharedString::from(details_line(&entry, measured)))
                    .control(
                        div()
                            .flex()
                            .gap(t.spacing.s)
                            .child(windows_page)
                            .child(uninstall),
                    );
                if !can {
                    row = row.description(SharedString::from(format!(
                        "{} · cannot be uninstalled from here",
                        details_line(&entry, measured)
                    )));
                }
                Card::new().id("card-details").child(row)
            }
        };

        scaffold::fill_body(
            "installed-apps-page",
            &self.scroll,
            scaffold::header_with_actions(
                "Installed apps",
                Some("Desktop apps, Windows Installer products and Store apps in one list."),
                reload,
                cx,
            )
            .into_any_element(),
            list.into_any_element(),
            Some(
                div()
                    .child(section_header("Selected app", cx))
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
    use crate::state::Services;
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};
    use op_win::apps::{AppsRead, PlanError, UninstallPlan, YmdDate};

    fn open(cx: &mut TestAppContext) -> (Entity<InstalledPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| InstalledPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    fn names(page: &Entity<InstalledPage>, cx: &mut VisualTestContext) -> Vec<String> {
        cx.update(|_, cx| page.read(cx).shown.iter().map(|e| e.name.clone()).collect())
    }

    fn select_first(page: &Entity<InstalledPage>, cx: &mut VisualTestContext) {
        let table = cx.update(|_, cx| page.read(cx).table.clone());
        cx.update(|window, cx| {
            let h = gpui::Focusable::focus_handle(table.read(cx), cx);
            window.focus(&h, cx);
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }

    #[test]
    fn a_long_publisher_gets_the_room_short_names_leave() {
        let (mut cx, _) = setup("installed-columns", None, None);
        let first = fakes()
            .apps
            .list_programs()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e.id, AppId::Win32 { .. }))
            .unwrap();
        // Short names, a long publisher and a four-part version number.
        let publisher = "Invented Publishing Co., Ltd";
        let version = "10.0.26100.1234";
        for i in 0..12 {
            let mut e = first.clone();
            e.name = format!("App {i:02}");
            e.publisher = Some(publisher.into());
            e.version = Some(version.into());
            if let AppId::Win32 { key, .. } = &mut e.id {
                *key = format!("invented-{i}");
            }
            fakes().apps.add_program(e);
        }
        let longest_name = fakes()
            .apps
            .list_programs()
            .unwrap()
            .iter()
            .map(|e| e.name.chars().count())
            .max()
            .unwrap();
        let (_page, cx) = open(&mut cx);
        cx.simulate_resize(gpui::size(px(1300.), px(713.)));
        cx.run_until_parked();
        cx.run_until_parked();
        let (font, pad) = cx.update(|_, cx| {
            let t = cx.theme();
            (t.font.body, t.spacing.s * 2.)
        });
        // What a column needs for text of this length (the table's rule).
        let needs = |chars: usize| font * (chars as f32 * 0.6) + pad;
        let column = |cx: &mut VisualTestContext, i: usize| {
            cx.debug_bounds(format!("table-cell-0-{i}").leak())
                .expect("the first row is painted")
                .size
                .width
        };
        let (name, version_w, publisher_w) = (column(cx, 0), column(cx, 1), column(cx, 2));
        assert!(
            publisher_w >= needs(publisher.len()) - px(0.5),
            "the publisher is cut: {publisher_w:?}"
        );
        assert!(
            version_w >= needs(version.len()) - px(0.5),
            "the version is cut: {version_w:?}"
        );
        // The name keeps to its own text (it grows to its longest, never
        // past it); the rest of the spare width is the publisher's.
        assert!(
            name <= needs(longest_name).max(op_ui::controls::MIN_FILL_WIDTH) + px(0.5),
            "the name column stands half empty: {name:?}"
        );
        let body = cx.debug_bounds("table-body").unwrap();
        let last = cx.debug_bounds("table-cell-0-4").unwrap();
        assert!(last.right() <= body.right(), "the row stays in the table");
        assert!(body.right() - last.right() < px(40.), "and fills it");
    }

    #[test]
    fn at_the_default_window_width_name_and_publisher_share_the_room() {
        let (mut cx, _) = setup("installed-columns-narrow", None, None);
        let first = fakes()
            .apps
            .list_programs()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e.id, AppId::Win32 { .. }))
            .unwrap();
        // Typical rows, and one name far longer than the rest.
        let publisher = "Invented Publishing Co., Ltd";
        let version = "10.0.26100.1234";
        let typical = "Invented Photo Editor 2026";
        assert_eq!(typical.len(), 26);
        for i in 0..12 {
            let mut e = first.clone();
            e.name = if i == 7 {
                "An invented application with a very long name (64-bit) 2026".into()
            } else {
                typical.to_string()
            };
            e.publisher = Some(publisher.into());
            e.version = Some(version.into());
            if let AppId::Win32 { key, .. } = &mut e.id {
                *key = format!("invented-{i}");
            }
            fakes().apps.add_program(e);
        }
        let (_page, cx) = open(&mut cx);
        // The default window (1120 wide) less the sidebar (272).
        cx.simulate_resize(gpui::size(px(848.), px(760.)));
        cx.run_until_parked();
        cx.run_until_parked();
        let (font, pad) = cx.update(|_, cx| {
            let t = cx.theme();
            (t.font.body, t.spacing.s * 2.)
        });
        // What text of this length takes in the UI font, on the safe side
        // (its average character is under half an em wide).
        let takes = |chars: usize| font * (chars as f32 * 0.52) + pad;
        let column = |cx: &mut VisualTestContext, i: usize| {
            cx.debug_bounds(format!("table-cell-0-{i}").leak())
                .expect("the first row is painted")
                .size
                .width
        };
        let (name, version_w, publisher_w) = (column(cx, 0), column(cx, 1), column(cx, 2));
        // A 26-character name is whole, with the room a typical name
        // needs (about 260 px), and one long name does not make the
        // column stand half empty.
        assert!(
            name >= takes(typical.len()),
            "a typical name is cut: {name:?} of {:?}",
            takes(typical.len())
        );
        assert!(name >= px(250.) && name <= px(270.), "{name:?}");
        // The version column is as wide as its longest text: no narrower,
        // and no wider than the widest digits there are.
        assert!(
            version_w >= takes(version.len()),
            "the version is cut: {version_w:?} of {:?}",
            takes(version.len())
        );
        assert!(
            version_w <= font * (version.len() as f32 * 0.62) + pad + px(0.5),
            "the version column stands part empty: {version_w:?}"
        );
        // The publisher has what is left, and is the one that may be cut.
        assert!(
            publisher_w >= takes(publisher.len()) - px(40.),
            "{publisher_w:?} is left for the publisher"
        );
        let body = cx.debug_bounds("table-body").unwrap();
        let last = cx.debug_bounds("table-cell-0-4").unwrap();
        assert!(last.right() <= body.right(), "the row stays in the table");
    }

    #[test]
    fn the_table_ends_on_a_whole_row_and_the_details_stay_in_view() {
        let (mut cx, _) = setup("installed-fill", None, None);
        // More apps than any window here can show.
        let first = fakes()
            .apps
            .list_programs()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e.id, AppId::Win32 { .. }))
            .unwrap();
        for i in 0..60 {
            let mut e = first.clone();
            e.name = format!("Invented app {i:02}");
            if let AppId::Win32 { key, .. } = &mut e.id {
                *key = format!("invented-{i}");
            }
            fakes().apps.add_program(e);
        }
        let (_page, cx) = open(&mut cx);
        for height in [560., 713., 900.] {
            cx.simulate_resize(gpui::size(px(1000.), px(height)));
            // The table measures itself in one frame and settles in the next.
            cx.run_until_parked();
            cx.run_until_parked();
            let body = cx.debug_bounds("table-body").expect("the table is painted");
            let rows: Vec<_> = (0..70)
                .filter_map(|pos| cx.debug_bounds(format!("table-row-{pos}").leak()))
                .filter(|r| r.top() < body.bottom() - px(0.5))
                .collect();
            assert!(rows.len() >= 3, "{height}: {} rows shown", rows.len());
            for r in &rows {
                assert!(
                    r.bottom() <= body.bottom() + px(0.5),
                    "{height}: a row is cut at the card's edge ({:?} past {:?})",
                    r.bottom(),
                    body.bottom()
                );
            }
            // Under the last row there is only the list's inset.
            let last = rows
                .iter()
                .map(|r| r.bottom())
                .fold(px(0.), |a, b| a.max(b));
            assert!(
                body.bottom() - last < px(5.),
                "{height}: {:?} left under the last row",
                body.bottom() - last
            );
            // The "Selected app" card is on screen without scrolling.
            let footer = cx
                .debug_bounds("fill-footer")
                .expect("the details are painted");
            assert!(
                footer.bottom() <= px(height),
                "{height}: {:?}",
                footer.bottom()
            );
            assert!(footer.top() >= body.bottom(), "{height}: under the table");
        }
    }

    #[test]
    fn rows_and_details_are_formatted() {
        let f = op_win::apps::FakeApps::with_fixture();
        let apps = f.list_programs().unwrap();
        let rows = rows_for(&apps, &HashMap::new());
        assert_eq!(rows.len(), apps.len());
        assert_eq!(rows[0][0], Cell::text("Contoso Edit"));
        assert_eq!(rows[0][3].display().as_ref(), "50.0 MB");
        assert_eq!(rows[0][4].display().as_ref(), "2024-03-09");
        let msi = apps.iter().find(|e| e.kind == AppKind::Msi).unwrap();
        assert_eq!(
            rows_for(std::slice::from_ref(msi), &HashMap::new())[0][3]
                .display()
                .as_ref(),
            "-"
        );
        // A measured size fills the empty cell.
        let mut m = HashMap::new();
        m.insert(msi.id.clone(), 3 * 1024 * 1024);
        assert_eq!(
            rows_for(std::slice::from_ref(msi), &m)[0][3]
                .display()
                .as_ref(),
            "3.0 MB"
        );
        let line = details_line(&apps[0], None);
        assert!(
            line.contains("version 4.2.0") && line.contains("Contoso Ltd"),
            "{line}"
        );
        assert!(
            line.contains("about 50.0 MB") && line.contains("installed 2024-03-09"),
            "{line}"
        );
        let mut approx = apps[0].clone();
        approx.install_date_approximate = true;
        approx.install_date = YmdDate::new(2023, 1, 2);
        assert!(details_line(&approx, None).contains("last changed 2023-01-02"));
    }

    #[test]
    fn list_fills_in_and_filters() {
        let (mut cx, _) = setup("apps-list", None, None);
        let (page, cx) = open(&mut cx);
        // Desktop apps and Store apps both arrived, sorted by name.
        assert_eq!(
            names(&page, cx),
            [
                "Contoso Edit",
                "Fabrikam Paint",
                "Litware Reports",
                "Northwind Runtime",
                "Tailspin Notes",
                "Wingtip Player"
            ]
        );
        let filter = cx.update(|_, cx| page.read(cx).filter.clone());
        cx.update(|_, cx| filter.update(cx, |f, cx| f.set_text("wing", cx)));
        cx.run_until_parked();
        assert_eq!(names(&page, cx), ["Wingtip Player"]);
        cx.update(|_, cx| filter.update(cx, |f, cx| f.set_text("zzz", cx)));
        cx.run_until_parked();
        assert!(names(&page, cx).is_empty());
        cx.update(|_, cx| filter.update(cx, |f, cx| f.set_text("", cx)));
        cx.run_until_parked();
        assert_eq!(names(&page, cx).len(), 6);
    }

    #[test]
    fn sources_can_fail_independently() {
        let (mut cx, _) = setup("apps-fail", None, None);
        fakes().apps.set_fail_packages(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.programs_state, Load::Ready);
            assert!(matches!(p.packages_state, Load::Failed(_)));
            assert_eq!(p.shown.len(), 4, "desktop apps still listed");
        });
        fakes().apps.set_fail_programs(true);
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(matches!(p.programs_state, Load::Failed(_)));
            assert!(p.shown.is_empty());
        });
    }

    #[test]
    fn selection_measures_size_lazily() {
        let (mut cx, _) = setup("apps-measure", None, None);
        let f = fakes();
        // Give the MSI entry a folder and a measured size.
        let msi = f
            .apps
            .list_programs()
            .unwrap()
            .into_iter()
            .find(|e| e.kind == AppKind::Msi)
            .unwrap();
        f.apps.set_measured(msi.id.clone(), 7 * 1024 * 1024);
        let mut with_loc = msi.clone();
        with_loc.install_location = Some(r"C:\Litware".into());
        f.apps.replace_program(with_loc);
        let (page, cx) = open(&mut cx);
        // Litware Reports is third alphabetically: go down three times.
        let table = cx.update(|_, cx| page.read(cx).table.clone());
        cx.update(|window, cx| {
            let h = gpui::Focusable::focus_handle(table.read(cx), cx);
            window.focus(&h, cx);
        });
        cx.simulate_keystrokes("down down down");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.selected(cx).unwrap().name, "Litware Reports");
            assert_eq!(p.measured.get(&msi.id), Some(&(7 * 1024 * 1024)));
        });
    }

    #[test]
    fn uninstall_runs_the_plan_and_records_irreversibly() {
        let (mut cx, _) = setup("apps-uninstall", None, None);
        let (page, cx) = open(&mut cx);
        let entry = cx.update(|_, cx| {
            page.read(cx)
                .shown
                .iter()
                .find(|e| e.name == "Fabrikam Paint")
                .cloned()
                .unwrap()
        });
        cx.update(|_, cx| page.update(cx, |p, cx| p.uninstall(entry.clone(), cx)));
        cx.run_until_parked();
        let done = fakes().apps.uninstalled();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, entry.id);
        assert!(matches!(done[0].1, UninstallPlan::Exe { .. }));
        // The journal has an irreversible entry: a toast without Undo.
        let toasts = cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len());
        assert_eq!(toasts, 1);
        // The reload (here forced) no longer lists it.
        cx.update(|_, cx| page.update(cx, |p, cx| p.load(cx)));
        cx.run_until_parked();
        assert!(!names(&page, cx).contains(&"Fabrikam Paint".to_string()));
    }

    #[test]
    fn uninstall_errors_become_a_message_not_a_change() {
        let (mut cx, _) = setup("apps-uninstall-err", None, None);
        let (page, cx) = open(&mut cx);
        let entry = cx.update(|_, cx| {
            page.read(cx)
                .shown
                .iter()
                .find(|e| e.name == "Northwind Runtime")
                .cloned()
                .unwrap()
        });
        assert!(!entry.can_uninstall());
        // The button is disabled for it, but even a direct call is refused.
        cx.update(|_, cx| page.update(cx, |p, cx| p.uninstall(entry.clone(), cx)));
        cx.run_until_parked();
        assert!(fakes().apps.uninstalled().is_empty());
        let (n, text) = cx.update(|_, cx| {
            let t = cx.global::<Services>().toasts.read(cx);
            (t.len(), format!("{}", PlanError::NoCommand))
        });
        assert_eq!(n, 1);
        assert!(text.contains("no uninstall command"));
    }

    #[test]
    fn page_renders_with_and_without_a_selection() {
        let (mut cx, _) = setup("apps-render", None, None);
        let (page, cx) = open(&mut cx);
        cx.run_until_parked();
        select_first(&page, cx);
        cx.update(|_, cx| {
            assert!(page.read(cx).selected(cx).is_some());
        });
        cx.run_until_parked();
    }
}
