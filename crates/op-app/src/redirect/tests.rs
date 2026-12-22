//! The redirect's app side against fakes. No test writes the registry or
//! starts anything; the live tests only read.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use op_core::{ChangeApplier, NewChange, Value};
use op_proto::{DebuggerValue, IfeoView, RedirectState, RedirectStatus, Reply, Request, StubState};

use super::cpl::{
    self, CPL_NOT_OURS, CPL_STALE, Command, CplApplier, CplKind, CplRead, FakeCpl, NO_UNDO,
    STUB_MISSING, STUB_UNPROTECTED, SwitchError,
};
use super::ifeo::{FakeIfeo, REG_SZ, RawView, View, ViewKind};
use super::machine::{self, ControlError, MachineLink, NEEDS_CPL};
use super::machine_log::{FakeMachineLog, Interrupted};
use super::status::{Kind, Snapshot, status, text};
use super::*;
use crate::helper::Failure;

const STUB: &str = r"C:\Program Files\OxidePanel\oxide-redirect.exe";
const OLD: &str = r"C:\Program Files (x86)\OxidePanel\oxide-redirect.exe";

thread_local! {
    static FAKES: RefCell<Option<Fakes>> = const { RefCell::new(None) };
    static DEV_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static COMING_SOON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes this thread's backend a development build's (refuses both
/// switches).
pub fn set_dev_build(dev: bool) {
    DEV_BUILD.with(|d| d.set(dev));
}

/// Makes this thread's backend one whose switches cannot be turned on yet.
pub fn set_coming_soon(soon: bool) {
    COMING_SOON.with(|d| d.set(soon));
}

type Fakes = (FakeCpl, FakeIfeo, FakeInstall, FakeMachineLog);

/// This thread's fakes: a clean HKCU, no IFEO key, the stub installed in
/// a protected folder, no machine journal.
pub fn fakes() -> Fakes {
    FAKES.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| {
                (
                    FakeCpl::default(),
                    FakeIfeo::default(),
                    FakeInstall::at(STUB, true),
                    FakeMachineLog::default(),
                )
            })
            .clone()
    })
}

pub fn current_backend() -> RedirectBackend {
    let (cpl, ifeo, install, log) = fakes();
    RedirectBackend {
        cpl: Arc::new(cpl),
        ifeo: Arc::new(ifeo),
        install: Arc::new(install),
        log: Arc::new(log),
        dev_build: DEV_BUILD.with(|d| d.get()),
        coming_soon: COMING_SOON.with(|d| d.get()),
    }
}

fn ours_cpl() -> String {
    cpl::command_for(STUB)
}

fn set_cpl(c: &FakeCpl, depth: u8, command: Option<Command>, extra: bool) {
    let mut s = c.state.lock().unwrap();
    s.depth = depth;
    s.command = command;
    s.command_extra = extra;
}

fn cpl_state(c: &FakeCpl) -> (u8, Option<Command>) {
    let s = c.state.lock().unwrap();
    (s.depth, s.command.clone())
}

fn writes(c: &FakeCpl) -> u32 {
    c.state.lock().unwrap().writes
}

fn sz(text: &str) -> (u32, Vec<u8>) {
    let mut b: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    b.extend([0, 0]);
    (REG_SZ, b)
}

fn view_with(text: &str) -> RawView {
    RawView {
        key_present: true,
        debugger: Some(sz(text)),
        foreign: false,
    }
}

/// Undoes a recorded change through the applier, as the journal does.
fn undo(change: &NewChange, applier: &mut dyn ChangeApplier) -> Result<(), op_core::ApplyError> {
    for op in change.ops.iter().rev() {
        applier.apply(&op.inverse())?;
    }
    Ok(())
}

fn redo(change: &NewChange, applier: &mut dyn ChangeApplier) -> Result<(), op_core::ApplyError> {
    for op in &change.ops {
        applier.apply(op)?;
    }
    Ok(())
}

fn applier(c: &FakeCpl, i: &FakeInstall) -> CplApplier {
    CplApplier {
        reg: Arc::new(c.clone()),
        install: Arc::new(i.clone()),
        dev_build: false,
    }
}

/// A development build sharing the installed copy's History can neither
/// undo nor redo the per-user switch: nothing is read or written.
#[test]
fn a_development_build_cannot_undo_or_redo_the_per_user_switch() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    let on = cpl::switch_on(&c, &i).unwrap().unwrap();
    let writes = || c.state.lock().unwrap().writes;
    let before = writes();
    let mut dev = CplApplier {
        dev_build: true,
        ..applier(&c, &i)
    };
    let refused = Err(op_core::ApplyError::Invalid(cpl::DEV_BUILD_UNDO.into()));
    assert_eq!(undo(&on, &mut dev), refused);
    assert_eq!(cpl_state(&c), (4, Some(Command::Text(ours_cpl()))));
    assert_eq!(writes(), before);
    undo(&on, &mut applier(&c, &i)).unwrap();
    let before = writes();
    assert_eq!(redo(&on, &mut dev), refused);
    assert_eq!(cpl_state(&c).1, None);
    assert_eq!(writes(), before);
}

/// Through `appliers()` and the journal file both copies share: a
/// development build's undo is refused, the entry stays applied, and the
/// installed copy can still undo it afterwards.
#[test]
fn a_refused_undo_leaves_the_entry_undoable_by_the_installed_copy() {
    use op_journal::{FileJournal, Journal, JournalConfig};
    let dir = std::env::temp_dir().join(format!(
        "oxidepanel-redirect-devundo-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (c, _, i, _) = fakes();
    let on = cpl::switch_on(&c, &i).unwrap().unwrap();
    let mut j = FileJournal::open(&dir, JournalConfig::default()).unwrap();
    let id = j.record(on).unwrap().id;
    let applier = |dev: bool| {
        set_dev_build(dev);
        let mut a = super::appliers();
        set_dev_build(false);
        a.pop().unwrap().1
    };
    let e = j.undo(id, applier(true).as_mut()).unwrap_err();
    // The toast: "Could not undo: " and the applier's own sentence.
    assert_eq!(
        crate::state::undo_error_message(false, &e),
        format!("Could not undo: {}.", cpl::DEV_BUILD_UNDO)
    );
    assert_eq!(cpl_state(&c).1, Some(Command::Text(ours_cpl())));
    j.undo(id, applier(false).as_mut()).unwrap();
    assert_eq!(cpl_state(&c).1, None);
    drop(j);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A History undo waits while a click is changing the verb, so the two
/// never interleave.
#[test]
fn a_click_and_a_history_undo_never_interleave() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    let on = cpl::switch_on(&c, &i).unwrap().unwrap();
    let held = cpl::changing();
    let undone = std::thread::spawn({
        let (c, i, on) = (c.clone(), i.clone(), on.clone());
        move || undo(&on, &mut applier(&c, &i))
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(
        !undone.is_finished(),
        "the undo ran while a change was under way"
    );
    assert_eq!(cpl_state(&c).1, Some(Command::Text(ours_cpl())));
    drop(held);
    undone.join().unwrap().unwrap();
    assert_eq!(cpl_state(&c).1, None);
}

// --- Switch A -------------------------------------------------------------

#[test]
fn cpl_on_off_undo_redo_restore_the_keys_exactly() {
    for depth in 0..=3u8 {
        let c = FakeCpl::default();
        let i = FakeInstall::at(STUB, true);
        set_cpl(&c, depth, None, false);
        // Keep the pre-existing keys non-empty only where a test says so.
        let on = cpl::switch_on(&c, &i).unwrap().unwrap();
        assert_eq!(cpl_state(&c), (4, Some(Command::Text(ours_cpl()))));
        let op = &on.ops[0];
        assert_eq!((op.area.as_str(), op.key.as_str()), (cpl::AREA, cpl::KEY));
        assert_eq!(op.scope, op_core::Scope::User);
        assert_eq!(op.before, Value::UInt(u64::from(depth)));
        // Already on: nothing written, nothing recorded.
        let before = writes(&c);
        assert_eq!(cpl::switch_on(&c, &i), Ok(None));
        assert_eq!(writes(&c), before);
        // Undo of the enable: our value and the keys it created go.
        let mut a = applier(&c, &i);
        undo(&on, &mut a).unwrap();
        assert_eq!(cpl_state(&c), (depth, None), "depth {depth}");
        // Redo puts it back.
        redo(&on, &mut a).unwrap();
        assert_eq!(cpl_state(&c), (4, Some(Command::Text(ours_cpl()))));
        // Switch off removes every empty key; undo of that puts ours back.
        let off = cpl::switch_off(&c, &i).unwrap().unwrap();
        assert_eq!(cpl_state(&c), (0, None));
        assert_eq!(off.ops[0].after, Value::UInt(0));
        undo(&off, &mut a).unwrap();
        assert_eq!(cpl_state(&c), (4, Some(Command::Text(ours_cpl()))));
        // Off twice: nothing.
        cpl::switch_off(&c, &i).unwrap();
        assert_eq!(cpl::switch_off(&c, &i), Ok(None));
    }
}

#[test]
fn cpl_off_keeps_keys_that_hold_something_else() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
    // `cplfile\shell` holds another verb.
    c.state.lock().unwrap().busy = vec![2];
    let off = cpl::switch_off(&c, &i).unwrap().unwrap();
    assert_eq!(cpl_state(&c), (2, None));
    assert_eq!(off.ops[0].after, Value::UInt(2));
}

#[test]
fn cpl_refusals_write_nothing() {
    // Someone else's verb, another type, or an extra value: left alone.
    for (cmd, extra) in [
        (
            Some(Command::Text(r#""C:\Tools\cpl.exe" "%1""#.into())),
            false,
        ),
        (Some(Command::OtherType), false),
        (Some(Command::Text(ours_cpl())), true),
        (None, true),
    ] {
        let c = FakeCpl::default();
        let i = FakeInstall::at(STUB, true);
        set_cpl(&c, 4, cmd.clone(), extra);
        assert_eq!(
            cpl::switch_on(&c, &i),
            Err(SwitchError::Refused(CPL_NOT_OURS))
        );
        assert_eq!(cpl::switch_off(&c, &i), Ok(None));
        assert_eq!(writes(&c), 0);
        assert_eq!(cpl_state(&c), (4, cmd));
    }
    // The stub is missing, or the folder unknown: not switched on.
    let c = FakeCpl::default();
    for i in [FakeInstall::at(STUB, false), FakeInstall::default()] {
        assert_eq!(
            cpl::switch_on(&c, &i),
            Err(SwitchError::Refused(STUB_MISSING))
        );
    }
    assert_eq!(writes(&c), 0);
    // A stale value: switch it off first.
    let c = FakeCpl::default();
    set_cpl(&c, 4, Some(Command::Text(cpl::command_for(OLD))), false);
    let i = FakeInstall::at(STUB, true);
    assert_eq!(cpl::switch_on(&c, &i), Err(SwitchError::Refused(CPL_STALE)));
    assert_eq!(writes(&c), 0);
}

/// A value left by another install folder is removed by switching off,
/// with or without the stub or a known folder, and never put back.
#[test]
fn cpl_stale_value_is_removable_and_never_restored() {
    for i in [
        FakeInstall::at(STUB, true),
        FakeInstall::at(STUB, false),
        FakeInstall::default(),
    ] {
        let c = FakeCpl::default();
        let stale = cpl::command_for(OLD);
        set_cpl(&c, 4, Some(Command::Text(stale.clone())), false);
        let off = cpl::switch_off(&c, &i).unwrap().unwrap();
        assert_eq!(cpl_state(&c), (0, None));
        assert_eq!(off.ops[0].before, Value::Text(stale));
        let mut a = applier(&c, &i);
        assert_eq!(
            undo(&off, &mut a),
            Err(op_core::ApplyError::Invalid(NO_UNDO.into()))
        );
        assert_eq!(cpl_state(&c), (0, None));
    }
    // Switching off works with the stub gone for our own value too.
    let c = FakeCpl::default();
    set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
    assert!(
        cpl::switch_off(&c, &FakeInstall::at(STUB, false))
            .unwrap()
            .is_some()
    );
    assert_eq!(cpl_state(&c), (0, None));
}

#[test]
fn cpl_undo_refuses_after_an_outside_change_and_a_moved_install() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    let on = cpl::switch_on(&c, &i).unwrap().unwrap();
    // Someone replaced our value.
    set_cpl(&c, 4, Some(Command::Text("other".into())), false);
    let mut a = applier(&c, &i);
    assert!(matches!(
        undo(&on, &mut a),
        Err(op_core::ApplyError::Conflict(_))
    ));
    assert_eq!(cpl_state(&c).1, Some(Command::Text("other".into())));
    // Off, then the install moves: undo of the off would write a command
    // for a folder this install is not in. Refused.
    let c = FakeCpl::default();
    let off = {
        set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
        cpl::switch_off(&c, &i).unwrap().unwrap()
    };
    let moved = FakeInstall::at(r"D:\Apps\OxidePanel\oxide-redirect.exe", true);
    let mut a = applier(&c, &moved);
    assert_eq!(
        undo(&off, &mut a),
        Err(op_core::ApplyError::Invalid(NO_UNDO.into()))
    );
    // Something else appeared where ours would go: conflict.
    let mut a = applier(&c, &i);
    set_cpl(&c, 4, Some(Command::OtherType), false);
    assert!(matches!(
        undo(&off, &mut a),
        Err(op_core::ApplyError::Conflict(_))
    ));
    // Ops of another area or a bad value are invalid.
    let mut bad = on.ops[0].clone();
    bad.key = "other".into();
    assert!(matches!(
        a.apply(&bad),
        Err(op_core::ApplyError::Invalid(_))
    ));
    let mut bad = on.ops[0].clone();
    bad.before = Value::Bool(true);
    assert!(matches!(
        a.apply(&bad),
        Err(op_core::ApplyError::Invalid(_))
    ));
    let mut bad = on.ops[0].inverse();
    bad.after = Value::UInt(9);
    set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
    assert!(matches!(
        a.apply(&bad),
        Err(op_core::ApplyError::Invalid(_))
    ));
}

#[test]
fn a_failed_cpl_write_is_put_back() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    set_cpl(&c, 1, None, false);
    c.state.lock().unwrap().fail_write = true;
    assert!(matches!(
        cpl::switch_on(&c, &i),
        Err(SwitchError::Failed(_))
    ));
    assert_eq!(cpl_state(&c), (1, None));
}

#[test]
fn cpl_shape_is_read_on_the_text_alone() {
    assert!(cpl::ours_by_shape(&cpl::command_for(OLD)));
    for t in [
        r#""\\host\share\oxide-redirect.exe" --cpl "%1",%*"#.to_string(),
        r#""C:\oxide-redirect.exe" --cpl "%1",%*"#.into(),
        r#""C:\a\..\oxide-redirect.exe" --cpl "%1",%*"#.into(),
        r#""C:\a\oxide-redirect.exe" --cpl "%1""#.into(),
        r#""C:\a\other.exe" --cpl "%1",%*"#.into(),
        format!("{} extra", cpl::command_for(OLD)),
    ] {
        assert!(!cpl::ours_by_shape(&t), "{t}");
        let read = CplRead {
            depth: 4,
            command: Command::Text(t),
            command_extra: false,
        };
        assert_eq!(cpl::classify(&read, Some(&ours_cpl())), CplKind::NotOurs);
    }
    // Case does not matter for our own value.
    let read = CplRead {
        depth: 4,
        command: Command::Text(ours_cpl().to_uppercase()),
        command_extra: false,
    };
    assert_eq!(cpl::classify(&read, Some(&ours_cpl())), CplKind::On);
}

// --- Switch B: reading -----------------------------------------------------

#[test]
fn ifeo_views_classify_on_the_text_alone() {
    let ours = ifeo::debugger_for(STUB);
    let c = |raw: &RawView| ifeo::classify(raw, Some(&ours));
    assert_eq!(c(&RawView::default()), ViewKind::Absent);
    assert_eq!(
        c(&RawView {
            key_present: true,
            ..RawView::default()
        }),
        ViewKind::Absent
    );
    assert_eq!(c(&view_with(&ours)), ViewKind::Ours);
    assert_eq!(c(&view_with(&ours.to_lowercase())), ViewKind::Ours);
    assert_eq!(c(&view_with(&ifeo::debugger_for(OLD))), ViewKind::Stale);
    for other in [
        r"C:\Program Files\OxidePanel\oxide-redirect.exe".to_string(),
        r#""\\host\share\oxide-redirect.exe""#.into(),
        r#""C:\Tools\viewer.exe""#.into(),
        format!("{ours} /x"),
    ] {
        assert_eq!(c(&view_with(&other)), ViewKind::Other, "{other}");
    }
    let mut expand = view_with(&ours);
    expand.debugger.as_mut().unwrap().0 = 2;
    assert_eq!(c(&expand), ViewKind::Other);
    let mut foreign = view_with(&ours);
    foreign.foreign = true;
    assert_eq!(c(&foreign), ViewKind::Other);
    // With this program's folder unknown, nothing is ours.
    assert_eq!(ifeo::classify(&view_with(&ours), None), ViewKind::Stale);
}

// --- Status ----------------------------------------------------------------

fn snap() -> Snapshot {
    Snapshot {
        cpl: Ok(CplRead::CLEAN),
        native: Ok(RawView::default()),
        wow32: Ok(RawView::default()),
        stub: Some((STUB.into(), true)),
        stub_protected: true,
        interrupted: Interrupted::No,
        helper: None,
    }
}

fn cpl_on(s: &mut Snapshot) {
    s.cpl = Ok(CplRead {
        depth: 4,
        command: Command::Text(ours_cpl()),
        command_extra: false,
    });
}

#[test]
fn both_switches_start_off_and_reading_writes_nothing() {
    let b = current_backend();
    let (c, _, _, _) = fakes();
    let st = status(&b.snapshot(None));
    assert_eq!(st.cpl.kind, Kind::Off);
    assert_eq!(st.control.kind, Kind::Off);
    assert!(st.cpl.can_switch_on && !st.cpl.can_switch_off);
    // Switch B cannot be switched on before Switch A.
    assert!(!st.control.can_switch_on && !st.control.can_switch_off);
    assert_eq!(st.control.sentence, text::CONTROL_OFF_NEEDS_CPL);
    assert_eq!(writes(&c), 0);
}

#[test]
fn the_status_of_switch_a() {
    let mut s = snap();
    cpl_on(&mut s);
    let st = status(&s).cpl;
    assert_eq!((st.kind, st.sentence), (Kind::On, text::CPL_ON));
    assert!(st.can_switch_off && !st.can_switch_on);
    // On with the stub gone: say so, offer off.
    s.stub = Some((STUB.into(), false));
    let st = status(&s).cpl;
    assert_eq!((st.kind, st.sentence), (Kind::On, text::CPL_ON_STUB_GONE));
    assert!(st.can_switch_off);
    // Stale, not ours, unreadable.
    let mut s = snap();
    s.cpl = Ok(CplRead {
        depth: 4,
        command: Command::Text(cpl::command_for(OLD)),
        command_extra: false,
    });
    let st = status(&s).cpl;
    assert_eq!(
        (st.kind, st.can_switch_off, st.can_switch_on),
        (Kind::Stale, true, false)
    );
    s.cpl = Ok(CplRead {
        depth: 4,
        command: Command::Text("x".into()),
        command_extra: false,
    });
    let st = status(&s).cpl;
    assert_eq!(
        (st.kind, st.can_switch_off, st.can_switch_on),
        (Kind::NotOurs, false, false)
    );
    s.cpl = Err("denied".into());
    let st = status(&s).cpl;
    assert_eq!(
        (st.kind, st.can_switch_off, st.can_switch_on),
        (Kind::Unknown, true, false)
    );
    // Off with the stub missing: cannot be switched on.
    let mut s = snap();
    s.stub = Some((STUB.into(), false));
    assert!(!status(&s).cpl.can_switch_on);
}

#[test]
fn the_status_of_switch_b() {
    let ours = view_with(&ifeo::debugger_for(STUB));
    let stale = view_with(&ifeo::debugger_for(OLD));
    let other = view_with(r#""C:\Tools\viewer.exe""#);
    let mut base = snap();
    cpl_on(&mut base);
    let case = |n: RawView, w: RawView| {
        let mut s = base.clone();
        s.native = Ok(n);
        s.wow32 = Ok(w);
        status(&s).control
    };
    let st = case(RawView::default(), RawView::default());
    assert_eq!(
        (st.kind, st.can_switch_on, st.can_switch_off),
        (Kind::Off, true, false)
    );
    let st = case(ours.clone(), ours.clone());
    assert_eq!((st.kind, st.sentence), (Kind::On, text::CONTROL_ON));
    assert!(st.can_switch_off && !st.can_switch_on);
    let st = case(ours.clone(), RawView::default());
    assert_eq!(
        (st.kind, st.can_switch_on, st.can_switch_off),
        (Kind::PartlyOn, true, true)
    );
    let st = case(RawView::default(), ours.clone());
    assert_eq!(st.kind, Kind::PartlyOn);
    let st = case(stale.clone(), RawView::default());
    assert_eq!(
        (st.kind, st.can_switch_on, st.can_switch_off),
        (Kind::Stale, false, true)
    );
    let st = case(stale.clone(), stale.clone());
    assert_eq!(st.kind, Kind::Stale);
    let st = case(other.clone(), RawView::default());
    assert_eq!(
        (st.kind, st.can_switch_on, st.can_switch_off),
        (Kind::NotOurs, false, false)
    );
    // Ours beside someone else's: ours can still be switched off.
    let st = case(ours.clone(), other.clone());
    assert_eq!((st.kind, st.can_switch_off), (Kind::NotOurs, true));
    let st = case(stale.clone(), other);
    assert_eq!((st.kind, st.can_switch_off), (Kind::NotOurs, true));

    // On with the stub gone (the dangling case): urgent, off offered.
    let mut s = base.clone();
    s.native = Ok(ours.clone());
    s.wow32 = Ok(ours.clone());
    s.stub = Some((STUB.into(), false));
    let st = status(&s).control;
    assert_eq!(
        (st.kind, st.sentence),
        (Kind::On, text::CONTROL_ON_STUB_GONE)
    );
    assert!(st.can_switch_off && !st.can_switch_on);
    // The helper says the stub is not usable: the same.
    let mut s = base.clone();
    s.native = Ok(ours.clone());
    s.wow32 = Ok(ours.clone());
    s.helper = Some(RedirectStatus {
        state: RedirectState {
            native: IfeoView {
                key_present: true,
                debugger: DebuggerValue::Ours,
            },
            wow32: IfeoView {
                key_present: true,
                debugger: DebuggerValue::Ours,
            },
        },
        stub: StubState::NotProtected,
    });
    assert_eq!(status(&s).control.sentence, text::CONTROL_ON_STUB_GONE);
    // On with Switch A off for this account.
    let mut s = snap();
    s.native = Ok(ours.clone());
    s.wow32 = Ok(ours.clone());
    assert_eq!(status(&s).control.sentence, text::CONTROL_ON_CPL_OFF);
    // A view that cannot be read: unknown, off offered.
    let mut s = base.clone();
    s.wow32 = Err("denied".into());
    let st = status(&s).control;
    assert_eq!(
        (st.kind, st.can_switch_on, st.can_switch_off),
        (Kind::Unknown, false, true)
    );
    // An interrupted change: said so, off offered.
    let mut s = base.clone();
    s.interrupted = Interrupted::Yes;
    let st = status(&s).control;
    assert_eq!(st.sentence, text::CONTROL_INTERRUPTED);
    assert!(st.can_switch_off);
}

#[test]
fn the_helpers_reading_wins_where_it_is_sure() {
    let mut s = snap();
    cpl_on(&mut s);
    // Locally the value reads as someone else's (the app's own folder
    // spelled differently, say); the helper says ours.
    s.native = Ok(view_with(r#""C:\Tools\viewer.exe""#));
    s.wow32 = Ok(RawView::default());
    let v = |d| IfeoView {
        key_present: true,
        debugger: d,
    };
    s.helper = Some(RedirectStatus {
        state: RedirectState {
            native: v(DebuggerValue::Ours),
            wow32: IfeoView::ABSENT,
        },
        stub: StubState::Ready,
    });
    assert_eq!(status(&s).control.kind, Kind::PartlyOn);
}

// --- Switch B: sending -----------------------------------------------------

struct Link {
    connected: bool,
    reply: Result<Reply, Failure>,
    sent: Mutex<Vec<Request>>,
}

impl Link {
    fn new(reply: Result<Reply, Failure>) -> Link {
        Link {
            connected: true,
            reply,
            sent: Mutex::new(Vec::new()),
        }
    }
    fn sent(&self) -> Vec<Request> {
        self.sent.lock().unwrap().clone()
    }
}

impl MachineLink for Link {
    fn send(&self, request: Request) -> Result<Reply, Failure> {
        self.sent.lock().unwrap().push(request);
        self.reply.clone()
    }
    fn connected(&self) -> bool {
        self.connected
    }
}

#[test]
fn switch_b_sends_exactly_the_protocol_6_request() {
    let on = Request::SetControlPanelRedirect { enabled: true };
    let off = Request::SetControlPanelRedirect { enabled: false };
    let l = Link::new(Ok(Reply::Done));
    assert_eq!(
        machine::switch_control(&l, true, true, true),
        Ok(Reply::Done)
    );
    assert_eq!(l.sent(), [on]);
    // Refused here, nothing sent, no prompt: stub missing or Switch A off.
    let l = Link::new(Ok(Reply::Done));
    assert_eq!(
        machine::switch_control(&l, true, true, false),
        Err(ControlError::Refused(STUB_MISSING))
    );
    assert_eq!(
        machine::switch_control(&l, true, false, true),
        Err(ControlError::Refused(NEEDS_CPL))
    );
    assert!(l.sent().is_empty());
    // Switching off is always sent, stub or not, Switch A or not.
    let l = Link::new(Ok(Reply::Done));
    machine::switch_control(&l, false, false, false).unwrap();
    assert_eq!(l.sent(), [off]);
    // The helper's answers pass through.
    let l = Link::new(Err(Failure::Declined));
    assert_eq!(
        machine::switch_control(&l, false, true, true),
        Err(ControlError::Helper(Failure::Declined))
    );
    let l = Link::new(Ok(Reply::Pong));
    assert_eq!(
        machine::switch_control(&l, false, true, true),
        Err(ControlError::Unexpected)
    );
}

#[test]
fn the_helpers_status_is_asked_only_of_a_running_helper() {
    let st = RedirectStatus {
        state: RedirectState {
            native: IfeoView::ABSENT,
            wow32: IfeoView::ABSENT,
        },
        stub: StubState::Missing,
    };
    let mut l = Link::new(Ok(Reply::ControlPanelRedirect(st)));
    l.connected = false;
    assert_eq!(machine::helper_status(&l), None);
    assert!(l.sent().is_empty());
    l.connected = true;
    assert_eq!(machine::helper_status(&l), Some(st));
    assert_eq!(l.sent(), [Request::GetControlPanelRedirect]);
}

// --- The journal area -------------------------------------------------------

#[test]
fn appliers_register_switch_a_only() {
    let a = appliers();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].0, cpl::AREA);
}

#[test]
fn local_drive_paths() {
    assert!(local_drive_path(r"C:\Program Files\OxidePanel"));
    for p in [
        r"\\host\share",
        r"C:",
        r"C:\a\..\b",
        r"C:/a",
        r"C:\a\\b",
        r"\\?\C:\a",
    ] {
        assert!(!local_drive_path(p), "{p}");
    }
    // Reserved device names, in any case, with an extension or trailing
    // spaces, anywhere in the path: never a folder to look at.
    for dev in [
        r"C:\CON\oxide-redirect.exe",
        r"C:\Old\nul.txt\oxide-redirect.exe",
        r"C:\Old\Com1\oxide-redirect.exe",
        r"C:\Old\LPT9 \oxide-redirect.exe",
        "C:\\Old\\COM\u{b9}\\oxide-redirect.exe",
        r"C:\Old\conout$\oxide-redirect.exe",
        r"C:\Old\aux",
    ] {
        assert!(!local_drive_path(dev), "{dev}");
    }
    for fine in [
        r"C:\Console\x",
        r"C:\COM10\x",
        r"C:\NULL\x",
        r"C:\Old\LPT\x",
    ] {
        assert!(local_drive_path(fine), "{fine}");
    }
}

// --- Live, read only ---------------------------------------------------------

/// Reads HKCU's verb and both IFEO views; writes nothing. Values are not
/// printed.
#[cfg(windows)]
#[test]
fn live_reads_only() {
    use super::cpl::CplRegistry;
    use super::ifeo::IfeoReader;
    use super::machine_log::MachineLog;
    assert!(cpl::RealCpl.read().is_ok());
    assert!(ifeo::RealIfeo.read(View::Native).is_ok());
    assert!(ifeo::RealIfeo.read(View::Wow32).is_ok());
    // The test binary's folder holds no stub.
    // Read-only permission check of the test binary's own folder (a
    // worktree: not admin-only), and the helper's journal, if any.
    assert!(!RealInstall.stub_protected());
    let _ = super::machine_log::RealMachineLog::default().interrupted();
    let (path, present) = RealInstall.stub().unwrap();
    assert!(path.ends_with(STUB_FILE) && !present);
}

// --- Switch B through the real helper handler (in process, fakes) ----------

/// The unelevated read, over the helper fake's registry.
struct HelperFakeReader(op_helper::backend::fake::SharedFake);

impl ifeo::IfeoReader for HelperFakeReader {
    fn read(&self, view: View) -> Result<RawView, String> {
        use op_helper::backend::ifeo::IfeoBitness;
        let mut s = self.0.lock().unwrap();
        let k = s
            .ifeo
            .key(match view {
                View::Native => IfeoBitness::Native,
                View::Wow32 => IfeoBitness::Wow32,
            })
            .clone();
        Ok(RawView {
            key_present: k.present,
            debugger: k.debugger,
            foreign: k.use_filter || k.monitor_process || k.filter_debugger,
        })
    }
}

/// On, read back, the stub gone (the dangling case), off, and undo of
/// that off refused: the real handler, the app's status at each step.
#[test]
fn switch_b_state_machine_through_the_real_handler() {
    use super::ifeo::IfeoReader;
    use op_helper::backend::fake::{FAKE_STUB, FakeSystem};
    assert_eq!(FAKE_STUB, STUB);
    let sys = Arc::new(Mutex::new(FakeSystem::default()));
    let h = crate::helper::testing::InProcess::new(sys.clone());
    let s = h.session();
    let reader = HelperFakeReader(sys.clone());
    let mut cpl = snap();
    cpl_on(&mut cpl);
    let look = |stub_present: bool, helper: Option<RedirectStatus>| {
        status(&Snapshot {
            native: reader.read(View::Native),
            wow32: reader.read(View::Wow32),
            stub: Some((STUB.into(), stub_present)),
            helper,
            ..cpl.clone()
        })
        .control
    };
    let get = || match s.send(Request::GetControlPanelRedirect) {
        Ok(Reply::ControlPanelRedirect(st)) => st,
        other => panic!("{other:?}"),
    };

    assert_eq!(look(true, None).kind, Kind::Off);
    assert!(look(true, None).can_switch_on);
    let on = machine::switch_control(&s, true, true, true).unwrap();
    assert!(matches!(on, Reply::Applied { .. }), "{on:?}");
    assert_eq!(look(true, None).kind, Kind::On);
    assert_eq!(look(true, Some(get())).kind, Kind::On);

    // The install loses its stub: the value dangles.
    sys.lock().unwrap().ifeo.stub = StubState::Missing;
    let st = look(false, Some(get()));
    assert_eq!(
        (st.kind, st.sentence),
        (Kind::On, text::CONTROL_ON_STUB_GONE)
    );
    assert!(st.can_switch_off);
    // Switching on again is refused here, before anything is sent.
    assert_eq!(
        machine::switch_control(&s, true, true, false),
        Err(ControlError::Refused(STUB_MISSING))
    );
    // Off works without the stub.
    let off = machine::switch_control(&s, false, true, false).unwrap();
    let Reply::Applied { journal_id, .. } = off else {
        panic!("{off:?}")
    };
    assert_eq!(look(false, Some(get())).kind, Kind::Off);
    // Undo of that off would point control.exe at a missing program:
    // the helper refuses, nothing changes.
    let undo = s.send(Request::UndoMachineChange { journal_id });
    assert!(matches!(undo, Err(Failure::Refused(_))), "{undo:?}");
    assert_eq!(look(false, None).kind, Kind::Off);
    // One prompt for the whole session.
    assert_eq!(h.launches(), 1);
}

// --- R4: the stub's folder must be admin-only ------------------------------

#[test]
fn switch_a_needs_an_admin_only_folder() {
    let c = FakeCpl::default();
    let i = FakeInstall::at(STUB, true);
    i.unprotect(true);
    assert_eq!(
        cpl::switch_on(&c, &i),
        Err(SwitchError::Refused(STUB_UNPROTECTED))
    );
    assert_eq!(writes(&c), 0);
    assert_eq!(cpl_state(&c), (0, None));
    // The status says so and offers no switch-on, for either switch.
    let mut s = snap();
    s.stub_protected = false;
    let st = status(&s);
    assert_eq!(st.cpl.sentence, text::CPL_OFF_UNPROTECTED);
    assert!(!st.cpl.can_switch_on);
    cpl_on(&mut s);
    assert!(!status(&s).control.can_switch_on);
    // Switching off never needs it.
    set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
    assert!(cpl::switch_off(&c, &i).unwrap().is_some());
    // Undo of that off (and redo of an enable) would write the verb again:
    // refused while the folder is unprotected or the stub missing.
    let off = {
        let ok = FakeInstall::at(STUB, true);
        set_cpl(&c, 4, Some(Command::Text(ours_cpl())), false);
        cpl::switch_off(&c, &ok).unwrap().unwrap()
    };
    let mut a = applier(&c, &i);
    assert_eq!(
        undo(&off, &mut a),
        Err(op_core::ApplyError::Invalid(STUB_UNPROTECTED.into()))
    );
    let mut a = applier(&c, &FakeInstall::at(STUB, false));
    assert_eq!(
        undo(&off, &mut a),
        Err(op_core::ApplyError::Invalid(STUB_MISSING.into()))
    );
    assert_eq!(cpl_state(&c).1, None);
    i.unprotect(false);
    let mut a = applier(&c, &i);
    undo(&off, &mut a).unwrap();
    assert_eq!(cpl_state(&c).1, Some(Command::Text(ours_cpl())));
}

// --- W5: what switching A off leaves ----------------------------------------

#[test]
fn switching_a_off_says_what_stays_on() {
    let ours = view_with(&ifeo::debugger_for(STUB));
    let mut s = snap();
    cpl_on(&mut s);
    assert_eq!(status(&s).cpl_off_leaves, None);
    s.native = Ok(ours.clone());
    s.wow32 = Ok(ours.clone());
    let st = status(&s);
    assert_eq!(st.cpl_off_leaves, Some(text::CPL_OFF_LEAVES_CONTROL));
    assert!(st.cpl.can_switch_off, "never refused");
    s.wow32 = Ok(RawView::default());
    assert!(status(&s).cpl_off_leaves.is_some());
    // A already off: nothing to say.
    let mut s = snap();
    s.native = Ok(ours.clone());
    s.wow32 = Ok(ours);
    assert_eq!(status(&s).cpl_off_leaves, None);
}

// --- The interrupted-change flag: the helper's real journal -----------------

fn record(change: op_helper::journal::Change) -> op_helper::journal::NewRecord {
    let state = RedirectState {
        native: IfeoView::ABSENT,
        wow32: IfeoView::ABSENT,
    };
    op_helper::journal::NewRecord {
        time_unix_ms: 1_700_000_000_000,
        // Invented.
        acting_for: "S-1-5-21-1-2-3-1001".into(),
        logon_luid: 7,
        ui_pid: 4242,
        change,
        before: op_proto::Snapshot::Redirect(state),
        after: op_proto::Snapshot::Redirect(state),
        undoes: None,
    }
}

fn redirect_change(enabled: bool) -> op_helper::journal::Change {
    op_helper::journal::Change::ControlPanelRedirect {
        enabled,
        changed: op_helper::journal::ViewFlags::NONE,
        created_key: op_helper::journal::ViewFlags::NONE,
        stale_removed: op_helper::journal::ViewFlags::NONE,
    }
}

/// The helper's `FileJournal` writes; this module's reader reads. Any
/// change to the frame or record layout fails here.
#[test]
fn the_interrupted_flag_reads_the_helpers_own_journal() {
    use super::machine_log::interrupted;
    use op_helper::journal::{Change, FileJournal, MachineJournal, Reconciled, RecordState};
    let dir = std::env::temp_dir().join(format!(
        "oxidepanel-redirect-log-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(dir.join("payload")).unwrap();
    let path = dir.join("machine.log");
    let read = || interrupted(Ok(Some(std::fs::read(&path).unwrap())));
    {
        let mut j = FileJournal::open(&dir, |_| Ok(())).unwrap();
        assert_eq!(read(), Interrupted::No, "a new journal");
        let a = j.begin(record(redirect_change(true)), None).unwrap();
        assert_eq!(read(), Interrupted::Yes, "pending");
        j.finish(a, RecordState::Committed).unwrap();
        assert_eq!(read(), Interrupted::No);
        // Another kind of record, left pending: not the redirect's.
        let mut other = record(Change::Hibernation { to: false });
        other.before = op_proto::Snapshot::Enabled(true);
        other.after = op_proto::Snapshot::Enabled(false);
        j.begin(other, None).unwrap();
        assert_eq!(read(), Interrupted::No);
        let c = j.begin(record(redirect_change(false)), None).unwrap();
        j.finish(c, RecordState::Reconciled(Reconciled::Unknown))
            .unwrap();
        assert_eq!(read(), Interrupted::Yes, "unknown");
        // Settled later: the last state wins.
        j.finish(c, RecordState::Reconciled(Reconciled::Committed))
            .unwrap();
        assert_eq!(read(), Interrupted::No);
        let d = j.begin(record(redirect_change(true)), None).unwrap();
        j.finish(d, RecordState::Aborted { os_code: 5 }).unwrap();
        assert_eq!(read(), Interrupted::No, "aborted: nothing changed");
        let e = j.begin(record(redirect_change(true)), None).unwrap();
        assert_eq!(read(), Interrupted::Yes);
        // A torn tail after it: what came before stands.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&[0x46, 0x50, 0x48, 0x4A, 9, 9]);
        assert_eq!(interrupted(Ok(Some(bytes))), Interrupted::Yes);
        // A later redirect change that finished supersedes it.
        let f = j.begin(record(redirect_change(false)), None).unwrap();
        j.finish(f, RecordState::Committed).unwrap();
        let _ = e;
        assert_eq!(read(), Interrupted::No);
    }
    let _ = std::fs::remove_dir_all(&dir);
    // Nothing to read, or nothing readable.
    assert_eq!(interrupted(Ok(None)), Interrupted::No);
    assert_eq!(interrupted(Ok(Some(Vec::new()))), Interrupted::No);
    assert_eq!(interrupted(Err("denied".into())), Interrupted::CannotTell);
    assert_eq!(
        interrupted(Ok(Some(b"not a journal at all".to_vec()))),
        Interrupted::CannotTell
    );
    assert_eq!(super::machine_log::crc32(b"123456789"), 0xCBF4_3926);
}

/// The file reader (frame by frame, remembered while the file is
/// unchanged) answers as the whole-file reader does, after every write of
/// a helper's journal, after a kill and a restart, and with damage in the
/// middle (what came before stands).
#[test]
fn the_file_reader_answers_as_the_whole_file_does() {
    use super::machine_log::{MachineLog, RealMachineLog, interrupted};
    use op_helper::journal::{FileJournal, MachineJournal, RecordState};
    let dir = std::env::temp_dir().join(format!(
        "oxidepanel-redirect-stream-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(dir.join("payload")).unwrap();
    let path = dir.join("machine.log");
    let reader = RealMachineLog::at(path.clone());
    let same = |want: Interrupted, why: &str| {
        let whole = interrupted(Ok(Some(std::fs::read(&path).unwrap())));
        assert_eq!((reader.interrupted(), whole), (want, want), "{why}");
        // Asked again with nothing changed: the same answer.
        assert_eq!(reader.interrupted(), want, "{why}, remembered");
    };
    assert_eq!(reader.interrupted(), Interrupted::No, "no file");
    let open = || FileJournal::open(&dir, |_| Ok(())).unwrap();
    {
        let mut j = open();
        same(Interrupted::No, "a new journal");
        let a = j.begin(record(redirect_change(true)), None).unwrap();
        same(Interrupted::Yes, "pending");
        j.finish(a, RecordState::Committed).unwrap();
        same(Interrupted::No, "finished");
        // Killed after the next Begin, half a frame left behind.
        j.begin(record(redirect_change(false)), None).unwrap();
    }
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut f, &[0x46, 0x50, 0x48, 0x4A, 9]).unwrap();
    drop(f);
    same(Interrupted::Yes, "killed mid-change, torn tail");
    {
        // Restarted: the torn frame is cut, the next change goes after.
        let mut j = open();
        same(Interrupted::Yes, "after the restart's cut");
        let c = j.begin(record(redirect_change(true)), None).unwrap();
        j.finish(c, RecordState::Committed).unwrap();
        same(Interrupted::No, "a later finished change");
    }
    // Damage in the middle: a body byte of the first frame flipped. Only
    // what came before it (nothing) stands, as before.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[16 + 16] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    same(Interrupted::No, "damaged first frame");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where the status is built: a half-made change shows as such and can
/// always be switched off; a log that cannot be read claims nothing.
#[test]
fn the_snapshot_reads_the_journal_flag() {
    use op_helper::journal::{FileJournal, MachineJournal};
    let dir = std::env::temp_dir().join(format!(
        "oxidepanel-redirect-snap-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(dir.join("payload")).unwrap();
    let bytes = {
        let mut j = FileJournal::open(&dir, |_| Ok(())).unwrap();
        j.begin(record(redirect_change(true)), None).unwrap();
        std::fs::read(dir.join("machine.log")).unwrap()
    };
    let _ = std::fs::remove_dir_all(&dir);
    let b = current_backend();
    let (_, _, _, log) = fakes();
    log.set(Ok(Some(bytes)));
    let st = status(&b.snapshot(None)).control;
    assert_eq!(st.sentence, text::CONTROL_INTERRUPTED);
    assert!(st.can_switch_off);
    log.set(Err("denied".into()));
    let st = status(&b.snapshot(None)).control;
    assert_eq!(st.sentence, text::CONTROL_OFF_NEEDS_CPL);
}
