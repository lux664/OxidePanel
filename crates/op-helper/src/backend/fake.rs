//! In-memory backends for tests: one shared [`FakeSystem`] that every fake
//! backend reads and writes, with a counter of writes so tests can assert
//! that a refused request changed nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use op_proto::{
    AdapterGuid, DnsConfig, Guid, IpFamily, Ipv4Config, MachineStartupId, NetworkCategory,
    NetworkId, PowerSettingId, PowerSource, ServiceName, ServiceState, StartType, StubState,
    TimeZoneId, TimeZoneSetting, WlanProfileName,
};

use super::*;

/// One fake adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAdapter {
    pub dns_v4: DnsConfig,
    pub dns_v6: DnsConfig,
    pub ipv4: Ipv4Config,
    pub enabled: bool,
}

impl Default for FakeAdapter {
    fn default() -> Self {
        Self {
            dns_v4: DnsConfig { servers: vec![] },
            dns_v6: DnsConfig { servers: vec![] },
            ipv4: Ipv4Config::Dhcp,
            enabled: true,
        }
    }
}

/// How a fake service reacts to start and stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FakeServiceBehaviour {
    /// Reaches the target state at once.
    #[default]
    Prompt,
    /// Stays pending forever: exercises the bounded wait.
    Stuck,
    /// Accepts the command but stays as it was (still Running after a
    /// stop, say) for the whole wait: the command may still land.
    Unmoved,
}

/// The whole fake machine.
#[derive(Debug, Default)]
pub struct FakeSystem {
    pub adapters: HashMap<AdapterGuid, FakeAdapter>,
    pub networks: HashMap<NetworkId, NetworkCategory>,
    pub wlan: HashMap<(Guid, String), Vec<u8>>,
    pub services: HashMap<String, ServiceInfo>,
    pub service_behaviour: HashMap<String, FakeServiceBehaviour>,
    pub startup: HashMap<MachineStartupId, StartupEntry>,
    pub hibernation: bool,
    pub fast_startup: bool,
    pub power_schemes: BTreeSet<[u8; 16]>,
    pub power_values: HashMap<([u8; 16], PowerSettingId, PowerSource), u32>,
    pub power_ranges: HashMap<PowerSettingId, PowerRange>,
    pub hosts: Vec<u8>,
    pub dns_flushes: u32,
    pub auto_time: bool,
    pub auto_time_zone: bool,
    pub time_zone: Option<TimeZoneSetting>,
    /// The system's zone list.
    pub zones: BTreeSet<String>,
    pub time_syncs: u32,
    /// Syncs answer "asked, not confirmed" (protocol 6 C.4).
    pub time_sync_unconfirmed: bool,
    /// Every instant the clock was set to.
    pub clock_sets: Vec<i64>,
    /// Number of successful write calls on any fake backend.
    pub writes: u32,
    /// If set, the next write fails with this Win32 error (and is not
    /// counted).
    pub fail_next_write: Option<u32>,
    /// The next write is refused by the backend (`BackendError::Refused`),
    /// as a backend re-running its own check at write time would.
    pub refuse_next_write: Option<&'static str>,
    // Protocol 6.
    /// Machine variables by upper-cased name: stored name, type, raw bytes
    /// (any bytes: odd lengths, embedded NULs, lone surrogates).
    pub env: BTreeMap<String, (String, u32, Vec<u8>)>,
    /// The digest key file (`None`: missing).
    pub env_key: Option<EnvKey>,
    /// Keys created.
    pub env_keys_created: u32,
    /// `payload\` fails its read check (A.8).
    pub payload_readable_by_others: bool,
    /// The two IFEO `control.exe` keys and the stub (B.9).
    pub ifeo: FakeIfeo,
}

/// One IFEO operation, for failure injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfeoOp {
    CreateKey,
    SetDebugger,
    DeleteDebugger,
    DeleteKey,
}

/// The fake IFEO keys (B.9): two keys, or one seen from both views when
/// `shared`, a stub state, and failures injected per operation and view.
#[derive(Debug, Clone)]
pub struct FakeIfeo {
    pub keys: [ifeo::RawIfeoKey; 2],
    /// One key behind both views (B.11's open question).
    pub shared: bool,
    pub stub: StubState,
    /// The stub's canonical path.
    pub stub_path: String,
    /// Each entry fails the next matching call with that Win32 error.
    pub fail: Vec<(IfeoOp, ifeo::IfeoBitness, u32)>,
}

impl Default for FakeIfeo {
    fn default() -> Self {
        Self {
            keys: Default::default(),
            shared: false,
            stub: StubState::Ready,
            stub_path: FAKE_STUB.into(),
            fail: Vec::new(),
        }
    }
}

/// The fake stub's canonical path.
pub const FAKE_STUB: &str = r"C:\Program Files\OxidePanel\oxide-redirect.exe";

impl FakeIfeo {
    fn index(&self, view: ifeo::IfeoBitness) -> usize {
        match view {
            _ if self.shared => 0,
            ifeo::IfeoBitness::Native => 0,
            ifeo::IfeoBitness::Wow32 => 1,
        }
    }

    pub fn key(&mut self, view: ifeo::IfeoBitness) -> &mut ifeo::RawIfeoKey {
        let i = self.index(view);
        &mut self.keys[i]
    }

    /// Folders under `C:\Program Files` count as admin-only-writable; one
    /// whose name contains `Gone` as missing.
    pub fn folder(dir: &str) -> ifeo::OldFolder {
        let d = dir.to_uppercase();
        if d.contains("GONE") {
            ifeo::OldFolder::Missing
        } else if d.starts_with(r"C:\PROGRAM FILES") {
            ifeo::OldFolder::AdminOnly
        } else {
            ifeo::OldFolder::Other
        }
    }
}

impl FakeSystem {
    fn write(&mut self) -> BResult<()> {
        if let Some(code) = self.fail_next_write.take() {
            return Err(BackendError::Os(code));
        }
        if let Some(why) = self.refuse_next_write.take() {
            return Err(BackendError::Refused(why));
        }
        self.writes += 1;
        Ok(())
    }
}

/// A handle to the shared fake machine.
pub type SharedFake = Arc<Mutex<FakeSystem>>;

fn lock(s: &SharedFake) -> MutexGuard<'_, FakeSystem> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

/// All fake backends over one shared machine, with `binaries` as the
/// binary-location policy.
pub fn backends(shared: &SharedFake, binaries: FakeBinaries) -> Backends {
    Backends {
        net: Box::new(FakeNet(shared.clone())),
        services: Box::new(FakeServices(shared.clone())),
        startup: Box::new(FakeStartup(shared.clone())),
        power: Box::new(FakePower(shared.clone())),
        hosts: Box::new(FakeHosts(shared.clone())),
        time: Box::new(FakeTime(shared.clone())),
        binaries: Box::new(binaries),
        env: Box::new(FakeEnv(shared.clone())),
        vault: Box::new(FakeVault(shared.clone())),
        ifeo: Box::new(FakeIfeoOs(shared.clone())),
    }
}

/// Machine variables over [`FakeSystem::env`].
pub struct FakeEnv(pub SharedFake);
/// The digest key and `payload\` check over [`FakeSystem`].
pub struct FakeVault(pub SharedFake);

impl MachineEnvBackend for FakeEnv {
    fn read(&self, name: &str) -> BResult<Option<RawEnv>> {
        Ok(lock(&self.0)
            .env
            .get(&name.to_ascii_uppercase())
            .map(|(n, t, d)| RawEnv {
                stored_name: n.clone(),
                reg_type: *t,
                data: d.clone(),
            }))
    }
    fn write(&mut self, stored_name: &str, reg_type: u32, data: &[u8]) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        // Like the registry: an existing value keeps its stored spelling.
        let key = stored_name.to_ascii_uppercase();
        let name = s
            .env
            .get(&key)
            .map_or_else(|| stored_name.to_owned(), |(n, ..)| n.clone());
        s.env.insert(key, (name, reg_type, data.to_vec()));
        Ok(())
    }
    fn delete(&mut self, stored_name: &str) -> BResult<()> {
        let mut s = lock(&self.0);
        if !s.env.contains_key(&stored_name.to_ascii_uppercase()) {
            return Err(BackendError::Os(2));
        }
        s.write()?;
        s.env.remove(&stored_name.to_ascii_uppercase());
        Ok(())
    }
}

impl EnvVault for FakeVault {
    fn private(&self) -> BResult<bool> {
        Ok(!lock(&self.0).payload_readable_by_others)
    }
    fn load_key(&self) -> BResult<EnvKey> {
        Ok(lock(&self.0).env_key.clone().unwrap_or(EnvKey::Missing))
    }
    fn create_key(&mut self) -> BResult<[u8; 32]> {
        let mut s = lock(&self.0);
        if s.env_key.is_some() {
            // `create_new` on an existing file.
            return Err(BackendError::Os(80));
        }
        s.env_keys_created += 1;
        // Varied bytes, so a search for the key cannot match by accident.
        let n = s.env_keys_created as u8;
        let key: [u8; 32] =
            std::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ n.wrapping_mul(101) ^ 0x5A);
        s.env_key = Some(EnvKey::Key(key));
        Ok(key)
    }
}

/// The IFEO keys over [`FakeSystem::ifeo`].
pub struct FakeIfeoOs(pub SharedFake);

impl FakeIfeoOs {
    /// Runs one write: an injected failure for this call, else the shared
    /// write counter and its failures.
    fn op<T>(
        &self,
        op: IfeoOp,
        view: ifeo::IfeoBitness,
        f: impl FnOnce(&mut ifeo::RawIfeoKey) -> T,
    ) -> BResult<T> {
        let mut s = lock(&self.0);
        if let Some(i) = s.ifeo.fail.iter().position(|f| f.0 == op && f.1 == view) {
            let code = s.ifeo.fail.remove(i).2;
            return Err(BackendError::Os(code));
        }
        s.write()?;
        Ok(f(s.ifeo.key(view)))
    }
}

impl ifeo::IfeoOs for FakeIfeoOs {
    fn read(&self, view: ifeo::IfeoBitness) -> BResult<ifeo::IfeoRead> {
        let mut s = lock(&self.0);
        let expected = s.ifeo.stub_path.clone();
        Ok(ifeo::classify(
            s.ifeo.key(view),
            Some(&expected),
            &FakeIfeo::folder,
        ))
    }
    fn create_key(&mut self, view: ifeo::IfeoBitness) -> BResult<bool> {
        self.op(IfeoOp::CreateKey, view, |k| {
            !std::mem::replace(&mut k.present, true)
        })
    }
    fn set_debugger(&mut self, view: ifeo::IfeoBitness, stub: &ifeo::StubPath) -> BResult<()> {
        let value = op_proto::env::request_data(&stub.debugger_value());
        let set = self.op(IfeoOp::SetDebugger, view, |k| {
            k.present
                .then(|| k.debugger = Some((op_proto::env::REG_SZ, value)))
        })?;
        set.ok_or(BackendError::Os(2))
    }
    fn delete_debugger(&mut self, view: ifeo::IfeoBitness) -> BResult<()> {
        self.op(IfeoOp::DeleteDebugger, view, |k| k.debugger = None)
    }
    fn delete_key_if_empty(&mut self, view: ifeo::IfeoBitness) -> BResult<bool> {
        self.op(IfeoOp::DeleteKey, view, |k| {
            let empty = k.present
                && k.debugger.is_none()
                && !k.other_content
                && !k.use_filter
                && !k.monitor_process
                && !k.filter_debugger;
            if empty {
                *k = ifeo::RawIfeoKey::default();
            }
            empty
        })
    }
    fn stub(&self) -> BResult<ifeo::Stub> {
        let s = lock(&self.0);
        Ok(match s.ifeo.stub {
            StubState::Ready => {
                ifeo::Stub::Ready(ifeo::StubPath::checked(s.ifeo.stub_path.clone()))
            }
            other => ifeo::Stub::Refused(other),
        })
    }
}

pub struct FakeNet(pub SharedFake);
pub struct FakeServices(pub SharedFake);
pub struct FakeStartup(pub SharedFake);
pub struct FakePower(pub SharedFake);
pub struct FakeHosts(pub SharedFake);
pub struct FakeTime(pub SharedFake);

impl TimeBackend for FakeTime {
    fn auto_time(&self) -> BResult<bool> {
        Ok(lock(&self.0).auto_time)
    }
    fn set_auto_time(&mut self, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.auto_time = enabled;
        Ok(())
    }
    fn auto_time_zone(&self) -> BResult<bool> {
        Ok(lock(&self.0).auto_time_zone)
    }
    fn set_auto_time_zone(&mut self, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.auto_time_zone = enabled;
        Ok(())
    }
    fn sync_now(&mut self) -> BResult<SyncOutcome> {
        let mut s = lock(&self.0);
        s.write()?;
        s.time_syncs += 1;
        Ok(if s.time_sync_unconfirmed {
            SyncOutcome::Requested
        } else {
            SyncOutcome::Done
        })
    }
    fn time_zone(&self) -> BResult<TimeZoneSetting> {
        lock(&self.0).time_zone.clone().ok_or(BackendError::Os(2))
    }
    fn zone_exists(&self, zone: &TimeZoneId) -> BResult<bool> {
        Ok(lock(&self.0).zones.contains(&zone.0))
    }
    fn set_time_zone(&mut self, setting: &TimeZoneSetting) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.time_zone = Some(setting.clone());
        Ok(())
    }
    fn set_system_time(&mut self, unix_seconds: i64) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.clock_sets.push(unix_seconds);
        Ok(())
    }
}

impl NetBackend for FakeNet {
    fn flush_dns_cache(&mut self) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.dns_flushes += 1;
        Ok(())
    }
    fn dns(&self, adapter: AdapterGuid, family: IpFamily) -> BResult<Option<DnsConfig>> {
        Ok(lock(&self.0).adapters.get(&adapter).map(|a| match family {
            IpFamily::V4 => a.dns_v4.clone(),
            IpFamily::V6 => a.dns_v6.clone(),
        }))
    }
    fn set_dns(&mut self, adapter: AdapterGuid, family: IpFamily, cfg: &DnsConfig) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        let a = s.adapters.get_mut(&adapter).ok_or(BackendError::Os(2))?;
        match family {
            IpFamily::V4 => a.dns_v4 = cfg.clone(),
            IpFamily::V6 => a.dns_v6 = cfg.clone(),
        }
        Ok(())
    }
    fn ipv4(&self, adapter: AdapterGuid) -> BResult<Option<Ipv4Config>> {
        Ok(lock(&self.0).adapters.get(&adapter).map(|a| a.ipv4))
    }
    fn set_ipv4(&mut self, adapter: AdapterGuid, cfg: &Ipv4Config) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.adapters
            .get_mut(&adapter)
            .ok_or(BackendError::Os(2))?
            .ipv4 = *cfg;
        Ok(())
    }
    fn adapter_enabled(&self, adapter: AdapterGuid) -> BResult<Option<bool>> {
        Ok(lock(&self.0).adapters.get(&adapter).map(|a| a.enabled))
    }
    fn set_adapter_enabled(&mut self, adapter: AdapterGuid, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.adapters
            .get_mut(&adapter)
            .ok_or(BackendError::Os(2))?
            .enabled = enabled;
        Ok(())
    }
    fn network_category(&self, network: NetworkId) -> BResult<Option<NetworkCategory>> {
        Ok(lock(&self.0).networks.get(&network).copied())
    }
    fn set_network_category(&mut self, network: NetworkId, c: NetworkCategory) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        *s.networks.get_mut(&network).ok_or(BackendError::Os(2))? = c;
        Ok(())
    }
    fn wlan_profile(&self, interface: Guid, name: &WlanProfileName) -> BResult<Option<Vec<u8>>> {
        Ok(lock(&self.0)
            .wlan
            .get(&(interface, name.0.clone()))
            .cloned())
    }
    fn delete_wlan_profile(&mut self, interface: Guid, name: &WlanProfileName) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.wlan
            .remove(&(interface, name.0.clone()))
            .map(|_| ())
            .ok_or(BackendError::Os(2))
    }
    fn restore_wlan_profile(&mut self, interface: Guid, xml: &[u8]) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        // The profile's name is its first `<name>` element.
        let text = String::from_utf8_lossy(xml);
        let name = text
            .split_once("<name>")
            .and_then(|(_, rest)| rest.split_once("</name>"))
            .map(|(n, _)| n.to_owned())
            .unwrap_or_default();
        s.wlan.insert((interface, name), xml.to_vec());
        Ok(())
    }
}

impl ServiceBackend for FakeServices {
    fn query(&self, name: &ServiceName) -> BResult<Option<ServiceInfo>> {
        Ok(lock(&self.0).services.get(&name.0).cloned())
    }
    fn set_start_type(&mut self, name: &ServiceName, start: StartType) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.services
            .get_mut(&name.0)
            .ok_or(BackendError::Os(1060))?
            .start_type = Some(start);
        Ok(())
    }
    fn start(&mut self, name: &ServiceName) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        let behaviour = s
            .service_behaviour
            .get(&name.0)
            .copied()
            .unwrap_or_default();
        let svc = s.services.get_mut(&name.0).ok_or(BackendError::Os(1060))?;
        if svc.start_type == Some(StartType::Disabled) {
            return Err(BackendError::Os(1058)); // ERROR_SERVICE_DISABLED
        }
        svc.state = match behaviour {
            FakeServiceBehaviour::Prompt => ServiceState::Running,
            FakeServiceBehaviour::Stuck => ServiceState::StartPending,
            FakeServiceBehaviour::Unmoved => svc.state,
        };
        Ok(())
    }
    fn stop(&mut self, name: &ServiceName) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        let behaviour = s
            .service_behaviour
            .get(&name.0)
            .copied()
            .unwrap_or_default();
        let svc = s.services.get_mut(&name.0).ok_or(BackendError::Os(1060))?;
        svc.state = match behaviour {
            FakeServiceBehaviour::Prompt => ServiceState::Stopped,
            FakeServiceBehaviour::Stuck => ServiceState::StopPending,
            FakeServiceBehaviour::Unmoved => svc.state,
        };
        Ok(())
    }
    fn state(&self, name: &ServiceName) -> BResult<ServiceState> {
        lock(&self.0)
            .services
            .get(&name.0)
            .map(|s| s.state)
            .ok_or(BackendError::Os(1060))
    }
}

impl StartupBackend for FakeStartup {
    fn read(&self, id: &MachineStartupId) -> BResult<Option<StartupEntry>> {
        Ok(lock(&self.0).startup.get(id).cloned())
    }
    fn set_enabled(&mut self, id: &MachineStartupId, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.startup.get_mut(id).ok_or(BackendError::Os(2))?.enabled = enabled;
        Ok(())
    }
    fn backup(&self, id: &MachineStartupId) -> BResult<Vec<u8>> {
        let s = lock(&self.0);
        let e = s.startup.get(id).ok_or(BackendError::Os(2))?;
        // enabled flag, then executable path line, then data.
        let mut out = vec![u8::from(e.enabled)];
        let exe = e
            .executable
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        out.extend_from_slice(exe.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(&e.data);
        Ok(out)
    }
    fn delete(&mut self, id: &MachineStartupId) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.startup.remove(id).map(|_| ()).ok_or(BackendError::Os(2))
    }
    fn restore(&mut self, id: &MachineStartupId, backup: &[u8]) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        let (&flag, rest) = backup.split_first().ok_or(BackendError::Os(13))?;
        let nl = rest
            .iter()
            .position(|&b| b == b'\n')
            .ok_or(BackendError::Os(13))?;
        let exe = String::from_utf8_lossy(&rest[..nl]).into_owned();
        s.startup.insert(
            id.clone(),
            StartupEntry {
                enabled: flag == 1,
                data: rest[nl + 1..].to_vec(),
                executable: (!exe.is_empty()).then(|| PathBuf::from(exe)),
            },
        );
        Ok(())
    }
}

impl PowerBackend for FakePower {
    fn hibernation(&self) -> BResult<bool> {
        Ok(lock(&self.0).hibernation)
    }
    fn set_hibernation(&mut self, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.hibernation = enabled;
        Ok(())
    }
    fn fast_startup(&self) -> BResult<bool> {
        Ok(lock(&self.0).fast_startup)
    }
    fn set_fast_startup(&mut self, enabled: bool) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.fast_startup = enabled;
        Ok(())
    }
    fn power_value(
        &self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
    ) -> BResult<Option<u32>> {
        let s = lock(&self.0);
        if !s.power_schemes.contains(&scheme.0) {
            return Ok(None);
        }
        Ok(Some(
            s.power_values
                .get(&(scheme.0, setting, source))
                .copied()
                .unwrap_or(0),
        ))
    }
    fn power_range(&self, setting: PowerSettingId) -> BResult<PowerRange> {
        lock(&self.0)
            .power_ranges
            .get(&setting)
            .copied()
            .ok_or(BackendError::Os(2))
    }
    fn set_power_value(
        &mut self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        value: u32,
    ) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.power_values.insert((scheme.0, setting, source), value);
        Ok(())
    }
}

impl HostsBackend for FakeHosts {
    fn read(&self) -> BResult<Vec<u8>> {
        Ok(lock(&self.0).hosts.clone())
    }
    fn write(&mut self, bytes: &[u8]) -> BResult<()> {
        let mut s = lock(&self.0);
        s.write()?;
        s.hosts = bytes.to_vec();
        Ok(())
    }
}

/// A fake binary-location policy: paths listed in `admin_only` pass, every
/// other path fails; `%VAR%` expands from `env`.
#[derive(Debug, Clone)]
pub struct FakeBinaries {
    pub admin_only: BTreeSet<PathBuf>,
    pub env: HashMap<String, String>,
    pub system_root: PathBuf,
}

impl Default for FakeBinaries {
    fn default() -> Self {
        Self {
            admin_only: BTreeSet::new(),
            env: HashMap::new(),
            system_root: PathBuf::from(r"C:\Windows"),
        }
    }
}

impl BinaryPolicy for FakeBinaries {
    fn check_admin_only_writable(&self, path: &Path) -> Result<(), String> {
        let lower = path.display().to_string().to_ascii_lowercase();
        if self
            .admin_only
            .iter()
            .any(|p| p.display().to_string().to_ascii_lowercase() == lower)
        {
            Ok(())
        } else {
            Err(format!("{} is user-writable", path.display()))
        }
    }

    fn expand_env(&self, s: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = s;
        while let Some(start) = rest.find('%') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let end = after.find('%')?;
            let name = &after[..end];
            let value = self
                .env
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)?;
            out.push_str(value);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }

    fn system_root(&self) -> PathBuf {
        self.system_root.clone()
    }
}

/// A fixed clock.
#[derive(Debug, Clone, Copy)]
pub struct FakeClock(pub u64);

impl Clock for FakeClock {
    fn now_unix_ms(&self) -> u64 {
        self.0
    }
}
