//! Machine environment variables (protocol 6 A.12), against the fake
//! registry, the fake key store and the in-memory or file journal. Every
//! value here is invented.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use op_proto::env::{
    ENV_NOT_EDITABLE, ENV_UNCHECKABLE, REG_EXPAND_SZ, REG_SZ, env_class, request_data,
};
use op_proto::{
    EnvExpect, EnvKind, EnvName, EnvSnap, EnvText, EnvValue, HelperError, Reply, Request, Snapshot,
};

use super::Handler;
use crate::backend::EnvKey;
use crate::backend::fake::{self, FakeBinaries, FakeClock, FakeSystem, SharedFake};
use crate::journal::{
    Change, FileJournal, JournalError, MachineJournal, MemJournal, NewRecord, Reconciled, Record,
    RecordState,
};

/// The invented secret. It must never appear outside the fake registry and
/// the payload.
const SECRET: &str = "inv3nted-s3cret-VALUE-7f3a";
const OTHER: &str = "another-inv3nted-value";

#[derive(Clone, Default)]
pub(super) struct Shared(pub(super) Arc<Mutex<MemJournal>>);

impl Shared {
    pub(super) fn mem(&self) -> std::sync::MutexGuard<'_, MemJournal> {
        self.0.lock().unwrap()
    }
}

impl MachineJournal for Shared {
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

struct Rig {
    sys: SharedFake,
    journal: Shared,
    h: Handler,
}

impl Rig {
    fn new() -> Self {
        let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
        let journal = Shared::default();
        let h = Handler::new(
            fake::backends(&sys, FakeBinaries::default()),
            Box::new(journal.clone()),
            Box::new(FakeClock(1)),
        );
        Rig { sys, journal, h }
    }

    fn send(&mut self, r: Request) -> Result<Reply, HelperError> {
        self.h.handle_checked(r).0
    }

    /// Puts a raw value straight into the fake registry.
    fn put(&self, name: &str, ty: u32, data: &[u8]) {
        self.sys
            .lock()
            .unwrap()
            .env
            .insert(name.to_ascii_uppercase(), (name.into(), ty, data.to_vec()));
    }

    fn get(&self, name: &str) -> Option<(String, u32, Vec<u8>)> {
        self.sys
            .lock()
            .unwrap()
            .env
            .get(&name.to_ascii_uppercase())
            .cloned()
    }

    fn writes(&self) -> u32 {
        self.sys.lock().unwrap().writes
    }

    /// What the UI would send as `expected_current` for `name` now.
    fn expect(&self, name: &str) -> EnvExpect {
        let raw = self.get(name);
        op_proto::win::env_expect(raw.as_ref().map(|(_, t, d)| (*t, d.as_slice())))
            .expect("a string value")
    }

    fn set(&mut self, name: &str, kind: EnvKind, text: &str) -> Result<Reply, HelperError> {
        let expected_current = self.expect(name);
        self.send(set_req(name, kind, text, expected_current))
    }

    fn delete(&mut self, name: &str) -> Result<Reply, HelperError> {
        let expected_current = self.expect(name);
        self.send(Request::DeleteMachineEnvVar {
            name: EnvName(name.into()),
            expected_current,
        })
    }

    fn records(&self) -> Vec<Record> {
        self.journal.mem().records()
    }
}

fn set_req(name: &str, kind: EnvKind, text: &str, expected_current: EnvExpect) -> Request {
    Request::SetMachineEnvVar {
        name: EnvName(name.into()),
        value: EnvValue {
            kind,
            text: EnvText(text.into()),
        },
        expected_current,
    }
}

fn applied(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("expected Applied, got {other:?}"),
    }
}

fn undone(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Ok(Reply::Undone { journal_id, .. }) => journal_id,
        other => panic!("expected Undone, got {other:?}"),
    }
}

fn policy(r: Result<Reply, HelperError>) -> String {
    match r {
        Err(HelperError::PolicyDenied { reason }) => reason,
        other => panic!("expected PolicyDenied, got {other:?}"),
    }
}

fn undo(id: u64) -> Request {
    Request::UndoMachineChange { journal_id: id }
}

fn redo(id: u64) -> Request {
    Request::RedoMachineChange { journal_id: id }
}

fn sz(text: &str) -> Vec<u8> {
    request_data(text)
}

// ------------------------------------------------------------ matrix (4)

/// Create, change and delete, each through apply, undo and redo; the
/// fake's bytes match exactly after every step.
#[test]
fn create_change_and_delete_round_trip_byte_for_byte() {
    let mut r = Rig::new();
    // Create.
    let id = applied(r.set("MY_TOOL_HOME", EnvKind::Plain, SECRET));
    let created = Some(("MY_TOOL_HOME".to_string(), REG_SZ, sz(SECRET)));
    assert_eq!(r.get("MY_TOOL_HOME"), created);
    undone(r.send(undo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), None);
    undone(r.send(redo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), created);

    // Change, kind included.
    let id = applied(r.set("my_tool_home", EnvKind::Expandable, OTHER));
    let changed = Some(("MY_TOOL_HOME".to_string(), REG_EXPAND_SZ, sz(OTHER)));
    assert_eq!(r.get("MY_TOOL_HOME"), changed);
    undone(r.send(undo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), created);
    undone(r.send(redo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), changed);

    // Delete.
    let id = applied(r.delete("MY_TOOL_HOME"));
    assert_eq!(r.get("MY_TOOL_HOME"), None);
    undone(r.send(undo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), changed);
    undone(r.send(redo(id)));
    assert_eq!(r.get("MY_TOOL_HOME"), None);
    // A second undo of the same change is refused.
    let _ = policy(r.send(redo(id)));
}

/// The reply and the record hold keyed snapshots, equal for equal bytes.
#[test]
fn replies_and_records_carry_keyed_snapshots_only() {
    let mut r = Rig::new();
    let reply = r.set("MY_VAR", EnvKind::Plain, SECRET).unwrap();
    let Reply::Applied { before, after, .. } = &reply else {
        panic!("{reply:?}")
    };
    assert_eq!(before, &Snapshot::MachineEnv(EnvSnap::Absent));
    let Snapshot::MachineEnv(EnvSnap::Present { kind, .. }) = after else {
        panic!("{after:?}")
    };
    assert_eq!(*kind, EnvKind::Plain);
    let rec = &r.records()[0];
    assert_eq!(&rec.entry.after, after);
    assert!(rec.has_payload);
    assert!(matches!(
        rec.entry.change,
        Change::MachineEnvVar { ref name, to } if name.0 == "MY_VAR" && Snapshot::MachineEnv(to) == *after
    ));
}

// ------------------------------------------------------------ canonical bytes (5)

/// Odd length, an embedded NUL, a lone surrogate: refused for Set and
/// Delete, with no write and no record.
#[test]
fn values_that_cannot_be_restored_exactly_are_refused_up_front() {
    for (i, data) in [
        vec![b'a', 0, b'b'],
        vec![b'a', 0, 0, 0, b'b', 0, 0, 0],
        vec![0x00, 0xD8, b'a', 0, 0, 0],
        vec![0, 0],
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = Rig::new();
        r.put("ODD", REG_SZ, &data);
        let expected_current = op_proto::win::env_expect(Some((REG_SZ, &data))).unwrap();
        let set = set_req("ODD", EnvKind::Plain, SECRET, expected_current.clone());
        assert_eq!(policy(r.send(set)), ENV_NOT_EDITABLE, "{i}");
        let del = Request::DeleteMachineEnvVar {
            name: EnvName("ODD".into()),
            expected_current,
        };
        assert_eq!(policy(r.send(del)), ENV_NOT_EDITABLE, "{i}");
        assert_eq!(r.writes(), 0);
        assert!(r.records().is_empty());
        assert_eq!(r.get("ODD").unwrap().2, data);
    }
}

/// A value stored without its terminator can be changed, and undo puts it
/// back without one, byte for byte. Its plain digest differs from the
/// terminated form's, so a UI that read one never matches the other.
#[test]
fn an_unterminated_value_is_restored_without_a_terminator() {
    let mut r = Rig::new();
    let bare: Vec<u8> = "C:\\Tools"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    r.put("TOOLS", REG_SZ, &bare);
    let terminated = op_proto::win::env_expect(Some((REG_SZ, &sz("C:\\Tools")))).unwrap();
    assert_ne!(r.expect("TOOLS"), terminated);
    // The terminated form's digest is a conflict.
    let stale = set_req("TOOLS", EnvKind::Plain, SECRET, terminated);
    assert!(matches!(r.send(stale), Err(HelperError::Conflict { .. })));
    let id = applied(r.set("TOOLS", EnvKind::Plain, SECRET));
    assert_eq!(r.get("TOOLS").unwrap().2, sz(SECRET));
    undone(r.send(undo(id)));
    assert_eq!(r.get("TOOLS"), Some(("TOOLS".into(), REG_SZ, bare)));
}

// ------------------------------------------------------------ case and type (6)

#[test]
fn the_stored_spelling_and_kind_are_kept_and_restored() {
    let mut r = Rig::new();
    let literal = sz("%SystemRoot%\\bin;%USERPROFILE%");
    r.put("ToolPath", REG_EXPAND_SZ, &literal);
    // `toolpath` writes `ToolPath`.
    let id = applied(r.set("toolpath", EnvKind::Plain, SECRET));
    assert_eq!(
        r.get("TOOLPATH"),
        Some(("ToolPath".into(), REG_SZ, sz(SECRET)))
    );
    assert!(matches!(
        &r.records()[0].entry.change,
        Change::MachineEnvVar { name, .. } if name.0 == "ToolPath"
    ));
    // Undo restores REG_EXPAND_SZ and the literal %VAR% bytes.
    undone(r.send(undo(id)));
    assert_eq!(
        r.get("TOOLPATH"),
        Some(("ToolPath".into(), REG_EXPAND_SZ, literal))
    );
}

#[test]
fn values_of_other_registry_types_are_refused() {
    for ty in [4u32, 7, 3, 11] {
        let mut r = Rig::new();
        r.put("NUMBER", ty, &[1, 0, 0, 0, 0, 0]);
        let set = set_req("NUMBER", EnvKind::Plain, SECRET, EnvExpect::Absent);
        assert_eq!(policy(r.send(set)), ENV_NOT_EDITABLE, "{ty}");
        let del = Request::DeleteMachineEnvVar {
            name: EnvName("NUMBER".into()),
            expected_current: EnvExpect::Absent,
        };
        assert_eq!(policy(r.send(del)), ENV_NOT_EDITABLE, "{ty}");
        assert_eq!(r.writes(), 0);
    }
}

// ------------------------------------------------------------ conflict (7)

#[test]
fn a_stale_expectation_and_an_outside_change_are_conflicts() {
    let mut r = Rig::new();
    r.put("MY_VAR", REG_SZ, &sz(OTHER));
    let stale = set_req("MY_VAR", EnvKind::Plain, SECRET, EnvExpect::Absent);
    let Err(HelperError::Conflict { actual }) = r.send(stale) else {
        panic!("expected a conflict")
    };
    assert!(matches!(
        actual,
        Snapshot::MachineEnv(EnvSnap::Present { .. })
    ));
    assert_eq!(r.writes(), 0);
    // Deleting something already gone is NotFound.
    let gone = Request::DeleteMachineEnvVar {
        name: EnvName("NOPE".into()),
        expected_current: EnvExpect::Absent,
    };
    assert!(matches!(r.send(gone), Err(HelperError::NotFound { .. })));

    let id = applied(r.set("MY_VAR", EnvKind::Plain, SECRET));
    r.put("MY_VAR", REG_SZ, &sz("changed by someone else"));
    assert!(matches!(
        r.send(undo(id)),
        Err(HelperError::Conflict { .. })
    ));
    assert_eq!(r.get("MY_VAR").unwrap().2, sz("changed by someone else"));
}

// ------------------------------------------------------------ policy and undo (8)

/// Every name of every listed row, in other letter cases too: Set and
/// Delete answer by the A.6 table, and a refusal writes nothing.
#[test]
fn every_policy_row_forward() {
    use op_proto::env::EnvClass;
    let code = [
        "JAVA_TOOL_OPTIONS",
        "_java_options",
        "JDK_JAVA_OPTIONS",
        "node_options",
        "NODE_PATH",
        "PythonStartup",
        "PYTHONPATH",
        "PYTHONHOME",
        "PERL5OPT",
        "perl5lib",
        "RUBYOPT",
        "DOTNET_STARTUP_HOOKS",
        "DOTNET_ADDITIONAL_DEPS",
        "DOTNET_SHARED_STORE",
        "__COMPAT_LAYER",
        "OPENSSL_CONF",
        "OPENSSL_ENGINES",
        "QT_PLUGIN_PATH",
        "COR_PROFILER",
        "cor_enable_profiling",
        "CORECLR_PROFILER_PATH",
        "OXIDEPANEL_ALLOW_ELEVATED_HELPER",
        "oxidepanel_enable_unverified",
    ];
    let windows = [
        "ComSpec",
        "WINDIR",
        "psmodulepath",
        "SystemRoot",
        "SYSTEMDRIVE",
        "ProgramFiles",
        "programfiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "CommonProgramW6432",
        "ProgramData",
        "AllUsersProfile",
        "PUBLIC",
        "USERPROFILE",
        "AppData",
        "LOCALAPPDATA",
        "HOMEDRIVE",
        "HOMEPATH",
        "HOMESHARE",
        "USERNAME",
        "USERDOMAIN",
        "USERDOMAIN_ROAMINGPROFILE",
        "COMPUTERNAME",
        "LOGONSERVER",
        "OS",
        "DriverData",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "Processor_Level",
        "PROCESSOR_IDENTIFIER",
    ];
    let essential = ["Path", "PATHEXT", "temp", "TMP"];
    let other = ["MY_TOOL_HOME", "GOPATH", "COR", "PROCESSOR", "PATH2"];
    for (names, class) in [
        (&code[..], EnvClass::CodeLoading),
        (&windows[..], EnvClass::Windows),
        (&essential[..], EnvClass::Essential),
        (&other[..], EnvClass::Other),
    ] {
        for n in names {
            assert_eq!(env_class(n), class, "{n}");
            let mut r = Rig::new();
            // Set over an absent value.
            let set = r.set(n, EnvKind::Plain, SECRET);
            let set_refused = matches!(class, EnvClass::CodeLoading | EnvClass::Windows);
            assert_eq!(set.is_err(), set_refused, "set {n}: {set:?}");
            if let Err(e) = &set {
                assert!(matches!(e, HelperError::PolicyDenied { reason } if reason.contains(n)));
            }
            // Delete over a present value.
            let mut r = Rig::new();
            r.put(n, REG_SZ, &sz(OTHER));
            let del = r.delete(n);
            let del_refused = matches!(class, EnvClass::Windows | EnvClass::Essential);
            assert_eq!(del.is_err(), del_refused, "delete {n}: {del:?}");
            if del_refused {
                assert_eq!(r.writes(), 0);
                assert_eq!(r.get(n).unwrap().2, sz(OTHER));
            }
        }
    }
}

/// Inverses restore bytes the registry held before, exempt from the
/// forward policy: a deleted code-loading variable comes back, a created
/// `TEMP` goes again, and both redo.
#[test]
fn inverses_are_exempt_from_the_forward_policy() {
    let mut r = Rig::new();
    r.put("JAVA_TOOL_OPTIONS", REG_SZ, &sz(SECRET));
    let id = applied(r.delete("JAVA_TOOL_OPTIONS"));
    undone(r.send(undo(id)));
    assert_eq!(
        r.get("JAVA_TOOL_OPTIONS"),
        Some(("JAVA_TOOL_OPTIONS".into(), REG_SZ, sz(SECRET)))
    );
    undone(r.send(redo(id)));
    assert_eq!(r.get("JAVA_TOOL_OPTIONS"), None);

    let id = applied(r.set("TEMP", EnvKind::Expandable, "D:\\scratch"));
    undone(r.send(undo(id)));
    assert_eq!(r.get("TEMP"), None);
    undone(r.send(redo(id)));
    assert_eq!(
        r.get("TEMP"),
        Some(("TEMP".into(), REG_EXPAND_SZ, sz("D:\\scratch")))
    );
}

/// A payload whose bytes do not give the record's `before` digest (or
/// that does not decode, or names another variable) is a damaged journal:
/// the undo is refused and nothing is written.
#[test]
fn a_payload_that_does_not_match_its_record_is_refused() {
    let mut r = Rig::new();
    r.put("MY_VAR", REG_SZ, &sz(OTHER));
    let id = applied(r.set("MY_VAR", EnvKind::Plain, SECRET));
    let good = r.journal.mem().payload(id).unwrap().unwrap();
    let forged = super::env::EnvPayload {
        stored_name: "MY_VAR".into(),
        before: Some((REG_SZ, sz("planted"))),
        after: Some((REG_SZ, sz(SECRET))),
    };
    let renamed = super::env::EnvPayload {
        stored_name: "OTHER_VAR".into(),
        before: Some((REG_SZ, sz(OTHER))),
        after: Some((REG_SZ, sz(SECRET))),
    };
    let to_dword = super::env::EnvPayload {
        stored_name: "MY_VAR".into(),
        before: Some((4, vec![1, 0, 0, 0])),
        after: Some((REG_SZ, sz(SECRET))),
    };
    for bad in [
        postcard::to_stdvec(&forged).unwrap(),
        postcard::to_stdvec(&renamed).unwrap(),
        postcard::to_stdvec(&to_dword).unwrap(),
        vec![1, 2, 3],
    ] {
        r.journal.mem().replace_payload(id, bad);
        let w = r.writes();
        assert!(
            matches!(
                r.send(undo(id)),
                Err(HelperError::JournalUnavailable { .. })
            ),
            "a damaged payload is refused"
        );
        assert_eq!(r.writes(), w);
        assert_eq!(r.get("MY_VAR").unwrap().2, sz(SECRET));
    }
    r.journal.mem().replace_payload(id, good);
    undone(r.send(undo(id)));
    assert_eq!(r.get("MY_VAR").unwrap().2, sz(OTHER));
}

// ------------------------------------------------------------ key (9)

#[test]
fn the_key_is_created_once_by_a_forward_request_and_never_by_undo() {
    let mut r = Rig::new();
    // A refused forward request may leave a key behind (A.6 step 0).
    let _ = policy(r.set("ComSpec", EnvKind::Plain, SECRET));
    assert_eq!(r.sys.lock().unwrap().env_keys_created, 1);
    let id = applied(r.set("MY_VAR", EnvKind::Plain, SECRET));
    let id2 = applied(r.set("MY_VAR", EnvKind::Plain, OTHER));
    assert_eq!(r.sys.lock().unwrap().env_keys_created, 1);
    // Both records carry the same key id.
    let ids: Vec<_> = r
        .records()
        .iter()
        .map(|rec| match rec.entry.after {
            Snapshot::MachineEnv(EnvSnap::Present { key_id, .. }) => key_id,
            ref s => panic!("{s:?}"),
        })
        .collect();
    assert_eq!(ids[0], ids[1]);
    let _ = (id, id2);

    // With the key gone, undo, redo and reconciliation never create one.
    r.sys.lock().unwrap().env_key = None;
    assert_eq!(policy(r.send(undo(id2))), ENV_UNCHECKABLE);
    assert_eq!(policy(r.send(redo(id2))), ENV_UNCHECKABLE);
    r.h.reconcile();
    assert_eq!(r.sys.lock().unwrap().env_keys_created, 1);
    assert!(r.sys.lock().unwrap().env_key.is_none());
}

/// A missing key, a key with another id, or a key failing its check:
/// undo and redo answer "can no longer be checked", never a conflict.
#[test]
fn a_lost_or_replaced_key_refuses_undo_and_redo_clearly() {
    for key in [None, Some(EnvKey::Bad), Some(EnvKey::Key([0x77; 32]))] {
        let mut r = Rig::new();
        let id = applied(r.set("MY_VAR", EnvKind::Plain, SECRET));
        let id2 = applied(r.set("MY_VAR", EnvKind::Plain, OTHER));
        undone(r.send(undo(id2)));
        let w = r.writes();
        r.sys.lock().unwrap().env_key = key.clone();
        assert_eq!(policy(r.send(undo(id))), ENV_UNCHECKABLE, "{key:?}");
        assert_eq!(policy(r.send(redo(id2))), ENV_UNCHECKABLE, "{key:?}");
        assert_eq!(r.writes(), w);
    }
}

/// A key file that exists but fails its check is never replaced: the
/// forward request answers journal unavailable.
#[test]
fn a_bad_key_file_is_never_replaced() {
    let mut r = Rig::new();
    r.sys.lock().unwrap().env_key = Some(EnvKey::Bad);
    assert!(matches!(
        r.set("MY_VAR", EnvKind::Plain, SECRET),
        Err(HelperError::JournalUnavailable { .. })
    ));
    let s = r.sys.lock().unwrap();
    assert_eq!(s.env_keys_created, 0);
    assert_eq!(s.env_key, Some(EnvKey::Bad));
    assert_eq!(s.writes, 0);
}

// ------------------------------------------------------------ payload check (10)

#[test]
fn a_readable_payload_folder_blocks_only_environment_requests() {
    let mut r = Rig::new();
    let id = applied(r.set("MY_VAR", EnvKind::Plain, SECRET));
    r.sys.lock().unwrap().payload_readable_by_others = true;
    let w = r.writes();
    let events = r.journal.mem().events().len();
    for res in [
        r.set("MY_VAR", EnvKind::Plain, OTHER),
        r.delete("MY_VAR"),
        r.send(undo(id)),
    ] {
        assert!(
            matches!(res, Err(HelperError::JournalUnavailable { .. })),
            "{res:?}"
        );
    }
    assert_eq!(r.writes(), w);
    assert_eq!(r.journal.mem().events().len(), events);
    // Another kind of request still works.
    let res = r.send(Request::SetHibernation {
        enabled: true,
        expected_current: false,
    });
    assert!(matches!(res, Ok(Reply::Applied { .. })), "{res:?}");
}

/// With the journal unavailable, Set and Delete write nothing and create
/// no key.
#[test]
fn an_unavailable_journal_refuses_set_and_delete_without_a_write() {
    let mut r = Rig::new();
    r.put("MY_VAR", REG_SZ, &sz(OTHER));
    r.journal.mem().unavailable = Some("test".into());
    for res in [r.set("MY_VAR", EnvKind::Plain, SECRET), r.delete("MY_VAR")] {
        assert!(
            matches!(res, Err(HelperError::JournalUnavailable { .. })),
            "{res:?}"
        );
    }
    let s = r.sys.lock().unwrap();
    assert_eq!((s.writes, s.env_keys_created), (0, 0));
    assert_eq!(s.env.get("MY_VAR").unwrap().2, sz(OTHER));
}

/// A registry write that fails: `Os` with an aborted record, the bytes
/// unchanged, and no value in the error.
#[test]
fn a_failed_write_is_aborted_and_changes_nothing() {
    for delete in [false, true] {
        let mut r = Rig::new();
        r.put("MY_VAR", REG_SZ, &sz(OTHER));
        r.sys.lock().unwrap().fail_next_write = Some(5);
        let res = if delete {
            r.delete("MY_VAR")
        } else {
            r.set("MY_VAR", EnvKind::Plain, SECRET)
        };
        let shown = format!("{res:?}");
        assert!(
            matches!(
                res,
                Err(HelperError::Os {
                    code: 5,
                    record: op_proto::WriteRecord::Aborted { .. }
                })
            ),
            "{shown}"
        );
        assert!(!shown.contains(SECRET) && !shown.contains(OTHER));
        assert_eq!(r.get("MY_VAR").unwrap().2, sz(OTHER));
        assert!(matches!(
            r.records()[0].state,
            RecordState::Aborted { os_code: 5 }
        ));
    }
}

// ------------------------------------------------------------ crash points (11)

/// A record left pending after the write is reconciled by keyed digest:
/// committed while the key is there, unknown once it is gone.
#[test]
fn pending_records_reconcile_by_keyed_digest() {
    for keep_key in [true, false] {
        let mut r = Rig::new();
        r.journal.mem().fail_finish = true;
        let res = r.set("MY_VAR", EnvKind::Plain, SECRET);
        assert!(
            matches!(res, Err(HelperError::JournalUnavailable { .. })),
            "{res:?}"
        );
        assert_eq!(r.records()[0].state, RecordState::Pending);
        r.journal.mem().fail_finish = false;
        if !keep_key {
            r.sys.lock().unwrap().env_key = None;
        }
        let verdict = r.h.reconcile();
        let want = if keep_key {
            Reconciled::Committed
        } else {
            Reconciled::Unknown
        };
        assert_eq!(verdict, vec![(1, want)]);
    }
}

/// Static validation through the handler: refused before anything else,
/// with nothing written and no key created.
#[test]
fn invalid_requests_touch_nothing() {
    let mut r = Rig::new();
    for req in [
        set_req("A B", EnvKind::Plain, SECRET, EnvExpect::Absent),
        set_req(
            "MY_VAR",
            EnvKind::Plain,
            &format!("{SECRET}\n"),
            EnvExpect::Absent,
        ),
        set_req("Path", EnvKind::Expandable, "%PATH%;x", EnvExpect::Absent),
    ] {
        let res = r.send(req);
        let Err(HelperError::InvalidParameter { reason, .. }) = &res else {
            panic!("{res:?}")
        };
        assert!(!reason.contains(SECRET));
    }
    let s = r.sys.lock().unwrap();
    assert_eq!((s.writes, s.env_keys_created), (0, 0));
}

// ------------------------------------------------------------ secrecy (3)

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "oxidepanel-env-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(d.join("payload")).unwrap();
    d
}

/// `Debug` of a plan and of a payload leaves the bytes out.
#[test]
fn plans_and_payloads_redact_their_bytes() {
    let payload = super::env::EnvPayload {
        stored_name: "MY_VAR".into(),
        before: Some((REG_SZ, sz(OTHER))),
        after: Some((REG_SZ, sz(SECRET))),
    };
    let bytes = postcard::to_stdvec(&payload).unwrap();
    let plan = super::Plan {
        change: Change::MachineEnvVar {
            name: EnvName("MY_VAR".into()),
            to: EnvSnap::Absent,
        },
        before: Snapshot::MachineEnv(EnvSnap::Absent),
        after: Snapshot::MachineEnv(EnvSnap::Absent),
        apply_data: Some(bytes.clone()),
        save_payload: Some(bytes),
    };
    let shown = format!("{plan:?} {payload:?}");
    for v in [SECRET, OTHER] {
        assert!(!shown.contains(v), "{shown}");
    }
    // Nor the bytes as numbers.
    let first = format!("{:?}", &sz(SECRET)[..6]);
    assert!(!shown.contains(&first[1..first.len() - 1]), "{shown}");
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The invented value never appears in `machine.log` (as UTF-8 or
/// UTF-16), in any reply or error, or in `Debug` of any request, reply,
/// record or error; it does appear in the payload file (the positive
/// control that the search works).
#[test]
fn the_value_appears_only_in_the_registry_and_the_payload() {
    let dir = scratch("secrecy");
    let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
    let mut h = Handler::new(
        fake::backends(&sys, FakeBinaries::default()),
        Box::new(FileJournal::open(&dir, |_| Ok(())).unwrap()),
        Box::new(FakeClock(1)),
    );
    let mut seen = String::new();
    let mut send = |h: &mut Handler, req: Request| {
        seen.push_str(&format!("{req:?}"));
        let (res, _) = h.handle_checked(req);
        seen.push_str(&format!("{res:?}"));
        if let Err(e) = &res {
            seen.push_str(&e.to_string());
        }
        res
    };
    let expect = |sys: &SharedFake, n: &str| {
        let s = sys.lock().unwrap();
        let raw = s.env.get(n);
        op_proto::win::env_expect(raw.map(|(_, t, d)| (*t, d.as_slice()))).unwrap()
    };
    let id = applied(send(
        &mut h,
        set_req("MY_VAR", EnvKind::Plain, SECRET, EnvExpect::Absent),
    ));
    let e = expect(&sys, "MY_VAR");
    let id2 = applied(send(&mut h, set_req("MY_VAR", EnvKind::Plain, OTHER, e)));
    // A conflict and a refusal.
    let _ = send(
        &mut h,
        set_req("MY_VAR", EnvKind::Plain, SECRET, EnvExpect::Absent),
    );
    let _ = send(
        &mut h,
        set_req("NODE_OPTIONS", EnvKind::Plain, SECRET, EnvExpect::Absent),
    );
    let _ = send(
        &mut h,
        set_req(
            "MY_VAR",
            EnvKind::Plain,
            &format!("{SECRET}\t"),
            EnvExpect::Absent,
        ),
    );
    undone(send(&mut h, undo(id2)));
    undone(send(&mut h, redo(id2)));
    undone(send(&mut h, undo(id2)));
    let e = expect(&sys, "MY_VAR");
    let id3 = applied(send(
        &mut h,
        Request::DeleteMachineEnvVar {
            name: EnvName("MY_VAR".into()),
            expected_current: e,
        },
    ));
    undone(send(&mut h, undo(id3)));
    let _ = id;
    drop(h);

    for v in [SECRET, OTHER] {
        assert!(!seen.contains(v), "a reply, error or Debug shows a value");
    }
    let log = std::fs::read(dir.join("machine.log")).unwrap();
    let mut payloads = Vec::new();
    for entry in std::fs::read_dir(dir.join("payload")).unwrap() {
        payloads.extend(std::fs::read(entry.unwrap().path()).unwrap());
    }
    for v in [SECRET, OTHER] {
        assert!(
            !contains(&log, v.as_bytes()),
            "machine.log holds a value (UTF-8)"
        );
        assert!(
            !contains(&log, &utf16(v)),
            "machine.log holds a value (UTF-16)"
        );
        // Positive control: the same search finds it where it belongs.
        assert!(
            contains(&payloads, &utf16(v)),
            "the payload holds the value"
        );
    }
    // Debug of the records read back.
    let file = FileJournal::open(&dir, |_| Ok(())).unwrap();
    let recs: Vec<Record> = (1..=20)
        .filter_map(|i| file.get(i).ok().flatten())
        .collect();
    assert_eq!(recs.len(), 7, "two sets, undo, redo, undo, delete, undo");
    let recs = format!("{recs:?}");
    for v in [SECRET, OTHER] {
        assert!(!recs.contains(v));
    }

    // The digest key: in no reply, error or Debug (as numbers or hex), in
    // no record, and nowhere in `machine.log` or the payloads. (The helper
    // writes no log of its own.)
    let Some(EnvKey::Key(key)) = sys.lock().unwrap().env_key.clone() else {
        panic!("a key was created")
    };
    let as_numbers = format!("{:?}", &key[..8]);
    let as_numbers = &as_numbers[1..as_numbers.len() - 1];
    let as_hex: String = key[..8].iter().map(|b| format!("{b:02x}")).collect();
    for text in [&seen, &recs] {
        assert!(!text.contains(as_numbers), "the key shows in Debug");
        assert!(
            !text.to_lowercase().contains(&as_hex),
            "the key shows in hex"
        );
    }
    assert!(!contains(&log, &key[..16]), "machine.log holds the key");
    assert!(!contains(&payloads, &key[..16]), "a payload holds the key");
    drop(file);
    let _ = std::fs::remove_dir_all(&dir);
}
