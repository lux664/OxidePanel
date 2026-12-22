//! DNS: pick a provider in one click (automatic, Cloudflare, Google, Quad9,
//! or your own servers), and choose whether lookups are encrypted with DNS
//! over HTTPS. Every choice applies at once and can be undone.

use super::{
    APPLYING, Load, Note, Outcome, copy_text, failed_card, glyph, load, message_card,
    status_banner, write,
};
use crate::page::{PageArgs, PageInfo};
use crate::pages::scaffold;
use crate::state::GlobalState;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, IntoElement, Render, ScrollHandle,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use op_core::{Category, PageId, SettingEntry, SettingTarget};
use op_ui::ActiveThemeExt;
use op_ui::controls::{
    Button, Card, Segmented, Select, SelectEvent, SettingRow, TextInput, section_header,
};
use op_ui::icons;
use op_win::network::{
    AdapterInfo, AdapterKind, AdapterStatus, DNS_PRESETS, DnsServer, DnsState, DohMode, Guid,
    IpFamily, NetError, NetService, identify_preset, is_global_v6, is_well_known_doh,
    parse_dns_input,
};
use std::net::IpAddr;

pub(super) const ID: PageId = PageId::new("network.dns");

/// A control the administrator helper cannot serve here: the shared label
/// beside it (the control shown disabled, or as its current value).
pub(super) fn admin_off(label: &'static str, control: impl IntoElement, cx: &App) -> gpui::Div {
    let t = cx.theme();
    div()
        .flex()
        .items_center()
        .gap(t.spacing.m)
        .child(
            div()
                .text_size(t.font.caption)
                .text_color(t.colors.text_muted)
                .child(label),
        )
        .child(control)
}
const CAT: Category = Category::Network;

pub(super) const INFO: PageInfo = PageInfo {
    id: ID,
    title: "DNS",
    description: "Choose DNS servers and encrypt lookups with DNS over HTTPS",
    category: CAT,
    icon: glyph::GLOBE,
    entries: ENTRIES,
    build,
};

const ENTRIES: &[SettingEntry] = &[
    SettingEntry::new(
        "network.dns.servers",
        "DNS servers",
        "Automatic, Cloudflare, Google, Quad9 or your own servers",
        &[
            "nameserver",
            "change dns",
            "custom dns",
            "1.1.1.1",
            "8.8.8.8",
            "9.9.9.9",
            "cloudflare",
            "google dns",
            "quad9",
            "resolver",
            "isp dns",
            "dhcp dns",
        ],
        CAT,
        SettingTarget::anchor(ID, "servers"),
    ),
    SettingEntry::new(
        "network.dns.doh",
        "DNS over HTTPS",
        "Encrypt DNS lookups so others on the network cannot read them",
        &[
            "doh",
            "encrypted dns",
            "secure dns",
            "private dns",
            "dns privacy",
            "https dns",
        ],
        CAT,
        SettingTarget::anchor(ID, "doh"),
    ),
    SettingEntry::new(
        "network.dns.flush",
        "Flush DNS cache",
        "Forget cached name lookups",
        &[
            "ipconfig /flushdns",
            "resolver cache",
            "dns cache",
            "clear dns",
            "reset dns cache",
        ],
        CAT,
        SettingTarget::anchor(ID, "tools"),
    ),
];

/// Section index of each anchor (0 is the header).
const ANCHORS: &[(&str, usize)] = &[("servers", 1), ("doh", 2), ("tools", 3)];

/// Provider choices in the segmented control: automatic, one per preset, custom.
const AUTOMATIC: usize = 0;
const CUSTOM: usize = DNS_PRESETS.len() + 1;

fn build(args: &PageArgs, window: &mut Window, cx: &mut App) -> AnyView {
    let anchor = args.anchor;
    cx.new(|cx| DnsPage::new(anchor, window, cx)).into()
}

struct Data {
    /// Adapters whose DNS can be set.
    adapters: Vec<AdapterInfo>,
    /// Index into `adapters`.
    selected: usize,
    /// The selected adapter's configured servers, or why they could not be read.
    dns: Result<DnsState, String>,
    helper: bool,
}

fn eligible(a: &AdapterInfo) -> bool {
    a.status != AdapterStatus::Disabled && a.kind != AdapterKind::Tunnel
}

fn read_all(svc: &NetService, want: Option<&Guid>) -> Result<Data, NetError> {
    let adapters: Vec<AdapterInfo> = svc.adapters()?.into_iter().filter(eligible).collect();
    let selected = want
        .and_then(|g| adapters.iter().position(|a| a.id == *g))
        .unwrap_or(0);
    let dns = match adapters.get(selected) {
        Some(a) => svc.dns(&a.id).map_err(|e| e.to_string()),
        None => Ok(DnsState::default()),
    };
    Ok(Data {
        adapters,
        selected,
        dns,
        helper: svc.helper_available(),
    })
}

pub struct DnsPage {
    scroll: ScrollHandle,
    /// Section to scroll to once loaded (a search result's anchor).
    pending_anchor: Option<usize>,
    seen_undo: u64,
    data: Load<Data>,
    /// The adapter the user picked (kept across reloads).
    adapter: Option<Guid>,
    /// What the last write left to say (needs administrator, sent but not
    /// confirmed, a restart needed).
    note: Option<Note>,
    /// A change is with Windows: the controls wait for it.
    busy: bool,
    custom_open: bool,
    custom_error: Option<String>,
    /// Why the encryption choice was refused.
    doh_error: Option<String>,
    /// After a refused write the typed servers stay as they are.
    keep_custom: bool,
    adapter_select: Entity<Select>,
    custom_v4: Entity<TextInput>,
    custom_v6: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl DnsPage {
    fn new(anchor: Option<&'static str>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.global::<GlobalState>().0.clone();
        let seen_undo = state.read(cx).undo_count;
        let adapter_select = cx.new(|cx| Select::new("Adapter", Vec::<SharedString>::new(), 0, cx));
        let custom_v4 = cx.new(|cx| {
            TextInput::new(cx)
                .label("IPv4 DNS servers")
                .placeholder("1.1.1.1, 8.8.8.8")
                .max_len(120)
        });
        let custom_v6 = cx.new(|cx| {
            TextInput::new(cx)
                .label("IPv6 DNS servers")
                .placeholder("optional")
                .max_len(200)
        });
        let subs = vec![
            cx.observe(&state, |this: &mut Self, state, cx| {
                let n = state.read(cx).undo_count;
                if n != this.seen_undo {
                    this.seen_undo = n;
                    this.reload(cx);
                }
            }),
            cx.subscribe(
                &adapter_select,
                |this: &mut Self, sel, _: &SelectEvent, cx| {
                    let ix = sel.read(cx).selected();
                    this.adapter = this
                        .data
                        .ready()
                        .and_then(|d| d.adapters.get(ix))
                        .map(|a| a.id.clone());
                    this.custom_open = false;
                    this.reload(cx);
                },
            ),
        ];
        // Applied once the data has arrived: before that the section the
        // anchor names does not exist yet.
        let pending_anchor = scaffold::anchor_index(ANCHORS, anchor);
        let scroll = ScrollHandle::new();
        let mut page = DnsPage {
            scroll,
            pending_anchor,
            seen_undo,
            data: Load::Loading,
            adapter: None,
            note: None,
            busy: false,
            custom_open: false,
            custom_error: None,
            doh_error: None,
            keep_custom: false,
            adapter_select,
            custom_v4,
            custom_v6,
            _subs: subs,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let want = self.adapter.clone();
        load(
            cx,
            move |svc| read_all(svc, want.as_ref()),
            |this: &mut Self, r, cx| {
                match r {
                    Ok(d) => {
                        let names: Vec<SharedString> = d
                            .adapters
                            .iter()
                            .map(|a| SharedString::from(a.name.clone()))
                            .collect();
                        let ix = d.selected;
                        this.adapter = d.adapters.get(ix).map(|a| a.id.clone());
                        this.adapter_select
                            .update(cx, |s, cx| s.set_options(names, ix, cx));
                        if let Ok(dns) = &d.dns
                            && !std::mem::take(&mut this.keep_custom)
                        {
                            this.fill_custom(dns, cx);
                        }
                        this.data = Load::Ready(d);
                    }
                    Err(e) => this.data = Load::Failed(e.to_string()),
                }
                if let Some(i) = this.pending_anchor.take() {
                    this.scroll.scroll_to_top_of_item(i);
                }
                cx.notify();
            },
        );
    }

    fn fill_custom(&mut self, dns: &DnsState, cx: &mut Context<Self>) {
        let join = |l: &[DnsServer]| {
            l.iter()
                .map(|s| s.addr.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (v4, v6) = (join(&dns.v4), join(&dns.v6));
        self.custom_v4.update(cx, |t, cx| t.set_text(v4, cx));
        self.custom_v6.update(cx, |t, cx| t.set_text(v6, cx));
    }

    fn current(&self) -> Option<(&AdapterInfo, &DnsState)> {
        let d = self.data.ready()?;
        let dns = d.dns.as_ref().ok()?;
        d.adapters.get(d.selected).map(|a| (a, dns))
    }

    /// 0 automatic, 1.. a preset, [`CUSTOM`] anything else (or being edited).
    fn provider_index(&self) -> usize {
        let Some((_, dns)) = self.current() else {
            return AUTOMATIC;
        };
        if self.custom_open {
            return CUSTOM;
        }
        if dns.is_automatic() {
            return AUTOMATIC;
        }
        match identify_preset(dns) {
            Some((p, _)) => 1 + DNS_PRESETS.iter().position(|x| x.id == p.id).unwrap_or(0),
            None => CUSTOM,
        }
    }

    fn doh_mode(&self) -> DohMode {
        let Some((_, dns)) = self.current() else {
            return DohMode::Off;
        };
        let all: Vec<DnsServer> = dns.v4.iter().chain(&dns.v6).cloned().collect();
        DohMode::of(&all).unwrap_or(DohMode::Off)
    }

    fn finished(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        self.busy = false;
        let applied = outcome == Outcome::Applied;
        // After an answer that may have changed the servers, show what is
        // set, not what was typed.
        let unsettled = matches!(outcome, Outcome::Unsettled(..));
        self.keep_custom = !applied && !unsettled && self.custom_open;
        if applied || unsettled {
            self.custom_open = false;
        }
        self.note = outcome.note();
        self.reload(cx);
        cx.notify();
    }

    /// True if a server on this adapter has DNS over HTTPS set outside
    /// OxidePanel (a template it never sets, or one Windows reports in a
    /// shape OxidePanel does not know). The helper changes nothing on such
    /// an adapter, so neither does this page.
    fn doh_other(&self) -> bool {
        self.current().is_some_and(|(_, dns)| {
            dns.v4.iter().chain(&dns.v6).any(|s| {
                matches!(
                    &s.doh,
                    Some(op_win::network::DohSetting {
                        template: op_win::network::DohTemplate::Custom(_),
                        ..
                    })
                )
            })
        })
    }

    /// Applies a whole DNS configuration to the selected adapter.
    fn apply(&mut self, new: DnsState, cx: &mut Context<Self>) {
        let Some(id) = self.adapter.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        if self.doh_other() {
            self.note = Some(Note::warning(OTHER_DOH));
            cx.notify();
            return;
        }
        // The families that will change, keyed as op-win keys them.
        let keys: Vec<String> = match self.current() {
            Some((_, now)) => [op_win::network::IpFamily::V4, op_win::network::IpFamily::V6]
                .into_iter()
                .filter(|f| now.family(*f) != new.family(*f))
                .map(|f| format!("{id}/{}", f.key()))
                .collect(),
            None => Vec::new(),
        };
        self.busy = true;
        cx.notify();
        write(
            cx,
            super::named(op_win::network::AREA_DNS, "DNS servers changed", keys, {
                let id = id.clone();
                move |svc| svc.dns(&id).ok().map(|d| format!("{d:?}"))
            }),
            move |svc| svc.set_dns(&id, &new),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }

    /// One choice in the provider control.
    fn choose_provider(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.custom_error = None;
        if ix == CUSTOM {
            self.custom_open = true;
            cx.notify();
            return;
        }
        self.custom_open = false;
        let Some((adapter, _)) = self.current() else {
            return;
        };
        let new = if ix == AUTOMATIC {
            DnsState::default()
        } else {
            preset_state(ix - 1, self.doh_mode(), adapter)
        };
        self.apply(new, cx);
    }

    fn apply_custom(&mut self, cx: &mut Context<Self>) {
        let parse = |text: &str, family: IpFamily| -> Result<Vec<DnsServer>, String> {
            let mode = DohMode::Off;
            parse_dns_input(text)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|a| {
                    if IpFamily::of(&a) == family {
                        Ok(DnsServer {
                            addr: a,
                            doh: mode.setting(),
                        })
                    } else {
                        Err(format!("{a} is not an {} address.", family.label()))
                    }
                })
                .collect()
        };
        let v4_text = self.custom_v4.read(cx).text().to_string();
        let v6_text = self.custom_v6.read(cx).text().to_string();
        let result = parse(&v4_text, IpFamily::V4).and_then(|v4| {
            if v4.is_empty() && v6_text.trim().is_empty() {
                return Err("Enter at least one DNS server, or choose Automatic.".to_string());
            }
            parse(&v6_text, IpFamily::V6).map(|v6| DnsState { v4, v6 })
        });
        match result {
            Ok(mut new) => {
                // Keep encryption on if it was on and the servers allow it.
                let mode = self.doh_mode();
                if let Err(m) = with_mode(&mut new, mode) {
                    self.custom_error = Some(m);
                    cx.notify();
                    return;
                }
                self.custom_error = None;
                self.apply(new, cx);
            }
            Err(m) => {
                self.custom_error = Some(m);
                cx.notify();
            }
        }
    }

    fn choose_doh(&mut self, mode: DohMode, cx: &mut Context<Self>) {
        let Some((_, dns)) = self.current() else {
            return;
        };
        let mut new = dns.clone();
        if new.is_automatic() {
            self.doh_error = Some(
                "Pick Cloudflare, Google or Quad9 first: encryption needs servers Windows knows."
                    .into(),
            );
            cx.notify();
            return;
        }
        if let Err(m) = with_mode(&mut new, mode) {
            self.doh_error = Some(m);
            cx.notify();
            return;
        }
        self.doh_error = None;
        self.apply(new, cx);
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        write(
            cx,
            None,
            |svc| svc.flush_dns_cache().map(Some),
            |this: &mut Self, o, cx| this.finished(o, cx),
        );
    }
}

/// Why DNS on an adapter with DNS over HTTPS set elsewhere is left alone.
const OTHER_DOH: &str = "Encryption on this adapter was set outside OxidePanel. OxidePanel does \
                         not replace it: change this adapter's DNS in Windows Settings.";

/// Servers of one preset in both families, as the adapter can use them.
fn preset_state(preset: usize, mode: DohMode, adapter: &AdapterInfo) -> DnsState {
    let p = &DNS_PRESETS[preset];
    DnsState {
        v4: p.servers(IpFamily::V4, mode),
        // Only with a global IPv6 address: otherwise those servers are
        // unreachable and every lookup waits for them to time out.
        v6: if adapter
            .ipv6()
            .any(|e| matches!(e.addr, IpAddr::V6(a) if is_global_v6(&a)))
        {
            p.servers(IpFamily::V6, mode)
        } else {
            Vec::new()
        },
    }
}

/// Sets DNS over HTTPS on every server, if Windows can do it for them.
fn with_mode(dns: &mut DnsState, mode: DohMode) -> Result<(), String> {
    if mode != DohMode::Off
        && dns
            .v4
            .iter()
            .chain(&dns.v6)
            .any(|s| !is_well_known_doh(&s.addr))
    {
        return Err(
            "Windows can only encrypt lookups for servers it knows (Cloudflare, Google and \
             Quad9). Choose one of those, or turn encryption off."
                .into(),
        );
    }
    for s in dns.v4.iter_mut().chain(dns.v6.iter_mut()) {
        s.doh = mode.setting();
    }
    Ok(())
}

impl Render for DnsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let t = cx.theme().clone();
        let mut header = scaffold::header(
            "DNS",
            Some("Pick who answers your name lookups. A choice applies at once."),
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
                sections.push(message_card(glyph::GLOBE, "Reading DNS settings", None, cx))
            }
            Load::Failed(e) => {
                let w = weak.clone();
                sections.push(failed_card(
                    "DNS settings",
                    e,
                    move |_, _, cx| {
                        w.update(cx, |p, cx| p.reload(cx)).ok();
                    },
                    cx,
                ));
            }
            Load::Ready(d) if d.adapters.is_empty() => sections.push(message_card(
                glyph::GLOBE,
                "No adapter to configure",
                Some("Enable a network adapter to set its DNS servers.".into()),
                cx,
            )),
            Load::Ready(d) => {
                let adapter = &d.adapters[d.selected];
                let automatic = d.dns.as_ref().is_ok_and(|x| x.is_automatic());
                let admin = crate::helper::admin_status(cx).narrowed(d.helper);
                let off = admin.label_or_default();
                let effective = if adapter.dns_servers.is_empty() {
                    "none".to_string()
                } else {
                    adapter
                        .dns_servers
                        .iter()
                        .map(|a| a.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                };

                // --- servers -------------------------------------------
                let w = weak.clone();
                let mut options: Vec<SharedString> = vec!["Automatic".into()];
                options.extend(DNS_PRESETS.iter().map(|p| SharedString::from(p.name)));
                options.push("Custom".into());
                let provider = if admin.usable {
                    Segmented::new(
                        "dns-provider",
                        "DNS provider",
                        options,
                        self.provider_index(),
                    )
                    .on_select(move |i, _, cx| {
                        w.update(cx, |p, cx| p.choose_provider(i, cx)).ok();
                    })
                    .into_any_element()
                } else {
                    let current = options[self.provider_index()].clone();
                    admin_off(off, div().child(current), cx).into_any_element()
                };
                let preset_note = match self.provider_index() {
                    _ if self.busy => APPLYING,
                    ix @ 1..CUSTOM => DNS_PRESETS[ix - 1].description,
                    _ if automatic => "Your router or provider chooses (DHCP).",
                    _ => "Your own servers.",
                };
                let mut servers = Card::new().child(
                    SettingRow::new("Adapter")
                        .id("dns-adapter")
                        .icon(glyph::ETHERNET)
                        .description("DNS is set per adapter.")
                        .control(self.adapter_select.clone()),
                );
                if let Err(e) = &d.dns {
                    servers = servers.child(
                        SettingRow::new("Could not read this adapter's DNS servers")
                            .icon(icons::WARNING)
                            .description(SharedString::from(e.clone())),
                    );
                } else {
                    servers = servers
                        .child(
                            SettingRow::new("DNS provider")
                                .id("dns-provider-row")
                                .indent()
                                .description(SharedString::from(preset_note))
                                .control(provider),
                        )
                        .child(
                            SettingRow::new("In use right now")
                                .id("dns-effective")
                                .indent()
                                .value(SharedString::from(effective.clone()))
                                .mono()
                                .control(
                                    Button::icon_only(
                                        "dns-effective-copy",
                                        glyph::COPY,
                                        "Copy the DNS servers in use",
                                    )
                                    .subtle()
                                    // Nothing to copy while the row says
                                    // "none".
                                    .disabled(adapter.dns_servers.is_empty())
                                    .on_click(
                                        move |_, _, cx| {
                                            copy_text(&effective, "the DNS servers in use", cx)
                                        },
                                    ),
                                ),
                        );
                }
                if self.custom_open && d.dns.is_ok() {
                    let w = weak.clone();
                    let field = |label: &'static str, input: &Entity<TextInput>| {
                        div()
                            .flex()
                            .items_center()
                            .gap(t.spacing.m)
                            .child(
                                div()
                                    .w(px(110.))
                                    .text_color(t.colors.text_muted)
                                    .child(label),
                            )
                            .child(div().w(px(320.)).child(input.clone()))
                    };
                    let mut editor = div()
                        .flex()
                        .flex_col()
                        .gap(t.spacing.s)
                        .px(t.spacing.l)
                        .pb(t.spacing.m)
                        .child(field("IPv4 servers", &self.custom_v4))
                        .child(field("IPv6 servers", &self.custom_v6));
                    if let Some(e) = &self.custom_error {
                        editor = editor.child(div().text_color(t.colors.danger).child(e.clone()));
                    }
                    let apply = Button::new(
                        "dns-custom-apply",
                        if self.busy {
                            "Applying\u{2026}"
                        } else {
                            "Apply"
                        },
                    )
                    .primary()
                    .disabled(self.busy || !admin.usable)
                    .on_click(move |_, _, cx| {
                        w.update(cx, |p, cx| p.apply_custom(cx)).ok();
                    });
                    editor = editor.child(if admin.usable {
                        div().flex().child(apply)
                    } else {
                        admin_off(off, apply, cx)
                    });
                    servers = servers.child(editor);
                }
                sections.push(
                    div()
                        .child(section_header("DNS servers", cx))
                        .child(servers)
                        .into_any_element(),
                );

                // --- DNS over HTTPS --------------------------------------
                let w = weak.clone();
                let mode = self.doh_mode();
                let doh = if admin.usable {
                    Segmented::new(
                        "dns-doh",
                        "DNS over HTTPS",
                        DohMode::ALL.map(|m| m.label()),
                        DohMode::ALL.iter().position(|m| *m == mode).unwrap_or(0),
                    )
                    .on_select(move |i, _, cx| {
                        let m = DohMode::ALL[i];
                        w.update(cx, |p, cx| p.choose_doh(m, cx)).ok();
                    })
                    .into_any_element()
                } else {
                    admin_off(off, div().child(mode.label()), cx).into_any_element()
                };
                if d.dns.is_ok() {
                    let row = SettingRow::new("DNS over HTTPS")
                        .id("dns-doh-row")
                        .icon(glyph::LOCK);
                    let row = if self.doh_other() {
                        // Not a mode OxidePanel sets: say so, offer nothing.
                        row.description(SharedString::from(format!(
                            "Other, set outside OxidePanel. {OTHER_DOH}"
                        )))
                    } else {
                        row.description(if automatic {
                            "Pick Cloudflare, Google or Quad9 above to turn this on."
                        } else {
                            "Encrypts lookups so others on the network cannot read them."
                        })
                        .control(doh)
                    };
                    let mut block = div()
                        .child(section_header("Encryption", cx))
                        .child(Card::new().child(row));
                    if let Some(e) = &self.doh_error {
                        block = block.child(
                            div()
                                .px(t.spacing.l)
                                .pt(t.spacing.s)
                                .text_color(t.colors.danger)
                                .child(e.clone()),
                        );
                    }
                    sections.push(block.into_any_element());
                }

                // --- tools ---------------------------------------------
                let w = weak.clone();
                sections.push(
                    div()
                        .child(section_header("Tools", cx))
                        .child(
                            Card::new().child(
                                SettingRow::new("Flush DNS cache")
                                    .id("flush")
                                    .description("Forget cached lookups, for example after changing servers or the hosts file.")
                                    .control({
                                        let flush = Button::new("dns-flush", "Flush")
                                            .disabled(self.busy || !admin.usable)
                                            .on_click(move |_, _, cx| {
                                                w.update(cx, |p, cx| p.flush(cx)).ok();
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
        scaffold::body("network-dns-page", &self.scroll, sections, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::network::testing::{install, journal, undo_last};
    use crate::test_support::setup;
    use op_win::network::{DohTemplate, FakeNetwork};

    fn eth() -> Guid {
        FakeNetwork::guid(1)
    }

    fn open(
        seed: impl FnOnce(&FakeNetwork),
    ) -> (std::sync::Arc<FakeNetwork>, gpui::TestAppContext) {
        let fake = install(seed);
        let (cx, _launcher) = setup("net-dns", None, None);
        (fake, cx)
    }

    #[test]
    fn loads_the_adapters_that_can_be_configured() {
        let (_fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("loaded");
            // The disabled virtual adapter is left out.
            assert_eq!(d.adapters.len(), 2);
            assert_eq!(d.adapters[0].id, eth());
            // The sample's router address is not a preset: shown as custom.
            assert_eq!(p.provider_index(), CUSTOM);
            assert_eq!(p.doh_mode(), DohMode::Off);
        });
    }

    #[test]
    fn one_choice_applies_a_preset_and_undo_restores_it() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.dns_now(&eth());

        page.update(cx, |p, cx| p.choose_provider(1, cx));
        cx.run_until_parked();
        let now = fake.dns_now(&eth());
        assert_eq!(
            now.v4
                .iter()
                .map(|s| s.addr.to_string())
                .collect::<Vec<_>>(),
            ["1.1.1.1", "1.0.0.1"]
        );
        assert_eq!(journal(cx).len(), 1);
        page.read_with(cx, |p, _| assert_eq!(p.provider_index(), 1));

        undo_last(cx);
        assert_eq!(fake.dns_now(&eth()), before);
        page.read_with(cx, |p, _| assert_eq!(p.provider_index(), CUSTOM));
    }

    #[test]
    fn automatic_clears_the_servers() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.choose_provider(AUTOMATIC, cx));
        cx.run_until_parked();
        assert!(fake.dns_now(&eth()).is_automatic());
        page.read_with(cx, |p, _| assert_eq!(p.provider_index(), AUTOMATIC));
    }

    #[test]
    fn encryption_follows_the_preset_and_undoes() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.choose_provider(2, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.choose_doh(DohMode::Encrypted, cx));
        cx.run_until_parked();
        let now = fake.dns_now(&eth());
        assert!(now.v4.iter().all(|s| matches!(
            &s.doh,
            Some(d) if d.template == DohTemplate::Auto && !d.fallback_udp
        )));
        page.read_with(cx, |p, _| {
            assert_eq!(p.doh_mode(), DohMode::Encrypted);
            // Still recognised as the same provider.
            assert_eq!(p.provider_index(), 2);
        });
        assert_eq!(journal(cx).len(), 2);

        undo_last(cx);
        assert!(fake.dns_now(&eth()).v4.iter().all(|s| s.doh.is_none()));
        page.read_with(cx, |p, _| assert_eq!(p.doh_mode(), DohMode::Off));
    }

    #[test]
    fn encryption_is_refused_for_servers_windows_does_not_know() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        let writes = fake.writes().len();
        page.update(cx, |p, cx| p.choose_doh(DohMode::Encrypted, cx));
        cx.run_until_parked();
        assert_eq!(fake.writes().len(), writes);
        page.read_with(cx, |p, _| assert!(p.doh_error.is_some()));
        assert!(journal(cx).is_empty());
    }

    #[test]
    fn custom_servers_are_checked_before_anything_is_written() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        let writes = fake.writes().len();
        page.update(cx, |p, cx| {
            p.choose_provider(CUSTOM, cx);
            p.custom_v4
                .update(cx, |t, cx| t.set_text("not an address", cx));
            p.apply_custom(cx);
        });
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(p.custom_error.is_some()));
        assert_eq!(fake.writes().len(), writes);

        page.update(cx, |p, cx| {
            p.custom_v4
                .update(cx, |t, cx| t.set_text("9.9.9.10, 9.9.9.11", cx));
            p.apply_custom(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            fake.dns_now(&eth())
                .v4
                .iter()
                .map(|s| s.addr.to_string())
                .collect::<Vec<_>>(),
            ["9.9.9.10", "9.9.9.11"]
        );
        page.read_with(cx, |p, _| {
            assert!(p.custom_error.is_none());
            assert_eq!(p.provider_index(), CUSTOM);
        });
    }

    #[test]
    fn without_the_helper_a_change_is_refused_with_a_note() {
        let (fake, mut cx) = open(|f| f.set_helper_available(false));
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        let before = fake.dns_now(&eth());
        page.update(cx, |p, cx| p.choose_provider(1, cx));
        cx.run_until_parked();
        assert_eq!(fake.dns_now(&eth()), before);
        assert!(journal(cx).is_empty());
        page.read_with(cx, |p, _| {
            assert!(p.note.is_some());
            assert!(!p.data.ready().expect("still loaded").helper);
        });
    }

    #[test]
    fn a_failed_read_shows_an_error_and_a_retry_works() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("adapters", NetError::Invalid("boom".into()));
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(matches!(p.data, Load::Failed(_))));
        page.update(cx, |p, cx| p.reload(cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(p.data.ready().is_some()));
    }

    #[test]
    fn flushing_the_cache_is_recorded_as_irreversible() {
        let (fake, mut cx) = open(|_| {});
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.flush(cx));
        cx.run_until_parked();
        assert_eq!(fake.flush_count(), 1);
        let records = journal(cx);
        assert_eq!(records.len(), 1);
        assert!(!records[0].can_undo());
    }

    #[test]
    fn one_adapter_with_unreadable_dns_does_not_block_the_page() {
        let (fake, mut cx) = open(|_| {});
        fake.fail_next("dns", NetError::NotFound("no bindings".into()));
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            let d = p.data.ready().expect("the page still opens");
            assert_eq!(d.adapters.len(), 2);
            assert!(d.dns.is_err());
        });
        // Picking the other adapter works.
        page.update(cx, |p, _| p.adapter = Some(FakeNetwork::guid(2)));
        page.update(cx, |p, cx| p.reload(cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| {
            assert!(p.data.ready().expect("ready").dns.is_ok())
        });
    }

    #[test]
    fn a_refused_custom_edit_keeps_what_was_typed() {
        let (fake, mut cx) = open(|f| f.set_helper_available(false));
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| {
            p.choose_provider(CUSTOM, cx);
            p.custom_v4.update(cx, |t, cx| t.set_text("9.9.9.10", cx));
            p.apply_custom(cx);
        });
        cx.run_until_parked();
        assert_eq!(fake.dns_now(&eth()).v4[0].addr.to_string(), "192.168.1.1");
        page.read_with(cx, |p, cx| {
            assert!(p.custom_open);
            assert_eq!(p.custom_v4.read(cx).text(), "9.9.9.10");
        });
    }

    // ---- end to end: page → session → in-process helper → shared fake ----

    use crate::helper::channels::HelperNet;
    use crate::helper::testing::{InProcess, over_win::WinNet};
    use crate::state::{Services, shown_toasts};
    use std::sync::{Arc, Mutex};

    /// Puts the in-process helper behind the page: its handler writes the
    /// fake the page reads. Call before opening the page.
    fn with_helper(fake: &Arc<FakeNetwork>, cx: &mut gpui::TestAppContext) -> InProcess {
        fake.set_helper_available(true);
        let shared = fake.clone();
        let h = InProcess::with_backends(move || {
            let sys = Arc::new(Mutex::new(op_helper::backend::fake::FakeSystem::default()));
            let mut b = op_helper::backend::fake::backends(&sys, Default::default());
            b.net = Box::new(WinNet(shared.clone()));
            b
        });
        let session = h.session();
        super::super::use_test_backend(
            NetService::fake(fake).with_machine(Arc::new(HelperNet(session.clone()))),
        );
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        h
    }

    #[test]
    fn a_preset_goes_through_the_helper_and_undoes_through_its_journal() {
        let (fake, mut cx) = open(|_| {});
        let h = with_helper(&fake, &mut cx);
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.read_with(cx, |p, _| assert!(p.data.ready().unwrap().helper));
        let before = fake.dns_now(&eth());

        page.update(cx, |p, cx| p.choose_provider(1, cx));
        cx.run_until_parked();
        let servers: Vec<String> = fake
            .dns_now(&eth())
            .v4
            .iter()
            .map(|s| s.addr.to_string())
            .collect();
        assert_eq!(servers, ["1.1.1.1", "1.0.0.1"]);
        assert_eq!(journal(cx).len(), 1);
        assert_eq!(h.journal.records().len(), 1, "the helper journalled it");

        undo_last(cx);
        assert_eq!(fake.dns_now(&eth()), before);
        let records = h.journal.records();
        assert_eq!(records.len(), 2);
        assert!(records[1].entry.undoes.is_some(), "undone by the helper");
        assert_eq!(h.launches(), 1);
    }

    #[test]
    fn undo_after_the_servers_changed_is_refused_and_keeps_the_newer_value() {
        let (fake, mut cx) = open(|_| {});
        let h = with_helper(&fake, &mut cx);
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| p.choose_provider(1, cx));
        cx.run_until_parked();
        // Someone else sets other servers.
        let newer = op_win::network::DnsState {
            v4: vec![op_win::network::DnsServer::plain(
                "9.9.9.9".parse().unwrap(),
            )],
            v6: vec![],
        };
        fake.set_dns_state(eth(), newer.clone());
        undo_last(cx);
        let toast = cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap());
        assert!(toast.contains("changed since"), "{toast}");
        assert_eq!(fake.dns_now(&eth()), newer);
        assert_eq!(h.journal.records().len(), 1, "nothing undone");
    }

    // ---- replies with a meaning of their own (scripted helper) ----------

    use crate::helper::testing::{Scripted, os};
    use op_proto::{HelperError, Request, os_code};

    /// The page's writes go to `h`; reads stay on the fake.
    fn scripted(fake: &Arc<FakeNetwork>, h: &Scripted) {
        super::super::use_test_backend(
            NetService::fake(fake).with_machine(Arc::new(HelperNet(h.session()))),
        );
    }

    fn journal_count(cx: &mut gpui::VisualTestContext) -> u64 {
        cx.update(|_, cx| {
            cx.global::<crate::state::GlobalState>()
                .0
                .read(cx)
                .journal_count
        })
    }

    fn last_toast(cx: &mut gpui::VisualTestContext) -> String {
        cx.update(|_, cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    fn cloudflare() -> op_win::network::DnsState {
        op_win::network::DnsState {
            v4: ["1.1.1.1", "1.0.0.1"]
                .map(|a| op_win::network::DnsServer::plain(a.parse().unwrap()))
                .to_vec(),
            v6: vec![],
        }
    }

    /// Fakes and a scripted helper whose answers see the fake.
    fn with_answer(
        answer: impl Fn(&FakeNetwork, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Arc<FakeNetwork>, Scripted, gpui::TestAppContext) {
        let (fake, cx) = open(|_| {});
        let shared = fake.clone();
        let h = Scripted::new(move |r| answer(&shared, r));
        scripted(&fake, &h);
        (fake, h, cx)
    }

    /// Opens the page and picks Cloudflare; the write is not run yet.
    fn pick_cloudflare(
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::Entity<DnsPage>, &mut gpui::VisualTestContext) {
        let (page, vcx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        vcx.run_until_parked();
        page.update(vcx, |p, cx| p.choose_provider(1, cx));
        (page, vcx)
    }

    #[test]
    fn unconfirmed_is_neither_success_nor_failure_and_shows_what_is_set() {
        // Windows took the change but it did not read back in time; here it
        // had landed after all.
        let (fake, _h, mut cx) = with_answer(|fake, _| {
            fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
            Err(os(os_code::UNCONFIRMED))
        });
        let (page, vcx) = pick_cloudflare(&mut cx);
        let before = journal_count(vcx);
        vcx.run_until_parked();
        assert!(
            last_toast(vcx).contains("could not be confirmed"),
            "{}",
            last_toast(vcx)
        );
        assert!(!last_toast(vcx).contains("Could not change"));
        // In History, with an Undo by the helper's record.
        assert_eq!(
            crate::helper::testing::recorded(vcx),
            vec![crate::helper::testing::Recorded {
                description:
                    "DNS servers changed (sent to Windows, not confirmed when it was made)".into(),
                undoable: true,
                ids: vec![crate::helper::testing::RECORD],
            }]
        );
        assert!(
            journal_count(vcx) > before,
            "History was told to read again"
        );
        page.read_with(vcx, |p, _| {
            assert!(!p.busy);
            assert_eq!(p.provider_index(), 1, "the page re-read: Cloudflare is set");
            let n = p.note.clone().expect("a note");
            assert!(!n.warn && n.text.contains("could not be confirmed"));
        });
        assert_eq!(fake.dns_now(&eth()), cloudflare());
    }

    #[test]
    fn a_failed_rollback_says_so_and_shows_what_is_left() {
        let (_fake, _h, mut cx) = with_answer(|fake, _| {
            fake.set_dns_state(FakeNetwork::guid(1), op_win::network::DnsState::default());
            Err(os(os_code::ROLLBACK_FAILED))
        });
        let (page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        assert!(last_toast(vcx).contains("could not be put back"));
        let r = crate::helper::testing::recorded(vcx);
        assert_eq!(r.len(), 1);
        assert!(r[0].description.contains("could not be put back") && r[0].undoable);
        assert_eq!(r[0].ids, [crate::helper::testing::RECORD]);
        page.read_with(vcx, |p, _| {
            assert_eq!(p.provider_index(), AUTOMATIC, "what is left now");
            assert!(p.note.as_ref().unwrap().warn);
        });
    }

    #[test]
    fn restart_needed_is_not_a_failure() {
        let (_fake, _h, mut cx) = with_answer(|_, _| Err(os(os_code::RESTART_REQUIRED)));
        let (page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        let t = last_toast(vcx);
        assert!(t.contains("takes effect after a restart"), "{t}");
        assert!(!t.contains("Could not") && !t.contains("refused"), "{t}");
        page.read_with(vcx, |p, _| {
            let n = p.note.clone().unwrap();
            assert!(!n.warn && n.text.contains("after a restart"));
        });
    }

    #[test]
    fn a_refusal_shows_the_helpers_reason_as_it_is() {
        let (fake, _h, mut cx) = with_answer(|_, _| {
            Err(HelperError::policy(
                "Windows has no DNS over HTTPS template for this server",
            ))
        });
        let before = fake.dns_now(&eth());
        let (page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        assert_eq!(
            last_toast(vcx),
            "Windows has no DNS over HTTPS template for this server."
        );
        assert_eq!(fake.dns_now(&eth()), before);
        page.read_with(vcx, |p, _| assert!(p.note.is_none()));
    }

    #[test]
    fn while_windows_confirms_the_control_waits_and_a_second_choice_is_ignored() {
        let (_fake, h, mut cx) = with_answer(|_, _| Err(os(os_code::UNCONFIRMED)));
        let (page, vcx) = pick_cloudflare(&mut cx);
        page.update(vcx, |p, cx| {
            assert!(p.busy, "busy until the helper answers");
            p.choose_provider(2, cx);
        });
        vcx.run_until_parked();
        let sent: Vec<String> = h
            .requests()
            .iter()
            .filter_map(|r| match r {
                Request::SetDnsServers { servers, .. } => Some(
                    servers
                        .iter()
                        .map(|s| s.addr.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                _ => None,
            })
            .collect();
        assert!(!sent.is_empty());
        assert!(sent.iter().all(|s| !s.contains("8.8.8.8")), "{sent:?}");
        page.read_with(vcx, |p, _| assert!(!p.busy));
    }

    #[test]
    fn doh_set_outside_oxidepanel_is_shown_and_left_alone() {
        let (fake, mut cx) = open(|f| {
            let mut dns = cloudflare();
            for s in &mut dns.v4 {
                s.doh = Some(op_win::network::DohSetting {
                    template: DohTemplate::Custom("unrecognised DNS over HTTPS setting".into()),
                    fallback_udp: false,
                });
            }
            f.set_dns_state(FakeNetwork::guid(1), dns);
        });
        let h = Scripted::new(|_| Err(HelperError::policy("must not be sent")));
        scripted(&fake, &h);
        let (page, cx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        cx.run_until_parked();
        page.update(cx, |p, cx| {
            assert!(p.doh_other());
            p.choose_provider(2, cx);
        });
        cx.run_until_parked();
        assert!(h.requests().is_empty(), "nothing replaces it");
        page.read_with(cx, |p, _| {
            assert!(p.note.as_ref().unwrap().text.contains("outside OxidePanel"));
        });
    }

    #[test]
    fn an_error_code_that_changed_nothing_records_nothing() {
        let (_fake, _h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::aborted(5)));
        let (_page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        let t = last_toast(vcx);
        assert!(
            t.contains("error 5") && t.contains("nothing was changed"),
            "{t}"
        );
        assert!(crate::helper::testing::recorded(vcx).is_empty());
    }

    #[test]
    fn an_error_with_no_record_records_nothing() {
        let (_fake, _h, mut cx) = with_answer(|_, _| Err(crate::helper::testing::not_recorded(5)));
        let (_page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        let t = last_toast(vcx);
        assert!(
            t.contains("error 5") && t.contains("nothing was changed"),
            "{t}"
        );
        assert!(crate::helper::testing::recorded(vcx).is_empty());
    }

    #[test]
    fn an_error_code_after_which_it_moved_is_kept_in_history() {
        let (_fake, _h, mut cx) = with_answer(|fake, _| {
            fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
            Err(os(5))
        });
        let (_page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        assert!(
            last_toast(vcx).contains("made in part"),
            "{}",
            last_toast(vcx)
        );
        let r = crate::helper::testing::recorded(vcx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].description.contains("made in part") && r[0].undoable);
    }

    #[test]
    fn a_confirmed_change_supersedes_an_unconfirmed_one_for_the_same_setting() {
        use crate::helper::testing::history_rows;
        let (_fake, h, mut cx) = with_answer(|fake, _| {
            fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
            Err(os(os_code::UNCONFIRMED))
        });
        let (page, vcx) = pick_cloudflare(&mut cx);
        vcx.run_until_parked();
        assert!(history_rows(vcx)[0].can_undo, "unconfirmed, by its record");
        // The next change to the same servers is confirmed.
        h.answer(|_| {
            Ok(op_proto::Reply::Applied {
                journal_id: 5,
                before: op_proto::Snapshot::Enabled(false),
                after: op_proto::Snapshot::Enabled(true),
            })
        });
        page.update(vcx, |p, cx| p.choose_provider(2, cx));
        vcx.run_until_parked();
        let rows = history_rows(vcx);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].can_undo, "the newer one");
        assert!(!rows[1].can_undo, "superseded: {rows:?}");
        assert!(rows[1].note.as_deref().unwrap().contains("Changed since"));
    }

    /// A DNS change of both families whose IPv6 part fails: v4 first (the
    /// fake follows it), then v6, then op-win's own put-back of v4.
    fn both_families(
        v6: impl Fn() -> HelperError + Send + Sync + 'static,
        put_back: impl Fn() -> Result<op_proto::Reply, HelperError> + Send + Sync + 'static,
        undo: impl Fn() -> Result<op_proto::Reply, HelperError> + Send + Sync + 'static,
    ) -> (
        Arc<FakeNetwork>,
        Scripted,
        gpui::Entity<DnsPage>,
        gpui::VisualTestContext,
    ) {
        let (fake, h, mut cx) = with_answer(move |fake, r| match r {
            Request::SetDnsServers {
                family: op_proto::IpFamily::V4,
                servers,
                ..
            } if servers.iter().any(|s| s.addr.to_string() == "1.1.1.1") => {
                fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
                Ok(op_proto::Reply::Applied {
                    journal_id: 1,
                    before: op_proto::Snapshot::Enabled(false),
                    after: op_proto::Snapshot::Enabled(true),
                })
            }
            Request::SetDnsServers {
                family: op_proto::IpFamily::V6,
                ..
            } => Err(v6()),
            Request::SetDnsServers { .. } => {
                let r = put_back();
                if r.is_ok() {
                    fake.set_dns_state(FakeNetwork::guid(1), Default::default());
                }
                r
            }
            _ => undo(),
        });
        let (page, vcx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        vcx.run_until_parked();
        let mut new = cloudflare();
        new.v6 = vec![op_win::network::DnsServer::plain(
            "2606:4700:4700::1111".parse().unwrap(),
        )];
        page.update(vcx, |p, cx| p.apply(new, cx));
        vcx.run_until_parked();
        let vcx = vcx.clone();
        (fake, h, page, vcx)
    }

    fn undo_requests(h: &Scripted) -> usize {
        h.requests()
            .iter()
            .filter(|r| matches!(r, Request::UndoMachineChange { .. }))
            .count()
    }

    #[test]
    fn a_part_op_win_put_back_is_not_put_back_again() {
        use crate::helper::testing::{aborted, recorded};
        let (_fake, h, _page, mut vcx) = both_families(
            || aborted(5),
            || {
                Ok(op_proto::Reply::Applied {
                    journal_id: 2,
                    before: op_proto::Snapshot::Enabled(true),
                    after: op_proto::Snapshot::Enabled(false),
                })
            },
            || panic!("nothing to undo"),
        );
        assert_eq!(
            h.requests().len(),
            3,
            "v4, v6, v4 put back: {:?}",
            h.requests()
        );
        assert_eq!(
            undo_requests(&h),
            0,
            "op-win already put v4 back: {:?}",
            h.requests()
        );
        assert!(last_toast(&mut vcx).contains("nothing was changed"));
        assert!(recorded(&mut vcx).is_empty());
    }

    #[test]
    fn a_part_that_could_not_be_put_back_is_said_and_kept() {
        use crate::helper::testing::{aborted, not_recorded, recorded};
        let (_fake, h, _page, mut vcx) = both_families(
            || aborted(5),
            || Err(not_recorded(5)),
            || Err(not_recorded(5)),
        );
        assert_eq!(undo_requests(&h), 1, "tried once more, by its id");
        let t = last_toast(&mut vcx);
        assert!(t.contains("could not be put back"), "{t}");
        assert!(!t.contains("nothing was changed"), "{t}");
        let r = recorded(&mut vcx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].description.contains("could not be put back"));
        assert!(r[0].undoable && r[0].ids == [1], "the part still in effect");
    }

    /// Picks Cloudflare and leaves the page before the helper answers.
    fn pick_then_leave(
        answer: impl Fn(&FakeNetwork, &Request) -> Result<op_proto::Reply, HelperError>
        + Send
        + Sync
        + 'static,
    ) -> (Scripted, gpui::TestAppContext) {
        let (_fake, h, mut cx) = with_answer(answer);
        h.serve_history(&mut cx);
        {
            let (page, vcx) = pick_cloudflare(&mut cx);
            crate::helper::testing::leave(page, vcx);
        }
        cx.run_until_parked();
        (h, cx)
    }

    #[test]
    fn a_confirmed_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{recorded, undo_newest, undone};
        let (h, mut cx) = pick_then_leave(|fake, r| match r {
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            _ => {
                fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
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
                .contains(&Request::UndoMachineChange { journal_id: 7 })
        );
        assert!(!recorded(&mut cx)[0].undoable, "undone");
    }

    #[test]
    fn an_unknown_answer_after_the_page_was_left_reaches_history() {
        use crate::helper::testing::{RECORD, recorded};
        let (_h, mut cx) = pick_then_leave(|fake, _| {
            fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
            Err(os(os_code::UNCONFIRMED))
        });
        let r = recorded(&mut cx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [RECORD], "{r:?}");
    }

    #[test]
    fn a_refusal_after_the_page_was_left_records_nothing() {
        use crate::helper::testing::{aborted, newest_toast, not_recorded, recorded};
        for e in [aborted(5), not_recorded(5)] {
            let (_h, mut cx) = pick_then_leave(move |_, _| Err(e.clone()));
            assert!(recorded(&mut cx).is_empty());
            assert!(newest_toast(&mut cx).contains("nothing was changed"));
        }
    }

    #[test]
    fn nothing_is_written_on_top_of_a_part_that_may_still_land() {
        use crate::helper::testing::{RECORD, recorded};
        let (_fake, h, _page, mut vcx) = both_families(
            || os(os_code::UNCONFIRMED),
            || panic!("no put-back on top of an unsettled part"),
            || panic!("nothing to undo"),
        );
        assert_eq!(h.requests().len(), 2, "v4, v6 only: {:?}", h.requests());
        let r = recorded(&mut vcx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].ids, [1, RECORD], "both parts, by their records");
        assert!(r[0].undoable);
        let t = last_toast(&mut vcx);
        assert!(t.contains("could not be confirmed"), "{t}");
    }

    #[test]
    fn a_lost_helper_is_not_launched_again_within_one_change() {
        use crate::helper::testing::{newest_toast, recorded};
        let (_fake, h, mut cx) = with_answer(|fake, r| match r {
            Request::SetDnsServers {
                family: op_proto::IpFamily::V4,
                ..
            } => {
                fake.set_dns_state(FakeNetwork::guid(1), cloudflare());
                Ok(op_proto::Reply::Applied {
                    journal_id: 1,
                    before: op_proto::Snapshot::Enabled(false),
                    after: op_proto::Snapshot::Enabled(true),
                })
            }
            _ => panic!("nothing is sent after the loss: {r:?}"),
        });
        let (page, vcx) = cx.add_window_view(|w, cx| DnsPage::new(None, w, cx));
        vcx.run_until_parked();
        let mut new = cloudflare();
        new.v6 = vec![op_win::network::DnsServer::plain(
            "2606:4700:4700::1111".parse().unwrap(),
        )];
        // IPv4 answers; the helper stops with IPv6.
        h.lose_after(1);
        page.update(vcx, |p, cx| p.apply(new, cx));
        vcx.run_until_parked();
        assert_eq!(h.launches(), 1, "one prompt for the whole change");
        assert_eq!(h.requests().len(), 2, "{:?}", h.requests());
        assert!(newest_toast(vcx).contains("stopped before it answered"));
        // The confirmed IPv4 part can still be undone, by its record.
        let r = recorded(vcx);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].undoable && r[0].ids == [1], "{r:?}");
    }

    #[test]
    fn an_undo_that_could_not_put_a_part_back_says_so() {
        use crate::helper::testing::{RECORD, history_rows, not_recorded, undo_newest, undone};
        let (_fake, h, _page, mut vcx) = both_families(
            || os(os_code::UNCONFIRMED),
            || panic!("no put-back"),
            || panic!("set below"),
        );
        // Undo: the unknown part goes back, the confirmed one has changed
        // since, and redoing the first to put it back fails.
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Ok(undone(RECORD))
            }
            Request::UndoMachineChange { .. } => Err(HelperError::Conflict {
                actual: op_proto::Snapshot::Enabled(true),
            }),
            _ => Err(not_recorded(5)),
        });
        h.serve_history(&mut vcx);
        undo_newest(&mut vcx);
        let t = last_toast(&mut vcx);
        assert!(t.contains("could not be put back"), "{t}");
        let row = history_rows(&mut vcx)[0].clone();
        let note = row.note.unwrap();
        assert!(note.contains("could not be put back"), "{note}");
        assert!(!note.starts_with("Changed since"), "{note}");
    }

    #[test]
    fn a_two_part_entry_whose_newest_part_waits_is_not_dismissed() {
        use crate::helper::testing::{RECORD, history_rows, undo_newest};
        use crate::pages::history::PART_NOT_TAKEN_EFFECT;
        let (_fake, h, _page, mut vcx) = both_families(
            || os(os_code::UNCONFIRMED),
            || panic!("no put-back"),
            || panic!("set below"),
        );
        h.answer(|_| Err(HelperError::policy(op_proto::refusal::NOT_YET)));
        h.serve_history(&mut vcx);
        undo_newest(&mut vcx);
        assert_eq!(
            h.requests().last(),
            Some(&Request::UndoMachineChange { journal_id: RECORD })
        );
        let row = history_rows(&mut vcx)[0].clone();
        assert!(
            row.can_undo && !row.can_dismiss,
            "IPv4 is in effect: {row:?}"
        );
        assert_eq!(row.note.as_deref(), Some(PART_NOT_TAKEN_EFFECT));
    }

    #[test]
    fn a_part_that_never_took_effect_does_not_stop_the_undo_of_the_others() {
        use crate::helper::testing::{RECORD, newest_toast, recorded, undo_newest, undone};
        let (_fake, h, _page, mut vcx) = both_families(
            || os(os_code::UNCONFIRMED),
            || panic!("no put-back"),
            || panic!("set below"),
        );
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::policy(op_proto::refusal::NEVER_APPLIED))
            }
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            _ => panic!("{r:?}"),
        });
        h.serve_history(&mut vcx);
        undo_newest(&mut vcx);
        assert!(
            h.requests()
                .contains(&Request::UndoMachineChange { journal_id: 1 }),
            "IPv4 is undone too: {:?}",
            h.requests()
        );
        assert!(!recorded(&mut vcx)[0].undoable, "undone");
        let t = newest_toast(&mut vcx);
        assert!(t.contains("never taken effect"), "{t}");
    }
}
