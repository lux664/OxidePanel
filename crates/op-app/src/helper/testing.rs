//! An in-process helper for tests: the real handshake, frames and request
//! handler, over an in-memory pipe, against fake backends. Nothing is
//! elevated and no process is started.
//!
//! Each launch runs a fresh [`Handler`] on its own thread, like a new helper
//! process, over state that survives relaunches (the backends' shared fake
//! and the machine journal), and reconciles the journal first, as the real
//! helper does at start.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use op_helper::backend::{Backends, Clock, fake};
use op_helper::handler::{Handler, SessionInfo};
use op_helper::journal::{
    JournalError, MachineJournal, MemJournal, NewRecord, Record, RecordState,
};
use op_proto::message::RequestIds;
use op_proto::session::{ChannelTransport, HandshakeError, client_hello, duplex, exchange};
use op_proto::{HelperError, Nonce, PROTOCOL_VERSION, Reply, Request};

use super::{HelperLauncher, HelperLink, HelperSession, LaunchError, LaunchFailed, LinkLost};

/// A machine journal shared by every launch. `crash_on_finish` makes the
/// next `finish` panic: the helper thread dies after applying a change but
/// before recording that it did (a crash mid-request).
#[derive(Clone, Default)]
pub struct SharedJournal {
    mem: Arc<Mutex<MemJournal>>,
    crash: Arc<Mutex<bool>>,
}

impl SharedJournal {
    pub fn mem(&self) -> MutexGuard<'_, MemJournal> {
        self.mem.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn crash_on_next_finish(&self) {
        *self.crash.lock().unwrap() = true;
    }

    pub fn records(&self) -> Vec<Record> {
        self.mem().records()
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
        let crash = std::mem::take(&mut *self.crash.lock().unwrap());
        if crash {
            panic!("simulated helper crash before recording change {id}");
        }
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
}

struct FixedClock;

impl Clock for FixedClock {
    fn now_unix_ms(&self) -> u64 {
        1_765_000_000_000
    }
}

/// What the next launches do.
#[derive(Clone, Debug)]
pub struct Options {
    /// The user declines the prompt.
    pub decline: bool,
    /// Launching is not permitted (as in a debug build without opt-in).
    pub not_allowed: bool,
    /// The protocol version the helper speaks.
    pub version: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            decline: false,
            not_allowed: false,
            version: PROTOCOL_VERSION,
        }
    }
}

type BackendFactory = dyn Fn() -> Backends + Send + Sync;

/// The in-process launcher.
#[derive(Clone)]
pub struct InProcess {
    pub journal: SharedJournal,
    pub options: Arc<Mutex<Options>>,
    launches: Arc<AtomicU32>,
    backends: Arc<BackendFactory>,
}

impl InProcess {
    /// Over the helper's own fakes.
    pub fn new(sys: fake::SharedFake) -> InProcess {
        InProcess::with_backends(move || fake::backends(&sys, fake::FakeBinaries::default()))
    }

    /// Over backends from `make`, called once per launch.
    pub fn with_backends(make: impl Fn() -> Backends + Send + Sync + 'static) -> InProcess {
        InProcess {
            journal: SharedJournal::default(),
            options: Arc::default(),
            launches: Arc::default(),
            backends: Arc::new(make),
        }
    }

    /// A session over this launcher.
    pub fn session(&self) -> Arc<HelperSession> {
        Arc::new(HelperSession::new(Box::new(self.clone())))
    }

    /// How many times a helper was launched (each would be one UAC prompt).
    pub fn launches(&self) -> u32 {
        self.launches.load(Ordering::SeqCst)
    }

    pub fn set(&self, f: impl FnOnce(&mut Options)) {
        f(&mut self.options.lock().unwrap());
    }
}

impl HelperLauncher for InProcess {
    fn available(&self) -> bool {
        !self.options.lock().unwrap().not_allowed
    }

    fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed> {
        let o = self.options.lock().unwrap().clone();
        if o.not_allowed {
            return Err(LaunchError::NotAllowed("a test said so.".into()).into());
        }
        self.launches.fetch_add(1, Ordering::SeqCst);
        if o.decline {
            return Err(LaunchError::Declined.into());
        }
        let nonce = Nonce([0x5a; 32]);
        let (mut client, mut server) = duplex();
        let mut handler = Handler::new(
            (self.backends)(),
            Box::new(self.journal.clone()),
            Box::new(FixedClock),
        );
        handler.set_session(SessionInfo {
            acting_for: "S-1-5-21-0-0-0-1001".into(),
            logon_luid: 1,
            ui_pid: std::process::id(),
        });
        handler.reconcile();
        let server_nonce = nonce;
        std::thread::spawn(move || {
            op_helper::server::serve_stream(&mut server, &server_nonce, o.version, &mut handler);
        });
        match client_hello(&mut client, &nonce, PROTOCOL_VERSION, None) {
            Ok(_) => Ok(Box::new(MemLink {
                t: client,
                ids: RequestIds::default(),
            })),
            Err(HandshakeError::VersionMismatch { helper_version }) => {
                Err(LaunchError::VersionMismatch { helper_version }.into())
            }
            Err(HandshakeError::Failed(m)) => Err(LaunchError::Failed(m).into()),
        }
    }
}

struct MemLink {
    t: ChannelTransport,
    ids: RequestIds,
}

impl HelperLink for MemLink {
    fn request(&mut self, request: Request) -> Result<Result<Reply, HelperError>, LinkLost> {
        exchange(&mut self.t, &mut self.ids, request, Duration::from_secs(10)).map_err(|e| {
            LinkLost {
                why: e.to_string(),
                sent: true,
            }
        })
    }
}

// ---------------------------------------------------------------- shared fakes

/// Helper backends over the page-side op-win fakes, so a page reads what the
/// helper wrote. Only what the end-to-end tests drive is wired; the rest
/// answers `NotImplemented`.
pub mod over_win {
    use op_helper::backend::{BResult, BackendError, NetBackend, PowerBackend, PowerRange};
    use op_proto::{
        AdapterGuid, DnsConfig, DnsServer, DohPreset, Guid, IpFamily, Ipv4Config, NetworkCategory,
        NetworkId, PowerSettingId, PowerSource, WlanProfileName,
    };
    use op_win::network::{self as net, FakeNetwork, HelperRequest, NetworkMachineWrite};
    use op_win::power::{FakePower, PowerMachineWrite, PowerRead};
    use std::sync::Arc;

    const NI: BackendError = BackendError::NotImplemented;

    /// Hibernation and Fast Startup over [`FakePower`]. The fake must have
    /// its helper flag on (it gates the fake's own machine writes).
    pub struct WinPower(pub FakePower);

    impl PowerBackend for WinPower {
        fn hibernation(&self) -> BResult<bool> {
            self.0
                .capabilities()
                .map(|c| c.hibernate)
                .map_err(|_| BackendError::Os(1))
        }
        fn set_hibernation(&mut self, enabled: bool) -> BResult<()> {
            let now = self.hibernation()?;
            self.0
                .set_hibernate(enabled, now)
                .map_err(|_| BackendError::Os(5))
        }
        fn fast_startup(&self) -> BResult<bool> {
            self.0
                .fast_startup()
                .ok()
                .flatten()
                .ok_or(BackendError::Os(2))
        }
        fn set_fast_startup(&mut self, enabled: bool) -> BResult<()> {
            let now = self.fast_startup()?;
            PowerMachineWrite::set_fast_startup(&self.0, enabled, now)
                .map_err(|_| BackendError::Os(5))
        }
        fn power_value(&self, _: Guid, _: PowerSettingId, _: PowerSource) -> BResult<Option<u32>> {
            Err(NI)
        }
        fn power_range(&self, _: PowerSettingId) -> BResult<PowerRange> {
            Err(NI)
        }
        fn set_power_value(
            &mut self,
            _: Guid,
            _: PowerSettingId,
            _: PowerSource,
            _: u32,
        ) -> BResult<()> {
            Err(NI)
        }
    }

    /// DNS over [`FakeNetwork`]. The fake must have its helper flag on.
    pub struct WinNet(pub Arc<FakeNetwork>);

    fn win_guid(g: Guid) -> net::Guid {
        net::Guid::parse(&g.to_string()).expect("a GUID prints as one")
    }

    fn win_family(f: IpFamily) -> net::IpFamily {
        match f {
            IpFamily::V4 => net::IpFamily::V4,
            IpFamily::V6 => net::IpFamily::V6,
        }
    }

    fn to_proto(s: &net::DnsServer) -> DnsServer {
        let doh = match &s.doh {
            None => DohPreset::Off,
            Some(net::DohSetting {
                template: net::DohTemplate::Auto,
                fallback_udp,
            }) => DohPreset::WellKnown {
                fallback_to_plain: *fallback_udp,
            },
            Some(_) => DohPreset::Other,
        };
        DnsServer { addr: s.addr, doh }
    }

    fn to_win(s: &DnsServer) -> net::DnsServer {
        let doh = match s.doh {
            DohPreset::Off => None,
            DohPreset::WellKnown { fallback_to_plain } => Some(net::DohSetting {
                template: net::DohTemplate::Auto,
                fallback_udp: fallback_to_plain,
            }),
            DohPreset::Other => Some(net::DohSetting {
                template: net::DohTemplate::Custom(String::new()),
                fallback_udp: false,
            }),
        };
        net::DnsServer { addr: s.addr, doh }
    }

    impl NetBackend for WinNet {
        fn dns(&self, adapter: AdapterGuid, family: IpFamily) -> BResult<Option<DnsConfig>> {
            let id = win_guid(adapter.0);
            if self.0.adapter_now(&id).is_none() {
                return Ok(None);
            }
            let now = self.0.dns_now(&id);
            Ok(Some(DnsConfig {
                servers: now
                    .family(win_family(family))
                    .iter()
                    .map(to_proto)
                    .collect(),
            }))
        }
        fn set_dns(
            &mut self,
            adapter: AdapterGuid,
            family: IpFamily,
            cfg: &DnsConfig,
        ) -> BResult<()> {
            let id = win_guid(adapter.0);
            let f = win_family(family);
            let current = self.0.dns_now(&id).family(f).to_vec();
            self.0
                .send(HelperRequest::SetDnsServers {
                    adapter: id,
                    family: f,
                    servers: cfg.servers.iter().map(to_win).collect(),
                    expected_current: current,
                })
                .map_err(|_| BackendError::Os(5))
        }
        fn ipv4(&self, _: AdapterGuid) -> BResult<Option<Ipv4Config>> {
            Err(NI)
        }
        fn set_ipv4(&mut self, _: AdapterGuid, _: &Ipv4Config) -> BResult<()> {
            Err(NI)
        }
        fn adapter_enabled(&self, _: AdapterGuid) -> BResult<Option<bool>> {
            Err(NI)
        }
        fn set_adapter_enabled(&mut self, _: AdapterGuid, _: bool) -> BResult<()> {
            Err(NI)
        }
        fn network_category(&self, _: NetworkId) -> BResult<Option<NetworkCategory>> {
            Err(NI)
        }
        fn set_network_category(&mut self, _: NetworkId, _: NetworkCategory) -> BResult<()> {
            Err(NI)
        }
        fn wlan_profile(&self, _: Guid, _: &WlanProfileName) -> BResult<Option<Vec<u8>>> {
            Err(NI)
        }
        fn delete_wlan_profile(&mut self, _: Guid, _: &WlanProfileName) -> BResult<()> {
            Err(NI)
        }
        fn restore_wlan_profile(&mut self, _: Guid, _: &[u8]) -> BResult<()> {
            Err(NI)
        }
        fn flush_dns_cache(&mut self) -> BResult<()> {
            self.0
                .send(HelperRequest::FlushDnsCache)
                .map_err(|_| BackendError::Os(5))
        }
    }
}

// ---------------------------------------------------------------- scripted

/// The answer a [`Scripted`] helper gives to one request. It may also change
/// the page's fakes first, as if the change had landed.
pub type Answer = dyn Fn(&Request) -> Result<Reply, HelperError> + Send + Sync;

/// A helper that answers from a script instead of running the handler: for
/// the replies a real backend gives that the fake backends never produce
/// (unconfirmed, rollback failed, restart required, a slow service). Every
/// request is kept, in order. `Ping` always answers `Pong`.
#[derive(Clone)]
pub struct Scripted {
    answer: Arc<Mutex<Arc<Answer>>>,
    requests: Arc<Mutex<Vec<Request>>>,
    next_id: Arc<AtomicU32>,
    /// The next request is lost: the link dies with it, unanswered.
    lose: Arc<Mutex<Option<u32>>>,
    /// Helpers launched (each would be one UAC prompt).
    launches: Arc<AtomicU32>,
    /// How long a lost helper still runs: `None` for ever. Waiting uses it
    /// up (no real time passes), so a helper that exits after 3 s exits
    /// during the second 2 s wait.
    left: Arc<Mutex<LeftState>>,
    /// The next launch fails with this, leaving a helper process that runs
    /// for the given time (`Some(None)`: for ever), or none (`None`).
    fail_launch: Arc<Mutex<Option<FailedLaunch>>>,
    /// What `unavailable()` answers.
    unavailable: Arc<Mutex<Option<super::Unavailable>>>,
    /// While set, `unavailable()` waits on it (a slow disk).
    check_gate: Arc<Mutex<Option<std::sync::mpsc::Receiver<()>>>>,
    /// The running helper's process has exited: the next request finds it
    /// gone before anything is sent.
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl Scripted {
    pub fn new(
        answer: impl Fn(&Request) -> Result<Reply, HelperError> + Send + Sync + 'static,
    ) -> Self {
        Scripted {
            answer: Arc::new(Mutex::new(Arc::new(answer))),
            requests: Arc::default(),
            next_id: Arc::new(AtomicU32::new(1)),
            lose: Arc::default(),
            launches: Arc::default(),
            left: Arc::default(),
            fail_launch: Arc::default(),
            unavailable: Arc::default(),
            check_gate: Arc::default(),
            stopped: Arc::default(),
        }
    }

    /// Holds the next availability check until the returned sender is
    /// sent to (or dropped): it stands for a slow disk.
    pub fn hold_check(&self) -> std::sync::mpsc::Sender<()> {
        let (tx, rx) = std::sync::mpsc::channel();
        *self.check_gate.lock().unwrap() = Some(rx);
        tx
    }

    /// Why the helper cannot start here (`None`: it can).
    pub fn set_unavailable(&self, why: Option<super::Unavailable>) {
        *self.unavailable.lock().unwrap() = why;
    }

    /// Whether a helper this session lost is still running: for ever, or
    /// it has exited.
    pub fn old_helper_running(&self, running: bool) {
        self.old_helper_exits_after(if running { None } else { Some(Duration::ZERO) });
    }

    /// A helper this session lost exits after it has been waited for this
    /// long in all (`None`: never).
    pub fn old_helper_exits_after(&self, after: Option<Duration>) {
        self.left.lock().unwrap().remaining = after;
    }

    /// Every wait for a lost helper, in order: how long each was allowed.
    pub fn waits(&self) -> Vec<Duration> {
        self.left.lock().unwrap().waits.clone()
    }

    /// The next launch fails with `e` (after its prompt), before any
    /// helper process exists.
    pub fn fail_next_launch(&self, e: LaunchError) {
        *self.fail_launch.lock().unwrap() = Some((e, None));
    }

    /// The next launch fails with `e` after its helper process was created;
    /// that process exits after it has been waited for `runs` in all
    /// (`None`: never; zero: it has already exited).
    pub fn fail_next_launch_leaving(&self, e: LaunchError, runs: Option<Duration>) {
        *self.fail_launch.lock().unwrap() = Some((e, Some(runs)));
    }

    /// How many times a helper was launched (each would be one UAC prompt).
    pub fn launches(&self) -> u32 {
        self.launches.load(Ordering::SeqCst)
    }

    /// The running helper stops while idle (ended by hand): the next request
    /// finds its process gone and is never sent.
    pub fn stop_idle(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// The helper stops with the next request, before it answers (the
    /// request is kept; the script is not asked).
    pub fn lose_next(&self) {
        self.lose_after(0);
    }

    /// The helper answers `n` more requests, then stops with the next one,
    /// before it answers.
    pub fn lose_after(&self, n: u32) {
        *self.lose.lock().unwrap() = Some(n);
    }

    /// Replaces the script.
    pub fn answer(
        &self,
        f: impl Fn(&Request) -> Result<Reply, HelperError> + Send + Sync + 'static,
    ) {
        *self.answer.lock().unwrap() = Arc::new(f);
    }

    pub fn session(&self) -> Arc<HelperSession> {
        Arc::new(HelperSession::new(Box::new(self.clone())))
    }

    /// History's Undo and Redo go to this helper too, as in the app, where
    /// pages and History share one session.
    pub fn serve_history(&self, cx: &mut gpui::TestAppContext) {
        let session = self.session();
        cx.update(|cx| cx.global_mut::<crate::state::Services>().helper = session);
    }

    /// The requests sent so far, `Ping` left out.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// A successful journalled answer with a fresh id.
    pub fn applied(&self) -> Reply {
        Reply::Applied {
            journal_id: u64::from(self.next_id.fetch_add(1, Ordering::SeqCst)),
            before: op_proto::Snapshot::Enabled(false),
            after: op_proto::Snapshot::Enabled(true),
        }
    }
}

/// The helper record id the scripted error replies name.
pub const RECORD: u64 = 900;

/// The helper's answer to an undo (or redo) of `undoes` that ran.
pub fn undone(undoes: u64) -> Reply {
    Reply::Undone {
        journal_id: undoes + 1000,
        undoes,
        before: op_proto::Snapshot::Enabled(true),
        after: op_proto::Snapshot::Enabled(false),
    }
}

/// `HelperError::Os` after the write was made or accepted: the record
/// [`RECORD`] is unknown (how the helper answers 5023, 1279, 3010, and any
/// code once the setting moved).
pub fn os(code: u32) -> HelperError {
    HelperError::Os {
        code,
        record: op_proto::WriteRecord::Unknown { journal_id: RECORD },
    }
}

/// `HelperError::Os` after a write that failed with the setting as before:
/// the record [`RECORD`] is closed as aborted.
pub fn aborted(code: u32) -> HelperError {
    HelperError::Os {
        code,
        record: op_proto::WriteRecord::Aborted { journal_id: RECORD },
    }
}

/// `HelperError::Os` before any write began, or from an action the helper
/// never records: no record.
pub fn not_recorded(code: u32) -> HelperError {
    HelperError::os(code)
}

/// A UI journal entry as History sees it, for the "may have changed" tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub description: String,
    /// Offered for undo.
    pub undoable: bool,
    /// Helper journal ids kept with it.
    pub ids: Vec<u64>,
}

/// History's rows for the UI journal as it is now, newest first (day
/// headings left out).
pub fn history_rows(cx: &mut gpui::TestAppContext) -> Vec<crate::pages::history::EntryRow> {
    use crate::pages::history::{Row, build_rows, utc_time};
    cx.update(|cx| {
        let j = cx.global::<crate::state::Services>().journal.clone();
        let j = j.lock().unwrap();
        let entries = j
            .query(&op_journal::Query {
                limit: 500,
                ..op_journal::Query::default()
            })
            .unwrap()
            .entries;
        build_rows(0, &entries, op_core::Timestamp::now().0, utc_time)
            .into_iter()
            .filter_map(|r| match r {
                Row::Entry(e) => Some(e),
                Row::Day(_) => None,
            })
            .collect()
    })
}

/// Leaves `page`: its window closes and the page is dropped, as when the
/// owner opens another page (the shell builds a new view on every visit).
/// Fails if anything still holds the page. Work under way is not run yet.
pub fn leave<V: 'static>(page: gpui::Entity<V>, cx: &mut gpui::VisualTestContext) {
    let weak = page.downgrade();
    drop(page);
    cx.update(|w, _| w.remove_window());
    assert!(weak.upgrade().is_none(), "the page is still alive");
}

/// The newest toast, without a window.
pub fn newest_toast(cx: &mut gpui::TestAppContext) -> String {
    cx.update(|cx| {
        crate::state::shown_toasts(cx)
            .last()
            .cloned()
            .unwrap_or_default()
    })
}

/// Presses Undo on the newest UI journal entry, as History does, and lets
/// it finish.
pub fn undo_newest(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let j = cx.global::<crate::state::Services>().journal.clone();
        let id = j.lock().unwrap().list().unwrap()[0].id;
        crate::state::undo_change(id, cx);
    });
    cx.run_until_parked();
}

/// Presses Redo on the newest UI journal entry, as History does, and lets
/// it finish.
pub fn redo_newest(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let j = cx.global::<crate::state::Services>().journal.clone();
        let id = j.lock().unwrap().list().unwrap()[0].id;
        crate::state::redo_change(id, cx);
    });
    cx.run_until_parked();
}

/// Every UI journal entry, newest first.
pub fn recorded(cx: &mut gpui::TestAppContext) -> Vec<Recorded> {
    cx.update(|cx| {
        let j = cx.global::<crate::state::Services>().journal.clone();
        let j = j.lock().unwrap();
        j.list()
            .unwrap()
            .into_iter()
            .map(|r| {
                let e = j.entry(r.id).unwrap();
                Recorded {
                    description: e.description.clone(),
                    undoable: e.can_undo(),
                    ids: super::decode_ids(e.ext.as_deref()).unwrap_or_default(),
                }
            })
            .collect()
    })
}

impl HelperLauncher for Scripted {
    fn unavailable(&self) -> Option<super::Unavailable> {
        let gate = self.check_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        *self.unavailable.lock().unwrap()
    }

    fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if let Some((error, process)) = self.fail_launch.lock().unwrap().take() {
            let left = process.map(|runs| {
                self.old_helper_exits_after(runs);
                Box::new(ScriptLeft(self.left.clone())) as Box<dyn super::LeftHelper>
            });
            return Err(LaunchFailed { error, left });
        }
        Ok(Box::new(ScriptLink(self.clone())))
    }
}

struct ScriptLink(Scripted);

/// A scripted launch failure: the error, and the helper process it leaves
/// (`Some(runs)`, see [`Scripted::fail_next_launch_leaving`]) or none.
type FailedLaunch = (LaunchError, Option<Option<Duration>>);

/// A lost scripted helper's time left, and the waits for it.
#[derive(Default)]
pub struct LeftState {
    remaining: Option<Duration>,
    waits: Vec<Duration>,
}

/// A lost scripted helper: exits once it has been waited for as long as
/// the test said, counting each wait in full (no real sleeping).
struct ScriptLeft(Arc<Mutex<LeftState>>);

impl super::LeftHelper for ScriptLeft {
    fn has_exited(&self) -> bool {
        self.0.lock().unwrap().remaining == Some(Duration::ZERO)
    }

    fn wait_exit(&self, timeout: Duration) -> bool {
        let mut s = self.0.lock().unwrap();
        s.waits.push(timeout);
        match s.remaining {
            Some(r) if r <= timeout => {
                s.remaining = Some(Duration::ZERO);
                true
            }
            Some(r) => {
                s.remaining = Some(r - timeout);
                false
            }
            None => false,
        }
    }
}

impl HelperLink for ScriptLink {
    fn request(&mut self, request: Request) -> Result<Result<Reply, HelperError>, LinkLost> {
        if self.0.stopped.swap(false, Ordering::SeqCst) {
            return Err(LinkLost {
                why: "scripted: the helper had stopped".into(),
                sent: false,
            });
        }
        if request == Request::Ping {
            return Ok(Ok(Reply::Pong));
        }
        self.0.requests.lock().unwrap().push(request.clone());
        {
            let mut lose = self.0.lose.lock().unwrap();
            match *lose {
                Some(0) => {
                    *lose = None;
                    return Err(LinkLost {
                        why: "scripted: the helper stopped".into(),
                        sent: true,
                    });
                }
                Some(n) => *lose = Some(n - 1),
                None => {}
            }
        }
        let answer = self.0.answer.lock().unwrap().clone();
        Ok(answer(&request))
    }

    fn abandon(self: Box<Self>) -> Option<Box<dyn super::LeftHelper>> {
        Some(Box::new(ScriptLeft(self.0.left.clone())))
    }
}
