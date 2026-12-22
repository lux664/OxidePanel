//! Handler-level tests for the real backends.
//!
//! Each real backend is split into its logic (mapping, prior-state capture,
//! refusals) and a thin OS layer behind a small trait. These tests run the
//! **real request handler** and the **real backend logic** over a fake of
//! that OS layer; every other area uses the ordinary fakes. Nothing here
//! reaches Windows.

use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use op_proto::{HelperError, Reply, Request};

use crate::backend::Backends;
use crate::backend::fake::{self, FakeBinaries, FakeClock};
use crate::handler::{Control, Handler};
use crate::journal::{
    JournalError, MachineJournal, MemJournal, NewRecord, Reconciled, Record, RecordState,
};

/// A handler over the fakes, with `swap` replacing the backend under test.
pub fn handler(swap: impl FnOnce(&mut Backends)) -> Handler {
    journalled(swap).0
}

/// The same, plus a view of its journal.
pub fn journalled(swap: impl FnOnce(&mut Backends)) -> (Handler, Journal) {
    let shared = fake::SharedFake::default();
    let mut b = fake::backends(&shared, FakeBinaries::default());
    swap(&mut b);
    let j = Journal::default();
    let h = Handler::new(
        b,
        Box::new(j.clone()),
        Box::new(FakeClock(1_700_000_000_000)),
    );
    (h, j)
}

/// A [`MemJournal`] the test can still read after the handler owns it.
#[derive(Clone, Default)]
pub struct Journal(Arc<Mutex<MemJournal>>);

impl Journal {
    pub fn records(&self) -> Vec<Record> {
        self.0.lock().unwrap().records()
    }
    pub fn payload(&self, id: u64) -> Option<Vec<u8>> {
        self.0.lock().unwrap().payload(id).unwrap()
    }
    pub fn replace_payload(&self, id: u64, payload: Vec<u8>) {
        self.0.lock().unwrap().replace_payload(id, payload);
    }
    /// The latest record's final state.
    pub fn last_state(&self) -> Option<RecordState> {
        self.records().last().map(|r| r.state)
    }
    pub fn len(&self) -> usize {
        self.records().len()
    }
    /// Asserts the latest record says the target is in an unknown state.
    pub fn assert_last_unknown(&self) {
        assert_eq!(
            self.last_state(),
            Some(RecordState::Reconciled(Reconciled::Unknown))
        );
    }
}

impl MachineJournal for Journal {
    fn available(&self) -> Result<(), JournalError> {
        self.0.lock().unwrap().available()
    }
    fn begin(&mut self, rec: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.0.lock().unwrap().begin(rec, payload)
    }
    fn finish(&mut self, id: u64, state: RecordState) -> Result<(), JournalError> {
        self.0.lock().unwrap().finish(id, state)
    }
    fn get(&self, id: u64) -> Result<Option<Record>, JournalError> {
        self.0.lock().unwrap().get(id)
    }
    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError> {
        self.0.lock().unwrap().payload(id)
    }
    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        self.0.lock().unwrap().pending()
    }
    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.0.lock().unwrap().undone_by(id)
    }
    fn unconfirmed_undo(&self, id: u64) -> Result<Option<u64>, JournalError> {
        self.0.lock().unwrap().unconfirmed_undo(id)
    }
}

/// Asserts `req` is refused (`PolicyDenied`) with nothing journalled and
/// nothing written.
pub fn refused_before_journal<O: Observe>(h: &mut Handler, j: &Journal, os: &O, req: Request) {
    let before = os.state();
    let w = os.writes();
    let n = j.len();
    let r = send(h, req);
    assert!(matches!(r, Err(HelperError::PolicyDenied { .. })), "{r:?}");
    assert_eq!(j.len(), n, "a refused request was journalled");
    assert_eq!(os.state(), before, "a refused request changed the OS");
    assert_eq!(os.writes(), w, "a refused request counted a write");
}

pub fn send(h: &mut Handler, req: Request) -> Result<Reply, HelperError> {
    let (r, c) = h.handle_checked(req);
    assert_eq!(c, Control::Continue);
    r
}

/// The OS state a test observes, and how many writes reached the fake OS.
pub trait Observe {
    type State: Debug + PartialEq + Clone;
    fn state(&self) -> Self::State;
    fn writes(&self) -> u32;
}

/// Runs the whole matrix for one forward request that moves the fake OS
/// from `before` to `after`:
///
/// * apply: `Applied`, the OS is at `after`;
/// * undo: `Undone`, the OS is back at `before`;
/// * redo by the original id: the OS is at `after` again;
/// * `stale` (the same change with a wrong `expected_*`): `Conflict`,
///   nothing written;
/// * `invalid` (if given): `InvalidParameter`, nothing written.
pub fn matrix<O: Observe>(
    h: &mut Handler,
    os: &O,
    forward: Request,
    stale: Request,
    invalid: Option<Request>,
    before: O::State,
    after: O::State,
) {
    assert_eq!(os.state(), before, "starting state");

    let w = os.writes();
    assert!(
        matches!(send(h, stale), Err(HelperError::Conflict { .. })),
        "a stale expectation must be a conflict"
    );
    assert_eq!(os.writes(), w, "a stale request wrote");
    if let Some(bad) = invalid {
        assert!(
            matches!(send(h, bad), Err(HelperError::InvalidParameter { .. })),
            "an invalid parameter must be refused"
        );
        assert_eq!(os.writes(), w, "an invalid request wrote");
    }

    let id = match send(h, forward) {
        Ok(Reply::Applied { journal_id, .. }) => journal_id,
        other => panic!("expected Applied, got {other:?}"),
    };
    assert_eq!(os.state(), after, "after apply");

    match send(h, Request::UndoMachineChange { journal_id: id }) {
        Ok(Reply::Undone { undoes, .. }) => assert_eq!(undoes, id),
        other => panic!("expected Undone, got {other:?}"),
    }
    assert_eq!(os.state(), before, "after undo");

    match send(h, Request::RedoMachineChange { journal_id: id }) {
        Ok(Reply::Undone { .. }) => {}
        other => panic!("expected the redo to be applied, got {other:?}"),
    }
    assert_eq!(os.state(), after, "after redo");
}

/// Asserts that `req` fails with `expected` and leaves the OS untouched.
pub fn fails_with<O: Observe>(h: &mut Handler, os: &O, req: Request, expected: HelperError) {
    let before = os.state();
    let w = os.writes();
    assert_eq!(send(h, req), Err(expected));
    assert_eq!(os.state(), before, "a failed request changed the OS");
    assert_eq!(os.writes(), w, "a failed request counted a write");
}
