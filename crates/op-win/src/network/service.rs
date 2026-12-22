//! [`NetService`]: reads the prior state, validates, performs a write, and
//! describes it as a journal change; [`NetApplier`] undoes such changes.
//!
//! Every method blocks: call them on the background executor.

use super::*;
use op_core::{ApplyError, ChangeApplier, ChangeOp, NewChange, Scope, Value};
use std::sync::Arc;

/// Journal area for DNS servers. Key: `{adapter guid}/v4` or `/v6`.
pub const AREA_DNS: &str = "net.dns";
/// Journal area for the per-user proxy. Key: `user`.
pub const AREA_PROXY: &str = "net.proxy";
/// Journal area for the hosts file. Key: `file`.
pub const AREA_HOSTS: &str = "net.hosts";
/// Journal area for the public/private category. Key: the network's GUID.
pub const AREA_PROFILE: &str = "net.profile";
/// Journal area for enabling and disabling adapters. Key: the adapter GUID.
pub const AREA_ADAPTER: &str = "net.adapter";
/// Journal area for DHCP versus static IPv4. Key: the adapter GUID.
pub const AREA_IP: &str = "net.ip";

/// Every area this module writes, one [`NetApplier`] each.
pub const AREAS: [&str; 6] = [
    AREA_DNS,
    AREA_PROXY,
    AREA_HOSTS,
    AREA_PROFILE,
    AREA_ADAPTER,
    AREA_IP,
];

/// The largest hosts file the UI will write (Windows' own is a few KiB).
const MAX_HOSTS_BYTES: usize = 1024 * 1024;

/// What pages use. Cheap to clone; all state is behind the traits.
#[derive(Clone)]
pub struct NetService {
    read: Arc<dyn NetworkRead>,
    user: Arc<dyn NetworkUserWrite>,
    machine: Arc<dyn NetworkMachineWrite>,
}

impl NetService {
    pub fn new(
        read: Arc<dyn NetworkRead>,
        user: Arc<dyn NetworkUserWrite>,
        machine: Arc<dyn NetworkMachineWrite>,
    ) -> NetService {
        NetService {
            read,
            user,
            machine,
        }
    }

    /// The real Windows implementation: reads are live, per-user writes are
    /// real, machine-wide writes answer [`NetError::NeedsHelper`] until a
    /// helper-backed [`NetworkMachineWrite`] is passed to [`Self::new`].
    #[cfg(windows)]
    pub fn system() -> NetService {
        let s = Arc::new(SystemNetwork);
        NetService::new(s.clone(), s.clone(), s)
    }

    /// A service over an in-memory fake.
    pub fn fake(fake: &Arc<FakeNetwork>) -> NetService {
        NetService::new(fake.clone(), fake.clone(), fake.clone())
    }

    /// The same reads and per-user writes with a different machine writer:
    /// where the elevated helper plugs in.
    pub fn with_machine(&self, machine: Arc<dyn NetworkMachineWrite>) -> NetService {
        NetService {
            machine,
            ..self.clone()
        }
    }

    // ------------------------------------------------------------ reads

    pub fn adapters(&self) -> Result<Vec<AdapterInfo>, NetError> {
        self.read.adapters()
    }

    pub fn dns(&self, adapter: &Guid) -> Result<DnsState, NetError> {
        self.read.dns(adapter)
    }

    pub fn proxy(&self) -> Result<ProxyState, NetError> {
        self.read.proxy()
    }

    pub fn network_profiles(&self) -> Result<Vec<NetProfile>, NetError> {
        self.read.network_profiles()
    }

    pub fn wifi_profiles(&self) -> Result<Vec<WifiProfile>, NetError> {
        self.read.wifi_profiles()
    }

    /// The hosts file, parsed.
    pub fn hosts(&self) -> Result<HostsDoc, NetError> {
        Ok(HostsDoc::parse(&self.read.hosts()?))
    }

    pub fn helper_available(&self) -> bool {
        self.machine.helper_available()
    }

    fn adapter(&self, id: &Guid) -> Result<AdapterInfo, NetError> {
        self.read
            .adapters()?
            .into_iter()
            .find(|a| a.id == *id)
            .ok_or_else(|| NetError::NotFound("That adapter is no longer present.".into()))
    }

    fn adapter_name(&self, id: &Guid) -> String {
        self.adapter(id)
            .map(|a| a.name)
            .unwrap_or_else(|_| id.to_string())
    }

    // ------------------------------------------------------------ DNS

    /// Sets the DNS servers of an adapter to `new`, writing only the
    /// families that differ. `Ok(None)` means nothing needed to change.
    pub fn set_dns(&self, adapter: &Guid, new: &DnsState) -> Result<Option<NewChange>, NetError> {
        let current = self.read.dns(adapter)?;
        let mut todo = Vec::new();
        for f in [IpFamily::V4, IpFamily::V6] {
            if normalize_servers(new.family(f)) != normalize_servers(current.family(f)) {
                validate_dns_servers(f, new.family(f))?;
                todo.push(f);
            }
        }
        let mut ops = Vec::new();
        for f in todo {
            let have = current.family(f).to_vec();
            let want = new.family(f).to_vec();
            if let Err(e) = self.write_dns(adapter, f, &have, &want) {
                // Put back what was already written so the change is all or nothing.
                for done in ops.iter().rev() {
                    if let Some((fam, from, to)) = dns_op_parts(done) {
                        let _ = self.write_dns(adapter, fam, &to, &from);
                    }
                }
                return Err(e);
            }
            ops.push(ChangeOp {
                area: AREA_DNS.into(),
                key: format!("{adapter}/{}", f.key()),
                scope: Scope::Machine,
                before: Value::TextList(encode_servers(&have)),
                after: Value::TextList(encode_servers(&want)),
            });
        }
        if ops.is_empty() {
            return Ok(None);
        }
        let name = self.adapter_name(adapter);
        Ok(Some(NewChange::reversible(describe_dns(&name, new), ops)))
    }

    /// Sends one family's change after checking the current value.
    fn write_dns(
        &self,
        adapter: &Guid,
        family: IpFamily,
        expected: &[DnsServer],
        want: &[DnsServer],
    ) -> Result<(), NetError> {
        validate_dns_servers(family, want)?;
        let current = self.read.dns(adapter)?;
        if normalize_servers(current.family(family)) != normalize_servers(expected) {
            return Err(NetError::Conflict(
                "The DNS servers were changed by something else.".into(),
            ));
        }
        self.machine.send(HelperRequest::SetDnsServers {
            adapter: adapter.clone(),
            family,
            servers: want.to_vec(),
            // What is really there (equal to `expected` once normalised).
            expected_current: current.family(family).to_vec(),
        })
    }

    // ------------------------------------------------------------ proxy

    /// Sets the per-user proxy. `Ok(None)` if it is already like that.
    pub fn set_proxy(&self, new: &ProxyState) -> Result<Option<NewChange>, NetError> {
        let current = self.read.proxy()?;
        if current.policy_locked {
            return Err(NetError::AccessDenied(
                "Group Policy sets one proxy for this PC, so your own settings are ignored.".into(),
            ));
        }
        new.validate()?;
        if current.same_settings(new) {
            return Ok(None);
        }
        let previous = self.user.set_proxy(new)?;
        Ok(Some(NewChange::reversible(
            describe_proxy(new),
            vec![ChangeOp {
                area: AREA_PROXY.into(),
                key: "user".into(),
                scope: Scope::User,
                before: Value::TextList(previous.encode()),
                after: Value::TextList(new.encode()),
            }],
        )))
    }

    // ------------------------------------------------------------ hosts

    /// Replaces the hosts file with `new_text`. `Ok(None)` if unchanged.
    pub fn set_hosts(&self, new_text: &str) -> Result<Option<NewChange>, NetError> {
        let current = self.read.hosts()?;
        if normalize_hosts(&current) == normalize_hosts(new_text) {
            return Ok(None);
        }
        self.write_hosts(&current, new_text)?;
        Ok(Some(NewChange::reversible(
            "Hosts file changed",
            vec![ChangeOp {
                area: AREA_HOSTS.into(),
                key: "file".into(),
                scope: Scope::Machine,
                before: Value::Text(current),
                after: Value::Text(new_text.to_string()),
            }],
        )))
    }

    fn write_hosts(&self, expected: &str, text: &str) -> Result<(), NetError> {
        if text.len() > MAX_HOSTS_BYTES || text.contains('\0') {
            return Err(NetError::Invalid(
                "The hosts file is too large or contains invalid characters.".into(),
            ));
        }
        let current = self.read.hosts()?;
        if normalize_hosts(&current) != normalize_hosts(expected) {
            return Err(NetError::Conflict(
                "The hosts file was changed by something else.".into(),
            ));
        }
        self.machine.send(HelperRequest::WriteHostsFile {
            text: text.trim_start_matches('\u{feff}').to_string(),
            expected_current: current,
        })
    }

    // ------------------------------------------------------------ network profile

    pub fn set_network_category(
        &self,
        network: &Guid,
        category: NetCategory,
    ) -> Result<Option<NewChange>, NetError> {
        let profile = self.profile(network)?;
        if profile.category == category {
            return Ok(None);
        }
        self.write_category(network, profile.category, category)?;
        Ok(Some(NewChange::reversible(
            format!(
                "\"{}\" set to a {} network",
                profile.name,
                category.label().to_lowercase()
            ),
            vec![ChangeOp {
                area: AREA_PROFILE.into(),
                key: network.to_string(),
                scope: Scope::Machine,
                before: Value::Text(profile.category.key().into()),
                after: Value::Text(category.key().into()),
            }],
        )))
    }

    fn profile(&self, id: &Guid) -> Result<NetProfile, NetError> {
        self.read
            .network_profiles()?
            .into_iter()
            .find(|p| p.id == *id)
            .ok_or_else(|| NetError::NotFound("That network is no longer remembered.".into()))
    }

    fn write_category(
        &self,
        network: &Guid,
        expected: NetCategory,
        want: NetCategory,
    ) -> Result<(), NetError> {
        if want == NetCategory::Domain || expected == NetCategory::Domain {
            return Err(NetError::Invalid(
                "The category of a domain network cannot be changed here.".into(),
            ));
        }
        let current = self.profile(network)?.category;
        if current != expected {
            return Err(NetError::Conflict(
                "The network category was changed by something else.".into(),
            ));
        }
        self.machine.send(HelperRequest::SetNetworkCategory {
            network: network.clone(),
            category: want,
            expected_current: expected,
        })
    }

    // ------------------------------------------------------------ adapter on/off

    pub fn set_adapter_enabled(
        &self,
        adapter: &Guid,
        enabled: bool,
    ) -> Result<Option<NewChange>, NetError> {
        let a = self.adapter(adapter)?;
        let now = a.status != AdapterStatus::Disabled;
        if now == enabled {
            return Ok(None);
        }
        self.write_enabled(adapter, now, enabled)?;
        Ok(Some(NewChange::reversible(
            format!(
                "{} {}",
                a.name,
                if enabled { "enabled" } else { "disabled" }
            ),
            vec![ChangeOp {
                area: AREA_ADAPTER.into(),
                key: adapter.to_string(),
                scope: Scope::Machine,
                before: Value::Bool(now),
                after: Value::Bool(enabled),
            }],
        )))
    }

    fn write_enabled(&self, adapter: &Guid, expected: bool, want: bool) -> Result<(), NetError> {
        let now = self.adapter(adapter)?.status != AdapterStatus::Disabled;
        if now != expected {
            return Err(NetError::Conflict(
                "The adapter was changed by something else.".into(),
            ));
        }
        self.machine.send(HelperRequest::SetAdapterEnabled {
            adapter: adapter.clone(),
            enabled: want,
            expected_current: expected,
        })
    }

    // ------------------------------------------------------------ DHCP / static

    pub fn set_ipv4(
        &self,
        adapter: &Guid,
        config: Ipv4Config,
    ) -> Result<Option<NewChange>, NetError> {
        config.validate()?;
        let a = self.adapter(adapter)?;
        let before = a.ipv4_config();
        if before == config {
            return Ok(None);
        }
        self.write_ipv4(adapter, before, config)?;
        let what = match config {
            Ipv4Config::Dhcp => "automatic (DHCP)".to_string(),
            Ipv4Config::Static {
                address,
                prefix_len,
                ..
            } => format!("{address}/{prefix_len}"),
        };
        Ok(Some(NewChange::reversible(
            format!("IP address of {} set to {what}", a.name),
            vec![ChangeOp {
                area: AREA_IP.into(),
                key: adapter.to_string(),
                scope: Scope::Machine,
                before: Value::Text(before.encode()),
                after: Value::Text(config.encode()),
            }],
        )))
    }

    fn write_ipv4(
        &self,
        adapter: &Guid,
        expected: Ipv4Config,
        want: Ipv4Config,
    ) -> Result<(), NetError> {
        want.validate()?;
        if self.adapter(adapter)?.ipv4_config() != expected {
            return Err(NetError::Conflict(
                "The IP address was changed by something else.".into(),
            ));
        }
        self.machine.send(HelperRequest::SetIpv4Config {
            adapter: adapter.clone(),
            config: want,
            expected_current: expected,
        })
    }

    // ------------------------------------------------------------ DNS cache, Wi-Fi

    /// Flushes the resolver cache. Nothing to undo, so the change is recorded
    /// as informational only.
    pub fn flush_dns_cache(&self) -> Result<NewChange, NetError> {
        self.machine.send(HelperRequest::FlushDnsCache)?;
        Ok(NewChange::irreversible("DNS cache flushed"))
    }

    pub fn wifi_connect(&self, name: &str) -> Result<(), NetError> {
        validate_wifi_name(name)?;
        self.user.wifi_connect(name)
    }

    /// Deletes a saved Wi-Fi network. Irreversible: the caller confirms first.
    pub fn wifi_delete(&self, name: &str) -> Result<NewChange, NetError> {
        validate_wifi_name(name)?;
        self.user.wifi_delete(name)?;
        Ok(NewChange::irreversible(format!(
            "Wi-Fi network \"{name}\" deleted"
        )))
    }

    // ------------------------------------------------------------ undo

    /// Applies one journal op (an undo). Validates the key and values, and
    /// refuses with [`ApplyError::Conflict`] if the current value is not
    /// the op's `before`.
    pub fn apply(&self, op: &ChangeOp) -> Result<(), ApplyError> {
        let r = match op.area.as_str() {
            AREA_DNS => self.apply_dns(op),
            AREA_PROXY => self.apply_proxy(op),
            AREA_HOSTS => self.apply_hosts(op),
            AREA_PROFILE => self.apply_profile(op),
            AREA_ADAPTER => self.apply_adapter(op),
            AREA_IP => self.apply_ip(op),
            other => return Err(ApplyError::UnknownArea(other.to_string())),
        };
        r.map_err(to_apply_error)
    }

    fn apply_dns(&self, op: &ChangeOp) -> Result<(), NetError> {
        let (guid, fam) = op
            .key
            .split_once('/')
            .and_then(|(g, f)| Some((Guid::parse(g)?, IpFamily::from_key(f)?)))
            .ok_or_else(|| bad_key(op))?;
        let before = decode_servers(text_list(&op.before)?).ok_or_else(|| bad_value(op))?;
        let after = decode_servers(text_list(&op.after)?).ok_or_else(|| bad_value(op))?;
        self.write_dns(&guid, fam, &before, &after)
    }

    fn apply_proxy(&self, op: &ChangeOp) -> Result<(), NetError> {
        if op.key != "user" {
            return Err(bad_key(op));
        }
        let before = ProxyState::decode(text_list(&op.before)?).ok_or_else(|| bad_value(op))?;
        let after = ProxyState::decode(text_list(&op.after)?).ok_or_else(|| bad_value(op))?;
        let current = self.read.proxy()?;
        if !current.same_settings(&before) {
            return Err(NetError::Conflict(
                "The proxy settings were changed by something else.".into(),
            ));
        }
        after.validate()?;
        self.user.set_proxy(&after).map(|_| ())
    }

    fn apply_hosts(&self, op: &ChangeOp) -> Result<(), NetError> {
        if op.key != "file" {
            return Err(bad_key(op));
        }
        let (Value::Text(before), Value::Text(after)) = (&op.before, &op.after) else {
            return Err(bad_value(op));
        };
        self.write_hosts(before, after)
    }

    fn apply_profile(&self, op: &ChangeOp) -> Result<(), NetError> {
        let guid = Guid::parse(&op.key).ok_or_else(|| bad_key(op))?;
        let before = category_value(&op.before).ok_or_else(|| bad_value(op))?;
        let after = category_value(&op.after).ok_or_else(|| bad_value(op))?;
        self.write_category(&guid, before, after)
    }

    fn apply_adapter(&self, op: &ChangeOp) -> Result<(), NetError> {
        let guid = Guid::parse(&op.key).ok_or_else(|| bad_key(op))?;
        let (Value::Bool(before), Value::Bool(after)) = (&op.before, &op.after) else {
            return Err(bad_value(op));
        };
        self.write_enabled(&guid, *before, *after)
    }

    fn apply_ip(&self, op: &ChangeOp) -> Result<(), NetError> {
        let guid = Guid::parse(&op.key).ok_or_else(|| bad_key(op))?;
        let parse = |v: &Value| match v {
            Value::Text(t) => Ipv4Config::decode(t),
            _ => None,
        };
        let before = parse(&op.before).ok_or_else(|| bad_value(op))?;
        let after = parse(&op.after).ok_or_else(|| bad_value(op))?;
        self.write_ipv4(&guid, before, after)
    }
}

fn dns_op_parts(op: &ChangeOp) -> Option<(IpFamily, Vec<DnsServer>, Vec<DnsServer>)> {
    let fam = IpFamily::from_key(op.key.split_once('/')?.1)?;
    let (Value::TextList(b), Value::TextList(a)) = (&op.before, &op.after) else {
        return None;
    };
    Some((fam, decode_servers(b)?, decode_servers(a)?))
}

fn text_list(v: &Value) -> Result<&[String], NetError> {
    match v {
        Value::TextList(l) => Ok(l),
        _ => Err(NetError::Invalid("unexpected value type".into())),
    }
}

fn category_value(v: &Value) -> Option<NetCategory> {
    match v {
        Value::Text(t) => NetCategory::from_key(t),
        _ => None,
    }
}

fn bad_key(op: &ChangeOp) -> NetError {
    NetError::Invalid(format!("bad key `{}` for area {}", op.key, op.area))
}

fn bad_value(op: &ChangeOp) -> NetError {
    NetError::Invalid(format!("bad value for `{}` in area {}", op.key, op.area))
}

fn to_apply_error(e: NetError) -> ApplyError {
    match e {
        NetError::Invalid(m) => ApplyError::Invalid(m),
        NetError::Conflict(m) => ApplyError::Conflict(m),
        other => ApplyError::Failed(other.to_string()),
    }
}

fn validate_wifi_name(name: &str) -> Result<(), NetError> {
    if name.is_empty() || name.chars().count() > 255 || name.contains(|c: char| c.is_control()) {
        return Err(NetError::Invalid("Not a valid Wi-Fi network name.".into()));
    }
    Ok(())
}

/// Compares hosts text without BOM or line-ending differences.
fn normalize_hosts(s: &str) -> String {
    s.trim_start_matches('\u{feff}').replace("\r\n", "\n")
}

fn describe_dns(adapter: &str, new: &DnsState) -> String {
    if new.is_automatic() {
        return format!("DNS for {adapter} set to automatic");
    }
    if let Some((p, mode)) = identify_preset(new) {
        let doh = match mode {
            DohMode::Off => "",
            _ => " with encryption",
        };
        return format!("DNS for {adapter} set to {}{doh}", p.name);
    }
    let first: Vec<String> = new
        .v4
        .iter()
        .chain(&new.v6)
        .take(2)
        .map(|s| s.addr.to_string())
        .collect();
    format!("DNS for {adapter} set to {}", first.join(", "))
}

fn describe_proxy(p: &ProxyState) -> String {
    match (p.use_manual, p.use_pac, p.auto_detect) {
        (false, false, false) => "Proxy turned off".into(),
        (true, _, _) => format!("Proxy set to {}", p.server),
        (false, true, _) => "Proxy setup script turned on".into(),
        (false, false, true) => "Proxy set to detect settings automatically".into(),
    }
}

/// Undoes network changes from the journal. One per area.
pub struct NetApplier {
    area: &'static str,
    service: NetService,
}

impl NetApplier {
    pub fn new(area: &'static str, service: NetService) -> NetApplier {
        NetApplier { area, service }
    }
}

impl ChangeApplier for NetApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if op.area != self.area {
            return Err(ApplyError::UnknownArea(op.area.clone()));
        }
        self.service.apply(op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Arc<FakeNetwork>, NetService) {
        let fake = Arc::new(FakeNetwork::sample());
        let svc = NetService::fake(&fake);
        (fake, svc)
    }

    fn eth() -> Guid {
        FakeNetwork::guid(1)
    }

    /// Undoes a change the way the journal does: inverted ops, last first.
    fn undo(svc: &NetService, change: &NewChange) -> Result<(), ApplyError> {
        for op in change.ops.iter().rev() {
            svc.apply(&op.inverse())?;
        }
        Ok(())
    }

    fn cloudflare(mode: DohMode) -> DnsState {
        DnsState {
            v4: DNS_PRESETS[0].servers(IpFamily::V4, mode),
            v6: DNS_PRESETS[0].servers(IpFamily::V6, mode),
        }
    }

    #[test]
    fn dns_preset_applies_and_undoes() {
        let (fake, svc) = setup();
        let before = fake.dns_now(&eth());
        let change = svc
            .set_dns(&eth(), &cloudflare(DohMode::Encrypted))
            .unwrap()
            .expect("a change");
        assert_eq!(change.ops.len(), 2, "one op per family");
        assert_eq!(
            change.description,
            "DNS for Ethernet set to Cloudflare with encryption"
        );
        assert_eq!(fake.dns_now(&eth()), cloudflare(DohMode::Encrypted));
        assert_eq!(fake.requests().len(), 2);

        undo(&svc, &change).unwrap();
        assert_eq!(fake.dns_now(&eth()), before);
    }

    #[test]
    fn dns_to_automatic_and_back() {
        let (fake, svc) = setup();
        let change = svc
            .set_dns(&eth(), &DnsState::default())
            .unwrap()
            .expect("v4 had a static server");
        assert_eq!(change.ops.len(), 1);
        assert_eq!(change.description, "DNS for Ethernet set to automatic");
        assert!(fake.dns_now(&eth()).is_automatic());
        undo(&svc, &change).unwrap();
        assert_eq!(fake.dns_now(&eth()).v4.len(), 1);
    }

    #[test]
    fn dns_same_value_is_a_no_op() {
        let (fake, svc) = setup();
        let same = fake.dns_now(&eth());
        assert_eq!(svc.set_dns(&eth(), &same).unwrap(), None);
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn dns_validation_happens_before_any_write() {
        let (fake, svc) = setup();
        let bad = DnsState {
            v4: vec![DnsServer::plain("1.1.1.1".parse().unwrap())],
            v6: vec![DnsServer::plain("8.8.8.8".parse().unwrap())], // wrong family
        };
        assert!(matches!(
            svc.set_dns(&eth(), &bad),
            Err(NetError::Invalid(_))
        ));
        assert!(fake.requests().is_empty(), "nothing was written");
    }

    #[test]
    fn dns_half_applied_change_is_rolled_back() {
        let (fake, svc) = setup();
        let before = fake.dns_now(&eth());
        // The IPv4 request goes through, the IPv6 one fails.
        fake.fail_nth("send", 1, NetError::Os(Error::new("test", "boom")));
        let err = svc.set_dns(&eth(), &cloudflare(DohMode::Off)).unwrap_err();
        assert!(matches!(err, NetError::Os(_)));
        assert_eq!(fake.dns_now(&eth()), before, "IPv4 was put back");
    }

    #[test]
    fn dns_undo_refuses_when_changed_elsewhere() {
        let (fake, svc) = setup();
        let change = svc
            .set_dns(&eth(), &cloudflare(DohMode::Off))
            .unwrap()
            .unwrap();
        fake.set_dns_state(
            eth(),
            DnsState {
                v4: vec![DnsServer::plain("9.9.9.9".parse().unwrap())],
                v6: vec![],
            },
        );
        let err = undo(&svc, &change).unwrap_err();
        assert!(matches!(err, ApplyError::Conflict(_)), "{err}");
    }

    #[test]
    fn dns_undo_accepts_a_template_windows_reports_explicitly() {
        let (fake, svc) = setup();
        let change = svc
            .set_dns(&eth(), &cloudflare(DohMode::Encrypted))
            .unwrap()
            .unwrap();
        // Windows reads the well-known template back as an explicit URL.
        let mut now = fake.dns_now(&eth());
        for s in now.v4.iter_mut().chain(now.v6.iter_mut()) {
            s.doh.as_mut().unwrap().template =
                DohTemplate::Custom("https://cloudflare-dns.com/dns-query".into());
        }
        let readback = normalize_servers(&now.v4);
        assert_eq!(
            readback,
            normalize_servers(&cloudflare(DohMode::Encrypted).v4)
        );
        fake.set_dns_state(eth(), now);
        undo(&svc, &change).unwrap();
    }

    #[test]
    fn machine_writes_report_needs_helper_and_change_nothing() {
        let (fake, svc) = setup();
        fake.set_helper_available(false);
        assert!(!svc.helper_available());
        let before = fake.dns_now(&eth());
        let err = svc.set_dns(&eth(), &cloudflare(DohMode::Off)).unwrap_err();
        assert!(err.needs_admin());
        match err {
            NetError::NeedsHelper(r) => assert!(matches!(
                *r,
                HelperRequest::SetDnsServers {
                    family: IpFamily::V4,
                    ..
                }
            )),
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.dns_now(&eth()), before);
        assert!(fake.requests().is_empty());
        for r in [
            svc.set_hosts("127.0.0.1 x\r\n").map(|_| ()),
            svc.set_network_category(&FakeNetwork::guid(0x10), NetCategory::Public)
                .map(|_| ()),
            svc.set_adapter_enabled(&FakeNetwork::guid(3), true)
                .map(|_| ()),
            svc.flush_dns_cache().map(|_| ()),
        ] {
            assert!(matches!(r, Err(NetError::NeedsHelper(_))), "{r:?}");
        }
    }

    #[test]
    fn proxy_sets_and_undoes() {
        let (fake, svc) = setup();
        let before = fake.proxy_now();
        let new = ProxyState {
            use_manual: true,
            server: "proxy.example.com:8080".into(),
            bypass: "localhost;<local>".into(),
            ..before.clone()
        };
        let change = svc.set_proxy(&new).unwrap().unwrap();
        assert_eq!(change.description, "Proxy set to proxy.example.com:8080");
        assert_eq!(change.ops[0].scope, Scope::User);
        assert!(fake.proxy_now().same_settings(&new));
        undo(&svc, &change).unwrap();
        assert!(fake.proxy_now().same_settings(&before));
    }

    #[test]
    fn proxy_no_op_invalid_locked_and_conflict() {
        let (fake, svc) = setup();
        let same = fake.proxy_now();
        assert_eq!(svc.set_proxy(&same).unwrap(), None);
        assert!(fake.writes().is_empty());

        let invalid = ProxyState {
            use_manual: true,
            server: "nonsense".into(),
            ..same.clone()
        };
        assert!(matches!(svc.set_proxy(&invalid), Err(NetError::Invalid(_))));
        assert!(fake.writes().is_empty());

        let on = ProxyState {
            use_manual: true,
            server: "p:1".into(),
            ..same.clone()
        };
        let change = svc.set_proxy(&on).unwrap().unwrap();
        fake.set_proxy_state(ProxyState {
            server: "other:2".into(),
            ..on.clone()
        });
        assert!(matches!(undo(&svc, &change), Err(ApplyError::Conflict(_))));

        fake.set_proxy_state(ProxyState {
            policy_locked: true,
            ..same
        });
        let err = svc.set_proxy(&on).unwrap_err();
        assert!(err.needs_admin());
    }

    #[test]
    fn proxy_remembers_server_while_off() {
        let (fake, svc) = setup();
        fake.set_proxy_state(ProxyState {
            use_manual: true,
            server: "p:1".into(),
            auto_detect: true,
            ..ProxyState::default()
        });
        let off = ProxyState {
            use_manual: false,
            server: "p:1".into(),
            auto_detect: true,
            ..ProxyState::default()
        };
        let change = svc.set_proxy(&off).unwrap().unwrap();
        assert_eq!(fake.proxy_now().server, "p:1");
        undo(&svc, &change).unwrap();
        assert!(fake.proxy_now().use_manual);
    }

    #[test]
    fn hosts_edit_and_undo() {
        let (fake, svc) = setup();
        let original = fake.hosts_now();
        let mut doc = svc.hosts().unwrap();
        doc.add_entry(hosts::parse_entry_input("10.1.1.1", "dev.test", "").unwrap())
            .unwrap();
        let change = svc.set_hosts(&doc.render()).unwrap().unwrap();
        assert!(fake.hosts_now().contains("dev.test"));
        assert!(fake.hosts_now().contains("nas.home"), "other lines kept");
        undo(&svc, &change).unwrap();
        assert_eq!(fake.hosts_now(), original);
    }

    #[test]
    fn hosts_no_op_conflict_and_limits() {
        let (fake, svc) = setup();
        let text = fake.hosts_now();
        assert_eq!(svc.set_hosts(&text).unwrap(), None);
        // Only line endings or a BOM differ: still no change.
        assert_eq!(
            svc.set_hosts(&format!("\u{feff}{}", text.replace("\r\n", "\n")))
                .unwrap(),
            None
        );
        let change = svc.set_hosts("127.0.0.1 localhost\r\n").unwrap().unwrap();
        fake.set_hosts_text("# edited by someone else\r\n");
        assert!(matches!(undo(&svc, &change), Err(ApplyError::Conflict(_))));
        assert!(matches!(
            svc.set_hosts(&"a".repeat(MAX_HOSTS_BYTES + 1)),
            Err(NetError::Invalid(_))
        ));
        assert!(matches!(svc.set_hosts("a\0b"), Err(NetError::Invalid(_))));
    }

    #[test]
    fn hosts_request_has_no_bom() {
        let (fake, svc) = setup();
        svc.set_hosts("\u{feff}10.0.0.9 x.test\r\n").unwrap();
        assert!(!fake.hosts_now().starts_with('\u{feff}'));
    }

    #[test]
    fn network_category_changes_and_undoes() {
        let (fake, svc) = setup();
        let home = FakeNetwork::guid(0x10);
        let change = svc
            .set_network_category(&home, NetCategory::Public)
            .unwrap()
            .unwrap();
        assert_eq!(change.description, "\"Home\" set to a public network");
        assert_eq!(fake.category_now(&home), Some(NetCategory::Public));
        undo(&svc, &change).unwrap();
        assert_eq!(fake.category_now(&home), Some(NetCategory::Private));
        assert_eq!(
            svc.set_network_category(&home, NetCategory::Private)
                .unwrap(),
            None
        );
    }

    #[test]
    fn domain_networks_are_not_settable() {
        let (fake, svc) = setup();
        let id = FakeNetwork::guid(0x20);
        fake.set_profiles(vec![NetProfile {
            id: id.clone(),
            name: "corp.example".into(),
            category: NetCategory::Domain,
            connected: true,
        }]);
        assert!(matches!(
            svc.set_network_category(&id, NetCategory::Public),
            Err(NetError::Invalid(_))
        ));
        assert!(matches!(
            svc.set_network_category(&FakeNetwork::guid(0x99), NetCategory::Public),
            Err(NetError::NotFound(_))
        ));
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn adapter_disable_enable_and_undo() {
        let (fake, svc) = setup();
        let change = svc.set_adapter_enabled(&eth(), false).unwrap().unwrap();
        assert_eq!(change.description, "Ethernet disabled");
        assert_eq!(
            fake.adapter_now(&eth()).unwrap().status,
            AdapterStatus::Disabled
        );
        undo(&svc, &change).unwrap();
        assert_ne!(
            fake.adapter_now(&eth()).unwrap().status,
            AdapterStatus::Disabled
        );
        // Enabling an enabled adapter is a no-op.
        assert_eq!(svc.set_adapter_enabled(&eth(), true).unwrap(), None);
        // The virtual adapter starts disabled.
        let virt = FakeNetwork::guid(3);
        assert!(svc.set_adapter_enabled(&virt, true).unwrap().is_some());
    }

    #[test]
    fn static_ip_and_back_to_dhcp() {
        let (fake, svc) = setup();
        let cfg = Ipv4Config::Static {
            address: "192.168.1.50".parse().unwrap(),
            prefix_len: 24,
            gateway: Some("192.168.1.1".parse().unwrap()),
        };
        let change = svc.set_ipv4(&eth(), cfg).unwrap().unwrap();
        assert_eq!(
            change.description,
            "IP address of Ethernet set to 192.168.1.50/24"
        );
        assert_eq!(fake.adapter_now(&eth()).unwrap().ipv4_config(), cfg);
        undo(&svc, &change).unwrap();
        assert_eq!(
            fake.adapter_now(&eth()).unwrap().ipv4_config(),
            Ipv4Config::Dhcp
        );
        assert_eq!(svc.set_ipv4(&eth(), Ipv4Config::Dhcp).unwrap(), None);
    }

    #[test]
    fn lockout_configs_are_rejected_before_the_helper_is_asked() {
        let (fake, svc) = setup();
        let cfg = Ipv4Config::Static {
            address: "192.168.1.50".parse().unwrap(),
            prefix_len: 24,
            gateway: Some("10.0.0.1".parse().unwrap()),
        };
        assert!(matches!(
            svc.set_ipv4(&eth(), cfg),
            Err(NetError::Invalid(_))
        ));
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn flush_is_recorded_but_not_undoable() {
        let (fake, svc) = setup();
        let change = svc.flush_dns_cache().unwrap();
        assert_eq!(fake.flush_count(), 1);
        assert!(change.ops.is_empty());
        assert_eq!(change.reversibility, op_core::Reversibility::Irreversible);
    }

    #[test]
    fn wifi_connect_and_delete() {
        let (fake, svc) = setup();
        svc.wifi_connect("Corner Cafe").unwrap();
        assert_eq!(fake.connected_wifi().as_deref(), Some("Corner Cafe"));
        assert!(matches!(
            svc.wifi_connect("Nope"),
            Err(NetError::NotFound(_))
        ));
        assert!(matches!(svc.wifi_connect(""), Err(NetError::Invalid(_))));

        let change = svc.wifi_delete("Corner Cafe").unwrap();
        assert_eq!(change.reversibility, op_core::Reversibility::Irreversible);
        assert!(!fake.wifi_names().contains(&"Corner Cafe".to_string()));
        assert_eq!(fake.connected_wifi(), None);
    }

    #[test]
    fn group_policy_wifi_profile_cannot_be_deleted() {
        let (fake, svc) = setup();
        let err = svc.wifi_delete("Corp").unwrap_err();
        assert!(err.needs_admin());
        assert!(fake.wifi_names().contains(&"Corp".to_string()));
    }

    #[test]
    fn applier_validates_area_key_and_value() {
        let (_fake, svc) = setup();
        let mut a = NetApplier::new(AREA_DNS, svc.clone());
        let op = |area: &str, key: &str, before: Value, after: Value| ChangeOp {
            area: area.into(),
            key: key.into(),
            scope: Scope::Machine,
            before,
            after,
        };
        let list = |v: &[&str]| Value::TextList(v.iter().map(|s| s.to_string()).collect());
        // Wrong area for this applier.
        assert!(matches!(
            a.apply(&op(
                AREA_HOSTS,
                "file",
                Value::Text("".into()),
                Value::Text("".into())
            )),
            Err(ApplyError::UnknownArea(_))
        ));
        // Bad key.
        assert!(matches!(
            a.apply(&op(AREA_DNS, "not a key", list(&[]), list(&[]))),
            Err(ApplyError::Invalid(_))
        ));
        let key = format!("{}/v4", eth());
        // Wrong value type.
        assert!(matches!(
            a.apply(&op(AREA_DNS, &key, Value::Bool(true), list(&[]))),
            Err(ApplyError::Invalid(_))
        ));
        // Garbage server text.
        assert!(matches!(
            a.apply(&op(AREA_DNS, &key, list(&["x"]), list(&[]))),
            Err(ApplyError::Invalid(_))
        ));
        // A well-formed op whose `before` does not match.
        assert!(matches!(
            a.apply(&op(AREA_DNS, &key, list(&["9.9.9.9"]), list(&[]))),
            Err(ApplyError::Conflict(_))
        ));
        // Unknown area through the service.
        assert!(matches!(
            svc.apply(&op("net.nope", "k", Value::Absent, Value::Absent)),
            Err(ApplyError::UnknownArea(_))
        ));
    }

    #[test]
    fn every_area_has_an_applier_name() {
        assert_eq!(AREAS.len(), 6);
        let unique: std::collections::HashSet<_> = AREAS.iter().collect();
        assert_eq!(unique.len(), AREAS.len());
    }

    #[test]
    fn failed_read_is_reported_not_swallowed() {
        let (fake, svc) = setup();
        fake.fail_next("dns", NetError::Os(Error::new("read", "x")));
        assert!(svc.set_dns(&eth(), &DnsState::default()).is_err());
        assert!(fake.writes().is_empty());
    }

    #[test]
    fn with_machine_swaps_only_the_machine_writer() {
        let (fake, svc) = setup();
        let other = Arc::new(FakeNetwork::sample());
        other.set_helper_available(false);
        let svc2 = svc.with_machine(other);
        assert!(svc.helper_available());
        assert!(!svc2.helper_available());
        assert!(svc2.adapters().is_ok());
        assert!(fake.log().iter().any(|l| l == "read:adapters"));
    }
}
