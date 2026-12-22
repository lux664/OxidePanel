//! Plain data for the network area: adapters, DNS, proxy, network profiles,
//! Wi-Fi profiles. No handles, no Win32. Everything the journal needs to
//! store is encodable as text (`encode`/`decode` pairs), because the journal
//! carries `op_core::Value`s.

use super::NetError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

// ---------------------------------------------------------------- ids

/// An adapter or network GUID in the canonical form `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`
/// (upper case, braces). Constructed only through [`Guid::parse`], so a value
/// that exists is well formed and can be used in a journal key or a helper
/// request without further checks.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Guid(String);

impl Guid {
    /// Parses `{GUID}` or a bare `GUID`, any case.
    pub fn parse(s: &str) -> Option<Guid> {
        let t = s.trim();
        let t = t.strip_prefix('{').unwrap_or(t);
        let t = t.strip_suffix('}').unwrap_or(t);
        let parts: Vec<&str> = t.split('-').collect();
        let lens = [8usize, 4, 4, 4, 12];
        if parts.len() != 5 {
            return None;
        }
        for (p, l) in parts.iter().zip(lens) {
            if p.len() != l || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
        }
        Some(Guid(format!("{{{}}}", t.to_ascii_uppercase())))
    }

    /// The canonical text, braces included.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// IPv4 or IPv6.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum IpFamily {
    V4,
    V6,
}

impl IpFamily {
    pub fn of(addr: &IpAddr) -> IpFamily {
        match addr {
            IpAddr::V4(_) => IpFamily::V4,
            IpAddr::V6(_) => IpFamily::V6,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            IpFamily::V4 => "IPv4",
            IpFamily::V6 => "IPv6",
        }
    }

    /// `v4` / `v6`, used in journal keys.
    pub fn key(self) -> &'static str {
        match self {
            IpFamily::V4 => "v4",
            IpFamily::V6 => "v6",
        }
    }

    pub fn from_key(s: &str) -> Option<IpFamily> {
        match s {
            "v4" => Some(IpFamily::V4),
            "v6" => Some(IpFamily::V6),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- adapters

/// How an address was assigned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressOrigin {
    Manual,
    Dhcp,
    /// IPv6 router advertisement / stateless autoconfiguration.
    Router,
    /// Link-local and other well-known prefixes.
    WellKnown,
    Other,
}

/// One address on an adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpEntry {
    pub addr: IpAddr,
    pub prefix: u8,
    pub origin: AddressOrigin,
}

/// What kind of adapter, for the icon and the sort order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterKind {
    Ethernet,
    WiFi,
    Mobile,
    /// A host-only or VM adapter (visible in Network Connections).
    Virtual,
    Tunnel,
    Other,
}

impl AdapterKind {
    pub fn label(self) -> &'static str {
        match self {
            AdapterKind::Ethernet => "Ethernet",
            AdapterKind::WiFi => "Wi-Fi",
            AdapterKind::Mobile => "Mobile broadband",
            AdapterKind::Virtual => "Virtual",
            AdapterKind::Tunnel => "Tunnel",
            AdapterKind::Other => "Network adapter",
        }
    }

    /// Maps an `IfType` from `GetAdaptersAddresses`.
    pub fn from_if_type(if_type: u32) -> AdapterKind {
        match if_type {
            6 => AdapterKind::Ethernet,
            71 => AdapterKind::WiFi,
            243 | 244 => AdapterKind::Mobile,
            131 | 23 | 53 => AdapterKind::Tunnel,
            _ => AdapterKind::Other,
        }
    }
}

/// An adapter's state as the user sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterStatus {
    Connected,
    /// Enabled but no link.
    Disconnected,
    /// Disabled in Device Manager terms (problem code 22).
    Disabled,
}

impl AdapterStatus {
    pub fn label(self) -> &'static str {
        match self {
            AdapterStatus::Connected => "Connected",
            AdapterStatus::Disconnected => "Not connected",
            AdapterStatus::Disabled => "Disabled",
        }
    }
}

/// One network adapter that Windows shows in Network Connections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
    pub id: Guid,
    pub name: String,
    pub description: String,
    pub if_index: u32,
    pub kind: AdapterKind,
    pub status: AdapterStatus,
    /// Link speed in bits per second; `None` when unknown.
    pub speed_bps: Option<u64>,
    /// `AA-BB-CC-DD-EE-FF`; `None` for adapters without a hardware address.
    pub mac: Option<String>,
    pub addresses: Vec<IpEntry>,
    pub gateways: Vec<IpAddr>,
    /// The effective DNS servers (static or from DHCP), placeholders removed.
    pub dns_servers: Vec<IpAddr>,
    /// Whether IPv4 is configured by DHCP.
    pub dhcp4: bool,
    pub dhcp4_server: Option<Ipv4Addr>,
    pub dns_suffix: String,
    pub mtu: u32,
    /// On a DHCP adapter: default-route gateways that are certainly not the
    /// lease's (see [`ipv4_leftover_gateways`]). Empty otherwise.
    pub ipv4_leftover_gateways: Vec<Ipv4Addr>,
}

impl AdapterInfo {
    pub fn ipv4(&self) -> impl Iterator<Item = &IpEntry> {
        self.addresses.iter().filter(|a| a.addr.is_ipv4())
    }

    pub fn ipv6(&self) -> impl Iterator<Item = &IpEntry> {
        self.addresses.iter().filter(|a| a.addr.is_ipv6())
    }

    /// The first IPv4 address, if any.
    pub fn primary_ipv4(&self) -> Option<&IpEntry> {
        self.ipv4().next()
    }

    pub fn gateway_v4(&self) -> Option<Ipv4Addr> {
        self.gateways.iter().find_map(|g| match g {
            IpAddr::V4(v) => Some(*v),
            IpAddr::V6(_) => None,
        })
    }

    /// The IPv4 configuration as it is now, for undo.
    pub fn ipv4_config(&self) -> Ipv4Config {
        if self.dhcp4 {
            return Ipv4Config::Dhcp;
        }
        match self.ipv4().find(|a| a.origin == AddressOrigin::Manual) {
            Some(IpEntry {
                addr: IpAddr::V4(address),
                prefix,
                ..
            }) => Ipv4Config::Static {
                address: *address,
                prefix_len: *prefix,
                gateway: self.gateway_v4(),
            },
            _ => Ipv4Config::Dhcp,
        }
    }

    /// True if a connected adapter has no IPv4 configuration at all: DHCP
    /// off and no manual IPv4 address. A static change whose rollback also
    /// failed can leave this. [`AdapterInfo::ipv4_config`] reads it as DHCP
    /// (that is also what a request to the helper expects from it); the UI
    /// should say IPv4 is not configured and offer to apply DHCP or a
    /// static address, which the helper accepts as a repair.
    pub fn ipv4_unconfigured(&self) -> bool {
        self.status == AdapterStatus::Connected
            && !self.dhcp4
            && !self.ipv4().any(|a| a.origin == AddressOrigin::Manual)
    }

    /// True if a connected DHCP adapter also has a configured gateway route
    /// that is not its lease's: a static gateway left behind when the
    /// adapter went to DHCP and the lease came slowly. The helper reads this
    /// adapter as incomplete: an undo touching its IPv4 settings answers a
    /// conflict. [`Self::ipv4_config`] still reads DHCP. The UI should say a
    /// gateway from an earlier static setting is still in use and offer to
    /// apply DHCP again (or a static address); the helper accepts either as
    /// a repair, and applying DHCP removes only the leftover route.
    /// A DHCP adapter that also has a manual IPv4 address is not this
    /// state: the helper refuses it outright (change it in Windows
    /// Settings).
    pub fn ipv4_leftover_route(&self) -> bool {
        self.status == AdapterStatus::Connected
            && self.dhcp4
            && !self.ipv4().any(|a| a.origin == AddressOrigin::Manual)
            && !self.ipv4_leftover_gateways.is_empty()
    }

    /// Either state the helper treats as incomplete
    /// ([`Self::ipv4_unconfigured`], [`Self::ipv4_leftover_route`]).
    pub fn ipv4_needs_repair(&self) -> bool {
        self.ipv4_unconfigured() || self.ipv4_leftover_route()
    }

    /// `1 Gbps`, `866.7 Mbps`, or `None`.
    pub fn speed_text(&self) -> Option<String> {
        self.speed_bps.map(format_speed)
    }
}

/// `1 Gbps`, `866.7 Mbps`, `54 Mbps`.
pub fn format_speed(bps: u64) -> String {
    const G: u64 = 1_000_000_000;
    const M: u64 = 1_000_000;
    if bps >= G {
        let g = bps as f64 / G as f64;
        if (g - g.round()).abs() < 0.05 {
            format!("{} Gbps", g.round() as u64)
        } else {
            format!("{g:.1} Gbps")
        }
    } else if bps >= M {
        let m = bps as f64 / M as f64;
        if (m - m.round()).abs() < 0.05 {
            format!("{} Mbps", m.round() as u64)
        } else {
            format!("{m:.1} Mbps")
        }
    } else {
        format!("{} kbps", bps / 1000)
    }
}

/// `AA-BB-CC-DD-EE-FF`.
pub fn format_mac(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.iter().all(|b| *b == 0) {
        return None;
    }
    Some(
        bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join("-"),
    )
}

/// True for the site-local `fec0::/10` addresses the stack reports as DNS
/// placeholders on adapters that have no DNS server.
pub fn is_dns_placeholder(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfec0,
        IpAddr::V4(_) => false,
    }
}

/// An adapter's IPv4 setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ipv4Config {
    Dhcp,
    Static {
        address: Ipv4Addr,
        prefix_len: u8,
        gateway: Option<Ipv4Addr>,
    },
}

impl Ipv4Config {
    /// Checks what a self-lockout would need: a real unicast address, a
    /// sane prefix, and a gateway that is inside the subnet.
    pub fn validate(&self) -> Result<(), NetError> {
        let Ipv4Config::Static {
            address,
            prefix_len,
            gateway,
        } = *self
        else {
            return Ok(());
        };
        if !(1..=30).contains(&prefix_len) {
            return Err(NetError::Invalid(
                "The prefix length must be between 1 and 30 (for example 24 for 255.255.255.0)."
                    .into(),
            ));
        }
        if address.is_unspecified()
            || address.is_loopback()
            || address.is_multicast()
            || address.is_broadcast()
            || address.is_link_local()
        {
            return Err(NetError::Invalid(format!(
                "{address} cannot be used as an address for this computer."
            )));
        }
        let mask = u32::MAX << (32 - prefix_len);
        let net = u32::from(address) & mask;
        let host = u32::from(address) & !mask;
        if host == 0 || host == !mask {
            return Err(NetError::Invalid(format!(
                "{address}/{prefix_len} is the network or broadcast address of its subnet."
            )));
        }
        if let Some(gw) = gateway {
            if u32::from(gw) & mask != net {
                return Err(NetError::Invalid(format!(
                    "The gateway {gw} is not inside the subnet of {address}/{prefix_len}."
                )));
            }
            if gw == address {
                return Err(NetError::Invalid(
                    "The gateway cannot be this computer's own address.".into(),
                ));
            }
            if gw.is_unspecified() || gw.is_multicast() || gw.is_broadcast() {
                return Err(NetError::Invalid(format!("{gw} cannot be a gateway.")));
            }
        }
        Ok(())
    }

    /// Journal text: `dhcp` or `static;1.2.3.4/24;gw=1.2.3.1` (`gw=` empty
    /// when there is no gateway).
    pub fn encode(&self) -> String {
        match self {
            Ipv4Config::Dhcp => "dhcp".into(),
            Ipv4Config::Static {
                address,
                prefix_len,
                gateway,
            } => format!(
                "static;{address}/{prefix_len};gw={}",
                gateway.map(|g| g.to_string()).unwrap_or_default()
            ),
        }
    }

    pub fn decode(s: &str) -> Option<Ipv4Config> {
        if s == "dhcp" {
            return Some(Ipv4Config::Dhcp);
        }
        let mut parts = s.split(';');
        if parts.next()? != "static" {
            return None;
        }
        let (addr, prefix) = parts.next()?.split_once('/')?;
        let gw = parts.next()?.strip_prefix("gw=")?;
        Some(Ipv4Config::Static {
            address: addr.parse().ok()?,
            prefix_len: prefix.parse().ok()?,
            gateway: if gw.is_empty() {
                None
            } else {
                Some(gw.parse().ok()?)
            },
        })
    }
}

// ---------------------------------------------------------------- adapter inventory (pure mapping)

/// One row of `GetAdaptersAddresses`, before filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawAdapter {
    pub id: Guid,
    pub friendly_name: String,
    pub description: String,
    pub if_index: u32,
    pub if_type: u32,
    /// `IF_OPER_STATUS` as a number: 1 Up, 2 Down, 6 NotPresent, ...
    pub oper_status: i32,
    pub transmit_bps: u64,
    pub receive_bps: u64,
    pub mac: Vec<u8>,
    pub addresses: Vec<IpEntry>,
    pub gateways: Vec<IpAddr>,
    pub dns_servers: Vec<IpAddr>,
    pub dhcp4: bool,
    pub dhcp4_server: Option<IpAddr>,
    pub dns_suffix: String,
    pub mtu: u32,
    /// The interface's IPv4 default routes; `None` if they could not be read.
    pub default_routes4: Option<Vec<DefaultRoute4>>,
    /// The gateways the interface's `DhcpDefaultGateway` value names;
    /// `None` if the value is absent.
    pub lease_gateways: Option<Vec<Ipv4Addr>>,
    /// The interface's `DhcpIPAddress`: the lease the value above belongs to.
    pub lease_value_address: Option<Ipv4Addr>,
}

/// One IPv4 default route (`GetIpForwardTable2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultRoute4 {
    pub gateway: Ipv4Addr,
    /// `Origin` is DHCP.
    pub dhcp_origin: bool,
    /// `Immortal`, or an infinite valid lifetime. On the owner's PC the
    /// lease's own route reads immortal with a manual origin too.
    pub immortal: bool,
}

/// The default-route gateways on a DHCP adapter that are certainly not its
/// lease's. The same rule as the helper's `static_leftovers` (op-helper
/// `backend/real/net.rs`; the two crates share no code, so keep them in
/// step): immortal, non-DHCP-origin routes whose gateway no lease source
/// names. Lease sources, once there is a lease (`leased`, the adapter's
/// DHCP address): every DHCP-origin route, and `lease_gateways` when
/// `lease_value_address` is that address. With a lease but no trusted
/// source, a source naming none of the routes, or no route table, nothing
/// is claimed. Before any lease, no route can be a lease's.
pub fn ipv4_leftover_gateways(
    routes: Option<&[DefaultRoute4]>,
    leased: Option<Ipv4Addr>,
    lease_gateways: Option<&[Ipv4Addr]>,
    lease_value_address: Option<Ipv4Addr>,
) -> Vec<Ipv4Addr> {
    let Some(routes) = routes else {
        return Vec::new();
    };
    let mut lease: Vec<Ipv4Addr> = routes
        .iter()
        .filter(|r| r.dhcp_origin)
        .map(|r| r.gateway)
        .collect();
    if leased.is_some() {
        let current = lease_value_address == leased;
        match lease_gateways {
            Some(named) if current => lease.extend(named),
            _ if lease.is_empty() => return Vec::new(),
            _ => {}
        }
        if !routes.iter().any(|r| lease.contains(&r.gateway)) {
            return Vec::new();
        }
    }
    routes
        .iter()
        .filter(|r| r.immortal && !r.dhcp_origin && !lease.contains(&r.gateway))
        .map(|r| r.gateway)
        .collect()
}

/// One device of the Net setup class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevNode {
    pub id: Guid,
    pub description: String,
    /// The name Network Connections shows.
    pub connection_name: Option<String>,
    /// The driver key's `Characteristics`.
    pub characteristics: u32,
    /// The device's problem code; `None` for a phantom (not present) device.
    pub problem: Option<u32>,
}

const NCF_VIRTUAL: u32 = 0x1;
const NCF_HIDDEN: u32 = 0x8;
const CM_PROB_DISABLED: u32 = 22;
const OPER_UP: i32 = 1;

/// Joins the IP rows with the device list the way Network Connections does:
/// hidden devices (filters, miniports, Wi-Fi Direct) and phantoms are
/// dropped, disabled devices are kept, and rows without a device are
/// dropped (loopback, pseudo interfaces).
///
/// With no device list at all (SetupAPI failed) it falls back to a
/// heuristic on the row alone.
pub fn merge_adapters(rows: Vec<RawAdapter>, devnodes: Option<&[DevNode]>) -> Vec<AdapterInfo> {
    let mut out = Vec::new();
    match devnodes {
        Some(nodes) => {
            for node in nodes {
                if node.characteristics & NCF_HIDDEN != 0 {
                    continue;
                }
                let Some(problem) = node.problem else {
                    continue; // phantom: not currently present
                };
                let disabled = problem == CM_PROB_DISABLED;
                let row = rows.iter().find(|r| r.id == node.id);
                match row {
                    Some(r) => out.push(adapter_from_row(r, Some(node), disabled)),
                    None if disabled => out.push(adapter_from_node(node)),
                    None => {}
                }
            }
        }
        None => {
            for r in &rows {
                let kind = AdapterKind::from_if_type(r.if_type);
                let physical = matches!(
                    kind,
                    AdapterKind::Ethernet | AdapterKind::WiFi | AdapterKind::Mobile
                );
                if physical && !r.mac.is_empty() {
                    out.push(adapter_from_row(r, None, false));
                }
            }
        }
    }
    out.sort_by(|a, b| {
        let rank = |x: &AdapterInfo| match x.status {
            AdapterStatus::Connected => 0,
            AdapterStatus::Disconnected => 1,
            AdapterStatus::Disabled => 2,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn looks_virtual(description: &str) -> bool {
    let d = description.to_lowercase();
    [
        "virtual",
        "hyper-v",
        "vmware",
        "virtualbox",
        "vethernet",
        "tap-",
    ]
    .iter()
    .any(|k| d.contains(k))
}

fn kind_for(if_type: u32, description: &str, characteristics: u32) -> AdapterKind {
    let by_type = AdapterKind::from_if_type(if_type);
    if matches!(by_type, AdapterKind::Ethernet | AdapterKind::Other)
        && (characteristics & NCF_VIRTUAL != 0 || looks_virtual(description))
    {
        AdapterKind::Virtual
    } else {
        by_type
    }
}

fn adapter_from_row(r: &RawAdapter, node: Option<&DevNode>, disabled: bool) -> AdapterInfo {
    let name = if !r.friendly_name.is_empty() {
        r.friendly_name.clone()
    } else {
        node.and_then(|n| n.connection_name.clone())
            .unwrap_or_else(|| r.description.clone())
    };
    let status = if disabled {
        AdapterStatus::Disabled
    } else if r.oper_status == OPER_UP {
        AdapterStatus::Connected
    } else {
        AdapterStatus::Disconnected
    };
    let known = |b: u64| (b != u64::MAX && b > 0).then_some(b);
    let speed_bps = if status == AdapterStatus::Connected {
        match (known(r.transmit_bps), known(r.receive_bps)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    } else {
        None
    };
    AdapterInfo {
        id: r.id.clone(),
        name,
        description: r.description.clone(),
        if_index: r.if_index,
        kind: kind_for(
            r.if_type,
            &r.description,
            node.map_or(0, |n| n.characteristics),
        ),
        status,
        speed_bps,
        mac: format_mac(&r.mac),
        addresses: if disabled {
            Vec::new()
        } else {
            r.addresses.clone()
        },
        gateways: if disabled {
            Vec::new()
        } else {
            r.gateways.clone()
        },
        dns_servers: r
            .dns_servers
            .iter()
            .filter(|d| !is_dns_placeholder(d))
            .copied()
            .collect(),
        dhcp4: r.dhcp4,
        dhcp4_server: match r.dhcp4_server {
            Some(IpAddr::V4(v)) if r.dhcp4 => Some(v),
            _ => None,
        },
        dns_suffix: r.dns_suffix.clone(),
        mtu: r.mtu,
        ipv4_leftover_gateways: if r.dhcp4 && !disabled {
            let leased = r.addresses.iter().find_map(|a| match a.addr {
                IpAddr::V4(v) if a.origin == AddressOrigin::Dhcp => Some(v),
                _ => None,
            });
            ipv4_leftover_gateways(
                r.default_routes4.as_deref(),
                leased,
                r.lease_gateways.as_deref(),
                r.lease_value_address,
            )
        } else {
            Vec::new()
        },
    }
}

fn adapter_from_node(n: &DevNode) -> AdapterInfo {
    AdapterInfo {
        id: n.id.clone(),
        name: n
            .connection_name
            .clone()
            .unwrap_or_else(|| n.description.clone()),
        description: n.description.clone(),
        if_index: 0,
        kind: kind_for(0, &n.description, n.characteristics),
        status: AdapterStatus::Disabled,
        speed_bps: None,
        mac: None,
        addresses: Vec::new(),
        gateways: Vec::new(),
        dns_servers: Vec::new(),
        dhcp4: true,
        dhcp4_server: None,
        dns_suffix: String::new(),
        mtu: 0,
        ipv4_leftover_gateways: Vec::new(),
    }
}

// ---------------------------------------------------------------- DNS

/// How a server's DNS-over-HTTPS template is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DohTemplate {
    /// Windows looks the template up in its list of well-known servers.
    Auto,
    /// An explicit `https://` template.
    Custom(String),
}

/// DNS over HTTPS for one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DohSetting {
    pub template: DohTemplate,
    /// Allow plain UDP/TCP when HTTPS fails.
    pub fallback_udp: bool,
}

/// A configured DNS server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DnsServer {
    pub addr: IpAddr,
    pub doh: Option<DohSetting>,
}

impl DnsServer {
    pub fn plain(addr: IpAddr) -> DnsServer {
        DnsServer { addr, doh: None }
    }

    /// Journal text: `1.1.1.1`, `1.1.1.1;doh=auto`, `1.1.1.1;doh=auto;udp`,
    /// `1.1.1.1;doh=https://x/dns-query`.
    pub fn encode(&self) -> String {
        match &self.doh {
            None => self.addr.to_string(),
            Some(d) => {
                let t = match &d.template {
                    DohTemplate::Auto => "auto".to_string(),
                    DohTemplate::Custom(u) => u.clone(),
                };
                let udp = if d.fallback_udp { ";udp" } else { "" };
                format!("{};doh={t}{udp}", self.addr)
            }
        }
    }

    pub fn decode(s: &str) -> Option<DnsServer> {
        let mut parts = s.split(';');
        let addr: IpAddr = parts.next()?.parse().ok()?;
        let Some(doh) = parts.next() else {
            return Some(DnsServer::plain(addr));
        };
        let t = doh.strip_prefix("doh=")?;
        let template = if t == "auto" {
            DohTemplate::Auto
        } else {
            DohTemplate::Custom(t.to_string())
        };
        let fallback_udp = match parts.next() {
            None => false,
            Some("udp") => true,
            Some(_) => return None,
        };
        Some(DnsServer {
            addr,
            doh: Some(DohSetting {
                template,
                fallback_udp,
            }),
        })
    }
}

/// The DoH templates Windows ships for its well-known servers.
const WELL_KNOWN_TEMPLATES: &[(&str, &str)] = &[
    ("cloudflare", "https://cloudflare-dns.com/dns-query"),
    ("google", "https://dns.google/dns-query"),
    ("quad9", "https://dns.quad9.net/dns-query"),
];

/// A server in its canonical form, so a value read back from Windows
/// compares equal to the one that was written: an explicit template that is
/// the well-known one for that server is the same as [`DohTemplate::Auto`].
pub fn normalize_server(s: &DnsServer) -> DnsServer {
    let mut out = s.clone();
    if let Some(DohSetting {
        template: t @ DohTemplate::Custom(_),
        ..
    }) = &mut out.doh
        && let DohTemplate::Custom(url) = &*t
    {
        let known = DNS_PRESETS.iter().any(|p| {
            p.v4.iter()
                .chain(p.v6.iter())
                .any(|a| a.parse::<IpAddr>().ok() == Some(s.addr))
                && WELL_KNOWN_TEMPLATES
                    .iter()
                    .any(|(id, tpl)| *id == p.id && tpl.eq_ignore_ascii_case(url))
        });
        if known {
            *t = DohTemplate::Auto;
        }
    }
    out
}

pub fn normalize_servers(list: &[DnsServer]) -> Vec<DnsServer> {
    list.iter().map(normalize_server).collect()
}

/// Encodes a server list for the journal (empty list = automatic).
pub fn encode_servers(servers: &[DnsServer]) -> Vec<String> {
    servers.iter().map(DnsServer::encode).collect()
}

pub fn decode_servers(lines: &[String]) -> Option<Vec<DnsServer>> {
    lines.iter().map(|l| DnsServer::decode(l)).collect()
}

/// The configured DNS of one adapter. An empty list means "automatic".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DnsState {
    pub v4: Vec<DnsServer>,
    pub v6: Vec<DnsServer>,
}

impl DnsState {
    pub fn family(&self, f: IpFamily) -> &[DnsServer] {
        match f {
            IpFamily::V4 => &self.v4,
            IpFamily::V6 => &self.v6,
        }
    }

    pub fn is_automatic(&self) -> bool {
        self.v4.is_empty() && self.v6.is_empty()
    }
}

/// The most servers per family Windows' own UI accepts.
pub const MAX_DNS_SERVERS: usize = 4;

/// Validates a server list for one family.
pub fn validate_dns_servers(family: IpFamily, servers: &[DnsServer]) -> Result<(), NetError> {
    if servers.len() > MAX_DNS_SERVERS {
        return Err(NetError::Invalid(format!(
            "At most {MAX_DNS_SERVERS} DNS servers per address family."
        )));
    }
    for (i, s) in servers.iter().enumerate() {
        if IpFamily::of(&s.addr) != family {
            return Err(NetError::Invalid(format!(
                "{} is not an {} address.",
                s.addr,
                family.label()
            )));
        }
        let bad = match s.addr {
            IpAddr::V4(a) => a.is_unspecified() || a.is_multicast() || a.is_broadcast(),
            IpAddr::V6(a) => a.is_unspecified() || a.is_multicast(),
        };
        if bad {
            return Err(NetError::Invalid(format!(
                "{} cannot be a DNS server.",
                s.addr
            )));
        }
        if servers[..i].iter().any(|o| o.addr == s.addr) {
            return Err(NetError::Invalid(format!("{} is listed twice.", s.addr)));
        }
        if let Some(DohSetting {
            template: DohTemplate::Custom(t),
            ..
        }) = &s.doh
        {
            let ok = t.starts_with("https://")
                && t.len() <= 255
                && !t.contains(|c: char| c.is_whitespace() || c == ';' || c.is_control());
            if !ok {
                return Err(NetError::Invalid(
                    "A DNS-over-HTTPS template must be an https:// address.".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Splits user input such as `1.1.1.1, 8.8.8.8` or `2606:4700:4700::1111`.
pub fn parse_dns_input(text: &str) -> Result<Vec<IpAddr>, NetError> {
    let mut out = Vec::new();
    for tok in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        let addr: IpAddr = tok
            .parse()
            .map_err(|_| NetError::Invalid(format!("\"{tok}\" is not an IP address.")))?;
        out.push(addr);
    }
    Ok(out)
}

/// Splits `NameServer` as `GetInterfaceDnsSettings` returns it (space or
/// comma separated), skipping what does not parse.
pub fn parse_name_server_string(s: &str) -> Vec<IpAddr> {
    s.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect()
}

/// How strictly to use DNS over HTTPS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DohMode {
    Off,
    /// Encrypted only: no fallback to plain DNS.
    Encrypted,
    /// Encrypted when possible, plain DNS allowed.
    EncryptedPreferred,
}

impl DohMode {
    pub const ALL: [DohMode; 3] = [
        DohMode::Off,
        DohMode::Encrypted,
        DohMode::EncryptedPreferred,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DohMode::Off => "Off",
            DohMode::Encrypted => "Encrypted only",
            DohMode::EncryptedPreferred => "Encrypted, plain allowed",
        }
    }

    /// The setting each server gets in this mode.
    pub fn setting(self) -> Option<DohSetting> {
        match self {
            DohMode::Off => None,
            DohMode::Encrypted => Some(DohSetting {
                template: DohTemplate::Auto,
                fallback_udp: false,
            }),
            DohMode::EncryptedPreferred => Some(DohSetting {
                template: DohTemplate::Auto,
                fallback_udp: true,
            }),
        }
    }

    /// The mode a server list is in; `None` when servers disagree.
    pub fn of(servers: &[DnsServer]) -> Option<DohMode> {
        let mut modes = servers.iter().map(|s| match &s.doh {
            None => DohMode::Off,
            Some(d) if d.fallback_udp => DohMode::EncryptedPreferred,
            Some(_) => DohMode::Encrypted,
        });
        let first = modes.next().unwrap_or(DohMode::Off);
        modes.all(|m| m == first).then_some(first)
    }
}

/// A named set of public resolvers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DnsPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub v4: &'static [&'static str],
    pub v6: &'static [&'static str],
}

impl DnsPreset {
    /// The servers for one family, with DNS over HTTPS as `mode` says.
    pub fn servers(&self, family: IpFamily, mode: DohMode) -> Vec<DnsServer> {
        let list = match family {
            IpFamily::V4 => self.v4,
            IpFamily::V6 => self.v6,
        };
        list.iter()
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .map(|addr| DnsServer {
                addr,
                doh: mode.setting(),
            })
            .collect()
    }
}

/// The resolvers Windows itself ships DoH templates for
/// (`DohWellKnownServers`). Only these work with `DohTemplate::Auto`.
pub const DNS_PRESETS: &[DnsPreset] = &[
    DnsPreset {
        id: "cloudflare",
        name: "Cloudflare",
        description: "1.1.1.1, fast and privacy-focused",
        v4: &["1.1.1.1", "1.0.0.1"],
        v6: &["2606:4700:4700::1111", "2606:4700:4700::1001"],
    },
    DnsPreset {
        id: "google",
        name: "Google",
        description: "8.8.8.8, widely used",
        v4: &["8.8.8.8", "8.8.4.4"],
        v6: &["2001:4860:4860::8888", "2001:4860:4860::8844"],
    },
    DnsPreset {
        id: "quad9",
        name: "Quad9",
        description: "9.9.9.9, blocks known malicious domains",
        v4: &["9.9.9.9", "149.112.112.112"],
        v6: &["2620:fe::fe", "2620:fe::9"],
    },
];

/// Whether Windows has a built-in DoH template for this server.
pub fn is_well_known_doh(addr: &IpAddr) -> bool {
    DNS_PRESETS.iter().any(|p| {
        p.v4.iter()
            .chain(p.v6.iter())
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .any(|a| a == *addr)
    })
}

/// The preset whose addresses equal the configured ones in both families,
/// and the DoH mode in use. IPv6 may be left out (empty) in the config.
pub fn identify_preset(state: &DnsState) -> Option<(&'static DnsPreset, DohMode)> {
    if state.v4.is_empty() {
        return None;
    }
    let addrs = |l: &[DnsServer]| l.iter().map(|s| s.addr.to_string()).collect::<Vec<_>>();
    let a4 = addrs(&state.v4);
    let a6 = addrs(&state.v6);
    let same = |have: &[String], want: &[&str]| {
        have.len() == want.len() && have.iter().zip(want).all(|(h, w)| h == w)
    };
    for p in DNS_PRESETS {
        if same(&a4, p.v4) && (a6.is_empty() || same(&a6, p.v6)) {
            let all: Vec<DnsServer> = state.v4.iter().chain(&state.v6).cloned().collect();
            if let Some(mode) = DohMode::of(&all) {
                return Some((p, mode));
            }
        }
    }
    None
}

// ---------------------------------------------------------------- network profile

/// Windows' network location type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetCategory {
    Public,
    Private,
    /// Domain authenticated: shown, never settable.
    Domain,
}

impl NetCategory {
    pub fn label(self) -> &'static str {
        match self {
            NetCategory::Public => "Public",
            NetCategory::Private => "Private",
            NetCategory::Domain => "Domain",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            NetCategory::Public => "public",
            NetCategory::Private => "private",
            NetCategory::Domain => "domain",
        }
    }

    pub fn from_key(s: &str) -> Option<NetCategory> {
        match s {
            "public" => Some(NetCategory::Public),
            "private" => Some(NetCategory::Private),
            "domain" => Some(NetCategory::Domain),
            _ => None,
        }
    }

    /// From `NLM_NETWORK_CATEGORY`.
    pub fn from_nlm(v: i32) -> Option<NetCategory> {
        match v {
            0 => Some(NetCategory::Public),
            1 => Some(NetCategory::Private),
            2 => Some(NetCategory::Domain),
            _ => None,
        }
    }
}

/// A remembered network (Wi-Fi name or wired identity) and its category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetProfile {
    pub id: Guid,
    pub name: String,
    pub category: NetCategory,
    pub connected: bool,
}

// ---------------------------------------------------------------- Wi-Fi

/// A saved Wi-Fi network, collapsed across the Wi-Fi interfaces that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiProfile {
    pub name: String,
    pub interfaces: Vec<Guid>,
    /// Belongs to the current user only (not all users).
    pub per_user: bool,
    /// Pushed by Group Policy: cannot be deleted here.
    pub group_policy: bool,
    /// `WlanGetProfile` granted delete access to this user.
    pub can_delete: bool,
    /// The profile stores a key (it is not an open network).
    pub secured: bool,
    /// The Wi-Fi interface is connected to this network right now.
    pub connected: bool,
}

/// What `delete` removed, kept so a caller can restore it later. The XML
/// holds the key only as machine-bound ciphertext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiBackup {
    pub name: String,
    pub xml_by_interface: Vec<(Guid, String)>,
}

/// Whether a saved Wi-Fi profile (its XML) uses a key or enterprise auth.
pub fn wifi_xml_is_secured(xml: &str) -> bool {
    if xml.contains("<keyMaterial>") {
        return true;
    }
    let lower = xml.to_ascii_lowercase();
    match lower
        .split("<authentication>")
        .nth(1)
        .and_then(|r| r.split("</authentication>").next())
    {
        Some(auth) => auth.trim() != "open",
        None => false,
    }
}

// ---------------------------------------------------------------- proxy

/// The current user's proxy configuration (Settings > Network > Proxy).
///
/// The manual server and bypass list are kept even while the manual proxy is
/// off, as Windows does, so switching it back on restores them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyState {
    /// "Automatically detect settings" (WPAD).
    pub auto_detect: bool,
    /// "Use setup script".
    pub use_pac: bool,
    pub pac_url: String,
    /// "Use a proxy server".
    pub use_manual: bool,
    /// `host:port` or `http=h:p;https=h:p`.
    pub server: String,
    /// `;`-separated, may contain `<local>`.
    pub bypass: String,
    /// Group Policy forces one machine-wide proxy: user changes are ignored.
    pub policy_locked: bool,
}

impl ProxyState {
    /// What the journal stores. The policy flag is not state we change.
    pub fn encode(&self) -> Vec<String> {
        vec![
            format!("autodetect={}", u8::from(self.auto_detect)),
            format!("pac={}", u8::from(self.use_pac)),
            format!("pacurl={}", self.pac_url),
            format!("manual={}", u8::from(self.use_manual)),
            format!("server={}", self.server),
            format!("bypass={}", self.bypass),
        ]
    }

    pub fn decode(lines: &[String]) -> Option<ProxyState> {
        let mut s = ProxyState::default();
        let mut seen = 0;
        for l in lines {
            let (k, v) = l.split_once('=')?;
            let flag = || Some(v == "1");
            match k {
                "autodetect" => s.auto_detect = flag()?,
                "pac" => s.use_pac = flag()?,
                "pacurl" => s.pac_url = v.to_string(),
                "manual" => s.use_manual = flag()?,
                "server" => s.server = v.to_string(),
                "bypass" => s.bypass = v.to_string(),
                _ => return None,
            }
            seen += 1;
        }
        (seen == 6).then_some(s)
    }

    /// Equal ignoring the read-only policy flag.
    pub fn same_settings(&self, other: &ProxyState) -> bool {
        self.encode() == other.encode()
    }

    /// Checks the fields that are in use.
    pub fn validate(&self) -> Result<(), NetError> {
        if self.use_manual {
            validate_proxy_server(&self.server)?;
        }
        if self.use_pac {
            let u = self.pac_url.trim();
            let ok =
                (u.starts_with("http://") || u.starts_with("https://") || u.starts_with("file://"))
                    && u.len() <= 2048
                    && !u.contains(|c: char| c.is_control() || c.is_whitespace());
            if !ok {
                return Err(NetError::Invalid(
                    "The setup script address must start with http:// or https://.".into(),
                ));
            }
        }
        if self.bypass.contains(|c: char| c.is_control()) || self.bypass.len() > 2048 {
            return Err(NetError::Invalid(
                "The bypass list contains invalid characters.".into(),
            ));
        }
        Ok(())
    }
}

/// A proxy server setting split for the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyAddress {
    /// `host:port` for all protocols.
    Simple { host: String, port: u16 },
    /// Per-protocol or otherwise unusual syntax, kept verbatim.
    Complex(String),
}

impl ProxyAddress {
    /// `http://proxy:8080` is accepted and the scheme dropped.
    pub fn parse(s: &str) -> ProxyAddress {
        let t = s.trim();
        if t.is_empty() {
            return ProxyAddress::Simple {
                host: String::new(),
                port: 8080,
            };
        }
        let bare = t
            .strip_prefix("http://")
            .or_else(|| t.strip_prefix("https://"))
            .unwrap_or(t);
        if !bare.contains('=')
            && !bare.contains(';')
            && !bare.contains('/')
            && let Some((h, p)) = bare.rsplit_once(':')
            && let Ok(port) = p.parse::<u16>()
            && !h.is_empty()
            && !h.contains(':')
        {
            return ProxyAddress::Simple {
                host: h.to_string(),
                port,
            };
        }
        ProxyAddress::Complex(t.to_string())
    }

    pub fn to_server_string(&self) -> String {
        match self {
            ProxyAddress::Simple { host, port } => format!("{host}:{port}"),
            ProxyAddress::Complex(s) => s.clone(),
        }
    }
}

/// Validates `ProxyServer` text.
pub fn validate_proxy_server(s: &str) -> Result<(), NetError> {
    let t = s.trim();
    if t.is_empty() {
        return Err(NetError::Invalid("Enter the proxy address.".into()));
    }
    if t.len() > 2048 || t.contains(|c: char| c.is_control()) {
        return Err(NetError::Invalid(
            "The proxy address contains invalid characters.".into(),
        ));
    }
    match ProxyAddress::parse(t) {
        ProxyAddress::Simple { host, port } => {
            let ok = !host.is_empty()
                && port != 0
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '[' | ']'));
            if ok {
                Ok(())
            } else {
                Err(NetError::Invalid(
                    "Enter the proxy as host:port, for example proxy.example.com:8080.".into(),
                ))
            }
        }
        ProxyAddress::Complex(c) => {
            // protocol=host:port pairs separated by ';'
            let ok = c.split(';').filter(|p| !p.is_empty()).all(|pair| {
                pair.split_once('=')
                    .is_some_and(|(proto, hp)| !proto.is_empty() && hp.contains(':'))
            });
            if ok {
                Ok(())
            } else {
                Err(NetError::Invalid(
                    "Enter the proxy as host:port, or as http=host:port;https=host:port.".into(),
                ))
            }
        }
    }
}

/// Splits a bypass list into its entries and whether `<local>` is present.
pub fn split_bypass(s: &str) -> (Vec<String>, bool) {
    let mut local = false;
    let mut entries = Vec::new();
    for e in s.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        if e.eq_ignore_ascii_case("<local>") {
            local = true;
        } else {
            entries.push(e.to_string());
        }
    }
    (entries, local)
}

/// The inverse of [`split_bypass`].
pub fn join_bypass(entries: &[String], local: bool) -> String {
    let mut all: Vec<&str> = entries.iter().map(String::as_str).collect();
    if local {
        all.push("<local>");
    }
    all.join(";")
}

/// Decodes the flag byte of the `DefaultConnectionSettings` blob. Returns
/// `(use_pac, auto_detect)`; `None` when the blob is too short to say.
pub fn decode_connection_flags(blob: &[u8]) -> Option<(bool, bool)> {
    let f = *blob.get(8)?;
    Some((f & 0x04 != 0, f & 0x08 != 0))
}

// ---------------------------------------------------------------- helper requests

/// A machine-wide write the elevated helper will perform. The UI process
/// builds one of these and hands it to [`super::NetworkMachineWrite::send`];
/// until the helper exists the system implementation answers
/// [`NetError::NeedsHelper`] carrying the request, so nothing is lost and
/// no Win32 write runs in this process.
///
/// This is a local shim: the real `op-proto` variants will mirror it (see
/// `docs/design/elevated-helper.md` section 3.7, which this extends with DNS
/// over HTTPS, the hosts file and the DNS cache).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperRequest {
    SetDnsServers {
        adapter: Guid,
        family: IpFamily,
        servers: Vec<DnsServer>,
        expected_current: Vec<DnsServer>,
    },
    SetIpv4Config {
        adapter: Guid,
        config: Ipv4Config,
        expected_current: Ipv4Config,
    },
    SetAdapterEnabled {
        adapter: Guid,
        enabled: bool,
        expected_current: bool,
    },
    SetNetworkCategory {
        network: Guid,
        category: NetCategory,
        expected_current: NetCategory,
    },
    /// The helper regenerates the file from `text`, keeping CRLF and the ACL.
    WriteHostsFile {
        text: String,
        expected_current: String,
    },
    FlushDnsCache,
}

impl HelperRequest {
    /// A short name for messages and logs.
    pub fn name(&self) -> &'static str {
        match self {
            HelperRequest::SetDnsServers { .. } => "SetDnsServers",
            HelperRequest::SetIpv4Config { .. } => "SetIpv4Config",
            HelperRequest::SetAdapterEnabled { .. } => "SetAdapterEnabled",
            HelperRequest::SetNetworkCategory { .. } => "SetNetworkCategory",
            HelperRequest::WriteHostsFile { .. } => "WriteHostsFile",
            HelperRequest::FlushDnsCache => "FlushDnsCache",
        }
    }
}

/// An IPv6 address is "global" if it is none of loopback, link-local, ULA.
pub fn is_global_v6(a: &Ipv6Addr) -> bool {
    let s = a.segments()[0];
    !(a.is_loopback() || a.is_unspecified() || (s & 0xffc0) == 0xfe80 || (s & 0xfe00) == 0xfc00)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(n: u8) -> Guid {
        Guid::parse(&format!("{{0000000{n}-0000-0000-0000-000000000000}}")).unwrap()
    }

    fn raw(n: u8, if_type: u32, oper: i32) -> RawAdapter {
        RawAdapter {
            id: guid(n),
            friendly_name: format!("Adapter {n}"),
            description: format!("Description {n}"),
            if_index: n as u32,
            if_type,
            oper_status: oper,
            transmit_bps: 1_000_000_000,
            receive_bps: 1_000_000_000,
            mac: vec![0xAA, 0xBB, 0xCC, 0, 0, n],
            addresses: vec![IpEntry {
                addr: "192.168.1.10".parse().unwrap(),
                prefix: 24,
                origin: AddressOrigin::Dhcp,
            }],
            gateways: vec!["192.168.1.1".parse().unwrap()],
            dns_servers: vec![
                "192.168.1.1".parse().unwrap(),
                "fec0:0:0:ffff::1".parse().unwrap(),
            ],
            dhcp4: true,
            dhcp4_server: Some("192.168.1.1".parse().unwrap()),
            dns_suffix: String::new(),
            mtu: 1500,
            default_routes4: None,
            lease_gateways: None,
            lease_value_address: None,
        }
    }

    fn node(n: u8, characteristics: u32, problem: Option<u32>) -> DevNode {
        DevNode {
            id: guid(n),
            description: format!("Description {n}"),
            connection_name: Some(format!("Conn {n}")),
            characteristics,
            problem,
        }
    }

    #[test]
    fn ipv4_unconfigured_is_dhcp_off_without_a_manual_address() {
        let mut r = raw(1, 6, OPER_UP);
        let info = |r: &RawAdapter| adapter_from_row(r, None, false);
        assert!(!info(&r).ipv4_unconfigured(), "DHCP");
        r.dhcp4 = false;
        r.addresses.clear();
        assert!(info(&r).ipv4_unconfigured());
        assert_eq!(info(&r).ipv4_config(), Ipv4Config::Dhcp);
        r.addresses.push(IpEntry {
            addr: "192.168.1.50".parse().unwrap(),
            prefix: 24,
            origin: AddressOrigin::Manual,
        });
        assert!(!info(&r).ipv4_unconfigured(), "static");
        r.addresses.clear();
        r.oper_status = 2; // down: addresses are not listed
        assert!(!info(&r).ipv4_unconfigured(), "disconnected");
    }

    fn route(g: &str, dhcp_origin: bool) -> DefaultRoute4 {
        DefaultRoute4 {
            gateway: g.parse().unwrap(),
            dhcp_origin,
            immortal: true,
        }
    }

    /// R2: the leftover-route state the helper repairs is visible here, by
    /// the same rule, and "cannot tell" is never a leftover.
    #[test]
    fn leftover_route_is_read_as_the_helper_reads_it() {
        let lease: Ipv4Addr = "192.168.1.10".parse().unwrap();
        let named =
            |g: &[&str]| -> Vec<Ipv4Addr> { g.iter().map(|g| g.parse().unwrap()).collect() };
        let ten: Ipv4Addr = "10.0.0.1".parse().unwrap();
        let both = [route("192.168.1.1", false), route("10.0.0.1", false)];
        let lease_only = [route("192.168.1.1", false)];
        let gw = named(&["192.168.1.1"]);
        // Current value naming the lease route: the other route is claimed.
        assert_eq!(
            ipv4_leftover_gateways(Some(&both), Some(lease), Some(&gw), Some(lease)),
            vec![ten]
        );
        // Only the lease's route: nothing.
        assert!(
            ipv4_leftover_gateways(Some(&lease_only), Some(lease), Some(&gw), Some(lease))
                .is_empty()
        );
        // Value absent, stale, naming no route there, or no route table:
        // nothing claimed.
        let other = "172.16.0.9".parse().ok();
        for (routes, g, v) in [
            (Some(&both[..]), None, Some(lease)),
            (Some(&both[..]), Some(&gw[..]), other),
            (Some(&both[..]), Some(&[][..]), Some(lease)),
            (None, Some(&gw[..]), Some(lease)),
        ] {
            assert!(ipv4_leftover_gateways(routes, Some(lease), g, v).is_empty());
        }
        // A DHCP-origin route counts as the lease's without the value.
        let origin = [route("192.168.1.1", true), route("10.0.0.1", false)];
        assert_eq!(
            ipv4_leftover_gateways(Some(&origin), Some(lease), None, None),
            vec![ten]
        );
        // Before any lease, a configured route cannot be the lease's.
        assert_eq!(
            ipv4_leftover_gateways(Some(&both[..1]), None, None, None),
            gw
        );
        // A route with a lifetime is never claimed.
        let mortal = [
            route("192.168.1.1", false),
            DefaultRoute4 {
                immortal: false,
                ..route("10.0.0.1", false)
            },
        ];
        assert!(
            ipv4_leftover_gateways(Some(&mortal), Some(lease), Some(&gw), Some(lease)).is_empty()
        );

        // Through the adapter read.
        let mut r = raw(1, 6, OPER_UP);
        let info = |r: &RawAdapter, disabled| adapter_from_row(r, None, disabled);
        r.default_routes4 = Some(both.to_vec());
        r.lease_gateways = Some(gw.clone());
        r.lease_value_address = Some(lease);
        let a = info(&r, false);
        assert!(a.ipv4_leftover_route() && a.ipv4_needs_repair());
        assert_eq!(a.ipv4_leftover_gateways, vec![ten]);
        assert_eq!(a.ipv4_config(), Ipv4Config::Dhcp, "still read as DHCP");
        assert!(!info(&r, true).ipv4_leftover_route(), "disabled");
        r.oper_status = 2;
        assert!(!info(&r, false).ipv4_leftover_route(), "disconnected");
        r.oper_status = OPER_UP;
        r.addresses.push(IpEntry {
            addr: "192.168.1.50".parse().unwrap(),
            prefix: 24,
            origin: AddressOrigin::Manual,
        });
        assert!(
            !info(&r, false).ipv4_leftover_route(),
            "DHCP with a manual address is refused, not repaired"
        );
        r.addresses.pop();
        r.default_routes4 = Some(lease_only.to_vec());
        assert!(!info(&r, false).ipv4_needs_repair(), "healthy DHCP");
        r.dhcp4 = false;
        r.default_routes4 = Some(both.to_vec());
        assert!(!info(&r, false).ipv4_leftover_route(), "static");
    }

    #[test]
    fn guid_parses_and_normalises() {
        let g = Guid::parse("{abcdef01-2345-6789-abcd-ef0123456789}").unwrap();
        assert_eq!(g.as_str(), "{ABCDEF01-2345-6789-ABCD-EF0123456789}");
        assert_eq!(Guid::parse("ABCDEF01-2345-6789-ABCD-EF0123456789"), Some(g));
        assert!(Guid::parse("{not-a-guid}").is_none());
        assert!(Guid::parse("{ABCDEF01-2345-6789-ABCD-EF012345678}").is_none());
        assert!(Guid::parse("{ABCDEF01-2345-6789-ABCD-EF012345678Z}").is_none());
    }

    #[test]
    fn hidden_phantom_and_rowless_nodes_are_dropped() {
        let rows = vec![raw(1, 6, 1), raw(2, 71, 2), raw(3, 6, 1), raw(4, 24, 1)];
        let nodes = vec![
            node(1, 0x4, Some(0)),  // physical, live
            node(2, 0x84, Some(0)), // USB wifi, live, down
            node(3, 0x9, Some(0)),  // hidden filter
            node(5, 0x4, None),     // phantom
            node(6, 0x4, Some(0)),  // live but no IP row: dropped
        ];
        let list = merge_adapters(rows, Some(&nodes));
        let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Adapter 1", "Adapter 2"]);
        assert_eq!(list[0].status, AdapterStatus::Connected);
        assert_eq!(list[1].status, AdapterStatus::Disconnected);
        assert_eq!(list[1].kind, AdapterKind::WiFi);
    }

    #[test]
    fn disabled_adapter_is_kept_even_without_an_ip_row() {
        let rows = vec![raw(1, 6, 6)];
        let nodes = vec![node(1, 0x4, Some(22)), node(2, 0x1, Some(22))];
        let list = merge_adapters(rows, Some(&nodes));
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|a| a.status == AdapterStatus::Disabled));
        // Row-less disabled device takes its name from the connection name.
        assert!(list.iter().any(|a| a.name == "Conn 2"));
        // A disabled adapter shows no stale addresses.
        assert!(list.iter().all(|a| a.addresses.is_empty()));
        // ROOT-virtual characteristic marks a virtual adapter.
        assert!(list.iter().any(|a| a.kind == AdapterKind::Virtual));
    }

    #[test]
    fn dns_placeholders_and_unknown_speed_are_removed() {
        let mut r = raw(1, 6, 1);
        r.transmit_bps = u64::MAX;
        r.receive_bps = u64::MAX;
        let list = merge_adapters(vec![r], Some(&[node(1, 4, Some(0))]));
        assert_eq!(list[0].speed_bps, None);
        assert_eq!(list[0].dns_servers.len(), 1);
        assert!(!list[0].dns_servers.iter().any(is_dns_placeholder));
        assert_eq!(list[0].mac.as_deref(), Some("AA-BB-CC-00-00-01"));
    }

    #[test]
    fn speed_uses_the_smaller_known_direction() {
        let mut r = raw(1, 71, 1);
        r.transmit_bps = 866_700_000;
        r.receive_bps = 1_201_000_000;
        let a = &merge_adapters(vec![r], Some(&[node(1, 4, Some(0))]))[0];
        assert_eq!(a.speed_text().as_deref(), Some("866.7 Mbps"));
    }

    #[test]
    fn heuristic_without_a_device_list() {
        let mut tunnel = raw(2, 131, 1);
        tunnel.mac.clear();
        let list = merge_adapters(vec![raw(1, 6, 1), tunnel, raw(3, 24, 1)], None);
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn disconnected_adapter_has_no_speed_and_sorts_after_connected() {
        let mut down = raw(1, 6, 2);
        down.friendly_name = "A".into();
        let mut up = raw(2, 6, 1);
        up.friendly_name = "Z".into();
        let nodes = [node(1, 4, Some(0)), node(2, 4, Some(0))];
        let list = merge_adapters(vec![down, up], Some(&nodes));
        assert_eq!(list[0].name, "Z");
        assert_eq!(list[1].speed_bps, None);
    }

    #[test]
    fn speed_and_mac_text() {
        assert_eq!(format_speed(1_000_000_000), "1 Gbps");
        assert_eq!(format_speed(2_500_000_000), "2.5 Gbps");
        assert_eq!(format_speed(54_000_000), "54 Mbps");
        assert_eq!(format_speed(100_000), "100 kbps");
        assert_eq!(format_mac(&[]), None);
        assert_eq!(format_mac(&[0; 6]), None);
        assert_eq!(
            format_mac(&[1, 2, 0xab, 4, 5, 6]).as_deref(),
            Some("01-02-AB-04-05-06")
        );
    }

    #[test]
    fn ipv4_config_round_trips_and_validates() {
        let c = Ipv4Config::Static {
            address: "192.168.1.50".parse().unwrap(),
            prefix_len: 24,
            gateway: Some("192.168.1.1".parse().unwrap()),
        };
        assert_eq!(Ipv4Config::decode(&c.encode()), Some(c));
        assert_eq!(
            Ipv4Config::decode(&Ipv4Config::Dhcp.encode()),
            Some(Ipv4Config::Dhcp)
        );
        let no_gw = Ipv4Config::Static {
            address: "10.0.0.5".parse().unwrap(),
            prefix_len: 8,
            gateway: None,
        };
        assert_eq!(Ipv4Config::decode(&no_gw.encode()), Some(no_gw));
        assert!(c.validate().is_ok());
        assert!(Ipv4Config::decode("static;nope").is_none());
    }

    #[test]
    fn ipv4_validation_blocks_lockout_configs() {
        let mk = |a: &str, p: u8, g: Option<&str>| Ipv4Config::Static {
            address: a.parse().unwrap(),
            prefix_len: p,
            gateway: g.map(|g| g.parse().unwrap()),
        };
        assert!(
            mk("192.168.1.50", 24, Some("192.168.2.1"))
                .validate()
                .is_err()
        );
        assert!(mk("192.168.1.0", 24, None).validate().is_err());
        assert!(mk("192.168.1.255", 24, None).validate().is_err());
        assert!(mk("192.168.1.50", 0, None).validate().is_err());
        assert!(mk("192.168.1.50", 31, None).validate().is_err());
        assert!(mk("127.0.0.1", 8, None).validate().is_err());
        assert!(mk("169.254.1.1", 16, None).validate().is_err());
        assert!(mk("224.0.0.1", 24, None).validate().is_err());
        assert!(
            mk("192.168.1.50", 24, Some("192.168.1.50"))
                .validate()
                .is_err()
        );
        assert!(
            mk("192.168.1.50", 24, Some("192.168.1.1"))
                .validate()
                .is_ok()
        );
        assert!(Ipv4Config::Dhcp.validate().is_ok());
    }

    #[test]
    fn current_ipv4_config_from_adapter() {
        let mut a = merge_adapters(vec![raw(1, 6, 1)], Some(&[node(1, 4, Some(0))])).remove(0);
        assert_eq!(a.ipv4_config(), Ipv4Config::Dhcp);
        a.dhcp4 = false;
        a.addresses[0].origin = AddressOrigin::Manual;
        assert_eq!(
            a.ipv4_config(),
            Ipv4Config::Static {
                address: "192.168.1.10".parse().unwrap(),
                prefix_len: 24,
                gateway: Some("192.168.1.1".parse().unwrap())
            }
        );
    }

    #[test]
    fn dns_server_encoding_round_trips() {
        for s in [
            "1.1.1.1",
            "1.1.1.1;doh=auto",
            "1.1.1.1;doh=auto;udp",
            "2606:4700:4700::1111;doh=https://example.com/dns-query;udp",
        ] {
            let d = DnsServer::decode(s).unwrap();
            assert_eq!(d.encode(), s);
        }
        assert!(DnsServer::decode("nope").is_none());
        assert!(DnsServer::decode("1.1.1.1;x").is_none());
        assert!(DnsServer::decode("1.1.1.1;doh=auto;tcp").is_none());
    }

    #[test]
    fn dns_validation() {
        let s = |a: &str| DnsServer::plain(a.parse().unwrap());
        assert!(validate_dns_servers(IpFamily::V4, &[s("1.1.1.1"), s("8.8.8.8")]).is_ok());
        assert!(validate_dns_servers(IpFamily::V4, &[]).is_ok());
        assert!(validate_dns_servers(IpFamily::V4, &[s("::1")]).is_err());
        assert!(validate_dns_servers(IpFamily::V6, &[s("1.1.1.1")]).is_err());
        assert!(validate_dns_servers(IpFamily::V4, &[s("0.0.0.0")]).is_err());
        assert!(validate_dns_servers(IpFamily::V4, &[s("224.0.0.1")]).is_err());
        assert!(validate_dns_servers(IpFamily::V4, &[s("1.1.1.1"), s("1.1.1.1")]).is_err());
        assert!(validate_dns_servers(IpFamily::V4, &[s("127.0.0.1")]).is_ok());
        let many: Vec<_> = (1..=5).map(|i| s(&format!("9.9.9.{i}"))).collect();
        assert!(validate_dns_servers(IpFamily::V4, &many).is_err());
        let bad_doh = DnsServer {
            addr: "1.1.1.1".parse().unwrap(),
            doh: Some(DohSetting {
                template: DohTemplate::Custom("http://insecure/dns".into()),
                fallback_udp: false,
            }),
        };
        assert!(validate_dns_servers(IpFamily::V4, &[bad_doh]).is_err());
    }

    #[test]
    fn dns_input_parsing() {
        let l = parse_dns_input("1.1.1.1, 8.8.8.8;  9.9.9.9").unwrap();
        assert_eq!(l.len(), 3);
        assert!(parse_dns_input("").unwrap().is_empty());
        assert!(parse_dns_input("1.1.1.1 banana").is_err());
        assert_eq!(parse_name_server_string("1.1.1.1 8.8.8.8,x").len(), 2);
    }

    #[test]
    fn presets_build_servers_and_are_identified() {
        let cf = &DNS_PRESETS[0];
        let state = DnsState {
            v4: cf.servers(IpFamily::V4, DohMode::Encrypted),
            v6: cf.servers(IpFamily::V6, DohMode::Encrypted),
        };
        let (p, mode) = identify_preset(&state).unwrap();
        assert_eq!(p.id, "cloudflare");
        assert_eq!(mode, DohMode::Encrypted);
        // IPv6 may be absent.
        let v4_only = DnsState {
            v4: cf.servers(IpFamily::V4, DohMode::Off),
            v6: vec![],
        };
        assert_eq!(identify_preset(&v4_only).unwrap().1, DohMode::Off);
        // Mixed DoH settings are not a preset mode.
        let mut mixed = v4_only.clone();
        mixed.v4[0].doh = DohMode::Encrypted.setting();
        assert!(identify_preset(&mixed).is_none());
        assert!(identify_preset(&DnsState::default()).is_none());
        assert!(is_well_known_doh(&"9.9.9.9".parse().unwrap()));
        assert!(!is_well_known_doh(&"192.168.1.1".parse().unwrap()));
        // Every preset address parses.
        for p in DNS_PRESETS {
            assert_eq!(p.servers(IpFamily::V4, DohMode::Off).len(), p.v4.len());
            assert_eq!(p.servers(IpFamily::V6, DohMode::Off).len(), p.v6.len());
        }
    }

    #[test]
    fn well_known_templates_normalise_to_auto() {
        let explicit = DnsServer {
            addr: "1.1.1.1".parse().unwrap(),
            doh: Some(DohSetting {
                template: DohTemplate::Custom("https://cloudflare-dns.com/dns-query".into()),
                fallback_udp: false,
            }),
        };
        let auto = DnsServer {
            addr: "1.1.1.1".parse().unwrap(),
            doh: DohMode::Encrypted.setting(),
        };
        assert_eq!(normalize_server(&explicit), auto);
        // A custom template for a server Windows does not know stays custom.
        let mut other = explicit.clone();
        other.addr = "10.1.1.1".parse().unwrap();
        assert_eq!(normalize_server(&other), other);
        // The wrong provider's template is not "auto".
        let mut wrong = explicit.clone();
        wrong.addr = "8.8.8.8".parse().unwrap();
        assert_eq!(normalize_server(&wrong), wrong);
    }

    #[test]
    fn doh_modes() {
        assert_eq!(DohMode::of(&[]), Some(DohMode::Off));
        let on = DohMode::EncryptedPreferred.setting().unwrap();
        assert!(on.fallback_udp);
        assert!(!DohMode::Encrypted.setting().unwrap().fallback_udp);
    }

    #[test]
    fn proxy_state_round_trips_through_text() {
        let s = ProxyState {
            auto_detect: true,
            use_pac: false,
            pac_url: "http://pac.example/proxy.pac".into(),
            use_manual: true,
            server: "proxy.example.com:8080".into(),
            bypass: "localhost;*.corp.example;<local>".into(),
            policy_locked: true,
        };
        let back = ProxyState::decode(&s.encode()).unwrap();
        assert!(s.same_settings(&back));
        assert!(!back.policy_locked);
        assert!(ProxyState::decode(&["autodetect=1".into()]).is_none());
        assert!(ProxyState::decode(&["wat=1".into()]).is_none());
    }

    #[test]
    fn proxy_address_parsing() {
        assert_eq!(
            ProxyAddress::parse("proxy.example.com:8080"),
            ProxyAddress::Simple {
                host: "proxy.example.com".into(),
                port: 8080
            }
        );
        assert_eq!(
            ProxyAddress::parse("http://proxy:3128"),
            ProxyAddress::Simple {
                host: "proxy".into(),
                port: 3128
            }
        );
        assert!(matches!(
            ProxyAddress::parse("http=a:1;https=b:2"),
            ProxyAddress::Complex(_)
        ));
        assert_eq!(
            ProxyAddress::Simple {
                host: "h".into(),
                port: 1
            }
            .to_server_string(),
            "h:1"
        );
    }

    #[test]
    fn proxy_validation() {
        let mut s = ProxyState {
            use_manual: true,
            server: "proxy:8080".into(),
            ..ProxyState::default()
        };
        assert!(s.validate().is_ok());
        s.server = "proxy".into();
        assert!(s.validate().is_err());
        s.server = "".into();
        assert!(s.validate().is_err());
        s.server = "http=a:1;https=b:2".into();
        assert!(s.validate().is_ok());
        s.server = "http=a;https=b:2".into();
        assert!(s.validate().is_err());
        s.use_manual = false; // unused fields are not checked
        s.server = "garbage".into();
        assert!(s.validate().is_ok());
        s.use_pac = true;
        s.pac_url = "ftp://x".into();
        assert!(s.validate().is_err());
        s.pac_url = "https://pac.example/p.pac".into();
        assert!(s.validate().is_ok());
    }

    #[test]
    fn bypass_split_and_join() {
        let (e, local) = split_bypass("localhost; *.corp ;<LOCAL>");
        assert_eq!(e, ["localhost", "*.corp"]);
        assert!(local);
        assert_eq!(join_bypass(&e, true), "localhost;*.corp;<local>");
        assert_eq!(join_bypass(&[], false), "");
    }

    #[test]
    fn connection_blob_flags() {
        let mut blob = vec![0u8; 12];
        blob[8] = 0x09;
        assert_eq!(decode_connection_flags(&blob), Some((false, true)));
        blob[8] = 0x05;
        assert_eq!(decode_connection_flags(&blob), Some((true, false)));
        assert_eq!(decode_connection_flags(&[0; 4]), None);
    }

    #[test]
    fn wifi_xml_security_detection() {
        assert!(wifi_xml_is_secured(
            "<authEncryption><authentication>WPA2PSK</authentication></authEncryption><keyMaterial>AB</keyMaterial>"
        ));
        assert!(wifi_xml_is_secured("<authentication>WPA2</authentication>"));
        assert!(!wifi_xml_is_secured(
            "<authEncryption><authentication>open</authentication><encryption>none</encryption></authEncryption>"
        ));
        assert!(!wifi_xml_is_secured("<WLANProfile/>"));
    }

    #[test]
    fn category_keys_and_nlm_values() {
        for c in [
            NetCategory::Public,
            NetCategory::Private,
            NetCategory::Domain,
        ] {
            assert_eq!(NetCategory::from_key(c.key()), Some(c));
        }
        assert_eq!(NetCategory::from_nlm(1), Some(NetCategory::Private));
        assert_eq!(NetCategory::from_nlm(9), None);
    }
}
