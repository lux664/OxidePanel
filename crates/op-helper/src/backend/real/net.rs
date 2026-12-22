//! The real network backend: request semantics in [`RealNet`], over the
//! raw system calls of [`NetOs`] ([`super::net_win32::Win32Net`] on
//! Windows, a fake in the tests below).
//!
//! | Request | API | Captured for undo |
//! |---|---|---|
//! | DNS servers and DoH presets | `GetInterfaceDnsSettings` / `SetInterfaceDnsSettings` (`DNS_INTERFACE_SETTINGS3`, DoH server properties) | the server list with each server's preset |
//! | Flush DNS cache | WMI `MSFT_DNSClientCache.Clear` (what `Clear-DnsClientCache` runs) | nothing: not a change |
//! | IPv4 address | WMI `Win32_NetworkAdapterConfiguration` `EnableDHCP` / `EnableStatic` / `SetGateways`; a gateway is removed by deleting its `MSFT_NetRoute` | DHCP, or the one manual address, prefix and gateway |
//! | Adapter on/off | SetupAPI `DIF_PROPERTYCHANGE` (`DICS_ENABLE` / `DICS_DISABLE`) | on or off |
//! | Network category | `INetwork::SetCategory` | the category |
//! | Delete a Wi-Fi profile | `WlanDeleteProfile`; undo `WlanSetProfile` | the full profile XML (key encrypted by Windows), kept in the machine journal |
//!
//! Where the live state holds more than the protocol can describe (a custom
//! DoH template, several manual IPv4 addresses, a domain network, a per-user
//! Wi-Fi profile), the change is refused with
//! [`BackendError::Refused`] before anything is written, because its undo
//! would lose information.

use std::net::{IpAddr, Ipv4Addr};

use crate::backend::{BResult, BackendError, Ipv4State, NetBackend};
use op_proto::{
    AdapterGuid, DnsConfig, DnsServer, DohPreset, Guid, IpFamily, Ipv4Config, NetworkCategory,
    NetworkId, WlanProfileName,
};

pub use super::net_win32::Win32Net;

/// `ERROR_INVALID_DATA`.
const ERROR_INVALID_DATA: u32 = 13;
/// `ERROR_FILE_NOT_FOUND`: the target vanished between read and write.
const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `ERROR_SUCCESS_REBOOT_REQUIRED`: Windows finishes the change at the next
/// restart. Reported as an error so the handler journals what is live now.
pub const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;

// DNS_DOH_SERVER_SETTINGS flags.
pub const DOH_ENABLE_AUTO: u64 = 0x1;
pub const DOH_ENABLE: u64 = 0x2;
pub const DOH_FALLBACK_TO_UDP: u64 = 0x4;

/// The servers Windows ships a DoH template for, and that template. Kept
/// equal to op-win's `DNS_PRESETS` and `WELL_KNOWN_TEMPLATES`.
const WELL_KNOWN_DOH: &[(&str, &str)] = &[
    ("1.1.1.1", "https://cloudflare-dns.com/dns-query"),
    ("1.0.0.1", "https://cloudflare-dns.com/dns-query"),
    (
        "2606:4700:4700::1111",
        "https://cloudflare-dns.com/dns-query",
    ),
    (
        "2606:4700:4700::1001",
        "https://cloudflare-dns.com/dns-query",
    ),
    ("8.8.8.8", "https://dns.google/dns-query"),
    ("8.8.4.4", "https://dns.google/dns-query"),
    ("2001:4860:4860::8888", "https://dns.google/dns-query"),
    ("2001:4860:4860::8844", "https://dns.google/dns-query"),
    ("9.9.9.9", "https://dns.quad9.net/dns-query"),
    ("149.112.112.112", "https://dns.quad9.net/dns-query"),
    ("2620:fe::fe", "https://dns.quad9.net/dns-query"),
    ("2620:fe::9", "https://dns.quad9.net/dns-query"),
];

/// The well-known DoH template for `addr`, if Windows has one.
pub fn well_known_template(addr: &IpAddr) -> Option<&'static str> {
    WELL_KNOWN_DOH
        .iter()
        .find(|(a, _)| a.parse::<IpAddr>().ok().as_ref() == Some(addr))
        .map(|(_, t)| *t)
}

const CUSTOM_DOH: &str =
    "a custom DNS over HTTPS template is set on this adapter; change it in Windows Settings";
const NO_TEMPLATE: &str = "Windows has no DNS over HTTPS template for this server";
const UNLISTED_AUTO: &str = "a server on this adapter uses automatic DNS over HTTPS without a template the helper knows; change it in Windows Settings";
const IPV4_COMPLEX: &str = "this adapter has several manual IPv4 addresses or gateways; change it in Windows Settings so nothing is lost";
const DOMAIN_NETWORK: &str = "a domain network's category is set by the domain";
const MANAGED_PROFILE: &str = "this Wi-Fi profile belongs to one user or to Group Policy; the helper changes only all-user profiles";
const IPV4_NO_DNS: &str = "this adapter has no DNS servers of its own (only ones DHCP supplies), and a static address would leave it with none; set DNS servers for it first";
const IPV4_DISCONNECTED: &str =
    "this adapter is disconnected, so its IPv4 settings cannot be read reliably; connect it first";
const IPV4_DHCP_MANUAL: &str = "this adapter uses DHCP and also has a manual IPv4 address; change it in Windows Settings so nothing is lost";
const DEVICE_ABSENT: &str = "this network device is not present; connect it first";
/// `ERROR_RECOVERY_FAILURE` ([`op_proto::os_code::ROLLBACK_FAILED`]): an
/// IPv4 change failed and putting the previous configuration back failed
/// too. Journalled unknown.
pub const ERROR_ROLLBACK_FAILED: u32 = op_proto::os_code::ROLLBACK_FAILED;

// ---------------------------------------------------------------- OS layer

/// One DNS server as Windows reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDnsServer {
    pub addr: IpAddr,
    /// The server's DoH property, if it has one: flags and template.
    pub doh: Option<(u64, String)>,
}

/// What [`NetOs::dns_write`] sets, in one `SetInterfaceDnsSettings` call.
///
/// When DoH is not involved (no server on the adapter has it on now, and
/// none is asked for), the write is the plain `NameServer` list, as before
/// DoH existed. Otherwise it is the list plus one DoH property per listed
/// server (`DNS_SETTING_DOH`, the server's index, flags and no template):
/// `ENABLE_AUTO` (plus `FALLBACK_TO_UDP`) for a preset, flags 0 for off, so
/// turning DoH off is never an empty property list. The handler reads the
/// result back: a DoH entry Windows kept for an address from an earlier
/// configuration shows up there, and the record is then unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsWrite {
    pub servers: Vec<IpAddr>,
    /// `None`: plain list. `Some`: `(server index, flags)`, one per server.
    pub doh: Option<Vec<(u32, u64)>>,
}

/// IPv4 state as `GetAdaptersAddresses` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawIpv4 {
    /// `IP_ADAPTER_DHCP_ENABLED`.
    pub dhcp: bool,
    /// IPv4 addresses with a manual prefix or suffix origin, in order, with
    /// their on-link prefix length.
    pub manual: Vec<(Ipv4Addr, u8)>,
    /// IPv4 default gateways, in order.
    pub gateways: Vec<Ipv4Addr>,
    /// The interface is up (`IfOperStatusUp`). A disconnected adapter lists
    /// no addresses, whatever its configuration.
    pub connected: bool,
    /// The adapter has an IPv4 address from a DHCP lease (prefix origin
    /// DHCP).
    pub leased: bool,
    /// That address, if any.
    pub lease_address: Option<Ipv4Addr>,
    /// The gateways `DhcpDefaultGateway` names; `None` if the value is
    /// absent (wireless adapters may keep lease data elsewhere).
    pub lease_gateways: Option<Vec<Ipv4Addr>>,
    /// The address `DhcpIPAddress` (next to `DhcpDefaultGateway`) names:
    /// the lease those values belong to. Equal to `lease_address` only when
    /// they describe the current lease.
    pub lease_value_address: Option<Ipv4Addr>,
    /// The adapter's active IPv4 default routes; `None` if the route table
    /// could not be read.
    pub routes: Option<Vec<RawRoute>>,
}

/// One active IPv4 default route (`GetIpForwardTable2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawRoute {
    pub gateway: Ipv4Addr,
    /// `Origin` is `NlroDHCP`.
    pub dhcp_origin: bool,
    /// `Immortal`, or an infinite valid lifetime. A route with a lifetime
    /// is never a configured one; but the owner's PC showed its lease route
    /// as immortal too (origin manual, protocol NetMgmt), so this excludes
    /// little and only `DhcpDefaultGateway` tells a lease's route apart.
    pub immortal: bool,
}

/// A network device as the device manager reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    /// Present, with this problem code (0 if none).
    Present(u32),
    /// Known but not present (unplugged): no devnode status.
    NotPresent,
}

/// One WMI / route step of an IPv4 change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4Step {
    EnableDhcp,
    EnableStatic {
        address: Ipv4Addr,
        mask: Ipv4Addr,
    },
    /// Replaces the gateway list with this one gateway.
    SetGateway(Ipv4Addr),
    /// Deletes the default route through this gateway (active and
    /// persistent store).
    RemoveGateway(Ipv4Addr),
    /// After `EnableDHCP`: deletes this static gateway's persistent-store
    /// route, and its active route too if `active`. [`ipv4_plan`] leaves
    /// `active` false; [`RealNet`] sets it just before the step runs, once a
    /// lease has arrived and does not name the same gateway (a lease route
    /// through it must stay, and `DhcpDefaultGateway` is only current once
    /// the lease is there).
    ForgetGateway {
        gateway: Ipv4Addr,
        active: bool,
    },
}

/// How long [`RealNet`] waits for a DHCP lease before a `ForgetGateway`
/// step: at most 10 reads, 300 ms apart (under 3 s, on the request thread),
/// and never beyond the request's wait budget, which all such steps and the
/// read-back share ([`crate::wait::OPTIONAL_WAIT_BUDGET`]). Tests do not
/// wait.
const LEASE_POLLS: u32 = 10;
#[cfg(not(test))]
const LEASE_POLL_MS: u64 = 300;
#[cfg(test)]
const LEASE_POLL_MS: u64 = 0;

/// The raw system calls behind [`RealNet`].
pub trait NetOs: Send {
    /// `None` if no such interface exists.
    fn dns_read(&self, a: AdapterGuid, f: IpFamily) -> BResult<Option<Vec<RawDnsServer>>>;
    fn dns_write(&mut self, a: AdapterGuid, f: IpFamily, w: &DnsWrite) -> BResult<()>;
    /// The adapter's own IPv4 DNS servers: the interface's `NameServer`
    /// registry value, which `EnableStatic` leaves in place (DHCP-supplied
    /// servers are in `DhcpNameServer`).
    fn static_dns_v4(&self, a: AdapterGuid) -> BResult<Vec<IpAddr>>;
    fn flush_dns(&mut self) -> BResult<()>;
    /// `None` if the adapter has no IP interface.
    fn ipv4_read(&self, a: AdapterGuid) -> BResult<Option<RawIpv4>>;
    /// Returns true if Windows says a restart is needed to finish.
    fn ipv4_step(&mut self, a: AdapterGuid, step: Ipv4Step) -> BResult<bool>;
    /// The device's state; `None` if no network device has this interface.
    fn device_problem(&self, a: AdapterGuid) -> BResult<Option<DeviceState>>;
    /// Returns true if Windows says a restart is needed to finish.
    fn set_device(&mut self, a: AdapterGuid, enable: bool) -> BResult<bool>;
    /// `NLM_NETWORK_CATEGORY`; `None` if the network is unknown.
    fn category(&self, n: NetworkId) -> BResult<Option<i32>>;
    fn set_category(&mut self, n: NetworkId, c: i32) -> BResult<()>;
    /// The profile's XML and `WLAN_PROFILE_*` flags; `None` if absent.
    fn wlan_get(&self, iface: Guid, name: &str) -> BResult<Option<(String, u32)>>;
    fn wlan_delete(&mut self, iface: Guid, name: &str) -> BResult<()>;
    fn wlan_set(&mut self, iface: Guid, xml: &str) -> BResult<()>;
}

// ---------------------------------------------------------------- pure mapping

/// A server's DoH preset as the UI reads it (op-win `doh_setting` plus
/// `normalize_servers`). Only shapes the helper can write back exactly are
/// presets; anything else is `Other`, which every write refuses, so undo
/// never loses a setting:
///
/// * no property, or no enable bit (flags 0, or fallback alone), with or
///   without a template: `Off`. DoH is not used without an enable bit, and
///   Windows may echo the template back after "off" is written (flags 0, no
///   template); reading that as `Other` would lock the adapter's DNS;
/// * `ENABLE_AUTO` with no template or the server's own well-known one:
///   `WellKnown`;
/// * `ENABLE` with the server's own well-known template (how Windows may
///   report the same choice): `WellKnown`;
/// * anything else (another template, `ENABLE` without one, unknown bits
///   such as DDR): `Other`.
pub fn doh_preset(s: &RawDnsServer) -> DohPreset {
    let Some((flags, template)) = &s.doh else {
        return DohPreset::Off;
    };
    let known_bits = DOH_ENABLE_AUTO | DOH_ENABLE | DOH_FALLBACK_TO_UDP;
    if flags & !known_bits != 0 {
        return DohPreset::Other;
    }
    if flags & (DOH_ENABLE_AUTO | DOH_ENABLE) == 0 {
        return DohPreset::Off;
    }
    let own = well_known_template(&s.addr).is_some_and(|t| t.eq_ignore_ascii_case(template));
    let known = if flags & DOH_ENABLE_AUTO != 0 {
        template.is_empty() || own
    } else {
        own
    };
    if known {
        DohPreset::WellKnown {
            fallback_to_plain: flags & DOH_FALLBACK_TO_UDP != 0,
        }
    } else {
        DohPreset::Other
    }
}

pub fn dns_config(raw: &[RawDnsServer]) -> DnsConfig {
    DnsConfig {
        servers: raw
            .iter()
            .map(|s| DnsServer {
                addr: s.addr,
                doh: doh_preset(s),
            })
            .collect(),
    }
}

/// The write for `to` (see [`DnsWrite`]), given whether a server on the
/// adapter has DoH on now. A preset is written as "use the well-known
/// template" (`ENABLE_AUTO`), off as flags 0.
pub fn dns_write(to: &DnsConfig, doh_now: bool) -> BResult<DnsWrite> {
    let mut props = Vec::new();
    for (i, s) in to.servers.iter().enumerate() {
        let flags = match s.doh {
            DohPreset::Off => 0,
            DohPreset::WellKnown { fallback_to_plain } => {
                if well_known_template(&s.addr).is_none() {
                    return Err(BackendError::Refused(NO_TEMPLATE));
                }
                let fb = if fallback_to_plain {
                    DOH_FALLBACK_TO_UDP
                } else {
                    0
                };
                DOH_ENABLE_AUTO | fb
            }
            DohPreset::Other => return Err(BackendError::Refused(CUSTOM_DOH)),
        };
        props.push((i as u32, flags));
    }
    let doh_asked = props.iter().any(|&(_, flags)| flags != 0);
    Ok(DnsWrite {
        servers: to.servers.iter().map(|s| s.addr).collect(),
        doh: (doh_now || doh_asked).then_some(props),
    })
}

/// The configuration the UI reads (op-win `ipv4_config`).
pub fn ipv4_config(raw: &RawIpv4) -> Ipv4Config {
    if raw.dhcp {
        return Ipv4Config::Dhcp;
    }
    match raw.manual.first() {
        Some(&(address, prefix_len)) => Ipv4Config::Static {
            address,
            prefix_len,
            gateway: raw.gateways.first().copied(),
        },
        None => Ipv4Config::Dhcp,
    }
}

/// The default-route gateways on a DHCP adapter that are certainly not its
/// lease's: immortal, non-DHCP-origin routes whose gateway no lease source
/// names. Lease sources, once a lease is there: every DHCP-origin route, and
/// `DhcpDefaultGateway` when it is current (its `DhcpIPAddress` is the
/// adapter's DHCP address; a value absent or left from another lease is not
/// trusted). With a lease but no trusted source, a source that names none of
/// the routes there, or without a readable route table, nothing is claimed:
/// "cannot tell" is never a leftover. Before any lease, no route can be a
/// lease's.
pub fn static_leftovers(raw: &RawIpv4) -> Vec<Ipv4Addr> {
    let Some(routes) = &raw.routes else {
        return Vec::new();
    };
    let mut lease: Vec<Ipv4Addr> = routes
        .iter()
        .filter(|r| r.dhcp_origin)
        .map(|r| r.gateway)
        .collect();
    if raw.leased {
        let current = raw.lease_address.is_some() && raw.lease_value_address == raw.lease_address;
        match &raw.lease_gateways {
            Some(named) if current => lease.extend(named),
            _ if lease.is_empty() => return Vec::new(),
            _ => {}
        }
        // A lease source that names none of the routes there proves
        // nothing (an empty or odd value): the only route may be the
        // lease's own, and deleting it would cut the adapter off.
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

/// The state records and stale checks use: only what restoring it would
/// bring back exactly. Errors (refusals with the reason) for a disconnected
/// adapter (it lists no addresses, so DHCP-off reads like broken), for DHCP
/// with a manual address, and for more than one manual address or gateway:
/// none of these is left by the helper's own failures. `Incomplete` for DHCP
/// off with no address, and for DHCP with a configured gateway left behind
/// ([`static_leftovers`]).
pub fn ipv4_state(raw: &RawIpv4) -> BResult<Ipv4State> {
    if !raw.connected {
        return Err(BackendError::Refused(IPV4_DISCONNECTED));
    }
    if raw.dhcp {
        return if !raw.manual.is_empty() {
            Err(BackendError::Refused(IPV4_DHCP_MANUAL))
        } else if !static_leftovers(raw).is_empty() {
            Ok(Ipv4State::Incomplete)
        } else {
            Ok(Ipv4State::Config(Ipv4Config::Dhcp))
        };
    }
    match raw.manual.as_slice() {
        [] => Ok(Ipv4State::Incomplete),
        [(address, prefix_len)] if raw.gateways.len() <= 1 => {
            Ok(Ipv4State::Config(Ipv4Config::Static {
                address: *address,
                prefix_len: *prefix_len,
                gateway: raw.gateways.first().copied(),
            }))
        }
        _ => Err(BackendError::Refused(IPV4_COMPLEX)),
    }
}

/// True if `raw` is exactly `cfg`.
pub fn ipv4_is(raw: &RawIpv4, cfg: &Ipv4Config) -> bool {
    matches!(ipv4_state(raw), Ok(Ipv4State::Config(c)) if c == *cfg)
}

/// `255.255.255.0` for 24. `prefix` is 1..=32 (validated).
pub fn mask(prefix: u8) -> Ipv4Addr {
    let bits = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    Ipv4Addr::from(bits)
}

/// The steps from `raw` to `to`. To DHCP: `EnableDHCP` first, then forget
/// the static gateways left behind, so no order of failures leaves a static
/// address without its gateway (a failure is then rolled back by
/// `RealNet::set_ipv4`); on an adapter already on DHCP, forget only the
/// configured gateways left behind ([`static_leftovers`]): the clean-up a
/// slow lease left undone. To
/// static: `EnableStatic`, then set the gateway, or remove any gateway
/// still there when the target has none (`SetGateways` cannot clear the
/// list).
pub fn ipv4_plan(raw: &RawIpv4, to: &Ipv4Config) -> Vec<Ipv4Step> {
    let mut steps = Vec::new();
    match *to {
        Ipv4Config::Dhcp => {
            let forget = if raw.dhcp {
                static_leftovers(raw)
            } else {
                steps.push(Ipv4Step::EnableDhcp);
                raw.gateways.clone()
            };
            steps.extend(forget.into_iter().map(|gateway| Ipv4Step::ForgetGateway {
                gateway,
                active: false,
            }));
        }
        Ipv4Config::Static {
            address,
            prefix_len,
            gateway,
        } => {
            steps.push(Ipv4Step::EnableStatic {
                address,
                mask: mask(prefix_len),
            });
            match gateway {
                // Old gateways go explicitly: whether `SetGateways` replaces
                // or adds to the list, one gateway remains.
                Some(g) => {
                    steps.extend(
                        raw.gateways
                            .iter()
                            .filter(|old| **old != g)
                            .map(|old| Ipv4Step::RemoveGateway(*old)),
                    );
                    steps.push(Ipv4Step::SetGateway(g));
                }
                None => steps.extend(raw.gateways.iter().map(|g| Ipv4Step::RemoveGateway(*g))),
            }
        }
    }
    steps
}

fn category_of(c: i32) -> BResult<NetworkCategory> {
    match c {
        0 => Ok(NetworkCategory::Public),
        1 => Ok(NetworkCategory::Private),
        2 => Ok(NetworkCategory::DomainAuthenticated),
        _ => Err(BackendError::Os(ERROR_INVALID_DATA)),
    }
}

// ---------------------------------------------------------------- semantics

/// The network backend's request semantics over an OS layer.
pub struct RealNet<O = Win32Net>(pub O);

impl<O: NetOs> NetBackend for RealNet<O> {
    fn dns(&self, adapter: AdapterGuid, family: IpFamily) -> BResult<Option<DnsConfig>> {
        Ok(self.0.dns_read(adapter, family)?.map(|r| dns_config(&r)))
    }

    /// Refused (before anything is journalled) if a server now has a DoH
    /// setting the helper cannot write back exactly ([`doh_preset`] reads
    /// it as `Other`), or automatic DoH on a server the helper has no
    /// template for (its undo would fail), or a preset is asked for a
    /// server Windows has no template for.
    fn check_dns(&self, adapter: AdapterGuid, family: IpFamily, to: &DnsConfig) -> BResult<()> {
        let now = self
            .0
            .dns_read(adapter, family)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        let now_cfg = dns_config(&now);
        if now_cfg.servers.iter().any(|s| s.doh == DohPreset::Other) {
            return Err(BackendError::Refused(CUSTOM_DOH));
        }
        // Read as a preset but not writable as one: its undo would fail.
        let unlisted = now_cfg.servers.iter().any(|s| {
            matches!(s.doh, DohPreset::WellKnown { .. }) && well_known_template(&s.addr).is_none()
        });
        if unlisted {
            return Err(BackendError::Refused(UNLISTED_AUTO));
        }
        dns_write(to, false).map(|_| ())
    }

    /// Sets the adapter's DNS servers for one family and each server's DoH
    /// preset in one call ([`DnsWrite`]). Undo writes the previous list and
    /// presets back. The checks of [`NetBackend::check_dns`] run again.
    fn set_dns(&mut self, adapter: AdapterGuid, family: IpFamily, cfg: &DnsConfig) -> BResult<()> {
        self.check_dns(adapter, family, cfg)?;
        let now = self
            .0
            .dns_read(adapter, family)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        let doh_now = dns_config(&now)
            .servers
            .iter()
            .any(|s| s.doh != DohPreset::Off);
        let w = dns_write(cfg, doh_now)?;
        self.0.dns_write(adapter, family, &w)
    }

    fn ipv4(&self, adapter: AdapterGuid) -> BResult<Option<Ipv4Config>> {
        Ok(self.0.ipv4_read(adapter)?.map(|r| ipv4_config(&r)))
    }

    /// [`ipv4_state`] of the live adapter.
    fn ipv4_state(&self, adapter: AdapterGuid) -> BResult<Option<Ipv4State>> {
        self.0
            .ipv4_read(adapter)?
            .map(|r| ipv4_state(&r))
            .transpose()
    }

    /// Refused before anything is journalled when the live state is not one
    /// [`ipv4_state`] describes (disconnected, DHCP plus a manual address,
    /// several addresses), or the target is a static address while the
    /// adapter has no DNS servers of its own ([`NetOs::static_dns_v4`]):
    /// `EnableStatic` turns DHCP off, and the servers DHCP supplied go with
    /// it. An incomplete adapter (DHCP off with no address, or a configured
    /// gateway left beside a lease) is accepted, so it can be repaired.
    fn check_ipv4(&self, adapter: AdapterGuid, to: &Ipv4Config) -> BResult<()> {
        NetBackend::ipv4_state(self, adapter)?.ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        if matches!(to, Ipv4Config::Static { .. }) && self.0.static_dns_v4(adapter)?.is_empty() {
            return Err(BackendError::Refused(IPV4_NO_DNS));
        }
        Ok(())
    }

    /// Switches the adapter between DHCP and one static address with an
    /// optional gateway ([`ipv4_plan`]). Undo applies the previous
    /// configuration the same way.
    ///
    /// If any step fails, including the first (which may have half-applied
    /// before failing), the live configuration is read and, unless it is
    /// still the previous one, the previous one is put back. The step's
    /// error is returned if that leaves the previous configuration live;
    /// otherwise `Os(ERROR_RECOVERY_FAILURE)`, journalled unknown. A DHCP
    /// adapter with a leftover route is rolled back to DHCP (without the
    /// leftover). An adapter with DHCP off and no address is not rolled back
    /// into that broken state; if the failed step moved it, the answer is
    /// also `Os(ERROR_RECOVERY_FAILURE)`, so it is never journalled aborted. If
    /// WMI reports that a restart is needed, every step still runs and the
    /// result is `Os(ERROR_SUCCESS_REBOOT_REQUIRED)`, also journalled
    /// unknown.
    fn set_ipv4(&mut self, adapter: AdapterGuid, cfg: &Ipv4Config) -> BResult<()> {
        self.check_ipv4(adapter, cfg)?;
        let raw = self
            .0
            .ipv4_read(adapter)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        let before = ipv4_state(&raw)?;
        let mut restart = false;
        for step in ipv4_plan(&raw, cfg) {
            match self.run_ipv4_step(adapter, step) {
                Ok(r) => restart |= r,
                Err(e) => {
                    // A DHCP adapter with a leftover route was working: put
                    // DHCP back, as for a healthy one (the leftover route is
                    // not put back). Only DHCP off with no address, a broken
                    // state, is not rolled back into.
                    let before = match before {
                        Ipv4State::Config(c) => Some(c),
                        Ipv4State::Incomplete if raw.dhcp => Some(Ipv4Config::Dhcp),
                        Ipv4State::Incomplete => None,
                    };
                    let Some(before) = before else {
                        // Nothing to put back from an incomplete state; but
                        // if the failed step moved the adapter (a half-applied
                        // `EnableStatic`), "nothing changed" would be false.
                        let now = self.0.ipv4_read(adapter)?;
                        let moved = now.is_none_or(|n| {
                            (n.dhcp, &n.manual, &n.gateways)
                                != (raw.dhcp, &raw.manual, &raw.gateways)
                        });
                        return Err(if moved {
                            BackendError::Os(ERROR_ROLLBACK_FAILED)
                        } else {
                            e
                        });
                    };
                    return match self.roll_back_ipv4(adapter, &before) {
                        Ok(()) => Err(e),
                        Err(_) => Err(BackendError::Os(ERROR_ROLLBACK_FAILED)),
                    };
                }
            }
        }
        if restart {
            return Err(BackendError::Os(ERROR_SUCCESS_REBOOT_REQUIRED));
        }
        Ok(())
    }

    /// A device that is not present has no problem code and reads as
    /// enabled, as op-win reads it.
    fn adapter_enabled(&self, adapter: AdapterGuid) -> BResult<Option<bool>> {
        Ok(self.0.device_problem(adapter)?.map(|d| match d {
            DeviceState::Present(p) => p != super::ffi::setupapi::CM_PROB_DISABLED,
            DeviceState::NotPresent => true,
        }))
    }

    /// Refused before anything is journalled when the device is not present:
    /// the change could not be applied or read back.
    fn check_adapter_enabled(&self, adapter: AdapterGuid, _to: bool) -> BResult<()> {
        match self.0.device_problem(adapter)? {
            None => Err(BackendError::Os(ERROR_FILE_NOT_FOUND)),
            Some(DeviceState::NotPresent) => Err(BackendError::Refused(DEVICE_ABSENT)),
            Some(DeviceState::Present(_)) => Ok(()),
        }
    }

    /// Enables or disables the adapter's device (what Network Connections
    /// does). Undo sets the previous state. If Windows needs a restart to
    /// finish, the result is `Os(ERROR_SUCCESS_REBOOT_REQUIRED)` and the
    /// handler journals the record as unknown (the change may land at the
    /// next boot). Never a `Committed` record whose `after` is not live.
    fn set_adapter_enabled(&mut self, adapter: AdapterGuid, enabled: bool) -> BResult<()> {
        self.check_adapter_enabled(adapter, enabled)?;
        if self.0.set_device(adapter, enabled)? {
            return Err(BackendError::Os(ERROR_SUCCESS_REBOOT_REQUIRED));
        }
        Ok(())
    }

    fn network_category(&self, network: NetworkId) -> BResult<Option<NetworkCategory>> {
        self.0.category(network)?.map(category_of).transpose()
    }

    /// A domain network is refused before anything is journalled: its
    /// category comes from the domain.
    fn check_network_category(&self, network: NetworkId, _to: NetworkCategory) -> BResult<()> {
        let now = self
            .0
            .category(network)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        if category_of(now)? == NetworkCategory::DomainAuthenticated {
            return Err(BackendError::Refused(DOMAIN_NETWORK));
        }
        Ok(())
    }

    /// Sets a network Public or Private. Undo sets the previous category.
    fn set_network_category(&mut self, network: NetworkId, c: NetworkCategory) -> BResult<()> {
        self.check_network_category(network, c)?;
        let value = match c {
            NetworkCategory::Public => 0,
            NetworkCategory::Private => 1,
            NetworkCategory::DomainAuthenticated => {
                return Err(BackendError::Refused(DOMAIN_NETWORK));
            }
        };
        self.0.set_category(network, value)
    }

    /// The all-user profile's XML as UTF-8, read once per request: the
    /// handler derives both the digest it checks and the copy it keeps for
    /// undo from it. Per-user and Group Policy profiles are refused here,
    /// before anything is journalled.
    fn wlan_profile(&self, interface: Guid, name: &WlanProfileName) -> BResult<Option<Vec<u8>>> {
        match self.0.wlan_get(interface, &name.0)? {
            None => Ok(None),
            Some((_, flags))
                if flags
                    & (super::ffi::wlan::WLAN_PROFILE_USER
                        | super::ffi::wlan::WLAN_PROFILE_GROUP_POLICY)
                    != 0 =>
            {
                Err(BackendError::Refused(MANAGED_PROFILE))
            }
            Some((xml, _)) => Ok(Some(xml.into_bytes())),
        }
    }

    /// Deletes the profile. Irreversible for Windows; the handler keeps the
    /// XML (key encrypted by Windows) in the machine journal first, and undo
    /// re-creates the profile from it.
    fn delete_wlan_profile(&mut self, interface: Guid, name: &WlanProfileName) -> BResult<()> {
        self.0.wlan_delete(interface, &name.0)
    }

    fn restore_wlan_profile(&mut self, interface: Guid, xml: &[u8]) -> BResult<()> {
        let xml = std::str::from_utf8(xml).map_err(|_| BackendError::Os(ERROR_INVALID_DATA))?;
        self.0.wlan_set(interface, xml)
    }

    /// Empties the resolver cache. Not journalled: nothing to undo.
    fn flush_dns_cache(&mut self) -> BResult<()> {
        self.0.flush_dns()
    }
}

impl<O: NetOs> RealNet<O> {
    /// Puts `before` back after a failed step and checks it is live. Any
    /// failure (a read, a step, or a different configuration afterwards) is
    /// returned, not swallowed.
    /// Runs one step; a `ForgetGateway` first waits (bounded) for the DHCP
    /// lease and decides whether the active route goes (see
    /// [`Ipv4Step::ForgetGateway`]). With no lease in time it stays: the
    /// read-back then finds a gateway the lease did not supply and the
    /// record is unknown, never a deleted lease route.
    fn run_ipv4_step(&mut self, adapter: AdapterGuid, step: Ipv4Step) -> BResult<bool> {
        let step = match step {
            Ipv4Step::ForgetGateway { gateway, .. } => Ipv4Step::ForgetGateway {
                gateway,
                active: self.lease_replaces(adapter, gateway)?,
            },
            other => other,
        };
        self.0.ipv4_step(adapter, step)
    }

    /// True once a lease is there and `gateway`'s route is a configured one
    /// the lease does not use ([`static_leftovers`]); false if no lease
    /// arrives within [`LEASE_POLLS`] reads, the request's wait budget, or
    /// before the UI exits ([`crate::wait::pause`]).
    fn lease_replaces(&self, adapter: AdapterGuid, gateway: Ipv4Addr) -> BResult<bool> {
        for _ in 0..LEASE_POLLS {
            if let Some(raw) = self.0.ipv4_read(adapter)?
                && raw.leased
            {
                return Ok(static_leftovers(&raw).contains(&gateway));
            }
            if !crate::wait::pause(std::time::Duration::from_millis(LEASE_POLL_MS)) {
                break;
            }
        }
        Ok(false)
    }

    fn roll_back_ipv4(&mut self, adapter: AdapterGuid, before: &Ipv4Config) -> BResult<()> {
        // Back to DHCP counts once DHCP is on with no manual address: the
        // lease may take longer than the rollback (the handler's read-back
        // still records what is live).
        let restored = |raw: &RawIpv4| match before {
            Ipv4Config::Dhcp => raw.dhcp && raw.manual.is_empty(),
            Ipv4Config::Static { .. } => ipv4_is(raw, before),
        };
        let now = self
            .0
            .ipv4_read(adapter)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        if restored(&now) {
            return Ok(());
        }
        for step in ipv4_plan(&now, before) {
            self.run_ipv4_step(adapter, step)?;
        }
        let after = self
            .0
            .ipv4_read(adapter)?
            .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
        if restored(&after) {
            Ok(())
        } else {
            Err(BackendError::Os(ERROR_ROLLBACK_FAILED))
        }
    }
}

#[cfg(test)]
mod tests;
