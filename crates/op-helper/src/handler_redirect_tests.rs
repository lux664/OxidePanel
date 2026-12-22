//! The Control Panel redirect (protocol 6 B.10), against the fake IFEO
//! keys and stub and the in-memory journal.

use std::sync::{Arc, Mutex};

use op_proto::env::{REG_SZ, request_data};
use op_proto::redirect::{REDIRECT_NO_UNDO, REDIRECT_OTHER};
use op_proto::{
    DebuggerValue, HelperError, IfeoView, RedirectState, RedirectStatus, Reply, Request, Snapshot,
    StubState, WriteRecord,
};

use super::Handler;
use super::env_tests::Shared;
use super::redirect::{REDIRECT_STALE, REDIRECT_UNSETTLED};
use crate::backend::fake::{
    self, FAKE_STUB, FakeBinaries, FakeClock, FakeSystem, IfeoOp, SharedFake,
};
use crate::backend::ifeo::{IfeoBitness, RawIfeoKey};
use crate::journal::{Change, Reconciled, Record, RecordState, ViewFlags};

use IfeoBitness::{Native, Wow32};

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

    fn shared() -> Self {
        let r = Rig::new();
        r.sys.lock().unwrap().ifeo.shared = true;
        r
    }

    fn send(&mut self, r: Request) -> Result<Reply, HelperError> {
        self.h.handle_checked(r).0
    }

    fn turn(&mut self, enabled: bool) -> Result<Reply, HelperError> {
        self.send(Request::SetControlPanelRedirect { enabled })
    }

    fn key(&self, v: IfeoBitness) -> RawIfeoKey {
        self.sys.lock().unwrap().ifeo.key(v).clone()
    }

    fn put(&self, v: IfeoBitness, k: RawIfeoKey) {
        *self.sys.lock().unwrap().ifeo.key(v) = k;
    }

    fn fail(&self, op: IfeoOp, v: IfeoBitness, code: u32) {
        self.sys.lock().unwrap().ifeo.fail.push((op, v, code));
    }

    fn stub(&self, s: StubState) {
        self.sys.lock().unwrap().ifeo.stub = s;
    }

    fn writes(&self) -> u32 {
        self.sys.lock().unwrap().writes
    }

    fn records(&self) -> Vec<Record> {
        self.journal.mem().records()
    }

    fn status(&mut self) -> RedirectStatus {
        match self.send(Request::GetControlPanelRedirect) {
            Ok(Reply::ControlPanelRedirect(s)) => s,
            other => panic!("{other:?}"),
        }
    }

    fn state(&mut self) -> RedirectState {
        self.status().state
    }
}

fn ours_value() -> Option<(u32, Vec<u8>)> {
    Some((REG_SZ, request_data(&format!("\"{FAKE_STUB}\""))))
}

fn ours_key() -> RawIfeoKey {
    RawIfeoKey {
        present: true,
        debugger: ours_value(),
        ..RawIfeoKey::default()
    }
}

fn value(text: &str) -> RawIfeoKey {
    RawIfeoKey {
        present: true,
        debugger: Some((REG_SZ, request_data(text))),
        ..RawIfeoKey::default()
    }
}

const STALE: &str = r#""C:\Program Files (x86)\OxidePanel\oxide-redirect.exe""#;
const OURS: IfeoView = IfeoView {
    key_present: true,
    debugger: DebuggerValue::Ours,
};
const KEY_ONLY: IfeoView = IfeoView {
    key_present: true,
    debugger: DebuggerValue::Absent,
};

fn both(v: IfeoView) -> RedirectState {
    RedirectState {
        native: v,
        wow32: v,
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

fn change(rec: &Record) -> (bool, ViewFlags, ViewFlags, ViewFlags) {
    match rec.entry.change {
        Change::ControlPanelRedirect {
            enabled,
            changed,
            created_key,
            stale_removed,
        } => (enabled, changed, created_key, stale_removed),
        ref c => panic!("{c:?}"),
    }
}

const BOTH: ViewFlags = ViewFlags {
    native: true,
    wow32: true,
};
const NATIVE: ViewFlags = ViewFlags {
    native: true,
    wow32: false,
};
const WOW32: ViewFlags = ViewFlags {
    native: false,
    wow32: true,
};

// ------------------------------------------------------------ 1, 9

/// From clean, with separate and with shared views: both keys created,
/// `Ours` written and nothing else; undo deletes both keys; redo and its
/// undo again.
#[test]
fn enable_from_clean_creates_and_undo_deletes_both_keys() {
    for mut r in [Rig::new(), Rig::shared()] {
        let id = applied(r.turn(true));
        assert_eq!(r.key(Native), ours_key());
        assert_eq!(r.key(Wow32), ours_key());
        assert_eq!(r.state(), both(OURS));
        assert_eq!(change(&r.records()[0]), (true, BOTH, BOTH, ViewFlags::NONE));
        assert_eq!(
            r.records()[0].entry.before,
            Snapshot::Redirect(both(IfeoView::ABSENT))
        );

        let u = undone(r.send(undo(id)));
        assert_eq!(r.key(Native), RawIfeoKey::default());
        assert_eq!(r.key(Wow32), RawIfeoKey::default());
        // The undo record names the keys it deleted.
        assert_eq!(
            change(&r.records()[1]),
            (false, BOTH, BOTH, ViewFlags::NONE)
        );
        assert!(u > id);

        undone(r.send(redo(id)));
        assert_eq!(r.state(), both(OURS));
        undone(r.send(undo(id)));
        assert_eq!(r.state(), both(IfeoView::ABSENT));
    }
}

/// Disable, its undo and redo.
#[test]
fn disable_round_trip() {
    let mut r = Rig::new();
    r.put(Native, ours_key());
    r.put(Wow32, ours_key());
    let id = applied(r.turn(false));
    assert_eq!(r.state(), both(KEY_ONLY));
    assert_eq!(
        change(&r.records()[0]),
        (false, BOTH, ViewFlags::NONE, ViewFlags::NONE)
    );
    undone(r.send(undo(id)));
    assert_eq!(r.key(Native), ours_key());
    assert_eq!(r.key(Wow32), ours_key());
    undone(r.send(redo(id)));
    assert_eq!(r.state(), both(KEY_ONLY));
}

// ------------------------------------------------------------ 2

/// A key that held other IFEO values: undo removes only `Debugger`; a
/// fresh disable never deletes a key, even one the enable created.
#[test]
fn keys_are_deleted_only_by_undo_of_the_enable_that_created_them() {
    let mut r = Rig::new();
    let busy = RawIfeoKey {
        present: true,
        other_content: true,
        ..RawIfeoKey::default()
    };
    r.put(Native, busy.clone());
    let id = applied(r.turn(true));
    assert_eq!(
        change(&r.records()[0]).2,
        WOW32,
        "only the 32-bit key was created"
    );
    undone(r.send(undo(id)));
    assert_eq!(r.key(Native), busy);
    assert_eq!(r.key(Wow32), RawIfeoKey::default());

    // Enable from clean, then a fresh disable: both keys stay.
    let mut r = Rig::new();
    applied(r.turn(true));
    applied(r.turn(false));
    assert_eq!(r.state(), both(KEY_ONLY));

    // A created key that gained another value since stays on undo.
    let mut r = Rig::new();
    let id = applied(r.turn(true));
    r.sys.lock().unwrap().ifeo.key(Native).other_content = true;
    undone(r.send(undo(id)));
    assert!(r.key(Native).present && r.key(Native).debugger.is_none());
    assert_eq!(r.key(Wow32), RawIfeoKey::default());
    let rec = r.records().pop().unwrap();
    assert_eq!(change(&rec).2, WOW32, "only the empty key is deleted");
}

// ------------------------------------------------------------ 3

#[test]
fn other_forms_refuse_enable_and_are_left_alone_by_disable() {
    let forms = [
        value(r#""C:\Tools\viewer.exe""#),
        RawIfeoKey {
            use_filter: true,
            ..ours_key()
        },
        RawIfeoKey {
            present: true,
            filter_debugger: true,
            ..RawIfeoKey::default()
        },
        RawIfeoKey {
            monitor_process: true,
            ..RawIfeoKey::default()
        },
        RawIfeoKey {
            debugger: Some((2, request_data(&format!("\"{FAKE_STUB}\"")))),
            ..ours_key()
        },
    ];
    for form in forms {
        for v in [Native, Wow32] {
            let mut r = Rig::new();
            r.put(
                v,
                RawIfeoKey {
                    present: true,
                    ..form.clone()
                },
            );
            assert_eq!(policy(r.turn(true)), REDIRECT_OTHER, "{form:?}");
            assert_eq!(r.writes(), 0);
            assert!(r.records().is_empty());
        }
    }

    // Ours in one view, Other in the other: disable changes only ours, and
    // its undo restores ours and ignores the other view.
    let mut r = Rig::new();
    let other = value(r#""C:\Tools\viewer.exe""#);
    r.put(Native, ours_key());
    r.put(Wow32, other.clone());
    let id = applied(r.turn(false));
    assert_eq!(change(&r.records()[0]).1, NATIVE);
    assert_eq!(r.key(Wow32), other);
    undone(r.send(undo(id)));
    assert_eq!(r.key(Native), ours_key());
    assert_eq!(r.key(Wow32), other);
}

// ------------------------------------------------------------ 4

#[test]
fn stale_ours_is_removed_only_by_disable_and_never_restored() {
    // Only stale: removed, and its undo is refused.
    let mut r = Rig::new();
    r.put(Native, value(STALE));
    let id = applied(r.turn(false));
    assert_eq!(
        change(&r.records()[0]),
        (false, NATIVE, ViewFlags::NONE, NATIVE)
    );
    assert_eq!(r.key(Native).debugger, None);
    let w = r.writes();
    assert_eq!(policy(r.send(undo(id))), REDIRECT_NO_UNDO);
    assert_eq!(r.writes(), w);

    // Mixed: ours in the 64-bit view, stale in the 32-bit one. Undo
    // restores ours only.
    let mut r = Rig::new();
    r.put(Native, ours_key());
    r.put(Wow32, value(STALE));
    let id = applied(r.turn(false));
    assert_eq!(
        change(&r.records()[0]),
        (false, BOTH, ViewFlags::NONE, WOW32)
    );
    undone(r.send(undo(id)));
    assert_eq!(r.key(Native), ours_key());
    assert_eq!(r.key(Wow32).debugger, None);

    // R1: left by a removed install (its folder is gone): enable says to
    // switch it off, disable removes it, and nothing puts it back.
    let mut r = Rig::new();
    let dangling = value(r#""C:\Program Files\OxidePanel-test-Gone\oxide-redirect.exe""#);
    r.put(Native, dangling.clone());
    r.put(Wow32, dangling);
    assert_eq!(policy(r.turn(true)), REDIRECT_STALE);
    assert_eq!(r.writes(), 0);
    let id = applied(r.turn(false));
    assert_eq!(
        change(&r.records()[0]),
        (false, BOTH, ViewFlags::NONE, BOTH)
    );
    assert_eq!(r.state(), both(KEY_ONLY));
    assert_eq!(policy(r.send(undo(id))), REDIRECT_NO_UNDO);
    // Afterwards the redirect can be switched on.
    applied(r.turn(true));

    // A network path of our shape is plain Other: never removed.
    let mut r = Rig::new();
    let unc = value(r#""\\host\share\Gone\oxide-redirect.exe""#);
    r.put(Native, unc.clone());
    assert_eq!(r.turn(false), Ok(Reply::Done));
    assert_eq!(r.key(Native), unc);
    assert_eq!(policy(r.turn(true)), REDIRECT_OTHER);

    // Under a folder anyone can change: plain Other, never touched.
    let mut r = Rig::new();
    let unsafe_old = value(r#""C:\Users\Public\OxidePanel\oxide-redirect.exe""#);
    r.put(Native, unsafe_old.clone());
    assert_eq!(r.turn(false), Ok(Reply::Done));
    assert_eq!(r.key(Native), unsafe_old);
    assert_eq!(policy(r.turn(true)), REDIRECT_OTHER);
}

// ------------------------------------------------------------ 5

#[test]
fn our_value_in_another_letter_case_is_ours() {
    let mut r = Rig::new();
    let lower = value(&format!("\"{}\"", FAKE_STUB.to_lowercase()));
    r.put(Native, lower.clone());
    r.put(Wow32, lower);
    assert_eq!(r.state(), both(OURS));
    assert_eq!(r.turn(true), Ok(Reply::Done));
    assert_eq!(r.writes(), 0);
}

// ------------------------------------------------------------ 6

#[test]
fn the_stub_check_guards_enable_and_undo_of_disable_but_never_disable() {
    for s in [
        StubState::Missing,
        StubState::NotRegularFile,
        StubState::NotProtected,
        StubState::NotLocalFixedVolume,
    ] {
        let sentence = s.refusal().unwrap();
        let mut r = Rig::new();
        r.stub(s);
        assert_eq!(policy(r.turn(true)), sentence);
        assert_eq!(r.writes(), 0);
        assert_eq!(r.status().stub, s);

        r.put(Native, ours_key());
        r.put(Wow32, ours_key());
        let id = applied(r.turn(false));
        let w = r.writes();
        assert_eq!(policy(r.send(undo(id))), sentence);
        assert_eq!(r.writes(), w);
        assert_eq!(r.state(), both(KEY_ONLY));
    }
}

// ------------------------------------------------------------ 7

#[test]
fn a_second_enable_or_disable_is_done_without_a_record() {
    let mut r = Rig::new();
    applied(r.turn(true));
    let w = r.writes();
    assert_eq!(r.turn(true), Ok(Reply::Done));
    applied(r.turn(false));
    assert_eq!(r.turn(false), Ok(Reply::Done));
    assert_eq!(r.records().len(), 2);
    assert_eq!(r.writes(), w + 2);
}

// ------------------------------------------------------------ 8

fn aborted(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Err(HelperError::Os {
            record: WriteRecord::Aborted { journal_id },
            ..
        }) => journal_id,
        other => panic!("expected Os with an aborted record, got {other:?}"),
    }
}

fn unknown(r: Result<Reply, HelperError>) -> u64 {
    match r {
        Err(HelperError::Os {
            code,
            record: WriteRecord::Unknown { journal_id },
        }) => {
            assert_eq!(code, op_proto::os_code::ROLLBACK_FAILED);
            journal_id
        }
        other => panic!("expected Os with an unknown record, got {other:?}"),
    }
}

#[test]
fn a_failed_second_view_rolls_the_first_back() {
    // Enable: the 32-bit write fails; the 64-bit key goes again.
    let mut r = Rig::new();
    r.fail(IfeoOp::SetDebugger, Wow32, 5);
    let id = aborted(r.turn(true));
    assert_eq!(r.state(), both(IfeoView::ABSENT));
    assert!(matches!(
        r.records()[0].state,
        RecordState::Aborted { os_code: 5 }
    ));
    assert_eq!(policy(r.send(undo(id))), super::NEVER_APPLIED);

    // ... and the rollback fails too: unknown, never undone.
    let mut r = Rig::new();
    r.fail(IfeoOp::SetDebugger, Wow32, 5);
    r.fail(IfeoOp::DeleteDebugger, Native, 5);
    let id = unknown(r.turn(true));
    assert_eq!(r.state().native, OURS);
    assert_eq!(policy(r.send(undo(id))), REDIRECT_UNSETTLED);
    // A fresh disable clears it.
    applied(r.turn(false));
    assert_eq!(r.state().native, KEY_ONLY);

    // Disable: the 32-bit delete fails; ours goes back in the 64-bit view.
    let mut r = Rig::new();
    r.put(Native, ours_key());
    r.put(Wow32, ours_key());
    r.fail(IfeoOp::DeleteDebugger, Wow32, 5);
    aborted(r.turn(false));
    assert_eq!(r.state(), both(OURS));

    // ... with the stub gone meanwhile, ours cannot go back: unknown.
    let mut r = Rig::new();
    r.put(Native, ours_key());
    r.put(Wow32, ours_key());
    r.stub(StubState::Missing);
    r.fail(IfeoOp::DeleteDebugger, Wow32, 5);
    unknown(r.turn(false));
}

/// B.7: with the journal unavailable, neither direction writes.
#[test]
fn an_unavailable_journal_refuses_both_directions_without_a_write() {
    let mut r = Rig::new();
    r.journal.mem().unavailable = Some("test".into());
    let res = r.turn(true);
    assert!(
        matches!(res, Err(HelperError::JournalUnavailable { .. })),
        "{res:?}"
    );
    r.put(Native, ours_key());
    let res = r.turn(false);
    assert!(
        matches!(res, Err(HelperError::JournalUnavailable { .. })),
        "{res:?}"
    );
    assert_eq!(r.writes(), 0);
    assert!(r.records().is_empty());
    assert_eq!(r.key(Native), ours_key());
}

// ------------------------------------------------------------ 9, 10

#[test]
fn undo_after_an_outside_change_is_a_conflict() {
    let mut r = Rig::new();
    let id = applied(r.turn(true));
    r.put(Wow32, value(r#""C:\Tools\viewer.exe""#));
    let w = r.writes();
    match r.send(undo(id)) {
        Err(HelperError::Conflict {
            actual: Snapshot::Redirect(s),
        }) => assert!(matches!(s.wow32.debugger, DebuggerValue::Other { .. })),
        other => panic!("{other:?}"),
    }
    assert_eq!(r.writes(), w);
}

/// Pending records after a crash: `Committed` when both views show the
/// change, `Unknown` otherwise; an unknown one is never undone.
#[test]
fn pending_records_reconcile_and_unknown_ones_are_not_undone() {
    for outside in [false, true] {
        let mut r = Rig::new();
        r.journal.mem().fail_finish = true;
        let res = r.turn(true);
        assert!(
            matches!(res, Err(HelperError::JournalUnavailable { .. })),
            "{res:?}"
        );
        r.journal.mem().fail_finish = false;
        if outside {
            r.put(Native, RawIfeoKey::default());
        }
        let want = if outside {
            Reconciled::Unknown
        } else {
            Reconciled::Committed
        };
        assert_eq!(r.h.reconcile(), vec![(1, want)]);
        let res = r.send(undo(1));
        if outside {
            assert_eq!(policy(res), REDIRECT_UNSETTLED);
        } else {
            undone(res);
        }
    }
}

/// An undo whose own outcome was unknown: neither the change nor that
/// undo is undone again; a fresh switch is the way out.
#[test]
fn a_change_with_an_unknown_undo_is_not_redone() {
    let mut r = Rig::new();
    let id = applied(r.turn(true));
    r.fail(IfeoOp::DeleteDebugger, Wow32, 5);
    r.stub(StubState::Missing);
    let u = unknown(r.send(undo(id)));
    assert_eq!(policy(r.send(redo(id))), REDIRECT_UNSETTLED);
    assert_eq!(policy(r.send(undo(u))), REDIRECT_UNSETTLED);
    assert_eq!(policy(r.send(undo(id))), REDIRECT_UNSETTLED);
}

// ------------------------------------------------------------ Get

#[test]
fn get_reads_both_views_and_the_stub_and_writes_nothing() {
    let mut r = Rig::new();
    r.put(Native, ours_key());
    r.put(Wow32, value(STALE));
    r.stub(StubState::NotProtected);
    let s = r.status();
    assert_eq!(s.state.native, OURS);
    assert!(matches!(
        s.state.wow32.debugger,
        DebuggerValue::Other { .. }
    ));
    assert_eq!(s.stub, StubState::NotProtected);
    assert_eq!(r.writes(), 0);
    assert!(r.records().is_empty());
}

#[test]
fn sync_time_now_answers_requested_when_not_confirmed() {
    // The real backend's mapping is tested in `real::time`; here the
    // handler passes the outcome through as a reply.
    let mut r = Rig::new();
    assert_eq!(r.send(Request::SyncTimeNow), Ok(Reply::Done));
    r.sys.lock().unwrap().time_sync_unconfirmed = true;
    assert_eq!(r.send(Request::SyncTimeNow), Ok(Reply::Requested));
}

// ------------------------------------------------------------ restart

/// A helper killed in the middle of a change, then a new helper on the
/// same `machine.log` (the elevated run's open question). The kill is
/// stood in for by dropping the handler, whose journal never wrote the
/// change's end, plus half a frame left at the end of the file (a kill
/// mid-append). The new helper must cut the torn frame, settle the open
/// record, append its own change after it with a fresh id, and a third
/// helper must read all of it back.
#[test]
fn a_helper_restarted_after_a_kill_appends_after_what_the_killed_one_left() {
    use crate::journal::{FileJournal, MachineJournal};
    use std::io::Write;

    let dir = super::tests::scratch_journal("redirect-restart");
    let sys: SharedFake = Arc::new(Mutex::new(FakeSystem::default()));
    let handler = |journal: Box<dyn MachineJournal>| {
        Handler::new(
            fake::backends(&sys, FakeBinaries::default()),
            journal,
            Box::new(FakeClock(1)),
        )
    };
    let open = || FileJournal::open(&dir, |_| Ok(())).unwrap();
    let turn = |h: &mut Handler, enabled| {
        h.handle_checked(Request::SetControlPanelRedirect { enabled })
            .0
    };

    // Helper 1: an enable that finished, then a disable killed after its
    // write and before its end was recorded.
    let (on, off) = {
        let mut h = handler(Box::new(open()));
        let on = applied(turn(&mut h, true));
        let mut h = {
            drop(h);
            handler(Box::new(super::tests::NoFinish(open())))
        };
        let off = match turn(&mut h, false) {
            Err(e) => match e.record() {
                Some(WriteRecord::Unknown { journal_id }) => journal_id,
                other => panic!("expected an open record, got {other:?} ({e:?})"),
            },
            other => panic!("expected the journal to fail, got {other:?}"),
        };
        (on, off)
    };
    assert_ne!(on, off);
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("machine.log"))
        .unwrap()
        .write_all(&[0x46, 0x50, 0x48, 0x4A, 9, 0])
        .unwrap();

    // Helper 2: settles the open disable (both views show it), then
    // records a new enable after it.
    let again = {
        let mut h = handler(Box::new(open()));
        assert_eq!(h.reconcile(), vec![(off, Reconciled::Committed)]);
        let again = applied(turn(&mut h, true));
        assert!(again > off, "an id was handed out twice");
        again
    };

    // Helper 3 reads every record back, in its final state.
    let j = open();
    let state = |id| j.get(id).unwrap().expect("record kept").state;
    assert_eq!(state(on), RecordState::Committed);
    assert_eq!(state(off), RecordState::Reconciled(Reconciled::Committed));
    assert_eq!(state(again), RecordState::Committed);
    assert!(j.pending().unwrap().is_empty());
    let mut h = handler(Box::new(j));
    assert_eq!(
        h.handle_checked(Request::GetControlPanelRedirect)
            .0
            .map(|r| match r {
                Reply::ControlPanelRedirect(s) => s.state,
                other => panic!("{other:?}"),
            }),
        Ok(both(OURS))
    );
    // And the next change still goes on the end.
    assert!(applied(turn(&mut h, false)) > again);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
