//! The network backend's logic, through the real request handler, over a
//! fake [`NetOs`]. Nothing here reaches Windows.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, MutexGuard};

use super::*;
use crate::backend::real::testkit::{self, Observe};
use crate::handler::{Handler, wlan_profile_digest};
use op_proto::{HelperError, Reply, Request};

const A: AdapterGuid = AdapterGuid(Guid([0xA1; 16]));
const OTHER_ADAPTER: AdapterGuid = AdapterGuid(Guid([0xA2; 16]));
const N: NetworkId = NetworkId(Guid([0xB1; 16]));
const I: Guid = Guid([0xC1; 16]);
const PROFILE: &str = "Invented Cafe";
const PROFILE_XML: &str = "<WLANProfile><name>Invented Cafe</name><MSM><security>\
     <sharedKey><keyType>passPhrase</keyType><protected>true</protected>\
     <keyMaterial>K</keyMaterial></sharedKey></security></MSM></WLANProfile>";

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}
fn v4(s: &str) -> Ipv4Addr {
    s.parse().unwrap()
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Seen {
    dns4: Vec<RawDnsServer>,
    ipv4: Option<RawIpv4>,
    problem: Option<DeviceState>,
    category: Option<i32>,
    /// The stored profile's key-independent digest and flags.
    wlan: Option<([u8; 32], u32)>,
}

#[derive(Debug, Default)]
struct Machine {
    seen: Seen,
    writes: u32,
    flushes: u32,
    steps: Vec<Ipv4Step>,
    reads: u32,
    /// The gateway a DHCP lease brings back.
    lease_gateway: Option<Ipv4Addr>,
    /// After `EnableDhcp` the lease arrives only after this many IPv4 reads
    /// (`u32::MAX`: not during the test); `None`: at once.
    lease_delay: Option<u32>,
    lease_countdown: Option<u32>,
    /// What `DhcpDefaultGateway` says before the lease arrives (stale).
    stale_lease_gateways: Vec<Ipv4Addr>,
    /// `DhcpDefaultGateway` is absent (as on some wireless adapters).
    no_lease_value: bool,
    /// The lease's route reports a DHCP origin. Off by default: on the
    /// owner's PC it reads as an immortal route of manual origin.
    origin_visible: bool,
    /// `DhcpDefaultGateway` is left from another lease (its `DhcpIPAddress`
    /// is not the current address).
    stale_lease_value: bool,
    /// The route table cannot be read.
    routes_unreadable: bool,
    /// What a current `DhcpDefaultGateway` names instead of the lease's
    /// gateway (an empty or odd value).
    lease_value_names: Option<Vec<Ipv4Addr>>,
    /// Windows stores a restored profile with more than formatting changed.
    wlan_rewrite_more: bool,
    /// A failing IPv4 step leaves DHCP off and no address (with
    /// `half_apply`): the state a failed `EnableStatic` can leave.
    strip_on_fail: bool,
    /// The registry's own `NameServer` list, if it differs from what
    /// `dns_read` reports.
    static_dns: Option<Vec<IpAddr>>,
    /// Per-address DoH entries, as Windows keeps them: a plain server-list
    /// write leaves them as they are.
    doh_table: HashMap<IpAddr, (u64, String)>,
    /// Category writes land only after this many more reads.
    category_lag: u32,
    category_landing: Option<i32>,
    /// This many Wi-Fi reads after a Wi-Fi write fail.
    wlan_reads_fail: u32,
    wlan_failing: u32,
    /// Windows stores a restored profile in its own form (different bytes).
    wlan_rewrite: bool,
    /// The user re-creates the profile just before a restore, which then
    /// fails as Windows does (`ERROR_ALREADY_EXISTS`).
    wlan_recreated_on_set: bool,
    /// Report "restart needed" from device and IPv4 writes.
    restart: bool,
    /// With `restart`: a device write changes nothing until the restart.
    restart_defers: bool,
    /// Fail the write with this ordinal (1-based) with this code.
    fail_at: Option<(u32, u32)>,
    /// A second such failure (a rollback that fails too).
    fail_also: Option<(u32, u32)>,
    /// A failing IPv4 step still applies its change first (half-applied).
    half_apply: bool,
    /// DoH flags 0 are stored as a property (not removed).
    keep_zero_doh: bool,
    /// Turning DoH off keeps the server's well-known template with flags 0.
    echo_template_on_off: bool,
    /// Every DoH property written keeps this template (read-back mismatch).
    doh_leftover: Option<String>,
    /// Category writes succeed but store this value instead.
    category_lands_as: Option<i32>,
    /// What `wlan_get` returns as the XML instead of the profile.
    wlan_xml: Option<String>,
}

#[derive(Clone, Default)]
struct FakeOs(Arc<Mutex<Machine>>);

impl FakeOs {
    fn new(seen: Seen) -> Self {
        Self(Arc::new(Mutex::new(Machine {
            seen,
            lease_gateway: Some(v4(LEASE_GW)),
            ..Default::default()
        })))
    }
    fn m(&self) -> MutexGuard<'_, Machine> {
        self.0.lock().unwrap()
    }
    fn write(&self) -> BResult<()> {
        let mut guard = self.m();
        let m = &mut *guard;
        let next = m.writes + 1;
        for slot in [&mut m.fail_at, &mut m.fail_also] {
            if let Some((at, code)) = *slot
                && at == next
            {
                *slot = None;
                return Err(BackendError::Os(code));
            }
        }
        m.writes += 1;
        Ok(())
    }
}

/// Re-encrypts the key the way DPAPI does: different bytes on every read.
fn salted(xml: &str, n: u32) -> String {
    let (head, rest) = xml.split_once("<keyMaterial>").unwrap();
    let (_, tail) = rest.split_once("</keyMaterial>").unwrap();
    format!("{head}<keyMaterial>ENC{n}</keyMaterial>{tail}")
}

impl NetOs for FakeOs {
    fn dns_read(&self, a: AdapterGuid, f: IpFamily) -> BResult<Option<Vec<RawDnsServer>>> {
        Ok((a == A && f == IpFamily::V4).then(|| self.m().seen.dns4.clone()))
    }
    fn dns_write(&mut self, _: AdapterGuid, _: IpFamily, w: &DnsWrite) -> BResult<()> {
        self.write()?;
        let mut guard = self.m();
        let m = &mut *guard;
        if let Some(props) = &w.doh {
            assert_eq!(props.len(), w.servers.len(), "one DoH property per server");
            for &(i, flags) in props {
                let addr = w.servers[i as usize];
                let mut template = m.doh_leftover.clone().unwrap_or_default();
                if flags == 0 && m.echo_template_on_off {
                    template = well_known_template(&addr).unwrap_or_default().to_string();
                }
                if flags != 0 || m.keep_zero_doh || !template.is_empty() {
                    m.doh_table.insert(addr, (flags, template));
                } else {
                    m.doh_table.remove(&addr);
                }
            }
        }
        m.seen.dns4 = w
            .servers
            .iter()
            .map(|&addr| RawDnsServer {
                addr,
                doh: m.doh_table.get(&addr).cloned(),
            })
            .collect();
        Ok(())
    }
    fn static_dns_v4(&self, _: AdapterGuid) -> BResult<Vec<IpAddr>> {
        let m = self.m();
        Ok(match &m.static_dns {
            Some(list) => list.clone(),
            None => m.seen.dns4.iter().map(|s| s.addr).collect(),
        })
    }
    fn flush_dns(&mut self) -> BResult<()> {
        self.write()?;
        self.m().flushes += 1;
        Ok(())
    }
    fn ipv4_read(&self, a: AdapterGuid) -> BResult<Option<RawIpv4>> {
        if a != A {
            return Ok(None);
        }
        let mut guard = self.m();
        let m = &mut *guard;
        match m.lease_countdown {
            Some(0) => {
                m.lease_countdown = None;
                let ip = m.seen.ipv4.as_mut().unwrap();
                ip.leased = true;
                ip.lease_gateways = Some(m.lease_gateway.into_iter().collect());
                if let Some(g) = m.lease_gateway
                    && !ip.gateways.contains(&g)
                {
                    ip.gateways.push(g);
                }
            }
            Some(k) => m.lease_countdown = Some(k - 1),
            None => {}
        }
        // The route table as the owner's PC reports it: every default route
        // immortal, the lease's of manual origin unless `origin_visible`.
        let mut raw = m.seen.ipv4.clone().unwrap();
        let lease_route = |g: &Ipv4Addr| raw.leased && m.lease_gateway == Some(*g);
        let routes = (!m.routes_unreadable).then(|| {
            raw.gateways
                .iter()
                .map(|g| RawRoute {
                    gateway: *g,
                    dhcp_origin: lease_route(g) && m.origin_visible,
                    immortal: true,
                })
                .collect()
        });
        raw.routes = routes;
        raw.lease_address = raw.leased.then(|| v4(LEASE_ADDR));
        if m.no_lease_value {
            raw.lease_gateways = None;
        } else if let (Some(names), Some(_)) = (&m.lease_value_names, &raw.lease_gateways) {
            raw.lease_gateways = Some(names.clone());
        }
        raw.lease_value_address = match (&raw.lease_gateways, m.stale_lease_value) {
            (None, _) => None,
            (Some(_), true) => Some(v4("172.16.0.9")),
            (Some(_), false) => raw.lease_address,
        };
        Ok(Some(raw))
    }
    /// Pessimistic where Windows is unverified: `EnableStatic` keeps the
    /// old gateways, `SetGateways` adds to the list, and `EnableDHCP` keeps
    /// the static gateways' active routes beside the lease's.
    fn ipv4_step(&mut self, _: AdapterGuid, step: Ipv4Step) -> BResult<bool> {
        let failed = self.write().err();
        if let Some(e) = &failed
            && !self.m().half_apply
        {
            return Err(e.clone());
        }
        let mut guard = self.m();
        let m = &mut *guard;
        let ip = m.seen.ipv4.as_mut().unwrap();
        if let Some(e) = &failed
            && m.strip_on_fail
        {
            ip.dhcp = false;
            ip.manual.clear();
            ip.gateways.clear();
            ip.leased = false;
            ip.lease_gateways = None;
            return Err(e.clone());
        }
        m.steps.push(step);
        match step {
            Ipv4Step::EnableDhcp => {
                ip.dhcp = true;
                ip.manual.clear();
                if let Some(n) = m.lease_delay {
                    ip.leased = false;
                    ip.lease_gateways = (!m.stale_lease_gateways.is_empty())
                        .then(|| m.stale_lease_gateways.clone());
                    m.lease_countdown = Some(n);
                } else {
                    ip.leased = true;
                    ip.lease_gateways = Some(m.lease_gateway.into_iter().collect());
                    if let Some(g) = m.lease_gateway
                        && !ip.gateways.contains(&g)
                    {
                        ip.gateways.push(g);
                    }
                }
            }
            Ipv4Step::EnableStatic { address, mask } => {
                ip.dhcp = false;
                ip.leased = false;
                ip.lease_gateways = None;
                ip.manual = vec![(address, u32::from(mask).count_ones() as u8)];
            }
            Ipv4Step::SetGateway(g) => {
                if !ip.gateways.contains(&g) {
                    ip.gateways.push(g);
                }
            }
            Ipv4Step::RemoveGateway(g) => ip.gateways.retain(|x| *x != g),
            // The persistent route is not modelled; the active one goes only
            // when `RealNet` says so.
            Ipv4Step::ForgetGateway { gateway, active } => {
                if active {
                    ip.gateways.retain(|x| *x != gateway);
                }
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        Ok(m.restart)
    }
    fn device_problem(&self, a: AdapterGuid) -> BResult<Option<DeviceState>> {
        Ok(if a == A { self.m().seen.problem } else { None })
    }
    fn set_device(&mut self, _: AdapterGuid, enable: bool) -> BResult<bool> {
        self.write()?;
        let mut m = self.m();
        if !m.restart_defers {
            m.seen.problem = Some(DeviceState::Present(if enable { 0 } else { 22 }));
        }
        Ok(m.restart)
    }
    fn category(&self, n: NetworkId) -> BResult<Option<i32>> {
        let mut m = self.m();
        if n != N {
            return Ok(None);
        }
        if m.category_landing.is_some() {
            if m.category_lag > 0 {
                m.category_lag -= 1;
            } else {
                m.seen.category = m.category_landing.take();
            }
        }
        Ok(m.seen.category)
    }
    fn set_category(&mut self, _: NetworkId, c: i32) -> BResult<()> {
        self.write()?;
        let mut m = self.m();
        let lands = m.category_lands_as.unwrap_or(c);
        if m.category_lag > 0 {
            m.category_landing = Some(lands);
        } else {
            m.seen.category = Some(lands);
        }
        Ok(())
    }
    fn wlan_get(&self, iface: Guid, name: &str) -> BResult<Option<(String, u32)>> {
        let mut m = self.m();
        if m.wlan_failing > 0 {
            m.wlan_failing -= 1;
            return Err(BackendError::Os(1168));
        }
        if iface != I || name != PROFILE || m.seen.wlan.is_none() {
            return Ok(None);
        }
        m.reads += 1;
        let flags = m.seen.wlan.unwrap().1;
        let xml = match &m.wlan_xml {
            Some(x) => x.clone(),
            None => salted(PROFILE_XML, m.reads),
        };
        Ok(Some((xml, flags)))
    }
    fn wlan_delete(&mut self, _: Guid, _: &str) -> BResult<()> {
        self.write()?;
        let mut m = self.m();
        m.seen.wlan = None;
        m.wlan_failing = m.wlan_reads_fail;
        Ok(())
    }
    fn wlan_set(&mut self, _: Guid, xml: &str) -> BResult<()> {
        self.write()?;
        assert!(xml.contains("<keyMaterial>ENC"), "restored without its key");
        let mut m = self.m();
        if m.wlan_recreated_on_set {
            let users = edited_profile();
            m.seen.wlan = Some((wlan_profile_digest(users.as_bytes()), 0));
            m.wlan_xml = Some(users);
            return Err(BackendError::Os(183));
        }
        let stored = if m.wlan_rewrite_more {
            let x = xml.replace("<MSM>", "<autoSwitch>false</autoSwitch><MSM>");
            m.wlan_xml = Some(x.clone());
            x
        } else if m.wlan_rewrite {
            // Windows' own form: same profile, different bytes.
            let x = xml.replace("><", ">\n  <");
            m.wlan_xml = Some(x.clone());
            x
        } else {
            xml.to_string()
        };
        m.seen.wlan = Some((wlan_profile_digest(stored.as_bytes()), 0));
        m.wlan_failing = m.wlan_reads_fail;
        Ok(())
    }
}

impl Observe for FakeOs {
    type State = Seen;
    fn state(&self) -> Seen {
        self.m().seen.clone()
    }
    fn writes(&self) -> u32 {
        self.m().writes
    }
}

fn rig(os: &FakeOs) -> Handler {
    testkit::handler(|b| b.net = Box::new(RealNet(os.clone())))
}

fn rig_j(os: &FakeOs) -> (Handler, testkit::Journal) {
    testkit::journalled(|b| b.net = Box::new(RealNet(os.clone())))
}

fn applied(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("expected Applied, got {other:?}"),
    }
}

fn undo(id: u64) -> Request {
    Request::UndoMachineChange { journal_id: id }
}

fn profile_digest() -> [u8; 32] {
    wlan_profile_digest(PROFILE_XML.as_bytes())
}

const LEASE_GW: &str = "192.168.1.1";
const LEASE_ADDR: &str = "192.168.1.20";

fn machine() -> Seen {
    Seen {
        dns4: vec![],
        ipv4: Some(RawIpv4 {
            dhcp: true,
            manual: vec![],
            gateways: vec![v4(LEASE_GW)],
            connected: true,
            leased: true,
            lease_gateways: Some(vec![v4(LEASE_GW)]),
            routes: None,
            // Filled in by the fake's reads.
            lease_address: None,
            lease_value_address: None,
        }),
        problem: Some(DeviceState::Present(0)),
        category: Some(0),
        wlan: Some((profile_digest(), 0)),
    }
}

/// [`machine`] with a manually set IPv4 DNS server, which a static address
/// needs.
fn ipv4_machine() -> Seen {
    Seen {
        dns4: vec![RawDnsServer {
            addr: ip("192.0.2.53"),
            doh: None,
        }],
        ..machine()
    }
}

// ---------------------------------------------------------------- DNS

fn dns(servers: Vec<DnsServer>, expected: Vec<DnsServer>) -> Request {
    Request::SetDnsServers {
        adapter: A,
        family: IpFamily::V4,
        servers,
        expected_current: DnsConfig { servers: expected },
    }
}

fn wk(addr: &str, fallback_to_plain: bool) -> DnsServer {
    DnsServer {
        addr: ip(addr),
        doh: DohPreset::WellKnown { fallback_to_plain },
    }
}

#[test]
fn plain_dns_matrix() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let target = vec![DnsServer::plain(ip("192.0.2.53"))];
    let before = os.state();
    let after = Seen {
        dns4: vec![RawDnsServer {
            addr: ip("192.0.2.53"),
            doh: None,
        }],
        ..before.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        dns(target.clone(), vec![]),
        dns(target.clone(), vec![DnsServer::plain(ip("192.0.2.1"))]),
        Some(dns(
            vec![DnsServer {
                addr: ip("192.0.2.53"),
                doh: DohPreset::Other,
            }],
            vec![],
        )),
        before,
        after,
    );
}

#[test]
fn doh_preset_matrix() {
    let mut start = machine();
    start.dns4 = vec![RawDnsServer {
        addr: ip("1.1.1.1"),
        doh: None,
    }];
    let os = FakeOs::new(start.clone());
    let mut h = rig(&os);
    let target = vec![wk("1.1.1.1", true), wk("1.0.0.1", false)];
    let after = Seen {
        dns4: vec![
            RawDnsServer {
                addr: ip("1.1.1.1"),
                doh: Some((DOH_ENABLE_AUTO | DOH_FALLBACK_TO_UDP, String::new())),
            },
            RawDnsServer {
                addr: ip("1.0.0.1"),
                doh: Some((DOH_ENABLE_AUTO, String::new())),
            },
        ],
        ..start.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        dns(target.clone(), vec![DnsServer::plain(ip("1.1.1.1"))]),
        dns(target, vec![wk("1.1.1.1", false)]),
        None,
        start,
        after,
    );
}

#[test]
fn doh_reads_mirror_the_ui() {
    let s = |addr: &str, doh: Option<(u64, &str)>| RawDnsServer {
        addr: ip(addr),
        doh: doh.map(|(f, t)| (f, t.to_string())),
    };
    let wk = |fallback_to_plain| DohPreset::WellKnown { fallback_to_plain };
    assert_eq!(doh_preset(&s("1.1.1.1", None)), DohPreset::Off);
    // No enable flag is off, whatever template Windows keeps or echoes.
    for (flags, template) in [
        (0, ""),
        (DOH_FALLBACK_TO_UDP, ""),
        (DOH_FALLBACK_TO_UDP, "x"),
        (0, "https://doh.example.test/q"),
        (0, "https://cloudflare-dns.com/dns-query"),
    ] {
        assert_eq!(
            doh_preset(&s("1.1.1.1", Some((flags, template)))),
            DohPreset::Off,
            "{flags:#x} {template}"
        );
    }
    // Unknown bits are never read as off.
    assert_eq!(
        doh_preset(&s("1.1.1.1", Some((0x10, "")))),
        DohPreset::Other
    );
    // Unknown bits next to an enable flag too (DDR and the like).
    assert_eq!(
        doh_preset(&s("1.1.1.1", Some((DOH_ENABLE_AUTO | 0x10, "")))),
        DohPreset::Other
    );
    assert_eq!(
        doh_preset(&s("1.1.1.1", Some((DOH_ENABLE_AUTO, "")))),
        wk(false)
    );
    assert_eq!(
        doh_preset(&s(
            "8.8.8.8",
            Some((DOH_ENABLE_AUTO | DOH_FALLBACK_TO_UDP, ""))
        )),
        wk(true)
    );
    // An explicit template equal to the well-known one is the preset.
    assert_eq!(
        doh_preset(&s(
            "9.9.9.9",
            Some((DOH_ENABLE, "HTTPS://dns.quad9.net/dns-query"))
        )),
        wk(false)
    );
    // ENABLE without a template: not something the helper writes.
    assert_eq!(
        doh_preset(&s("9.9.9.9", Some((DOH_ENABLE, "")))),
        DohPreset::Other
    );
    // Automatic with someone else's template.
    assert_eq!(
        doh_preset(&s(
            "9.9.9.9",
            Some((DOH_ENABLE_AUTO, "https://doh.example.test/q"))
        )),
        DohPreset::Other
    );
    // Someone else's template, or the right template on the wrong server.
    assert_eq!(
        doh_preset(&s(
            "9.9.9.9",
            Some((DOH_ENABLE, "https://doh.example.test/q"))
        )),
        DohPreset::Other
    );
    assert_eq!(
        doh_preset(&s(
            "192.0.2.53",
            Some((DOH_ENABLE, "https://dns.google/dns-query"))
        )),
        DohPreset::Other
    );
}

/// Finding 4: DoH properties are sent only when DoH is involved (on now,
/// or asked for); otherwise the write is the plain server list.
#[test]
fn doh_is_written_only_when_involved() {
    let plain = DnsConfig {
        servers: vec![DnsServer::plain(ip("192.0.2.53"))],
    };
    assert_eq!(dns_write(&plain, false).unwrap().doh, None);
    // Turning DoH off writes flags 0 for the server.
    assert_eq!(dns_write(&plain, true).unwrap().doh, Some(vec![(0, 0)]));
    let on = DnsConfig {
        servers: vec![DnsServer::plain(ip("192.0.2.53")), wk("8.8.4.4", true)],
    };
    for doh_now in [false, true] {
        assert_eq!(
            dns_write(&on, doh_now).unwrap().doh,
            Some(vec![(0, 0), (1, DOH_ENABLE_AUTO | DOH_FALLBACK_TO_UDP)])
        );
    }
    let automatic = DnsConfig { servers: vec![] };
    assert_eq!(dns_write(&automatic, false).unwrap().doh, None);
}

/// Finding 4: a plain change on an adapter without DoH sends no DoH
/// property at all.
#[test]
fn plain_change_sends_no_doh_property() {
    let os = FakeOs::new(machine());
    os.m().keep_zero_doh = true;
    let mut h = rig(&os);
    applied(testkit::send(
        &mut h,
        dns(vec![DnsServer::plain(ip("192.0.2.53"))], vec![]),
    ));
    assert_eq!(os.state().dns4[0].doh, None, "no flags-0 property written");
    assert!(os.m().doh_table.is_empty());
}

/// Windows may keep "off" as a property with flags 0: it reads as off, so
/// turning DoH off commits and undoes normally.
#[test]
fn off_kept_as_a_zero_property_reads_off() {
    let mut start = machine();
    start.dns4 = vec![RawDnsServer {
        addr: ip("8.8.8.8"),
        doh: Some((DOH_ENABLE_AUTO, String::new())),
    }];
    let os = FakeOs::new(start);
    os.m()
        .doh_table
        .insert(ip("8.8.8.8"), (DOH_ENABLE_AUTO, String::new()));
    os.m().keep_zero_doh = true;
    let mut h = rig(&os);
    let id = applied(testkit::send(
        &mut h,
        dns(
            vec![DnsServer::plain(ip("8.8.8.8"))],
            vec![wk("8.8.8.8", false)],
        ),
    ));
    assert_eq!(os.state().dns4[0].doh, Some((0, String::new())));
    assert!(matches!(
        testkit::send(&mut h, undo(id)),
        Ok(Reply::Undone { .. })
    ));
    assert_eq!(
        os.state().dns4[0].doh,
        Some((DOH_ENABLE_AUTO, String::new()))
    );
}

/// Item 5: a DoH write Windows stores differently (here: a template left
/// behind) does not read back as planned, so the record is not committed.
#[test]
fn dns_write_that_reads_back_differently_is_unknown() {
    let os = FakeOs::new(machine());
    os.m().doh_leftover = Some("https://doh.example.test/q".into());
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(&mut h, dns(vec![wk("8.8.8.8", false)], vec![])),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    j.assert_last_unknown();
}

/// Finding 4: a plain write leaves a DoH entry Windows kept for the address
/// from an earlier configuration; the read-back catches it.
#[test]
fn leftover_doh_entry_after_a_plain_write_is_unknown() {
    let os = FakeOs::new(machine());
    os.m()
        .doh_table
        .insert(ip("8.8.8.8"), (DOH_ENABLE_AUTO, String::new()));
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(&mut h, dns(vec![DnsServer::plain(ip("8.8.8.8"))], vec![])),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    j.assert_last_unknown();
}

#[test]
fn unrecognised_doh_shapes_are_refused_before_journalling() {
    for doh in [
        (0x10, String::new()),
        (DOH_ENABLE_AUTO | 0x10, String::new()),
        (DOH_ENABLE, String::new()),
    ] {
        let mut start = machine();
        start.dns4 = vec![RawDnsServer {
            addr: ip("1.1.1.1"),
            doh: Some(doh),
        }];
        let os = FakeOs::new(start);
        let (mut h, j) = rig_j(&os);
        let other = DnsServer {
            addr: ip("1.1.1.1"),
            doh: DohPreset::Other,
        };
        testkit::refused_before_journal(
            &mut h,
            &j,
            &os,
            dns(vec![DnsServer::plain(ip("1.1.1.1"))], vec![other]),
        );
    }
}

#[test]
fn custom_template_is_refused() {
    let mut start = machine();
    start.dns4 = vec![RawDnsServer {
        addr: ip("192.0.2.53"),
        doh: Some((DOH_ENABLE, "https://doh.example.test/q".into())),
    }];
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    let other = DnsServer {
        addr: ip("192.0.2.53"),
        doh: DohPreset::Other,
    };
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        dns(vec![DnsServer::plain(ip("192.0.2.53"))], vec![other]),
    );
    assert_eq!(
        testkit::send(
            &mut h,
            dns(vec![DnsServer::plain(ip("192.0.2.53"))], vec![other])
        ),
        Err(HelperError::policy(CUSTOM_DOH))
    );
}

#[test]
fn preset_without_a_template_is_refused() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    testkit::fails_with(
        &mut h,
        &os,
        dns(vec![wk("192.0.2.53", false)], vec![]),
        HelperError::policy(NO_TEMPLATE),
    );
}

#[test]
fn dns_failure_is_mapped_and_aborted() {
    let os = FakeOs::new(machine());
    os.m().fail_at = Some((1, 5));
    let mut h = rig(&os);
    testkit::fails_with(
        &mut h,
        &os,
        dns(vec![DnsServer::plain(ip("192.0.2.53"))], vec![]),
        HelperError::Os {
            code: 5,
            record: op_proto::WriteRecord::Aborted { journal_id: 1 },
        },
    );
}

#[test]
fn unknown_adapter_is_not_found() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let req = Request::SetDnsServers {
        adapter: OTHER_ADAPTER,
        family: IpFamily::V4,
        servers: vec![],
        expected_current: DnsConfig { servers: vec![] },
    };
    testkit::fails_with(&mut h, &os, req, HelperError::not_found("adapter"));
}

#[test]
fn flush_is_done_and_unjournalled() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    assert_eq!(
        testkit::send(&mut h, Request::FlushDnsCache),
        Ok(Reply::Done)
    );
    assert_eq!(os.m().flushes, 1);
    os.m().fail_at = Some((2, 0x8004_1003));
    assert_eq!(
        testkit::send(&mut h, Request::FlushDnsCache),
        Err(HelperError::Os {
            code: 0x8004_1003,
            record: op_proto::WriteRecord::NotRecorded
        })
    );
}

// ---------------------------------------------------------------- IPv4

fn ipv4(config: Ipv4Config, expected: Ipv4Config) -> Request {
    Request::SetIpv4Config {
        adapter: A,
        config,
        expected_current: expected,
    }
}

fn stat(addr: &str, prefix_len: u8, gw: Option<&str>) -> Ipv4Config {
    Ipv4Config::Static {
        address: v4(addr),
        prefix_len,
        gateway: gw.map(v4),
    }
}

fn raw_static(addr: &str, prefix: u8, gw: Option<&str>) -> RawIpv4 {
    RawIpv4 {
        dhcp: false,
        manual: vec![(v4(addr), prefix)],
        gateways: gw.into_iter().map(v4).collect(),
        connected: true,
        ..Default::default()
    }
}

fn raw_dhcp() -> RawIpv4 {
    machine().ipv4.unwrap()
}

#[test]
fn ipv4_dhcp_to_static_matrix() {
    let os = FakeOs::new(ipv4_machine());
    let mut h = rig(&os);
    let before = os.state();
    let after = Seen {
        ipv4: Some(raw_static("192.168.1.50", 24, Some("192.168.1.1"))),
        ..before.clone()
    };
    let target = stat("192.168.1.50", 24, Some("192.168.1.1"));
    testkit::matrix(
        &mut h,
        &os,
        ipv4(target, Ipv4Config::Dhcp),
        ipv4(target, stat("192.168.1.9", 24, None)),
        Some(ipv4(stat("192.168.1.50", 33, None), Ipv4Config::Dhcp)),
        before,
        after,
    );
    let mask = v4("255.255.255.0");
    assert_eq!(
        os.m().steps,
        vec![
            // apply
            Ipv4Step::EnableStatic {
                address: v4("192.168.1.50"),
                mask
            },
            Ipv4Step::SetGateway(v4("192.168.1.1")),
            // undo: DHCP first, then the static gateway, whose active route
            // stays because the lease uses the same one
            Ipv4Step::EnableDhcp,
            Ipv4Step::ForgetGateway {
                gateway: v4("192.168.1.1"),
                active: false
            },
            // redo
            Ipv4Step::EnableStatic {
                address: v4("192.168.1.50"),
                mask
            },
            Ipv4Step::SetGateway(v4("192.168.1.1")),
        ]
    );
}

#[test]
fn ipv4_dropping_the_gateway_removes_its_route() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start.clone());
    let mut h = rig(&os);
    let after = Seen {
        ipv4: Some(raw_static("10.0.0.6", 16, None)),
        ..start.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        ipv4(
            stat("10.0.0.6", 16, None),
            stat("10.0.0.5", 8, Some("10.0.0.1")),
        ),
        ipv4(stat("10.0.0.6", 16, None), stat("10.0.0.5", 8, None)),
        None,
        start,
        after,
    );
    assert!(os.m().steps[..2].contains(&Ipv4Step::RemoveGateway(v4("10.0.0.1"))));
}

#[test]
fn ipv4_with_extra_addresses_is_refused() {
    let mut start = machine();
    let mut raw = raw_static("10.0.0.5", 8, Some("10.0.0.1"));
    raw.manual.push((v4("10.0.0.7"), 8));
    start.ipv4 = Some(raw);
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        ipv4(Ipv4Config::Dhcp, stat("10.0.0.5", 8, Some("10.0.0.1"))),
    );
}

#[test]
fn ipv4_partial_failure_rolls_back() {
    let os = FakeOs::new(ipv4_machine());
    let (mut h, j) = rig_j(&os);
    let before = os.state();
    // EnableStatic succeeds, SetGateway fails: the rollback restores DHCP.
    os.m().fail_at = Some((2, 71));
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(
                stat("192.168.1.50", 24, Some("192.168.1.1")),
                Ipv4Config::Dhcp
            )
        ),
        Err(HelperError::Os {
            code: 71,
            record: op_proto::WriteRecord::Aborted { journal_id: 1 }
        })
    );
    assert_eq!(os.state(), before);
    // The failed SetGateway is not recorded as a step.
    assert_eq!(
        os.m().steps[1..],
        [
            Ipv4Step::EnableDhcp,
            Ipv4Step::ForgetGateway {
                gateway: v4(LEASE_GW),
                active: false
            }
        ]
    );
    assert_eq!(
        j.last_state(),
        Some(crate::journal::RecordState::Aborted { os_code: 71 })
    );
}

/// Item 2: the first step can fail after half-applying; it is rolled back
/// too.
#[test]
fn ipv4_half_applied_first_step_is_rolled_back() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    let before = os.state();
    os.m().half_apply = true;
    os.m().fail_at = Some((1, 71));
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(
                stat("10.0.0.6", 8, Some("10.0.0.1")),
                stat("10.0.0.5", 8, Some("10.0.0.1"))
            )
        ),
        Err(HelperError::Os {
            code: 71,
            record: op_proto::WriteRecord::Aborted { journal_id: 1 }
        })
    );
    assert_eq!(os.state(), before);
    assert_eq!(
        j.last_state(),
        Some(crate::journal::RecordState::Aborted { os_code: 71 })
    );
}

/// Item 2: a rollback that fails is reported, and the record says the
/// state is unknown.
#[test]
fn ipv4_failed_rollback_is_reported_as_unknown() {
    let os = FakeOs::new(ipv4_machine());
    let (mut h, j) = rig_j(&os);
    let before = os.state();
    os.m().fail_at = Some((2, 71)); // SetGateway
    os.m().fail_also = Some((2, 5)); // the rollback's EnableDhcp
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(
                stat("192.168.1.50", 24, Some("192.168.1.1")),
                Ipv4Config::Dhcp
            )
        ),
        Err(HelperError::Os {
            code: ERROR_ROLLBACK_FAILED,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_ne!(os.state(), before);
    j.assert_last_unknown();
}

/// Item 1: a static address with no manual DNS server would strand DNS.
#[test]
fn static_without_manual_dns_is_refused_before_journalling() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        ipv4(stat("192.168.1.50", 24, None), Ipv4Config::Dhcp),
    );
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(stat("192.168.1.50", 24, None), Ipv4Config::Dhcp)
        ),
        Err(HelperError::policy(IPV4_NO_DNS))
    );
}

/// Item 3: a disconnected adapter has no address and reads as DHCP
/// whatever it is configured as.
#[test]
fn disconnected_adapter_is_refused_before_journalling() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(RawIpv4 {
        dhcp: false,
        manual: vec![],
        gateways: vec![],
        connected: false,
        ..Default::default()
    });
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    for target in [Ipv4Config::Dhcp, stat("10.0.0.6", 8, None)] {
        testkit::refused_before_journal(&mut h, &j, &os, ipv4(target, Ipv4Config::Dhcp));
    }
}

#[test]
fn ipv4_reads_and_plans() {
    assert_eq!(mask(24), v4("255.255.255.0"));
    assert_eq!(mask(32), v4("255.255.255.255"));
    assert_eq!(mask(1), v4("128.0.0.0"));
    let dhcp = raw_dhcp();
    let cfg = |c| Ok(Ipv4State::Config(c));
    assert_eq!(ipv4_config(&dhcp), Ipv4Config::Dhcp);
    assert_eq!(ipv4_state(&dhcp), cfg(Ipv4Config::Dhcp));
    let st = raw_static("192.0.2.5", 24, Some("192.0.2.1"));
    assert_eq!(ipv4_config(&st), stat("192.0.2.5", 24, Some("192.0.2.1")));
    assert_eq!(
        ipv4_state(&st),
        cfg(stat("192.0.2.5", 24, Some("192.0.2.1")))
    );
    // Finding 1: DHCP off with no address reads as DHCP to the UI but is
    // its own state for records.
    let none = RawIpv4 {
        connected: true,
        ..Default::default()
    };
    assert_eq!(ipv4_config(&none), Ipv4Config::Dhcp);
    assert_eq!(ipv4_state(&none), Ok(Ipv4State::Incomplete));
    // Disconnected: nothing can be read reliably.
    assert_eq!(
        ipv4_state(&RawIpv4::default()),
        Err(BackendError::Refused(IPV4_DISCONNECTED))
    );
    // DHCP with a manual address: refused (the helper never leaves it).
    let mut alias = raw_dhcp();
    alias.manual.push((v4("10.0.0.5"), 8));
    assert_eq!(
        ipv4_state(&alias),
        Err(BackendError::Refused(IPV4_DHCP_MANUAL))
    );
    // N1, N2: a configured route left beside the lease is incomplete (and
    // repairable); "cannot tell" claims nothing.
    let route = |g: &str, dhcp_origin, immortal| RawRoute {
        gateway: v4(g),
        dhcp_origin,
        immortal,
    };
    let with = |routes: Option<Vec<RawRoute>>, lease: Option<&[&str]>, leased| RawIpv4 {
        leased,
        lease_address: leased.then(|| v4(LEASE_ADDR)),
        lease_gateways: lease.map(|l| l.iter().map(|g| v4(g)).collect()),
        lease_value_address: lease.map(|_| v4(LEASE_ADDR)),
        gateways: routes.iter().flatten().map(|r| r.gateway).collect(),
        routes,
        ..raw_dhcp()
    };
    let leftover = Some(vec![
        route("10.0.0.1", false, true),
        route(LEASE_GW, true, false),
    ]);
    let incomplete = Ok(Ipv4State::Incomplete);
    let dhcp_ok = cfg(Ipv4Config::Dhcp);
    // A lease route (DHCP origin) shows which gateway is the lease's.
    assert_eq!(ipv4_state(&with(leftover.clone(), None, true)), incomplete);
    assert_eq!(
        static_leftovers(&with(leftover.clone(), None, true)),
        vec![v4("10.0.0.1")]
    );
    // `DhcpDefaultGateway` naming the configured route's gateway: the lease's.
    assert_eq!(
        ipv4_state(&with(leftover.clone(), Some(&["10.0.0.1"]), true)),
        dhcp_ok
    );
    // Origin hidden and no `DhcpDefaultGateway`: cannot tell, no claim.
    let hidden = Some(vec![
        route("10.0.0.1", false, true),
        route(LEASE_GW, false, false),
    ]);
    assert_eq!(ipv4_state(&with(hidden.clone(), None, true)), dhcp_ok);
    // ... but with the value present and current, the other route is
    // claimed.
    assert_eq!(
        ipv4_state(&with(hidden.clone(), Some(&[LEASE_GW]), true)),
        incomplete
    );
    // A value left from another lease is not trusted: no claim.
    let mut stale = with(hidden.clone(), Some(&["10.0.0.1"]), true);
    stale.lease_value_address = Some(v4("172.16.0.9"));
    assert_eq!(ipv4_state(&stale), dhcp_ok);
    stale.lease_gateways = Some(vec![v4("10.0.0.99")]);
    assert_eq!(ipv4_state(&stale), dhcp_ok);
    // A route with a lifetime is never claimed, whatever the value says.
    let lived = Some(vec![route("10.0.0.9", false, false)]);
    assert_eq!(ipv4_state(&with(lived, Some(&[LEASE_GW]), true)), dhcp_ok);
    // No route table: no claim.
    assert_eq!(ipv4_state(&with(None, Some(&[LEASE_GW]), true)), dhcp_ok);
    // Before any lease a configured route cannot be the lease's, whatever a
    // stale value says.
    let only = Some(vec![route("10.0.0.1", false, true)]);
    assert_eq!(
        ipv4_state(&with(only.clone(), Some(&["10.0.0.1"]), false)),
        incomplete
    );
    // The clean-up plan on DHCP forgets only the configured leftovers.
    assert_eq!(
        ipv4_plan(&with(leftover, None, true), &Ipv4Config::Dhcp),
        vec![Ipv4Step::ForgetGateway {
            gateway: v4("10.0.0.1"),
            active: false
        }]
    );
    // Several addresses: complex.
    let mut two = st.clone();
    two.manual.push((v4("192.0.2.6"), 24));
    assert_eq!(ipv4_state(&two), Err(BackendError::Refused(IPV4_COMPLEX)));
    // DHCP to DHCP needs no step.
    assert!(ipv4_plan(&dhcp, &Ipv4Config::Dhcp).is_empty());
    // Static to DHCP: DHCP first, then the old gateway.
    assert_eq!(
        ipv4_plan(&st, &Ipv4Config::Dhcp),
        vec![
            Ipv4Step::EnableDhcp,
            Ipv4Step::ForgetGateway {
                gateway: v4("192.0.2.1"),
                active: false
            }
        ]
    );
}

// ---------------------------------------------------------------- adapters

fn enable(enabled: bool, expected_current: bool) -> Request {
    Request::SetAdapterEnabled {
        adapter: A,
        enabled,
        expected_current,
    }
}

#[test]
fn adapter_enable_matrix() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let before = os.state();
    let after = Seen {
        problem: Some(DeviceState::Present(22)),
        ..before.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        enable(false, true),
        enable(false, false),
        None,
        before,
        after,
    );
}

#[test]
fn adapter_with_another_problem_counts_as_enabled() {
    let mut start = machine();
    start.problem = Some(DeviceState::Present(10));
    let os = FakeOs::new(start);
    let mut h = rig(&os);
    assert!(matches!(
        testkit::send(&mut h, enable(false, true)),
        Ok(Reply::Applied { .. })
    ));
}

/// Item 3: an unplugged device has no problem code and reads as enabled;
/// changing it is refused rather than journalled.
#[test]
fn absent_device_is_refused_before_journalling() {
    let mut start = machine();
    start.problem = Some(DeviceState::NotPresent);
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(&mut h, &j, &os, enable(false, true));
    testkit::refused_before_journal(&mut h, &j, &os, enable(true, true));
}

#[test]
fn unknown_device_is_not_found() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let req = Request::SetAdapterEnabled {
        adapter: OTHER_ADAPTER,
        enabled: false,
        expected_current: true,
    };
    testkit::fails_with(&mut h, &os, req, HelperError::not_found("adapter"));
}

// ---------------------------------------------------------------- category

fn category(c: NetworkCategory, expected: NetworkCategory) -> Request {
    Request::SetNetworkCategory {
        network: N,
        category: c,
        expected_current: expected,
    }
}

#[test]
fn category_matrix() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let before = os.state();
    let after = Seen {
        category: Some(1),
        ..before.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        category(NetworkCategory::Private, NetworkCategory::Public),
        category(NetworkCategory::Private, NetworkCategory::Private),
        Some(category(
            NetworkCategory::DomainAuthenticated,
            NetworkCategory::Public,
        )),
        before,
        after,
    );
}

#[test]
fn domain_network_is_refused() {
    let mut start = machine();
    start.category = Some(2);
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        category(
            NetworkCategory::Private,
            NetworkCategory::DomainAuthenticated,
        ),
    );
}

/// Item 3: a write Windows accepts but that does not take is not committed.
/// It is unknown rather than aborted: it may still land later.
#[test]
fn write_that_does_not_take_is_unknown() {
    let os = FakeOs::new(machine());
    os.m().category_lands_as = Some(0); // stays Public
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(
            &mut h,
            category(NetworkCategory::Private, NetworkCategory::Public)
        ),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    j.assert_last_unknown();
}

/// Item 3: a write that lands somewhere else is unknown, never committed.
#[test]
fn write_that_lands_elsewhere_is_unknown() {
    let os = FakeOs::new(machine());
    os.m().category_lands_as = Some(2);
    let (mut h, j) = rig_j(&os);
    assert!(
        testkit::send(
            &mut h,
            category(NetworkCategory::Private, NetworkCategory::Public)
        )
        .is_err()
    );
    j.assert_last_unknown();
}

#[test]
fn unknown_network_is_not_found() {
    let mut start = machine();
    start.category = None;
    let os = FakeOs::new(start);
    let mut h = rig(&os);
    testkit::fails_with(
        &mut h,
        &os,
        category(NetworkCategory::Private, NetworkCategory::Public),
        HelperError::not_found("network"),
    );
}

// ---------------------------------------------------------------- Wi-Fi

fn delete(digest: [u8; 32], name: &str) -> Request {
    Request::DeleteWlanProfile {
        interface: I,
        profile: WlanProfileName(name.into()),
        expected_profile_digest: digest,
    }
}

#[test]
fn wlan_delete_matrix_survives_re_encrypted_keys() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let before = os.state();
    let after = Seen {
        wlan: None,
        ..before.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        delete(profile_digest(), PROFILE),
        delete([7; 32], PROFILE),
        Some(delete(profile_digest(), "bad\u{1}name")),
        before,
        after,
    );
}

#[test]
fn managed_profiles_are_refused_before_journalling() {
    let mut start = machine();
    start.wlan = Some((profile_digest(), super::super::ffi::wlan::WLAN_PROFILE_USER));
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(&mut h, &j, &os, delete(profile_digest(), PROFILE));
}

/// Item 6: the profile is read once, and a copy that is empty or does not
/// name the profile is not a usable undo: nothing is deleted.
#[test]
fn unusable_wlan_copy_is_refused_before_journalling() {
    for bad in ["", "<WLANProfile><name>Invented Bar</name></WLANProfile>"] {
        let os = FakeOs::new(machine());
        os.m().wlan_xml = Some(bad.into());
        let (mut h, j) = rig_j(&os);
        testkit::refused_before_journal(
            &mut h,
            &j,
            &os,
            delete(wlan_profile_digest(bad.as_bytes()), PROFILE),
        );
        assert_eq!(os.m().reads, 1, "read once");
    }
}

#[test]
fn wlan_delete_reads_the_profile_once() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    assert_eq!(os.m().reads, 1);
    // The saved copy is the one read (key included).
    let saved = j.payload(id).unwrap();
    assert_eq!(saved, salted(PROFILE_XML, 1).into_bytes());
}

/// Item 6: a saved copy that no longer matches the record's digest is not
/// restored, as with the hosts file.
#[test]
fn tampered_wlan_copy_is_not_restored() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    let changed = PROFILE_XML.replace("<MSM>", "<MSM><connectionMode>auto</connectionMode>");
    j.replace_payload(id, changed.into_bytes());
    let w = os.writes();
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::journal_unavailable())
    );
    assert_eq!(os.writes(), w);
    assert_eq!(os.state().wlan, None);
}

#[test]
fn absent_profile_is_not_found() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    testkit::fails_with(
        &mut h,
        &os,
        delete(profile_digest(), "Another Invented Net"),
        HelperError::not_found("item"),
    );
}

#[test]
fn profile_digest_ignores_only_the_key() {
    let a = salted(PROFILE_XML, 1);
    let b = salted(PROFILE_XML, 2);
    assert_ne!(a, b);
    assert_eq!(
        wlan_profile_digest(a.as_bytes()),
        wlan_profile_digest(b.as_bytes())
    );
    let renamed = a.replace("Invented Cafe", "Invented Bar");
    assert_ne!(
        wlan_profile_digest(a.as_bytes()),
        wlan_profile_digest(renamed.as_bytes())
    );
    // A profile without a key hashes as it is.
    let open = b"<WLANProfile><name>Open</name></WLANProfile>";
    assert_eq!(wlan_profile_digest(open), op_proto::win::sha256(open));
}

// ---------------------------------------------------------------- added cases

#[test]
fn ipv4_dhcp_to_static_without_gateway_drops_the_lease_route() {
    let os = FakeOs::new(ipv4_machine());
    let mut h = rig(&os);
    let before = os.state();
    let after = Seen {
        ipv4: Some(raw_static("192.168.1.50", 24, None)),
        ..before.clone()
    };
    let target = stat("192.168.1.50", 24, None);
    testkit::matrix(
        &mut h,
        &os,
        ipv4(target, Ipv4Config::Dhcp),
        ipv4(target, target),
        None,
        before,
        after,
    );
}

#[test]
fn ipv4_gateway_change_leaves_one_gateway() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start.clone());
    let mut h = rig(&os);
    let after = Seen {
        ipv4: Some(raw_static("10.0.0.5", 8, Some("10.0.0.254"))),
        ..start.clone()
    };
    testkit::matrix(
        &mut h,
        &os,
        ipv4(
            stat("10.0.0.5", 8, Some("10.0.0.254")),
            stat("10.0.0.5", 8, Some("10.0.0.1")),
        ),
        ipv4(stat("10.0.0.5", 8, Some("10.0.0.254")), Ipv4Config::Dhcp),
        None,
        start,
        after,
    );
    assert_eq!(
        os.m().steps[..3],
        [
            Ipv4Step::EnableStatic {
                address: v4("10.0.0.5"),
                mask: v4("255.0.0.0")
            },
            Ipv4Step::RemoveGateway(v4("10.0.0.1")),
            Ipv4Step::SetGateway(v4("10.0.0.254")),
        ]
    );
}

#[test]
fn restart_needed_is_reported_not_committed() {
    let os = FakeOs::new(ipv4_machine());
    os.m().restart = true;
    let mut h = rig(&os);
    assert_eq!(
        testkit::send(&mut h, enable(false, true)),
        Err(HelperError::Os {
            code: 3010,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 }
        })
    );
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(stat("192.168.1.50", 24, None), Ipv4Config::Dhcp)
        ),
        Err(HelperError::Os {
            code: 3010,
            record: op_proto::WriteRecord::Unknown { journal_id: 2 }
        })
    );
}

#[test]
fn unlisted_automatic_doh_is_refused() {
    let mut start = machine();
    start.dns4 = vec![RawDnsServer {
        addr: ip("192.0.2.53"),
        doh: Some((DOH_ENABLE_AUTO, String::new())),
    }];
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        dns(
            vec![DnsServer::plain(ip("192.0.2.53"))],
            vec![wk("192.0.2.53", false)],
        ),
    );
}

#[test]
fn write_failures_are_mapped_for_every_request() {
    let cases = [
        enable(false, true),
        category(NetworkCategory::Private, NetworkCategory::Public),
        delete(profile_digest(), PROFILE),
        ipv4(stat("192.168.1.50", 24, None), Ipv4Config::Dhcp),
    ];
    for req in cases {
        let os = FakeOs::new(ipv4_machine());
        os.m().fail_at = Some((1, 1314));
        let mut h = rig(&os);
        testkit::fails_with(
            &mut h,
            &os,
            req,
            HelperError::Os {
                code: 1314,
                record: op_proto::WriteRecord::Aborted { journal_id: 1 },
            },
        );
    }
}

#[test]
fn failed_wlan_restore_leaves_the_profile_absent() {
    let os = FakeOs::new(machine());
    let mut h = rig(&os);
    let id = match testkit::send(&mut h, delete(profile_digest(), PROFILE)) {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("{other:?}"),
    };
    os.m().fail_at = Some((2, 1206));
    assert_eq!(
        testkit::send(&mut h, Request::UndoMachineChange { journal_id: id }),
        Err(HelperError::Os {
            code: 1206,
            record: op_proto::WriteRecord::Aborted { journal_id: 2 }
        })
    );
    assert_eq!(os.state().wlan, None);
}

// ---------------------------------------------------------------- round 3

use crate::journal::{Reconciled, RecordState};
use op_proto::Snapshot;

fn last_id(j: &testkit::Journal) -> u64 {
    j.records().last().unwrap().id
}

fn state_of(j: &testkit::Journal, id: u64) -> RecordState {
    j.records().into_iter().find(|r| r.id == id).unwrap().state
}

fn unknown() -> Option<RecordState> {
    Some(RecordState::Reconciled(Reconciled::Unknown))
}

/// Finding 1, the reviewer's scenario: DHCP to static, `EnableStatic`
/// half-applies (DHCP off, no address) and fails, and the rollback's
/// `EnableDhcp` fails too. The adapter is not "as before": the record is
/// unknown, the reply says the rollback failed, and a stale check sees no
/// configuration (`Absent`) rather than DHCP.
#[test]
fn unconfigured_after_failed_rollback_is_unknown_not_aborted() {
    let os = FakeOs::new(ipv4_machine());
    os.m().half_apply = true;
    os.m().strip_on_fail = true;
    os.m().fail_at = Some((1, 71)); // EnableStatic
    os.m().fail_also = Some((1, 5)); // the rollback's EnableDhcp
    let (mut h, j) = rig_j(&os);
    let target = stat("192.168.1.50", 24, Some("192.168.1.1"));
    assert_eq!(
        testkit::send(&mut h, ipv4(target, Ipv4Config::Dhcp)),
        Err(HelperError::Os {
            code: ERROR_ROLLBACK_FAILED,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_eq!(j.last_state(), unknown());
    let ip = os.state().ipv4.unwrap();
    assert!(!ip.dhcp && ip.manual.is_empty());
    // A request expecting the static target is told what is there.
    assert_eq!(
        testkit::send(&mut h, ipv4(Ipv4Config::Dhcp, target)),
        Err(HelperError::Conflict {
            actual: Snapshot::Absent
        })
    );
    // Undo of the failed change cannot settle it: neither before nor after.
    let id = last_id(&j);
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::Conflict {
            actual: Snapshot::Absent
        })
    );
}

/// Finding 1: the way out. The UI reads the unconfigured adapter as DHCP
/// (op-win), so its request expects DHCP; the helper accepts it as a
/// repair, records the honest `before` (`Absent`), and refuses to undo the
/// repair back into the broken state.
#[test]
fn unconfigured_adapter_can_be_repaired_to_dhcp_or_static() {
    for target in [Ipv4Config::Dhcp, stat("192.168.1.50", 24, Some(LEASE_GW))] {
        let mut start = ipv4_machine();
        start.ipv4 = Some(RawIpv4 {
            connected: true,
            ..Default::default()
        });
        let os = FakeOs::new(start);
        let (mut h, j) = rig_j(&os);
        let id = applied(testkit::send(&mut h, ipv4(target, Ipv4Config::Dhcp)));
        assert_eq!(j.last_state(), Some(RecordState::Committed));
        let rec = j.records().pop().unwrap();
        assert_eq!(rec.entry.before, Snapshot::Absent);
        assert_eq!(rec.entry.after, Snapshot::Ipv4(target));
        assert_eq!(
            testkit::send(&mut h, undo(id)),
            Err(HelperError::policy(crate::handler::REPAIR_NOT_UNDONE))
        );
        assert!(matches!(
            NetBackend::ipv4_state(&RealNet(os.clone()), A),
            Ok(Some(Ipv4State::Config(c))) if c == target
        ));
    }
}

/// Finding 1: the read-back compares the whole configuration. DHCP back on
/// with the static gateway still routed (no lease yet) is not "DHCP".
#[test]
fn dhcp_with_a_leftover_static_gateway_is_not_committed() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start);
    os.m().lease_delay = Some(u32::MAX);
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(Ipv4Config::Dhcp, stat("10.0.0.5", 8, Some("10.0.0.1")))
        ),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_eq!(j.last_state(), unknown());
    // Finding 5: with no lease yet, the static gateway's active route is
    // not deleted (it might be the lease's own).
    assert!(os.state().ipv4.unwrap().gateways.contains(&v4("10.0.0.1")));
}

/// Finding 2: "restart required" is never `Aborted`, even when nothing has
/// changed yet: Windows applies it at the next boot.
#[test]
fn restart_required_is_unknown_even_when_unchanged() {
    let os = FakeOs::new(ipv4_machine());
    os.m().restart = true;
    os.m().restart_defers = true;
    let (mut h, j) = rig_j(&os);
    let before = os.state();
    assert_eq!(
        testkit::send(&mut h, enable(false, true)),
        Err(HelperError::Os {
            code: op_proto::os_code::RESTART_REQUIRED,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_eq!(os.state(), before);
    assert_eq!(j.last_state(), unknown());
}

/// Finding 3: a write that shows up a little late commits.
#[test]
fn late_read_back_within_the_retry_commits() {
    let os = FakeOs::new(machine());
    os.m().category_lag = 3;
    let (mut h, j) = rig_j(&os);
    applied(testkit::send(
        &mut h,
        category(NetworkCategory::Private, NetworkCategory::Public),
    ));
    assert_eq!(j.last_state(), Some(RecordState::Committed));
}

/// Finding 3: a write that shows up only after the retry is unknown, and a
/// later undo settles the record from what is live and undoes it.
#[test]
fn unknown_record_that_did_land_is_settled_and_undone() {
    let os = FakeOs::new(machine());
    os.m().category_lag = 20;
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(
            &mut h,
            category(NetworkCategory::Private, NetworkCategory::Public)
        ),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    let id = last_id(&j);
    assert_eq!(j.last_state(), unknown());
    os.m().category_lag = 0;
    assert!(matches!(
        testkit::send(&mut h, undo(id)),
        Ok(Reply::Undone { .. })
    ));
    assert_eq!(os.state().category, Some(0));
    assert_eq!(
        state_of(&j, id),
        RecordState::Reconciled(Reconciled::Committed)
    );
}

/// Finding 3 with finding 2: an unknown record whose change has not shown
/// is not settled as aborted (it may still land); undo says so, writes
/// nothing, and the record stays unknown.
#[test]
fn unknown_record_still_reading_as_before_stays_unknown() {
    let os = FakeOs::new(machine());
    os.m().category_lands_as = Some(0);
    let (mut h, j) = rig_j(&os);
    let _ = testkit::send(
        &mut h,
        category(NetworkCategory::Private, NetworkCategory::Public),
    );
    let id = last_id(&j);
    let writes = os.writes();
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy(crate::handler::NOT_YET))
    );
    assert_eq!(os.writes(), writes);
    assert_eq!(
        state_of(&j, id),
        RecordState::Reconciled(Reconciled::Unknown)
    );
}

/// Finding 2 end to end: "restart required" with nothing changed yet. Undo
/// is refused and the record stays unknown; once the change shows (after
/// the restart), undo settles it and undoes it.
#[test]
fn restart_required_change_can_be_undone_once_it_lands() {
    let os = FakeOs::new(machine());
    os.m().restart = true;
    os.m().restart_defers = true;
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(&mut h, enable(false, true)),
        Err(HelperError::Os {
            code: 3010,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 }
        })
    );
    let id = last_id(&j);
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy(crate::handler::NOT_YET))
    );
    assert_eq!(j.last_state(), unknown());
    // The restart: the disable takes effect.
    {
        let mut m = os.m();
        m.seen.problem = Some(DeviceState::Present(22));
        m.restart = false;
        m.restart_defers = false;
    }
    assert!(matches!(
        testkit::send(&mut h, undo(id)),
        Ok(Reply::Undone { .. })
    ));
    assert_eq!(os.state().problem, Some(DeviceState::Present(0)));
    assert_eq!(
        state_of(&j, id),
        RecordState::Reconciled(Reconciled::Committed)
    );
}

/// Finding 5: the static gateway's active route goes once the lease has
/// arrived (here on the third read) and uses another gateway.
#[test]
fn static_gateway_goes_once_a_different_lease_arrives() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start);
    os.m().lease_delay = Some(2);
    let (mut h, j) = rig_j(&os);
    applied(testkit::send(
        &mut h,
        ipv4(Ipv4Config::Dhcp, stat("10.0.0.5", 8, Some("10.0.0.1"))),
    ));
    assert_eq!(j.last_state(), Some(RecordState::Committed));
    assert_eq!(os.state().ipv4.unwrap().gateways, vec![v4(LEASE_GW)]);
    assert!(os.m().steps.contains(&Ipv4Step::ForgetGateway {
        gateway: v4("10.0.0.1"),
        active: true
    }));
}

/// Finding 5: a stale `DhcpDefaultGateway` naming the static gateway does
/// not count while no lease is there; the decision waits for the lease.
#[test]
fn stale_lease_gateway_is_not_trusted() {
    for (delay, committed) in [(3, true), (u32::MAX, false)] {
        let mut start = ipv4_machine();
        start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
        let os = FakeOs::new(start);
        os.m().lease_delay = Some(delay);
        os.m().stale_lease_gateways = vec![v4("10.0.0.1")];
        let (mut h, j) = rig_j(&os);
        let r = testkit::send(
            &mut h,
            ipv4(Ipv4Config::Dhcp, stat("10.0.0.5", 8, Some("10.0.0.1"))),
        );
        assert_eq!(r.is_ok(), committed, "{delay}");
        assert_eq!(j.last_state().unwrap().is_applied(), committed);
        // With no lease the route is kept, never judged by the stale value.
        assert_eq!(
            os.m().steps.last(),
            Some(&Ipv4Step::ForgetGateway {
                gateway: v4("10.0.0.1"),
                active: committed
            })
        );
    }
}

/// Finding 8 through the handler: a profile whose root name is another one
/// (the requested name only as an SSID) is not saved as this profile's
/// copy; the delete is refused before anything is journalled.
#[test]
fn copy_named_only_by_its_ssid_is_refused_before_journalling() {
    let os = FakeOs::new(machine());
    os.m().wlan_xml = Some(
        "<WLANProfile><name>Somewhere Else</name><SSIDConfig><SSID>\
         <name>Invented Cafe</name></SSID></SSIDConfig><MSM><security>\
         <sharedKey><keyMaterial>ENC1</keyMaterial></sharedKey></security>\
         </MSM></WLANProfile>"
            .into(),
    );
    let digest = wlan_profile_digest(os.m().wlan_xml.clone().unwrap().as_bytes());
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(&mut h, &j, &os, delete(digest, PROFILE));
}

/// Finding 3, the reviewer's worst case: a Wi-Fi delete whose read-backs
/// all fail is unknown, but its saved copy is kept, and a later undo
/// settles it and puts the profile back.
#[test]
fn wifi_delete_with_failing_read_back_can_still_be_undone() {
    let os = FakeOs::new(machine());
    os.m().wlan_reads_fail = 5;
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        testkit::send(&mut h, delete(profile_digest(), PROFILE)),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    let id = last_id(&j);
    assert_eq!(j.last_state(), unknown());
    assert_eq!(os.state().wlan, None);
    os.m().wlan_reads_fail = 0;
    assert!(matches!(
        testkit::send(&mut h, undo(id)),
        Ok(Reply::Undone { .. })
    ));
    assert!(os.state().wlan.is_some());
}

/// Finding 3: Windows may store a restored profile in its own form. The
/// restore is confirmed by the profile being there, not by its bytes, and
/// the restored profile can be deleted again.
#[test]
fn wifi_restore_in_windows_own_form_commits_and_redoes() {
    let os = FakeOs::new(machine());
    os.m().wlan_rewrite = true;
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    let undo_id = match testkit::send(&mut h, undo(id)) {
        Ok(Reply::Undone { journal_id, .. }) => journal_id,
        other => panic!("expected Undone, got {other:?}"),
    };
    assert_eq!(j.last_state(), Some(RecordState::Committed));
    // Different bytes, same digest: the formatting does not count.
    assert_ne!(os.m().wlan_xml.as_deref(), Some(PROFILE_XML));
    assert_eq!(os.state().wlan.unwrap().0, profile_digest());
    // Redo: undo the restore, deleting the profile again.
    assert!(matches!(
        testkit::send(&mut h, undo(undo_id)),
        Ok(Reply::Undone { .. })
    ));
    assert_eq!(os.state().wlan, None);
}

/// Finding 6: the static-DNS check reads the registry's own `NameServer`:
/// servers that only DHCP supplied do not count, even when the DNS read
/// lists them.
#[test]
fn dhcp_supplied_dns_does_not_count_as_static() {
    let os = FakeOs::new(ipv4_machine());
    os.m().static_dns = Some(vec![]);
    let (mut h, j) = rig_j(&os);
    testkit::refused_before_journal(
        &mut h,
        &j,
        &os,
        ipv4(stat("192.168.1.50", 24, None), Ipv4Config::Dhcp),
    );
}

// ---------------------------------------------------------------- round 4

/// N1: a lease slower than the wait leaves the static gateway's route.
/// That is not a dead end: the adapter reads as incomplete (`Absent`), and
/// the next request expecting DHCP (what the UI shows) finishes the
/// clean-up; the earlier change can then be settled and undone.
#[test]
fn slow_lease_leftover_is_cleaned_up_by_the_next_request() {
    let mut start = ipv4_machine();
    start.ipv4 = Some(raw_static("10.0.0.5", 8, Some("10.0.0.1")));
    let os = FakeOs::new(start);
    os.m().lease_delay = Some(u32::MAX);
    let (mut h, j) = rig_j(&os);
    let old = stat("10.0.0.5", 8, Some("10.0.0.1"));
    assert_eq!(
        testkit::send(&mut h, ipv4(Ipv4Config::Dhcp, old)),
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    let first = last_id(&j);
    // The lease arrives later, with another gateway.
    os.m().lease_countdown = Some(0);
    assert_eq!(
        testkit::send(&mut h, undo(first)),
        Err(HelperError::Conflict {
            actual: Snapshot::Absent
        })
    );
    applied(testkit::send(
        &mut h,
        ipv4(Ipv4Config::Dhcp, Ipv4Config::Dhcp),
    ));
    assert_eq!(os.state().ipv4.unwrap().gateways, vec![v4(LEASE_GW)]);
    assert_eq!(
        os.m().steps.last(),
        Some(&Ipv4Step::ForgetGateway {
            gateway: v4("10.0.0.1"),
            active: true
        })
    );
    // The first change has now landed in full: undo settles and reverts it.
    assert!(matches!(
        testkit::send(&mut h, undo(first)),
        Ok(Reply::Undone { .. })
    ));
    assert!(ipv4_is(&os.state().ipv4.unwrap(), &old));
}

/// N2: an ordinary DHCP adapter reads as plain DHCP, and changes on it
/// commit both ways, whether `DhcpDefaultGateway` is there, absent or left
/// from another lease, whatever origin the lease route reports, and when
/// the route table cannot be read.
#[test]
fn dhcp_adapter_without_lease_data_reads_as_dhcp() {
    for (no_value, stale, visible, unreadable) in [
        (false, false, false, false),
        (true, false, false, false),
        (false, true, false, false),
        (true, false, true, false),
        (true, false, false, true),
    ] {
        let os = FakeOs::new(ipv4_machine());
        {
            let mut m = os.m();
            m.no_lease_value = no_value;
            m.stale_lease_value = stale;
            m.origin_visible = visible;
            m.routes_unreadable = unreadable;
        }
        assert_eq!(
            NetBackend::ipv4_state(&RealNet(os.clone()), A),
            Ok(Some(Ipv4State::Config(Ipv4Config::Dhcp)))
        );
        let (mut h, j) = rig_j(&os);
        let id = applied(testkit::send(
            &mut h,
            ipv4(stat("192.168.1.50", 24, Some(LEASE_GW)), Ipv4Config::Dhcp),
        ));
        assert!(matches!(
            testkit::send(&mut h, undo(id)),
            Ok(Reply::Undone { .. })
        ));
        assert_eq!(j.last_state(), Some(RecordState::Committed));
    }
}

/// N3: an undo whose outcome is unknown counts as pending. A second undo of
/// the same change is refused and writes nothing; once the first undo has
/// landed, asking again settles it and reports the change as undone; History
/// has one undo.
#[test]
fn unknown_undo_is_not_applied_twice() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, enable(false, true)));
    {
        let mut m = os.m();
        m.restart = true;
        m.restart_defers = true;
    }
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::Os {
            code: 3010,
            record: op_proto::WriteRecord::Unknown { journal_id: 2 }
        })
    );
    let first_undo = last_id(&j);
    let writes = os.writes();
    let records = j.len();
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy(crate::handler::UNDO_NOT_YET))
    );
    assert_eq!((os.writes(), j.len()), (writes, records));
    // The restart: the enable takes effect.
    {
        let mut m = os.m();
        m.seen.problem = Some(DeviceState::Present(0));
        m.restart = false;
        m.restart_defers = false;
    }
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy("that change was already undone"))
    );
    assert_eq!(
        state_of(&j, first_undo),
        RecordState::Reconciled(Reconciled::Committed)
    );
    let undos = j
        .records()
        .iter()
        .filter(|r| r.entry.undoes == Some(id))
        .count();
    assert_eq!(undos, 1);
    // Redo goes through the settled undo.
    assert!(matches!(
        testkit::send(&mut h, undo(first_undo)),
        Ok(Reply::Undone { .. })
    ));
    assert_eq!(os.state().problem, Some(DeviceState::Present(22)));
}

/// The edited profile the UI reads: same name, one setting changed.
fn edited_profile() -> String {
    PROFILE_XML.replace("<MSM>", "<connectionMode>manual</connectionMode><MSM>")
}

/// N4: a restored profile the user edited since is not deleted by undoing
/// the restore.
#[test]
fn edited_restored_profile_is_not_deleted() {
    let os = FakeOs::new(machine());
    let (mut h, _j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    let restore = match testkit::send(&mut h, undo(id)) {
        Ok(Reply::Undone { journal_id, .. }) => journal_id,
        other => panic!("expected Undone, got {other:?}"),
    };
    let edited = edited_profile();
    os.m().wlan_xml = Some(edited.clone());
    os.m().seen.wlan = Some((wlan_profile_digest(edited.as_bytes()), 0));
    let writes = os.writes();
    assert!(matches!(
        testkit::send(&mut h, undo(restore)),
        Err(HelperError::Conflict { .. })
    ));
    assert_eq!(os.writes(), writes);
    assert!(os.state().wlan.is_some());
}

/// N4, the reviewer's second scenario: the restore fails because the user
/// re-created a profile of that name meanwhile. The record is unknown, and
/// undoing it does not take the user's profile for the restored one.
#[test]
fn recreated_profile_is_not_taken_for_the_restored_one() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    os.m().wlan_recreated_on_set = true;
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::Os {
            code: 183,
            record: op_proto::WriteRecord::Unknown { journal_id: 2 }
        })
    );
    let restore = last_id(&j);
    assert_eq!(j.last_state(), unknown());
    let writes = os.writes();
    assert!(matches!(
        testkit::send(&mut h, undo(restore)),
        Err(HelperError::Conflict { .. })
    ));
    assert_eq!(os.writes(), writes);
    assert_eq!(
        state_of(&j, restore),
        RecordState::Reconciled(Reconciled::Unknown)
    );
    assert!(os.state().wlan.is_some());
}

/// Finding 4's open part: turning a preset off, Windows may echo the
/// server's template back with flags 0. That reads as off: the change
/// commits, and later DNS changes on the adapter are not refused.
#[test]
fn doh_off_with_the_template_echoed_back_reads_off() {
    let mut start = machine();
    start.dns4 = vec![RawDnsServer {
        addr: ip("8.8.8.8"),
        doh: Some((DOH_ENABLE_AUTO, String::new())),
    }];
    let os = FakeOs::new(start);
    os.m()
        .doh_table
        .insert(ip("8.8.8.8"), (DOH_ENABLE_AUTO, String::new()));
    os.m().echo_template_on_off = true;
    let mut h = rig(&os);
    applied(testkit::send(
        &mut h,
        dns(
            vec![DnsServer::plain(ip("8.8.8.8"))],
            vec![wk("8.8.8.8", false)],
        ),
    ));
    let (flags, template) = os.state().dns4[0].doh.clone().unwrap();
    assert_eq!(flags, 0);
    assert!(!template.is_empty(), "echoed");
    applied(testkit::send(
        &mut h,
        dns(
            vec![DnsServer::plain(ip("192.0.2.53"))],
            vec![DnsServer::plain(ip("8.8.8.8"))],
        ),
    ));
}

// ---------------------------------------------------------------- round 4b

/// N3 through redo: once an undo recorded unknown has landed, redo settles
/// it and redoes the change, with no other request in between.
#[test]
fn redo_settles_a_landed_unknown_undo() {
    let os = FakeOs::new(machine());
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, enable(false, true)));
    {
        let mut m = os.m();
        m.restart = true;
        m.restart_defers = true;
    }
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::Os {
            code: 3010,
            record: op_proto::WriteRecord::Unknown { journal_id: 2 }
        })
    );
    let first_undo = last_id(&j);
    let redo = Request::RedoMachineChange { journal_id: id };
    assert_eq!(
        testkit::send(&mut h, redo.clone()),
        Err(HelperError::policy(crate::handler::UNDO_NOT_YET))
    );
    {
        let mut m = os.m();
        m.seen.problem = Some(DeviceState::Present(0));
        m.restart = false;
        m.restart_defers = false;
    }
    assert!(matches!(
        testkit::send(&mut h, redo),
        Ok(Reply::Undone { undoes, .. }) if undoes == first_undo
    ));
    assert_eq!(os.state().problem, Some(DeviceState::Present(22)));
}

/// N2: a current `DhcpDefaultGateway` that names none of the routes there
/// (empty, or another gateway) proves nothing: the only route, the lease's
/// own, is not a leftover, and a DHCP request deletes nothing.
#[test]
fn lease_value_naming_no_route_claims_nothing() {
    for names in [vec![], vec![v4("10.9.9.9")]] {
        let os = FakeOs::new(ipv4_machine());
        os.m().lease_value_names = Some(names);
        assert_eq!(
            NetBackend::ipv4_state(&RealNet(os.clone()), A),
            Ok(Some(Ipv4State::Config(Ipv4Config::Dhcp)))
        );
        let mut h = rig(&os);
        applied(testkit::send(
            &mut h,
            ipv4(Ipv4Config::Dhcp, Ipv4Config::Dhcp),
        ));
        assert!(os.m().steps.is_empty());
        assert_eq!(os.state().ipv4.unwrap().gateways, vec![v4(LEASE_GW)]);
    }
}

/// A repair to static from DHCP off with no address, whose `EnableStatic`
/// half-applies and fails, is unknown, not aborted: it is not rolled back
/// into the broken state, and the adapter moved.
#[test]
fn failed_repair_that_moved_the_adapter_is_unknown() {
    let mut start = ipv4_machine();
    let mut raw = raw_dhcp();
    raw.dhcp = false;
    raw.leased = false;
    raw.lease_gateways = None;
    raw.gateways.clear();
    start.ipv4 = Some(raw);
    let os = FakeOs::new(start);
    let (mut h, j) = rig_j(&os);
    assert_eq!(
        NetBackend::ipv4_state(&RealNet(os.clone()), A),
        Ok(Some(Ipv4State::Incomplete))
    );
    {
        let mut m = os.m();
        m.half_apply = true;
        m.fail_at = Some((1, 71));
    }
    assert_eq!(
        testkit::send(
            &mut h,
            ipv4(stat("192.168.1.50", 24, Some(LEASE_GW)), Ipv4Config::Dhcp)
        ),
        Err(HelperError::Os {
            code: ERROR_ROLLBACK_FAILED,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_eq!(os.m().steps.len(), 1, "no rollback into the broken state");
    assert_eq!(j.last_state(), unknown());
}

/// R1: a DHCP adapter with a leftover route was working. A switch to static
/// whose gateway step fails is rolled back to DHCP, not left static without
/// a gateway, whether the failed step half-applied or not.
#[test]
fn failed_static_from_a_leftover_route_is_rolled_back_to_dhcp() {
    for half in [false, true] {
        let mut start = ipv4_machine();
        let mut raw = raw_dhcp();
        raw.gateways.push(v4("10.0.0.1"));
        start.ipv4 = Some(raw);
        let os = FakeOs::new(start);
        let (mut h, j) = rig_j(&os);
        assert_eq!(
            NetBackend::ipv4_state(&RealNet(os.clone()), A),
            Ok(Some(Ipv4State::Incomplete))
        );
        {
            let mut m = os.m();
            m.half_apply = half;
            // EnableStatic, RemoveGateway x2, then SetGateway fails.
            m.fail_at = Some((4, 71));
        }
        let r = testkit::send(
            &mut h,
            ipv4(
                stat("192.168.1.50", 24, Some("192.168.1.254")),
                Ipv4Config::Dhcp,
            ),
        );
        assert_eq!(
            r,
            Err(HelperError::Os {
                code: 71,
                record: op_proto::WriteRecord::Unknown { journal_id: 1 }
            }),
            "half {half}"
        );
        let steps = os.m().steps.clone();
        assert_eq!(
            steps[..3],
            [
                Ipv4Step::EnableStatic {
                    address: v4("192.168.1.50"),
                    mask: v4("255.255.255.0"),
                },
                Ipv4Step::RemoveGateway(v4(LEASE_GW)),
                Ipv4Step::RemoveGateway(v4("10.0.0.1")),
            ],
            "half {half}"
        );
        assert!(steps.contains(&Ipv4Step::EnableDhcp), "half {half}");
        // Back on DHCP with only the lease's gateway: neither the leftover
        // nor the failed new gateway stays.
        let now = os.state().ipv4.unwrap();
        assert!(
            now.dhcp && now.manual.is_empty() && now.leased,
            "half {half}"
        );
        assert_eq!(now.gateways, vec![v4(LEASE_GW)], "half {half}");
        // Not where it was (the leftover is gone), not what was asked:
        // unknown. It never settles (live is neither before nor after);
        // the adapter itself reads plain DHCP and takes new requests.
        assert_eq!(j.last_state(), unknown(), "half {half}");
        assert_eq!(
            NetBackend::ipv4_state(&RealNet(os.clone()), A),
            Ok(Some(Ipv4State::Config(Ipv4Config::Dhcp)))
        );
    }
}

/// N5: once the UI has exited, the read-back does not wait: a write that
/// shows up a little late is unknown (it would otherwise commit).
#[test]
fn read_back_does_not_wait_once_the_ui_is_gone() {
    let os = FakeOs::new(machine());
    os.m().category_lag = 1;
    let (mut h, j) = rig_j(&os);
    crate::wait::set_ui_gone_on_this_thread(true);
    let r = testkit::send(
        &mut h,
        category(NetworkCategory::Private, NetworkCategory::Public),
    );
    crate::wait::set_ui_gone_on_this_thread(false);
    assert_eq!(
        r,
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 },
        })
    );
    assert_eq!(j.last_state(), unknown());
}

/// N5: a failure recorded while the UI is gone is unknown even when the
/// setting reads as before (nothing confirmed it).
#[test]
fn failure_after_the_ui_is_gone_is_unknown() {
    let os = FakeOs::new(machine());
    os.m().fail_at = Some((1, 5));
    let (mut h, j) = rig_j(&os);
    crate::wait::set_ui_gone_on_this_thread(true);
    let r = testkit::send(
        &mut h,
        category(NetworkCategory::Private, NetworkCategory::Public),
    );
    crate::wait::set_ui_gone_on_this_thread(false);
    assert_eq!(
        r,
        Err(HelperError::Os {
            code: 5,
            record: op_proto::WriteRecord::Unknown { journal_id: 1 }
        })
    );
    assert_eq!(os.state().category, Some(0));
    assert_eq!(j.last_state(), unknown());
}

/// N4, the safe direction: Windows stores the restored profile with more
/// than formatting changed. The restore commits (the plan saw it absent and
/// nothing overwrites), but undoing it is a conflict and keeps the profile.
#[test]
fn restore_stored_differently_is_kept_on_undo() {
    let os = FakeOs::new(machine());
    os.m().wlan_rewrite_more = true;
    let (mut h, j) = rig_j(&os);
    let id = applied(testkit::send(&mut h, delete(profile_digest(), PROFILE)));
    let restore = match testkit::send(&mut h, undo(id)) {
        Ok(Reply::Undone { journal_id, .. }) => journal_id,
        other => panic!("expected Undone, got {other:?}"),
    };
    assert_eq!(j.last_state(), Some(RecordState::Committed));
    let writes = os.writes();
    assert!(matches!(
        testkit::send(&mut h, undo(restore)),
        Err(HelperError::Conflict { .. })
    ));
    assert_eq!(os.writes(), writes);
    assert!(os.state().wlan.is_some());
}

/// The undo refusal for a change made from the leftover-route state does
/// not claim the adapter had no IPv4 configuration (it had DHCP): the text
/// fits both incomplete states. The change itself stays.
#[test]
fn undo_of_a_change_from_a_leftover_route_is_refused_in_true_words() {
    for target in [Ipv4Config::Dhcp, stat("192.168.1.50", 24, Some(LEASE_GW))] {
        let mut start = ipv4_machine();
        let mut raw = raw_dhcp();
        raw.gateways.push(v4("10.0.0.1"));
        start.ipv4 = Some(raw);
        let os = FakeOs::new(start);
        let (mut h, j) = rig_j(&os);
        let id = applied(testkit::send(&mut h, ipv4(target, Ipv4Config::Dhcp)));
        assert_eq!(j.records().pop().unwrap().entry.before, Snapshot::Absent);
        let writes = os.writes();
        let refusal = testkit::send(&mut h, undo(id));
        assert_eq!(
            refusal,
            Err(HelperError::policy(crate::handler::REPAIR_NOT_UNDONE))
        );
        let HelperError::PolicyDenied { reason } = refusal.unwrap_err() else {
            unreachable!()
        };
        assert!(!reason.contains("no IPv4 configuration"), "{reason}");
        assert!(reason.contains("gateway") && reason.contains("no address"));
        assert_eq!(os.writes(), writes, "nothing written");
    }
}

// Protocol version 5: an error reply from a write names the record the
// helper wrote for it, and undo or redo by that id settles the record from
// what is live, exactly as for any unknown record.

fn redo(id: u64) -> Request {
    Request::RedoMachineChange { journal_id: id }
}

fn unknown_id(r: Result<Reply, HelperError>, code: u32) -> u64 {
    match r {
        Err(HelperError::Os {
            code: c,
            record: op_proto::WriteRecord::Unknown { journal_id },
        }) if c == code => journal_id,
        other => panic!("expected Os({code}) with an unknown record, got {other:?}"),
    }
}

/// A plain error that left the setting as it was: the record is aborted,
/// and neither undo nor redo by its id writes anything.
#[test]
fn aborted_reply_names_a_record_that_is_never_undone_or_redone() {
    let os = FakeOs::new(machine());
    os.m().fail_at = Some((1, 5));
    let (mut h, j) = rig_j(&os);
    let r = testkit::send(
        &mut h,
        dns(vec![DnsServer::plain(ip("192.0.2.53"))], vec![]),
    );
    let id = last_id(&j);
    assert_eq!(
        r,
        Err(HelperError::Os {
            code: 5,
            record: op_proto::WriteRecord::Aborted { journal_id: id },
        })
    );
    let writes = os.writes();
    for req in [undo(id), redo(id)] {
        assert_eq!(
            testkit::send(&mut h, req),
            Err(HelperError::policy(op_proto::refusal::NEVER_APPLIED))
        );
    }
    assert_eq!(os.writes(), writes);
    assert!(matches!(state_of(&j, id), RecordState::Aborted { .. }));
}

/// 5023: the write did not read back. While the setting reads as before,
/// undo and redo by the reply's id answer "not yet"; changed to something
/// else, a conflict; once the change shows, redo says it is in effect and
/// undo settles and undoes it.
#[test]
fn unconfirmed_reply_names_the_record_that_undo_and_redo_settle() {
    let os = FakeOs::new(machine());
    os.m().category_lands_as = Some(0); // stays Public
    let (mut h, j) = rig_j(&os);
    let id = unknown_id(
        testkit::send(
            &mut h,
            category(NetworkCategory::Private, NetworkCategory::Public),
        ),
        crate::handler::ERROR_INVALID_STATE,
    );
    assert_eq!(id, last_id(&j));
    let writes = os.writes();
    for req in [undo(id), redo(id)] {
        assert_eq!(
            testkit::send(&mut h, req),
            Err(HelperError::policy(op_proto::refusal::NOT_YET))
        );
    }
    os.m().seen.category = Some(2);
    for req in [undo(id), redo(id)] {
        assert!(matches!(
            testkit::send(&mut h, req),
            Err(HelperError::Conflict { .. })
        ));
    }
    assert_eq!(os.writes(), writes);
    assert_eq!(state_of(&j, id), unknown().unwrap());
    // The change shows.
    {
        let mut m = os.m();
        m.category_lands_as = None;
        m.seen.category = Some(1);
    }
    assert_eq!(
        testkit::send(&mut h, redo(id)),
        Err(HelperError::policy(op_proto::refusal::NOT_UNDONE))
    );
    assert_eq!(
        state_of(&j, id),
        RecordState::Reconciled(Reconciled::Committed)
    );
    assert!(matches!(
        testkit::send(&mut h, undo(id)),
        Ok(Reply::Undone { undoes, .. }) if undoes == id
    ));
    assert_eq!(os.state().category, Some(0));
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy(op_proto::refusal::ALREADY_UNDONE))
    );
}

/// 3010: restart required, nothing changed yet. Redo by the reply's id is
/// "not yet" too, never "not undone" (which the UI reads as applied).
#[test]
fn restart_required_reply_names_the_record_redo_is_not_yet() {
    let os = FakeOs::new(machine());
    os.m().restart = true;
    os.m().restart_defers = true;
    let (mut h, j) = rig_j(&os);
    let id = unknown_id(testkit::send(&mut h, enable(false, true)), 3010);
    assert_eq!(id, last_id(&j));
    let writes = os.writes();
    for req in [redo(id), undo(id)] {
        assert_eq!(
            testkit::send(&mut h, req),
            Err(HelperError::policy(op_proto::refusal::NOT_YET))
        );
    }
    assert_eq!(os.writes(), writes);
}

/// 1279: the rollback failed. Here the adapter reads as the change left it,
/// so redo by the reply's id says it is in effect (settling the record) and
/// undo undoes it.
#[test]
fn rollback_failed_reply_names_the_record_that_settles_from_what_is_live() {
    let os = FakeOs::new(ipv4_machine());
    let (mut h, j) = rig_j(&os);
    os.m().fail_at = Some((2, 71));
    os.m().fail_also = Some((2, 5));
    let id = unknown_id(
        testkit::send(
            &mut h,
            ipv4(
                stat("192.168.1.50", 24, Some("192.168.1.1")),
                Ipv4Config::Dhcp,
            ),
        ),
        ERROR_ROLLBACK_FAILED,
    );
    assert_eq!(id, last_id(&j));
    assert_eq!(
        testkit::send(&mut h, redo(id)),
        Err(HelperError::policy(op_proto::refusal::NOT_UNDONE))
    );
    assert_eq!(
        state_of(&j, id),
        RecordState::Reconciled(Reconciled::Committed)
    );
    let r = testkit::send(&mut h, undo(id));
    assert!(
        matches!(r, Ok(Reply::Undone { undoes, .. }) if undoes == id),
        "{r:?}"
    );
}

/// A plain error whose outcome is unknown (here the UI left during the
/// request, so the wait proves nothing): the record is unknown, not
/// aborted, and undo by its id is "not yet" while nothing shows.
#[test]
fn plain_error_with_an_unknown_outcome_names_an_unknown_record() {
    let os = FakeOs::new(machine());
    os.m().fail_at = Some((1, 5));
    let (mut h, j) = rig_j(&os);
    crate::wait::set_ui_gone_on_this_thread(true);
    let r = testkit::send(
        &mut h,
        category(NetworkCategory::Private, NetworkCategory::Public),
    );
    crate::wait::set_ui_gone_on_this_thread(false);
    let id = unknown_id(r, 5);
    assert_eq!(id, last_id(&j));
    assert_eq!(
        testkit::send(&mut h, undo(id)),
        Err(HelperError::policy(op_proto::refusal::NOT_YET))
    );
}

/// An action is never journalled: its error says so.
#[test]
fn action_failure_names_no_record() {
    let os = FakeOs::new(machine());
    os.m().fail_at = Some((1, 5));
    let mut h = rig(&os);
    let e = testkit::send(&mut h, Request::FlushDnsCache).unwrap_err();
    assert_eq!(e.record(), Some(op_proto::WriteRecord::NotRecorded));
}
