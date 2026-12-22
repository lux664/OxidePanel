//! Power: the plan, timeouts, button and lid actions, processor settings,
//! device power saving and the battery, on one page. Every change applies at
//! once and can be undone. Hibernate and Fast Startup need the elevated
//! helper and say so; the Windows 11 power mode is shown (read only) with a
//! link, because changing it relies on an undocumented export.

use super::{CAT, Load, SystemBackend, current_backend, open_indexed, power_helper};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::{GlobalState, Services, record_change, record_change_ids, toast};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    SharedString, Subscription, Window, div, prelude::*,
};
use op_core::{PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, LinkRow, Select, SelectEvent, SettingRow, Toast, Toggle, section_header,
};
use op_ui::icons;
use op_win::Error;
use op_win::power::{
    AcDc, BatteryStatus, PlanId, PlanKind, PowerCaps, PowerError, PowerMode, PowerPlan, PowerRead,
    PowerSetting, SettingGroup,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const ID: PageId = PageId::new("system.power");

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Power",
    description: "Power plan, sleep, screen and lid settings, processor and battery",
    category: CAT,
    icon: icons::LIGHTNING,
    entries: ENTRIES,
    build,
};

macro_rules! entry {
    ($id:literal, $title:literal, $desc:literal, $kw:expr, $anchor:literal) => {
        SettingEntry::new(
            $id,
            $title,
            $desc,
            $kw,
            CAT,
            SettingTarget::anchor(ID, $anchor),
        )
    };
}

static ENTRIES: &[SettingEntry] = &[
    entry!(
        "system.power.plan",
        "Power plan",
        "Balanced, power saver, high performance or your own plan",
        &[
            "power options",
            "power plans",
            "balanced",
            "high performance",
            "ultimate performance",
            "battery"
        ],
        "plan"
    )
    .replacing(&["cp.Microsoft.PowerOptions"]),
    entry!(
        "system.power.mode",
        "Power mode",
        "The Windows power mode for the Balanced plan",
        &["best performance", "best power efficiency", "slider"],
        "plan"
    ),
    entry!(
        "system.power.display-off",
        "Turn off the display after",
        "How long the screen stays on without activity",
        &["screen off", "screen timeout", "monitor", "display timeout"],
        "timeouts"
    ),
    entry!(
        "system.power.sleep",
        "Put the computer to sleep after",
        "Idle time before the PC sleeps",
        &["sleep timer", "standby", "when plugged in", "idle"],
        "timeouts"
    ),
    entry!(
        "system.power.hibernate",
        "Hibernate",
        "Hibernate after a while, or turn hibernation off",
        &["hibernation", "hiberfil"],
        "timeouts"
    ),
    entry!(
        "system.power.lid",
        "Closing the lid does",
        "Choose what the laptop does when you close the lid",
        &["lid close", "laptop", "cover", "when i close the lid"],
        "buttons"
    ),
    entry!(
        "system.power.power-button",
        "Power button does",
        "Choose what the power and sleep buttons do",
        &["power key", "sleep button", "shut down button"],
        "buttons"
    ),
    entry!(
        "system.power.boost",
        "Processor boost mode",
        "Turn CPU boost on, off or aggressive",
        &["turbo", "turbo boost", "precision boost", "cpu boost"],
        "processor"
    ),
    entry!(
        "system.power.cpu-limits",
        "Minimum and maximum processor speed",
        "Cap the processor to run cooler and quieter",
        &[
            "cpu",
            "throttle",
            "max state",
            "min state",
            "processor state"
        ],
        "processor"
    ),
    entry!(
        "system.power.devices",
        "USB and PCI Express power saving",
        "USB selective suspend and PCI Express link state",
        &["usb selective suspend", "pcie", "aspm", "link state"],
        "devices"
    ),
    entry!(
        "system.power.battery",
        "Battery status",
        "Charge, time left and battery health",
        &["battery health", "charge", "battery percentage"],
        "battery"
    ),
    entry!(
        "system.power.fast-startup",
        "Fast Startup",
        "Start faster after shutting down (needs administrator to change)",
        &["fast boot", "hiberboot", "quick start"],
        "startup"
    ),
];

/// One width for every select on the page (the plan and each setting),
/// whatever its longest option is, so they line up from card to card.
const SELECT_WIDTH: gpui::Pixels = gpui::px(220.);

// Section index of each anchor: 0 is the header, 1 the toolbar, then the
// seven sections in the order `sections` returns them (the battery section
// is always present, empty when there is no battery, so indices stay put).
const ANCHORS: &[(&str, usize)] = &[
    ("plan", 1),
    ("battery", 2),
    ("timeouts", 3),
    ("buttons", 4),
    ("processor", 5),
    ("devices", 6),
    ("startup", 7),
];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| PowerPage::new(anchor, window, cx)).into()
}

/// Whether a row belongs on this PC, from what the hardware reports.
pub(crate) fn visible(setting: PowerSetting, caps: &PowerCaps) -> bool {
    match setting {
        PowerSetting::Sleep => caps.sleep,
        PowerSetting::Hibernate => caps.hibernate,
        PowerSetting::PowerButton => caps.power_button,
        PowerSetting::SleepButton => caps.sleep_button,
        PowerSetting::LidClose => caps.lid,
        _ => true,
    }
}

/// One line for the battery card.
pub(crate) fn battery_summary(b: &BatteryStatus) -> String {
    let mut parts = vec![match b.percent {
        Some(p) => format!("{p}%"),
        None => "Charge unknown".to_string(),
    }];
    parts.push(
        if b.charging {
            "charging"
        } else if b.on_ac {
            "plugged in"
        } else {
            "on battery"
        }
        .to_string(),
    );
    if let Some(m) = b.minutes_left.filter(|_| !b.on_ac) {
        parts.push(format!("{}h {:02}m left", m / 60, m % 60));
    }
    if b.saver_on {
        parts.push("battery saver on".to_string());
    }
    parts.join(" · ")
}

struct Snapshot {
    plans: Vec<PowerPlan>,
    active: PlanId,
    caps: PowerCaps,
    settings: Vec<(PowerSetting, AcDc)>,
    battery: Option<BatteryStatus>,
    fast_startup: Option<bool>,
}

fn read_snapshot(read: &dyn PowerRead) -> Result<Snapshot, Error> {
    let active = read.active_plan()?;
    Ok(Snapshot {
        plans: read.plans()?,
        active,
        caps: read.capabilities()?,
        settings: read.settings(active)?,
        battery: read.battery()?,
        fast_startup: read.fast_startup()?,
    })
}

/// The two machine-wide switches, which need the elevated helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachineToggle {
    Hibernate,
    FastStartup,
}

impl MachineToggle {
    fn title(self) -> &'static str {
        match self {
            MachineToggle::Hibernate => "Hibernation",
            MachineToggle::FastStartup => "Fast Startup",
        }
    }
}

/// Why a plan value could not be changed.
enum ValueError {
    /// The UI process's own write (or the change service) said no.
    Windows(PowerError),
    /// The helper was asked, and did not make the change.
    Helper(crate::helper::Failure),
    /// The new value is in effect, but a later step was denied (the battery
    /// value or re-applying the plan). Carries the change to record.
    Partial(PowerError, op_core::NewChange),
}

struct Dropdown {
    select: Entity<Select>,
    values: Vec<u32>,
}

pub struct PowerPage {
    scroll: ScrollHandle,
    backend: SystemBackend,
    load: Load,
    snap: Option<Snapshot>,
    mode: Option<PowerMode>,
    plan_select: Entity<Select>,
    dropdowns: HashMap<(PowerSetting, bool), Dropdown>,
    generation: u64,
    undo_seen: u64,
    /// The machine-wide switch whose change is with Windows.
    machine_busy: Option<MachineToggle>,
    /// A value change is with the administrator helper (a prompt may be
    /// open). Shared with the task that sends it.
    value_in_flight: Arc<AtomicBool>,
    /// What the helper's last answer for a switch means, when it was neither
    /// a plain success nor a plain refusal (sent but not confirmed, a
    /// restart needed, a failed rollback).
    machine_note: Option<(MachineToggle, String)>,
    _subs: Vec<Subscription>,
    _dropdown_subs: Vec<Subscription>,
}

impl PowerPage {
    fn new(anchor: Option<&'static str>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let undo_seen = state.read(cx).undo_count;
        let plan_select = cx.new(|cx| Select::new("Power plan", Vec::<SharedString>::new(), 0, cx));
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.undo_seen {
                    this.undo_seen = n;
                    this.load(cx);
                }
            }),
            cx.subscribe(&plan_select, |this: &mut Self, sel, _: &SelectEvent, cx| {
                let ix = sel.read(cx).selected();
                this.choose_plan(ix, cx);
            }),
        ];
        let scroll = ScrollHandle::new();
        if let Some(i) = scaffold::anchor_index(ANCHORS, anchor) {
            scroll.scroll_to_top_of_item(i);
        }
        let mut page = PowerPage {
            scroll,
            backend: current_backend(),
            load: Load::Loading,
            snap: None,
            mode: None,
            plan_select,
            dropdowns: HashMap::new(),
            generation: 0,
            undo_seen,
            machine_busy: None,
            value_in_flight: Arc::default(),
            machine_note: None,
            _subs: subs,
            _dropdown_subs: Vec::new(),
        };
        page.load(cx);
        page
    }

    /// Reads everything, then the slow power mode separately.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let read = self.backend.power_read.clone();
        let snap = cx
            .background_executor()
            .spawn(async move { read_snapshot(read.as_ref()) });
        let read = self.backend.power_read.clone();
        let mode = cx.background_executor().spawn(async move { read.mode() });
        cx.spawn(async move |this, cx| {
            let result = snap.await;
            this.update(cx, |p, cx| {
                if p.generation != generation {
                    return;
                }
                match result {
                    Ok(s) => {
                        p.apply_snapshot(s, cx);
                        p.load = Load::Ready;
                    }
                    Err(e) => p.load = Load::Failed(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = mode.await;
            this.update(cx, |p, cx| {
                if p.generation == generation {
                    p.mode = result.ok();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn apply_snapshot(&mut self, snap: Snapshot, cx: &mut Context<Self>) {
        let names: Vec<SharedString> = snap
            .plans
            .iter()
            .map(|p| SharedString::from(p.name.clone()))
            .collect();
        let at = snap
            .plans
            .iter()
            .position(|p| p.id == snap.active)
            .unwrap_or(0);
        self.plan_select
            .update(cx, |s, cx| s.set_options(names, at, cx));
        self.dropdowns.clear();
        self._dropdown_subs.clear();
        for &(setting, value) in &snap.settings {
            if !visible(setting, &snap.caps) {
                continue;
            }
            for ac in [true, false] {
                if !ac && !snap.caps.battery {
                    continue;
                }
                let cur = if ac { value.ac } else { value.dc };
                let options = setting.options(&[cur]);
                let at = options.iter().position(|(v, _)| *v == cur).unwrap_or(0);
                let labels: Vec<SharedString> = options
                    .iter()
                    .map(|(_, l)| SharedString::from(l.clone()))
                    .collect();
                let values: Vec<u32> = options.iter().map(|(v, _)| *v).collect();
                let name = format!(
                    "{} ({})",
                    setting.title(),
                    if ac { "plugged in" } else { "on battery" }
                );
                let select = cx.new(|cx| Select::new(name, labels, at, cx));
                let sub =
                    cx.subscribe(&select, move |this: &mut Self, sel, _: &SelectEvent, cx| {
                        let ix = sel.read(cx).selected();
                        this.choose_value(setting, ac, ix, cx);
                    });
                self._dropdown_subs.push(sub);
                self.dropdowns
                    .insert((setting, ac), Dropdown { select, values });
            }
        }
        self.snap = Some(snap);
    }

    fn choose_plan(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(snap) = &self.snap else { return };
        let Some(plan) = snap.plans.get(ix) else {
            return;
        };
        if plan.id == snap.active {
            return;
        }
        let id = plan.id;
        let service = self.backend.power_service();
        let task = cx
            .background_executor()
            .spawn(async move { service.switch_plan(id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |p, cx| {
                match result {
                    Ok(Some(change)) => record_change(change, cx),
                    Ok(None) => {}
                    Err(e) => toast(
                        Toast::new(format!("Could not change the power plan: {e}")),
                        cx,
                    ),
                }
                p.load(cx);
            })
            .ok();
        })
        .detach();
    }

    fn choose_value(&mut self, setting: PowerSetting, ac: bool, ix: usize, cx: &mut Context<Self>) {
        let Some(snap) = &self.snap else { return };
        let Some(value) = self
            .dropdowns
            .get(&(setting, ac))
            .and_then(|d| d.values.get(ix).copied())
        else {
            return;
        };
        let Some(&(_, current)) = snap.settings.iter().find(|(s, _)| *s == setting) else {
            return;
        };
        if self.value_in_flight.load(Ordering::SeqCst) {
            // A change is with the administrator helper: no second request
            // behind a permission prompt. The page shows what is set.
            toast(
                Toast::new(
                    "Another change is waiting for the administrator helper. Try again when it \
                     is done.",
                ),
                cx,
            );
            self.load(cx);
            return;
        }
        let mut new = current;
        if ac {
            new.ac = value;
        } else {
            new.dc = value;
        }
        let plan = snap.active;
        let service = self.backend.power_service();
        // Only when Windows denies the write does the helper come in, and
        // only for a value it writes. The status is the one every page uses.
        let status = crate::helper::admin_status(cx).narrowed(self.backend.admin_available());
        let helper = status
            .usable
            .then(|| power_helper::request_for(plan, setting, current, new))
            .flatten()
            .map(|request| (cx.global::<Services>().helper.clone(), request));
        let read = self.backend.power_read.clone();
        // Set here, on the UI thread, for any change that could reach the
        // helper: a second pick cannot start behind a permission prompt.
        let in_flight = self.value_in_flight.clone();
        if helper.is_some() {
            in_flight.store(true, Ordering::SeqCst);
        }
        let task = cx.background_executor().spawn(async move {
            let done = crate::helper::capture_write_probed(
                || read.setting(plan, setting).ok().flatten(),
                || match service.set_setting(plan, setting, new) {
                    Err(PowerError::AccessDenied(why)) => {
                        // Only a denial of the first write goes to the
                        // helper. Windows writes the plugged-in value, the
                        // battery value, then re-applies the plan: if the
                        // new value is already in effect, a later step was
                        // denied, the helper would find the value changed
                        // (a conflict) and a prompt would be for nothing.
                        // That change is recorded as it is and the denial
                        // reported.
                        let now = read.setting(plan, setting).ok().flatten();
                        if now.is_some_and(|n| power_helper::in_effect(n, current, new)) {
                            return Err(ValueError::Partial(
                                PowerError::AccessDenied(why),
                                power_helper::new_change(plan, setting, current, new),
                            ));
                        }
                        let Some((session, request)) = helper else {
                            return Err(ValueError::Windows(PowerError::AccessDenied(why)));
                        };
                        let sent = power_helper::send(&session, request);
                        match sent {
                            Ok(_) => {
                                Ok(Some(power_helper::new_change(plan, setting, current, new)))
                            }
                            Err(f) => Err(ValueError::Helper(f)),
                        }
                    }
                    other => other.map_err(ValueError::Windows),
                },
            );
            in_flight.store(false, Ordering::SeqCst);
            done
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            let journal = move |cx: &mut App| -> bool {
                match result {
                    Ok(Some(change)) => {
                        // Through the helper the entry keeps its ids (undo
                        // goes back through it); a local write has none.
                        if receipt.ids.is_empty() {
                            record_change(change, cx);
                        } else {
                            record_change_ids(change, &receipt.ids, cx);
                        }
                        true
                    }
                    Ok(None) => true,
                    Err(ValueError::Partial(e, change)) => {
                        // In effect, so it is in History (undone by the
                        // page's own writer, which may be denied the same
                        // way: then Undo says so).
                        let title = setting.title();
                        record_change(change, cx);
                        toast(
                            Toast::new(format!(
                                "{title} was changed, but Windows then refused part of it: \
                                 {e}. The change is in effect and listed in History."
                            )),
                            cx,
                        );
                        false
                    }
                    Err(e) => {
                        let title = setting.title();
                        let own = match &e {
                            ValueError::Helper(f) => power_helper::failure_text(f),
                            ValueError::Windows(_) | ValueError::Partial(..) => None,
                        };
                        if let Some(text) = own {
                            toast(Toast::new(text), cx);
                            if receipt.helper_answered() {
                                crate::helper::refresh_history(cx);
                            }
                        } else {
                            crate::helper::report_failure(
                                &receipt,
                                || match &e {
                                    // Windows denied it, and the helper is
                                    // not an option here: say why.
                                    ValueError::Windows(PowerError::AccessDenied(_))
                                        if status.note.is_some() =>
                                    {
                                        format!(
                                            "Could not change {title}: Windows does not let \
                                             your account change it. {}",
                                            status.note.unwrap_or_default()
                                        )
                                    }
                                    ValueError::Windows(e) => {
                                        format!("Could not change {title}: {e}")
                                    }
                                    ValueError::Helper(f) => f.message(),
                                    ValueError::Partial(e, _) => e.to_string(),
                                },
                                cx,
                            );
                        }
                        crate::helper::record_unsettled(
                            &power_helper::description(setting, current, new),
                            power_helper::unsettled_ops(plan, setting),
                            op_win::power::AREA_POWER,
                            crate::helper::Undo::ByRecord,
                            &receipt,
                            cx,
                        );
                        false
                    }
                }
            };
            crate::helper::finish_write(&this, cx, journal, move |p, ok, cx| {
                if ok {
                    if let Some(snap) = &mut p.snap
                        && let Some(e) = snap.settings.iter_mut().find(|(s, _)| *s == setting)
                    {
                        e.1 = new;
                    }
                } else {
                    p.load(cx);
                }
            });
        })
        .detach();
    }

    /// Hibernate or Fast Startup on or off, through the elevated helper.
    /// The journal entry keeps the helper's ids, so undo goes back through
    /// it.
    fn set_machine(&mut self, toggle: MachineToggle, on: bool, cx: &mut Context<Self>) {
        if self.machine_busy.is_some() {
            return;
        }
        self.machine_busy = Some(toggle);
        self.machine_note = None;
        cx.notify();
        let service = self.backend.power_service();
        let read = self.backend.power_read.clone();
        let task = cx.background_executor().spawn(async move {
            // The helper's record says whether anything changed; only a
            // lost helper names none, and then this read before and after
            // decides whether History lists it.
            crate::helper::capture_write_probed(
                || match toggle {
                    MachineToggle::Hibernate => read.capabilities().ok().map(|c| c.hibernate),
                    MachineToggle::FastStartup => read.fast_startup().ok().flatten(),
                },
                || match toggle {
                    MachineToggle::Hibernate => service.set_hibernate(on),
                    MachineToggle::FastStartup => service.set_fast_startup(on),
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let (result, receipt) = task.await;
            // The journal, the toast and History first, page or no page.
            let journal = move |cx: &mut App| {
                let mut note = None;
                match result {
                    Ok(Some(change)) => record_change_ids(change, &receipt.ids, cx),
                    Ok(None) => {}
                    Err(e) => {
                        crate::helper::report_failure(
                            &receipt,
                            || format!("Could not change {}: {e}", toggle.title()),
                            cx,
                        );
                        if receipt.may_have_changed() {
                            note = Some((toggle, receipt.message_or(String::new)));
                        }
                        // The same op op-win records on success, from the
                        // value the switch showed.
                        let (text, key) = match toggle {
                            MachineToggle::Hibernate => ("Hibernate", "hibernate"),
                            MachineToggle::FastStartup => ("Fast Startup", "fast-startup"),
                        };
                        crate::helper::record_unsettled(
                            &format!("{text} turned {}", if on { "on" } else { "off" }),
                            vec![op_core::ChangeOp {
                                area: op_win::power::AREA_POWER.into(),
                                key: key.into(),
                                scope: op_core::Scope::Machine,
                                before: op_core::Value::Bool(!on),
                                after: op_core::Value::Bool(on),
                            }],
                            op_win::power::AREA_POWER,
                            crate::helper::Undo::ByRecord,
                            &receipt,
                            cx,
                        );
                    }
                }
                note
            };
            crate::helper::finish_write(&this, cx, journal, |p, note, cx| {
                p.machine_busy = None;
                if note.is_some() {
                    p.machine_note = note;
                }
                // Reload either way: a refused switch goes back to what is set.
                p.load(cx);
            });
        })
        .detach();
    }

    fn setting_row(&self, setting: PowerSetting, cx: &mut Context<Self>) -> Option<SettingRow> {
        let ac = self.dropdowns.get(&(setting, true))?;
        let t = cx.theme().clone();
        let side = |label: &'static str, d: &Dropdown| {
            div()
                .flex()
                .items_center()
                .gap(t.spacing.s)
                .child(
                    div()
                        .text_size(t.font.caption)
                        .text_color(t.colors.text_muted)
                        .child(label),
                )
                .child(div().w(SELECT_WIDTH).child(d.select.clone()))
        };
        let mut control = div().flex().items_center().gap(t.spacing.l);
        match self.dropdowns.get(&(setting, false)) {
            Some(dc) => {
                control = control
                    .child(side("Plugged in", ac))
                    .child(side("On battery", dc));
            }
            None => control = control.child(div().w(SELECT_WIDTH).child(ac.select.clone())),
        }
        Some(
            SettingRow::new(setting.title())
                .id(SharedString::from(format!("power-{}", setting.id())))
                .description(setting.description())
                .control(control),
        )
    }

    /// `None` for a group without rows. (It keeps its place in the list of
    /// sections, so the ones after it keep the indices `ANCHORS` names.)
    fn group_section(&self, group: SettingGroup, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = cx.theme().clone();
        let mut card = Card::new().id(SharedString::from(format!("power-card-{group:?}")));
        let mut any = false;
        for s in PowerSetting::ALL.into_iter().filter(|s| s.group() == group) {
            if let Some(row) = self.setting_row(s, cx) {
                card = card.child(row);
                any = true;
            }
        }
        if !any {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(t.spacing.s)
                .child(section_header(group.title(), cx).pb_0())
                .child(card)
                .into_any_element(),
        )
    }

    /// The seven anchored sections (plan, battery, timeouts, buttons,
    /// processor, devices, startup).
    /// One without anything to show (no battery, a group none of whose
    /// settings this PC has) is `None` and keeps its place.
    fn sections(&self, snap: &Snapshot, cx: &mut Context<Self>) -> Vec<Option<AnyElement>> {
        let t = cx.theme().clone();
        let muted = |text: String| {
            div()
                .text_size(t.font.caption)
                .text_color(t.colors.text_muted)
                .child(SharedString::from(text))
        };

        let active_kind = snap
            .plans
            .iter()
            .find(|p| p.id == snap.active)
            .map(PowerPlan::kind);
        let mut plan_card = Card::new().id("power-plan-card").child(
            SettingRow::new("Power plan")
                .id("power-plan")
                .description("The set of settings Windows uses")
                .control(div().w(SELECT_WIDTH).child(self.plan_select.clone())),
        );
        if let (Some(PlanKind::Balanced), Some(mode)) = (active_kind, self.mode) {
            plan_card = plan_card.child(
                SettingRow::new("Power mode")
                    .id("power-mode")
                    .description("Windows' mode slider. Change it in Windows Settings.")
                    .control(
                        div()
                            .flex()
                            .items_center()
                            .gap(t.spacing.m)
                            .child(muted(mode.label().to_string()))
                            .child(
                                Button::new("power-mode-open", "Change in Windows")
                                    .icon(icons::OPEN_EXTERNAL)
                                    .subtle()
                                    .on_click(|_, _, cx| open_indexed("ms.powersleep", cx)),
                            ),
                    ),
            );
        }
        let plan = div()
            .child(section_header("Plan", cx))
            .child(
                plan_card.footer(
                    LinkRow::new("power-open-windows", "Power Options in Windows")
                        .on_click(|_, _, cx| open_indexed("cp.Microsoft.PowerOptions", cx)),
                ),
            )
            .into_any_element();

        let battery = match &snap.battery {
            Some(b) => {
                let mut row = SettingRow::new("Battery")
                    .id("power-battery")
                    .description(battery_summary(b));
                if let Some(h) = b.health.and_then(|h| h.percent()) {
                    row = row.control(muted(format!("Health {h}% of design capacity")));
                }
                let section = div()
                    .flex()
                    .flex_col()
                    .gap(t.spacing.s)
                    .child(section_header("Battery", cx).pb_0())
                    .child(Card::new().id("power-battery-card").child(row))
                    .into_any_element();
                Some(section)
            }
            None => None,
        };

        let startup = {
            let status = crate::helper::admin_status(cx).narrowed(self.backend.admin_available());
            let admin = status.usable;
            let this = cx.entity().downgrade();
            let busy = self.machine_busy;
            let machine_switch = |id: &'static str, on: bool, toggle: MachineToggle| {
                let this = this.clone();
                let waiting = busy == Some(toggle);
                div()
                    .flex()
                    .items_center()
                    .gap(t.spacing.m)
                    .when(!admin, |el| {
                        el.child(muted(status.label_or_default().into()))
                    })
                    .when(waiting, |el| el.child(muted("Applying\u{2026}".into())))
                    .child(
                        Toggle::new(id, on, toggle.title())
                            .disabled(!admin || busy.is_some())
                            .on_change(move |on, _, cx| {
                                this.update(cx, |p, cx| p.set_machine(toggle, on, cx)).ok();
                            }),
                    )
            };
            let mut card = Card::new().id("power-startup-card");
            if let Some(on) = snap.fast_startup {
                let description = match &self.machine_note {
                    Some((MachineToggle::FastStartup, m)) => SharedString::from(m.clone()),
                    _ => "Start faster after shutting down. Takes effect at the next shutdown."
                        .into(),
                };
                card = card.child(
                    SettingRow::new("Fast Startup")
                        .id("power-fast-startup")
                        .description(description)
                        .control(machine_switch(
                            "power-fast-startup-toggle",
                            on,
                            MachineToggle::FastStartup,
                        )),
                );
            }
            // Off, hibernation can only be turned back on through the helper:
            // without it, the row shows only while hibernation is on.
            if snap.caps.hibernate || admin {
                let description: SharedString = match &self.machine_note {
                    Some((MachineToggle::Hibernate, m)) => m.clone().into(),
                    _ if snap.caps.hibernate => {
                        "Hibernate is available. Turning it off removes hiberfil.sys.".into()
                    }
                    _ => "Hibernate is off. Turning it on creates hiberfil.sys.".into(),
                };
                card = card.child(
                    SettingRow::new("Hibernation")
                        .id("power-hibernation")
                        .description(description)
                        .control(machine_switch(
                            "power-hibernation-toggle",
                            snap.caps.hibernate,
                            MachineToggle::Hibernate,
                        )),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(t.spacing.s)
                .child(section_header("Startup and hibernation", cx).pb_0())
                .child(card)
                .into_any_element()
        };

        vec![
            Some(plan),
            battery,
            self.group_section(SettingGroup::Timeouts, cx),
            self.group_section(SettingGroup::Buttons, cx),
            self.group_section(SettingGroup::Processor, cx),
            self.group_section(SettingGroup::Devices, cx),
            Some(startup),
        ]
    }
}

impl Render for PowerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let this = cx.entity().downgrade();
        let header = scaffold::header_with_actions(
            "Power",
            Some("Choose a plan and fine-tune it. Changes apply at once and can be undone."),
            Button::new("power-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    this.update(cx, |p, cx| p.load(cx)).ok();
                }),
            cx,
        )
        .into_any_element();

        let body: Vec<Option<AnyElement>> = match (&self.load, &self.snap) {
            (Load::Failed(e), _) => vec![Some(
                div()
                    .text_color(t.colors.warning)
                    .child(format!("Power settings could not be read: {e}"))
                    .into_any_element(),
            )],
            (_, None) => vec![Some(
                div()
                    .text_color(t.colors.text_muted)
                    .child("Reading power settings…")
                    .into_any_element(),
            )],
            (_, Some(snap)) => self.sections(snap, cx),
        };

        let mut sections = vec![Some(header)];
        sections.extend(body);
        scaffold::body_sparse("power-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::system::fakes;
    use crate::state::{Services, undo_change};
    use crate::test_support::setup;
    use gpui::{TestAppContext, VisualTestContext};
    use op_win::power::{BatteryHealth, PowerHelperRequest};

    fn open(cx: &mut TestAppContext) -> (Entity<PowerPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| PowerPage::new(None, w, cx));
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

    fn toasts(cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| cx.global::<Services>().toasts.read(cx).len())
    }

    #[test]
    fn rows_are_gated_on_hardware_not_on_hidden_flags() {
        let desktop = fakes().power.capabilities().unwrap();
        assert!(!visible(PowerSetting::LidClose, &desktop));
        assert!(visible(PowerSetting::Sleep, &desktop));
        assert!(visible(PowerSetting::BoostMode, &desktop));
        let none = PowerCaps {
            sleep: false,
            hibernate: false,
            power_button: false,
            ..desktop
        };
        assert!(!visible(PowerSetting::Sleep, &none));
        assert!(!visible(PowerSetting::Hibernate, &none));
        assert!(!visible(PowerSetting::PowerButton, &none));
    }

    #[test]
    fn battery_summary_reads_well() {
        let mut b = BatteryStatus {
            percent: Some(64),
            on_ac: false,
            charging: false,
            minutes_left: Some(185),
            saver_on: true,
            health: Some(BatteryHealth {
                design_mwh: 1,
                full_mwh: 1,
            }),
        };
        assert_eq!(
            battery_summary(&b),
            "64% · on battery · 3h 05m left · battery saver on"
        );
        b.on_ac = true;
        b.charging = true;
        b.percent = None;
        b.saver_on = false;
        assert_eq!(battery_summary(&b), "Charge unknown · charging");
    }

    #[test]
    fn every_select_on_the_page_has_one_width() {
        let (mut cx, _) = setup("power-selects", None, None);
        let (_page, cx) = open(&mut cx);
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(2400.)));
        cx.run_until_parked();
        let plan = cx
            .debug_bounds("select-Power plan")
            .expect("the plan select is painted");
        let setting = cx
            .debug_bounds(
                format!("select-{} (plugged in)", PowerSetting::DisplayOff.title()).leak(),
            )
            .expect("a setting's select is painted");
        assert_eq!(plan.size.width, SELECT_WIDTH);
        assert_eq!(setting.size.width, SELECT_WIDTH);
        assert_eq!(plan.right(), setting.right(), "and one right edge");
    }

    #[test]
    fn a_section_this_pc_lacks_leaves_no_gap_behind() {
        // The fake is a desktop: no battery section between the plan and
        // the timeouts.
        let (mut cx, _) = setup("power-gaps", None, None);
        let (page, cx) = open(&mut cx);
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(2400.)));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| page.read(cx).snap.as_ref().unwrap().battery.is_none()));
        let card = |cx: &mut VisualTestContext, id: &'static str| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} is painted"))
        };
        let plan = card(cx, "power-plan-card");
        let timeouts = card(cx, "power-card-Timeouts");
        let buttons = card(cx, "power-card-Buttons");
        // From one card to the next there is a gap and a heading, with or
        // without an absent section between them.
        let across_absent = timeouts.top() - plan.bottom();
        let plain = buttons.top() - timeouts.bottom();
        assert!(
            (across_absent - plain).abs() < gpui::px(0.5),
            "{across_absent:?} against {plain:?}"
        );
    }

    #[test]
    fn the_page_loads_plan_and_settings_without_a_battery() {
        let (mut cx, _) = setup("power-load", None, None);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert_eq!(p.load, Load::Ready);
            assert_eq!(p.snap.as_ref().unwrap().plans.len(), 4);
            assert_eq!(p.mode, Some(PowerMode::Balanced));
            // A desktop: plugged-in controls only, no lid row.
            assert!(p.dropdowns.contains_key(&(PowerSetting::DisplayOff, true)));
            assert!(!p.dropdowns.contains_key(&(PowerSetting::DisplayOff, false)));
            assert!(!p.dropdowns.contains_key(&(PowerSetting::LidClose, true)));
            // A setting this PC lacks has no row.
            assert!(
                !p.dropdowns
                    .contains_key(&(PowerSetting::PcieLinkState, true))
            );
        });
    }

    #[test]
    fn a_laptop_gets_both_sides_and_the_lid_row() {
        let (mut cx, _) = setup("power-laptop", None, None);
        fakes().power.make_laptop();
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            let p = page.read(cx);
            assert!(p.dropdowns.contains_key(&(PowerSetting::LidClose, true)));
            assert!(p.dropdowns.contains_key(&(PowerSetting::LidClose, false)));
            assert!(p.snap.as_ref().unwrap().battery.is_some());
        });
    }

    #[test]
    fn a_read_failure_shows_an_error_state() {
        let (mut cx, _) = setup("power-fail", None, None);
        fakes().power.set_fail_reads(true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| assert!(matches!(page.read(cx).load, Load::Failed(_))));
    }

    fn setting_value(
        page: &Entity<PowerPage>,
        s: PowerSetting,
        cx: &mut VisualTestContext,
    ) -> AcDc {
        cx.update(|_, cx| {
            page.read(cx)
                .snap
                .as_ref()
                .unwrap()
                .settings
                .iter()
                .find(|(x, _)| *x == s)
                .unwrap()
                .1
        })
    }

    #[test]
    fn changing_a_timeout_is_one_step_with_undo() {
        let (mut cx, _) = setup("power-timeout", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        let ix = cx.update(|_, cx| {
            page.read(cx).dropdowns[&(PowerSetting::DisplayOff, true)]
                .values
                .iter()
                .position(|v| *v == 900)
                .unwrap()
        });
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.choose_value(PowerSetting::DisplayOff, true, ix, cx)
            })
        });
        cx.run_until_parked();
        let id = PlanId::BALANCED;
        assert_eq!(
            f.power.value(id, PowerSetting::DisplayOff),
            Some(AcDc { ac: 900, dc: 600 })
        );
        assert_eq!(journal_len(cx), 1);
        assert_eq!(toasts(cx), 1, "the Undo toast");
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(
            f.power.value(id, PowerSetting::DisplayOff),
            Some(AcDc { ac: 300, dc: 600 })
        );
        assert_eq!(setting_value(&page, PowerSetting::DisplayOff, cx).ac, 300);
    }

    #[test]
    fn switching_the_plan_reloads_and_undoes() {
        let (mut cx, _) = setup("power-plan", None, None);
        let (page, cx) = open(&mut cx);
        let f = fakes();
        cx.update(|_, cx| page.update(cx, |p, cx| p.choose_plan(1, cx)));
        cx.run_until_parked();
        assert_eq!(f.power.active(), PlanId::HIGH_PERFORMANCE);
        assert_eq!(journal_len(cx), 1);
        cx.update(|_, cx| {
            assert_eq!(
                page.read(cx).snap.as_ref().unwrap().active,
                PlanId::HIGH_PERFORMANCE
            )
        });
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert_eq!(f.power.active(), PlanId::BALANCED);
        cx.update(|_, cx| {
            assert_eq!(
                page.read(cx).snap.as_ref().unwrap().active,
                PlanId::BALANCED
            )
        });
    }

    #[test]
    fn a_refused_write_toasts_and_journals_nothing() {
        let (mut cx, _) = setup("power-refused", None, None);
        let (page, cx) = open(&mut cx);
        fakes().power.set_fail_writes(true);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| p.choose_value(PowerSetting::Sleep, true, 3, cx))
        });
        cx.run_until_parked();
        assert_eq!(journal_len(cx), 0);
        assert_eq!(toasts(cx), 1);
        assert_eq!(
            fakes().power.value(PlanId::BALANCED, PowerSetting::Sleep),
            Some(AcDc { ac: 0, dc: 900 })
        );
    }

    #[test]
    fn machine_toggles_need_the_helper_and_nothing_changes() {
        let (mut cx, _) = setup("power-machine", None, None);
        let (_page, _cx) = open(&mut cx);
        let svc = current_backend().power_service();
        let e = svc.set_fast_startup(false).unwrap_err();
        assert!(matches!(e, op_win::power::PowerError::NeedsHelper(r)
            if matches!(*r, PowerHelperRequest::SetFastStartup { enabled: false, expected_current: true })));
        assert!(fakes().power.log().is_empty());
    }

    // ---- end to end: page → session → in-process helper → shared fakes ----

    use crate::helper::channels::HelperPower;
    use crate::helper::testing::{InProcess, over_win::WinPower};
    use crate::state::{redo_change, shown_toasts};
    use std::sync::{Arc, Mutex};

    /// Puts the in-process helper behind the page: its handler writes the
    /// same fake the page reads. Call before `open`.
    fn with_helper(cx: &mut TestAppContext) -> InProcess {
        let f = fakes();
        f.set_admin(true);
        let power = f.power.clone();
        let h = InProcess::with_backends(move || {
            let sys = Arc::new(Mutex::new(op_helper::backend::fake::FakeSystem::default()));
            let mut b = op_helper::backend::fake::backends(&sys, Default::default());
            b.power = Box::new(WinPower(power.clone()));
            b
        });
        let session = h.session();
        *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(session.clone())));
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        h
    }

    fn hibernate_now() -> bool {
        fakes().power.capabilities().unwrap().hibernate
    }

    fn last_toast(cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    fn helper_ids(cx: &mut VisualTestContext) -> Option<Vec<u64>> {
        cx.update(|_, cx| {
            let j = cx.global::<Services>().journal.clone();
            let e = j.lock().unwrap().entry(op_core::ChangeId(1)).unwrap();
            crate::helper::decode_ids(e.ext.as_deref())
        })
    }

    #[test]
    fn hibernation_goes_through_the_helper_and_undoes_through_its_journal() {
        let (mut cx, _) = setup("power-e2e", None, None);
        let h = with_helper(&mut cx);
        let (page, cx) = open(&mut cx);
        assert!(hibernate_now());
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        cx.run_until_parked();
        assert!(!hibernate_now());
        assert_eq!(h.launches(), 1);
        assert_eq!(journal_len(cx), 1);
        let ids = helper_ids(cx).expect("the entry keeps the helper's journal id");
        assert_eq!(ids.len(), 1);
        assert_eq!(h.journal.records().len(), 1);

        // Undo goes to the helper's journal, not to a new forward change.
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(hibernate_now());
        let records = h.journal.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].entry.undoes, Some(ids[0]));

        cx.update(|_, cx| redo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(!hibernate_now());
        assert_eq!(h.journal.records().len(), 3);
        assert_eq!(h.launches(), 1, "one prompt for the whole session");
        page.read_with(cx, |p, _| {
            assert!(
                !p.snap.as_ref().unwrap().caps.hibernate,
                "the page reloaded"
            )
        });
    }

    #[test]
    fn a_declined_prompt_changes_nothing_and_says_so() {
        let (mut cx, _) = setup("power-declined", None, None);
        let h = with_helper(&mut cx);
        h.set(|o| o.decline = true);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::FastStartup, false, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(fakes().power.fast_startup().unwrap(), Some(true));
        assert_eq!(journal_len(cx), 0);
        assert!(last_toast(cx).contains("declined"), "{}", last_toast(cx));
        page.read_with(cx, |p, _| {
            assert_eq!(
                p.snap.as_ref().unwrap().fast_startup,
                Some(true),
                "switch back"
            )
        });
    }

    #[test]
    fn a_helper_crash_mid_change_is_reported_and_the_next_change_relaunches() {
        let (mut cx, _) = setup("power-crash", None, None);
        let h = with_helper(&mut cx);
        let (page, cx) = open(&mut cx);
        h.journal.crash_on_next_finish();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("may or may not"),
            "{}",
            last_toast(cx)
        );
        // In History, marked as not confirmed: its outcome is not known.
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1);
        assert_eq!(
            r[0].description,
            "Hibernate turned off (sent to Windows, not confirmed when it was made)"
        );
        // A lost helper names no record, so there is nothing to undo by;
        // it is listed because the read afterwards shows it moved.
        assert!(r[0].ids.is_empty() && !r[0].undoable);
        // The page shows what is really set: the helper had applied it.
        page.read_with(cx, |p, _| assert!(!p.snap.as_ref().unwrap().caps.hibernate));

        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, true, cx)
            })
        });
        cx.run_until_parked();
        assert!(hibernate_now());
        assert_eq!(h.launches(), 2, "a new helper, with a new prompt");
        assert_eq!(journal_len(cx), 2);
    }

    #[test]
    fn a_version_mismatch_changes_nothing() {
        let (mut cx, _) = setup("power-version", None, None);
        let h = with_helper(&mut cx);
        h.set(|o| o.version = op_proto::PROTOCOL_VERSION + 1);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        cx.run_until_parked();
        assert!(hibernate_now());
        assert_eq!(journal_len(cx), 0);
        assert!(last_toast(cx).contains("different versions"));
    }

    #[test]
    fn undo_after_the_setting_changed_is_refused_calmly() {
        let (mut cx, _) = setup("power-stale", None, None);
        let h = with_helper(&mut cx);
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        cx.run_until_parked();
        // Something else turns it back on.
        op_win::power::PowerMachineWrite::set_hibernate(&fakes().power, true, false).unwrap();
        cx.update(|_, cx| undo_change(op_core::ChangeId(1), cx));
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("changed since"),
            "{}",
            last_toast(cx)
        );
        assert!(hibernate_now(), "the newer value stays");
        assert_eq!(h.journal.records().len(), 1, "nothing undone");
    }

    #[test]
    fn the_switches_wait_and_read_the_helpers_replies_truthfully() {
        use crate::helper::testing::{Scripted, os};
        use op_proto::os_code;
        let (mut cx, _) = setup("power-replies", None, None);
        let f = fakes();
        f.set_admin(true);
        let power = f.power.clone();
        let h = Scripted::new(move |_| {
            // Windows took it, but it did not read back in time; it had
            // landed after all.
            op_win::power::PowerMachineWrite::set_hibernate(&power, false, true).unwrap();
            Err(os(os_code::UNCONFIRMED))
        });
        *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(h.session())));
        let (page, cx) = open(&mut cx);
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        page.read_with(cx, |p, _| {
            assert_eq!(p.machine_busy, Some(MachineToggle::Hibernate))
        });
        cx.run_until_parked();
        assert!(last_toast(cx).contains("could not be confirmed"));
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(
            (r[0].ids == [crate::helper::testing::RECORD])
                && r[0].description.starts_with("Hibernate turned off")
        );
        page.read_with(cx, |p, _| {
            assert!(p.machine_busy.is_none());
            assert!(
                !p.snap.as_ref().unwrap().caps.hibernate,
                "re-read: it is off"
            );
            let (which, note) = p.machine_note.clone().unwrap();
            assert_eq!(which, MachineToggle::Hibernate);
            assert!(note.contains("could not be confirmed"));
        });

        h.answer(|_| Err(os(os_code::RESTART_REQUIRED)));
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::FastStartup, false, cx)
            })
        });
        cx.run_until_parked();
        let t = last_toast(cx);
        assert!(
            t.contains("takes effect after a restart") && !t.contains("Could not"),
            "{t}"
        );
        page.read_with(cx, |p, _| {
            assert_eq!(
                p.machine_note.clone().unwrap().0,
                MachineToggle::FastStartup
            )
        });

        h.answer(|_| {
            Err(op_proto::HelperError::policy(
                "hibernation is managed by your organisation",
            ))
        });
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, true, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(
            last_toast(cx),
            "Hibernation is managed by your organisation."
        );
        page.read_with(cx, |p, _| assert!(p.machine_note.is_none()));
    }

    #[test]
    fn the_entries_replace_real_index_ids() {
        for e in ENTRIES {
            for id in e.replaces {
                assert!(op_core::index::by_id(id).is_some(), "{id}");
            }
        }
    }

    #[test]
    fn an_error_code_is_recorded_only_if_the_switch_moved() {
        use crate::helper::testing::{Scripted, os, recorded};
        let (mut cx, _) = setup("power-error-code", None, None);
        let f = fakes();
        f.set_admin(true);
        let h = Scripted::new(|_| Err(crate::helper::testing::aborted(5)));
        *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(h.session())));
        let (page, cx) = open(&mut cx);
        let off = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                page.update(cx, |p, cx| {
                    p.set_machine(MachineToggle::Hibernate, false, cx)
                })
            });
            cx.run_until_parked();
        };
        off(cx);
        let t = last_toast(cx);
        assert!(
            t.contains("error 5") && t.contains("nothing was changed"),
            "{t}"
        );
        assert!(hibernate_now());
        assert!(recorded(cx).is_empty(), "no History entry for nothing");
        // No record (refused before the write): the same.
        h.answer(|_| Err(crate::helper::testing::not_recorded(5)));
        off(cx);
        assert!(last_toast(cx).contains("nothing was changed"));
        assert!(recorded(cx).is_empty());

        let power = f.power.clone();
        h.answer(move |_| {
            op_win::power::PowerMachineWrite::set_hibernate(&power, false, true).unwrap();
            Err(os(5))
        });
        off(cx);
        assert!(last_toast(cx).contains("made in part"));
        let r = recorded(cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!((r[0].ids == [crate::helper::testing::RECORD]) && r[0].undoable);
    }

    #[test]
    fn a_lost_helper_says_only_what_was_seen() {
        use crate::helper::testing::{Scripted, recorded};
        let (mut cx, _) = setup("power-lost", None, None);
        let f = fakes();
        f.set_admin(true);
        let h = Scripted::new(|_| Ok(op_proto::Reply::Done));
        *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(h.session())));
        let (page, cx) = open(&mut cx);
        h.lose_next();
        cx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        cx.run_until_parked();
        let t = last_toast(cx);
        assert!(
            t.contains("still reads as before") && t.contains("lands later"),
            "{t}"
        );
        assert!(
            !t.contains("nothing was changed"),
            "it may still change: {t}"
        );
        assert!(hibernate_now());
        assert!(recorded(cx).is_empty());
    }

    /// Turns hibernation off and leaves the page before the helper answers.
    fn hibernate_off_then_leave(cx: &mut TestAppContext) {
        let (page, vcx) = open(cx);
        vcx.update(|_, cx| {
            page.update(cx, |p, cx| {
                p.set_machine(MachineToggle::Hibernate, false, cx)
            })
        });
        crate::helper::testing::leave(page, vcx);
        cx.run_until_parked();
    }

    #[test]
    fn a_confirmed_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{recorded, undo_newest};
        let (mut cx, _) = setup("power-left-confirmed", None, None);
        let _h = with_helper(&mut cx);
        hibernate_off_then_leave(&mut cx);
        assert!(!hibernate_now());
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && !r[0].ids.is_empty(), "{r:?}");
        undo_newest(&mut cx);
        assert!(hibernate_now(), "undone through the helper");
    }

    #[test]
    fn other_answers_after_the_page_was_left_reach_history() {
        use crate::helper::testing::{
            RECORD, Scripted, aborted, newest_toast, not_recorded, os, recorded,
        };
        // Unknown: an unsettled entry with its record.
        let (mut cx, _) = setup("power-left-unknown", None, None);
        let f = fakes();
        f.set_admin(true);
        let h = Scripted::new(|_| Err(os(op_proto::os_code::UNCONFIRMED)));
        *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(h.session())));
        hibernate_off_then_leave(&mut cx);
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [RECORD], "{r:?}");
        // Aborted or no record: nothing.
        for e in [aborted(5), not_recorded(5)] {
            let (mut cx, _) = setup("power-left-refused", None, None);
            let f = fakes();
            f.set_admin(true);
            let h = Scripted::new(move |_| Err(e.clone()));
            *f.machine.lock().unwrap() = Some(Arc::new(HelperPower(h.session())));
            hibernate_off_then_leave(&mut cx);
            assert!(recorded(&mut cx).is_empty());
            assert!(newest_toast(&mut cx).contains("nothing was changed"));
        }
    }

    // ================= plan values through the helper =================

    use crate::helper::testing::{Scripted, history_rows, recorded, undo_newest};
    use op_helper::backend::{BResult, BackendError, PowerBackend, PowerRange};
    use op_proto::{Guid, PowerSettingId, PowerSource};
    use op_win::power::{PowerError as PErr, PowerUserWrite};

    /// Windows denying the UI process every plan write.
    struct Denied;

    impl PowerUserWrite for Denied {
        fn set_active_plan(&self, _: PlanId) -> Result<(), PErr> {
            Err(PErr::AccessDenied("denied".into()))
        }

        fn write_setting(&self, _: PlanId, _: PowerSetting, _: AcDc) -> Result<(), PErr> {
            Err(PErr::AccessDenied("denied".into()))
        }
    }

    /// The helper's power backend over the page's fake: what the helper
    /// writes is what the page reads. (Hibernate and Fast Startup go to the
    /// same fake as in the other tests.)
    struct Bridge(op_win::power::FakePower);

    impl Bridge {
        fn find(&self, scheme: Guid, id: PowerSettingId) -> Option<(PlanId, PowerSetting)> {
            let plan = self
                .0
                .plans()
                .ok()?
                .into_iter()
                .map(|p| p.id)
                .find(|p| Guid::from_u128(p.0) == scheme)?;
            let setting = PowerSetting::ALL.into_iter().find(|s| {
                Guid::from_u128(s.subgroup()) == id.subgroup
                    && Guid::from_u128(s.guid()) == id.setting
            })?;
            Some((plan, setting))
        }
    }

    impl PowerBackend for Bridge {
        fn hibernation(&self) -> BResult<bool> {
            Ok(self
                .0
                .capabilities()
                .map_err(|_| BackendError::Os(1))?
                .hibernate)
        }
        fn set_hibernation(&mut self, _: bool) -> BResult<()> {
            Err(BackendError::NotImplemented)
        }
        fn fast_startup(&self) -> BResult<bool> {
            Err(BackendError::NotImplemented)
        }
        fn set_fast_startup(&mut self, _: bool) -> BResult<()> {
            Err(BackendError::NotImplemented)
        }
        fn power_value(
            &self,
            scheme: Guid,
            id: PowerSettingId,
            source: PowerSource,
        ) -> BResult<Option<u32>> {
            let Some((plan, setting)) = self.find(scheme, id) else {
                return Ok(None);
            };
            let v = self
                .0
                .setting(plan, setting)
                .map_err(|_| BackendError::Os(1))?
                .ok_or(BackendError::Os(2))?;
            Ok(Some(match source {
                PowerSource::Ac => v.ac,
                PowerSource::Dc => v.dc,
            }))
        }
        fn power_range(&self, id: PowerSettingId) -> BResult<PowerRange> {
            let a = op_proto::allowed_power_setting(&id).ok_or(BackendError::Os(2))?;
            Ok(PowerRange {
                min: 0,
                max: a.max,
                increment: 1,
            })
        }
        fn set_power_value(
            &mut self,
            scheme: Guid,
            id: PowerSettingId,
            source: PowerSource,
            value: u32,
        ) -> BResult<()> {
            let (plan, setting) = self.find(scheme, id).ok_or(BackendError::Os(2))?;
            let mut v = self
                .0
                .setting(plan, setting)
                .map_err(|_| BackendError::Os(1))?
                .ok_or(BackendError::Os(2))?;
            match source {
                PowerSource::Ac => v.ac = value,
                PowerSource::Dc => v.dc = value,
            }
            // The fake itself, not the denying wrapper the page holds.
            PowerUserWrite::write_setting(&self.0, plan, setting, v)
                .map_err(|_| BackendError::Os(5))
        }
    }

    /// An in-process helper over the page's fake power, with the page's own
    /// writes denied. The helper is available (an installed copy).
    fn denied_with_helper(cx: &mut TestAppContext) -> InProcess {
        let f = fakes();
        f.set_admin(true);
        let power = f.power.clone();
        let h = InProcess::with_backends(move || {
            let sys = Arc::new(Mutex::new(op_helper::backend::fake::FakeSystem::default()));
            let mut b = op_helper::backend::fake::backends(&sys, Default::default());
            b.power = Box::new(Bridge(power.clone()));
            b
        });
        let session = h.session();
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        h
    }

    /// Opens the page with its writes denied.
    fn open_denied(cx: &mut TestAppContext) -> (Entity<PowerPage>, &mut VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| {
            let mut p = PowerPage::new(None, w, cx);
            p.backend.power_user = Arc::new(Denied);
            p.load(cx);
            p
        });
        vcx.run_until_parked();
        (page, vcx)
    }

    fn pick(
        page: &Entity<PowerPage>,
        cx: &mut VisualTestContext,
        s: PowerSetting,
        ac: bool,
        want: u32,
    ) {
        let ix = cx.update(|_, cx| {
            page.read(cx).dropdowns[&(s, ac)]
                .values
                .iter()
                .position(|v| *v == want)
                .unwrap()
        });
        cx.update(|_, cx| page.update(cx, |p, cx| p.choose_value(s, ac, ix, cx)));
        cx.run_until_parked();
    }

    #[test]
    fn a_denied_write_goes_to_the_helper_and_undoes_through_its_journal() {
        let (mut cx, _) = setup("power-v-helper", None, None);
        let h = denied_with_helper(&mut cx);
        fakes().power.make_laptop();
        let (page, cx) = open_denied(&mut cx);
        assert_eq!(h.launches(), 0, "opening the page raised a prompt");
        pick(&page, cx, PowerSetting::DisplayOff, true, 900);
        assert_eq!(h.launches(), 1, "one prompt, at the first change");
        let id = PlanId::BALANCED;
        assert_eq!(
            fakes().power.value(id, PowerSetting::DisplayOff),
            Some(AcDc { ac: 900, dc: 600 })
        );
        // The page shows it.
        assert_eq!(setting_value(&page, PowerSetting::DisplayOff, cx).ac, 900);
        // History has it with the helper's id, and says what changed.
        let r = recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(
            r[0].description.starts_with("Turn off the display"),
            "{}",
            r[0].description
        );
        assert!(r[0].description.contains("plugged in"));
        assert!(r[0].undoable);
        assert_eq!(r[0].ids.len(), 1, "the entry keeps the helper's id");
        assert_eq!(h.journal.records().len(), 1);
        // Undo goes through the helper, without a second prompt.
        undo_newest(cx);
        assert_eq!(
            fakes().power.value(id, PowerSetting::DisplayOff),
            Some(AcDc { ac: 300, dc: 600 })
        );
        assert_eq!(setting_value(&page, PowerSetting::DisplayOff, cx).ac, 300);
        assert_eq!(h.launches(), 1);
        // The other side is one request of its own.
        pick(&page, cx, PowerSetting::DisplayOff, false, 1200);
        assert_eq!(
            fakes().power.value(id, PowerSetting::DisplayOff),
            Some(AcDc { ac: 300, dc: 1200 })
        );
        assert!(recorded(cx)[0].description.contains("on battery"));
    }

    /// Windows letting the value in and then denying the last step (the
    /// battery value, or re-applying the plan).
    struct DeniedAfterWriting(op_win::power::FakePower);

    impl PowerUserWrite for DeniedAfterWriting {
        fn set_active_plan(&self, _: PlanId) -> Result<(), PErr> {
            Err(PErr::AccessDenied("denied".into()))
        }

        fn write_setting(&self, plan: PlanId, s: PowerSetting, v: AcDc) -> Result<(), PErr> {
            PowerUserWrite::write_setting(&self.0, plan, s, v)?;
            Err(PErr::AccessDenied("denied at the last step".into()))
        }
    }

    #[test]
    fn a_denial_after_the_value_took_effect_is_recorded_and_never_goes_to_the_helper() {
        let (mut cx, _) = setup("power-v-partial", None, None);
        let h = denied_with_helper(&mut cx);
        fakes().power.make_laptop();
        let (page, vcx) = cx.add_window_view(|w, cx| {
            let mut p = PowerPage::new(None, w, cx);
            p.backend.power_user = Arc::new(DeniedAfterWriting(fakes().power.clone()));
            p.load(cx);
            p
        });
        vcx.run_until_parked();
        let cx = vcx;
        pick(&page, cx, PowerSetting::DisplayOff, true, 900);
        assert_eq!(h.launches(), 0, "no prompt for nothing");
        assert!(h.journal.records().is_empty());
        assert_eq!(
            fakes()
                .power
                .value(PlanId::BALANCED, PowerSetting::DisplayOff),
            Some(AcDc { ac: 900, dc: 600 }),
            "the value is in effect"
        );
        let r = recorded(cx);
        assert_eq!(r.len(), 1, "and it is in History");
        assert!(r[0].ids.is_empty() && r[0].undoable);
        // (The entry's own Undo toast comes with it.)
        let all = cx.update(|_, cx| shown_toasts(cx));
        let t = all
            .iter()
            .find(|t| t.contains("refused part of it"))
            .unwrap_or_else(|| panic!("no toast says it: {all:?}"));
        assert!(t.contains("denied at the last step"), "{t}");
        assert_eq!(setting_value(&page, PowerSetting::DisplayOff, cx).ac, 900);
    }

    #[test]
    fn a_write_windows_allows_never_reaches_the_helper() {
        let (mut cx, _) = setup("power-v-local", None, None);
        let h = denied_with_helper(&mut cx);
        // The page's own writes work (as on most PCs).
        let (page, cx) = open(&mut cx);
        pick(&page, cx, PowerSetting::DisplayOff, true, 900);
        assert_eq!(h.launches(), 0);
        assert!(h.journal.records().is_empty());
        assert_eq!(
            fakes()
                .power
                .value(PlanId::BALANCED, PowerSetting::DisplayOff),
            Some(AcDc { ac: 900, dc: 600 })
        );
        assert!(
            recorded(cx)[0].ids.is_empty(),
            "undone by the page, not the helper"
        );
    }

    #[test]
    fn a_copy_that_cannot_start_the_helper_says_why_and_sends_nothing() {
        let (mut cx, _) = setup("power-v-off", None, None);
        let f = fakes();
        f.set_admin(true);
        let h = Scripted::new(|_| Err(op_proto::HelperError::Unsupported));
        h.set_unavailable(Some(crate::helper::Unavailable::NotPermitted));
        h.serve_history(&mut cx);
        // The start-up check has run (the app does it at start).
        cx.update(|cx| cx.global::<Services>().helper.clone())
            .check();
        let (page, cx) = open_denied(&mut cx);
        pick(&page, cx, PowerSetting::DisplayOff, true, 900);
        let t = last_toast(cx);
        assert!(
            t.contains("Windows does not let your account change it"),
            "{t}"
        );
        assert!(t.contains(crate::helper::status::DEV_BUILD_OFF), "{t}");
        assert!(h.requests().is_empty());
        assert_eq!(h.launches(), 0);
        assert!(recorded(cx).is_empty());
        assert_eq!(
            f.power.value(PlanId::BALANCED, PowerSetting::DisplayOff),
            Some(AcDc { ac: 300, dc: 600 })
        );
    }

    #[test]
    fn a_declined_prompt_changes_nothing_and_a_conflict_is_explained_not_retried() {
        let (mut cx, _) = setup("power-v-answers", None, None);
        let h = denied_with_helper(&mut cx);
        let (page, cx) = open_denied(&mut cx);
        // Declined.
        h.set(|o| o.decline = true);
        pick(&page, cx, PowerSetting::Sleep, true, 900);
        assert!(last_toast(cx).contains("declined"), "{}", last_toast(cx));
        assert!(recorded(cx).is_empty());
        assert_eq!(
            fakes().power.value(PlanId::BALANCED, PowerSetting::Sleep),
            Some(AcDc { ac: 0, dc: 900 })
        );
        h.set(|o| o.decline = false);
        // Changed outside after the page read it: the helper's guard says so.
        PowerUserWrite::write_setting(
            &fakes().power,
            PlanId::BALANCED,
            PowerSetting::Sleep,
            AcDc { ac: 1800, dc: 900 },
        )
        .unwrap();
        let launches = h.launches();
        pick(&page, cx, PowerSetting::Sleep, true, 600);
        let t = last_toast(cx);
        assert!(t.contains("has changed since it was read"), "{t}");
        assert_eq!(
            fakes().power.value(PlanId::BALANCED, PowerSetting::Sleep),
            Some(AcDc { ac: 1800, dc: 900 }),
            "the newer value stays"
        );
        assert_eq!(h.journal.records().len(), 0, "nothing was retried");
        assert!(h.launches() <= launches + 1);
        assert!(recorded(cx).is_empty());
        // The page shows what is set.
        assert_eq!(setting_value(&page, PowerSetting::Sleep, cx).ac, 1800);
    }

    #[test]
    fn an_unusable_history_is_not_stated_as_a_cause() {
        let (mut cx, _) = setup("power-v-journal", None, None);
        denied_with_helper(&mut cx);
        let (page, cx) = open_denied(&mut cx);
        // A scripted helper answers "no usable history, nothing recorded".
        let s = Scripted::new(|r| match r {
            op_proto::Request::SetPowerSetting { .. } => {
                Err(op_proto::HelperError::JournalUnavailable {
                    record: op_proto::WriteRecord::NotRecorded,
                })
            }
            _ => Err(op_proto::HelperError::Unsupported),
        });
        s.serve_history(cx);
        pick(&page, cx, PowerSetting::Sleep, true, 900);
        assert_eq!(last_toast(cx), power_helper::HISTORY_UNUSABLE);
        assert!(last_toast(cx).contains("may be"));
        assert!(recorded(cx).is_empty());
    }

    #[test]
    fn a_refusal_shows_the_helpers_reason() {
        let (mut cx, _) = setup("power-v-refused", None, None);
        denied_with_helper(&mut cx);
        let (page, cx) = open_denied(&mut cx);
        let s = Scripted::new(|r| match r {
            op_proto::Request::SetPowerSetting { .. } => Err(op_proto::HelperError::PolicyDenied {
                reason: "this setting is not changed from here".into(),
            }),
            _ => Err(op_proto::HelperError::Unsupported),
        });
        s.serve_history(cx);
        pick(&page, cx, PowerSetting::Sleep, true, 900);
        let t = last_toast(cx);
        assert!(t.contains("not changed from here"), "{t}");
        assert!(recorded(cx).is_empty());
        assert_eq!(s.requests().len(), 1);
    }

    #[test]
    fn a_second_change_waits_while_one_is_with_the_helper() {
        let (mut cx, _) = setup("power-v-inflight", None, None);
        let h = denied_with_helper(&mut cx);
        let (page, cx) = open_denied(&mut cx);
        cx.update(|_, cx| page.update(cx, |p, _| p.value_in_flight.store(true, Ordering::SeqCst)));
        pick(&page, cx, PowerSetting::Sleep, true, 900);
        assert!(
            last_toast(cx).contains("Another change is waiting"),
            "{}",
            last_toast(cx)
        );
        assert_eq!(h.launches(), 0);
        assert!(history_rows(cx).is_empty());
    }
}
