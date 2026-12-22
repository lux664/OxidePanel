//! Requests, replies and errors after the handshake (3.2, 3.4, 3.7).

use std::net::IpAddr;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::MAX_FRAME_LEN;
use crate::env::{EnvExpect, EnvName, EnvValue};
use crate::redirect::RedirectStatus;
use crate::types::*;

/// A request with its id. Ids start at 1 and strictly increase.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub id: u64,
    pub request: Request,
}

/// The answer to the request with the same id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseFrame {
    pub id: u64,
    pub result: Result<Reply, HelperError>,
}

/// The closed set of things the UI may ask the elevated helper to do.
///
/// Per-user operations are deliberately absent: the UI performs them itself,
/// because the helper may run as a different account (section 5). Machine
/// environment variables and the Control Panel redirect are protocol 6
/// (`docs/design/protocol-6.md`); the environment value is the one
/// owner-approved exception to the closed-set rule (A.3).
///
/// postcard encodes the variant index: append only, and bump
/// [`crate::PROTOCOL_VERSION`] with any change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    // ------------------------------------------------------------ session
    /// Liveness check. -> [`Reply::Pong`]
    Ping,
    /// The helper replies [`Reply::ShuttingDown`] and exits.
    Shutdown,

    // ------------------------------------------------------------ network
    /// Sets or clears (empty list) one family's DNS servers on an adapter.
    SetDnsServers {
        adapter: AdapterGuid,
        family: IpFamily,
        /// 0..=4 unicast addresses of `family`, no duplicates; DoH only as a
        /// preset (never [`DohPreset::Other`]).
        servers: Vec<DnsServer>,
        expected_current: DnsConfig,
    },
    SetIpv4Config {
        adapter: AdapterGuid,
        config: Ipv4Config,
        expected_current: Ipv4Config,
    },
    SetAdapterEnabled {
        adapter: AdapterGuid,
        enabled: bool,
        expected_current: bool,
    },
    SetNetworkCategory {
        network: NetworkId,
        /// `Public` or `Private`.
        category: NetworkCategory,
        expected_current: NetworkCategory,
    },
    /// Irreversible from the user's view: the UI confirms first. The helper
    /// keeps the profile XML so the journal can undo it.
    DeleteWlanProfile {
        interface: Guid,
        profile: WlanProfileName,
        /// [`crate::win::wlan_profile_digest`] of the profile XML the UI
        /// read: SHA-256 with the text inside `<keyMaterial>`, the XML
        /// declaration and whitespace between tags left out (since version 4).
        expected_profile_digest: [u8; 32],
    },

    // ------------------------------------------------------------ services
    SetServiceStartType {
        service: ServiceName,
        start_type: StartType,
        expected_current: StartType,
    },
    ControlService {
        service: ServiceName,
        action: ServiceAction,
        expected_state: ServiceState,
    },

    // ------------------------------------------------------------ startup (machine-wide only)
    SetMachineStartupEnabled {
        entry: MachineStartupId,
        enabled: bool,
        expected_current: bool,
    },
    /// Irreversible from the user's view: the UI confirms first.
    DeleteMachineStartupEntry {
        entry: MachineStartupId,
        /// SHA-256 of the current value data or `.lnk` bytes.
        expected_data_digest: [u8; 32],
    },

    // ------------------------------------------------------------ power
    SetHibernation {
        enabled: bool,
        expected_current: bool,
    },
    /// `HiberbootEnabled`.
    SetFastStartup {
        enabled: bool,
        expected_current: bool,
    },
    SetPowerSetting {
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        value: u32,
        expected_current: u32,
    },

    // ------------------------------------------------------------ hosts file
    /// Replaces the hosts file with these lines. Not in design 3.7; added
    /// from `docs/research/api-network.md` section 7. The helper derives the
    /// file's location; the request carries only typed lines.
    SetHostsFile {
        lines: Vec<HostsLine>,
        /// SHA-256 of the file bytes the UI parsed.
        expected_digest: [u8; 32],
    },

    // ------------------------------------------------------------ journal
    /// Undoes a machine change by journal id. Carries no values: the helper
    /// reads them from its own journal (7.4).
    UndoMachineChange { journal_id: u64 },

    // ------------------------------------------------------------ protocol 3
    /// Empties the DNS resolver cache. Not journalled (nothing to undo);
    /// answered with [`Reply::Done`].
    FlushDnsCache,
    /// Re-applies a change that [`Request::UndoMachineChange`] undid, by the
    /// original change's journal id. The helper finds the undo record in its
    /// own journal and undoes it, so values still never come from the UI.
    RedoMachineChange { journal_id: u64 },
    /// Automatic time: the Windows Time service's NTP client on or off.
    SetAutoTime {
        enabled: bool,
        expected_current: bool,
    },
    /// "Set time zone automatically": the `tzautoupdate` service's start
    /// type.
    SetAutoTimeZone {
        enabled: bool,
        expected_current: bool,
    },
    /// Asks the Windows Time service to synchronise now. Not journalled;
    /// answered with [`Reply::Done`].
    SyncTimeNow,
    /// Fallback for when the UI's own token may not set the time zone. The
    /// zone must be in the system's zone list.
    SetTimeZone {
        setting: TimeZoneSetting,
        expected_current: TimeZoneSetting,
    },
    /// Sets the system clock to this UTC instant, within
    /// [`MIN_SYSTEM_TIME`]..=[`MAX_SYSTEM_TIME`]. Not reversible (time moves
    /// on), so not journalled; answered with [`Reply::Done`].
    SetSystemTime { unix_seconds: i64 },

    // ------------------------------------------------------------ protocol 6
    /// Creates or changes a machine variable under
    /// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`
    /// (a constant). The value is stored as given (A.3).
    SetMachineEnvVar {
        name: EnvName,
        value: EnvValue,
        expected_current: EnvExpect,
    },
    /// Irreversible from the user's view: the UI confirms first.
    DeleteMachineEnvVar {
        name: EnvName,
        expected_current: EnvExpect,
    },
    /// Turns the Control Panel redirect on or off. The UI confirms twice
    /// before turning it on (part B).
    SetControlPanelRedirect { enabled: bool },
    /// Reads both IFEO views and the redirect program's state. ->
    /// [`Reply::ControlPanelRedirect`]
    GetControlPanelRedirect,
}

/// A successful answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Pong,
    ShuttingDown,
    Applied {
        journal_id: u64,
        before: Snapshot,
        after: Snapshot,
    },
    Undone {
        journal_id: u64,
        undoes: u64,
        before: Snapshot,
        after: Snapshot,
    },
    /// An action that changes nothing that can be undone (flush the DNS
    /// cache, sync the clock, set the clock) succeeded. Nothing journalled.
    Done,
    // Protocol 6.
    /// An action that is not journalled was handed to Windows, and Windows
    /// has not confirmed it within the helper's bound; it may still finish.
    /// Nothing to undo. Not an error. (`SyncTimeNow`.)
    Requested,
    /// The answer to [`Request::GetControlPanelRedirect`].
    ControlPanelRedirect(RedirectStatus),
}

/// A per-request failure. The session continues (3.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelperError {
    /// Static validation failed; `field` names the field.
    InvalidParameter { field: String, reason: String },
    /// The target does not exist now.
    NotFound { what: String },
    /// Live state differs from the request's expectation; nothing changed.
    Conflict { actual: Snapshot },
    /// Valid, but refused (protected service, user-writable binary, ...).
    PolicyDenied { reason: String },
    /// A Win32 error or HRESULT, including the codes in [`os_code`].
    /// `record` says whether the helper journalled the request and how: a
    /// failure before anything was written has no record; a write that
    /// failed has one, aborted (nothing changed) or unknown.
    Os { code: u32, record: WriteRecord },
    /// A bounded wait inside the helper expired (service start or stop).
    /// Always after the write was sent: `record` is the request's record.
    TimedOut {
        last_seen: Snapshot,
        record: WriteRecord,
    },
    /// Not available on this build or OS.
    Unsupported,
    /// The machine journal could not be read or written. Usually before
    /// anything was written (`record` is `NotRecorded`). After a write whose
    /// outcome could not be journalled, `record` is `Unknown`: the setting
    /// may have changed and the record is left pending; undo by its id
    /// settles it once the journal works again.
    JournalUnavailable { record: WriteRecord },
    /// This helper build has no implementation for the request yet.
    NotImplemented,
}

/// How the helper journalled a request that ended in [`HelperError::Os`] or
/// [`HelperError::TimedOut`] (version 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WriteRecord {
    /// The helper wrote no record for this request. Either it failed
    /// before its write began (a read, a check), so this request changed
    /// nothing; or it is one of the actions that are never journalled
    /// (`FlushDnsCache`, `SyncTimeNow`, `SetSystemTime`), whose single OS
    /// call failed. There is nothing to undo either way.
    NotRecorded,
    /// The record `journal_id` is closed as aborted: the setting reads as
    /// before. Nothing changed; there is nothing to undo.
    Aborted { journal_id: u64 },
    /// The record `journal_id` is unknown: the write was made or accepted
    /// and its outcome is not confirmed (it may land later, for example
    /// after a restart). `UndoMachineChange { journal_id }` settles it:
    /// refused with [`crate::refusal::NOT_YET`] while it has not taken
    /// effect, a conflict if the setting changed since, otherwise the record
    /// is settled as committed and undone.
    Unknown { journal_id: u64 },
}

impl WriteRecord {
    /// The record's journal id, if there is one.
    pub fn journal_id(self) -> Option<u64> {
        match self {
            WriteRecord::NotRecorded => None,
            WriteRecord::Aborted { journal_id } | WriteRecord::Unknown { journal_id } => {
                Some(journal_id)
            }
        }
    }
}

/// `HelperError::Os` codes with a meaning of their own. Each one is
/// journalled `Unknown`: the change may have taken effect, so the UI
/// re-reads the setting and says the outcome is unknown; undo settles the
/// record later from what is then live.
pub mod os_code {
    /// `ERROR_INVALID_STATE`: the write was accepted, but the setting did
    /// not read back as planned within a short retry.
    pub const UNCONFIRMED: u32 = 5023;
    /// `ERROR_RECOVERY_FAILURE`: the change failed part-way and putting the
    /// previous setting back failed too. The setting may be broken (for
    /// IPv4: no address); applying a full configuration again repairs it.
    pub const ROLLBACK_FAILED: u32 = 1279;
    /// `ERROR_SUCCESS_REBOOT_REQUIRED`: Windows accepted the change and
    /// finishes it at the next restart.
    pub const RESTART_REQUIRED: u32 = 3010;
}

impl HelperError {
    pub fn invalid(field: &str, reason: impl Into<String>) -> Self {
        HelperError::InvalidParameter {
            field: field.to_owned(),
            reason: reason.into(),
        }
    }

    pub fn policy(reason: impl Into<String>) -> Self {
        HelperError::PolicyDenied {
            reason: reason.into(),
        }
    }

    pub fn not_found(what: impl Into<String>) -> Self {
        HelperError::NotFound { what: what.into() }
    }

    /// An OS error with no journal record (failed before any write).
    pub fn os(code: u32) -> Self {
        HelperError::Os {
            code,
            record: WriteRecord::NotRecorded,
        }
    }

    /// The journal unavailable before anything was written.
    pub fn journal_unavailable() -> Self {
        HelperError::JournalUnavailable {
            record: WriteRecord::NotRecorded,
        }
    }

    /// How the helper journalled the request, for the three kinds that
    /// carry it (`Os`, `TimedOut`, `JournalUnavailable`); `None` for every
    /// other kind, which the helper only answers when the request left no
    /// open record (nothing written, or a record closed as aborted).
    pub fn record(&self) -> Option<WriteRecord> {
        match self {
            HelperError::Os { record, .. }
            | HelperError::TimedOut { record, .. }
            | HelperError::JournalUnavailable { record } => Some(*record),
            _ => None,
        }
    }
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelperError::InvalidParameter { field, reason } => {
                write!(f, "invalid {field}: {reason}")
            }
            HelperError::NotFound { what } => write!(f, "{what} not found"),
            HelperError::Conflict { actual } => {
                write!(f, "the setting changed meanwhile (now {actual:?})")
            }
            HelperError::PolicyDenied { reason } => write!(f, "refused: {reason}"),
            HelperError::Os { code, .. } => write!(f, "Windows error {code:#x}"),
            HelperError::TimedOut { last_seen, .. } => {
                write!(f, "timed out (last seen {last_seen:?})")
            }
            HelperError::Unsupported => f.write_str("not supported on this system"),
            HelperError::JournalUnavailable { .. } => {
                f.write_str("the machine journal is unavailable")
            }
            HelperError::NotImplemented => f.write_str("not implemented in this build"),
        }
    }
}

impl std::error::Error for HelperError {}

impl From<(&'static str, String)> for HelperError {
    fn from((field, reason): (&'static str, String)) -> Self {
        HelperError::invalid(field, reason)
    }
}

impl Request {
    /// True for requests that change machine state and are journalled.
    pub fn is_mutation(&self) -> bool {
        !matches!(
            self,
            Request::Ping
                | Request::Shutdown
                | Request::FlushDnsCache
                | Request::SyncTimeNow
                | Request::SetSystemTime { .. }
                | Request::GetControlPanelRedirect
        )
    }

    /// Static validation of every field: shape, length, character set,
    /// ranges and allowlists (3.6, step 1). Needs no live state. The helper
    /// runs it on every request before anything else; the UI may run it
    /// before sending.
    pub fn validate(&self) -> Result<(), HelperError> {
        match self {
            Request::Ping | Request::Shutdown => Ok(()),
            Request::SetDnsServers {
                family,
                servers,
                expected_current,
                ..
            } => {
                validate_dns_list("servers", *family, servers, false)?;
                validate_dns_list("expected_current", *family, &expected_current.servers, true)
            }
            Request::SetIpv4Config {
                config,
                expected_current,
                ..
            } => {
                validate_ipv4("config", config)?;
                validate_ipv4("expected_current", expected_current)
            }
            Request::SetAdapterEnabled { .. } => Ok(()),
            Request::SetNetworkCategory { category, .. } => {
                if *category == NetworkCategory::DomainAuthenticated {
                    return Err(HelperError::invalid(
                        "category",
                        "DomainAuthenticated is assigned by Windows, never set",
                    ));
                }
                Ok(())
            }
            Request::DeleteWlanProfile { profile, .. } => {
                Ok(check_name("profile", &profile.0, MAX_NAME_UNITS)?)
            }
            Request::SetServiceStartType { service, .. }
            | Request::ControlService { service, .. } => validate_service(service),
            Request::SetMachineStartupEnabled { entry, .. }
            | Request::DeleteMachineStartupEntry { entry, .. } => validate_startup_id(entry),
            Request::SetHibernation { .. } | Request::SetFastStartup { .. } => Ok(()),
            Request::SetPowerSetting { setting, value, .. } => {
                let Some(allowed) = allowed_power_setting(setting) else {
                    return Err(HelperError::invalid(
                        "setting",
                        "not a power setting the helper writes",
                    ));
                };
                if *value > allowed.max {
                    return Err(HelperError::invalid(
                        "value",
                        format!("must be 0..={}", allowed.max),
                    ));
                }
                Ok(())
            }
            Request::SetHostsFile { lines, .. } => validate_hosts(lines),
            Request::UndoMachineChange { journal_id }
            | Request::RedoMachineChange { journal_id } => {
                if *journal_id == 0 {
                    return Err(HelperError::invalid("journal_id", "journal ids start at 1"));
                }
                Ok(())
            }
            Request::FlushDnsCache
            | Request::SyncTimeNow
            | Request::SetAutoTime { .. }
            | Request::SetAutoTimeZone { .. } => Ok(()),
            Request::SetTimeZone {
                setting,
                expected_current,
            } => {
                if !setting.zone.is_well_formed() {
                    return Err(HelperError::invalid("setting.zone", "not a time zone id"));
                }
                if !expected_current.zone.is_well_formed() {
                    return Err(HelperError::invalid(
                        "expected_current.zone",
                        "not a time zone id",
                    ));
                }
                Ok(())
            }
            Request::SetSystemTime { unix_seconds } => {
                if !(MIN_SYSTEM_TIME..=MAX_SYSTEM_TIME).contains(unix_seconds) {
                    return Err(HelperError::invalid(
                        "unix_seconds",
                        "must be between 2020-01-01 and 2100-01-01 (UTC)",
                    ));
                }
                Ok(())
            }
            Request::SetMachineEnvVar { name, value, .. } => {
                check_env_name(name)?;
                // The reason names the rule, never the value.
                crate::env::check_env_text(&name.0, value.kind, &value.text.0)
                    .map_err(|why| HelperError::invalid("value", why))
            }
            Request::DeleteMachineEnvVar { name, .. } => check_env_name(name),
            Request::SetControlPanelRedirect { .. } | Request::GetControlPanelRedirect => Ok(()),
        }
    }
}

fn check_env_name(name: &EnvName) -> Result<(), HelperError> {
    name.check()
        .map_err(|why| HelperError::invalid("name", why))
}

fn validate_dns_list(
    field: &'static str,
    family: IpFamily,
    servers: &[DnsServer],
    allow_other_doh: bool,
) -> Result<(), HelperError> {
    if servers.len() > MAX_DNS_SERVERS {
        return Err(HelperError::invalid(
            field,
            format!("at most {MAX_DNS_SERVERS} servers"),
        ));
    }
    for (i, server) in servers.iter().enumerate() {
        let ip = &server.addr;
        if server.doh == DohPreset::Other && !allow_other_doh {
            return Err(HelperError::invalid(
                field,
                "only DNS over HTTPS presets can be set",
            ));
        }
        let family_ok = matches!(
            (family, ip),
            (IpFamily::V4, IpAddr::V4(_)) | (IpFamily::V6, IpAddr::V6(_))
        );
        if !family_ok {
            return Err(HelperError::invalid(
                field,
                format!("{ip} is not {family:?}"),
            ));
        }
        if !is_unicast(ip) {
            return Err(HelperError::invalid(field, format!("{ip} is not unicast")));
        }
        if servers[..i].iter().any(|s| s.addr == *ip) {
            return Err(HelperError::invalid(field, format!("{ip} is listed twice")));
        }
    }
    Ok(())
}

fn validate_ipv4(field: &'static str, c: &Ipv4Config) -> Result<(), HelperError> {
    let Ipv4Config::Static {
        address,
        prefix_len,
        gateway,
    } = c
    else {
        return Ok(());
    };
    if !(1..=32).contains(prefix_len) {
        return Err(HelperError::invalid(field, "prefix length must be 1..=32"));
    }
    if !is_host_v4(address) {
        return Err(HelperError::invalid(
            field,
            format!("{address} is not a host address"),
        ));
    }
    if let Some(gw) = gateway {
        if !is_host_v4(gw) || gw == address {
            return Err(HelperError::invalid(
                field,
                format!("{gw} is not a usable gateway"),
            ));
        }
        let mask = v4_mask(*prefix_len);
        if u32::from(*gw) & mask != u32::from(*address) & mask {
            return Err(HelperError::invalid(
                field,
                format!("gateway {gw} is outside {address}/{prefix_len}"),
            ));
        }
    }
    Ok(())
}

fn validate_service(s: &ServiceName) -> Result<(), HelperError> {
    if !s.is_well_formed() {
        return Err(HelperError::invalid(
            "service",
            "must be 1..=256 characters of A-Z, a-z, 0-9, '_', '.', '-'",
        ));
    }
    Ok(())
}

fn validate_startup_id(id: &MachineStartupId) -> Result<(), HelperError> {
    check_name("entry.name", &id.name, MAX_NAME_UNITS)?;
    if id.location == MachineStartupLocation::CommonStartupFolder {
        let n = &id.name;
        let bad = n.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            || n.contains("..")
            || n.ends_with('.')
            || n.ends_with(' ')
            || n.trim().is_empty();
        if bad {
            return Err(HelperError::invalid(
                "entry.name",
                "must be a bare file name in the common startup folder",
            ));
        }
    }
    Ok(())
}

/// Hosts text may contain tabs (common in hand-edited files) but no other
/// control character, so it can never start a new line.
fn check_hosts_text(field: &'static str, s: &str) -> Result<(), HelperError> {
    if s.encode_utf16().count() > MAX_HOSTS_TEXT {
        return Err(HelperError::invalid(
            field,
            format!("longer than {MAX_HOSTS_TEXT} characters"),
        ));
    }
    if s.chars().any(|c| c.is_control() && c != '\t') {
        return Err(HelperError::invalid(field, "contains a control character"));
    }
    Ok(())
}

fn validate_hosts(lines: &[HostsLine]) -> Result<(), HelperError> {
    for line in lines {
        match line {
            HostsLine::Blank => {}
            HostsLine::Comment(t) => check_hosts_text("lines.comment", t)?,
            HostsLine::Other(t) => check_hosts_text("lines.other", t)?,
            HostsLine::Entry(e) => {
                if e.hostnames.is_empty() || e.hostnames.len() > MAX_HOSTS_NAMES_PER_LINE {
                    return Err(HelperError::invalid(
                        "lines.hostnames",
                        format!("1..={MAX_HOSTS_NAMES_PER_LINE} names per line"),
                    ));
                }
                if let Some(bad) = e.hostnames.iter().find(|h| !is_valid_hostname(h)) {
                    return Err(HelperError::invalid(
                        "lines.hostnames",
                        format!("{bad:?} is not a host name"),
                    ));
                }
                if let Some(c) = &e.comment {
                    check_hosts_text("lines.entry_comment", c)?;
                }
            }
        }
    }
    Ok(())
}

/// Encodes a message body with postcard. Fails if the body would exceed
/// [`MAX_FRAME_LEN`].
pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, postcard::Error> {
    let body = postcard::to_stdvec(msg)?;
    if body.len() > MAX_FRAME_LEN {
        return Err(postcard::Error::SerializeBufferFull);
    }
    Ok(body)
}

/// Decodes one message body. Unknown variants, malformed bodies and
/// trailing bytes are all `None`: a session-fatal fault for the helper.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Option<T> {
    let (msg, rest) = postcard::take_from_bytes(body).ok()?;
    rest.is_empty().then_some(msg)
}

/// The UI's request id counter: 1, 2, 3, ...
#[derive(Debug)]
pub struct RequestIds {
    next: u64,
}

impl Default for RequestIds {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl RequestIds {
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }
}

/// The helper's check that ids strictly increase and never start at 0.
#[derive(Debug, Default)]
pub struct IdGuard {
    last: u64,
}

impl IdGuard {
    /// Accepts `id` if it is greater than every id seen so far.
    pub fn accept(&mut self, id: u64) -> bool {
        if id > self.last {
            self.last = id;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{EnvKind, EnvSnap, EnvText};
    use crate::redirect::{DebuggerValue, IfeoView, RedirectState, StubState};
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn v4(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn svc(n: &str) -> ServiceName {
        ServiceName(n.into())
    }

    /// One request of every variant, in variant order.
    fn every_request() -> Vec<Request> {
        let startup = MachineStartupId {
            location: MachineStartupLocation::HklmRun,
            name: "Tool".into(),
        };
        vec![
            Request::Ping,
            Request::Shutdown,
            Request::SetDnsServers {
                adapter: AdapterGuid(Guid([9; 16])),
                family: IpFamily::V4,
                servers: vec![DnsServer::plain(v4("1.1.1.1"))],
                expected_current: DnsConfig { servers: vec![] },
            },
            Request::SetIpv4Config {
                adapter: AdapterGuid(Guid([9; 16])),
                config: Ipv4Config::Dhcp,
                expected_current: Ipv4Config::Dhcp,
            },
            Request::SetAdapterEnabled {
                adapter: AdapterGuid(Guid([9; 16])),
                enabled: true,
                expected_current: false,
            },
            Request::SetNetworkCategory {
                network: NetworkId(Guid([1; 16])),
                category: NetworkCategory::Private,
                expected_current: NetworkCategory::Public,
            },
            Request::DeleteWlanProfile {
                interface: Guid([2; 16]),
                profile: WlanProfileName("Home".into()),
                expected_profile_digest: [3; 32],
            },
            Request::SetServiceStartType {
                service: svc("Spooler"),
                start_type: StartType::Manual,
                expected_current: StartType::Automatic,
            },
            Request::ControlService {
                service: svc("Spooler"),
                action: ServiceAction::Stop,
                expected_state: ServiceState::Running,
            },
            Request::SetMachineStartupEnabled {
                entry: startup.clone(),
                enabled: false,
                expected_current: true,
            },
            Request::DeleteMachineStartupEntry {
                entry: startup,
                expected_data_digest: [4; 32],
            },
            Request::SetHibernation {
                enabled: false,
                expected_current: true,
            },
            Request::SetFastStartup {
                enabled: false,
                expected_current: true,
            },
            Request::SetPowerSetting {
                scheme: Guid([5; 16]),
                setting: POWER_SETTING_ALLOWLIST[0].id,
                source: PowerSource::Ac,
                value: 600,
                expected_current: 300,
            },
            Request::SetHostsFile {
                lines: vec![HostsLine::Blank],
                expected_digest: [8; 32],
            },
            Request::UndoMachineChange { journal_id: 1 },
            Request::FlushDnsCache,
            Request::RedoMachineChange { journal_id: 1 },
            Request::SetAutoTime {
                enabled: false,
                expected_current: true,
            },
            Request::SetAutoTimeZone {
                enabled: true,
                expected_current: false,
            },
            Request::SyncTimeNow,
            Request::SetTimeZone {
                setting: TimeZoneSetting {
                    zone: TimeZoneId("W. Europe Standard Time".into()),
                    auto_dst: true,
                },
                expected_current: TimeZoneSetting {
                    zone: TimeZoneId("UTC".into()),
                    auto_dst: true,
                },
            },
            Request::SetSystemTime {
                unix_seconds: 1_800_000_000,
            },
            Request::SetMachineEnvVar {
                name: EnvName("MY_TOOL_HOME".into()),
                value: EnvValue {
                    kind: EnvKind::Plain,
                    text: EnvText(SECRET.into()),
                },
                expected_current: EnvExpect::Absent,
            },
            Request::DeleteMachineEnvVar {
                name: EnvName("MY_TOOL_HOME".into()),
                expected_current: EnvExpect::Present {
                    kind: EnvKind::Expandable,
                    sha256: [6; 32],
                },
            },
            Request::SetControlPanelRedirect { enabled: true },
            Request::GetControlPanelRedirect,
        ]
    }

    /// An invented value; it must never show in a reason or a `Debug`.
    const SECRET: &str = "inv3nted-s3cret-VALUE";

    #[test]
    fn every_variant_round_trips_and_has_a_stable_index() {
        for (i, req) in every_request().into_iter().enumerate() {
            let frame = RequestFrame {
                id: 7,
                request: req,
            };
            let body = encode(&frame).unwrap();
            // Body = varint id (7) then the variant index.
            assert_eq!(body[0], 7);
            assert_eq!(usize::from(body[1]), i, "{:?}", frame.request);
            assert_eq!(decode::<RequestFrame>(&body), Some(frame));
        }
    }

    /// Pins the wire format. Every byte string below dates from version 5
    /// and still holds in 6 (protocol 6 only appended variants); the new
    /// ones are pinned in [`golden_bytes_v6`]. If this fails, the encoding
    /// of an existing message changed: that is a protocol change, so bump
    /// PROTOCOL_VERSION and update these bytes deliberately.
    #[test]
    fn golden_bytes_v5() {
        assert_eq!(crate::PROTOCOL_VERSION, 6);
        let ping = RequestFrame {
            id: 1,
            request: Request::Ping,
        };
        assert_eq!(encode(&ping).unwrap(), [1, 0]);

        let svc = RequestFrame {
            id: 300,
            request: Request::SetServiceStartType {
                service: ServiceName("Spooler".into()),
                start_type: StartType::Manual,
                expected_current: StartType::AutomaticDelayed,
            },
        };
        assert_eq!(
            encode(&svc).unwrap(),
            [
                0xAC, 0x02, // id 300 as varint
                7,    // SetServiceStartType
                7, b'S', b'p', b'o', b'o', b'l', b'e', b'r', // name
                2, 1, // Manual, AutomaticDelayed
            ]
        );

        let dns = RequestFrame {
            id: 2,
            request: Request::SetDnsServers {
                adapter: AdapterGuid(Guid([7; 16])),
                family: IpFamily::V4,
                servers: vec![DnsServer {
                    addr: IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
                    doh: DohPreset::WellKnown {
                        fallback_to_plain: true,
                    },
                }],
                expected_current: DnsConfig { servers: vec![] },
            },
        };
        let mut want = vec![2, 2];
        want.extend([7; 16]); // adapter GUID, fixed 16 bytes
        want.extend([0, 1, 0, 9, 9, 9, 9, 1, 1, 0]); // V4, 1 server, V4 9.9.9.9, WellKnown{true}, 0 expected
        assert_eq!(encode(&dns).unwrap(), want);

        let flush = RequestFrame {
            id: 9,
            request: Request::FlushDnsCache,
        };
        assert_eq!(encode(&flush).unwrap(), [9, 16]);
        let done = ResponseFrame {
            id: 9,
            result: Ok(Reply::Done),
        };
        assert_eq!(encode(&done).unwrap(), [9, 0, 4]);

        let pong = ResponseFrame {
            id: 1,
            result: Ok(Reply::Pong),
        };
        assert_eq!(encode(&pong).unwrap(), [1, 0, 0]);

        let applied = ResponseFrame {
            id: 3,
            result: Ok(Reply::Applied {
                journal_id: 5,
                before: Snapshot::Enabled(true),
                after: Snapshot::StartType(StartType::Disabled),
            }),
        };
        assert_eq!(encode(&applied).unwrap(), [3, 0, 2, 5, 2, 1, 4, 3]);

        let err = ResponseFrame {
            id: 4,
            result: Err(HelperError::InvalidParameter {
                field: "f".into(),
                reason: "r".into(),
            }),
        };
        assert_eq!(encode(&err).unwrap(), [4, 1, 0, 1, b'f', 1, b'r']);

        let not_impl = ResponseFrame {
            id: 4,
            result: Err(HelperError::NotImplemented),
        };
        assert_eq!(encode(&not_impl).unwrap(), [4, 1, 8]);

        // Version 5: `Os` and `TimedOut` carry how the request was
        // journalled.
        let os = |record| ResponseFrame {
            id: 4,
            result: Err(HelperError::Os { code: 5, record }),
        };
        assert_eq!(
            encode(&os(WriteRecord::NotRecorded)).unwrap(),
            [4, 1, 4, 5, 0]
        );
        assert_eq!(
            encode(&os(WriteRecord::Aborted { journal_id: 7 })).unwrap(),
            [4, 1, 4, 5, 1, 7]
        );
        assert_eq!(
            encode(&os(WriteRecord::Unknown { journal_id: 300 })).unwrap(),
            [4, 1, 4, 5, 2, 0xAC, 0x02]
        );
        let timed_out = ResponseFrame {
            id: 4,
            result: Err(HelperError::TimedOut {
                last_seen: Snapshot::Enabled(true),
                record: WriteRecord::Unknown { journal_id: 2 },
            }),
        };
        assert_eq!(encode(&timed_out).unwrap(), [4, 1, 5, 2, 1, 2, 2]);
        let journal = |record| ResponseFrame {
            id: 4,
            result: Err(HelperError::JournalUnavailable { record }),
        };
        assert_eq!(
            encode(&journal(WriteRecord::NotRecorded)).unwrap(),
            [4, 1, 7, 0]
        );
        assert_eq!(
            encode(&journal(WriteRecord::Unknown { journal_id: 9 })).unwrap(),
            [4, 1, 7, 2, 9]
        );
    }

    /// The variants protocol 6 appended, byte for byte. None carries a path:
    /// the redirect requests are one bool or nothing.
    #[test]
    fn golden_bytes_v6() {
        assert_eq!(crate::PROTOCOL_VERSION, 6);
        let req = |request| encode(&RequestFrame { id: 5, request }).unwrap();
        assert_eq!(
            req(Request::SetControlPanelRedirect { enabled: true }),
            [5, 25, 1]
        );
        assert_eq!(req(Request::GetControlPanelRedirect), [5, 26]);
        assert_eq!(
            req(Request::DeleteMachineEnvVar {
                name: EnvName("AB".into()),
                expected_current: EnvExpect::Absent,
            }),
            [5, 24, 2, b'A', b'B', 0]
        );
        let mut set = vec![5, 23, 2, b'A', b'B', 1, 2, b'x', b'y', 1, 0];
        set.extend([9; 32]);
        assert_eq!(
            req(Request::SetMachineEnvVar {
                name: EnvName("AB".into()),
                value: EnvValue {
                    kind: EnvKind::Expandable,
                    text: EnvText("xy".into()),
                },
                expected_current: EnvExpect::Present {
                    kind: EnvKind::Plain,
                    sha256: [9; 32],
                },
            }),
            set
        );
        let reply = |r| {
            encode(&ResponseFrame {
                id: 5,
                result: Ok(r),
            })
            .unwrap()
        };
        assert_eq!(reply(Reply::Requested), [5, 0, 5]);
        let mut status = vec![5, 0, 6, 1, 1, 0, 2];
        status.extend([4; 32]);
        status.push(3); // NotProtected
        assert_eq!(
            reply(Reply::ControlPanelRedirect(RedirectStatus {
                state: RedirectState {
                    native: IfeoView {
                        key_present: true,
                        debugger: DebuggerValue::Ours,
                    },
                    wow32: IfeoView {
                        key_present: false,
                        debugger: DebuggerValue::Other { digest: [4; 32] },
                    },
                },
                stub: StubState::NotProtected,
            })),
            status
        );
        let mut env = vec![5, 0, 2, 1, 11, 1, 0];
        env.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        env.extend([7; 32]);
        env.extend([12, 0, 0, 0, 0]); // Redirect: both views absent
        assert_eq!(
            reply(Reply::Applied {
                journal_id: 1,
                before: Snapshot::MachineEnv(EnvSnap::Present {
                    kind: EnvKind::Plain,
                    key_id: [1, 2, 3, 4, 5, 6, 7, 8],
                    digest: [7; 32],
                }),
                after: Snapshot::Redirect(RedirectState {
                    native: IfeoView::ABSENT,
                    wow32: IfeoView::ABSENT,
                }),
            }),
            env
        );
    }

    /// The largest valid environment request (a 255-character name, a
    /// value of 16,383 three-byte characters, the longest expectation)
    /// fits one frame; so does every length up to it.
    #[test]
    fn the_largest_environment_request_fits_one_frame() {
        let frame = |units: usize| RequestFrame {
            id: u64::MAX,
            request: Request::SetMachineEnvVar {
                name: EnvName("N".repeat(255)),
                value: EnvValue {
                    kind: EnvKind::Expandable,
                    text: EnvText("\u{20AC}".repeat(units)),
                },
                expected_current: EnvExpect::Present {
                    kind: EnvKind::Expandable,
                    sha256: [0xFF; 32],
                },
            },
        };
        let max = frame(crate::env::MAX_ENV_VALUE_UNITS);
        assert_eq!(max.request.validate(), Ok(()));
        let body = encode(&max).expect("fits");
        assert!(body.len() < MAX_FRAME_LEN, "{}", body.len());
        assert_eq!(decode::<RequestFrame>(&body), Some(max));
        for units in (1..=crate::env::MAX_ENV_VALUE_UNITS).step_by(997) {
            assert!(encode(&frame(units)).is_ok(), "{units}");
        }
        assert!(
            frame(crate::env::MAX_ENV_VALUE_UNITS + 1)
                .request
                .validate()
                .is_err()
        );
    }

    /// A.4: every name and value rule, by field; the invented value never
    /// shows in the reason or in `Debug` of the request.
    #[test]
    fn environment_validation_table() {
        let set = |name: &str, kind, text: &str| Request::SetMachineEnvVar {
            name: EnvName(name.into()),
            value: EnvValue {
                kind,
                text: EnvText(text.into()),
            },
            expected_current: EnvExpect::Absent,
        };
        let del = |name: &str| Request::DeleteMachineEnvVar {
            name: EnvName(name.into()),
            expected_current: EnvExpect::Absent,
        };
        for bad in [
            "",
            &"N".repeat(256),
            "A B",
            "A=B",
            "A%B",
            "A\u{7f}",
            "N\u{e4}",
            "=C:",
        ] {
            assert_eq!(
                field_of(set(bad, EnvKind::Plain, SECRET)),
                "name",
                "{bad:?}"
            );
            assert_eq!(field_of(del(bad)), "name", "{bad:?}");
        }
        let values = [
            String::new(),
            format!("{SECRET}{}", "a".repeat(16_384)),
            format!("{SECRET}\r"),
            format!("{SECRET}\n"),
            format!("{SECRET}\t"),
            format!("{SECRET}\0"),
        ];
        for bad in &values {
            let r = set("MY_VAR", EnvKind::Plain, bad);
            match r.validate() {
                Err(HelperError::InvalidParameter { field, reason }) => {
                    assert_eq!(field, "value");
                    assert!(!reason.contains(SECRET), "{reason}");
                }
                other => panic!("{other:?}"),
            }
            assert!(!format!("{r:?}").contains(SECRET));
        }
        let selfref = set("Path", EnvKind::Expandable, &format!("{SECRET};%PATH%"));
        assert_eq!(field_of(selfref), "value");
        for c in ['"', '<', '>', '|'] {
            assert_eq!(
                field_of(set("PATHEXT", EnvKind::Plain, &format!(".X{c}"))),
                "value"
            );
            assert_eq!(
                field_of(set("Path", EnvKind::Plain, &format!("C:\\{c}"))),
                "value"
            );
        }
        assert_eq!(
            set("Path", EnvKind::Plain, r"C:\R&D;C:\a^b").validate(),
            Ok(())
        );
        assert!(Request::SetControlPanelRedirect { enabled: true }.is_mutation());
        assert!(!Request::GetControlPanelRedirect.is_mutation());
        assert!(del("X").is_mutation());
    }

    /// Every reply kind of version 5, through encode and decode.
    #[test]
    fn version_5_error_replies_round_trip() {
        let records = [
            WriteRecord::NotRecorded,
            WriteRecord::Aborted { journal_id: 1 },
            WriteRecord::Unknown {
                journal_id: u64::MAX,
            },
        ];
        for record in records {
            for e in [
                HelperError::Os {
                    code: os_code::UNCONFIRMED,
                    record,
                },
                HelperError::Os {
                    code: os_code::ROLLBACK_FAILED,
                    record,
                },
                HelperError::Os {
                    code: os_code::RESTART_REQUIRED,
                    record,
                },
                HelperError::Os { code: 5, record },
                HelperError::TimedOut {
                    last_seen: Snapshot::ServiceState(crate::ServiceState::StartPending),
                    record,
                },
                HelperError::JournalUnavailable { record },
            ] {
                assert_eq!(e.record(), Some(record));
                let frame = ResponseFrame {
                    id: 9,
                    result: Err(e),
                };
                let bytes = encode(&frame).unwrap();
                assert_eq!(decode::<ResponseFrame>(&bytes), Some(frame));
            }
        }
        assert_eq!(WriteRecord::NotRecorded.journal_id(), None);
        assert_eq!(WriteRecord::Aborted { journal_id: 3 }.journal_id(), Some(3));
        assert_eq!(HelperError::os(5).record(), Some(WriteRecord::NotRecorded));
        assert_eq!(HelperError::policy("x").record(), None);
        assert_eq!(
            HelperError::journal_unavailable().record(),
            Some(WriteRecord::NotRecorded)
        );
    }

    #[test]
    fn malformed_bodies_are_rejected() {
        // Unknown variant index.
        assert_eq!(decode::<RequestFrame>(&[1, 99]), None);
        // Valid ping followed by junk.
        assert_eq!(decode::<RequestFrame>(&[1, 0, 0]), None);
        // Truncated.
        assert_eq!(decode::<RequestFrame>(&[1, 7, 7, b'S']), None);
        assert_eq!(decode::<RequestFrame>(&[]), None);
        // A huge declared Vec length must fail cleanly, not allocate.
        assert_eq!(
            decode::<RequestFrame>(&[1, 14, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]),
            None
        );
    }

    #[test]
    fn oversized_message_refused_by_encode() {
        let lines = vec![HostsLine::Other("x".repeat(1000)); 70];
        let frame = RequestFrame {
            id: 1,
            request: Request::SetHostsFile {
                lines,
                expected_digest: [0; 32],
            },
        };
        assert!(encode(&frame).is_err());
    }

    #[test]
    fn ids_strictly_increase() {
        let mut ids = RequestIds::default();
        assert_eq!((ids.next(), ids.next()), (1, 2));
        let mut g = IdGuard::default();
        assert!(!g.accept(0));
        assert!(g.accept(1));
        assert!(!g.accept(1));
        assert!(g.accept(5));
        assert!(!g.accept(4));
        assert!(g.accept(6));
    }

    #[test]
    fn every_valid_example_validates() {
        for r in every_request() {
            assert_eq!(r.validate(), Ok(()), "{r:?}");
        }
    }

    fn field_of(r: Request) -> String {
        match r.validate() {
            Err(HelperError::InvalidParameter { field, .. }) => field,
            other => panic!("expected InvalidParameter, got {other:?}"),
        }
    }

    #[test]
    fn dns_validation_table() {
        let dns = |family, servers: &[&str]| Request::SetDnsServers {
            adapter: AdapterGuid(Guid([9; 16])),
            family,
            servers: servers
                .iter()
                .map(|s| DnsServer::plain(s.parse().unwrap()))
                .collect(),
            expected_current: DnsConfig { servers: vec![] },
        };
        assert!(dns(IpFamily::V4, &[]).validate().is_ok());
        assert!(dns(IpFamily::V4, &["127.0.0.1"]).validate().is_ok());
        assert!(
            dns(IpFamily::V6, &["2606:4700:4700::1111"])
                .validate()
                .is_ok()
        );
        for bad in [
            dns(
                IpFamily::V4,
                &["1.1.1.1", "1.0.0.1", "8.8.8.8", "8.8.4.4", "9.9.9.9"],
            ),
            dns(IpFamily::V4, &["::1"]),
            dns(IpFamily::V6, &["1.1.1.1"]),
            dns(IpFamily::V4, &["0.0.0.0"]),
            dns(IpFamily::V4, &["255.255.255.255"]),
            dns(IpFamily::V4, &["224.0.0.1"]),
            dns(IpFamily::V6, &["::"]),
            dns(IpFamily::V6, &["ff02::1"]),
            dns(IpFamily::V4, &["1.1.1.1", "1.1.1.1"]),
        ] {
            assert_eq!(field_of(bad), "servers");
        }
        let mut bad_expected = dns(IpFamily::V4, &[]);
        if let Request::SetDnsServers {
            expected_current, ..
        } = &mut bad_expected
        {
            expected_current.servers = vec![DnsServer::plain(IpAddr::V6(Ipv6Addr::LOCALHOST))];
        }
        assert_eq!(field_of(bad_expected), "expected_current");
        // A custom DoH template may be live state, never a target.
        let other = |field: &str| {
            let mut r = dns(IpFamily::V4, &[]);
            if let Request::SetDnsServers {
                servers,
                expected_current,
                ..
            } = &mut r
            {
                let s = DnsServer {
                    addr: v4("1.1.1.1"),
                    doh: DohPreset::Other,
                };
                if field == "servers" {
                    servers.push(s);
                } else {
                    expected_current.servers.push(s);
                }
            }
            r
        };
        assert_eq!(field_of(other("servers")), "servers");
        assert!(other("expected_current").validate().is_ok());
    }

    #[test]
    fn ipv4_validation_table() {
        let st = |a: [u8; 4], p, gw: Option<[u8; 4]>| Request::SetIpv4Config {
            adapter: AdapterGuid(Guid([9; 16])),
            config: Ipv4Config::Static {
                address: a.into(),
                prefix_len: p,
                gateway: gw.map(Into::into),
            },
            expected_current: Ipv4Config::Dhcp,
        };
        assert!(
            st([192, 168, 1, 10], 24, Some([192, 168, 1, 1]))
                .validate()
                .is_ok()
        );
        assert!(st([10, 0, 0, 2], 32, None).validate().is_ok());
        for bad in [
            st([192, 168, 1, 10], 0, None),
            st([192, 168, 1, 10], 33, None),
            st([0, 0, 0, 0], 24, None),
            st([127, 0, 0, 1], 8, None),
            st([224, 0, 0, 1], 24, None),
            st([192, 168, 1, 10], 24, Some([192, 168, 2, 1])),
            st([192, 168, 1, 10], 24, Some([192, 168, 1, 10])),
            st([192, 168, 1, 10], 24, Some([255, 255, 255, 255])),
        ] {
            assert_eq!(field_of(bad), "config");
        }
    }

    #[test]
    fn other_validation_tables() {
        assert_eq!(
            field_of(Request::SetNetworkCategory {
                network: NetworkId(Guid([0; 16])),
                category: NetworkCategory::DomainAuthenticated,
                expected_current: NetworkCategory::Public,
            }),
            "category"
        );
        for name in ["", "a\nb", &"x".repeat(257)] {
            assert_eq!(
                field_of(Request::DeleteWlanProfile {
                    interface: Guid([0; 16]),
                    profile: WlanProfileName(name.into()),
                    expected_profile_digest: [0; 32],
                }),
                "profile"
            );
        }
        for name in ["", "a b", r"..\..\x", "x;y", &"s".repeat(257)] {
            assert_eq!(
                field_of(Request::ControlService {
                    service: svc(name),
                    action: ServiceAction::Start,
                    expected_state: ServiceState::Stopped,
                }),
                "service"
            );
        }
        let folder = |n: &str| Request::DeleteMachineStartupEntry {
            entry: MachineStartupId {
                location: MachineStartupLocation::CommonStartupFolder,
                name: n.into(),
            },
            expected_data_digest: [0; 32],
        };
        assert!(folder("Tool.lnk").validate().is_ok());
        for bad in [
            "",
            r"..\evil.lnk",
            "a/b.lnk",
            r"C:\x.lnk",
            "x.lnk:stream",
            "..",
            "dot.",
            " ",
            "a\u{1}b",
        ] {
            assert_eq!(field_of(folder(bad)), "entry.name", "{bad:?}");
        }
        // A registry value name may contain a backslash: it is a value
        // name that must exist, not a path.
        assert!(
            Request::SetMachineStartupEnabled {
                entry: MachineStartupId {
                    location: MachineStartupLocation::HklmRun32,
                    name: r"Vendor\Tool".into(),
                },
                enabled: true,
                expected_current: false,
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            field_of(Request::UndoMachineChange { journal_id: 0 }),
            "journal_id"
        );
    }

    #[test]
    fn protocol_3_validation_table() {
        let zone = |z: &str| TimeZoneSetting {
            zone: TimeZoneId(z.into()),
            auto_dst: true,
        };
        let tz = |z: &str| Request::SetTimeZone {
            setting: zone(z),
            expected_current: zone("UTC"),
        };
        assert!(tz("Pacific SA Standard Time").validate().is_ok());
        assert!(tz("UTC-11").validate().is_ok());
        for bad in ["", " UTC", "a\\b", "x/y", "Zone\n", &"a".repeat(128)] {
            assert_eq!(field_of(tz(bad)), "setting.zone", "{bad:?}");
        }
        let t = |s| Request::SetSystemTime { unix_seconds: s };
        assert!(t(MIN_SYSTEM_TIME).validate().is_ok());
        assert!(t(MAX_SYSTEM_TIME).validate().is_ok());
        assert_eq!(field_of(t(MIN_SYSTEM_TIME - 1)), "unix_seconds");
        assert_eq!(field_of(t(MAX_SYSTEM_TIME + 1)), "unix_seconds");
        assert_eq!(field_of(t(i64::MIN)), "unix_seconds");
        assert_eq!(
            field_of(Request::RedoMachineChange { journal_id: 0 }),
            "journal_id"
        );
        assert!(!Request::FlushDnsCache.is_mutation());
        assert!(!Request::SyncTimeNow.is_mutation());
        assert!(!t(MIN_SYSTEM_TIME).is_mutation());
        assert!(
            Request::SetAutoTime {
                enabled: true,
                expected_current: false
            }
            .is_mutation()
        );
    }

    #[test]
    fn hosts_validation_table() {
        let hosts = |l: HostsLine| Request::SetHostsFile {
            lines: vec![l],
            expected_digest: [0; 32],
        };
        let entry = |names: &[&str], comment: Option<&str>| {
            HostsLine::Entry(HostsEntry {
                address: v4("10.0.0.1"),
                hostnames: names.iter().map(|s| s.to_string()).collect(),
                enabled: true,
                comment: comment.map(Into::into),
            })
        };
        assert!(hosts(entry(&["nas"], Some("\tok"))).validate().is_ok());
        assert!(
            hosts(HostsLine::Comment("\tindented".into()))
                .validate()
                .is_ok()
        );
        assert_eq!(field_of(hosts(entry(&[], None))), "lines.hostnames");
        assert_eq!(field_of(hosts(entry(&["a"; 10], None))), "lines.hostnames");
        assert_eq!(field_of(hosts(entry(&["a b"], None))), "lines.hostnames");
        assert_eq!(
            field_of(hosts(entry(&["a"], Some("x\r\n0.0.0.0 bank.example")))),
            "lines.entry_comment"
        );
        assert_eq!(
            field_of(hosts(HostsLine::Comment("x\n1.2.3.4 y".into()))),
            "lines.comment"
        );
        assert_eq!(
            field_of(hosts(HostsLine::Other("y".repeat(1025)))),
            "lines.other"
        );
    }
}
