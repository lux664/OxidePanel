//! All request semantics (design sections 3.6, 7 and 9).
//!
//! Every mutating request goes through the same steps, in order:
//!
//! 1. static validation of every field ([`op_proto::Request::validate`]);
//! 2. resolve the target against live state (`NotFound`);
//! 3. compare live state with the request's `expected_*` (`Conflict`);
//! 4. policy checks that need live data (protected service, running
//!    dependants, binary location, value range);
//! 5. journal `Pending { before, after }`, apply, journal `Committed` or
//!    `Aborted`.
//!
//! A request becomes a [`Change`] plus the [`Snapshot`] the UI expects;
//! [`Handler::undo`] builds the inverse [`Change`] from the journal and runs
//! it through the same [`Handler::plan`] and [`Handler::execute`], so undo is
//! held to the same validation and policy as a forward request (7.4).
//!
//! Two protocol 6 exceptions (`docs/design/protocol-6.md`): a machine
//! environment variable's inverse restores bytes the registry held before
//! and is exempt from the forward name policy, checked against its record
//! instead (A.6, [`env`]); the redirect's inverses keep the stub check but
//! not the forward refusals of a foreign value in an untouched view (B.6,
//! [`redirect`]).

use std::time::{Duration, Instant};

use op_proto::{
    HELPER_OS_WAIT, HelperError, Reply, Request, ServiceAction, ServiceName, ServiceState,
    Snapshot, StartType, WriteRecord, hosts,
};

use crate::backend::{
    BackendError, Backends, Clock, Ipv4State, ServiceInfo, ServiceKind, SyncOutcome,
};
use crate::journal::{
    Change, JournalError, MachineJournal, NewRecord, Reconciled, Record, RecordState,
};
use crate::policy;

/// `ERROR_SERVICE_REQUEST_TIMEOUT`: recorded when a bounded wait expires.
const ERROR_SERVICE_REQUEST_TIMEOUT: u32 = 1053;

/// Who the helper is acting for, from the verified client token (5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionInfo {
    pub acting_for: String,
    pub logon_luid: u64,
    pub ui_pid: u32,
}

/// What the server loop does after replying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Continue,
    /// Reply, then exit (Shutdown).
    Exit,
}

/// A change ready to journal and apply. `Debug` leaves out `apply_data`
/// and `save_payload`: they may hold a machine variable's value.
#[derive(Clone)]
struct Plan {
    change: Change,
    before: Snapshot,
    after: Snapshot,
    /// Bytes the backend writes (new hosts file, restored profile or entry).
    apply_data: Option<Vec<u8>>,
    /// Bytes saved under the journal's payload directory for a later undo.
    save_payload: Option<Vec<u8>>,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("change", &self.change)
            .field("before", &self.before)
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

/// The request handler: backends, journal, clock and the session identity.
pub struct Handler {
    b: Backends,
    journal: Box<dyn MachineJournal>,
    clock: Box<dyn Clock>,
    session: SessionInfo,
    /// Bounded OS wait for service start and stop (3.5).
    pub service_wait: Duration,
    /// Poll interval during that wait.
    pub service_poll: Duration,
}

pub use op_proto::win::wlan_profile_digest;

/// `ERROR_INVALID_STATE` ([`op_proto::os_code::UNCONFIRMED`]): a write
/// reported success but the target did not read back as planned within the
/// retry. The record is `Unknown`, never the plan: even when the target
/// still reads as before, the write was accepted and may land later, so
/// "nothing changed" (`Aborted`) cannot be claimed.
pub const ERROR_INVALID_STATE: u32 = op_proto::os_code::UNCONFIRMED;

/// The refusal sentences the UI acts on, defined once in op-proto
/// ([`op_proto::refusal`]) and used here. `REPAIR_NOT_UNDONE`: the record of
/// an IPv4 repair keeps `before` = `Absent` and does not say which
/// incomplete state it was, so the text fits both (DHCP off with no address,
/// DHCP with a gateway route left from a manual setting).
pub use op_proto::refusal::{
    ALREADY_UNDONE, NEVER_APPLIED, NOT_UNDONE, NOT_YET, REPAIR_NOT_UNDONE, UNDO_NOT_YET,
};

/// Waits before each read-back attempt after the first: under two seconds
/// in all, on the request's own thread (nothing is left running), within the
/// request's wait budget and cut short when the UI exits ([`crate::wait`]).
/// Tests do not wait.
#[cfg(not(test))]
const READ_BACK_WAITS_MS: [u64; 5] = [0, 100, 250, 500, 1000];
#[cfg(test)]
const READ_BACK_WAITS_MS: [u64; 5] = [0; 5];

/// True if the read-back right after a write shows the plan. Equality,
/// except for a Wi-Fi restore: the plan saw the profile absent and
/// `WlanSetProfile` does not overwrite, so a profile of that name is the one
/// just written, even if Windows stored it in its own form. Everywhere else
/// (undo, settling, start-up reconciliation) the comparison is plain
/// equality of the key-independent, formatting-independent digest
/// (`op_proto::win::wlan_profile_digest`), so a profile edited or re-created
/// since is never taken for this one.
fn read_back_matches(change: &Change, recorded: &Snapshot, live: &Snapshot) -> bool {
    match (change, recorded, live) {
        (
            Change::WlanProfile { present: true, .. },
            Snapshot::Present { .. },
            Snapshot::Present { .. },
        ) => true,
        _ => recorded == live,
    }
}

/// True if `xml` is a usable saved profile: non-empty UTF-8 whose root
/// element's own `<name>` (its first child, not the SSID's) is `name`, as
/// Windows escapes it, minimally or fully.
fn names_profile(xml: &[u8], name: &str) -> bool {
    let Ok(text) = std::str::from_utf8(xml) else {
        return false;
    };
    let Some(root) = text.find("<WLANProfile") else {
        return false;
    };
    let Some(open_end) = text[root..].find('>') else {
        return false;
    };
    let rest = text[root + open_end + 1..].trim_start();
    let Some(rest) = rest.strip_prefix("<name>") else {
        return false;
    };
    let Some((found, _)) = rest.split_once("</name>") else {
        return false;
    };
    let minimal = name
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let full = minimal.replace('"', "&quot;").replace('\'', "&apos;");
    found == minimal || found == full
}

fn os(e: BackendError) -> HelperError {
    match e {
        BackendError::Os(code) => HelperError::os(code),
        BackendError::NotImplemented => HelperError::NotImplemented,
        BackendError::Unsupported => HelperError::Unsupported,
        BackendError::Refused(why) => HelperError::policy(why),
    }
}

/// Puts how the failed write was journalled on its error, so that no error
/// answered after the record was opened leaves an open record unnamed.
/// `Os` and `TimedOut` carry it. Any other kind (a backend's `Refused`,
/// `Unsupported` or `NotImplemented`, normally answered before it writes
/// anything) passes unchanged when its record was closed as aborted; if
/// the outcome is unknown it becomes `Os(ERROR_INVALID_STATE)` with the
/// record ("sent, not confirmed"), since those kinds carry no record.
fn with_record(e: HelperError, record: WriteRecord) -> HelperError {
    match e {
        HelperError::Os { code, .. } => HelperError::Os { code, record },
        HelperError::TimedOut { last_seen, .. } => HelperError::TimedOut { last_seen, record },
        HelperError::JournalUnavailable { .. } => HelperError::JournalUnavailable { record },
        other => match record {
            WriteRecord::Unknown { .. } => HelperError::Os {
                code: ERROR_INVALID_STATE,
                record,
            },
            _ => other,
        },
    }
}

fn journal_err(_: JournalError) -> HelperError {
    HelperError::journal_unavailable()
}

/// An error from [`Handler::apply`], and whether Windows had already
/// accepted a command when it happened (a service start or stop whose wait
/// then failed): such a change may still land.
struct ApplyFailure {
    error: HelperError,
    accepted: bool,
}

fn sent(error: HelperError) -> ApplyFailure {
    ApplyFailure {
        error,
        accepted: false,
    }
}

fn accepted(error: HelperError) -> ApplyFailure {
    ApplyFailure {
        error,
        accepted: true,
    }
}

impl Handler {
    pub fn new(b: Backends, journal: Box<dyn MachineJournal>, clock: Box<dyn Clock>) -> Self {
        Self {
            b,
            journal,
            clock,
            session: SessionInfo::default(),
            service_wait: HELPER_OS_WAIT,
            service_poll: Duration::from_millis(250),
        }
    }

    /// Sets the verified identity recorded with every change.
    pub fn set_session(&mut self, s: SessionInfo) {
        self.session = s;
    }

    /// Handles one request. Never panics on any input.
    /// [`Self::handle`], then checks what an error reply says about the
    /// journal against the journal. Every test that sends through a handler
    /// uses it:
    /// * a named record exists, aborted as aborted, unknown as unknown (or
    ///   left pending);
    /// * a timeout, and the codes 5023, 1279 and 3010, always name an
    ///   unknown record;
    /// * an error that names no record (`NotRecorded`, or a kind without
    ///   the field) leaves no new pending or unknown record behind, so it
    ///   truly changed nothing; this includes `JournalUnavailable`, which
    ///   names the pending record when it follows a write.
    #[cfg(test)]
    pub(crate) fn handle_checked(&mut self, req: Request) -> (Result<Reply, HelperError>, Control) {
        let mut first_new = 1;
        while matches!(self.journal.get(first_new), Ok(Some(_))) {
            first_new += 1;
        }
        let out = self.handle(req);
        if let Err(e) = &out.0 {
            self.check_reply_record(e, first_new);
        }
        out
    }

    #[cfg(test)]
    fn check_reply_record(&self, e: &HelperError, first_new: u64) {
        let open = |id| {
            matches!(
                self.journal.get(id),
                Ok(Some(Record {
                    state: RecordState::Pending | RecordState::Reconciled(Reconciled::Unknown),
                    ..
                }))
            )
        };
        let must_be_unknown = match e {
            HelperError::TimedOut { .. } => true,
            HelperError::Os { code, .. } => matches!(
                *code,
                op_proto::os_code::UNCONFIRMED
                    | op_proto::os_code::ROLLBACK_FAILED
                    | op_proto::os_code::RESTART_REQUIRED
            ),
            _ => false,
        };
        let record = e.record().unwrap_or(WriteRecord::NotRecorded);
        if must_be_unknown {
            assert!(matches!(record, WriteRecord::Unknown { .. }), "{e:?}");
        }
        let Some(id) = record.journal_id() else {
            let mut id = first_new;
            while let Ok(Some(_)) = self.journal.get(id) {
                assert!(!open(id), "{e:?} names no record, but record {id} is open");
                id += 1;
            }
            return;
        };
        let state = self
            .journal
            .get(id)
            .expect("journal readable")
            .unwrap_or_else(|| panic!("{record:?} names no record"))
            .state;
        match record {
            WriteRecord::Aborted { .. } => {
                assert!(
                    matches!(state, RecordState::Aborted { .. }),
                    "{record:?}: {state:?}"
                )
            }
            _ => assert!(
                matches!(
                    state,
                    RecordState::Pending | RecordState::Reconciled(Reconciled::Unknown)
                ),
                "{record:?}: {state:?}"
            ),
        }
    }

    pub fn handle(&mut self, req: Request) -> (Result<Reply, HelperError>, Control) {
        crate::wait::start_request();
        match req {
            Request::Ping => (Ok(Reply::Pong), Control::Continue),
            Request::Shutdown => (Ok(Reply::ShuttingDown), Control::Exit),
            other if !other.is_mutation() => (self.action(other), Control::Continue),
            other => (self.mutate(other), Control::Continue),
        }
    }

    /// Requests that change nothing undoable: validated, done, not
    /// journalled.
    fn action(&mut self, req: Request) -> Result<Reply, HelperError> {
        req.validate()?;
        if let Request::GetControlPanelRedirect = req {
            return self.redirect_status();
        }
        let b = &mut self.b;
        Ok(match req {
            Request::FlushDnsCache => {
                b.net.flush_dns_cache().map_err(os)?;
                Reply::Done
            }
            Request::SyncTimeNow => match b.time.sync_now().map_err(os)? {
                SyncOutcome::Done => Reply::Done,
                SyncOutcome::Requested => Reply::Requested,
            },
            Request::SetSystemTime { unix_seconds } => {
                b.time.set_system_time(unix_seconds).map_err(os)?;
                Reply::Done
            }
            _ => return Err(HelperError::policy("not an action")),
        })
    }

    fn mutate(&mut self, req: Request) -> Result<Reply, HelperError> {
        req.validate()?;
        if let Request::UndoMachineChange { journal_id } = req {
            return self.undo(journal_id);
        }
        if let Request::RedoMachineChange { journal_id } = req {
            return self.redo(journal_id);
        }
        match req {
            Request::SetMachineEnvVar {
                name,
                value,
                expected_current,
            } => return self.mutate_env(name, Some(value), expected_current),
            Request::DeleteMachineEnvVar {
                name,
                expected_current,
            } => return self.mutate_env(name, None, expected_current),
            Request::SetControlPanelRedirect { enabled } => return self.mutate_redirect(enabled),
            _ => {}
        }
        let (change, expected, data) = Self::to_change(req);
        let plan = self.plan(change, &expected, data, None)?;
        let before = plan.before.clone();
        let (journal_id, after) = self.execute(plan, None)?;
        Ok(Reply::Applied {
            journal_id,
            before,
            after,
        })
    }

    /// Request -> (change, expected snapshot, bytes to apply).
    fn to_change(req: Request) -> (Change, Snapshot, Option<Vec<u8>>) {
        match req {
            Request::SetDnsServers {
                adapter,
                family,
                servers,
                expected_current,
            } => (
                Change::Dns {
                    adapter,
                    family,
                    to: op_proto::DnsConfig { servers },
                },
                Snapshot::Dns(expected_current),
                None,
            ),
            Request::SetIpv4Config {
                adapter,
                config,
                expected_current,
            } => (
                Change::Ipv4 {
                    adapter,
                    to: config,
                },
                Snapshot::Ipv4(expected_current),
                None,
            ),
            Request::SetAdapterEnabled {
                adapter,
                enabled,
                expected_current,
            } => (
                Change::AdapterEnabled {
                    adapter,
                    to: enabled,
                },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::SetNetworkCategory {
                network,
                category,
                expected_current,
            } => (
                Change::NetworkCategory {
                    network,
                    to: category,
                },
                Snapshot::Category(expected_current),
                None,
            ),
            Request::DeleteWlanProfile {
                interface,
                profile,
                expected_profile_digest,
            } => (
                Change::WlanProfile {
                    interface,
                    profile,
                    present: false,
                },
                Snapshot::Present {
                    digest: expected_profile_digest,
                },
                None,
            ),
            Request::SetServiceStartType {
                service,
                start_type,
                expected_current,
            } => (
                Change::ServiceStartType {
                    service,
                    to: start_type,
                },
                Snapshot::StartType(expected_current),
                None,
            ),
            Request::ControlService {
                service,
                action,
                expected_state,
            } => (
                Change::ServiceControl { service, action },
                Snapshot::ServiceState(expected_state),
                None,
            ),
            Request::SetMachineStartupEnabled {
                entry,
                enabled,
                expected_current,
            } => (
                Change::StartupEnabled { entry, to: enabled },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::DeleteMachineStartupEntry {
                entry,
                expected_data_digest,
            } => (
                // `enabled` and `executable` are filled from live state in
                // `plan`.
                Change::StartupEntry {
                    entry,
                    present: false,
                    enabled: false,
                    executable: None,
                },
                Snapshot::Present {
                    digest: expected_data_digest,
                },
                None,
            ),
            Request::SetHibernation {
                enabled,
                expected_current,
            } => (
                Change::Hibernation { to: enabled },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::SetFastStartup {
                enabled,
                expected_current,
            } => (
                Change::FastStartup { to: enabled },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::SetPowerSetting {
                scheme,
                setting,
                source,
                value,
                expected_current,
            } => (
                Change::PowerSetting {
                    scheme,
                    setting,
                    source,
                    to: value,
                },
                Snapshot::PowerValue(expected_current),
                None,
            ),
            Request::SetHostsFile {
                lines,
                expected_digest,
            } => {
                let bytes = hosts::render(&lines);
                (
                    Change::HostsFile {
                        to_digest: op_proto::win::sha256(&bytes),
                    },
                    Snapshot::Hosts {
                        digest: expected_digest,
                    },
                    Some(bytes),
                )
            }
            Request::SetAutoTime {
                enabled,
                expected_current,
            } => (
                Change::AutoTime { to: enabled },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::SetAutoTimeZone {
                enabled,
                expected_current,
            } => (
                Change::AutoTimeZone { to: enabled },
                Snapshot::Enabled(expected_current),
                None,
            ),
            Request::SetTimeZone {
                setting,
                expected_current,
            } => (
                Change::TimeZone { to: setting },
                Snapshot::TimeZone(expected_current),
                None,
            ),
            Request::Ping
            | Request::Shutdown
            | Request::UndoMachineChange { .. }
            | Request::RedoMachineChange { .. }
            | Request::FlushDnsCache
            | Request::SyncTimeNow
            | Request::SetSystemTime { .. }
            | Request::SetMachineEnvVar { .. }
            | Request::DeleteMachineEnvVar { .. }
            | Request::SetControlPanelRedirect { .. }
            | Request::GetControlPanelRedirect => {
                unreachable!("handled before to_change")
            }
        }
    }

    /// Live state of a change's target. `NotFound` if the target itself is
    /// gone (adapter, network, service, scheme); `Absent` for deletable
    /// items.
    fn live(&self, change: &Change) -> Result<Snapshot, HelperError> {
        let b = &self.b;
        Ok(match change {
            Change::Dns {
                adapter, family, ..
            } => Snapshot::Dns(
                b.net
                    .dns(*adapter, *family)
                    .map_err(os)?
                    .ok_or_else(|| HelperError::not_found("adapter"))?,
            ),
            Change::Ipv4 { adapter, .. } => match b
                .net
                .ipv4_state(*adapter)
                .map_err(os)?
                .ok_or_else(|| HelperError::not_found("adapter"))?
            {
                Ipv4State::Config(c) => Snapshot::Ipv4(c),
                Ipv4State::Incomplete => Snapshot::Absent,
            },
            Change::AdapterEnabled { adapter, .. } => Snapshot::Enabled(
                b.net
                    .adapter_enabled(*adapter)
                    .map_err(os)?
                    .ok_or_else(|| HelperError::not_found("adapter"))?,
            ),
            Change::NetworkCategory { network, .. } => Snapshot::Category(
                b.net
                    .network_category(*network)
                    .map_err(os)?
                    .ok_or_else(|| HelperError::not_found("network"))?,
            ),
            Change::WlanProfile {
                interface, profile, ..
            } => match b.net.wlan_profile(*interface, profile).map_err(os)? {
                Some(xml) => Snapshot::Present {
                    digest: wlan_profile_digest(&xml),
                },
                None => Snapshot::Absent,
            },
            Change::ServiceStartType { service, .. } => {
                let info = self.service(service)?;
                Snapshot::StartType(info.start_type.ok_or_else(|| {
                    HelperError::policy("drivers and boot services are never changed")
                })?)
            }
            Change::ServiceControl { service, .. } => {
                Snapshot::ServiceState(self.service(service)?.state)
            }
            Change::StartupEnabled { entry, .. } => Snapshot::Enabled(
                b.startup
                    .read(entry)
                    .map_err(os)?
                    .ok_or_else(|| HelperError::not_found("startup entry"))?
                    .enabled,
            ),
            Change::StartupEntry { entry, .. } => match b.startup.read(entry).map_err(os)? {
                Some(e) => Snapshot::Present {
                    digest: op_proto::win::sha256(&e.data),
                },
                None => Snapshot::Absent,
            },
            Change::Hibernation { .. } => Snapshot::Enabled(b.power.hibernation().map_err(os)?),
            Change::FastStartup { .. } => Snapshot::Enabled(b.power.fast_startup().map_err(os)?),
            Change::PowerSetting {
                scheme,
                setting,
                source,
                ..
            } => Snapshot::PowerValue(
                b.power
                    .power_value(*scheme, *setting, *source)
                    .map_err(os)?
                    .ok_or_else(|| HelperError::not_found("power scheme"))?,
            ),
            Change::AutoTime { .. } => Snapshot::Enabled(b.time.auto_time().map_err(os)?),
            Change::AutoTimeZone { .. } => Snapshot::Enabled(b.time.auto_time_zone().map_err(os)?),
            Change::TimeZone { .. } => Snapshot::TimeZone(b.time.time_zone().map_err(os)?),
            Change::HostsFile { .. } => Snapshot::Hosts {
                digest: op_proto::win::sha256(&b.hosts.read().map_err(os)?),
            },
            Change::MachineEnvVar { name, .. } => self.env_live(name)?,
            Change::ControlPanelRedirect { .. } => self.redirect_live()?,
        })
    }

    fn service(&self, name: &ServiceName) -> Result<ServiceInfo, HelperError> {
        self.b
            .services
            .query(name)
            .map_err(os)?
            .ok_or_else(|| HelperError::not_found("service"))
    }

    /// Steps 2-4: resolve, compare, policy. Returns the plan for step 5.
    /// `restored` is the state an undo restores an opaque payload to (the
    /// journal record's `before`).
    fn plan(
        &self,
        mut change: Change,
        expected: &Snapshot,
        apply_data: Option<Vec<u8>>,
        restored: Option<Snapshot>,
    ) -> Result<Plan, HelperError> {
        // A redirect inverse is planned from one read of both views.
        if let Change::ControlPanelRedirect { .. } = &change {
            return self.plan_redirect_inverse(&change, expected);
        }
        // A profile about to be deleted is read once: the digest compared
        // below and the payload saved for undo come from the same bytes.
        let mut wlan_xml = None;
        let live = match &change {
            Change::WlanProfile {
                interface,
                profile,
                present: false,
            } => match self.b.net.wlan_profile(*interface, profile).map_err(os)? {
                Some(xml) => {
                    let digest = wlan_profile_digest(&xml);
                    wlan_xml = Some(xml);
                    Snapshot::Present { digest }
                }
                None => Snapshot::Absent,
            },
            _ => self.live(&change)?,
        };

        // Deleting something that is already gone is NotFound, not Conflict.
        let deleting = matches!(
            change,
            Change::WlanProfile { present: false, .. }
                | Change::StartupEntry { present: false, .. }
        );
        if deleting && live == Snapshot::Absent {
            return Err(HelperError::not_found("item"));
        }
        // Repair: an adapter left with DHCP off and no address reads as DHCP
        // to the UI (as op-win reads it), so that is what a request from it
        // expects. Its record keeps the honest `before` (`Absent`), which
        // undo refuses to restore.
        let repair = matches!(change, Change::Ipv4 { .. })
            && live == Snapshot::Absent
            && *expected == Snapshot::Ipv4(op_proto::Ipv4Config::Dhcp);
        if &live != expected && !repair {
            return Err(HelperError::Conflict { actual: live });
        }

        let mut save_payload = None;
        let after = match &mut change {
            Change::Dns {
                adapter,
                family,
                to,
            } => {
                self.b.net.check_dns(*adapter, *family, to).map_err(os)?;
                Snapshot::Dns(to.clone())
            }
            Change::Ipv4 { adapter, to } => {
                self.b.net.check_ipv4(*adapter, to).map_err(os)?;
                Snapshot::Ipv4(*to)
            }
            Change::AdapterEnabled { adapter, to } => {
                self.b
                    .net
                    .check_adapter_enabled(*adapter, *to)
                    .map_err(os)?;
                Snapshot::Enabled(*to)
            }
            Change::AutoTime { to } => {
                if let Some(raw) = apply_data.as_deref() {
                    // Undo: a saved state that does not parse is a damaged
                    // journal, found before anything is written.
                    self.b
                        .time
                        .check_auto_time_state(raw)
                        .map_err(|_| HelperError::journal_unavailable())?;
                }
                self.b.time.check_auto_time(*to).map_err(os)?;
                save_payload = self.b.time.auto_time_state().map_err(os)?;
                Snapshot::Enabled(*to)
            }
            Change::AutoTimeZone { to } => {
                self.b.time.check_auto_time_zone(*to).map_err(os)?;
                Snapshot::Enabled(*to)
            }
            Change::TimeZone { to } => {
                if !self.b.time.zone_exists(&to.zone).map_err(os)? {
                    return Err(HelperError::not_found("time zone"));
                }
                Snapshot::TimeZone(to.clone())
            }
            Change::NetworkCategory { network, to } => {
                if *to == op_proto::NetworkCategory::DomainAuthenticated {
                    return Err(HelperError::policy("DomainAuthenticated is never set"));
                }
                self.b
                    .net
                    .check_network_category(*network, *to)
                    .map_err(os)?;
                Snapshot::Category(*to)
            }
            Change::WlanProfile {
                profile, present, ..
            } => {
                if *present {
                    let xml = apply_data
                        .as_deref()
                        .ok_or_else(HelperError::journal_unavailable)?;
                    if !names_profile(xml, &profile.0) {
                        return Err(HelperError::journal_unavailable());
                    }
                    Snapshot::Present {
                        digest: wlan_profile_digest(xml),
                    }
                } else {
                    // Deleting is only as reversible as the saved copy.
                    let xml = wlan_xml.take().unwrap_or_default();
                    if !names_profile(&xml, &profile.0) {
                        return Err(HelperError::policy(
                            "the profile could not be read completely, so it could not be \
                             restored; nothing was deleted",
                        ));
                    }
                    save_payload = Some(xml);
                    Snapshot::Absent
                }
            }
            Change::ServiceStartType { service, to } => {
                let info = self.service(service)?;
                self.service_policy(service, &info)?;
                if *to != StartType::Disabled {
                    self.service_binary_policy(&info)?;
                }
                Snapshot::StartType(*to)
            }
            Change::ServiceControl { service, action } => {
                let info = self.service(service)?;
                self.service_policy(service, &info)?;
                match (*action, info.state) {
                    (ServiceAction::Start, ServiceState::Stopped) => {}
                    (ServiceAction::Start, _) => {
                        return Err(HelperError::policy("the service is not stopped"));
                    }
                    (
                        ServiceAction::Stop | ServiceAction::Restart,
                        ServiceState::Running | ServiceState::Paused,
                    ) => {}
                    (ServiceAction::Stop | ServiceAction::Restart, _) => {
                        return Err(HelperError::policy("the service is not running"));
                    }
                }
                if matches!(action, ServiceAction::Stop | ServiceAction::Restart)
                    && !info.running_dependents.is_empty()
                {
                    return Err(HelperError::policy(format!(
                        "dependent services are running: {}",
                        info.running_dependents.join(", ")
                    )));
                }
                if matches!(action, ServiceAction::Start | ServiceAction::Restart) {
                    self.service_binary_policy(&info)?;
                }
                Snapshot::ServiceState(match action {
                    ServiceAction::Stop => ServiceState::Stopped,
                    ServiceAction::Start | ServiceAction::Restart => ServiceState::Running,
                })
            }
            Change::StartupEnabled { entry, to } => {
                if *to {
                    let e = self
                        .b
                        .startup
                        .read(entry)
                        .map_err(os)?
                        .ok_or_else(|| HelperError::not_found("startup entry"))?;
                    self.binary_policy(e.executable.as_deref(), "the entry's program")?;
                }
                Snapshot::Enabled(*to)
            }
            Change::StartupEntry {
                entry,
                present,
                enabled,
                executable,
            } => {
                if *present {
                    // A restore re-creates an entry as it was; if it was
                    // enabled, its program must pass the same policy as
                    // enabling it.
                    if *enabled {
                        self.binary_policy(executable.as_deref(), "the entry's program")?;
                    }
                    if apply_data.is_none() {
                        return Err(HelperError::journal_unavailable());
                    }
                    match restored {
                        Some(s @ Snapshot::Present { .. }) => s,
                        _ => return Err(HelperError::journal_unavailable()),
                    }
                } else {
                    let e = self
                        .b
                        .startup
                        .read(entry)
                        .map_err(os)?
                        .ok_or_else(|| HelperError::not_found("startup entry"))?;
                    *enabled = e.enabled;
                    *executable = e.executable;
                    save_payload = Some(self.b.startup.backup(entry).map_err(os)?);
                    Snapshot::Absent
                }
            }
            Change::Hibernation { to } | Change::FastStartup { to } => Snapshot::Enabled(*to),
            Change::PowerSetting { setting, to, .. } => {
                let r = self.b.power.power_range(*setting).map_err(os)?;
                let in_range = *to >= r.min && *to <= r.max;
                if !in_range || (r.increment != 0 && (*to - r.min) % r.increment != 0) {
                    return Err(HelperError::invalid(
                        "value",
                        format!("must be {}..={} in steps of {}", r.min, r.max, r.increment),
                    ));
                }
                Snapshot::PowerValue(*to)
            }
            Change::HostsFile { to_digest } => {
                save_payload = Some(self.b.hosts.read().map_err(os)?);
                Snapshot::Hosts { digest: *to_digest }
            }
            Change::MachineEnvVar { name, to } => {
                // Forward requests are planned in `mutate_env`; this is an
                // inverse.
                let s = self.plan_env_inverse(
                    name,
                    *to,
                    apply_data.as_deref(),
                    expected,
                    restored.as_ref(),
                )?;
                save_payload = apply_data.clone();
                s
            }
            Change::ControlPanelRedirect { .. } => unreachable!("planned above"),
        };

        Ok(Plan {
            change,
            before: live,
            after,
            apply_data,
            save_payload,
        })
    }

    fn service_policy(&self, name: &ServiceName, info: &ServiceInfo) -> Result<(), HelperError> {
        match info.kind {
            ServiceKind::OwnProcess | ServiceKind::ShareProcess => {}
            ServiceKind::Driver => return Err(HelperError::policy("drivers are never changed")),
            ServiceKind::Other => {
                return Err(HelperError::policy("only Win32 services can be changed"));
            }
        }
        if info.launch_protected {
            return Err(HelperError::policy("the service is launch-protected"));
        }
        if policy::is_protected_service(&name.0) {
            return Err(HelperError::policy(
                "Windows needs this service; it cannot be changed here",
            ));
        }
        Ok(())
    }

    /// Starting or enabling a service runs its binary as the service
    /// account: refuse unless the binary (and, for svchost, the service DLL)
    /// resolves and is admin-only-writable (3.6).
    fn service_binary_policy(&self, info: &ServiceInfo) -> Result<(), HelperError> {
        let sys = self.b.binaries.as_ref();
        let exe = policy::resolve_executable(&info.image_path, sys);
        self.binary_policy(exe.as_deref(), "the service's program")?;
        if exe.as_deref().is_some_and(|p| policy::is_svchost(p, sys)) {
            let dll = info
                .service_dll
                .as_deref()
                .and_then(|d| policy::resolve_service_dll(d, sys));
            self.binary_policy(dll.as_deref(), "the service's DLL")?;
        }
        Ok(())
    }

    fn binary_policy(&self, path: Option<&std::path::Path>, what: &str) -> Result<(), HelperError> {
        let Some(path) = path else {
            return Err(HelperError::policy(format!(
                "{what} cannot be located unambiguously"
            )));
        };
        self.b
            .binaries
            .check_admin_only_writable(path)
            .map_err(|why| HelperError::policy(format!("{what} can be replaced by users: {why}")))
    }

    /// Step 5: journal `Pending`, apply, journal the outcome. Returns the
    /// journal id and the live state afterwards.
    fn execute(&mut self, plan: Plan, undoes: Option<u64>) -> Result<(u64, Snapshot), HelperError> {
        self.journal.available().map_err(journal_err)?;
        let rec = NewRecord {
            time_unix_ms: self.clock.now_unix_ms(),
            acting_for: self.session.acting_for.clone(),
            logon_luid: self.session.logon_luid,
            ui_pid: self.session.ui_pid,
            change: plan.change.clone(),
            before: plan.before.clone(),
            after: plan.after.clone(),
            undoes,
        };
        let id = self
            .journal
            .begin(rec, plan.save_payload.clone())
            .map_err(journal_err)?;

        match self.apply(&plan) {
            // Read back: the record claims the plan only if it is live.
            Ok(()) => match self.read_back(&plan) {
                Some(live) => {
                    // The change is live; if its record cannot be closed it
                    // stays pending (undo by its id settles it) and the
                    // reply names it.
                    self.journal
                        .finish(id, RecordState::Committed)
                        .map_err(|_| HelperError::JournalUnavailable {
                            record: WriteRecord::Unknown { journal_id: id },
                        })?;
                    Ok((id, live))
                }
                None => {
                    // If this write fails the record stays `Pending`, which
                    // undo settles the same way.
                    let _ = self
                        .journal
                        .finish(id, RecordState::Reconciled(Reconciled::Unknown));
                    Err(HelperError::Os {
                        code: ERROR_INVALID_STATE,
                        record: WriteRecord::Unknown { journal_id: id },
                    })
                }
            },
            Err(ApplyFailure { error: e, accepted }) => {
                let code = match &e {
                    HelperError::Os { code, .. } => *code,
                    HelperError::TimedOut { .. } => ERROR_SERVICE_REQUEST_TIMEOUT,
                    _ => 0,
                };
                // The journal records the live state (design 3.5): a
                // failure that left the target as it was is `Aborted`; one
                // that moved it (a stuck service, a restart whose start
                // failed) is `Unknown`, shown to the user and never undone
                // automatically. A restart-required answer is always
                // `Unknown`: Windows accepted the change and applies it at
                // the next boot. So is a failed rollback. Best effort: if
                // this write fails too, start-up reconciliation settles the
                // record.
                // A wait cut short because the UI exited proves nothing. A
                // command Windows accepted (a service start or stop whose
                // wait timed out, or whose state read failed) may still
                // land even when the target reads as before.
                let may_land = crate::wait::ui_gone()
                    || accepted
                    || matches!(e, HelperError::TimedOut { .. })
                    || matches!(
                        code,
                        op_proto::os_code::RESTART_REQUIRED | op_proto::os_code::ROLLBACK_FAILED
                    );
                let state = match self.live(&plan.change) {
                    Ok(live) if live == plan.before && !may_land => {
                        RecordState::Aborted { os_code: code }
                    }
                    _ => RecordState::Reconciled(Reconciled::Unknown),
                };
                // Only a record that is closed as aborted is reported so;
                // one left `Pending` (the write above failed) may be
                // settled later, like an unknown one.
                let finished = self.journal.finish(id, state).is_ok();
                let record = match state {
                    RecordState::Aborted { .. } if finished => {
                        WriteRecord::Aborted { journal_id: id }
                    }
                    _ => WriteRecord::Unknown { journal_id: id },
                };
                Err(with_record(e, record))
            }
        }
    }

    /// Reads the target until it shows what the plan produced, with short
    /// bounded waits ([`READ_BACK_WAITS_MS`]); `None` if it never does (a
    /// read that fails counts as a miss).
    fn read_back(&self, plan: &Plan) -> Option<Snapshot> {
        for (i, ms) in READ_BACK_WAITS_MS.into_iter().enumerate() {
            if i > 0 && !crate::wait::pause(Duration::from_millis(ms)) {
                break;
            }
            if let Ok(live) = self.live(&plan.change)
                && read_back_matches(&plan.change, &plan.after, &live)
            {
                return Some(live);
            }
        }
        None
    }

    fn apply(&mut self, plan: &Plan) -> Result<(), ApplyFailure> {
        if let Change::ServiceControl { service, action } = &plan.change {
            return self.control_service(service.clone(), *action);
        }
        self.apply_setting(plan).map_err(sent)
    }

    /// A service start, stop or restart and its bounded waits. Once a
    /// start or stop call has returned, Windows has accepted the command:
    /// any later failure is [`accepted`].
    fn control_service(
        &mut self,
        service: ServiceName,
        action: ServiceAction,
    ) -> Result<(), ApplyFailure> {
        let services = &mut self.b.services;
        match action {
            ServiceAction::Start => {
                services.start(&service).map_err(os).map_err(sent)?;
                self.wait_service(&service, ServiceState::Running)
                    .map_err(accepted)
            }
            ServiceAction::Stop => {
                services.stop(&service).map_err(os).map_err(sent)?;
                self.wait_service(&service, ServiceState::Stopped)
                    .map_err(accepted)
            }
            ServiceAction::Restart => {
                services.stop(&service).map_err(os).map_err(sent)?;
                self.wait_service(&service, ServiceState::Stopped)
                    .map_err(accepted)?;
                self.b
                    .services
                    .start(&service)
                    .map_err(os)
                    .map_err(accepted)?;
                self.wait_service(&service, ServiceState::Running)
                    .map_err(accepted)
            }
        }
    }

    fn apply_setting(&mut self, plan: &Plan) -> Result<(), HelperError> {
        match &plan.change {
            Change::MachineEnvVar { .. } => return self.apply_env(plan.apply_data.as_deref()),
            Change::ControlPanelRedirect { .. } => return self.apply_redirect(plan),
            _ => {}
        }
        let b = &mut self.b;
        match &plan.change {
            Change::Dns {
                adapter,
                family,
                to,
            } => b.net.set_dns(*adapter, *family, to).map_err(os),
            Change::Ipv4 { adapter, to } => b.net.set_ipv4(*adapter, to).map_err(os),
            Change::AdapterEnabled { adapter, to } => {
                b.net.set_adapter_enabled(*adapter, *to).map_err(os)
            }
            Change::NetworkCategory { network, to } => {
                b.net.set_network_category(*network, *to).map_err(os)
            }
            Change::WlanProfile {
                interface,
                profile,
                present,
            } => {
                if *present {
                    let xml = plan.apply_data.as_deref().unwrap_or_default();
                    b.net.restore_wlan_profile(*interface, xml).map_err(os)
                } else {
                    b.net.delete_wlan_profile(*interface, profile).map_err(os)
                }
            }
            Change::ServiceStartType { service, to } => {
                b.services.set_start_type(service, *to).map_err(os)
            }
            // Dispatched by `apply` first (it needs to know when Windows
            // accepted the command); kept here only for completeness.
            Change::ServiceControl { service, action } => self
                .control_service(service.clone(), *action)
                .map_err(|f| f.error),
            Change::StartupEnabled { entry, to } => b.startup.set_enabled(entry, *to).map_err(os),
            Change::StartupEntry { entry, present, .. } => {
                if *present {
                    let backup = plan.apply_data.as_deref().unwrap_or_default();
                    b.startup.restore(entry, backup).map_err(os)
                } else {
                    b.startup.delete(entry).map_err(os)
                }
            }
            Change::Hibernation { to } => b.power.set_hibernation(*to).map_err(os),
            Change::FastStartup { to } => b.power.set_fast_startup(*to).map_err(os),
            Change::PowerSetting {
                scheme,
                setting,
                source,
                to,
            } => b
                .power
                .set_power_value(*scheme, *setting, *source, *to)
                .map_err(os),
            Change::HostsFile { .. } => {
                let bytes = plan.apply_data.as_deref().unwrap_or_default();
                b.hosts.write(bytes).map_err(os)
            }
            Change::AutoTime { to } => match plan.apply_data.as_deref() {
                // Undo: the exact values saved with the record.
                Some(raw) => b.time.restore_auto_time_state(raw).map_err(os),
                None => b.time.set_auto_time(*to).map_err(os),
            },
            Change::AutoTimeZone { to } => b.time.set_auto_time_zone(*to).map_err(os),
            Change::TimeZone { to } => b.time.set_time_zone(to).map_err(os),
            Change::MachineEnvVar { .. } | Change::ControlPanelRedirect { .. } => {
                unreachable!("dispatched above")
            }
        }
    }

    /// Bounded wait for a service to reach `target` (3.5).
    fn wait_service(&self, name: &ServiceName, target: ServiceState) -> Result<(), HelperError> {
        let deadline = Instant::now() + self.service_wait;
        loop {
            let state = self.b.services.state(name).map_err(os)?;
            if state == target {
                return Ok(());
            }
            // Own bound (3.5); also ends when the UI exits, so the helper
            // can follow it (the record is then unknown).
            if Instant::now() >= deadline || crate::wait::ui_gone() {
                return Err(HelperError::TimedOut {
                    last_seen: Snapshot::ServiceState(state),
                    // Replaced by the record in `execute`.
                    record: WriteRecord::NotRecorded,
                });
            }
            std::thread::sleep(self.service_poll);
        }
    }

    /// Undo by journal id (7.4).
    fn undo(&mut self, id: u64) -> Result<Reply, HelperError> {
        self.journal.available().map_err(journal_err)?;
        self.env_precheck(id)?;
        self.redirect_precheck(id)?;
        let rec = self.applied_record(id)?;
        self.settle_unconfirmed_undo(id)?;
        if !self.in_effect(id)? {
            return Err(HelperError::policy(ALREADY_UNDONE));
        }
        let live = self.live(&rec.entry.change)?;
        if live != rec.entry.after {
            return Err(HelperError::Conflict { actual: live });
        }
        let payload = if rec.has_payload {
            self.journal.payload(id).map_err(journal_err)?
        } else {
            None
        };
        let (inverse, data) = Self::inverse(&rec.entry.change, &rec.entry.before, payload)?;
        let plan = self.plan(
            inverse,
            &rec.entry.after,
            data,
            Some(rec.entry.before.clone()),
        )?;
        let before = plan.before.clone();
        let (journal_id, after) = self.execute(plan, Some(id))?;
        Ok(Reply::Undone {
            journal_id,
            undoes: id,
            before,
            after,
        })
    }

    /// Record `id`, settled first if its outcome is unknown (or was left
    /// pending when the outcome could not be journalled): refused with
    /// [`NOT_YET`] while its change has not shown, a conflict if the setting
    /// changed since. A record that never took effect: [`NEVER_APPLIED`].
    fn applied_record(&mut self, id: u64) -> Result<Record, HelperError> {
        let mut rec = self
            .journal
            .get(id)
            .map_err(journal_err)?
            .ok_or_else(|| HelperError::not_found("journal entry"))?;
        if matches!(
            rec.state,
            RecordState::Pending | RecordState::Reconciled(Reconciled::Unknown)
        ) {
            rec.state = self.settle(&rec, NOT_YET)?;
        }
        if !rec.state.is_applied() {
            return Err(HelperError::policy(NEVER_APPLIED));
        }
        Ok(rec)
    }

    /// An earlier undo of `id` whose outcome is unknown counts as pending:
    /// it is settled ([`Self::settle`]) before anything else, never applied
    /// a second time. While it has not shown, [`UNDO_NOT_YET`].
    fn settle_unconfirmed_undo(&mut self, id: u64) -> Result<(), HelperError> {
        if let Some(u) = self.journal.unconfirmed_undo(id).map_err(journal_err)? {
            let undo_rec = self
                .journal
                .get(u)
                .map_err(journal_err)?
                .ok_or_else(HelperError::journal_unavailable)?;
            self.settle(&undo_rec, UNDO_NOT_YET)?;
        }
        Ok(())
    }

    /// Settles an unknown (or pending) record from what is live, only once
    /// its change shows: then it is `Reconciled(Committed)`. While the
    /// setting still reads as before, the accepted write may yet land (a
    /// restart required, a slow driver), so the record stays as it is,
    /// nothing is written, and `not_yet` is the refusal. Anything else
    /// changed the setting since: a conflict.
    fn settle(&mut self, rec: &Record, not_yet: &'static str) -> Result<RecordState, HelperError> {
        let live = self.live(&rec.entry.change)?;
        if live == rec.entry.before {
            return Err(HelperError::policy(not_yet));
        }
        if live != rec.entry.after {
            return Err(HelperError::Conflict { actual: live });
        }
        let settled = RecordState::Reconciled(Reconciled::Committed);
        self.journal.finish(rec.id, settled).map_err(journal_err)?;
        Ok(settled)
    }

    /// True if change `id` is in effect: never undone, or its latest undo
    /// was itself undone (redone), and so on down the chain.
    fn in_effect(&self, id: u64) -> Result<bool, HelperError> {
        let mut id = id;
        let mut in_effect = true;
        // Each step moves to a strictly newer record, so this ends.
        while let Some(u) = self.journal.undone_by(id).map_err(journal_err)? {
            if u <= id {
                return Err(HelperError::journal_unavailable());
            }
            in_effect = !in_effect;
            id = u;
        }
        Ok(in_effect)
    }

    /// Redo by the original change's journal id: undoes the latest record
    /// that undid it, through the same path as any undo (7.4: "undoing an
    /// undo is redo by the same mechanism").
    fn redo(&mut self, id: u64) -> Result<Reply, HelperError> {
        self.journal.available().map_err(journal_err)?;
        self.env_precheck(id)?;
        self.redirect_precheck(id)?;
        // The change itself first, as undo does: a redo of a change that
        // never took effect, or has not yet, must not read as "applied".
        self.applied_record(id)?;
        // An undo whose outcome was unknown is settled first: once it has
        // landed, the change is undone and can be redone.
        self.settle_unconfirmed_undo(id)?;
        if self.in_effect(id)? {
            return Err(HelperError::policy(NOT_UNDONE));
        }
        let Some(undo) = self.journal.undone_by(id).map_err(journal_err)? else {
            return Err(HelperError::policy(NOT_UNDONE));
        };
        self.undo(undo)
    }

    /// The change that undoes `change`, whose target was `before`.
    fn inverse(
        change: &Change,
        before: &Snapshot,
        payload: Option<Vec<u8>>,
    ) -> Result<(Change, Option<Vec<u8>>), HelperError> {
        let bad = || HelperError::policy("the journal entry cannot be inverted");
        Ok(match (change, before) {
            (
                Change::Dns {
                    adapter, family, ..
                },
                Snapshot::Dns(cfg),
            ) => (
                Change::Dns {
                    adapter: *adapter,
                    family: *family,
                    to: cfg.clone(),
                },
                None,
            ),
            (Change::Ipv4 { .. }, Snapshot::Absent) => {
                return Err(HelperError::policy(REPAIR_NOT_UNDONE));
            }
            (Change::Ipv4 { adapter, .. }, Snapshot::Ipv4(cfg)) => (
                Change::Ipv4 {
                    adapter: *adapter,
                    to: *cfg,
                },
                None,
            ),
            (Change::AdapterEnabled { adapter, .. }, Snapshot::Enabled(v)) => (
                Change::AdapterEnabled {
                    adapter: *adapter,
                    to: *v,
                },
                None,
            ),
            (Change::NetworkCategory { network, .. }, Snapshot::Category(c)) => (
                Change::NetworkCategory {
                    network: *network,
                    to: *c,
                },
                None,
            ),
            (
                Change::WlanProfile {
                    interface,
                    profile,
                    present,
                },
                _,
            ) => {
                let data = if *present {
                    None
                } else {
                    // The saved profile must be the one the record says was
                    // deleted, as with the hosts file.
                    let xml = payload.ok_or_else(HelperError::journal_unavailable)?;
                    match before {
                        Snapshot::Present { digest } if wlan_profile_digest(&xml) == *digest => {}
                        _ => return Err(HelperError::journal_unavailable()),
                    }
                    Some(xml)
                };
                (
                    Change::WlanProfile {
                        interface: *interface,
                        profile: profile.clone(),
                        present: !present,
                    },
                    data,
                )
            }
            (Change::ServiceStartType { service, .. }, Snapshot::StartType(t)) => (
                Change::ServiceStartType {
                    service: service.clone(),
                    to: *t,
                },
                None,
            ),
            (Change::ServiceControl { service, action }, Snapshot::ServiceState(_)) => {
                let action = match action {
                    ServiceAction::Start => ServiceAction::Stop,
                    ServiceAction::Stop => ServiceAction::Start,
                    ServiceAction::Restart => {
                        return Err(HelperError::policy("a restart cannot be undone"));
                    }
                };
                (
                    Change::ServiceControl {
                        service: service.clone(),
                        action,
                    },
                    None,
                )
            }
            (Change::StartupEnabled { entry, .. }, Snapshot::Enabled(v)) => (
                Change::StartupEnabled {
                    entry: entry.clone(),
                    to: *v,
                },
                None,
            ),
            (
                Change::StartupEntry {
                    entry,
                    present,
                    enabled,
                    executable,
                },
                _,
            ) => {
                let data = if *present {
                    None
                } else {
                    Some(payload.ok_or_else(HelperError::journal_unavailable)?)
                };
                (
                    Change::StartupEntry {
                        entry: entry.clone(),
                        present: !present,
                        enabled: *enabled,
                        executable: executable.clone(),
                    },
                    data,
                )
            }
            (Change::Hibernation { .. }, Snapshot::Enabled(v)) => {
                (Change::Hibernation { to: *v }, None)
            }
            (Change::FastStartup { .. }, Snapshot::Enabled(v)) => {
                (Change::FastStartup { to: *v }, None)
            }
            (
                Change::PowerSetting {
                    scheme,
                    setting,
                    source,
                    ..
                },
                Snapshot::PowerValue(v),
            ) => (
                Change::PowerSetting {
                    scheme: *scheme,
                    setting: *setting,
                    source: *source,
                    to: *v,
                },
                None,
            ),
            (Change::AutoTime { .. }, Snapshot::Enabled(v)) => {
                (Change::AutoTime { to: *v }, payload)
            }
            (Change::AutoTimeZone { .. }, Snapshot::Enabled(v)) => {
                (Change::AutoTimeZone { to: *v }, None)
            }
            (Change::TimeZone { .. }, Snapshot::TimeZone(t)) => {
                (Change::TimeZone { to: t.clone() }, None)
            }
            (Change::HostsFile { .. }, Snapshot::Hosts { digest }) => {
                let old = payload.ok_or_else(HelperError::journal_unavailable)?;
                if op_proto::win::sha256(&old) != *digest {
                    return Err(HelperError::journal_unavailable());
                }
                (Change::HostsFile { to_digest: *digest }, Some(old))
            }
            (Change::MachineEnvVar { name, .. }, _) => env::inverse(name, before, payload)?,
            (Change::ControlPanelRedirect { .. }, _) => redirect::inverse(change)?,
            _ => return Err(bad()),
        })
    }

    /// Settles every `Pending` record left by a crash or by a terminal
    /// state that could not be written (7.3): live == after is `Committed`;
    /// anything else, live == before included, is `Unknown`. Run once at
    /// start, before serving.
    ///
    /// Never `Aborted`: the live write path closes a record as aborted only
    /// when it knows Windows accepted nothing (no accepted command, no
    /// timeout, no restart needed, no write that reported success without
    /// showing). A pending record does not say how its write ended, so a
    /// change that reads as before may still land (after a restart, say),
    /// and undo must not answer that it was never applied. An `Unknown`
    /// record that reads as before answers "not yet" until it shows.
    pub fn reconcile(&mut self) -> Vec<(u64, Reconciled)> {
        let Ok(pending) = self.journal.pending() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for rec in pending {
            let verdict = match self.live(&rec.entry.change) {
                Ok(live) if live == rec.entry.after => Reconciled::Committed,
                _ => Reconciled::Unknown,
            };
            if self
                .journal
                .finish(rec.id, RecordState::Reconciled(verdict))
                .is_ok()
            {
                out.push((rec.id, verdict));
            }
        }
        out
    }
}

#[path = "handler_env.rs"]
mod env;

#[path = "handler_redirect.rs"]
mod redirect;

#[cfg(test)]
#[path = "handler_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "handler_env_tests.rs"]
mod env_tests;

#[cfg(test)]
#[path = "handler_redirect_tests.rs"]
mod redirect_tests;
