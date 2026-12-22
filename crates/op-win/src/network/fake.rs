//! An in-memory network for tests and the gallery. It implements all three
//! traits over one shared state, applies helper requests the way the real
//! helper would (including the `expected_current` check), can pretend the
//! helper is missing, and can be told to fail a named operation once.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug)]
struct State {
    adapters: Vec<AdapterInfo>,
    dns: HashMap<Guid, DnsState>,
    proxy: ProxyState,
    profiles: Vec<NetProfile>,
    wifi: Vec<WifiProfile>,
    connected_wifi: Option<String>,
    hosts: String,
    helper: bool,
    fail: HashMap<&'static str, (usize, NetError)>,
    /// Every call, in order: `read:adapters`, `write:set_proxy`, ...
    log: Vec<String>,
    /// Every helper request that was accepted.
    requests: Vec<HelperRequest>,
    flushes: u32,
}

impl State {
    /// Fails if this operation was scheduled to fail now.
    fn take_failure(&mut self, op: &'static str) -> Result<(), NetError> {
        if let Some((skip, _)) = self.fail.get_mut(op) {
            if *skip > 0 {
                *skip -= 1;
            } else if let Some((_, e)) = self.fail.remove(op) {
                return Err(e);
            }
        }
        Ok(())
    }
}

/// See the module docs.
#[derive(Debug)]
pub struct FakeNetwork {
    state: Mutex<State>,
}

impl FakeNetwork {
    /// Nothing seeded; the helper is available.
    pub fn new() -> FakeNetwork {
        FakeNetwork {
            state: Mutex::new(State {
                adapters: Vec::new(),
                dns: HashMap::new(),
                proxy: ProxyState {
                    auto_detect: true,
                    ..ProxyState::default()
                },
                profiles: Vec::new(),
                wifi: Vec::new(),
                connected_wifi: None,
                hosts: String::new(),
                helper: true,
                fail: HashMap::new(),
                log: Vec::new(),
                requests: Vec::new(),
                flushes: 0,
            }),
        }
    }

    /// `{0000000N-0000-0000-0000-000000000000}`, for building ids in tests.
    pub fn guid(n: u32) -> Guid {
        Guid::parse(&format!("{{{n:08X}-0000-0000-0000-000000000000}}")).expect("valid guid")
    }

    /// A realistic seed: a connected Ethernet adapter on DHCP, a connected
    /// Wi-Fi adapter, a disabled virtual adapter, two remembered networks,
    /// three saved Wi-Fi networks (one pushed by Group Policy), a small hosts
    /// file, and a direct connection with automatic proxy detection.
    pub fn sample() -> FakeNetwork {
        let f = FakeNetwork::new();
        {
            let mut s = f.lock();
            s.adapters = vec![
                sample_adapter(
                    1,
                    "Ethernet",
                    AdapterKind::Ethernet,
                    AdapterStatus::Connected,
                    Some(1_000_000_000),
                    "192.168.1.20",
                ),
                sample_adapter(
                    2,
                    "Wi-Fi",
                    AdapterKind::WiFi,
                    AdapterStatus::Connected,
                    Some(866_700_000),
                    "192.168.1.21",
                ),
                sample_adapter(
                    3,
                    "vEthernet (Lab)",
                    AdapterKind::Virtual,
                    AdapterStatus::Disabled,
                    None,
                    "0.0.0.0",
                ),
            ];
            s.adapters[2].addresses.clear();
            s.adapters[2].gateways.clear();
            s.adapters[2].dns_servers.clear();
            s.dns.insert(
                FakeNetwork::guid(1),
                DnsState {
                    v4: vec![DnsServer::plain("192.168.1.1".parse().expect("ip"))],
                    v6: vec![],
                },
            );
            s.profiles = vec![
                NetProfile {
                    id: FakeNetwork::guid(0x10),
                    name: "Home".into(),
                    category: NetCategory::Private,
                    connected: true,
                },
                NetProfile {
                    id: FakeNetwork::guid(0x11),
                    name: "Corner Cafe".into(),
                    category: NetCategory::Public,
                    connected: false,
                },
            ];
            s.wifi = vec![
                sample_wifi("Home", true, false, true, true),
                sample_wifi("Corner Cafe", false, false, true, false),
                sample_wifi("Corp", true, true, false, false),
            ];
            s.connected_wifi = Some("Home".into());
            s.hosts = "# Copyright (c) Microsoft Corp.\r\n#\r\n127.0.0.1       localhost\r\n::1             localhost\r\n10.0.0.7\tnas.home\t# the NAS\r\n".into();
        }
        f
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ seeding

    pub fn set_adapters(&self, adapters: Vec<AdapterInfo>) {
        self.lock().adapters = adapters;
    }

    pub fn set_dns_state(&self, adapter: Guid, dns: DnsState) {
        self.lock().dns.insert(adapter, dns);
    }

    pub fn set_proxy_state(&self, proxy: ProxyState) {
        self.lock().proxy = proxy;
    }

    pub fn set_profiles(&self, profiles: Vec<NetProfile>) {
        self.lock().profiles = profiles;
    }

    pub fn set_wifi(&self, wifi: Vec<WifiProfile>) {
        self.lock().wifi = wifi;
    }

    pub fn set_hosts_text(&self, text: &str) {
        self.lock().hosts = text.to_string();
    }

    /// Pretend the elevated helper is (not) running.
    pub fn set_helper_available(&self, on: bool) {
        self.lock().helper = on;
    }

    /// The next call of this operation fails with `error`. Operation names:
    /// `adapters`, `dns`, `proxy`, `profiles`, `wifi`, `hosts` (reads),
    /// `set_proxy`, `wifi_connect`, `wifi_delete` (user writes), `send`
    /// (helper requests).
    pub fn fail_next(&self, operation: &'static str, error: NetError) {
        self.fail_nth(operation, 0, error);
    }

    /// Like [`Self::fail_next`], but lets `skip` calls of the operation
    /// succeed first. For `send`, the operation name is `send` or the
    /// request's name (for example `SetDnsServers`).
    pub fn fail_nth(&self, operation: &'static str, skip: usize, error: NetError) {
        self.lock().fail.insert(operation, (skip, error));
    }

    // ------------------------------------------------------------ inspection

    pub fn log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    /// Calls whose name starts with `write:` or `send:`.
    pub fn writes(&self) -> Vec<String> {
        self.lock()
            .log
            .iter()
            .filter(|l| l.starts_with("write:") || l.starts_with("send:"))
            .cloned()
            .collect()
    }

    pub fn requests(&self) -> Vec<HelperRequest> {
        self.lock().requests.clone()
    }

    pub fn flush_count(&self) -> u32 {
        self.lock().flushes
    }

    pub fn dns_now(&self, adapter: &Guid) -> DnsState {
        self.lock().dns.get(adapter).cloned().unwrap_or_default()
    }

    pub fn proxy_now(&self) -> ProxyState {
        self.lock().proxy.clone()
    }

    pub fn hosts_now(&self) -> String {
        self.lock().hosts.clone()
    }

    pub fn adapter_now(&self, adapter: &Guid) -> Option<AdapterInfo> {
        self.lock()
            .adapters
            .iter()
            .find(|a| a.id == *adapter)
            .cloned()
    }

    pub fn category_now(&self, id: &Guid) -> Option<NetCategory> {
        self.lock()
            .profiles
            .iter()
            .find(|p| p.id == *id)
            .map(|p| p.category)
    }

    pub fn wifi_names(&self) -> Vec<String> {
        self.lock().wifi.iter().map(|w| w.name.clone()).collect()
    }

    pub fn connected_wifi(&self) -> Option<String> {
        self.lock().connected_wifi.clone()
    }

    fn enter(
        &self,
        kind: &str,
        op: &'static str,
    ) -> Result<std::sync::MutexGuard<'_, State>, NetError> {
        let mut s = self.lock();
        s.log.push(format!("{kind}:{op}"));
        s.take_failure(op)?;
        Ok(s)
    }
}

impl Default for FakeNetwork {
    fn default() -> FakeNetwork {
        FakeNetwork::new()
    }
}

fn sample_adapter(
    n: u32,
    name: &str,
    kind: AdapterKind,
    status: AdapterStatus,
    speed: Option<u64>,
    ip: &str,
) -> AdapterInfo {
    AdapterInfo {
        id: FakeNetwork::guid(n),
        name: name.into(),
        description: format!("{name} adapter"),
        if_index: n,
        kind,
        status,
        speed_bps: speed,
        mac: Some(format!("AA-BB-CC-00-00-{n:02X}")),
        addresses: vec![
            IpEntry {
                addr: ip.parse().expect("ip"),
                prefix: 24,
                origin: AddressOrigin::Dhcp,
            },
            IpEntry {
                addr: format!("fe80::{n}").parse().expect("ip"),
                prefix: 64,
                origin: AddressOrigin::WellKnown,
            },
        ],
        gateways: vec!["192.168.1.1".parse().expect("ip")],
        dns_servers: vec!["192.168.1.1".parse().expect("ip")],
        dhcp4: true,
        dhcp4_server: Some("192.168.1.1".parse().expect("ip")),
        dns_suffix: "lan".into(),
        mtu: 1500,
        ipv4_leftover_gateways: Vec::new(),
    }
}

fn sample_wifi(
    name: &str,
    secured: bool,
    gp: bool,
    can_delete: bool,
    connected: bool,
) -> WifiProfile {
    WifiProfile {
        name: name.into(),
        interfaces: vec![FakeNetwork::guid(2)],
        per_user: false,
        group_policy: gp,
        can_delete,
        secured,
        connected,
    }
}

impl NetworkRead for FakeNetwork {
    fn adapters(&self) -> Result<Vec<AdapterInfo>, NetError> {
        Ok(self.enter("read", "adapters")?.adapters.clone())
    }

    fn dns(&self, adapter: &Guid) -> Result<DnsState, NetError> {
        let s = self.enter("read", "dns")?;
        if !s.adapters.iter().any(|a| a.id == *adapter) {
            return Err(NetError::NotFound("No such adapter.".into()));
        }
        Ok(s.dns.get(adapter).cloned().unwrap_or_default())
    }

    fn proxy(&self) -> Result<ProxyState, NetError> {
        Ok(self.enter("read", "proxy")?.proxy.clone())
    }

    fn network_profiles(&self) -> Result<Vec<NetProfile>, NetError> {
        Ok(self.enter("read", "profiles")?.profiles.clone())
    }

    fn wifi_profiles(&self) -> Result<Vec<WifiProfile>, NetError> {
        let s = self.enter("read", "wifi")?;
        let mut list = s.wifi.clone();
        for w in &mut list {
            w.connected = s.connected_wifi.as_deref() == Some(w.name.as_str());
        }
        Ok(list)
    }

    fn hosts(&self) -> Result<String, NetError> {
        Ok(self.enter("read", "hosts")?.hosts.clone())
    }
}

impl NetworkUserWrite for FakeNetwork {
    fn set_proxy(&self, new: &ProxyState) -> Result<ProxyState, NetError> {
        let mut s = self.enter("write", "set_proxy")?;
        let previous = s.proxy.clone();
        let locked = previous.policy_locked;
        s.proxy = ProxyState {
            policy_locked: locked,
            ..new.clone()
        };
        Ok(previous)
    }

    fn wifi_connect(&self, name: &str) -> Result<(), NetError> {
        let mut s = self.enter("write", "wifi_connect")?;
        if !s.wifi.iter().any(|w| w.name == name) {
            return Err(NetError::NotFound("No such saved network.".into()));
        }
        s.connected_wifi = Some(name.to_string());
        Ok(())
    }

    fn wifi_delete(&self, name: &str) -> Result<WifiBackup, NetError> {
        let mut s = self.enter("write", "wifi_delete")?;
        let Some(pos) = s.wifi.iter().position(|w| w.name == name) else {
            return Err(NetError::NotFound("No such saved network.".into()));
        };
        if !s.wifi[pos].can_delete {
            return Err(NetError::AccessDenied(
                "this network was set up by your organisation".into(),
            ));
        }
        let w = s.wifi.remove(pos);
        if s.connected_wifi.as_deref() == Some(name) {
            s.connected_wifi = None;
        }
        Ok(WifiBackup {
            name: w.name,
            xml_by_interface: w
                .interfaces
                .into_iter()
                .map(|g| (g, "<WLANProfile/>".to_string()))
                .collect(),
        })
    }
}

impl NetworkMachineWrite for FakeNetwork {
    fn helper_available(&self) -> bool {
        self.lock().helper
    }

    fn send(&self, request: HelperRequest) -> Result<(), NetError> {
        let mut s = self.enter("send", request.name())?;
        s.take_failure("send")?;
        if !s.helper {
            return Err(NetError::NeedsHelper(Box::new(request)));
        }
        let conflict =
            |what: &str| NetError::Conflict(format!("{what} changed (expected_current)"));
        match &request {
            HelperRequest::SetDnsServers {
                adapter,
                family,
                servers,
                expected_current,
            } => {
                let entry = s.dns.entry(adapter.clone()).or_default();
                if entry.family(*family) != expected_current.as_slice() {
                    return Err(conflict("DNS"));
                }
                match family {
                    IpFamily::V4 => entry.v4 = servers.clone(),
                    IpFamily::V6 => entry.v6 = servers.clone(),
                }
            }
            HelperRequest::SetIpv4Config {
                adapter,
                config,
                expected_current,
            } => {
                let a = s
                    .adapters
                    .iter_mut()
                    .find(|a| a.id == *adapter)
                    .ok_or_else(|| NetError::NotFound("No such adapter.".into()))?;
                if a.ipv4_config() != *expected_current {
                    return Err(conflict("IP address"));
                }
                a.addresses.retain(|e| e.addr.is_ipv6());
                match config {
                    Ipv4Config::Dhcp => {
                        a.dhcp4 = true;
                        a.addresses.insert(
                            0,
                            IpEntry {
                                addr: "192.168.1.20".parse().expect("ip"),
                                prefix: 24,
                                origin: AddressOrigin::Dhcp,
                            },
                        );
                        a.gateways = vec!["192.168.1.1".parse().expect("ip")];
                    }
                    Ipv4Config::Static {
                        address,
                        prefix_len,
                        gateway,
                    } => {
                        a.dhcp4 = false;
                        a.addresses.insert(
                            0,
                            IpEntry {
                                addr: (*address).into(),
                                prefix: *prefix_len,
                                origin: AddressOrigin::Manual,
                            },
                        );
                        a.gateways = gateway.map(|g| vec![g.into()]).unwrap_or_default();
                    }
                }
            }
            HelperRequest::SetAdapterEnabled {
                adapter,
                enabled,
                expected_current,
            } => {
                let a = s
                    .adapters
                    .iter_mut()
                    .find(|a| a.id == *adapter)
                    .ok_or_else(|| NetError::NotFound("No such adapter.".into()))?;
                if (a.status != AdapterStatus::Disabled) != *expected_current {
                    return Err(conflict("Adapter"));
                }
                a.status = if *enabled {
                    AdapterStatus::Disconnected
                } else {
                    AdapterStatus::Disabled
                };
            }
            HelperRequest::SetNetworkCategory {
                network,
                category,
                expected_current,
            } => {
                let p = s
                    .profiles
                    .iter_mut()
                    .find(|p| p.id == *network)
                    .ok_or_else(|| NetError::NotFound("No such network.".into()))?;
                if p.category != *expected_current {
                    return Err(conflict("Category"));
                }
                p.category = *category;
            }
            HelperRequest::WriteHostsFile {
                text,
                expected_current,
            } => {
                if s.hosts != *expected_current {
                    return Err(conflict("Hosts file"));
                }
                s.hosts = text.clone();
            }
            HelperRequest::FlushDnsCache => s.flushes += 1,
        }
        s.requests.push(request);
        Ok(())
    }
}
