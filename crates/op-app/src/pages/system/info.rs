//! System: the facts people look up (name, Windows version, processor,
//! memory, graphics, uptime) with one-click copy, disk space, devices that
//! are not working, and the Windows Update state. All reads; the actions
//! open the matching Windows tool (rename, restore points, Device Manager).

use super::{CAT, Load, SystemBackend, current_backend, open_indexed};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, toast};
use gpui::{
    AnyElement, AnyView, App, AppContext, ClipboardItem, Context, IntoElement, Render,
    ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px,
};
use op_core::{PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{Button, Card, SettingRow, Toast, Toggle, section_header};
use op_ui::icons;
use op_win::Error;
use op_win::system::{
    DeviceOverview, GpuInfo, SystemInfo, SystemRead, UpdateStatus, Volume, format_bytes,
    format_date, format_uptime,
};

const ID: PageId = PageId::new("system.info");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "System",
    description: "PC name, Windows version, hardware, disk space and device problems",
    category: CAT,
    icon: icons::INFO,
    entries: ENTRIES,
    build,
};

static ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "system.info.about",
        "About this PC",
        "Computer name, Windows edition and version, processor, memory and graphics",
        &[
            "specs",
            "system information",
            "windows version",
            "build number",
            "which windows",
            "cpu",
            "ram",
            "gpu",
            "graphics card",
            "computer name",
            "pc name",
            "rename pc",
            "uptime",
            "install date",
        ],
        CAT,
        SettingTarget::anchor(ID, "about"),
    )
    .replacing(&["ms.about", "cmd.winver", "cp.Microsoft.System"]),
    SettingEntry::new(
        "system.info.storage",
        "Disk space",
        "How full each drive is, with hidden system partitions on request",
        &[
            "storage",
            "free space",
            "drives",
            "partitions",
            "disk usage",
            "hard drive",
            "ssd",
        ],
        CAT,
        SettingTarget::anchor(ID, "storage"),
    ),
    SettingEntry::new(
        "system.info.devices",
        "Devices with problems",
        "Devices that are disabled or have no driver, with what the error code means",
        &[
            "device manager",
            "driver problem",
            "yellow triangle",
            "unknown device",
            "error code",
            "disabled device",
        ],
        CAT,
        SettingTarget::anchor(ID, "devices"),
    ),
    SettingEntry::new(
        "system.info.updates",
        "Windows Update status",
        "Whether updates are paused, a restart is waiting, or policy manages them",
        &["pending restart", "updates paused", "reboot needed"],
        CAT,
        SettingTarget::anchor(ID, "updates"),
    ),
    SettingEntry::new(
        "system.info.tools",
        "System tools",
        "Rename this PC, restore points, System Information and Device Manager",
        &[
            "restore point",
            "system protection",
            "rename computer",
            "msinfo32",
            "domain or workgroup",
        ],
        CAT,
        SettingTarget::anchor(ID, "tools"),
    ),
];

// 0 is the header, 1 the toolbar, then the sections.
// Section 0 is the header (with its actions); the sections follow.
const ANCHORS: &[(&str, usize)] = &[
    ("about", 1),
    ("storage", 2),
    ("devices", 3),
    ("updates", 4),
    ("tools", 5),
];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| InfoPage::new(anchor, window, cx)).into()
}

/// One labelled fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fact {
    pub label: &'static str,
    pub value: String,
}

fn fact(label: &'static str, value: impl Into<String>) -> Fact {
    Fact {
        label,
        value: value.into(),
    }
}

/// The facts in reading order. Graphics adapters follow as their own rows.
pub(crate) fn facts(info: &SystemInfo, gpus: &[GpuInfo]) -> Vec<Fact> {
    let mut v = vec![fact("Computer name", info.computer_name.clone())];
    let version = match &info.os.display_version {
        Some(d) => format!("{} {d}", info.os.name),
        None => info.os.name.clone(),
    };
    v.push(fact("Windows", version));
    v.push(fact("OS build", info.os.build.clone()));
    if let Some(t) = info.os.installed_unix {
        v.push(fact("Installed on", format_date(t)));
    }
    let cpu = &info.cpu;
    let mut line = cpu.name.clone();
    if let Some(mhz) = cpu.base_mhz {
        line.push_str(&format!(" · {:.1} GHz", f64::from(mhz) / 1000.0));
    }
    line.push_str(&format!(" · {} cores, {} threads", cpu.cores, cpu.logical));
    if cpu.hybrid {
        line.push_str(" (performance and efficiency cores)");
    }
    v.push(fact("Processor", line));
    let mem = &info.memory;
    let installed = mem.installed.map_or_else(
        || format_bytes(mem.usable),
        |i| format!("{} installed", format_bytes(i)),
    );
    v.push(fact(
        "Memory",
        format!(
            "{installed} · {} usable · {}% in use",
            format_bytes(mem.usable),
            mem.used_percent
        ),
    ));
    // One row per distinct adapter: Windows can list the same adapter more
    // than once (one entry per output or driver instance). With several,
    // number them so the rows are told apart.
    let mut lines: Vec<String> = Vec::new();
    for g in gpus {
        let ram = if g.dedicated >= 256 * 1024 * 1024 {
            format!(" · {}", format_bytes(g.dedicated))
        } else {
            String::new()
        };
        let line = format!("{}{ram}", g.name);
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    let numbered = lines.len() > 1;
    for (i, line) in lines.into_iter().enumerate() {
        const NUMBERED: [&str; 6] = [
            "Graphics 1",
            "Graphics 2",
            "Graphics 3",
            "Graphics 4",
            "Graphics 5",
            "Graphics 6",
        ];
        let label = match NUMBERED.get(i) {
            Some(l) if numbered => l,
            _ => "Graphics",
        };
        v.push(fact(label, line));
    }
    v.push(fact("Uptime", format_uptime(info.uptime_secs)));
    v
}

/// The facts as plain text for a bug report or a forum post.
pub(crate) fn report(facts: &[Fact]) -> String {
    facts
        .iter()
        .map(|f| format!("{}: {}", f.label, f.value))
        .collect::<Vec<_>>()
        .join("\n")
}

/// "Windows Update is paused. A restart is waiting." and so on.
pub(crate) fn update_summary(u: &UpdateStatus) -> String {
    let mut parts = Vec::new();
    if u.reboot_pending {
        parts.push("A restart is waiting to finish updating.");
    }
    if u.paused {
        parts.push("Updates are paused.");
    }
    if u.managed_by_policy {
        parts.push("Your organisation manages updates; some settings may be locked.");
    }
    if parts.is_empty() {
        "Nothing is waiting and updates are not paused.".into()
    } else {
        parts.join(" ")
    }
}

/// "251 devices present, 2 need attention".
pub(crate) fn device_summary(d: &DeviceOverview) -> String {
    match d.problems.len() {
        0 => format!("{} devices present, all working", d.present),
        1 => format!("{} devices present, 1 needs attention", d.present),
        n => format!("{} devices present, {n} need attention", d.present),
    }
}

/// How a volume reads in the list.
pub(crate) fn volume_text(v: &Volume) -> String {
    if v.no_media {
        return "No media".into();
    }
    let fs = if v.file_system.is_empty() {
        String::new()
    } else {
        format!("{} · ", v.file_system)
    };
    format!(
        "{fs}{} free of {} ({}% used)",
        format_bytes(v.free),
        format_bytes(v.total),
        v.used_percent()
    )
}

struct Data {
    info: SystemInfo,
    volumes: Vec<Volume>,
    devices: DeviceOverview,
    updates: UpdateStatus,
}

fn read_data(read: &dyn SystemRead) -> Result<Data, Error> {
    Ok(Data {
        info: read.info()?,
        volumes: read.volumes()?,
        devices: read.devices()?,
        updates: read.updates()?,
    })
}

/// Copies text and says so.
fn copy(text: &str, what: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    toast(Toast::new(format!("Copied {what}")), cx);
}

pub struct InfoPage {
    scroll: ScrollHandle,
    backend: SystemBackend,
    load: Load,
    data: Option<Data>,
    /// Graphics adapters load apart (slower); `None` until they arrive.
    gpus: Option<Vec<GpuInfo>>,
    show_hidden: bool,
    generation: u64,
    /// The row whose value was just copied: its button shows a tick for a
    /// moment, then the copy icon again.
    copied: Option<usize>,
    copied_reset: Option<gpui::Task<()>>,
    _subs: Vec<Subscription>,
}

impl InfoPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Nothing here is undoable, but a restore or an undo elsewhere may
        // have changed what is shown, so refresh on those too.
        let state = cx.global::<GlobalState>().0.clone();
        let mut seen = state.read(cx).undo_count;
        let subs = vec![cx.observe(&state, move |this: &mut Self, state, cx| {
            let n = state.read(cx).undo_count;
            if n != seen {
                seen = n;
                this.load(cx);
            }
        })];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = InfoPage {
            scroll,
            backend: current_backend(),
            load: Load::Loading,
            data: None,
            gpus: None,
            show_hidden: false,
            generation: 0,
            copied: None,
            copied_reset: None,
            _subs: subs,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.system.clone();
        let task = cx.background_executor().spawn({
            let read = read.clone();
            async move { read_data(read.as_ref()) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(d) => {
                        p.data = Some(d);
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        // The graphics adapters take longer; they fill in when ready.
        let gpu_task = cx.background_executor().spawn(async move { read.gpus() });
        cx.spawn(async move |this, cx| {
            let gpus = gpu_task.await.unwrap_or_default();
            this.update(cx, |p, cx| {
                if p.generation == generation {
                    p.gpus = Some(gpus);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Marks row `i` as just copied for 1.5 s.
    fn mark_copied(&mut self, i: usize, cx: &mut Context<Self>) {
        self.copied = Some(i);
        self.copied_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |p, cx| {
                p.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn current_facts(&self) -> Vec<Fact> {
        match &self.data {
            Some(d) => facts(&d.info, self.gpus.as_deref().unwrap_or(&[])),
            None => Vec::new(),
        }
    }

    fn tool_button(id: &'static str, label: &'static str, target: &'static str) -> Button {
        Button::new(id, label)
            .icon(icons::OPEN_EXTERNAL)
            .subtle()
            .on_click(move |_, _, cx| open_indexed(target, cx))
    }

    fn sections(&self, data: &Data, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();

        // About: every fact with a copy button.
        let mut about_card = Card::new().id("info-about-card");
        for (i, f) in self.current_facts().into_iter().enumerate() {
            let text = f.value.clone();
            let what = f.label.to_lowercase();
            let this = this.clone();
            let just_copied = self.copied == Some(i);
            about_card = about_card.child(
                SettingRow::new(f.label)
                    .id(SharedString::from(format!("info-fact-{i}")))
                    .value(SharedString::from(f.value))
                    .control(
                        Button::icon_only(
                            SharedString::from(format!("info-copy-{i}")),
                            if just_copied {
                                icons::CHECK
                            } else {
                                icons::COPY
                            },
                            "Copy",
                        )
                        .subtle()
                        .on_click(move |_, _, cx| {
                            copy(&text, &what, cx);
                            this.update(cx, |p, cx| p.mark_copied(i, cx)).ok();
                        }),
                    ),
            );
        }
        let about = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("About this PC", cx).pb_0())
            .child(about_card)
            .when(self.gpus.is_none(), |el| {
                el.child(
                    div()
                        .text_color(t.colors.text_muted)
                        .child("Looking for graphics adapters…"),
                )
            });

        // Storage.
        let hidden = data
            .volumes
            .iter()
            .filter(|v| v.is_hidden_partition())
            .count();
        let mut storage_card = Card::new().id("info-storage-card");
        for (i, v) in data
            .volumes
            .iter()
            .filter(|v| self.show_hidden || !v.is_hidden_partition())
            .enumerate()
        {
            let filled = if v.no_media {
                0.0
            } else {
                v.used_percent() as f32 / 100.0
            };
            let warn = v.used_percent() >= 90 && !v.no_media;
            let bar = div()
                .w(px(160.))
                .h(px(6.))
                .rounded_full()
                .bg(t.colors.control)
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(filled))
                        .rounded_full()
                        .bg(if warn {
                            t.colors.warning
                        } else {
                            t.colors.accent
                        }),
                );
            storage_card = storage_card.child(
                SettingRow::new(SharedString::from(v.display_name()))
                    .id(SharedString::from(format!("info-vol-{i}")))
                    .description(SharedString::from(volume_text(v)))
                    .control(bar),
            );
        }
        let mut storage = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Disk space", cx).pb_0())
            .child(storage_card);
        if hidden > 0 {
            let this = this.clone();
            storage = storage.child(
                Card::new().id("info-hidden-card").child(
                    SettingRow::new("Show hidden system partitions")
                        .id("info-hidden-row")
                        .description(SharedString::from(format!(
                            "{hidden} without a drive letter (recovery, boot and similar). Leave them alone."
                        )))
                        .control(
                            Toggle::new("info-hidden", self.show_hidden, "Show hidden partitions")
                                .on_change(move |on, _, cx| {
                                    this.update(cx, |p, cx| {
                                        p.show_hidden = on;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        ),
                ),
            );
        }

        // Devices.
        let mut dev_card = Card::new().id("info-devices-card").child(
            SettingRow::new(SharedString::from(device_summary(&data.devices)))
                .id("info-devices-summary")
                .control(Self::tool_button(
                    "info-devmgmt",
                    "Device Manager",
                    "msc.devmgmt",
                )),
        );
        for (i, p) in data.devices.problems.iter().enumerate() {
            let class = p
                .class
                .as_deref()
                .map(|c| format!("{c} · "))
                .unwrap_or_default();
            dev_card = dev_card.child(
                SettingRow::new(SharedString::from(p.name.clone()))
                    .id(SharedString::from(format!("info-problem-{i}")))
                    .icon(icons::WARNING)
                    .description(SharedString::from(format!(
                        "{class}Code {}: {}",
                        p.code,
                        p.explain()
                    ))),
            );
        }
        let devices = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Devices", cx).pb_0())
            .child(dev_card);

        // Updates.
        let updates = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Windows Update", cx).pb_0())
            .child(
                Card::new().id("info-updates-card").child(
                    SettingRow::new(SharedString::from(update_summary(&data.updates)))
                        .id("info-updates-row")
                        .control(Self::tool_button(
                            "info-wu",
                            "Windows Update",
                            "ms.windowsupdate",
                        )),
                ),
            );

        // Tools.
        let tool_row = |id: &'static str, title: &'static str, desc: &'static str, target| {
            SettingRow::new(title)
                .id(id)
                .description(desc)
                .control(Self::tool_button(id, "Open", target))
        };
        let tools = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .child(section_header("Related tools", cx).pb_0())
            .child(
                Card::new()
                    .id("info-tools-card")
                    .child(tool_row(
                        "info-rename",
                        "Rename this PC",
                        "Change the computer name, join a domain or workgroup",
                        "ms.about",
                    ))
                    .child(tool_row(
                        "info-protection",
                        "System protection",
                        "Create a restore point or turn protection on or off",
                        "cmd.SystemPropertiesProtection",
                    ))
                    .child(tool_row(
                        "info-msinfo",
                        "System Information",
                        "The full hardware and software report",
                        "cmd.msinfo32",
                    ))
                    .child(tool_row(
                        "info-storage",
                        "Storage and cleanup",
                        "Storage Sense and what is using the space",
                        "ms.storagesense",
                    )),
            );

        vec![
            about.into_any_element(),
            storage.into_any_element(),
            devices.into_any_element(),
            updates.into_any_element(),
            tools.into_any_element(),
        ]
    }
}

impl Render for InfoPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let copy_all = {
            let this = this.clone();
            Button::new("info-copy-all", "Copy all")
                .icon(icons::COPY)
                .disabled(self.data.is_none())
                .on_click(move |_, _, cx| {
                    let text = this
                        .update(cx, |p, _| report(&p.current_facts()))
                        .unwrap_or_default();
                    copy(&text, "the system details", cx);
                })
        };
        let refresh = Button::new("info-refresh", "Refresh")
            .icon(icons::REFRESH)
            .subtle()
            .on_click(move |_, _, cx| {
                this.update(cx, |p, cx| p.load(cx)).ok();
            });
        let header = scaffold::header_with_actions(
            "System",
            Some("What this PC is, with one-click copy for support requests."),
            div().flex().gap(t.spacing.s).child(copy_all).child(refresh),
            cx,
        )
        .into_any_element();
        let body: Vec<AnyElement> = match (&self.load, &self.data) {
            (Load::Failed(e), _) => vec![
                div()
                    .text_color(t.colors.warning)
                    .child(format!("System details could not be read: {e}"))
                    .into_any_element(),
            ],
            (_, None) => vec![
                div()
                    .text_color(t.colors.text_muted)
                    .child("Reading system details…")
                    .into_any_element(),
            ],
            (_, Some(d)) => self.sections(d, cx),
        };
        let mut sections = vec![header];
        sections.extend(body);
        scaffold::body("info-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::system::fakes;
    use crate::test_support::setup;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use op_win::system::DeviceProblem;

    fn open(cx: &mut TestAppContext) -> (Entity<InfoPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| InfoPage::new(None, w, cx));
        vcx.run_until_parked();
        (page, vcx)
    }

    #[test]
    fn facts_read_well_and_make_a_report() {
        let f = fakes().system;
        let info = f.info().unwrap();
        let gpus = f.gpus().unwrap();
        let v = facts(&info, &gpus);
        let get = |l: &str| v.iter().find(|f| f.label == l).map(|f| f.value.clone());
        assert_eq!(get("Computer name").as_deref(), Some("CONTOSO-PC"));
        assert_eq!(get("Windows").as_deref(), Some("Windows 11 Home 25H2"));
        let cpu = get("Processor").unwrap();
        assert!(
            cpu.contains("3.0 GHz") && cpu.contains("8 cores, 12 threads"),
            "{cpu}"
        );
        assert!(get("Memory").unwrap().contains("installed"));
        let graphics: Vec<_> = v
            .iter()
            .filter(|f| f.label.starts_with("Graphics"))
            .collect();
        let distinct: std::collections::HashSet<_> = gpus.iter().map(|g| &g.name).collect();
        assert_eq!(graphics.len(), distinct.len());
        let r = report(&v);
        assert!(r.starts_with("Computer name: CONTOSO-PC\n"));
        assert_eq!(r.lines().count(), v.len());
    }

    #[test]
    fn summaries() {
        assert_eq!(
            update_summary(&UpdateStatus::default()),
            "Nothing is waiting and updates are not paused."
        );
        let u = UpdateStatus {
            paused: true,
            reboot_pending: true,
            managed_by_policy: false,
        };
        let s = update_summary(&u);
        assert!(s.contains("restart") && s.contains("paused"));
        let mut d = DeviceOverview {
            present: 10,
            problems: vec![],
        };
        assert_eq!(device_summary(&d), "10 devices present, all working");
        d.problems.push(DeviceProblem {
            name: "x".into(),
            class: None,
            code: 22,
        });
        assert_eq!(device_summary(&d), "10 devices present, 1 needs attention");
    }

    #[test]
    fn volumes_read_well() {
        let vols = fakes().system.volumes().unwrap();
        assert!(volume_text(&vols[0]).starts_with("NTFS · "));
        assert_eq!(volume_text(&vols[2]), "No media");
    }

    #[test]
    fn the_entries_replace_real_index_ids() {
        for e in ENTRIES {
            for id in e.replaces {
                assert!(op_core::index::by_id(id).is_some(), "{id}");
            }
        }
        for id in [
            "msc.devmgmt",
            "ms.windowsupdate",
            "ms.about",
            "cmd.SystemPropertiesProtection",
            "cmd.msinfo32",
            "ms.storagesense",
        ] {
            assert!(op_core::index::by_id(id).is_some(), "{id}");
        }
    }

    #[test]
    fn the_page_loads_and_hides_system_partitions_by_default() {
        let (mut cx, _) = setup("info-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            let d = p.data.as_ref().unwrap();
            assert_eq!(d.volumes.len(), 3);
            assert_eq!(d.devices.problems.len(), 2);
            assert_eq!(p.gpus.as_ref().map(Vec::len), Some(2));
            assert!(!p.show_hidden);
        });
    }

    #[test]
    fn a_read_failure_shows_an_error_state() {
        let (mut cx, _) = setup("info-fail", None, None);
        fakes().system.set_fail(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(matches!(page.read(cx).load, Load::Failed(_))));
    }

    #[test]
    fn copy_puts_text_on_the_clipboard_and_says_so() {
        let (mut cx, _) = setup("info-copy", None, None);
        let (_page, cx) = open(&mut cx);
        cx.update(|_, cx| copy("hello", "the thing", cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                Some("hello")
            );
        });
    }

    #[test]
    fn the_tool_links_open_windows_pages_and_change_nothing() {
        let (mut cx, launcher) = setup("info-open", None, None);
        let (_page, cx) = open(&mut cx);
        for id in ["ms.about", "msc.devmgmt", "cmd.SystemPropertiesProtection"] {
            cx.update(|_, cx| open_indexed(id, cx));
        }
        cx.run_until_parked();
        assert_eq!(launcher.opened().len(), 3);
        assert!(fakes().power.log().is_empty());
        assert!(fakes().env.log().is_empty());
    }
}
