//! The helper session against the in-process helper.

use std::sync::{Arc, Mutex};

use op_helper::backend::fake::{FakeSystem, SharedFake};
use op_proto::{HelperError, PROTOCOL_VERSION, Reply, Request};
use op_win::startup::{AdminChannel, AdminError, AdminRequest, ApprovedList, WriteError};

use super::channels::{HelperAdmin, HelperPower};
use super::status::AdminState;
use super::testing::InProcess;
use super::*;

fn machine() -> SharedFake {
    Arc::new(Mutex::new(FakeSystem {
        hibernation: true,
        ..FakeSystem::default()
    }))
}

fn hibernate(enabled: bool, expected_current: bool) -> Request {
    Request::SetHibernation {
        enabled,
        expected_current,
    }
}

fn applied(r: Result<Reply, Failure>) -> u64 {
    match r {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("expected Applied, got {other:?}"),
    }
}

#[test]
fn one_launch_serves_every_request() {
    let sys = machine();
    let h = InProcess::new(sys.clone());
    let s = h.session();
    assert!(!s.is_connected());
    assert_eq!(s.send(Request::Ping), Ok(Reply::Pong));
    applied(s.send(hibernate(false, true)));
    applied(s.send(hibernate(true, false)));
    assert_eq!(h.launches(), 1, "one prompt for the session");
    assert!(s.is_connected());
    assert!(sys.lock().unwrap().hibernation);
}

#[test]
fn invalid_and_unsupported_requests_never_launch() {
    let h = InProcess::new(machine());
    let s = h.session();
    let r = s.send(Request::SetSystemTime { unix_seconds: 0 });
    assert!(matches!(
        r,
        Err(Failure::Refused(HelperError::InvalidParameter { .. }))
    ));
    // A scheduled-task path has no request: refused before the session.
    let admin = HelperAdmin(s.clone());
    let e = admin
        .submit(&AdminRequest::SetTaskEnabled {
            path: r"\Vendor\Updater".into(),
            enabled: false,
        })
        .unwrap_err();
    assert!(matches!(e, AdminError::Refused(m) if m.contains("Task Scheduler")));
    // Too large for one frame.
    let lines = vec![op_proto::HostsLine::Comment("x".repeat(1000)); 100];
    let r = s.send(Request::SetHostsFile {
        lines,
        expected_digest: [0; 32],
    });
    assert!(matches!(
        r,
        Err(Failure::Unsupported(_)) | Err(Failure::Refused(_))
    ));
    assert_eq!(
        h.launches(),
        0,
        "no prompt for a request that cannot succeed"
    );
}

#[test]
fn a_declined_prompt_changes_nothing_and_the_next_change_asks_again() {
    let sys = machine();
    let h = InProcess::new(sys.clone());
    h.set(|o| o.decline = true);
    let s = h.session();
    let (r, receipt) = capture(|| s.send(hibernate(false, true)));
    assert_eq!(r, Err(Failure::Declined));
    assert!(receipt.ids.is_empty());
    assert_eq!(receipt.failure, Some(Failure::Declined));
    assert!(Failure::Declined.message().contains("nothing was changed"));
    assert!(sys.lock().unwrap().hibernation, "nothing changed");
    assert!(h.journal.records().is_empty());

    h.set(|o| o.decline = false);
    applied(s.send(hibernate(false, true)));
    assert_eq!(h.launches(), 2);
}

#[test]
fn not_allowed_maps_to_the_needs_administrator_state() {
    let h = InProcess::new(machine());
    h.set(|o| o.not_allowed = true);
    let s = h.session();
    assert!(!s.can_launch());
    let req = AdminRequest::SetMachineStartupApproved {
        list: ApprovedList::Run,
        name: "Agent".into(),
        enabled: false,
        expected_current: true,
    };
    let e = HelperAdmin(s).submit(&req).unwrap_err();
    assert_eq!(e, AdminError::NotAvailable);
    assert!(WriteError::from_admin(&req, e).needs_admin());
    assert_eq!(h.launches(), 0);
}

#[test]
fn a_crash_mid_request_is_lost_and_the_next_request_relaunches() {
    let sys = machine();
    let h = InProcess::new(sys.clone());
    let s = h.session();
    applied(
        s.send(Request::Ping)
            .and_then(|_| s.send(hibernate(false, true))),
    );
    h.journal.crash_on_next_finish();
    let (r, receipt) = capture(|| s.send(hibernate(true, false)));
    assert_eq!(r, Err(Failure::Lost));
    assert_eq!(receipt.failure, Some(Failure::Lost));
    assert!(!s.is_connected(), "a dead session is dropped");
    // The helper died after applying: the change is there, its record not
    // finished.
    assert!(sys.lock().unwrap().hibernation);

    // The next request launches a new helper, which reconciles the journal
    // at start; the stale expectation is then refused, not overwritten.
    let r = s.send(hibernate(true, false));
    assert!(
        matches!(r, Err(Failure::Refused(HelperError::Conflict { .. }))),
        "{r:?}"
    );
    assert_eq!(h.launches(), 2);
    assert!(
        op_helper::journal::MachineJournal::pending(&*h.journal.mem())
            .unwrap()
            .is_empty(),
        "reconciled at start"
    );
}

#[test]
fn a_version_mismatch_is_reported_once_and_not_retried() {
    let h = InProcess::new(machine());
    h.set(|o| o.version = PROTOCOL_VERSION + 1);
    let s = h.session();
    let want = Failure::VersionMismatch {
        helper_version: PROTOCOL_VERSION + 1,
    };
    assert_eq!(s.send(hibernate(false, true)), Err(want.clone()));
    assert_eq!(s.send(hibernate(false, true)), Err(want.clone()));
    assert_eq!(h.launches(), 1, "no second prompt");
    assert!(!s.can_launch());
    assert!(
        want.message().contains("different versions") && want.message().contains("reinstalling")
    );
}

#[test]
fn a_stale_expectation_is_a_calm_conflict() {
    let sys = machine();
    let h = InProcess::new(sys.clone());
    let s = h.session();
    let power = HelperPower(s);
    use op_win::power::{PowerError, PowerMachineWrite};
    let e = power.set_hibernate(false, false).unwrap_err();
    match e {
        PowerError::Conflict(m) => assert!(m.contains("changed since"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(sys.lock().unwrap().hibernation);
}

#[test]
fn capture_collects_ids_and_never_leaks() {
    let h = InProcess::new(machine());
    let s = h.session();
    // Outside a capture nothing is kept.
    let first = applied(s.send(hibernate(false, true)));
    let (_, receipt) = capture(|| {
        let a = applied(s.send(hibernate(true, false)));
        // A nested capture sees only its own.
        let (_, inner) = capture(|| applied(s.send(hibernate(false, true))));
        assert_eq!(inner.ids.len(), 1);
        a
    });
    assert_eq!(receipt.ids.len(), 1);
    assert!(receipt.ids[0] > first);
    assert!(receipt.failure.is_none());

    // A panicking write still removes its sink.
    let r = std::panic::catch_unwind(|| capture(|| panic!("write blew up")));
    assert!(r.is_err());
    let (_, after) = capture(|| ());
    assert!(after.ids.is_empty() && after.failure.is_none());
}

#[test]
fn put_back_undoes_what_a_failed_write_left() {
    let sys = machine();
    let h = InProcess::new(sys.clone());
    let s = h.session();
    let (_, mut receipt) = capture(|| applied(s.send(hibernate(false, true))));
    assert!(!sys.lock().unwrap().hibernation);
    receipt.put_back();
    assert!(sys.lock().unwrap().hibernation);
    assert!(receipt.ids.is_empty() && !receipt.put_back_failed);
}

#[test]
fn ext_round_trips_and_rejects_anything_else() {
    assert_eq!(encode_ids(&[]), None);
    let ext = encode_ids(&[7, 1 << 40]).unwrap();
    assert_eq!(decode_ids(Some(&ext)), Some(vec![7, 1 << 40]));
    assert_eq!(decode_ids(None), None);
    assert_eq!(decode_ids(Some(b"OPH1")), None);
    assert_eq!(decode_ids(Some(b"OPH1\x01\x02")), None);
    assert_eq!(decode_ids(Some(b"XXXX\x01\0\0\0\0\0\0\0")), None);
}

#[test]
fn only_the_owner_opt_in_lets_a_debug_build_launch() {
    assert!(launch_permitted(false, None).is_ok(), "release builds may");
    assert!(launch_permitted(true, None).is_err());
    assert!(launch_permitted(true, Some("0")).is_err());
    assert!(launch_permitted(true, Some("yes")).is_err());
    assert!(launch_permitted(true, Some("1")).is_ok());
}

#[test]
fn the_app_session_never_launches_in_tests() {
    let s = session();
    // Pages see "not asked yet" (their fakes decide the rest), but every
    // request is refused before any launch.
    assert_eq!(s.admin_state(), AdminState::NotAsked);
    assert!(matches!(
        s.send(hibernate(false, true)),
        Err(Failure::NotAllowed(_))
    ));
    assert_eq!(
        s.admin_state(),
        AdminState::NotAsked,
        "a refusal is no start"
    );
}

#[test]
fn date_and_time_requests_go_through_their_channel() {
    use op_win::personal::admin::{PersonalAdminChannel, PersonalAdminError, PersonalAdminRequest};
    let sys = machine();
    {
        let mut s = sys.lock().unwrap();
        s.auto_time = true;
        s.time_zone = Some(op_proto::TimeZoneSetting {
            zone: op_proto::TimeZoneId("W. Europe Standard Time".into()),
            auto_dst: true,
        });
        s.zones = ["W. Europe Standard Time", "GMT Standard Time"]
            .into_iter()
            .map(String::from)
            .collect();
    }
    let h = InProcess::new(sys.clone());
    let ch = super::channels::HelperPersonal(h.session());
    let (r, receipt) = capture(|| {
        ch.submit(&PersonalAdminRequest::SetAutoTime {
            enabled: false,
            expected_current: true,
        })
    });
    r.unwrap();
    assert_eq!(receipt.ids.len(), 1, "journalled by the helper");
    assert!(!sys.lock().unwrap().auto_time);
    // Stale: refused with the helper's sentence, nothing changed.
    let e = ch
        .submit(&PersonalAdminRequest::SetAutoTime {
            enabled: true,
            expected_current: true,
        })
        .unwrap_err();
    assert!(matches!(e, PersonalAdminError::Refused(m) if m.contains("changed since")));
    // The zone fallback.
    ch.submit(&PersonalAdminRequest::SetTimeZone {
        key: "GMT Standard Time".into(),
        auto_dst: true,
        expected_key: "W. Europe Standard Time".into(),
        expected_auto_dst: true,
    })
    .unwrap();
    assert_eq!(
        sys.lock().unwrap().time_zone.as_ref().unwrap().zone.0,
        "GMT Standard Time"
    );
    // An action: done, not journalled.
    let (r, receipt) = capture(|| ch.submit(&PersonalAdminRequest::SyncNow));
    r.unwrap();
    assert!(receipt.ids.is_empty());
    assert_eq!(sys.lock().unwrap().time_syncs, 1);
    assert_eq!(h.launches(), 1);
}

#[test]
fn can_launch_answers_while_a_prompt_is_open() {
    use std::sync::mpsc;
    use std::time::Duration;
    /// A launcher whose "prompt" stays open until the test closes it.
    struct Slow(Mutex<mpsc::Receiver<()>>);
    impl HelperLauncher for Slow {
        fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed> {
            let _ = self.0.lock().unwrap().recv();
            Err(LaunchError::Declined.into())
        }
    }
    let (close, rx) = mpsc::channel();
    let session = Arc::new(HelperSession::new(Box::new(Slow(Mutex::new(rx)))));
    let s = session.clone();
    let sending = std::thread::spawn(move || s.send(hibernate(false, true)));
    // Wait until the send holds the state lock.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while session.state.try_lock().is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the send never started"
        );
        std::thread::yield_now();
    }
    let (tx, answered) = mpsc::channel();
    let s = session.clone();
    std::thread::spawn(move || tx.send(s.can_launch()).unwrap());
    assert_eq!(
        answered.recv_timeout(Duration::from_secs(5)),
        Ok(true),
        "can_launch must not wait for the prompt"
    );
    close.send(()).unwrap();
    assert!(matches!(sending.join().unwrap(), Err(Failure::Declined)));
}

// ---- replies with a meaning of their own --------------------------------

use super::testing::{Scripted, os};
use op_proto::os_code;

#[test]
fn the_not_yet_texts_are_the_helpers_own() {
    assert_eq!(NOT_YET, op_helper::handler::NOT_YET);
    assert_eq!(UNDO_NOT_YET, op_helper::handler::UNDO_NOT_YET);
}

/// Version 5: the record an error names decides whether anything changed.
/// Aborted, or no record, is a plain refusal whatever the code; an unknown
/// record keeps the code's own meaning.
#[test]
fn the_record_an_error_names_decides_its_settle() {
    use op_proto::WriteRecord;
    let unknown = WriteRecord::Unknown { journal_id: 3 };
    for (code, want) in [
        (os_code::UNCONFIRMED, Settle::Unconfirmed),
        (os_code::ROLLBACK_FAILED, Settle::RollbackFailed),
        (os_code::RESTART_REQUIRED, Settle::RestartRequired),
        (5, Settle::Failed),
    ] {
        let named = |record| Failure::Refused(HelperError::Os { code, record });
        assert_eq!(named(unknown).settle(), want, "{code}");
        for nothing in [
            WriteRecord::Aborted { journal_id: 3 },
            WriteRecord::NotRecorded,
        ] {
            let f = named(nothing);
            assert_eq!(f.settle(), Settle::Refused, "{code} {nothing:?}");
            let m = f.message();
            assert!(
                m.contains(&format!("error {code}")) && m.contains("nothing was changed"),
                "{m}"
            );
        }
    }
    let timed_out = |record| {
        Failure::Refused(HelperError::TimedOut {
            last_seen: op_proto::Snapshot::Enabled(true),
            record,
        })
    };
    assert_eq!(timed_out(unknown).settle(), Settle::Unconfirmed);
    assert_eq!(
        timed_out(WriteRecord::Aborted { journal_id: 3 }).settle(),
        Settle::Refused
    );
    let journal = |record| Failure::Refused(HelperError::JournalUnavailable { record });
    assert_eq!(journal(unknown).settle(), Settle::Unconfirmed);
    assert!(
        journal(unknown)
            .message()
            .contains("could not be confirmed")
    );
    assert_eq!(journal(WriteRecord::NotRecorded).settle(), Settle::Refused);
    assert!(
        journal(WriteRecord::NotRecorded)
            .message()
            .contains("nothing was changed")
    );
    // A lost helper names no record: it may have changed.
    assert_eq!(Failure::Lost.settle(), Settle::Unconfirmed);
}

#[test]
fn each_reply_kind_settles_and_reads_truthfully() {
    let refused = |e| Failure::Refused(e);
    let cases = [
        (
            refused(os(os_code::UNCONFIRMED)),
            Settle::Unconfirmed,
            "could not be confirmed",
        ),
        (
            refused(os(os_code::ROLLBACK_FAILED)),
            Settle::RollbackFailed,
            "could not be put back",
        ),
        (
            refused(os(os_code::RESTART_REQUIRED)),
            Settle::RestartRequired,
            "after a restart",
        ),
        (refused(os(5)), Settle::Failed, "may have been made in part"),
        (Failure::Lost, Settle::Unconfirmed, "may or may not"),
        (
            refused(HelperError::TimedOut {
                last_seen: op_proto::Snapshot::Enabled(true),
                record: op_proto::WriteRecord::Unknown { journal_id: 7 },
            }),
            Settle::Unconfirmed,
            "may still finish",
        ),
        (
            refused(HelperError::policy("the service is protected by Windows")),
            Settle::Refused,
            "The service is protected by Windows.",
        ),
        (
            refused(HelperError::policy(NOT_YET)),
            Settle::NotYet,
            "Not undone yet: that change",
        ),
        (
            refused(HelperError::policy(UNDO_NOT_YET)),
            Settle::NotYet,
            "Not undone yet: an earlier undo",
        ),
        (Failure::Declined, Settle::Refused, "declined"),
    ];
    for (f, settle, text) in cases {
        assert_eq!(f.settle(), settle, "{f:?}");
        assert!(f.message().contains(text), "{f:?}: {}", f.message());
    }
    // None of the "may have landed" answers claims that nothing changed.
    for code in [
        os_code::UNCONFIRMED,
        os_code::ROLLBACK_FAILED,
        os_code::RESTART_REQUIRED,
    ] {
        let m = refused(os(code)).message();
        assert!(!m.contains("nothing was changed"), "{m}");
        assert!(refused(os(code)).settle().may_have_changed());
    }
    // The reason is shown as the helper gave it.
    assert_eq!(
        refused(HelperError::policy("Refused: already stopped.")).message(),
        "Refused: already stopped."
    );
}

#[test]
fn a_change_that_may_still_land_is_not_put_back() {
    // Two parts: the first applies, the second is unconfirmed. Putting the
    // first back would write on top of an outcome nobody knows yet.
    let h = Scripted::new(|_| Ok(Reply::Done));
    let script = h.clone();
    h.answer(move |r| match r {
        Request::SetHibernation { .. } => Ok(script.applied()),
        _ => Err(os(os_code::UNCONFIRMED)),
    });
    let session = h.session();
    let (r, receipt) = capture_write(|| -> Result<(), Failure> {
        session.send(hibernate(false, true))?;
        session.send(Request::SetFastStartup {
            enabled: false,
            expected_current: true,
        })?;
        Ok(())
    });
    assert!(r.is_err());
    assert_eq!(receipt.settle(), Some(Settle::Unconfirmed));
    assert!(receipt.may_have_changed());
    assert!(
        !h.requests()
            .iter()
            .any(|r| matches!(r, Request::UndoMachineChange { .. })),
        "nothing put back: {:?}",
        h.requests()
    );

    // A plain refusal still puts the first part back.
    let h2 = Scripted::new(|_| Ok(Reply::Done));
    let script = h2.clone();
    h2.answer(move |r| match r {
        Request::SetHibernation { .. } => Ok(script.applied()),
        Request::UndoMachineChange { .. } => Ok(Reply::Done),
        _ => Err(HelperError::policy("no")),
    });
    let session = h2.session();
    let (_, receipt) = capture_write(|| -> Result<(), Failure> {
        session.send(hibernate(false, true))?;
        session.send(Request::SetFastStartup {
            enabled: false,
            expected_current: true,
        })?;
        Ok(())
    });
    assert_eq!(receipt.settle(), Some(Settle::Refused));
    assert!(
        h2.requests()
            .iter()
            .any(|r| matches!(r, Request::UndoMachineChange { journal_id: 1 }))
    );
}

#[test]
fn a_later_refusal_does_not_hide_an_unconfirmed_change() {
    let h = Scripted::new(|r| match r {
        Request::SetHibernation { .. } => Err(os(os_code::UNCONFIRMED)),
        _ => Err(HelperError::policy("no")),
    });
    let session = h.session();
    let (_, receipt) = capture(|| {
        let _ = session.send(hibernate(false, true));
        let _ = session.send(Request::SetFastStartup {
            enabled: false,
            expected_current: true,
        });
    });
    assert_eq!(receipt.settle(), Some(Settle::Unconfirmed));
}

#[test]
fn every_reason_is_fixed_words() {
    for u in [
        Unavailable::NotPermitted,
        Unavailable::NoHelperProgram,
        Unavailable::NotProtected,
    ] {
        assert!(!u.reason().contains('\\') && !u.reason().is_empty());
    }
}

#[test]
fn the_already_done_texts_are_the_helpers_own() {
    use op_proto::refusal::{ALREADY_UNDONE, NOT_UNDONE};
    let refused = |reason: &str| Err(Failure::Refused(HelperError::policy(reason)));
    let h = InProcess::new(machine());
    let s = h.session();
    let id = applied(s.send(hibernate(false, true)));
    let undo = Request::UndoMachineChange { journal_id: id };
    let redo = Request::RedoMachineChange { journal_id: id };
    assert_eq!(s.send(redo.clone()), refused(NOT_UNDONE), "in effect");
    assert!(matches!(s.send(undo.clone()), Ok(Reply::Undone { .. })));
    assert_eq!(s.send(undo), refused(ALREADY_UNDONE));
    assert!(matches!(s.send(redo.clone()), Ok(Reply::Undone { .. })));
    assert_eq!(s.send(redo), refused(NOT_UNDONE), "redone");
}

#[test]
fn an_undo_whose_helper_record_is_gone_says_the_setting_may_still_be_changed() {
    let h = InProcess::new(machine());
    let s = h.session();
    let f = s
        .send(Request::UndoMachineChange { journal_id: 4242 })
        .unwrap_err();
    let m = f.message();
    assert!(m.starts_with(RECORD_GONE), "{m}");
    assert!(m.ends_with(NO_LONGER_EXISTS), "{m}");
}

/// History's Undo and Redo of a helper-made change, against a scripted
/// helper: answers that may have changed leave a truthful pending entry,
/// and the next press settles it from the helper's answer.
mod undo_settles {
    use super::*;
    use crate::helper::testing::{Scripted, os};
    use crate::state::{
        GlobalState, Services, record_change_ids, redo_change, shown_toasts, undo_change,
    };
    use crate::test_support::setup;
    use gpui::TestAppContext;
    use op_core::{ChangeId, ChangeOp, NewChange, Scope, Value};
    use op_journal::{EntryStatus, Failure as JFailure, JournalEntry, TransitionKind};
    use op_proto::refusal::{ALREADY_UNDONE, NOT_UNDONE};
    use op_proto::{Snapshot, os_code};

    fn with_entry(ids: &[u64]) -> (Scripted, TestAppContext) {
        let (cx, _) = setup("undo-settles", None, None);
        let h = Scripted::new(|_| Err(HelperError::policy("not scripted")));
        let session = h.session();
        cx.update(|cx| cx.global_mut::<Services>().helper = session);
        let op = ChangeOp {
            area: "system.power".into(),
            key: "hibernate".into(),
            scope: Scope::Machine,
            before: Value::Bool(true),
            after: Value::Bool(false),
        };
        cx.update(|cx| {
            record_change_ids(
                NewChange::reversible("Hibernate turned off", vec![op]),
                ids,
                cx,
            )
        });
        cx.run_until_parked();
        (h, cx)
    }

    fn entry(cx: &mut TestAppContext) -> JournalEntry {
        cx.update(|cx| {
            let j = cx.global::<Services>().journal.clone();
            j.lock().unwrap().entry(ChangeId(1)).unwrap()
        })
    }

    fn last_message(e: &JournalEntry) -> String {
        match &e.history.last().unwrap().kind {
            TransitionKind::UndoFailed { failure } | TransitionKind::RedoFailed { failure } => {
                match failure {
                    JFailure::Apply { message, .. } => message.clone(),
                    other => format!("{other:?}"),
                }
            }
            other => format!("{other:?}"),
        }
    }

    fn last_toast(cx: &mut TestAppContext) -> String {
        cx.update(|cx| shown_toasts(cx).last().cloned().unwrap_or_default())
    }

    fn press(cx: &mut TestAppContext, redo: bool) {
        cx.update(|cx| {
            if redo {
                redo_change(ChangeId(1), cx)
            } else {
                undo_change(ChangeId(1), cx)
            }
        });
        cx.run_until_parked();
    }

    // ---- notes after the helper's reconcile and lost records

    #[test]
    fn an_undo_that_never_landed_can_be_dismissed_while_it_waits() {
        use crate::helper::testing::history_rows;
        let (h, mut cx) = with_entry(&[1]);
        h.answer(|_| Err(HelperError::policy(crate::helper::UNDO_NOT_YET)));
        press(&mut cx, false);
        assert_eq!(entry(&mut cx).status, EntryStatus::Applied);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && row.can_dismiss, "{row:?}");
        let note = row.note.unwrap();
        assert!(
            note.starts_with("Not undone yet: an earlier undo"),
            "{note}"
        );
        assert!(note.contains("still reads as changed"), "{note}");
        assert!(note.contains("not sent again"), "{note}");
        // A press asks again (the helper settles it from what is live).
        press(&mut cx, false);
        assert_eq!(h.requests().len(), 2);
    }

    #[test]
    fn an_undo_that_never_landed_on_one_of_two_parts_is_not_dismissed() {
        use crate::helper::testing::{RECORD, history_rows};
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|_| Err(HelperError::policy(crate::helper::UNDO_NOT_YET)));
        press(&mut cx, false);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && !row.can_dismiss, "{row:?}");
    }

    #[test]
    fn a_lost_helper_record_is_dismissed_with_a_note_that_it_may_still_be_changed() {
        use crate::helper::testing::history_rows;
        let (h, mut cx) = with_entry(&[1]);
        h.answer(|_| Err(HelperError::not_found("journal entry")));
        press(&mut cx, false);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && row.can_dismiss, "{row:?}");
        let note = row.note.unwrap();
        assert!(
            note.starts_with("Nothing to undo while it is missing:"),
            "{note}"
        );
        assert!(note.contains("may still be as changed"), "{note}");
    }

    #[test]
    fn a_lost_record_beside_a_lost_target_is_the_one_said() {
        use crate::helper::testing::{RECORD, history_rows};
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::not_found("adapter"))
            }
            _ => Err(HelperError::not_found("journal entry")),
        });
        press(&mut cx, false);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_dismiss, "{row:?}");
        assert!(row.note.unwrap().contains("may still be as changed"));
    }

    #[test]
    fn not_yet_beside_a_gone_part_claims_nothing_about_the_other_part() {
        use crate::helper::testing::{RECORD, history_rows};
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::not_found("adapter"))
            }
            _ => Err(HelperError::policy(crate::helper::NOT_YET)),
        });
        press(&mut cx, false);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && !row.can_dismiss, "{row:?}");
        let note = row.note.unwrap();
        assert!(note.starts_with("Not taken effect: one part"), "{note}");
        assert!(!note.contains("in effect"), "{note}");
        assert!(!note.contains("all of it"), "{note}");
    }

    #[test]
    fn a_part_an_earlier_undo_reached_is_said_when_another_part_fails() {
        use crate::helper::testing::{RECORD, history_rows};
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::policy(ALREADY_UNDONE))
            }
            _ => Err(HelperError::policy("the service is protected by Windows")),
        });
        press(&mut cx, false);
        let t = last_toast(&mut cx);
        assert!(t.contains(crate::helper::EARLIER_UNDO_STAYS), "{t}");
        assert!(last_message(&entry(&mut cx)).contains(crate::helper::EARLIER_UNDO_STAYS));
        let note = history_rows(&mut cx)[0].note.clone().unwrap();
        assert!(note.contains("stays undone"), "{note}");
        // The same beside a part that has not shown yet (History's own note).
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::policy(ALREADY_UNDONE))
            }
            _ => Err(HelperError::policy(crate::helper::NOT_YET)),
        });
        press(&mut cx, false);
        let note = history_rows(&mut cx)[0].note.clone().unwrap();
        assert!(note.starts_with("Not taken effect: one part"), "{note}");
        assert!(note.contains("stays undone"), "{note}");
    }

    #[test]
    fn a_redo_says_a_part_an_earlier_redo_reached() {
        use crate::helper::testing::RECORD;
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            Request::RedoMachineChange { journal_id: 1 } => Err(HelperError::policy(NOT_UNDONE)),
            _ => Err(HelperError::policy("the service is protected by Windows")),
        });
        press(&mut cx, false);
        press(&mut cx, true);
        let t = last_toast(&mut cx);
        assert!(t.contains(crate::helper::EARLIER_REDO_STAYS), "{t}");
    }

    // ---- entries of two parts (A3, A4): the confirmed part 1, then RECORD

    #[test]
    fn a_redo_over_a_part_that_never_took_effect_redoes_the_others() {
        use crate::helper::testing::RECORD;
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id }
            | Request::RedoMachineChange { journal_id }
                if *journal_id == RECORD =>
            {
                Err(HelperError::policy(op_proto::refusal::NEVER_APPLIED))
            }
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            Request::RedoMachineChange { journal_id } => Ok(undone(*journal_id + 50)),
            _ => panic!("{r:?}"),
        });
        press(&mut cx, false);
        assert!(matches!(entry(&mut cx).status, EntryStatus::Undone { .. }));
        assert!(last_toast(&mut cx).contains("never taken effect"));
        press(&mut cx, true);
        assert!(
            h.requests()
                .contains(&Request::RedoMachineChange { journal_id: 1 }),
            "{:?}",
            h.requests()
        );
        assert_eq!(entry(&mut cx).status, EntryStatus::Applied, "redone");
        let t = last_toast(&mut cx);
        assert!(t.starts_with("Redone:"), "{t}");
    }

    #[test]
    fn an_entry_whose_parts_are_all_gone_can_be_dismissed() {
        use crate::helper::testing::history_rows;
        let (h, mut cx) = with_entry(&[1, crate::helper::testing::RECORD]);
        h.answer(|_| Err(HelperError::not_found("adapter")));
        press(&mut cx, false);
        let undos = h
            .requests()
            .iter()
            .filter(|r| matches!(r, Request::UndoMachineChange { .. }))
            .count();
        assert_eq!(undos, 2, "every part asked");
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && row.can_dismiss, "{row:?}");
        let note = row.note.unwrap();
        assert!(
            note.starts_with("Nothing to undo while it is missing:"),
            "{note}"
        );
    }

    #[test]
    fn a_part_gone_while_another_is_in_effect_is_not_dismissed() {
        use crate::helper::testing::{RECORD, history_rows};
        let (h, mut cx) = with_entry(&[1, RECORD]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id } if *journal_id == RECORD => {
                Err(HelperError::not_found("adapter"))
            }
            Request::UndoMachineChange { journal_id } => Ok(undone(*journal_id)),
            Request::RedoMachineChange { journal_id } => Ok(undone(*journal_id + 50)),
            _ => panic!("{r:?}"),
        });
        press(&mut cx, false);
        assert_eq!(
            h.requests().last(),
            Some(&Request::RedoMachineChange { journal_id: 1 }),
            "the part in effect is put back: all or nothing"
        );
        let t = last_toast(&mut cx);
        assert!(t.contains("Another part was still in effect"), "{t}");
        assert_eq!(entry(&mut cx).status, EntryStatus::Applied);
        let row = history_rows(&mut cx)[0].clone();
        assert!(row.can_undo && !row.can_dismiss, "{row:?}");
    }

    fn undone(undoes: u64) -> Reply {
        Reply::Undone {
            journal_id: 100 + undoes,
            undoes,
            before: Snapshot::Enabled(false),
            after: Snapshot::Enabled(true),
        }
    }

    fn undo_of(r: &Request) -> Option<u64> {
        match r {
            Request::UndoMachineChange { journal_id } => Some(*journal_id),
            _ => None,
        }
    }

    #[test]
    fn an_undo_that_needs_a_restart_is_pending_and_settles_when_it_has_landed() {
        let (h, mut cx) = with_entry(&[7]);
        h.answer(|_| Err(os(os_code::RESTART_REQUIRED)));
        let pages_before = cx.update(|cx| cx.global::<GlobalState>().0.read(cx).undo_count);
        press(&mut cx, false);
        let e = entry(&mut cx);
        assert_eq!(e.status, EntryStatus::Applied, "not undone yet");
        assert!(
            last_message(&e).contains("after a restart"),
            "{}",
            last_message(&e)
        );
        assert!(e.can_undo(), "pressing Undo again settles it");
        assert!(
            cx.update(|cx| cx.global::<GlobalState>().0.read(cx).undo_count) > pages_before,
            "open pages read the setting again"
        );

        // Before the restart, the helper will not repeat it.
        h.answer(|_| Err(HelperError::policy(UNDO_NOT_YET)));
        press(&mut cx, false);
        assert!(last_toast(&mut cx).starts_with("Not undone yet:"));
        assert_eq!(entry(&mut cx).status, EntryStatus::Applied);

        // After it: the helper says it is undone. Settled, and Redo offered.
        h.answer(|_| Err(HelperError::policy(ALREADY_UNDONE)));
        press(&mut cx, false);
        let e = entry(&mut cx);
        assert!(
            matches!(e.status, EntryStatus::Undone { .. }),
            "{:?}",
            e.status
        );
        assert!(e.can_redo());
        let t = last_toast(&mut cx);
        assert!(
            t.starts_with("Undone: Hibernate turned off") && t.contains("already"),
            "{t}"
        );

        // A redo that is not confirmed, then found in effect: Applied again.
        h.answer(|_| Err(os(os_code::UNCONFIRMED)));
        press(&mut cx, true);
        let e = entry(&mut cx);
        assert!(matches!(e.status, EntryStatus::Undone { .. }));
        assert!(last_message(&e).contains("could not be confirmed"));
        h.answer(|_| Err(HelperError::policy(NOT_UNDONE)));
        press(&mut cx, true);
        let e = entry(&mut cx);
        assert_eq!(e.status, EntryStatus::Applied);
        assert!(e.can_undo());
        assert!(h.requests().iter().all(|r| matches!(
            r,
            Request::UndoMachineChange { journal_id: 7 }
                | Request::RedoMachineChange { journal_id: 7 }
        )));
    }

    #[test]
    fn a_multi_part_undo_puts_nothing_back_on_top_of_an_unsettled_part() {
        let (h, mut cx) = with_entry(&[1, 2]);
        // Undone last part first: 2 lands, 1 is not confirmed.
        h.answer(|r| match undo_of(r) {
            Some(2) => Ok(undone(2)),
            _ => Err(os(os_code::UNCONFIRMED)),
        });
        press(&mut cx, false);
        assert!(
            !h.requests()
                .iter()
                .any(|r| matches!(r, Request::RedoMachineChange { .. })),
            "part 2 is not redone on top of part 1, which may still land: {:?}",
            h.requests()
        );
        let e = entry(&mut cx);
        assert_eq!(e.status, EntryStatus::Applied);
        assert!(last_message(&e).contains("could not be confirmed"));

        // The retry: part 2 is already undone, part 1 now goes through.
        h.answer(|r| match undo_of(r) {
            Some(2) => Err(HelperError::policy(ALREADY_UNDONE)),
            Some(1) => Ok(undone(1)),
            _ => Err(HelperError::policy("unexpected")),
        });
        press(&mut cx, false);
        assert!(matches!(entry(&mut cx).status, EntryStatus::Undone { .. }));
    }

    #[test]
    fn a_part_that_stays_undone_is_never_called_unchanged() {
        // The helper stops after part 2, and its replacement is declined.
        let (h, mut cx) = with_entry(&[1, 2]);
        let helper = h.clone();
        h.answer(move |_| {
            helper.stop_idle();
            helper.old_helper_running(false);
            helper.fail_next_launch(LaunchError::Declined);
            Ok(undone(2))
        });
        press(&mut cx, false);
        let said = last_toast(&mut cx);
        assert!(said.starts_with(status::HELPER_STOPPED), "{said}");
        assert!(said.ends_with(UNDONE_NOT_PUT_BACK), "{said}");
        assert!(!said.contains("Nothing was changed"), "{said}");
    }

    #[test]
    fn a_refusal_that_moved_nothing_still_puts_the_done_part_back() {
        let (h, mut cx) = with_entry(&[1, 2]);
        h.answer(|r| match r {
            Request::UndoMachineChange { journal_id: 2 } => Ok(undone(2)),
            Request::RedoMachineChange { journal_id: 2 } => Ok(undone(102)),
            _ => Err(HelperError::policy("that change is protected")),
        });
        press(&mut cx, false);
        assert!(
            h.requests()
                .iter()
                .any(|r| matches!(r, Request::RedoMachineChange { journal_id: 2 })),
            "all or nothing"
        );
        assert_eq!(entry(&mut cx).status, EntryStatus::Applied);
        assert_eq!(last_toast(&mut cx), "That change is protected.");
    }

    #[test]
    fn an_error_code_part_way_through_an_undo_is_not_put_back_either() {
        let (h, mut cx) = with_entry(&[1, 2]);
        h.answer(|r| match undo_of(r) {
            Some(2) => Ok(undone(2)),
            _ => Err(os(5)),
        });
        press(&mut cx, false);
        assert!(
            !h.requests()
                .iter()
                .any(|r| matches!(r, Request::RedoMachineChange { .. }))
        );
        assert!(last_toast(&mut cx).contains("may have been made in part"));
    }
}

mod lost_helper {
    use super::*;
    use crate::helper::testing::Scripted;

    #[test]
    fn an_idle_helper_found_stopped_sends_nothing_and_says_only_that() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        h.stop_idle();
        h.old_helper_running(false);
        let r = s.send(Request::FlushDnsCache);
        assert_eq!(r, Err(Failure::Unsent));
        assert_eq!(h.requests().len(), 1, "the second request was never sent");
        let f = r.unwrap_err();
        assert_eq!(
            f.message(),
            "The administrator helper stopped. The next administrator change asks for \
             permission again. Nothing was changed."
        );
        assert_eq!(f.settle(), Settle::Refused, "nothing changed");
        assert_eq!(s.admin_state(), AdminState::Stopped);
        assert_eq!(h.launches(), 1, "nothing starts on its own");
        // The next change asks for permission again: one new launch.
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn a_stopped_helper_raises_no_second_prompt_within_one_write() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        h.stop_idle();
        h.old_helper_running(false);
        let ((a, b), receipt) = capture(|| {
            (
                s.send(Request::FlushDnsCache),
                s.send(Request::FlushDnsCache),
            )
        });
        assert_eq!((a, b), (Err(Failure::Unsent), Err(Failure::Withheld)));
        assert_eq!(h.launches(), 1, "no new helper for the second half");
        assert_eq!(receipt.failure, Some(Failure::Unsent));
        assert_eq!(receipt.message_or(String::new), Failure::Unsent.message());
        assert!(!receipt.may_have_changed());
    }

    #[test]
    fn a_part_already_made_keeps_the_cautious_sentence() {
        // Journalled, or not (`Done` leaves no id): either way a part of
        // the write went through before the helper was found gone.
        for journalled in [true, false] {
            let h = Scripted::new(|_| Ok(Reply::Done));
            if journalled {
                let made = h.applied();
                h.answer(move |_| Ok(made.clone()));
            }
            let s = h.session();
            let ((a, b), receipt) = capture(|| {
                let a = s.send(Request::FlushDnsCache);
                h.stop_idle();
                (a, s.send(Request::FlushDnsCache))
            });
            assert!(a.is_ok());
            assert_eq!(b, Err(Failure::Lost), "journalled: {journalled}");
            assert!(receipt.may_have_changed());
            assert!(receipt.message_or(String::new).contains("may or may not"));
        }
    }

    #[test]
    fn no_new_helper_while_the_lost_one_still_runs() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.lose_next();
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::Lost));
        assert_eq!(h.launches(), 1);
        // Still inside a Windows call: refused, no launch, no prompt.
        h.old_helper_running(true);
        let r = s.send(Request::FlushDnsCache);
        assert_eq!(r, Err(Failure::StillFinishing));
        assert_eq!(h.launches(), 1, "no second prompt");
        let m = Failure::StillFinishing.message();
        assert!(
            m.contains("still running") && m.contains("nothing was changed"),
            "{m}"
        );
        assert!(!m.contains("finishing"), "only that it runs is known: {m}");
        // Once it has exited, a new one starts.
        h.old_helper_running(false);
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn a_lost_helper_that_exits_within_the_wait_lets_the_launch_go_ahead() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.lose_next();
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::Lost));
        h.old_helper_exits_after(Some(LEFT_HELPER_WAIT / 2));
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.waits(), [LEFT_HELPER_WAIT], "one wait, the full limit");
        assert_eq!(h.launches(), 2);
        // Gone now: the next request neither waits nor launches.
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.waits().len(), 1);
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn a_lost_helper_that_outlasts_the_wait_is_waited_for_again_next_time() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.lose_next();
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::Lost));
        // It exits after one and a half waits.
        h.old_helper_exits_after(Some(LEFT_HELPER_WAIT + LEFT_HELPER_WAIT / 2));
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::StillFinishing));
        assert_eq!(h.launches(), 1, "refused: no launch, no prompt");
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.waits(), [LEFT_HELPER_WAIT, LEFT_HELPER_WAIT]);
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn a_failed_start_whose_helper_still_runs_raises_no_second_prompt() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch_leaving(LaunchError::Failed("x".into()), None);
        assert_eq!(
            s.send(Request::FlushDnsCache),
            Err(Failure::StartFailed("x".into()))
        );
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::StillFinishing));
        assert_eq!(h.launches(), 1, "refused: no launch, no prompt");
        assert_eq!(h.waits(), [LEFT_HELPER_WAIT]);
        // Once it has gone, the next request launches.
        h.old_helper_running(false);
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn a_failed_start_whose_helper_has_exited_is_not_waited_for() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch_leaving(LaunchError::JournalInUse, Some(Duration::ZERO));
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::JournalInUse));
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
        assert!(h.waits().is_empty(), "{:?}", h.waits());
    }

    #[test]
    fn a_failed_start_before_any_helper_process_launches_again() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch(LaunchError::Declined);
        assert_eq!(s.send(Request::FlushDnsCache), Err(Failure::Declined));
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
        assert!(h.waits().is_empty());
    }

    #[test]
    fn a_change_log_in_use_is_said_in_words() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch(LaunchError::JournalInUse);
        let r = s.send(Request::FlushDnsCache);
        assert_eq!(r, Err(Failure::JournalInUse));
        let m = r.unwrap_err().message();
        assert!(m.contains("change log is in use") && m.contains("nothing was changed"));
        assert!(
            m.contains("restarting Windows") && !m.contains("reopen"),
            "{m}"
        );
        assert!(!m.contains("JournalInUse"), "{m}");
        // Not sticky: the next request launches again.
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
    }

    /// The crash policy: after the helper stops unexpectedly the app says
    /// so, and one new UAC prompt appears only when the owner next makes an
    /// administrator change; nothing is launched on its own.
    ///
    /// Accepted as it is: a helper that dies while idle is noticed only by
    /// the next change. That change goes to the dead connection and is
    /// reported as stopped (no prompt); the change after it raises the one
    /// new prompt.
    #[test]
    fn a_stopped_helper_is_started_again_only_by_the_next_change() {
        use crate::logger::{Event, take_captured};
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        h.lose_next();
        let lost = s.send(Request::FlushDnsCache).unwrap_err();
        assert_eq!(lost, Failure::Lost);
        assert!(lost.message().ends_with(AGAIN_PROMPT), "{}", lost.message());
        // Between the loss and the next change: nothing launches, whatever
        // the app asks.
        assert!(s.can_launch());
        assert_eq!(h.launches(), 1, "no launch on its own");
        h.old_helper_running(false);
        take_captured();
        // The next change: exactly one launch (one prompt).
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
        assert_eq!(
            take_captured(),
            [
                Event::HelperExited { code: None },
                Event::HelperStarting,
                Event::HelperStarted
            ]
        );
        assert_eq!(s.send(Request::FlushDnsCache), Ok(Reply::Done));
        assert_eq!(h.launches(), 2);
    }

    #[test]
    fn the_log_holds_no_request_values_names_or_paths() {
        use crate::logger::{Event, take_captured};
        use op_proto::types::{
            AdapterGuid, DnsConfig, DnsServer, Guid, IpFamily, ServiceName, StartType,
            WlanProfileName,
        };
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        take_captured();
        s.check();
        let requests = [
            Request::SetServiceStartType {
                service: ServiceName("InventedSvc7731".into()),
                start_type: StartType::Manual,
                expected_current: StartType::Automatic,
            },
            Request::SetDnsServers {
                adapter: AdapterGuid(Guid([0x5c; 16])),
                family: IpFamily::V4,
                servers: vec![DnsServer::plain("203.0.113.77".parse().unwrap())],
                expected_current: DnsConfig { servers: vec![] },
            },
            Request::DeleteWlanProfile {
                interface: Guid([0x6d; 16]),
                profile: WlanProfileName("InventedWifi-Lark".into()),
                expected_profile_digest: [3; 32],
            },
        ];
        for r in requests.iter().cloned() {
            let _ = s.send(r);
        }
        h.lose_next();
        let _ = s.send(requests[0].clone());
        let _ = s.send(requests[1].clone());
        h.old_helper_running(false);
        h.fail_next_launch_leaving(
            LaunchError::Failed(r"Invented sentence C:\Users\Invented".into()),
            None,
        );
        let _ = s.send(requests[2].clone());
        let _ = s.send(requests[2].clone());
        h.old_helper_running(false);
        let _ = s.send(requests[0].clone());
        s.shutdown();
        let events = take_captured();
        for want in [
            Event::HelperAvailability(None),
            Event::ProgramFolder { protected: true },
            Event::HelperStarted,
            Event::HelperLost,
            Event::HelperStillRunning,
            Event::HelperShutdownSent,
        ] {
            assert!(events.contains(&want), "{want:?} missing: {events:?}");
        }
        // Through the file, as the app writes it.
        let dir =
            std::env::temp_dir().join(format!("oxidepanel-log-forbidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for e in &events {
            crate::logger::append(&dir, &e.text()).unwrap();
        }
        let text = std::fs::read_to_string(dir.join(crate::logger::FILE)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(text.lines().count(), events.len());
        for forbidden in [
            "InventedSvc7731",
            "203.0.113",
            "InventedWifi",
            "Lark",
            "Invented",
            "5c5c",
            "6d6d",
            "Users",
            ":\\",
            "Manual",
            "Automatic",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} in the log:\n{text}");
        }
    }

    #[test]
    fn availability_never_waits_for_the_folder_check() {
        use crate::logger::{Event, take_captured};
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotProtected));
        let release = h.hold_check();
        let s = h.session();
        let checking = {
            let s = s.clone();
            std::thread::spawn(move || {
                let r = s.check();
                (r, take_captured())
            })
        };
        // The check is held (a slow disk): asking now does not wait, and the
        // quick answer (no folder check) comes back.
        let start = std::time::Instant::now();
        assert!(s.can_launch());
        assert!(s.unavailable().is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        let ((why, fresh), events) = checking.join().unwrap();
        assert_eq!((why, fresh), (Some(Unavailable::NotProtected), true));
        assert!(events.contains(&Event::ProgramFolder { protected: false }));
        assert!(!s.can_launch(), "the checked answer once known");
        assert_eq!(s.check(), (Some(Unavailable::NotProtected), false));
    }

    #[test]
    fn the_windows_are_drawn_again_once_when_the_check_answers() {
        use crate::state::AvailabilityRefreshes;
        let (mut cx, _) = crate::test_support::setup("refresh", None, None);
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotProtected));
        let s = h.session();
        assert!(s.can_launch(), "before the check: the quick answer");
        let refreshes = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| cx.try_global::<AvailabilityRefreshes>().map_or(0, |r| r.0))
        };
        // The setup asks the process-wide session, which answers "fresh" to
        // whichever test comes first: not counted here.
        cx.run_until_parked();
        let before = refreshes(&mut cx);
        cx.update(|cx| crate::state::warm_helper(s.clone(), cx));
        cx.run_until_parked();
        assert!(!s.can_launch());
        assert_eq!(refreshes(&mut cx), before + 1);
        // Asked again: answered already, no second refresh.
        cx.update(|cx| crate::state::warm_helper(s.clone(), cx));
        cx.run_until_parked();
        assert_eq!(refreshes(&mut cx), before + 1);
    }

    #[test]
    fn a_copy_outside_a_protected_folder_says_so_on_its_pages_not_in_a_toast() {
        let (mut cx, _) = crate::test_support::setup("not-protected", None, None);
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotProtected));
        let s = h.session();
        cx.update(|cx| crate::state::warm_helper(s.clone(), cx));
        cx.run_until_parked();
        assert!(!s.can_launch(), "admin controls show as unavailable");
        assert_eq!(s.unavailable(), Some(Unavailable::NotProtected));
        // The banner says it on the pages that need it: no toast repeats it.
        assert_eq!(s.admin_status().note, Some(NOT_PROTECTED));
        assert_eq!(crate::helper::testing::newest_toast(&mut cx), "");
        assert_eq!(h.launches(), 0);
    }

    #[test]
    fn a_development_build_is_not_announced() {
        let (mut cx, _) = crate::test_support::setup("not-permitted", None, None);
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotPermitted));
        let s = h.session();
        cx.update(|cx| crate::state::warm_helper(s.clone(), cx));
        cx.run_until_parked();
        assert!(!s.can_launch());
        assert_eq!(crate::helper::testing::newest_toast(&mut cx), "");
    }

    #[test]
    fn the_start_check_is_made_off_the_ui_thread_at_start() {
        let (cx, _) = crate::test_support::setup("warm-helper", None, None);
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        assert!(!s.availability_known());
        cx.update(|cx| crate::state::warm_helper(s.clone(), cx));
        assert!(!s.availability_known(), "not on the UI thread");
        cx.run_until_parked();
        assert!(s.availability_known());
        assert_eq!(h.launches(), 0, "never launches");
    }
}

/// What pages say about administrator changes, state by state, through the
/// fakes ([`AdminState`], [`HelperSession::admin_status`]).
mod admin_status {
    use super::*;
    use crate::helper::status::{
        DEV_BUILD_OFF, FIRST_ASKS, HELPER_STOPPED, NEEDS_ADMIN, NO_HELPER_PROGRAM, OTHER_VERSION,
    };
    use crate::helper::testing::Scripted;

    #[test]
    fn a_copy_that_can_start_it_says_the_first_change_asks_once() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        s.check();
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::NotAsked);
        assert!(st.usable && st.label.is_none());
        assert_eq!(st.note, Some(FIRST_ASKS));
        assert_eq!(h.launches(), 0, "asking for the status starts nothing");
    }

    #[test]
    fn a_running_helper_needs_no_sentence() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        s.check();
        assert_eq!(s.send(hibernate(false, true)), Ok(Reply::Done));
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::Running);
        assert!(st.usable);
        assert_eq!((st.note, st.label), (None, None));
    }

    #[test]
    fn a_stopped_helper_says_so_and_that_the_next_change_asks_again() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.lose_next();
        assert_eq!(s.send(hibernate(false, true)), Err(Failure::Lost));
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::Stopped);
        assert!(st.usable, "the next change may start it again");
        assert_eq!(st.note, Some(HELPER_STOPPED));
        assert!(HELPER_STOPPED.ends_with(AGAIN_PROMPT));
        assert_eq!(h.launches(), 1, "nothing started on its own");
        // While the lost process still runs, a change is refused without a
        // start: still "stopped".
        assert_eq!(s.send(hibernate(false, true)), Err(Failure::StillFinishing));
        assert_eq!(s.admin_state(), AdminState::Stopped);
        // Once it has exited, the next change starts one: running, no sentence.
        h.old_helper_exits_after(Some(Duration::ZERO));
        assert_eq!(s.send(hibernate(false, true)), Ok(Reply::Done));
        assert_eq!(s.admin_state(), AdminState::Running);
    }

    #[test]
    fn a_launch_refused_before_the_prompt_turns_the_controls_off() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        assert_eq!(s.check(), (None, true), "the start-up check found it fine");
        // The folder changed since: the launch refuses before any prompt.
        h.set_unavailable(Some(Unavailable::NotProtected));
        h.fail_next_launch(LaunchError::NotAllowed(NOT_PROTECTED.into()));
        assert!(matches!(
            s.send(hibernate(false, true)),
            Err(Failure::NotAllowed(_))
        ));
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::Off(Unavailable::NotProtected));
        assert!(!st.usable && !s.can_launch());
        assert_eq!(st.note, Some(NOT_PROTECTED));
    }

    #[test]
    fn a_refusal_the_launcher_cannot_explain_changes_nothing() {
        // The test session's launcher refuses every launch and says the
        // helper could start: one test's refusal must not turn every other
        // page's controls off.
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch(LaunchError::NotAllowed("a test said so.".into()));
        assert!(s.send(hibernate(false, true)).is_err());
        assert_eq!(s.admin_state(), AdminState::NotAsked);
        assert!(s.can_launch());
    }

    #[test]
    fn a_declined_prompt_says_the_next_change_asks_again() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let s = h.session();
        h.fail_next_launch(LaunchError::Declined);
        assert_eq!(s.send(hibernate(false, true)), Err(Failure::Declined));
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::NotStarted);
        assert!(st.usable);
        assert_eq!(st.note, Some(AGAIN_PROMPT));
    }

    #[test]
    fn an_unprotected_copy_shows_the_installed_version_sentence() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotProtected));
        let s = h.session();
        assert_eq!(s.admin_state(), AdminState::NotAsked, "before the check");
        s.check();
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::Off(Unavailable::NotProtected));
        assert!(!st.usable);
        assert_eq!(st.note, Some(NOT_PROTECTED));
        assert_eq!(st.label, Some("Needs the installed version"));
        assert!(!s.can_launch());
    }

    #[test]
    fn a_development_build_says_changes_are_switched_off() {
        // Before the check answers, the quick answer already knows.
        let h = InProcess::new(machine());
        h.set(|o| o.not_allowed = true);
        let s = h.session();
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::Off(Unavailable::NotPermitted));
        assert!(!st.usable);
        assert_eq!(st.note, Some(DEV_BUILD_OFF));
        assert_eq!(st.label, Some("Off in this build"));
        // And after it.
        s.check();
        assert_eq!(s.admin_status(), st);
    }

    #[test]
    fn a_missing_helper_program_and_another_version_are_said_plainly() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NoHelperProgram));
        let s = h.session();
        s.check();
        let st = s.admin_status();
        assert!(!st.usable);
        assert_eq!(st.note, Some(NO_HELPER_PROGRAM));

        let h = Scripted::new(|_| Ok(Reply::Done));
        h.fail_next_launch(LaunchError::VersionMismatch {
            helper_version: PROTOCOL_VERSION + 1,
        });
        let s = h.session();
        assert!(s.send(hibernate(false, true)).is_err());
        let st = s.admin_status();
        assert_eq!(st.state, AdminState::OtherVersion);
        assert!(!st.usable && !s.can_launch());
        assert_eq!(st.note, Some(OTHER_VERSION));
    }

    #[test]
    fn every_unusable_state_has_a_label_and_a_sentence() {
        let states = [
            AdminState::NotAsked,
            AdminState::NotStarted,
            AdminState::Running,
            AdminState::Stopped,
            AdminState::OtherVersion,
            AdminState::Off(Unavailable::NotPermitted),
            AdminState::Off(Unavailable::NotProtected),
            AdminState::Off(Unavailable::NoHelperProgram),
        ];
        for st in states.map(AdminState::status) {
            assert_eq!(st.label.is_some(), !st.usable, "{st:?}");
            if !st.usable {
                assert!(st.note.is_some(), "{st:?}");
            }
            for text in st.note.into_iter().chain(st.label) {
                assert!(!text.contains("not running yet") && !text.contains("will be refused"));
            }
        }
    }

    #[test]
    fn a_backend_that_says_no_narrows_a_usable_status() {
        let usable = AdminState::NotAsked.status();
        let narrowed = usable.narrowed(false);
        assert!(!narrowed.usable);
        assert_eq!((narrowed.note, narrowed.label), (None, Some(NEEDS_ADMIN)));
        assert_eq!(usable.narrowed(true), usable);
        let off = AdminState::Off(Unavailable::NotProtected).status();
        assert_eq!(off.narrowed(false), off, "the session's reason is kept");
    }

    #[test]
    fn pages_read_the_session_the_app_holds() {
        let (cx, _) = crate::test_support::setup("admin-status", None, None);
        let h = Scripted::new(|_| Ok(Reply::Done));
        h.set_unavailable(Some(Unavailable::NotProtected));
        let s = h.session();
        s.check();
        cx.update(|cx| cx.global_mut::<crate::state::Services>().helper = s);
        let st = cx.update(|cx| crate::helper::admin_status(cx));
        assert_eq!(st.note, Some(NOT_PROTECTED));
        assert!(!st.usable);
    }

    #[test]
    fn asking_never_waits_for_a_prompt_or_the_disk() {
        let h = Scripted::new(|_| Ok(Reply::Done));
        let release = h.hold_check();
        let s = h.session();
        let checking = {
            let s = s.clone();
            std::thread::spawn(move || s.check())
        };
        let start = std::time::Instant::now();
        assert_eq!(s.admin_state(), AdminState::NotAsked);
        assert!(start.elapsed() < Duration::from_secs(1));
        release.send(()).unwrap();
        checking.join().unwrap();
    }
}
