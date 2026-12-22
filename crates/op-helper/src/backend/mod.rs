//! The seams between request semantics and the operating system (design
//! section 9). Every area is a trait; [`fake`] implements all of them over
//! in-memory state for tests, and [`real`] implements them over Win32 for
//! the shipping helper (written for review, never run by tests).
//!
//! Backends do what they are told and report what they see. They make no
//! policy decisions: validation, expected-state checks, denylists and the
//! binary-location policy all live in [`crate::handler`].

pub mod fake;
pub mod ifeo;
#[cfg(windows)]
pub mod real;

use std::path::{Path, PathBuf};

use op_proto::{
    AdapterGuid, DnsConfig, Guid, IpFamily, Ipv4Config, MachineStartupId, NetworkCategory,
    NetworkId, PowerSettingId, PowerSource, ServiceName, ServiceState, StartType, TimeZoneId,
    TimeZoneSetting, WlanProfileName,
};

/// A backend failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// A Win32 error or HRESULT.
    Os(u32),
    /// This backend has no implementation for the operation yet.
    NotImplemented,
    /// This machine cannot do it (no such hardware or OS component).
    Unsupported,
    /// The live state is one the backend cannot restore exactly, so it
    /// refuses to change it rather than make an undo that loses information
    /// (for example a domain time source). Nothing was written.
    Refused(&'static str),
}

pub type BResult<T> = Result<T, BackendError>;

/// An adapter's IPv4 state as journal records see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv4State {
    Config(Ipv4Config),
    /// Connected, but no complete configuration the helper could restore:
    /// DHCP off and no IPv4 address (what a static change and its rollback
    /// that both failed can leave), or DHCP with a configured gateway route
    /// left behind (a lease slower than the wait after a switch to DHCP).
    /// Recorded as `Absent`. A request that expects DHCP (what the UI reads
    /// here) is accepted and finishes the job: never a dead end.
    Incomplete,
}

/// Machine-wide network settings.
pub trait NetBackend: Send {
    /// `None` if the adapter does not exist.
    fn dns(&self, adapter: AdapterGuid, family: IpFamily) -> BResult<Option<DnsConfig>>;
    fn set_dns(&mut self, adapter: AdapterGuid, family: IpFamily, cfg: &DnsConfig) -> BResult<()>;
    fn ipv4(&self, adapter: AdapterGuid) -> BResult<Option<Ipv4Config>>;
    /// The state journal records and stale checks use. Unlike
    /// [`NetBackend::ipv4`] it never reports a configuration it cannot
    /// describe exactly: such a state is an error (`Refused` with the
    /// reason), so a record reading it becomes `Unknown`. The default
    /// trusts `ipv4`.
    fn ipv4_state(&self, adapter: AdapterGuid) -> BResult<Option<Ipv4State>> {
        Ok(self.ipv4(adapter)?.map(Ipv4State::Config))
    }
    fn set_ipv4(&mut self, adapter: AdapterGuid, cfg: &Ipv4Config) -> BResult<()>;
    fn adapter_enabled(&self, adapter: AdapterGuid) -> BResult<Option<bool>>;
    fn set_adapter_enabled(&mut self, adapter: AdapterGuid, enabled: bool) -> BResult<()>;
    fn network_category(&self, network: NetworkId) -> BResult<Option<NetworkCategory>>;
    fn set_network_category(&mut self, network: NetworkId, c: NetworkCategory) -> BResult<()>;
    /// The all-user profile's XML (with its key, encrypted), or `None`.
    fn wlan_profile(&self, interface: Guid, name: &WlanProfileName) -> BResult<Option<Vec<u8>>>;
    fn delete_wlan_profile(&mut self, interface: Guid, name: &WlanProfileName) -> BResult<()>;
    /// Re-creates a profile from XML the helper itself saved.
    fn restore_wlan_profile(&mut self, interface: Guid, xml: &[u8]) -> BResult<()>;
    /// Empties the DNS resolver cache.
    fn flush_dns_cache(&mut self) -> BResult<()>;

    // Refusals that depend on live state, run by the handler while planning,
    // before anything is journalled or written. The setters may repeat them.
    // `Err(Refused)` becomes `PolicyDenied`; the default accepts.

    fn check_dns(&self, _adapter: AdapterGuid, _family: IpFamily, _to: &DnsConfig) -> BResult<()> {
        Ok(())
    }
    fn check_ipv4(&self, _adapter: AdapterGuid, _to: &Ipv4Config) -> BResult<()> {
        Ok(())
    }
    fn check_adapter_enabled(&self, _adapter: AdapterGuid, _to: bool) -> BResult<()> {
        Ok(())
    }
    fn check_network_category(&self, _network: NetworkId, _to: NetworkCategory) -> BResult<()> {
        Ok(())
    }
}

/// How a clock sync ended (protocol 6 C.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Windows confirmed it.
    Done,
    /// Asked; not confirmed within the bounded wait. It may still finish.
    Requested,
}

/// Date and time settings that need administrator rights.
pub trait TimeBackend: Send {
    /// Automatic time (the Windows Time service's NTP client).
    fn auto_time(&self) -> BResult<bool>;
    fn set_auto_time(&mut self, enabled: bool) -> BResult<()>;
    /// "Set time zone automatically" (`tzautoupdate`).
    fn auto_time_zone(&self) -> BResult<bool>;
    fn set_auto_time_zone(&mut self, enabled: bool) -> BResult<()>;
    /// Asks the Windows Time service to synchronise now.
    fn sync_now(&mut self) -> BResult<SyncOutcome>;
    fn time_zone(&self) -> BResult<TimeZoneSetting>;
    /// True if `zone` is in the system's own zone list.
    fn zone_exists(&self, zone: &TimeZoneId) -> BResult<bool>;
    fn set_time_zone(&mut self, setting: &TimeZoneSetting) -> BResult<()>;
    /// Sets the clock to a UTC instant (already range-checked).
    fn set_system_time(&mut self, unix_seconds: i64) -> BResult<()>;

    /// Refusals for automatic time and time zone, run while planning (see
    /// [`NetBackend::check_dns`]). The default accepts.
    fn check_auto_time(&self, _to: bool) -> BResult<()> {
        Ok(())
    }
    fn check_auto_time_zone(&self, _to: bool) -> BResult<()> {
        Ok(())
    }
    /// The raw values behind [`TimeBackend::auto_time`], saved with the
    /// journal record so undo restores them exactly; `None` if the backend
    /// keeps none (undo then uses `set_auto_time`).
    fn auto_time_state(&self) -> BResult<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Checks values [`TimeBackend::auto_time_state`] returned (from the
    /// journal) before an undo is journalled.
    fn check_auto_time_state(&self, _raw: &[u8]) -> BResult<()> {
        Ok(())
    }
    /// Writes back values [`TimeBackend::auto_time_state`] returned.
    fn restore_auto_time_state(&mut self, _raw: &[u8]) -> BResult<()> {
        Err(BackendError::NotImplemented)
    }
}

/// Kind of service, from `SERVICE_STATUS_PROCESS.dwServiceType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    OwnProcess,
    ShareProcess,
    /// Kernel or file-system driver: never touched.
    Driver,
    /// Anything else (per-user template, interactive, unknown).
    Other,
}

/// What the helper needs to know about a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub kind: ServiceKind,
    /// `None` for boot and system start types (drivers only).
    pub start_type: Option<StartType>,
    pub state: ServiceState,
    /// `SERVICE_CONFIG_LAUNCH_PROTECTED` is not `NONE`.
    pub launch_protected: bool,
    /// The raw `ImagePath` / `lpBinaryPathName`.
    pub image_path: String,
    /// `Parameters\ServiceDll`, for services hosted in svchost.
    pub service_dll: Option<String>,
    /// Names of dependent services that are not stopped.
    pub running_dependents: Vec<String>,
}

pub trait ServiceBackend: Send {
    fn query(&self, name: &ServiceName) -> BResult<Option<ServiceInfo>>;
    fn set_start_type(&mut self, name: &ServiceName, start: StartType) -> BResult<()>;
    /// Sends the start request; does not wait.
    fn start(&mut self, name: &ServiceName) -> BResult<()>;
    /// Sends the stop control; does not wait.
    fn stop(&mut self, name: &ServiceName) -> BResult<()>;
    /// Current state, for the bounded wait after start or stop.
    fn state(&self, name: &ServiceName) -> BResult<ServiceState>;
}

/// A machine-wide startup entry as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupEntry {
    /// From `Explorer\StartupApproved`; absent means enabled.
    pub enabled: bool,
    /// The value data (registry) or file bytes (`.lnk`), digested for
    /// `expected_data_digest`.
    pub data: Vec<u8>,
    /// The program the entry runs, if the backend could resolve it: the
    /// first token of the command line, or the shortcut's target.
    pub executable: Option<PathBuf>,
}

pub trait StartupBackend: Send {
    fn read(&self, id: &MachineStartupId) -> BResult<Option<StartupEntry>>;
    fn set_enabled(&mut self, id: &MachineStartupId, enabled: bool) -> BResult<()>;
    /// Opaque bytes from which [`StartupBackend::restore`] re-creates the
    /// entry exactly (value type and data, or file bytes).
    fn backup(&self, id: &MachineStartupId) -> BResult<Vec<u8>>;
    fn delete(&mut self, id: &MachineStartupId) -> BResult<()>;
    fn restore(&mut self, id: &MachineStartupId, backup: &[u8]) -> BResult<()>;
}

/// Range of a power setting, from `PowerReadValueMin/Max/Increment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerRange {
    pub min: u32,
    pub max: u32,
    pub increment: u32,
}

pub trait PowerBackend: Send {
    fn hibernation(&self) -> BResult<bool>;
    fn set_hibernation(&mut self, enabled: bool) -> BResult<()>;
    fn fast_startup(&self) -> BResult<bool>;
    fn set_fast_startup(&mut self, enabled: bool) -> BResult<()>;
    /// `None` if the scheme does not exist.
    fn power_value(
        &self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
    ) -> BResult<Option<u32>>;
    fn power_range(&self, setting: PowerSettingId) -> BResult<PowerRange>;
    fn set_power_value(
        &mut self,
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        value: u32,
    ) -> BResult<()>;
}

/// The hosts file, at the location the backend derives itself.
pub trait HostsBackend: Send {
    fn read(&self) -> BResult<Vec<u8>>;
    fn write(&mut self, bytes: &[u8]) -> BResult<()>;
}

/// The binary-location policy's view of the file system (6.2).
pub trait BinaryPolicy: Send {
    /// `Ok(())` if only administrators, SYSTEM or TrustedInstaller can
    /// change `path` or any directory above it; otherwise why not.
    fn check_admin_only_writable(&self, path: &Path) -> Result<(), String>;
    /// Expands `%VAR%` references the way the service control manager and
    /// Explorer do. `None` if a variable is undefined.
    fn expand_env(&self, s: &str) -> Option<String>;
    /// `%SystemRoot%`, derived by the backend (not from the environment).
    fn system_root(&self) -> PathBuf;
}

/// A stored machine variable, read raw (no expansion, no trimming): its
/// name as stored, its registry type and its data bytes exactly. `Debug`
/// shows the name and type only.
#[derive(Clone, PartialEq, Eq)]
pub struct RawEnv {
    pub stored_name: String,
    pub reg_type: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for RawEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RawEnv {{ stored_name: {:?}, reg_type: {}, data: <redacted> }}",
            self.stored_name, self.reg_type
        )
    }
}

/// Machine environment variables under the one fixed key
/// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`
/// (protocol 6 A.3, A.11). No method takes a key or a view.
pub trait MachineEnvBackend: Send {
    /// The value whose name equals `name` ignoring ASCII case.
    fn read(&self, name: &str) -> BResult<Option<RawEnv>>;
    /// Writes exactly these bytes with this type under `stored_name`.
    fn write(&mut self, stored_name: &str, reg_type: u32, data: &[u8]) -> BResult<()>;
    /// Deletes the value `stored_name`; a missing value is an error.
    fn delete(&mut self, stored_name: &str) -> BResult<()>;
}

/// The digest key as found (A.7).
#[derive(Clone, PartialEq, Eq)]
pub enum EnvKey {
    /// No key file exists.
    Missing,
    /// A key file exists but cannot be read, fails its DACL check or has
    /// the wrong size. Never replaced by the helper.
    Bad,
    Key([u8; 32]),
}

impl std::fmt::Debug for EnvKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EnvKey::Missing => "Missing",
            EnvKey::Bad => "Bad",
            EnvKey::Key(_) => "Key(<redacted>)",
        })
    }
}

/// The journal's private folder `payload\` as environment requests need
/// it: its read check and the digest key in it (A.7, A.8; the note's
/// `DigestKeyStore` and `PayloadAcl` in one trait, since both concern the
/// same folder).
pub trait EnvVault: Send {
    /// True if only SYSTEM, Administrators and TrustedInstaller can read
    /// `payload\` (A.8).
    fn private(&self) -> BResult<bool>;
    /// Loads the key, checking its DACL. Never creates one.
    fn load_key(&self) -> BResult<EnvKey>;
    /// Creates the key with `create_new` and an explicit protected DACL,
    /// reads it back and checks it. Only for a forward request, only when
    /// [`EnvVault::load_key`] said `Missing`.
    fn create_key(&mut self) -> BResult<[u8; 32]>;
}

/// Wall-clock time for journal records.
pub trait Clock: Send {
    fn now_unix_ms(&self) -> u64;
}

/// The real clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// Every backend the handler uses.
pub struct Backends {
    pub net: Box<dyn NetBackend>,
    pub services: Box<dyn ServiceBackend>,
    pub startup: Box<dyn StartupBackend>,
    pub power: Box<dyn PowerBackend>,
    pub hosts: Box<dyn HostsBackend>,
    pub time: Box<dyn TimeBackend>,
    pub binaries: Box<dyn BinaryPolicy>,
    // Protocol 6.
    pub env: Box<dyn MachineEnvBackend>,
    pub vault: Box<dyn EnvVault>,
    pub ifeo: Box<dyn ifeo::IfeoOs>,
}
