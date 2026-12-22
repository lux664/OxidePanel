//! Handler tests against the fake backends and the in-memory journal.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use op_proto::{
    AdapterGuid, DnsConfig, DnsServer, Guid, HelperError, HostsEntry, HostsLine, IpFamily,
    Ipv4Config, MachineStartupId, MachineStartupLocation, NetworkCategory, NetworkId,
    PowerSettingId, PowerSource, Reply, Request, ServiceAction, ServiceName, ServiceState,
    Snapshot, StartType, TimeZoneId, TimeZoneSetting, WlanProfileName,
};

use super::{Control, Handler, SessionInfo};
use crate::backend::fake::{self, FakeAdapter, FakeBinaries, FakeClock, FakeServiceBehaviour};
use crate::backend::{
    BResult, BackendError, Backends, HostsBackend, ServiceInfo, ServiceKind, StartupEntry,
};
use crate::journal::{
    Change, FileJournal, JournalError, MachineJournal, MemJournal, NewRecord, Reconciled, Record,
    RecordState,
};

// ------------------------------------------------------------ harness

/// A [`MemJournal`] the test keeps a handle to after giving it to the
/// handler.
#[derive(Clone, Default)]
struct SharedJournal(Arc<Mutex<MemJournal>>);

impl SharedJournal {
    fn mem(&self) -> std::sync::MutexGuard<'_, MemJournal> {
        self.0.lock().unwrap()
    }
}

impl MachineJournal for SharedJournal {
    fn available(&self) -> Result<(), JournalError> {
        self.mem().available()
    }
    fn begin(&mut self, rec: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.mem().begin(rec, payload)
    }
    fn finish(&mut self, id: u64, state: RecordState) -> Result<(), JournalError> {
        self.mem().finish(id, state)
    }
    fn get(&self, id: u64) -> Result<Option<Record>, JournalError> {
        MachineJournal::get(&*self.mem(), id)
    }
    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError> {
        self.mem().payload(id)
    }
    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        self.mem().pending()
    }
    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.mem().undone_by(id)
    }
    fn unconfirmed_undo(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.mem().unconfirmed_undo(id)
    }
}

const ADAPTER: AdapterGuid = AdapterGuid(Guid([7; 16]));
const IFACE: Guid = Guid([0x11; 16]);
const NET: NetworkId = NetworkId(Guid([0x22; 16]));
const SVCHOST: &str = r"C:\Windows\System32\svchost.exe";
const SPOOLER_DLL: &str = r"C:\Windows\System32\spoolsv_fake.dll";
const AGENT: &str = r"C:\Program Files\Vendor\agent.exe";
const USER_AGENT: &str = r"C:\Users\Public\evil.exe";
const WIFI_XML: &[u8] = b"<WLANProfile><name>HomeWifi</name></WLANProfile>";

fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(a, b, c, d))
}

fn svc(kind: ServiceKind, start: StartType, state: ServiceState, image: &str) -> ServiceInfo {
    ServiceInfo {
        kind,
        start_type: Some(start),
        state,
        launch_protected: false,
        image_path: image.to_owned(),
        service_dll: None,
        running_dependents: vec![],
    }
}

fn run_entry() -> MachineStartupId {
    MachineStartupId {
        location: MachineStartupLocation::HklmRun,
        name: "VendorAgent".into(),
    }
}

fn hosts_original() -> Vec<u8> {
    b"# Copyright (c) Microsoft Corp.\r\n#\r\n# 127.0.0.1 localhost\r\n".to_vec()
}

/// A fake machine with one of everything.
fn machine() -> fake::SharedFake {
    let mut s = fake::FakeSystem::default();
    s.adapters.insert(
        ADAPTER,
        FakeAdapter {
            dns_v4: DnsConfig {
                servers: vec![DnsServer::plain(v4(192, 168, 1, 1))],
            },
            ..FakeAdapter::default()
        },
    );
    s.networks.insert(NET, NetworkCategory::Public);
    s.wlan.insert((IFACE, "HomeWifi".into()), WIFI_XML.to_vec());
    s.services.insert(
        "VendorSvc".into(),
        svc(
            ServiceKind::OwnProcess,
            StartType::Manual,
            ServiceState::Stopped,
            &format!("\"{AGENT}\" --service"),
        ),
    );
    s.services.insert(
        "Spooler2".into(),
        ServiceInfo {
            service_dll: Some(SPOOLER_DLL.into()),
            ..svc(
                ServiceKind::ShareProcess,
                StartType::Manual,
                ServiceState::Running,
                r"%SystemRoot%\System32\svchost.exe -k print",
            )
        },
    );
    s.services.insert(
        "UserSvc".into(),
        svc(
            ServiceKind::OwnProcess,
            StartType::Disabled,
            ServiceState::Stopped,
            USER_AGENT,
        ),
    );
    s.services.insert(
        "Driver1".into(),
        svc(
            ServiceKind::Driver,
            StartType::Manual,
            ServiceState::Running,
            r"C:\Windows\System32\drivers\d.sys",
        ),
    );
    s.services.insert(
        "Protected1".into(),
        ServiceInfo {
            launch_protected: true,
            ..svc(
                ServiceKind::OwnProcess,
                StartType::Automatic,
                ServiceState::Running,
                AGENT,
            )
        },
    );
    s.services.insert(
        "RpcSs".into(),
        svc(
            ServiceKind::ShareProcess,
            StartType::Automatic,
            ServiceState::Running,
            SVCHOST,
        ),
    );
    s.services.insert(
        "Parent".into(),
        ServiceInfo {
            running_dependents: vec!["Child".into()],
            ..svc(
                ServiceKind::OwnProcess,
                StartType::Manual,
                ServiceState::Running,
                AGENT,
            )
        },
    );
    s.startup.insert(
        run_entry(),
        StartupEntry {
            enabled: false,
            data: format!("\"{AGENT}\" /tray").into_bytes(),
            executable: Some(PathBuf::from(AGENT)),
        },
    );
    s.startup.insert(
        MachineStartupId {
            location: MachineStartupLocation::HklmRun,
            name: "Sketchy".into(),
        },
        StartupEntry {
            enabled: false,
            data: USER_AGENT.as_bytes().to_vec(),
            executable: Some(PathBuf::from(USER_AGENT)),
        },
    );
    s.hibernation = true;
    s.hosts = hosts_original();
    Arc::new(Mutex::new(s))
}

fn binaries() -> FakeBinaries {
    let mut b = FakeBinaries::default();
    b.env.insert("SystemRoot".into(), r"C:\Windows".into());
    b.admin_only = [AGENT, SVCHOST, SPOOLER_DLL]
        .into_iter()
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    b
}

struct Rig {
    sys: fake::SharedFake,
    journal: SharedJournal,
    h: Handler,
}

impl Rig {
    fn new() -> Self {
        Self::with(machine(), SharedJournal::default())
    }

    fn with(sys: fake::SharedFake, journal: SharedJournal) -> Self {
        let mut h = Handler::new(
            fake::backends(&sys, binaries()),
            Box::new(journal.clone()),
            Box::new(FakeClock(1_700_000_000_000)),
        );
        h.service_wait = Duration::from_millis(60);
        h.service_poll = Duration::from_millis(5);
        h.set_session(SessionInfo {
            acting_for: "S-1-5-21-1-2-3-1001".into(),
            logon_luid: 0x1234,
            ui_pid: 4242,
        });
        Self { sys, journal, h }
    }

    fn send(&mut self, req: Request) -> Result<Reply, HelperError> {
        let (r, c) = self.h.handle_checked(req);
        assert_eq!(c, Control::Continue);
        r
    }

    fn writes(&self) -> u32 {
        self.sys.lock().unwrap().writes
    }

    fn records(&self) -> Vec<Record> {
        self.journal.mem().records()
    }

    /// Asserts the request was refused with nothing written anywhere.
    fn refused(&mut self, req: Request) -> HelperError {
        let writes = self.writes();
        let events = self.journal.mem().events().len();
        let err = self.send(req).expect_err("request must be refused");
        assert_eq!(self.writes(), writes, "a refused request wrote: {err}");
        assert_eq!(
            self.journal.mem().events().len(),
            events,
            "a refused request journalled: {err}"
        );
        err
    }
}

fn applied_id(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("expected Applied, got {other:?}"),
    }
}

fn undo(id: u64) -> Request {
    Request::UndoMachineChange { journal_id: id }
}

fn is_policy(e: &HelperError) -> bool {
    matches!(e, HelperError::PolicyDenied { .. })
}

fn set_dns(servers: Vec<IpAddr>, expected: Vec<IpAddr>) -> Request {
    Request::SetDnsServers {
        adapter: ADAPTER,
        family: IpFamily::V4,
        servers: plain(servers),
        expected_current: DnsConfig {
            servers: plain(expected),
        },
    }
}

fn plain(servers: Vec<IpAddr>) -> Vec<DnsServer> {
    servers.into_iter().map(DnsServer::plain).collect()
}

fn start_type(name: &str, to: StartType, expected: StartType) -> Request {
    Request::SetServiceStartType {
        service: ServiceName(name.into()),
        start_type: to,
        expected_current: expected,
    }
}

fn control(name: &str, action: ServiceAction, expected: ServiceState) -> Request {
    Request::ControlService {
        service: ServiceName(name.into()),
        action,
        expected_state: expected,
    }
}

fn sha(b: &[u8]) -> [u8; 32] {
    op_proto::win::sha256(b)
}

// ------------------------------------------------------------ session

#[test]
fn ping_and_shutdown() {
    let mut r = Rig::new();
    assert_eq!(
        r.h.handle(Request::Ping),
        (Ok(Reply::Pong), Control::Continue)
    );
    assert_eq!(
        r.h.handle(Request::Shutdown),
        (Ok(Reply::ShuttingDown), Control::Exit)
    );
    assert_eq!(r.writes(), 0);
    assert!(r.records().is_empty());
}

// ------------------------------------------------------------ validation

#[test]
fn static_validation_writes_nothing() {
    let mut r = Rig::new();
    let bad = vec![
        set_dns(
            vec![
                v4(1, 1, 1, 1),
                v4(1, 0, 0, 1),
                v4(8, 8, 8, 8),
                v4(8, 8, 4, 4),
                v4(9, 9, 9, 9),
            ],
            vec![v4(192, 168, 1, 1)],
        ),
        set_dns(vec![v4(255, 255, 255, 255)], vec![v4(192, 168, 1, 1)]),
        start_type("bad name!", StartType::Manual, StartType::Manual),
        start_type(r"..\..\x", StartType::Manual, StartType::Manual),
        Request::SetNetworkCategory {
            network: NET,
            category: NetworkCategory::DomainAuthenticated,
            expected_current: NetworkCategory::Public,
        },
        Request::DeleteMachineStartupEntry {
            entry: MachineStartupId {
                location: MachineStartupLocation::CommonStartupFolder,
                name: r"..\evil.lnk".into(),
            },
            expected_data_digest: [0; 32],
        },
        Request::SetPowerSetting {
            scheme: Guid([1; 16]),
            setting: PowerSettingId {
                subgroup: Guid([2; 16]),
                setting: Guid([3; 16]),
            },
            source: PowerSource::Ac,
            value: 1,
            expected_current: 0,
        },
        undo(0),
    ];
    for req in bad {
        let e = r.refused(req.clone());
        assert!(
            matches!(e, HelperError::InvalidParameter { .. }),
            "{req:?} gave {e:?}"
        );
    }
}

// ------------------------------------------------------------ DNS

#[test]
fn dns_set_undo_redo() {
    let mut r = Rig::new();
    let id = applied_id(r.send(set_dns(
        vec![v4(1, 1, 1, 1), v4(1, 0, 0, 1)],
        vec![v4(192, 168, 1, 1)],
    )));
    assert_eq!(
        r.sys.lock().unwrap().adapters[&ADAPTER].dns_v4.servers,
        plain(vec![v4(1, 1, 1, 1), v4(1, 0, 0, 1)])
    );
    let rec = &r.records()[0];
    assert_eq!(rec.state, RecordState::Committed);
    assert_eq!(rec.entry.acting_for, "S-1-5-21-1-2-3-1001");
    assert_eq!(rec.entry.ui_pid, 4242);
    assert_eq!(rec.entry.time_unix_ms, 1_700_000_000_000);

    let undo_id = match r.send(undo(id)) {
        Ok(Reply::Undone {
            journal_id, undoes, ..
        }) => {
            assert_eq!(undoes, id);
            journal_id
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        r.sys.lock().unwrap().adapters[&ADAPTER].dns_v4.servers,
        plain(vec![v4(192, 168, 1, 1)])
    );
    // Undoing twice is refused; undoing the undo is a redo.
    assert!(is_policy(&r.refused(undo(id))));
    assert!(matches!(r.send(undo(undo_id)), Ok(Reply::Undone { .. })));
    assert_eq!(
        r.sys.lock().unwrap().adapters[&ADAPTER].dns_v4.servers,
        plain(vec![v4(1, 1, 1, 1), v4(1, 0, 0, 1)])
    );
}

#[test]
fn stale_expectation_is_conflict_with_live_state() {
    let mut r = Rig::new();
    let e = r.refused(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(10, 0, 0, 1)]));
    assert_eq!(
        e,
        HelperError::Conflict {
            actual: Snapshot::Dns(DnsConfig {
                servers: vec![DnsServer::plain(v4(192, 168, 1, 1))]
            })
        }
    );
}

#[test]
fn unknown_targets_are_not_found() {
    let mut r = Rig::new();
    let reqs = vec![
        Request::SetDnsServers {
            adapter: AdapterGuid(Guid([99; 16])),
            family: IpFamily::V4,
            servers: vec![],
            expected_current: DnsConfig { servers: vec![] },
        },
        Request::SetNetworkCategory {
            network: NetworkId(Guid([9; 16])),
            category: NetworkCategory::Private,
            expected_current: NetworkCategory::Public,
        },
        start_type("NoSuchSvc", StartType::Manual, StartType::Manual),
        Request::DeleteWlanProfile {
            interface: IFACE,
            profile: WlanProfileName("Nope".into()),
            expected_profile_digest: [0; 32],
        },
        Request::DeleteMachineStartupEntry {
            entry: MachineStartupId {
                location: MachineStartupLocation::HklmRun32,
                name: "Nope".into(),
            },
            expected_data_digest: [0; 32],
        },
        undo(12345),
    ];
    for req in reqs {
        let e = r.refused(req.clone());
        assert!(
            matches!(e, HelperError::NotFound { .. }),
            "{req:?} gave {e:?}"
        );
    }
}

#[test]
fn os_failure_is_journalled_as_aborted() {
    let mut r = Rig::new();
    r.sys.lock().unwrap().fail_next_write = Some(5);
    let e = r
        .send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]))
        .unwrap_err();
    assert_eq!(
        e,
        HelperError::Os {
            code: 5,
            record: op_proto::WriteRecord::Aborted { journal_id: 1 }
        }
    );
    let recs = r.records();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].state, RecordState::Aborted { os_code: 5 });
    // An aborted change cannot be undone.
    assert!(is_policy(&r.refused(undo(recs[0].id))));
}

#[test]
fn undo_after_drift_is_conflict() {
    let mut r = Rig::new();
    let id = applied_id(r.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)])));
    // Something else changes DNS behind the helper's back.
    r.sys
        .lock()
        .unwrap()
        .adapters
        .get_mut(&ADAPTER)
        .unwrap()
        .dns_v4 = DnsConfig {
        servers: vec![DnsServer::plain(v4(9, 9, 9, 9))],
    };
    let e = r.refused(undo(id));
    assert!(matches!(e, HelperError::Conflict { .. }), "{e:?}");
}

// ------------------------------------------------------------ other network

#[test]
fn ipv4_adapter_and_category() {
    let mut r = Rig::new();
    let cfg = Ipv4Config::Static {
        address: Ipv4Addr::new(192, 168, 1, 50),
        prefix_len: 24,
        gateway: Some(Ipv4Addr::new(192, 168, 1, 1)),
    };
    let id = applied_id(r.send(Request::SetIpv4Config {
        adapter: ADAPTER,
        config: cfg,
        expected_current: Ipv4Config::Dhcp,
    }));
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(
        r.sys.lock().unwrap().adapters[&ADAPTER].ipv4,
        Ipv4Config::Dhcp
    );

    applied_id(r.send(Request::SetAdapterEnabled {
        adapter: ADAPTER,
        enabled: false,
        expected_current: true,
    }));
    assert!(!r.sys.lock().unwrap().adapters[&ADAPTER].enabled);

    let id = applied_id(r.send(Request::SetNetworkCategory {
        network: NET,
        category: NetworkCategory::Private,
        expected_current: NetworkCategory::Public,
    }));
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(
        r.sys.lock().unwrap().networks[&NET],
        NetworkCategory::Public
    );
}

#[test]
fn wlan_delete_keeps_profile_for_undo() {
    let mut r = Rig::new();
    let wrong = r.refused(Request::DeleteWlanProfile {
        interface: IFACE,
        profile: WlanProfileName("HomeWifi".into()),
        expected_profile_digest: [0; 32],
    });
    assert!(matches!(wrong, HelperError::Conflict { .. }));

    let id = applied_id(r.send(Request::DeleteWlanProfile {
        interface: IFACE,
        profile: WlanProfileName("HomeWifi".into()),
        expected_profile_digest: sha(WIFI_XML),
    }));
    assert!(r.sys.lock().unwrap().wlan.is_empty());
    assert!(r.records()[0].has_payload);
    match r.send(undo(id)) {
        Ok(Reply::Undone { after, .. }) => assert_eq!(
            after,
            Snapshot::Present {
                digest: sha(WIFI_XML)
            }
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        r.sys.lock().unwrap().wlan[&(IFACE, "HomeWifi".to_owned())],
        WIFI_XML
    );
}

// ------------------------------------------------------------ services

#[test]
fn service_start_type_set_and_undo() {
    let mut r = Rig::new();
    let id = applied_id(r.send(start_type(
        "VendorSvc",
        StartType::AutomaticDelayed,
        StartType::Manual,
    )));
    assert_eq!(
        r.sys.lock().unwrap().services["VendorSvc"].start_type,
        Some(StartType::AutomaticDelayed)
    );
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(
        r.sys.lock().unwrap().services["VendorSvc"].start_type,
        Some(StartType::Manual)
    );
}

#[test]
fn service_policy_denials() {
    let mut r = Rig::new();
    let denied = vec![
        // Driver.
        start_type("Driver1", StartType::Disabled, StartType::Manual),
        // Launch-protected.
        start_type("Protected1", StartType::Disabled, StartType::Automatic),
        // Denylisted.
        start_type("RpcSs", StartType::Disabled, StartType::Automatic),
        control("RpcSs", ServiceAction::Stop, ServiceState::Running),
        // Running dependants.
        control("Parent", ServiceAction::Stop, ServiceState::Running),
        // Binary in a user-writable place: enabling or starting refused.
        start_type("UserSvc", StartType::Manual, StartType::Disabled),
        // Wrong state for the action.
        control("VendorSvc", ServiceAction::Stop, ServiceState::Stopped),
    ];
    for req in denied {
        let e = r.refused(req.clone());
        assert!(is_policy(&e), "{req:?} gave {e:?}");
    }
    // Disabling a service with a user-writable binary is allowed: it can
    // only reduce what runs.
    applied_id(r.send(start_type(
        "UserSvc",
        StartType::Disabled,
        StartType::Disabled,
    )));
}

#[test]
fn svchost_service_needs_an_admin_only_dll() {
    let mut r = Rig::new();
    // DLL passes: restart allowed.
    assert!(
        r.send(control(
            "Spooler2",
            ServiceAction::Restart,
            ServiceState::Running
        ))
        .is_ok()
    );

    // DLL moved to a user-writable place: refused.
    r.sys
        .lock()
        .unwrap()
        .services
        .get_mut("Spooler2")
        .unwrap()
        .service_dll = Some(r"C:\Users\Public\x.dll".into());
    let e = r.refused(control(
        "Spooler2",
        ServiceAction::Restart,
        ServiceState::Running,
    ));
    assert!(is_policy(&e), "{e:?}");

    // No ServiceDll at all: cannot be located, refused.
    r.sys
        .lock()
        .unwrap()
        .services
        .get_mut("Spooler2")
        .unwrap()
        .service_dll = None;
    assert!(is_policy(&r.refused(control(
        "Spooler2",
        ServiceAction::Restart,
        ServiceState::Running
    ))));
}

#[test]
fn service_start_stop_and_undo() {
    let mut r = Rig::new();
    let id = applied_id(r.send(control(
        "VendorSvc",
        ServiceAction::Start,
        ServiceState::Stopped,
    )));
    assert_eq!(
        r.sys.lock().unwrap().services["VendorSvc"].state,
        ServiceState::Running
    );
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(
        r.sys.lock().unwrap().services["VendorSvc"].state,
        ServiceState::Stopped
    );
}

#[test]
fn restart_cannot_be_undone() {
    let mut r = Rig::new();
    let id = applied_id(r.send(control(
        "Spooler2",
        ServiceAction::Restart,
        ServiceState::Running,
    )));
    assert!(is_policy(&r.refused(undo(id))));
}

#[test]
fn stuck_service_times_out_and_is_aborted() {
    let mut r = Rig::new();
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("VendorSvc".into(), FakeServiceBehaviour::Stuck);
    let e = r
        .send(control(
            "VendorSvc",
            ServiceAction::Start,
            ServiceState::Stopped,
        ))
        .unwrap_err();
    assert_eq!(
        e,
        HelperError::TimedOut {
            last_seen: Snapshot::ServiceState(ServiceState::StartPending),
            record: op_proto::WriteRecord::Unknown { journal_id: 1 }
        }
    );
    // The service moved (StartPending): the outcome is recorded as Unknown,
    // not Aborted. Undo settles an unknown record from what is live; this
    // one is neither before nor after, so it is a conflict.
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
    assert_eq!(
        r.refused(undo(r.records()[0].id)),
        HelperError::Conflict {
            actual: Snapshot::ServiceState(ServiceState::StartPending)
        }
    );
}

#[test]
fn restart_stuck_in_stop_is_unknown() {
    let mut r = Rig::new();
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("Spooler2".into(), FakeServiceBehaviour::Stuck);
    let e = r
        .send(control(
            "Spooler2",
            ServiceAction::Restart,
            ServiceState::Running,
        ))
        .unwrap_err();
    assert_eq!(
        e,
        HelperError::TimedOut {
            last_seen: Snapshot::ServiceState(ServiceState::StopPending),
            record: op_proto::WriteRecord::Unknown { journal_id: 1 }
        }
    );
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
}

#[test]
fn power_value_range_and_step() {
    // Requests also pass the allowlist limits in validation;
    // `plan` is exercised directly for the range check behind it.
    let r = Rig::new();
    let scheme = Guid([1; 16]);
    let setting = PowerSettingId {
        subgroup: Guid([2; 16]),
        setting: Guid([3; 16]),
    };
    {
        let mut s = r.sys.lock().unwrap();
        s.power_schemes.insert(scheme.0);
        s.power_ranges.insert(
            setting,
            crate::backend::PowerRange {
                min: 60,
                max: 3600,
                increment: 60,
            },
        );
    }
    let change = |to| Change::PowerSetting {
        scheme,
        setting,
        source: PowerSource::Ac,
        to,
    };
    let current = Snapshot::PowerValue(0);
    for good in [60, 600, 3600] {
        assert!(
            r.h.plan(change(good), &current, None, None).is_ok(),
            "{good}"
        );
    }
    for bad in [0, 59, 3660, 90] {
        let e = r.h.plan(change(bad), &current, None, None).unwrap_err();
        assert!(
            matches!(e, HelperError::InvalidParameter { .. }),
            "{bad}: {e:?}"
        );
    }
    // Unknown scheme: NotFound.
    let other = Change::PowerSetting {
        scheme: Guid([9; 16]),
        setting,
        source: PowerSource::Ac,
        to: 600,
    };
    let e = r.h.plan(other, &current, None, None).unwrap_err();
    assert!(matches!(e, HelperError::NotFound { .. }), "{e:?}");
}

// ------------------------------------------------------------ startup

#[test]
fn startup_enable_requires_admin_only_program() {
    let mut r = Rig::new();
    let sketchy = MachineStartupId {
        location: MachineStartupLocation::HklmRun,
        name: "Sketchy".into(),
    };
    let e = r.refused(Request::SetMachineStartupEnabled {
        entry: sketchy.clone(),
        enabled: true,
        expected_current: false,
    });
    assert!(is_policy(&e), "{e:?}");

    let id = applied_id(r.send(Request::SetMachineStartupEnabled {
        entry: run_entry(),
        enabled: true,
        expected_current: false,
    }));
    assert!(r.sys.lock().unwrap().startup[&run_entry()].enabled);
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert!(!r.sys.lock().unwrap().startup[&run_entry()].enabled);
}

#[test]
fn startup_delete_and_restore() {
    let mut r = Rig::new();
    let original = r.sys.lock().unwrap().startup[&run_entry()].clone();
    let id = applied_id(r.send(Request::DeleteMachineStartupEntry {
        entry: run_entry(),
        expected_data_digest: sha(&original.data),
    }));
    assert!(!r.sys.lock().unwrap().startup.contains_key(&run_entry()));
    // Deleting again: already gone.
    let e = r.refused(Request::DeleteMachineStartupEntry {
        entry: run_entry(),
        expected_data_digest: sha(&original.data),
    });
    assert!(matches!(e, HelperError::NotFound { .. }));

    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(r.sys.lock().unwrap().startup[&run_entry()], original);
}

#[test]
fn restoring_an_enabled_entry_rechecks_its_program() {
    let mut r = Rig::new();
    // An enabled entry whose program is admin-only today...
    r.sys
        .lock()
        .unwrap()
        .startup
        .get_mut(&run_entry())
        .unwrap()
        .enabled = true;
    let data = r.sys.lock().unwrap().startup[&run_entry()].data.clone();
    let id = applied_id(r.send(Request::DeleteMachineStartupEntry {
        entry: run_entry(),
        expected_data_digest: sha(&data),
    }));
    // ...is deleted, then its folder becomes user-writable before the undo.
    let mut h = Handler::new(
        fake::backends(&r.sys, FakeBinaries::default()),
        Box::new(r.journal.clone()),
        Box::new(FakeClock(1)),
    );
    let (res, _) = h.handle(undo(id));
    assert!(is_policy(&res.unwrap_err()));
    assert!(!r.sys.lock().unwrap().startup.contains_key(&run_entry()));
}

// ------------------------------------------------------------ power

#[test]
fn hibernation_and_fast_startup() {
    let mut r = Rig::new();
    let id = applied_id(r.send(Request::SetHibernation {
        enabled: false,
        expected_current: true,
    }));
    assert!(!r.sys.lock().unwrap().hibernation);
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert!(r.sys.lock().unwrap().hibernation);

    let e = r.refused(Request::SetFastStartup {
        enabled: true,
        expected_current: true,
    });
    assert_eq!(
        e,
        HelperError::Conflict {
            actual: Snapshot::Enabled(false)
        }
    );
}

// ------------------------------------------------------------ hosts

fn hosts_lines() -> Vec<HostsLine> {
    vec![
        HostsLine::Comment(" managed by OxidePanel".into()),
        HostsLine::Entry(HostsEntry {
            address: v4(127, 0, 0, 1),
            hostnames: vec!["dev.test".into()],
            enabled: true,
            comment: None,
        }),
    ]
}

#[test]
fn hosts_write_and_undo() {
    let mut r = Rig::new();
    let id = applied_id(r.send(Request::SetHostsFile {
        lines: hosts_lines(),
        expected_digest: sha(&hosts_original()),
    }));
    let written = r.sys.lock().unwrap().hosts.clone();
    assert_eq!(written, op_proto::hosts::render(&hosts_lines()));
    assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
    assert_eq!(r.sys.lock().unwrap().hosts, hosts_original());
}

#[test]
fn hosts_stale_digest_is_conflict() {
    let mut r = Rig::new();
    let e = r.refused(Request::SetHostsFile {
        lines: hosts_lines(),
        expected_digest: [7; 32],
    });
    assert_eq!(
        e,
        HelperError::Conflict {
            actual: Snapshot::Hosts {
                digest: sha(&hosts_original())
            }
        }
    );
}

// ------------------------------------------------------------ journal

#[test]
fn unavailable_journal_refuses_every_change() {
    let mut r = Rig::new();
    r.journal.mem().unavailable = Some("bad ACL".into());
    let e = r.refused(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]));
    assert_eq!(e, HelperError::journal_unavailable());
    assert_eq!(r.refused(undo(1)), HelperError::journal_unavailable());
    // Ping still works.
    assert_eq!(r.send(Request::Ping), Ok(Reply::Pong));
}

/// A crash at every durable write point leaves a journal that start-up
/// reconciliation settles correctly.
#[test]
fn reconcile_after_crash_at_each_point() {
    // Run one change to completion to learn the event sequence.
    let mut full = Rig::new();
    applied_id(full.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)])));
    let complete = full.journal.mem().clone();
    assert_eq!(complete.events().len(), 2); // Begin, Finish

    // Crash after Begin: live == before. The write may not have run, or
    // may still land: Unknown, and undo answers "not yet", never "never
    // applied".
    let j = SharedJournal(Arc::new(Mutex::new(complete.truncated(1))));
    let mut r = Rig::with(machine(), j);
    assert_eq!(r.h.reconcile(), vec![(1, Reconciled::Unknown)]);
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
    assert_eq!(
        r.refused(undo(1)),
        HelperError::policy(op_proto::refusal::NOT_YET)
    );

    // Crash after the write, before Finish: live == after -> Committed,
    // and the change can then be undone.
    let j = SharedJournal(Arc::new(Mutex::new(complete.truncated(1))));
    let mut r = Rig::with(full.sys.clone(), j);
    assert_eq!(r.h.reconcile(), vec![(1, Reconciled::Committed)]);
    assert!(matches!(r.send(undo(1)), Ok(Reply::Undone { .. })));

    // Crash after Finish: nothing pending.
    let j = SharedJournal(Arc::new(Mutex::new(complete.truncated(2))));
    let mut r = Rig::with(machine(), j);
    assert!(r.h.reconcile().is_empty());

    // Something else changed the target meanwhile: Unknown, never undone.
    let sys = machine();
    sys.lock()
        .unwrap()
        .adapters
        .get_mut(&ADAPTER)
        .unwrap()
        .dns_v4 = DnsConfig {
        servers: vec![DnsServer::plain(v4(9, 9, 9, 9))],
    };
    let j = SharedJournal(Arc::new(Mutex::new(complete.truncated(1))));
    let mut r = Rig::with(sys, j);
    assert_eq!(r.h.reconcile(), vec![(1, Reconciled::Unknown)]);
    assert!(matches!(r.refused(undo(1)), HelperError::Conflict { .. }));
}

/// A2: a service stop Windows accepted that had not shown when its record
/// was left pending (its terminal state could not be written) is, after a
/// restart of the helper on the same file journal, an unknown record:
/// undo answers "not yet" until the stop lands, then undoes it. Never
/// "never applied".
#[test]
fn a_pending_change_that_may_still_land_is_not_reported_never_applied() {
    let dir = scratch_journal("may-land");
    let sys = machine();
    sys.lock()
        .unwrap()
        .service_behaviour
        .insert("Spooler2".into(), FakeServiceBehaviour::Unmoved);
    let id = {
        let file = FileJournal::open(&dir, |_| Ok(())).unwrap();
        let mut r = file_rig(sys.clone(), Box::new(NoFinish(file)));
        let e = r
            .send(control(
                "Spooler2",
                ServiceAction::Stop,
                ServiceState::Running,
            ))
            .unwrap_err();
        let Some(op_proto::WriteRecord::Unknown { journal_id }) = e.record() else {
            panic!("expected an unknown record, got {e:?}");
        };
        journal_id
    };
    // A new helper on the same folder: the record is still pending.
    let mut r = file_rig(
        sys.clone(),
        Box::new(FileJournal::open(&dir, |_| Ok(())).unwrap()),
    );
    assert_eq!(r.h.reconcile(), vec![(id, Reconciled::Unknown)]);
    assert_eq!(
        r.send(undo(id)),
        Err(HelperError::policy(op_proto::refusal::NOT_YET))
    );
    // The accepted stop lands after all: now it can be undone.
    {
        let mut s = sys.lock().unwrap();
        s.service_behaviour.remove("Spooler2");
        s.services.get_mut("Spooler2").unwrap().state = ServiceState::Stopped;
    }
    let u = r.send(undo(id));
    assert!(
        matches!(u, Ok(Reply::Undone { undoes, .. }) if undoes == id),
        "{u:?}"
    );
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The other case: a write the live path knows changed nothing (it failed,
/// nothing was accepted, the target reads as before) is closed as aborted
/// on the file journal, and stays "never applied" after a restart.
#[test]
fn a_change_known_to_have_changed_nothing_stays_never_applied() {
    let dir = scratch_journal("aborted");
    let sys = machine();
    let id = {
        let file = FileJournal::open(&dir, |_| Ok(())).unwrap();
        let mut r = file_rig(sys.clone(), Box::new(file));
        sys.lock().unwrap().fail_next_write = Some(5);
        let e = r
            .send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]))
            .unwrap_err();
        let Some(op_proto::WriteRecord::Aborted { journal_id }) = e.record() else {
            panic!("expected an aborted record, got {e:?}");
        };
        journal_id
    };
    let mut r = file_rig(sys, Box::new(FileJournal::open(&dir, |_| Ok(())).unwrap()));
    assert!(r.h.reconcile().is_empty(), "nothing pending");
    assert_eq!(
        r.send(undo(id)),
        Err(HelperError::policy(op_proto::refusal::NEVER_APPLIED))
    );
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handler over the fake machine and the given journal (a file journal).
struct FileRig {
    h: Handler,
}

impl FileRig {
    fn send(&mut self, req: Request) -> Result<Reply, HelperError> {
        let (r, c) = self.h.handle_checked(req);
        assert_eq!(c, Control::Continue);
        r
    }
}

fn file_rig(sys: fake::SharedFake, journal: Box<dyn MachineJournal>) -> FileRig {
    let mut h = Handler::new(
        fake::backends(&sys, binaries()),
        journal,
        Box::new(FakeClock(1_700_000_000_000)),
    );
    h.service_wait = Duration::from_millis(60);
    h.service_poll = Duration::from_millis(5);
    h.set_session(SessionInfo {
        acting_for: "S-1-5-21-1-2-3-1001".into(),
        logon_luid: 0x1234,
        ui_pid: 4242,
    });
    FileRig { h }
}

/// A scratch folder for a file journal, unique to this test run.
pub(super) fn scratch_journal(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "oxidepanel-handler-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(d.join("payload")).unwrap();
    d
}

/// A file journal whose terminal states cannot be written: records stay
/// pending, as when the disk fails after a write.
pub(super) struct NoFinish(pub(super) FileJournal);

impl MachineJournal for NoFinish {
    fn available(&self) -> Result<(), JournalError> {
        self.0.available()
    }
    fn begin(&mut self, rec: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.0.begin(rec, payload)
    }
    fn finish(&mut self, _: u64, _: RecordState) -> Result<(), JournalError> {
        Err(JournalError::Io("scripted: finish fails".into()))
    }
    fn get(&self, id: u64) -> Result<Option<Record>, JournalError> {
        self.0.get(id)
    }
    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError> {
        self.0.payload(id)
    }
    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        self.0.pending()
    }
    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.0.undone_by(id)
    }
    fn unconfirmed_undo(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.0.unconfirmed_undo(id)
    }
}

#[test]
fn failed_finish_reports_journal_unavailable_then_reconciles() {
    let mut r = Rig::new();
    r.journal.mem().fail_finish = true;
    let e = r
        .send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]))
        .unwrap_err();
    // The write happened; the record stays Pending until reconciliation,
    // and the reply names it.
    let id = r.records()[0].id;
    assert_eq!(
        e,
        HelperError::JournalUnavailable {
            record: op_proto::WriteRecord::Unknown { journal_id: id }
        }
    );
    assert_eq!(r.records()[0].state, RecordState::Pending);
    r.journal.mem().fail_finish = false;
    assert_eq!(r.h.reconcile(), vec![(1, Reconciled::Committed)]);
}

/// Version 5: `JournalUnavailable` after a write names the pending record,
/// and undo by that id settles it once the journal works again.
#[test]
fn journal_failure_after_a_write_names_the_record_that_undo_settles() {
    let mut r = Rig::new();
    r.journal.mem().fail_finish = true;
    let e = r
        .send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]))
        .unwrap_err();
    let Some(op_proto::WriteRecord::Unknown { journal_id: id }) = e.record() else {
        panic!("expected an unknown record, got {e:?}");
    };
    r.journal.mem().fail_finish = false;
    assert!(matches!(
        r.send(undo(id)),
        Ok(Reply::Undone { undoes, .. }) if undoes == id
    ));
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Committed)
    );
}

// ------------------------------------------------------------ not implemented

struct NoHosts;
impl HostsBackend for NoHosts {
    fn read(&self) -> BResult<Vec<u8>> {
        Err(BackendError::NotImplemented)
    }
    fn write(&mut self, _: &[u8]) -> BResult<()> {
        Err(BackendError::NotImplemented)
    }
}

#[test]
fn not_implemented_backend_maps_to_typed_error() {
    let sys = machine();
    let b = Backends {
        hosts: Box::new(NoHosts),
        ..fake::backends(&sys, binaries())
    };
    let journal = SharedJournal::default();
    let mut h = Handler::new(b, Box::new(journal.clone()), Box::new(FakeClock(1)));
    let (res, _) = h.handle(Request::SetHostsFile {
        lines: hosts_lines(),
        expected_digest: [0; 32],
    });
    assert_eq!(res, Err(HelperError::NotImplemented));
    assert!(journal.mem().events().is_empty());
}

#[test]
fn change_records_carry_no_ui_supplied_undo_values() {
    // The undo request carries only an id; the inverse comes from the
    // journal's `before`.
    let mut r = Rig::new();
    let id = applied_id(r.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)])));
    let rec = r.records().into_iter().find(|x| x.id == id).unwrap();
    assert_eq!(
        rec.entry.before,
        Snapshot::Dns(DnsConfig {
            servers: vec![DnsServer::plain(v4(192, 168, 1, 1))]
        })
    );
    assert!(matches!(rec.entry.change, Change::Dns { .. }));
}

// ------------------------------------------------------------ protocol 3

fn zone(name: &str, auto_dst: bool) -> TimeZoneSetting {
    TimeZoneSetting {
        zone: TimeZoneId(name.into()),
        auto_dst,
    }
}

/// A machine with a time zone and two zones to choose from.
fn clock_machine() -> fake::SharedFake {
    let sys = machine();
    {
        let mut s = sys.lock().unwrap();
        s.time_zone = Some(zone("W. Europe Standard Time", true));
        s.zones = ["W. Europe Standard Time", "GMT Standard Time"]
            .into_iter()
            .map(String::from)
            .collect();
        s.auto_time = true;
    }
    sys
}

#[test]
fn redo_by_the_original_id_cycles() {
    let mut r = Rig::new();
    let id = applied_id(r.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)])));
    let dns = |r: &Rig| {
        r.sys.lock().unwrap().adapters[&ADAPTER]
            .dns_v4
            .servers
            .clone()
    };

    // A change in effect cannot be redone.
    assert!(is_policy(
        &r.refused(Request::RedoMachineChange { journal_id: id })
    ));
    for _ in 0..3 {
        assert!(matches!(r.send(undo(id)), Ok(Reply::Undone { .. })));
        assert_eq!(dns(&r), plain(vec![v4(192, 168, 1, 1)]));
        assert!(is_policy(&r.refused(undo(id))));
        assert!(matches!(
            r.send(Request::RedoMachineChange { journal_id: id }),
            Ok(Reply::Undone { .. })
        ));
        assert_eq!(dns(&r), plain(vec![v4(1, 1, 1, 1)]));
        assert!(is_policy(
            &r.refused(Request::RedoMachineChange { journal_id: id })
        ));
    }
    assert!(matches!(
        r.refused(Request::RedoMachineChange { journal_id: 999 }),
        HelperError::NotFound { .. }
    ));
}

#[test]
fn redo_after_drift_is_conflict() {
    let mut r = Rig::new();
    let id = applied_id(r.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)])));
    r.send(undo(id)).unwrap();
    r.sys
        .lock()
        .unwrap()
        .adapters
        .get_mut(&ADAPTER)
        .unwrap()
        .dns_v4 = DnsConfig {
        servers: plain(vec![v4(9, 9, 9, 9)]),
    };
    let e = r.refused(Request::RedoMachineChange { journal_id: id });
    assert!(matches!(e, HelperError::Conflict { .. }), "{e}");
}

#[test]
fn actions_run_but_are_not_journalled() {
    let mut r = Rig::with(clock_machine(), SharedJournal::default());
    assert_eq!(r.send(Request::FlushDnsCache), Ok(Reply::Done));
    assert_eq!(r.send(Request::SyncTimeNow), Ok(Reply::Done));
    assert_eq!(
        r.send(Request::SetSystemTime {
            unix_seconds: op_proto::MIN_SYSTEM_TIME
        }),
        Ok(Reply::Done)
    );
    {
        let s = r.sys.lock().unwrap();
        assert_eq!(s.dns_flushes, 1);
        assert_eq!(s.time_syncs, 1);
        assert_eq!(s.clock_sets, vec![op_proto::MIN_SYSTEM_TIME]);
    }
    assert!(r.journal.mem().events().is_empty());
    assert!(r.records().is_empty());

    for t in [
        op_proto::MIN_SYSTEM_TIME - 1,
        op_proto::MAX_SYSTEM_TIME + 1,
        i64::MIN,
    ] {
        let e = r.refused(Request::SetSystemTime { unix_seconds: t });
        assert!(
            matches!(e, HelperError::InvalidParameter { .. }),
            "{t}: {e}"
        );
    }
}

#[test]
fn auto_time_set_and_undo() {
    let mut r = Rig::with(clock_machine(), SharedJournal::default());
    let e = r.refused(Request::SetAutoTime {
        enabled: false,
        expected_current: false,
    });
    assert!(matches!(e, HelperError::Conflict { .. }), "{e}");
    let id = applied_id(r.send(Request::SetAutoTime {
        enabled: false,
        expected_current: true,
    }));
    assert!(!r.sys.lock().unwrap().auto_time);
    r.send(undo(id)).unwrap();
    assert!(r.sys.lock().unwrap().auto_time);

    let id = applied_id(r.send(Request::SetAutoTimeZone {
        enabled: true,
        expected_current: false,
    }));
    assert!(r.sys.lock().unwrap().auto_time_zone);
    r.send(undo(id)).unwrap();
    assert!(!r.sys.lock().unwrap().auto_time_zone);
}

#[test]
fn time_zone_set_undo_and_checks() {
    let mut r = Rig::with(clock_machine(), SharedJournal::default());
    let before = zone("W. Europe Standard Time", true);
    let id = applied_id(r.send(Request::SetTimeZone {
        setting: zone("GMT Standard Time", false),
        expected_current: before.clone(),
    }));
    assert_eq!(
        r.sys.lock().unwrap().time_zone,
        Some(zone("GMT Standard Time", false))
    );
    r.send(undo(id)).unwrap();
    assert_eq!(r.sys.lock().unwrap().time_zone, Some(before.clone()));

    // A zone the system does not have is refused before anything is written.
    let e = r.refused(Request::SetTimeZone {
        setting: zone("Atlantis Standard Time", true),
        expected_current: before.clone(),
    });
    assert!(matches!(e, HelperError::NotFound { .. }), "{e}");
    // So is a name that cannot be a zone key.
    for bad in ["", " Leading", "a\\b", "x\0y", &"z".repeat(128)] {
        let e = r.refused(Request::SetTimeZone {
            setting: zone(bad, true),
            expected_current: before.clone(),
        });
        assert!(
            matches!(e, HelperError::InvalidParameter { .. }),
            "{bad:?}: {e}"
        );
    }
    // A stale expectation reports the live zone.
    let e = r.refused(Request::SetTimeZone {
        setting: zone("GMT Standard Time", true),
        expected_current: zone("GMT Standard Time", true),
    });
    assert_eq!(
        e,
        HelperError::Conflict {
            actual: Snapshot::TimeZone(before)
        }
    );
}

/// Finding 8: only the root element's own `<name>` names the profile; an
/// SSID `<name>` deeper in does not.
#[test]
fn only_the_root_name_names_a_profile() {
    let ok = "<?xml version=\"1.0\"?>\n<WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\n\t<name>Cafe &amp; Co</name>\n<SSIDConfig><SSID><name>Cafe &amp; Co</name></SSID></SSIDConfig></WLANProfile>";
    assert!(super::names_profile(ok.as_bytes(), "Cafe & Co"));
    let ssid_only = "<WLANProfile><name>Other</name><SSIDConfig><SSID>\
                     <name>Cafe</name></SSID></SSIDConfig></WLANProfile>";
    assert!(!super::names_profile(ssid_only.as_bytes(), "Cafe"));
    let not_first = "<WLANProfile><SSIDConfig><SSID><name>Cafe</name></SSID>\
                     </SSIDConfig><name>Cafe</name></WLANProfile>";
    assert!(!super::names_profile(not_first.as_bytes(), "Cafe"));
    assert!(!super::names_profile(b"<name>Cafe</name>", "Cafe"));
    assert!(!super::names_profile(b"", "Cafe"));
}

/// N5: when the UI has exited, a service wait ends at once instead of
/// running to its bound, and the outcome is recorded as unknown.
#[test]
fn service_wait_ends_when_the_ui_exits() {
    let mut r = Rig::new();
    r.h.service_wait = Duration::from_secs(30);
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("VendorSvc".into(), FakeServiceBehaviour::Stuck);
    crate::wait::set_ui_gone_on_this_thread(true);
    let start = std::time::Instant::now();
    let e = r
        .send(control(
            "VendorSvc",
            ServiceAction::Start,
            ServiceState::Stopped,
        ))
        .unwrap_err();
    crate::wait::set_ui_gone_on_this_thread(false);
    assert!(matches!(e, HelperError::TimedOut { .. }), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
}

/// Protocol version 5: a timed-out service start names its unknown record;
/// undo and redo by that id settle it from what is live.
#[test]
fn timed_out_reply_names_the_record_that_undo_settles() {
    let mut r = Rig::new();
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("VendorSvc".into(), FakeServiceBehaviour::Stuck);
    let e = r
        .send(control(
            "VendorSvc",
            ServiceAction::Start,
            ServiceState::Stopped,
        ))
        .unwrap_err();
    let Some(op_proto::WriteRecord::Unknown { journal_id: id }) = e.record() else {
        panic!("expected an unknown record, got {e:?}");
    };
    assert_eq!(id, r.records()[0].id);
    let redo = |id| Request::RedoMachineChange { journal_id: id };
    // StartPending is neither before nor after.
    assert!(matches!(r.refused(undo(id)), HelperError::Conflict { .. }));
    assert!(matches!(r.refused(redo(id)), HelperError::Conflict { .. }));
    // The service gets there.
    {
        let mut s = r.sys.lock().unwrap();
        s.service_behaviour.remove("VendorSvc");
        s.services.get_mut("VendorSvc").unwrap().state = ServiceState::Running;
    }
    assert_eq!(
        r.send(redo(id)),
        Err(HelperError::policy(op_proto::refusal::NOT_UNDONE))
    );
    assert!(matches!(
        r.send(undo(id)),
        Ok(Reply::Undone { undoes, .. }) if undoes == id
    ));
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Committed)
    );
    assert_eq!(
        r.sys.lock().unwrap().services["VendorSvc"].state,
        ServiceState::Stopped
    );
}

/// Review P1: a stop Windows accepted that has not shown when the wait ends
/// (the service still reads Running) may still land. The record and reply
/// say unknown, never "nothing changed"; undo is "not yet" until it shows.
#[test]
fn accepted_stop_that_has_not_shown_is_unknown_not_aborted() {
    let mut r = Rig::new();
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("Spooler2".into(), FakeServiceBehaviour::Unmoved);
    let e = r
        .send(control(
            "Spooler2",
            ServiceAction::Stop,
            ServiceState::Running,
        ))
        .unwrap_err();
    let id = r.records()[0].id;
    assert_eq!(
        e,
        HelperError::TimedOut {
            last_seen: Snapshot::ServiceState(ServiceState::Running),
            record: op_proto::WriteRecord::Unknown { journal_id: id }
        }
    );
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
    assert_eq!(
        r.refused(undo(id)),
        HelperError::policy(op_proto::refusal::NOT_YET)
    );
    // The stop lands later.
    {
        let mut s = r.sys.lock().unwrap();
        s.service_behaviour.remove("Spooler2");
        s.services.get_mut("Spooler2").unwrap().state = ServiceState::Stopped;
    }
    assert!(matches!(
        r.send(undo(id)),
        Ok(Reply::Undone { undoes, .. }) if undoes == id
    ));
    assert_eq!(
        r.sys.lock().unwrap().services["Spooler2"].state,
        ServiceState::Running
    );
}

/// The same for a start that has not shown.
#[test]
fn accepted_start_that_has_not_shown_is_unknown_not_aborted() {
    let mut r = Rig::new();
    r.sys
        .lock()
        .unwrap()
        .service_behaviour
        .insert("VendorSvc".into(), FakeServiceBehaviour::Unmoved);
    let e = r
        .send(control(
            "VendorSvc",
            ServiceAction::Start,
            ServiceState::Stopped,
        ))
        .unwrap_err();
    assert_eq!(
        e.record(),
        Some(op_proto::WriteRecord::Unknown {
            journal_id: r.records()[0].id
        })
    );
    assert_eq!(
        r.records()[0].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
}

/// Review gap: a backend refusal raised after the record was opened. With
/// the target unchanged the record is closed as aborted and the refusal
/// passes as it is; with an unknown outcome (here the UI left during the
/// request) the reply names the open record as "not confirmed".
#[test]
fn a_refusal_after_the_record_opened_never_leaves_it_unnamed() {
    let mut r = Rig::new();
    r.sys.lock().unwrap().refuse_next_write = Some("checked again: refused");
    let e = r
        .send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]))
        .unwrap_err();
    assert_eq!(e, HelperError::policy("checked again: refused"));
    assert!(matches!(r.records()[0].state, RecordState::Aborted { .. }));

    r.sys.lock().unwrap().refuse_next_write = Some("checked again: refused");
    crate::wait::set_ui_gone_on_this_thread(true);
    let e = r.send(set_dns(vec![v4(1, 1, 1, 1)], vec![v4(192, 168, 1, 1)]));
    crate::wait::set_ui_gone_on_this_thread(false);
    let id = r.records()[1].id;
    assert_eq!(
        e,
        Err(HelperError::Os {
            code: crate::handler::ERROR_INVALID_STATE,
            record: op_proto::WriteRecord::Unknown { journal_id: id }
        })
    );
    assert_eq!(
        r.records()[1].state,
        RecordState::Reconciled(Reconciled::Unknown)
    );
}
