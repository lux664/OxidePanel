//! Network overview: what the connection is doing right now. Adapters with
//! their addresses (one click to copy), enable or disable, public or private
//! network type, DHCP versus a static IPv4 address, and the DNS cache flush.

use super::dns::admin_off;
use super::{
    APPLYING, Load, Note, Outcome, copy_text, failed_card, glyph, load, machine, message_card,
    status_banner, write,
};
use crate::helper::status::AdminStatus;
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::shell::{close_dialog, show_dialog};
use crate::state::GlobalState;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Dialog, Segmented, Select, SelectEvent, SettingRow, TextInput, Toggle,
    section_header,
};
use op_ui::icons;
use op_win::network::{
    AdapterInfo, AdapterKind, AdapterStatus, Guid, HelperRequest, IpEntry, Ipv4Config, NetCategory,
    NetError, NetProfile, NetService, is_global_v6,
};
use std::net::IpAddr;

pub(super) const ID: PageId = PageId::new("network.overview");
const CAT: Category = Category::Network;

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "Network",
    description: "What your connection is doing: adapters, addresses, network type",
    category: CAT,
    icon: glyph::ETHERNET,
    entries: ENTRIES,
    build,
};

const ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.overview.status",
        "Network status and IP address",
        "Adapters, IP address, gateway, DNS servers and MAC address, with copy buttons",
        &[
            "ip address",
            "ipconfig",
            "my ip",
            "connected",
            "internet",
            "gateway",
            "mac address",
            "link speed",
            "ethernet",
            "adapter",
            "connection",
        ],
        CAT,
        SettingTarget::anchor(ID, "adapters"),
    )
    .replacing(&["ms.network-status", "cpl.ncpa"]),
    SettingEntry::new(
        "network.overview.adapter-power",
        "Enable or disable a network adapter",
        "Turn Ethernet, Wi-Fi or a virtual adapter on or off",
        &[
            "disable adapter",
            "enable adapter",
            "nic",
            "device manager",
            "turn off wifi",
        ],
        CAT,
        SettingTarget::anchor(ID, "adapters"),
    ),
    SettingEntry::new(
        "network.overview.profile",
        "Public or private network",
        "Whether this PC is discoverable on a network",
        &[
            "network profile",
            "network location",
            "discovery",
            "file sharing",
            "firewall profile",
            "public network",
            "private network",
        ],
        CAT,
        SettingTarget::anchor(ID, "profile"),
    ),
    SettingEntry::new(
        "network.overview.ip",
        "Static IP address or DHCP",
        "Set an adapter's IPv4 address by hand, or go back to automatic",
        &[
            "manual ip",
            "dhcp",
            "static ip",
            "subnet",
            "netmask",
            "default gateway",
            "ipv4",
            "fixed address",
        ],
        CAT,
        SettingTarget::anchor(ID, "ip"),
    )
    .replacing(&["ms.network-ethernet"]),
];

/// Section index of each anchor (0 is the header).
const ANCHORS: &[(&str, usize)] = &[("adapters", 1), ("profile", 2), ("ip", 3), ("tools", 4)];

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| OverviewPage::new(anchor, window, cx)).into()
}

struct Data {
    adapters: Vec<AdapterInfo>,
    profiles: Result<Vec<NetProfile>, String>,
    helper: bool,
}

fn read_all(svc: &NetService) -> Result<Data, NetError> {
    Ok(Data {
        adapters: svc.adapters()?,
        profiles: svc.network_profiles().map_err(|e| e.to_string()),
        helper: svc.helper_available(),
    })
}

pub struct OverviewPage {
    scroll: ScrollHandle,
    /// Section to scroll to once loaded (a search result's anchor).
    pending_anchor: Option<usize>,
    seen_undo: u64,
    data: Load<Data>,
    /// What the last write left to say (needs administrator, sent but not
    /// confirmed, a failed rollback, a restart needed).
    note: Option<Note>,
    /// A change is with Windows: the controls wait for it.
    busy: bool,
    /// Shown in the IP section when the typed values are not valid.
    ip_error: Option<String>,
    /// After a refused write the IP editor keeps what was typed.
    keep_ip_editor: bool,
    ip_manual: bool,
    ip_select: Entity<Select>,
    ip_address: Entity<TextInput>,
    ip_prefix: Entity<TextInput>,
    ip_gateway: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl OverviewPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen_undo = state.read(cx).undo_count;
        let ip_select = cx.new(|cx| Select::new("Adapter", Vec::<SharedString>::new(), 0, cx));
        let input = |cx: &mut Context<Self>, label: &'static str, hint: &'static str| {
            cx.new(|cx| {
                TextInput::new(cx)
                    .label(label)
                    .placeholder(hint)
                    .max_len(45)
            })
        };
        let ip_address = input(cx, "IP address", "192.168.1.50");
        let ip_prefix = input(cx, "Prefix length", "24");
        let ip_gateway = input(cx, "Default gateway", "192.168.1.1 (optional)");
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.seen_undo {
                    this.seen_undo = n;
                    this.reload(cx);
                }
            }),
            cx.subscribe(&ip_select, |this: &mut Self, _, _: &SelectEvent, cx| {
                this.prefill_ip(cx);
            }),
        ];
        // Applied once the data has arrived: before that the section the
        // anchor names does not exist yet.
        let pending_anchor = scaffold::anchor_index(ANCHORS, anchor);
        let scroll = ScrollHandle::new();
        let mut page = OverviewPage {
            scroll,
            pending_anchor,
            seen_undo,
            data: Load::Loading,
            note: None,
            busy: false,
            ip_error: None,
            keep_ip_editor: false,
            ip_manual: false,
            ip_select,
            ip_address,
            ip_prefix,
            ip_gateway,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        load(cx, read_all, |this: &mut Self, r, cx| {
            this.data = match r {
                Ok(d) => Load::Ready(d),
                Err(e) => Load::Failed(e.to_string()),
            };
            let keep = std::mem::take(&mut this.keep_ip_editor);
            this.refresh_ip_choices(!keep, cx);
            if let Some(i) = this.pending_anchor.take() {
                this.scroll.scroll_to_top_of_item(i);
            }
            cx.notify();
        });
    }

    /// Adapters the IP editor can target (enabled, not tunnels).
    fn ip_candidates(&self) -> Vec<&AdapterInfo> {
        self.data
            .ready()
            .map(|d| {
                d.adapters
                    .iter()
                    .filter(|a| {
                        a.status != AdapterStatus::Disabled && a.kind != AdapterKind::Tunnel
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn refresh_ip_choices(&mut self, prefill: bool, cx: &mut Context<Self>) {
        let names: Vec<SharedString> = self
            .ip_candidates()
            .iter()
            .map(|a| SharedString::from(a.name.clone()))
            .collect();
        let keep = self.ip_select.read(cx).selected();
        self.ip_select
            .update(cx, |s, cx| s.set_options(names, keep, cx));
        if prefill {
            self.prefill_ip(cx);
        }
    }

    fn selected_adapter(&self, cx: &App) -> Option<AdapterInfo> {
        let ix = self.ip_select.read(cx).selected();
        self.ip_candidates().get(ix).map(|a| (*a).clone())
    }

    /// Fills the editor from the selected adapter's current setup.
    fn prefill_ip(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.selected_adapter(cx) else {
            return;
        };
        let (manual, addr, prefix, gw) = match a.ipv4_config() {
            Ipv4Config::Dhcp => {
                let cur = a.primary_ipv4();
                (
                    false,
                    cur.map(|e| e.addr.to_string()).unwrap_or_default(),
                    cur.map(|e| e.prefix.to_string()).unwrap_or("24".into()),
                    a.gateway_v4().map(|g| g.to_string()).unwrap_or_default(),
                )
            }
            Ipv4Config::Static {
                address,
                prefix_len,
                gateway,
            } => (
                true,
                address.to_string(),
                prefix_len.to_string(),
                gateway.map(|g| g.to_string()).unwrap_or_default(),
            ),
        };
        self.ip_manual = manual;
        self.ip_error = None;
        self.ip_address.update(cx, |t, cx| t.set_text(addr, cx));
        self.ip_prefix.update(cx, |t, cx| t.set_text(prefix, cx));
        self.ip_gateway.update(cx, |t, cx| t.set_text(gw, cx));
    }

    /// Reloads and shows the right note after a write.
    fn finished(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        self.busy = false;
        // After an answer that may have changed the address, show what is
        // set, not what was typed.
        self.keep_ip_editor = !matches!(outcome, Outcome::Applied | Outcome::Unsettled(..));
        self.note = outcome.note();
        self.reload(cx);
        cx.notify();
    }

    /// Marks a write as under way; false if one already is.
    fn start(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        cx.notify();
        true
    }

    fn set_enabled(&mut self, id: Guid, enabled: bool, cx: &mut Context<Self>) {
        if !self.start(cx) {
            return;
        }
        write(
            cx,
            super::named(
                op_win::network::AREA_ADAPTER,
                format!("Adapter turned {}", if enabled { "on" } else { "off" }),
                [id.to_string()],
                super::adapter_print(id.clone()),
            ),
            move |svc| svc.set_adapter_enabled(&id, enabled),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    fn set_category(&mut self, id: Guid, category: NetCategory, cx: &mut Context<Self>) {
        if !self.start(cx) {
            return;
        }
        write(
            cx,
            super::named(
                op_win::network::AREA_PROFILE,
                "Network category changed",
                [id.to_string()],
                |svc| svc.network_profiles().ok().map(|p| format!("{p:?}")),
            ),
            move |svc| svc.set_network_category(&id, category),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    fn flush_dns(&mut self, cx: &mut Context<Self>) {
        if !self.start(cx) {
            return;
        }
        write(
            cx,
            None,
            |svc| svc.flush_dns_cache().map(Some),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    /// Reads the editor into a config, or says what is wrong with it.
    fn ip_config_from_editor(&self, cx: &App) -> Result<Ipv4Config, String> {
        if !self.ip_manual {
            return Ok(Ipv4Config::Dhcp);
        }
        let addr = self.ip_address.read(cx).text().trim().to_string();
        let prefix = self.ip_prefix.read(cx).text().trim().to_string();
        let gw = self.ip_gateway.read(cx).text().trim().to_string();
        let address = addr
            .parse()
            .map_err(|_| format!("\"{addr}\" is not an IPv4 address."))?;
        let prefix_len: u8 = prefix
            .trim_start_matches('/')
            .parse()
            .map_err(|_| "The prefix length is a number such as 24.".to_string())?;
        let gateway = if gw.is_empty() {
            None
        } else {
            Some(
                gw.parse()
                    .map_err(|_| format!("\"{gw}\" is not an IPv4 address."))?,
            )
        };
        let cfg = Ipv4Config::Static {
            address,
            prefix_len,
            gateway,
        };
        cfg.validate().map_err(|e| e.to_string())?;
        Ok(cfg)
    }

    fn apply_ip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(adapter) = self.selected_adapter(cx) else {
            return;
        };
        let cfg = match self.ip_config_from_editor(cx) {
            Ok(c) => c,
            Err(m) => {
                self.ip_error = Some(m);
                cx.notify();
                return;
            }
        };
        self.ip_error = None;
        // On an adapter that needs a repair, any IPv4 change can delete a
        // leftover gateway route and cannot be undone from History (the
        // helper refuses to bring the broken state back): ask first.
        if adapter.ipv4_needs_repair() {
            self.ask_repair(&adapter, cfg, window, cx);
            return;
        }
        if !self.start(cx) {
            return;
        }
        let id = adapter.id;
        write(
            cx,
            super::named(
                op_win::network::AREA_IP,
                "IPv4 settings changed",
                [id.to_string()],
                super::adapter_print(id.clone()),
            ),
            move |svc| {
                not_a_repair(svc, &id)?;
                svc.set_ipv4(&id, cfg)
            },
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }
}

impl OverviewPage {
    /// Applies DHCP again, or a manual address, to an adapter the helper
    /// sees as incomplete. Always asks first: the change removes any gateway
    /// route left from an earlier manual setting (in the not-configured
    /// state Windows does not say which), and it cannot be undone from
    /// History.
    fn ask_repair(
        &mut self,
        a: &AdapterInfo,
        cfg: Ipv4Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let id = a.id.clone();
        let (title, button) = repair_dialog_text(&cfg);
        let message = repair_confirmation(a, &cfg);
        show_dialog(
            move |focus, _, _| {
                let weak = weak.clone();
                let id = id.clone();
                Dialog::confirm(
                    focus,
                    title,
                    message.clone(),
                    button,
                    move |_, window, cx| {
                        close_dialog(window, cx);
                        let id = id.clone();
                        weak.update(cx, |p, cx| p.send_repair(id, cfg, cx)).ok();
                    },
                    |_, window, cx| close_dialog(window, cx),
                )
            },
            window,
            cx,
        );
    }

    /// Sends what the user confirmed: DHCP again ([`Self::repair_ipv4`]) or a
    /// manual address, recorded as irreversible.
    pub(super) fn send_repair(&mut self, id: Guid, cfg: Ipv4Config, cx: &mut Context<Self>) {
        if cfg == Ipv4Config::Dhcp {
            self.repair_ipv4(id, cx);
            return;
        }
        if !self.start(cx) {
            return;
        }
        write(
            cx,
            super::named(
                op_win::network::AREA_IP,
                "IPv4 address set",
                [id.to_string()],
                super::adapter_print(id.clone()),
            )
            .map(super::Named::no_undo),
            move |svc| manual_on_repair(svc, &id, cfg),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    /// Sends the repair. Called directly, or after the user confirmed.
    pub(super) fn repair_ipv4(&mut self, id: Guid, cx: &mut Context<Self>) {
        if !self.start(cx) {
            return;
        }
        write(
            cx,
            super::named(
                op_win::network::AREA_IP,
                "IPv4 repaired: DHCP applied again",
                [id.to_string()],
                super::adapter_print(id.clone()),
            )
            .map(super::Named::no_undo),
            move |svc| repair_ipv4(svc, &id),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }
}

/// Reads the adapter again and, if it still needs it, sends DHCP with the
/// configuration it reads as as the expected value (the helper checks it).
/// Recorded as irreversible: undoing a repair would only bring the broken
/// state back.
fn repair_ipv4(svc: &NetService, id: &Guid) -> Result<Option<op_core::NewChange>, NetError> {
    let a = svc
        .adapters()?
        .into_iter()
        .find(|a| &a.id == id)
        .ok_or_else(|| NetError::NotFound("That adapter is no longer there.".into()))?;
    if !a.ipv4_needs_repair() {
        return Ok(None);
    }
    machine().send(HelperRequest::SetIpv4Config {
        adapter: id.clone(),
        config: Ipv4Config::Dhcp,
        expected_current: a.ipv4_config(),
    })?;
    Ok(Some(op_core::NewChange::irreversible(format!(
        "IPv4 on {} repaired: DHCP applied again",
        a.name
    ))))
}

/// A manual address on an adapter that needed a repair: sent only if the
/// adapter still reads as the user was shown it, and recorded as
/// irreversible (the helper records the state before as absent and refuses
/// every undo of it).
/// Refuses, before anything is sent, a plain IPv4 change to an adapter that
/// has come to need a repair since the page read it: the helper would make
/// it a repair, which cannot be undone, and the user has not been asked.
fn not_a_repair(svc: &NetService, id: &Guid) -> Result<(), NetError> {
    let a = svc
        .adapters()?
        .into_iter()
        .find(|a| &a.id == id)
        .ok_or_else(|| NetError::NotFound("That adapter is no longer there.".into()))?;
    if a.ipv4_needs_repair() {
        return Err(NetError::Conflict(
            "The adapter's IPv4 changed since it was read, so nothing was changed. The page now \
             shows what is set."
                .into(),
        ));
    }
    Ok(())
}

fn manual_on_repair(
    svc: &NetService,
    id: &Guid,
    cfg: Ipv4Config,
) -> Result<Option<op_core::NewChange>, NetError> {
    let a = svc
        .adapters()?
        .into_iter()
        .find(|a| &a.id == id)
        .ok_or_else(|| NetError::NotFound("That adapter is no longer there.".into()))?;
    if !a.ipv4_needs_repair() {
        return Err(NetError::Conflict(
            "The adapter's IPv4 changed since it was read, so nothing was changed. The page now \
             shows what is set."
                .into(),
        ));
    }
    Ok(svc.set_ipv4(id, cfg)?.map(|mut change| {
        change.reversibility = op_core::Reversibility::Irreversible;
        change
    }))
}

fn repair_dialog_text(cfg: &Ipv4Config) -> (&'static str, &'static str) {
    if *cfg == Ipv4Config::Dhcp {
        ("Apply DHCP again?", "Apply DHCP again")
    } else {
        ("Apply this address?", "Apply address")
    }
}

/// What the confirmation before a repair says.
pub(super) fn repair_confirmation(a: &AdapterInfo, cfg: &Ipv4Config) -> String {
    let routes = if a.ipv4_leftover_gateways.is_empty() {
        "Any gateway route left from an earlier manual setting is removed.".to_string()
    } else {
        format!(
            "{} still uses {}, a gateway from an earlier manual setting; that route is removed.",
            a.name,
            gateways_text(&a.ipv4_leftover_gateways),
        )
    };
    let what = if *cfg == Ipv4Config::Dhcp {
        "The adapter then takes the address and gateway its DHCP lease gives it."
    } else {
        "The adapter then uses the address you entered."
    };
    format!("{routes} {what} This change cannot be undone from History.")
}

fn gateways_text(gws: &[std::net::Ipv4Addr]) -> String {
    gws.iter()
        .map(|g| g.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why an adapter's IPv4 needs a repair, or `None`.
fn repair_reason(a: &AdapterInfo) -> Option<String> {
    if a.ipv4_leftover_route() {
        Some(format!(
            "A gateway from an earlier manual setting is still in use: {}. Apply DHCP again \
             to remove it, or enter a manual address.",
            gateways_text(&a.ipv4_leftover_gateways)
        ))
    } else if a.ipv4_unconfigured() {
        Some(
            "IPv4 is not configured: this adapter has no address and DHCP is off. Apply \
             DHCP again, or enter a manual address."
                .into(),
        )
    } else {
        None
    }
}

fn pick_ipv6(a: &AdapterInfo) -> Option<&IpEntry> {
    a.ipv6()
        .find(|e| matches!(e.addr, IpAddr::V6(v) if is_global_v6(&v)))
        .or_else(|| a.ipv6().next())
}

fn kind_glyph(k: AdapterKind) -> &'static str {
    match k {
        AdapterKind::WiFi => glyph::WIFI,
        AdapterKind::Ethernet => glyph::ETHERNET,
        _ => glyph::NETWORK,
    }
}

fn adapter_summary(a: &AdapterInfo) -> String {
    let mut parts = vec![a.status.label().to_string(), a.kind.label().to_string()];
    if let Some(s) = a.speed_text() {
        parts.push(s);
    }
    parts.join(" \u{b7} ")
}

/// One value with a copy button.
fn copy_row(
    adapter: &AdapterInfo,
    label: &'static str,
    value: String,
    cx: &App,
) -> Option<AnyElement> {
    let _ = cx;
    if value.is_empty() {
        return None;
    }
    let id = SharedString::from(format!("copy-{}-{label}", adapter.id));
    let text = value.clone();
    Some(
        // The label left, the value right in the text colour and the
        // monospace font, then the copy button; the title starts under the
        // adapter's name, past its icon.
        SettingRow::new(label)
            .id(SharedString::from(format!("row-{}-{label}", adapter.id)))
            .indent()
            .value(SharedString::from(value))
            .mono()
            .control(
                Button::icon_only(id, glyph::COPY, format!("Copy {label}"))
                    .subtle()
                    .on_click(move |_, _, cx| copy_text(&text, label, cx)),
            )
            .into_any_element(),
    )
}

impl Render for OverviewPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let t = cx.theme().clone();

        let refresh = {
            let w = weak.clone();
            Button::new("net-refresh", "Refresh")
                .icon(icons::REFRESH)
                .subtle()
                .on_click(move |_, _, cx| {
                    w.update(cx, |p, cx| p.reload(cx)).ok();
                })
        };
        let mut header = scaffold::header_with_actions(
            "Network",
            Some("What your connection is doing, and the quick changes."),
            refresh,
            cx,
        );
        if let Some(n) = &self.note {
            header = header.pb_0().child(n.banner());
        } else if let Some(note) = self
            .data
            .ready()
            .and_then(|d| status_banner(crate::helper::admin_status(cx).narrowed(d.helper)))
        {
            header = header.pb_0().child(note);
        }

        let mut sections: Vec<AnyElement> = vec![header.into_any_element()];

        match &self.data {
            Load::Loading => {
                sections.push(message_card(
                    glyph::NETWORK,
                    "Reading your network",
                    None,
                    cx,
                ));
            }
            Load::Failed(e) => {
                let w = weak.clone();
                sections.push(failed_card(
                    "your network",
                    e,
                    move |_, _, cx| {
                        w.update(cx, |p, cx| p.reload(cx)).ok();
                    },
                    cx,
                ));
            }
            Load::Ready(d) => {
                let admin = crate::helper::admin_status(cx).narrowed(d.helper);
                let off = admin.label_or_default();
                // --- adapters ------------------------------------------
                let mut adapters = div().flex().flex_col().gap(t.spacing.m);
                if d.adapters.is_empty() {
                    adapters = adapters.child(message_card(
                        glyph::NETWORK,
                        "No network adapters found",
                        None,
                        cx,
                    ));
                }
                for a in &d.adapters {
                    adapters = adapters.child(self.adapter_card(a, &weak, admin, cx));
                }
                sections.push(
                    div()
                        .child(section_header("Connections", cx))
                        .child(adapters)
                        .into_any_element(),
                );

                // --- network type --------------------------------------
                sections.push(
                    div()
                        .child(section_header("Network type", cx))
                        .child(self.profile_card(d, &weak, admin, cx))
                        .into_any_element(),
                );

                // --- IP address ----------------------------------------
                sections.push(
                    div()
                        .child(section_header("IP address", cx))
                        .child(self.ip_card(&weak, admin, cx))
                        .into_any_element(),
                );

                // --- tools ---------------------------------------------
                let w = weak.clone();
                sections.push(
                    div()
                        .child(section_header("Tools", cx))
                        .child(
                            Card::new().child(
                                SettingRow::new("Flush DNS cache")
                                    .id("flush")
                                    .icon(glyph::GLOBE)
                                    .description("Forget cached name lookups, for example after changing DNS or the hosts file.")
                                    .control({
                                        let flush = Button::new("flush-dns", "Flush")
                                            .disabled(self.busy || !admin.usable)
                                            .on_click(move |_, _, cx| {
                                                w.update(cx, |p, cx| p.flush_dns(cx)).ok();
                                            });
                                        if admin.usable {
                                            div().child(flush)
                                        } else {
                                            admin_off(off, flush, cx)
                                        }
                                    }),
                            ),
                        )
                        .into_any_element(),
                );
            }
        }
        scaffold::body("network-overview-page", &self.scroll, sections, cx)
    }
}

impl OverviewPage {
    fn adapter_card(
        &self,
        a: &AdapterInfo,
        weak: &gpui::WeakEntity<Self>,
        admin: AdminStatus,
        cx: &App,
    ) -> AnyElement {
        let enabled = a.status != AdapterStatus::Disabled;
        let id = a.id.clone();
        let w = weak.clone();
        let toggle = Toggle::new(
            SharedString::from(format!("enable-{}", a.id)),
            enabled,
            format!("{} enabled", a.name),
        )
        .without_state_text()
        .disabled(self.busy || !admin.usable)
        .on_change(move |on, _, cx| {
            let id = id.clone();
            w.update(cx, |p, cx| p.set_enabled(id, on, cx)).ok();
        });
        let toggle = if admin.usable {
            div().child(toggle)
        } else {
            admin_off(admin.label_or_default(), toggle, cx)
        };
        let mut card = Card::new().child(
            SettingRow::new(SharedString::from(a.name.clone()))
                .id(SharedString::from(format!("adapter-{}", a.id)))
                .icon(kind_glyph(a.kind))
                .description(SharedString::from(if self.busy {
                    APPLYING.to_string()
                } else {
                    adapter_summary(a)
                }))
                .control(toggle),
        );
        if enabled {
            let v4 = a
                .primary_ipv4()
                .map(|e| format!("{}/{}", e.addr, e.prefix))
                .unwrap_or_default();
            let gateways = a
                .gateways
                .iter()
                .map(|g| g.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let dns = a
                .dns_servers
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let v6 = pick_ipv6(a).map(|e| e.addr.to_string()).unwrap_or_default();
            for row in [
                copy_row(a, "IPv4 address", v4, cx),
                copy_row(a, "Default gateway", gateways, cx),
                copy_row(a, "DNS servers", dns, cx),
                copy_row(a, "IPv6 address", v6, cx),
                copy_row(a, "MAC address", a.mac.clone().unwrap_or_default(), cx),
            ]
            .into_iter()
            .flatten()
            {
                card = card.child(row);
            }
        }
        card.into_any_element()
    }

    fn profile_card(
        &self,
        d: &Data,
        weak: &gpui::WeakEntity<Self>,
        admin: AdminStatus,
        cx: &App,
    ) -> AnyElement {
        let profiles = match &d.profiles {
            Ok(p) => p,
            Err(e) => {
                return message_card(
                    glyph::LOCK,
                    "Could not read network types",
                    Some(SharedString::from(e.clone())),
                    cx,
                );
            }
        };
        if profiles.is_empty() {
            return message_card(glyph::LOCK, "No remembered networks", None, cx);
        }
        let mut card = Card::new();
        for p in profiles {
            let mut row = SettingRow::new(SharedString::from(p.name.clone()))
                .id(SharedString::from(format!("profile-{}", p.id)))
                .icon(glyph::LOCK)
                .description(if p.connected {
                    "Connected"
                } else {
                    "Remembered"
                });
            row = match p.category {
                NetCategory::Domain => row.control(div().child("Domain network")),
                cat if !admin.usable => row.control(admin_off(
                    admin.label_or_default(),
                    div().child(if cat == NetCategory::Private {
                        "Private"
                    } else {
                        "Public"
                    }),
                    cx,
                )),
                cat => {
                    let id = p.id.clone();
                    let w = weak.clone();
                    row.control(
                        Segmented::new(
                            SharedString::from(format!("category-{}", p.id)),
                            format!("{} network type", p.name),
                            ["Public", "Private"],
                            usize::from(cat == NetCategory::Private),
                        )
                        .on_select(move |i, _, cx| {
                            let id = id.clone();
                            let c = if i == 0 {
                                NetCategory::Public
                            } else {
                                NetCategory::Private
                            };
                            w.update(cx, |p, cx| p.set_category(id, c, cx)).ok();
                        }),
                    )
                }
            };
            card = card.child(row);
        }
        card.into_any_element()
    }

    fn ip_card(&self, weak: &gpui::WeakEntity<Self>, admin: AdminStatus, cx: &App) -> AnyElement {
        let t = cx.theme().clone();
        let candidates = self.ip_candidates();
        if candidates.is_empty() {
            return message_card(
                glyph::NETWORK,
                "No adapter to configure",
                Some("Enable an adapter first.".into()),
                cx,
            );
        }
        let w = weak.clone();
        let mode = Segmented::new(
            "ip-mode",
            "IP assignment",
            ["Automatic (DHCP)", "Manual"],
            usize::from(self.ip_manual),
        )
        .on_select(move |i, _, cx| {
            w.update(cx, |p, cx| {
                p.ip_manual = i == 1;
                p.ip_error = None;
                cx.notify();
            })
            .ok();
        });
        let field = |label: &'static str, input: &Entity<TextInput>| {
            div()
                .flex()
                .items_center()
                .gap(t.spacing.m)
                .child(
                    div()
                        .w(px(130.))
                        .text_color(t.colors.text_muted)
                        .child(label),
                )
                .child(div().w(px(260.)).child(input.clone()))
        };
        let selected = self.selected_adapter(cx);
        let repair = selected.as_ref().and_then(repair_reason);
        let w = weak.clone();
        let apply = Button::new(
            "ip-apply",
            if self.busy {
                "Applying\u{2026}"
            } else if self.ip_manual {
                "Apply address"
            } else if repair.is_some() {
                "Apply DHCP again"
            } else {
                "Use DHCP"
            },
        )
        .primary()
        .disabled(self.busy || !admin.usable)
        .on_click(move |_, window, cx| {
            w.update(cx, |p, cx| p.apply_ip(window, cx)).ok();
        });
        let mut editor = div()
            .flex()
            .flex_col()
            .gap(t.spacing.s)
            .px(t.spacing.l)
            .pb(t.spacing.m);
        if self.ip_manual {
            editor = editor
                .child(field("IP address", &self.ip_address))
                .child(field("Prefix length", &self.ip_prefix))
                .child(field("Default gateway", &self.ip_gateway));
        }
        if let Some(e) = &self.ip_error {
            editor = editor.child(div().text_color(t.colors.danger).child(e.clone()));
        }
        if self.busy {
            editor = editor.child(div().text_color(t.colors.text_muted).child(APPLYING));
        }
        editor = editor.child(if admin.usable {
            div().flex().child(apply)
        } else {
            admin_off(admin.label_or_default(), apply, cx)
        });
        // The repair row has an icon; with it the other rows keep that
        // column free.
        let mixed = repair.is_some();
        let mut card = Card::new().child(
            SettingRow::new("Adapter")
                .id("ip-adapter")
                .indent_if(mixed)
                .description("Pick the adapter, then choose how it gets its address.")
                .control(self.ip_select.clone()),
        );
        if let Some(why) = repair {
            card = card.child(
                SettingRow::new("IPv4 needs a repair")
                    .id("ip-repair")
                    .icon(icons::WARNING)
                    .description(SharedString::from(why)),
            );
        }
        card.child(
            SettingRow::new("Assignment")
                .id("ip-assignment")
                .indent_if(mixed)
                .control(mode),
        )
        .child(editor)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::network::testing::{install, journal, undo_last};
    use crate::test_support::setup;
    use op_win::network::FakeNetwork;
    use std::sync::Arc;

    fn open(seed: impl FnOnce(&FakeNetwork)) -> (Arc<FakeNetwork>, gpui::TestAppContext) {
        let fake = install(seed);
        let (cx, _launcher) = setup("net-overview", None, None);
        (fake, cx)
    }

    fn eth() -> Guid {
        FakeNetwork::guid(1)
    }

    #[test]
    fn loads_adapters_and_networks() {
        let (_fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("loaded");
            assert_eq!(d.adapters.len(), 3);
            assert_eq!(d.profiles.as_ref().expect("profiles").len(), 2);
            assert!(d.helper);
        });
    }

    #[test]
    fn turning_an_adapter_off_can_be_undone() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.set_enabled(eth(), false, cx));
        cx.run_until_parked();
        assert_eq!(
            fake.adapter_now(&eth()).expect("adapter").status,
            AdapterStatus::Disabled
        );
        assert_eq!(journal(cx).len(), 1);

        undo_last(cx);
        assert_ne!(
            fake.adapter_now(&eth()).expect("adapter").status,
            AdapterStatus::Disabled
        );
    }

    #[test]
    fn the_network_type_changes_and_undoes() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        let home = FakeNetwork::guid(0x10);
        page.update(cx, |p, cx| {
            p.set_category(home.clone(), NetCategory::Public, cx)
        });
        cx.run_until_parked();
        assert_eq!(fake.category_now(&home), Some(NetCategory::Public));
        undo_last(cx);
        assert_eq!(fake.category_now(&home), Some(NetCategory::Private));
    }

    #[test]
    fn a_static_address_is_checked_then_applied_and_undone() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.adapter_now(&eth()).expect("adapter").ipv4_config();

        // A gateway outside the subnet is refused before anything is sent.
        page.update(cx, |p, cx| {
            p.ip_manual = true;
            p.ip_address
                .update(cx, |t, cx| t.set_text("192.168.1.50", cx));
            p.ip_prefix.update(cx, |t, cx| t.set_text("24", cx));
            p.ip_gateway.update(cx, |t, cx| t.set_text("10.9.9.9", cx));
        });
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(p.ip_error.is_some()));
        assert!(journal(cx).is_empty());

        page.update(cx, |p, cx| {
            p.ip_gateway
                .update(cx, |t, cx| t.set_text("192.168.1.1", cx));
        });
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
        cx.run_until_parked();
        assert!(matches!(
            fake.adapter_now(&eth()).expect("adapter").ipv4_config(),
            Ipv4Config::Static { prefix_len: 24, .. }
        ));
        undo_last(cx);
        assert_eq!(
            fake.adapter_now(&eth()).expect("adapter").ipv4_config(),
            before
        );
    }

    #[test]
    fn without_the_helper_changes_are_refused_with_a_note() {
        let (fake, mut cx) = open(|f| f.set_helper_available(false));
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.set_enabled(eth(), false, cx));
        cx.run_until_parked();
        assert_ne!(
            fake.adapter_now(&eth()).expect("adapter").status,
            AdapterStatus::Disabled
        );
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| {
            assert!(p.note.is_some());
            assert!(!p.data.ready().expect("loaded").helper);
        });
    }

    #[test]
    fn a_failed_read_shows_an_error_and_a_retry_works() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("adapters", NetError::Invalid("boom".into()));
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(matches!(p.data, Load::Failed(_))));
        page.update(cx, |p, cx| p.reload(cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(p.data.ready().is_some()));
    }

    #[test]
    fn flushing_the_cache_is_recorded() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.flush_dns(cx));
        cx.run_until_parked();
        assert_eq!(fake.flush_count(), 1);
        assert_eq!(journal(cx).len(), 1);
    }

    // ---- IPv4 repair and the helper's replies (scripted helper) ---------

    use crate::helper::channels::HelperNet;
    use crate::helper::testing::{Scripted, os};
    use crate::state::shown_toasts;
    use op_proto::{HelperError, Request, os_code};
    use op_win::network::AddressOrigin;

    /// Changes the Ethernet adapter in the fake.
    fn edit_eth(fake: &FakeNetwork, f: impl FnOnce(&mut AdapterInfo)) {
        let mut all = op_win::network::NetworkRead::adapters(fake).unwrap();
        f(all
            .iter_mut()
            .find(|a| a.id == FakeNetwork::guid(1))
            .unwrap());
        fake.set_adapters(all);
    }

    fn unconfigured(a: &mut AdapterInfo) {
        a.dhcp4 = false;
        a.addresses.retain(|e| !e.addr.is_ipv4());
        a.gateways.clear();
    }

    fn leftover(a: &mut AdapterInfo) {
        a.dhcp4 = true;
        for e in &mut a.addresses {
            if e.addr.is_ipv4() {
                e.origin = AddressOrigin::Dhcp;
            }
        }
        a.ipv4_leftover_gateways = vec!["192.168.1.254".parse().unwrap()];
    }

    /// The page's writes, and the repair's, go to a scripted helper whose
    /// answers see the fake.
    fn with_answer(
        seed: impl FnOnce(&FakeNetwork),
        answer: impl Fn(&FakeNetwork, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Arc<FakeNetwork>, Scripted, gpui::TestAppContext) {
        let (fake, mut cx) = open(seed);
        let shared = fake.clone();
        let h = Scripted::new(move |r| answer(&shared, r));
        h.serve_history(&mut cx);
        let m: Arc<dyn op_win::network::NetworkMachineWrite> = Arc::new(HelperNet(h.session()));
        super::super::use_test_backend(NetService::fake(&fake).with_machine(m.clone()));
        super::super::use_test_machine(m);
        (fake, h, cx)
    }

    fn ipv4_requests(h: &Scripted) -> Vec<(op_proto::Ipv4Config, op_proto::Ipv4Config)> {
        h.requests()
            .into_iter()
            .filter_map(|r| match r {
                Request::SetIpv4Config {
                    config,
                    expected_current,
                    ..
                } => Some((config, expected_current)),
                _ => None,
            })
            .collect()
    }

    fn last_toast(cx: &mut gpui::VisualTestContext) -> String {
        cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    fn apply_static(page: &gpui::Entity<OverviewPage>, cx: &mut gpui::VisualTestContext) {
        page.update(cx, |p, cx| {
            p.ip_manual = true;
            p.ip_address
                .update(cx, |t, cx| t.set_text("192.168.1.50", cx));
            p.ip_prefix.update(cx, |t, cx| t.set_text("24", cx));
            p.ip_gateway
                .update(cx, |t, cx| t.set_text("192.168.1.1", cx));
        });
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
    }

    #[test]
    fn unconfigured_ipv4_is_explained_and_dhcp_again_repairs_it() {
        let (fake, h, mut cx) = with_answer(
            |f| edit_eth(f, unconfigured),
            |fake, _| {
                edit_eth(fake, |a| a.dhcp4 = true);
                Ok(op_proto::Reply::Done)
            },
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| {
            let a = p.selected_adapter(cx).unwrap();
            assert!(
                repair_reason(&a)
                    .unwrap()
                    .contains("IPv4 is not configured")
            );
            assert!(!p.ip_manual, "it reads as DHCP");
        });
        // It asks first even here: it may delete a leftover route Windows
        // does not name, and cannot be undone (the dialog belongs to the
        // shell, absent here). Nothing is sent before the user confirms.
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
        cx.run_until_parked();
        assert!(ipv4_requests(&h).is_empty());
        page.update(cx, |p, cx| {
            let a = p.selected_adapter(cx).unwrap();
            let ask = repair_confirmation(&a, &Ipv4Config::Dhcp);
            assert!(ask.contains("gateway route") && ask.contains("cannot be undone"));
        });
        // The dialog's confirm button.
        page.update(cx, |p, cx| p.send_repair(eth(), Ipv4Config::Dhcp, cx));
        page.read_with(cx, |p, _| assert!(p.busy));
        cx.run_until_parked();
        assert_eq!(
            ipv4_requests(&h),
            [(op_proto::Ipv4Config::Dhcp, op_proto::Ipv4Config::Dhcp)],
            "DHCP sent although DHCP is shown, with what it reads as expected"
        );
        assert!(fake.adapter_now(&eth()).unwrap().dhcp4);
        let entries = journal(cx);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].description.contains("repaired"));
        page.update(cx, |p, cx| {
            assert!(!p.busy);
            let a = p.selected_adapter(cx).unwrap();
            assert!(repair_reason(&a).is_none(), "re-read: repaired");
        });
    }

    #[test]
    fn a_leftover_gateway_is_named_and_the_repair_asks_first() {
        let (_fake, h, mut cx) =
            with_answer(|f| edit_eth(f, leftover), |_, _| Ok(op_proto::Reply::Done));
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| {
            let a = p.selected_adapter(cx).unwrap();
            let why = repair_reason(&a).unwrap();
            assert!(why.contains("earlier manual setting") && why.contains("192.168.1.254"));
        });
        // Apply asks (the dialog belongs to the shell, absent here): nothing
        // is sent until the user confirms.
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
        cx.run_until_parked();
        assert!(ipv4_requests(&h).is_empty());
        // The dialog's confirm button.
        page.update(cx, |p, cx| p.repair_ipv4(eth(), cx));
        cx.run_until_parked();
        assert_eq!(
            ipv4_requests(&h),
            [(op_proto::Ipv4Config::Dhcp, op_proto::Ipv4Config::Dhcp)]
        );
    }

    #[test]
    fn an_unconfirmed_address_change_shows_what_is_set() {
        let (_fake, _h, mut cx) = with_answer(
            |_| {},
            |fake, _| {
                edit_eth(fake, |a| {
                    a.dhcp4 = false;
                    for e in &mut a.addresses {
                        if e.addr.is_ipv4() {
                            e.addr = "192.168.1.50".parse().unwrap();
                            e.origin = AddressOrigin::Manual;
                        }
                    }
                });
                Err(os(os_code::UNCONFIRMED))
            },
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        apply_static(&page, cx);
        page.read_with(cx, |p, _| assert!(p.busy));
        cx.run_until_parked();
        assert!(
            last_toast(cx).contains("could not be confirmed"),
            "{}",
            last_toast(cx)
        );
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1);
        assert_eq!(
            r[0].description,
            "IPv4 settings changed (sent to Windows, not confirmed when it was made)"
        );
        // Its Undo goes to the helper by the record the reply named.
        assert!(r[0].undoable && r[0].ids == [crate::helper::testing::RECORD]);
        page.update(cx, |p, cx| {
            assert!(!p.busy);
            assert!(!p.note.as_ref().unwrap().warn);
            assert!(p.ip_manual, "re-read: the manual address is set");
            assert_eq!(p.ip_address.read(cx).text(), "192.168.1.50");
        });
    }

    #[test]
    fn a_failed_rollback_leaves_a_repair_offer() {
        let (_fake, _h, mut cx) = with_answer(
            |_| {},
            |fake, _| {
                edit_eth(fake, unconfigured);
                Err(os(os_code::ROLLBACK_FAILED))
            },
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        apply_static(&page, cx);
        cx.run_until_parked();
        assert!(last_toast(cx).contains("could not be put back"));
        page.update(cx, |p, cx| {
            assert!(p.note.as_ref().unwrap().warn);
            let a = p.selected_adapter(cx).unwrap();
            assert!(repair_reason(&a).is_some(), "the repair is offered");
        });
    }

    #[test]
    fn restart_needed_and_a_reason_read_as_the_helper_meant() {
        let (_fake, h, mut cx) = with_answer(|_| {}, |_, _| Err(os(os_code::RESTART_REQUIRED)));
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        apply_static(&page, cx);
        cx.run_until_parked();
        assert!(last_toast(cx).contains("takes effect after a restart"));
        page.read_with(cx, |p, _| assert!(!p.note.as_ref().unwrap().warn));

        h.answer(|_| {
            Err(HelperError::policy(
                "this adapter has both a DHCP and a manual IPv4 address; change it in Windows \
                 Settings",
            ))
        });
        apply_static(&page, cx);
        cx.run_until_parked();
        assert_eq!(
            last_toast(cx),
            "This adapter has both a DHCP and a manual IPv4 address; change it in Windows \
             Settings."
        );
        page.read_with(cx, |p, _| {
            assert!(p.note.is_none());
            assert!(p.ip_manual, "a refused edit keeps what was typed");
        });
    }

    #[test]
    fn a_manual_address_on_an_adapter_that_needs_a_repair_asks_and_cannot_be_undone() {
        let (_fake, h, mut cx) = with_answer(
            |f| edit_eth(f, leftover),
            |fake, _| {
                edit_eth(fake, |a| {
                    a.dhcp4 = false;
                    a.ipv4_leftover_gateways.clear();
                    for e in &mut a.addresses {
                        if e.addr.is_ipv4() {
                            e.addr = "192.168.1.50".parse().unwrap();
                            e.origin = AddressOrigin::Manual;
                        }
                    }
                });
                Ok(op_proto::Reply::Done)
            },
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        // Apply asks first (the dialog belongs to the shell, absent here).
        apply_static(&page, cx);
        cx.run_until_parked();
        assert!(
            ipv4_requests(&h).is_empty(),
            "nothing sent before the user confirms"
        );
        let cfg = page.update(cx, |p, cx| {
            let a = p.selected_adapter(cx).unwrap();
            let cfg = p.ip_config_from_editor(cx).unwrap();
            let ask = repair_confirmation(&a, &cfg);
            assert!(
                ask.contains("192.168.1.254")
                    && ask.contains("route is removed")
                    && ask.contains("cannot be undone from History"),
                "{ask}"
            );
            cfg
        });
        // The dialog's confirm button.
        page.update(cx, |p, cx| p.send_repair(eth(), cfg, cx));
        cx.run_until_parked();
        assert_eq!(ipv4_requests(&h).len(), 1);
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(!r[0].undoable, "the helper refuses every undo of it: {r:?}");
    }

    #[test]
    fn a_confirmed_repair_is_not_sent_if_the_adapter_changed_meanwhile() {
        let (fake, h, mut cx) =
            with_answer(|f| edit_eth(f, leftover), |_, _| Ok(op_proto::Reply::Done));
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        apply_static(&page, cx);
        cx.run_until_parked();
        let cfg = page.update(cx, |p, cx| p.ip_config_from_editor(cx).unwrap());
        // Repaired elsewhere before the user confirmed.
        edit_eth(&fake, |a| a.ipv4_leftover_gateways.clear());
        page.update(cx, |p, cx| p.send_repair(eth(), cfg, cx));
        cx.run_until_parked();
        assert!(ipv4_requests(&h).is_empty());
        assert!(
            last_toast(cx).contains("changed since"),
            "{}",
            last_toast(cx)
        );
        assert!(crate::helper::testing::recorded(cx).is_empty());
    }

    #[test]
    fn an_address_change_that_changed_nothing_records_nothing() {
        use crate::helper::testing::{aborted, not_recorded};
        for (error, name) in [(aborted(5), "aborted"), (not_recorded(5), "no record")] {
            let (_fake, h, mut cx) = with_answer(|_| {}, move |_, _| Err(error.clone()));
            let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
            cx.run_until_parked();
            apply_static(&page, cx);
            cx.run_until_parked();
            assert_eq!(ipv4_requests(&h).len(), 1, "{name}");
            let t = last_toast(cx);
            assert!(t.contains("nothing was changed"), "{name}: {t}");
            assert!(crate::helper::testing::recorded(cx).is_empty(), "{name}");
            page.update(cx, |p, _| {
                assert!(!p.busy);
            });
        }
    }

    #[test]
    fn an_unconfirmed_repair_is_listed_without_undo() {
        let (_fake, h, mut cx) = with_answer(
            |f| edit_eth(f, leftover),
            |_, _| Err(os(os_code::UNCONFIRMED)),
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        apply_static(&page, cx);
        cx.run_until_parked();
        let cfg = page.update(cx, |p, cx| p.ip_config_from_editor(cx).unwrap());
        page.update(cx, |p, cx| p.send_repair(eth(), cfg, cx));
        cx.run_until_parked();
        assert_eq!(ipv4_requests(&h).len(), 1);
        let r = crate::helper::testing::recorded(cx);
        assert_eq!(r.len(), 1);
        assert!(
            r[0].description
                .starts_with("IPv4 address set (sent to Windows")
        );
        // The helper refuses every undo of a repair: none is offered.
        assert!(!r[0].undoable, "{r:?}");
        assert_eq!(r[0].ids, [crate::helper::testing::RECORD], "kept with it");
    }

    #[test]
    fn dhcp_is_not_sent_to_an_adapter_that_came_to_need_a_repair() {
        let (fake, h, mut cx) = with_answer(
            |f| {
                edit_eth(f, |a| {
                    a.dhcp4 = false;
                    for e in &mut a.addresses {
                        if e.addr.is_ipv4() {
                            e.origin = AddressOrigin::Manual;
                        }
                    }
                })
            },
            |_, _| Ok(op_proto::Reply::Done),
        );
        let (page, cx) = cx.add_window_view(|w, cx| OverviewPage::new(None, w, cx));
        cx.run_until_parked();
        // It loses its address after the page read it, before the click.
        edit_eth(&fake, unconfigured);
        page.update(cx, |p, _| p.ip_manual = false);
        cx.update(|w, cx| page.update(cx, |p, cx| p.apply_ip(w, cx)));
        cx.run_until_parked();
        assert!(
            ipv4_requests(&h).is_empty(),
            "not sent: it would be a repair"
        );
        assert!(
            last_toast(cx).contains("changed since"),
            "{}",
            last_toast(cx)
        );
        assert!(crate::helper::testing::recorded(cx).is_empty());
    }
}
