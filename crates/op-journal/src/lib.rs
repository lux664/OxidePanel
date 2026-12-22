//! The undo journal.
//!
//! Every change OxidePanel applies is recorded here as a
//! [`op_core::ChangeRecord`]. The toast's Undo button and the history view
//! both go through [`Journal::undo`], which inverts the record's ops and
//! hands them to a [`ChangeApplier`].
//!
//! [`Journal`] is object-safe and every method is fallible. Two
//! implementations: [`MemoryJournal`] (lost on exit; tests) and
//! [`FileJournal`] (durable, in a directory the caller chooses; see the
//! [`file`] module for format and guarantees), plus [`LazyJournal`], which
//! opens a `FileJournal` on first use. All sit behind
//! `Box<dyn Journal + Send>`. Journal methods may touch disk: call them off
//! the UI thread.
//!
//! A [`Protector`] seals values on disk (the user's journal; see
//! [`FileJournal::open_protected`] and [`LazyJournal::with_protector`]).

mod entry;
pub mod file;
mod lazy;
mod protect;

pub use entry::{
    EntryStatus, Failure, HISTORY_CAP, JournalEntry, Operation, Page, Query, RecordOptions,
    Resolution, StaleValue, Transition, TransitionKind, ValueReader, find_stale, page_of,
};
pub use file::{
    CleanupProblem, CorruptionPolicy, FORMAT_VERSION, FileJournal, JournalConfig, OpenError,
    OpenReport, Retention, SalvageReport,
};
pub use lazy::LazyJournal;
pub use protect::{FakeProtector, FnProtector, ProtectError, Protector};

use op_core::{
    ApplyError, ChangeApplier, ChangeId, ChangeOp, ChangeRecord, ChangeState, NewChange, Scope,
    Timestamp,
};
use std::collections::HashMap;

/// Why a journal operation failed.
#[derive(Debug, PartialEq)]
#[non_exhaustive]
pub enum JournalError {
    /// No record has this id.
    NotFound(ChangeId),
    /// The record is irreversible.
    Irreversible(ChangeId),
    /// The record was already undone.
    AlreadyUndone(ChangeId),
    /// Applying the undo failed. `rolled_back` is true if every op already
    /// undone was successfully re-applied, leaving the system as it was.
    ApplyFailed {
        error: ApplyError,
        rolled_back: bool,
    },
    /// The journal's storage failed (persistent implementations only).
    Storage(String),
    /// Undo or redo found that a value is no longer what the journal
    /// recorded ("the setting has changed since"), so it wrote nothing over
    /// it. Returned by [`Journal::undo_checked`] and [`Journal::redo`];
    /// plain [`Journal::undo`] keeps reporting
    /// `ApplyFailed { error: ApplyError::Conflict(..) }`.
    StateChanged {
        id: ChangeId,
        stale: Vec<StaleValue>,
        /// True if nothing was left changed.
        rolled_back: bool,
    },
    /// Redo of a change that is not undone.
    NotUndone(ChangeId),
    /// The change's outcome is unknown (pending, interrupted by a crash, or
    /// partly undone); it must be resolved before undo or redo.
    Unsettled(ChangeId),
    /// The requested state change is not valid from the entry's state.
    InvalidTransition { id: ChangeId, reason: &'static str },
    /// This journal was opened read-only.
    ReadOnly,
    /// This journal does not support the operation.
    Unsupported(&'static str),
    /// The change's saved values are sealed and could not be opened, so it
    /// cannot be undone or redone here. Nothing was written or applied.
    ValuesUnavailable { id: ChangeId, reason: ProtectError },
}

impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JournalError::NotFound(id) => write!(f, "no change with id {}", id.0),
            JournalError::Irreversible(_) => f.write_str("this change cannot be undone"),
            JournalError::AlreadyUndone(_) => f.write_str("this change was already undone"),
            JournalError::ApplyFailed { error, rolled_back } => {
                write!(f, "{error}")?;
                if !rolled_back {
                    f.write_str(" (partially undone)")?;
                }
                Ok(())
            }
            JournalError::Storage(m) => write!(f, "journal storage error: {m}"),
            JournalError::StateChanged { stale, .. } => {
                f.write_str("the setting has changed since")?;
                if let Some(s) = stale.first() {
                    write!(f, " ({} {})", s.area, s.key)?;
                }
                Ok(())
            }
            JournalError::NotUndone(_) => f.write_str("this change is not undone"),
            JournalError::Unsettled(_) => {
                f.write_str("the outcome of this change is not known yet")
            }
            JournalError::InvalidTransition { reason, .. } => f.write_str(reason),
            JournalError::ReadOnly => f.write_str("this history is read-only"),
            JournalError::Unsupported(what) => write!(f, "{what} is not supported"),
            JournalError::ValuesUnavailable { reason, .. } => {
                write!(f, "this change cannot be undone here: {reason}")
            }
        }
    }
}

impl std::error::Error for JournalError {}

/// The undo journal.
pub trait Journal {
    /// Records a change that has just been applied. Assigns id and timestamp.
    fn record(&mut self, change: NewChange) -> Result<ChangeRecord, JournalError>;

    /// Every record, newest first.
    fn list(&self) -> Result<Vec<ChangeRecord>, JournalError>;

    /// One record.
    fn get(&self, id: ChangeId) -> Result<ChangeRecord, JournalError>;

    /// Undoes a record: applies its inverted ops (last op first) through
    /// `applier`, then marks it undone. If an op fails, the ops already
    /// undone are re-applied so the system is left as it was, and the record
    /// stays applied.
    fn undo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError>;

    /// One entry with its full state and history. Unlike [`Journal::get`],
    /// also finds pending, aborted and unknown entries.
    fn entry(&self, id: ChangeId) -> Result<JournalEntry, JournalError> {
        self.get(id)
            .map(|r| JournalEntry::from_record(r, Scope::User))
    }

    /// A page of history, newest first, filtered by area and scope.
    fn query(&self, q: &Query) -> Result<Page, JournalError> {
        let all = self.list()?;
        Ok(page_of(
            all.into_iter()
                .map(|r| JournalEntry::from_record(r, Scope::User)),
            q,
        ))
    }

    /// Undo that first reads every live value through `reader` and refuses
    /// with [`JournalError::StateChanged`] if any is no longer what the
    /// change left behind, so an old value is never written over a newer
    /// one. Appliers still compare-and-set while applying.
    fn undo_checked(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        reader: &mut dyn ValueReader,
    ) -> Result<ChangeRecord, JournalError> {
        let record = self.get(id)?;
        if record.can_undo() {
            let ops = record.undo_ops();
            let stale = find_stale(&ops, reader).map_err(|error| JournalError::ApplyFailed {
                error,
                rolled_back: true,
            })?;
            if !stale.is_empty() {
                return Err(JournalError::StateChanged {
                    id,
                    stale: stale.into_iter().map(|(s, _)| s).collect(),
                    rolled_back: true,
                });
            }
        }
        self.undo(id, applier)
    }

    /// Re-applies an undone change (compare-and-set against its recorded
    /// "before" values).
    fn redo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        let _ = (id, applier);
        Err(JournalError::Unsupported("redo"))
    }

    /// Records a change with extra options: its scope, an area for changes
    /// without ops, and opaque caller data (`ext`; the UI keeps the elevated
    /// helper's journal ids there). Journals that cannot store the options
    /// record the change without them.
    fn record_with_options(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
    ) -> Result<ChangeRecord, JournalError> {
        let _ = opts;
        self.record(change)
    }

    /// An id for this journal instance, so rows from two journals (whose
    /// change ids overlap) can be told apart. `0` if it has none.
    fn uid(&self) -> Result<u64, JournalError> {
        Ok(0)
    }

    /// True if this journal can be read but not written (another process
    /// owns it).
    fn read_only(&self) -> Result<bool, JournalError> {
        Ok(false)
    }

    /// `Some(reason)` if the change's values are sealed and could not be
    /// opened (another Windows account, a copied journal, damage): it is
    /// listed but cannot be undone or redone, and undo or redo returns
    /// [`JournalError::ValuesUnavailable`]. Such an entry reads as
    /// irreversible, so show this reason instead of "cannot be undone".
    fn values_unavailable(&self, id: ChangeId) -> Result<Option<ProtectError>, JournalError> {
        let _ = id;
        Ok(None)
    }

    /// One line on files the journal could not erase, seal or tidy, or on a
    /// compaction that failed; `None` if all is well (or the journal is not
    /// open). Not an error: changes are still recorded, and the journal
    /// tries again at its next open. Names files only, never a value or a
    /// folder, so it can be shown or logged as is.
    fn maintenance_problem(&self) -> Option<String> {
        None
    }
}

/// A source of timestamps, so tests can be deterministic.
pub trait Clock {
    fn now(&self) -> Timestamp;
}

/// The wall clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Routes each op to the applier registered for its area.
#[derive(Default)]
pub struct AreaRouter {
    appliers: HashMap<String, Box<dyn ChangeApplier + Send>>,
}

impl AreaRouter {
    pub fn new() -> AreaRouter {
        AreaRouter::default()
    }

    /// Registers `applier` for `area` (replacing any previous one).
    pub fn register(&mut self, area: impl Into<String>, applier: Box<dyn ChangeApplier + Send>) {
        self.appliers.insert(area.into(), applier);
    }
}

impl std::fmt::Debug for AreaRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AreaRouter")
            .field("areas", &self.appliers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ChangeApplier for AreaRouter {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        match self.appliers.get_mut(&op.area) {
            Some(a) => a.apply(op),
            None => Err(ApplyError::UnknownArea(op.area.clone())),
        }
    }
}

/// Applies `ops` in order; on failure re-applies the inverses of the ops
/// that succeeded, newest first. Shared by every journal implementation.
pub fn apply_all_or_roll_back(
    ops: &[ChangeOp],
    applier: &mut dyn ChangeApplier,
) -> Result<(), JournalError> {
    apply_ops(ops, applier).map_err(|f| JournalError::ApplyFailed {
        error: f.error,
        rolled_back: f.rolled_back,
    })
}

/// Which op failed in [`apply_ops`].
pub(crate) struct ApplyFailure {
    pub index: usize,
    pub error: ApplyError,
    pub rolled_back: bool,
}

pub(crate) fn apply_ops(
    ops: &[ChangeOp],
    applier: &mut dyn ChangeApplier,
) -> Result<(), ApplyFailure> {
    for (i, op) in ops.iter().enumerate() {
        if let Err(error) = applier.apply(op) {
            let rolled_back = ops[..i]
                .iter()
                .rev()
                .all(|done| applier.apply(&done.inverse()).is_ok());
            return Err(ApplyFailure {
                index: i,
                error,
                rolled_back,
            });
        }
    }
    Ok(())
}

/// The error for a failed undo or redo. `typed` turns an applier conflict
/// into [`JournalError::StateChanged`].
pub(crate) fn failure_to_error(
    id: ChangeId,
    ops: &[ChangeOp],
    f: ApplyFailure,
    typed: bool,
) -> JournalError {
    match (&f.error, ops.get(f.index)) {
        (ApplyError::Conflict(_), Some(op)) if typed => JournalError::StateChanged {
            id,
            stale: vec![StaleValue {
                area: op.area.clone(),
                key: op.key.clone(),
                expected: op.before.clone(),
                actual: None,
            }],
            rolled_back: f.rolled_back,
        },
        _ => JournalError::ApplyFailed {
            error: f.error,
            rolled_back: f.rolled_back,
        },
    }
}

/// A journal held in memory. Lost when the app exits.
#[derive(Debug)]
pub struct MemoryJournal<C: Clock = SystemClock> {
    records: Vec<ChangeRecord>,
    next_id: u64,
    clock: C,
}

impl MemoryJournal<SystemClock> {
    pub fn new() -> Self {
        MemoryJournal::with_clock(SystemClock)
    }
}

impl Default for MemoryJournal<SystemClock> {
    fn default() -> Self {
        MemoryJournal::new()
    }
}

impl<C: Clock> MemoryJournal<C> {
    pub fn with_clock(clock: C) -> Self {
        MemoryJournal {
            records: Vec::new(),
            next_id: 1,
            clock,
        }
    }

    fn find_mut(&mut self, id: ChangeId) -> Result<&mut ChangeRecord, JournalError> {
        self.records
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or(JournalError::NotFound(id))
    }

    fn undo_inner(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        typed: bool,
    ) -> Result<ChangeRecord, JournalError> {
        let now = self.clock.now();
        let record = self.find_mut(id)?;
        if record.reversibility == op_core::Reversibility::Irreversible {
            return Err(JournalError::Irreversible(id));
        }
        if record.state != ChangeState::Applied {
            return Err(JournalError::AlreadyUndone(id));
        }
        let ops = record.undo_ops();
        apply_ops(&ops, applier).map_err(|f| failure_to_error(id, &ops, f, typed))?;
        record.state = ChangeState::Undone { at: now };
        Ok(record.clone())
    }
}

impl<C: Clock> Journal for MemoryJournal<C> {
    fn record(&mut self, change: NewChange) -> Result<ChangeRecord, JournalError> {
        let record = ChangeRecord {
            id: ChangeId(self.next_id),
            timestamp: self.clock.now(),
            description: change.description,
            reversibility: change.reversibility,
            ops: change.ops,
            state: ChangeState::Applied,
        };
        self.next_id += 1;
        self.records.push(record.clone());
        Ok(record)
    }

    fn list(&self) -> Result<Vec<ChangeRecord>, JournalError> {
        Ok(self.records.iter().rev().cloned().collect())
    }

    fn get(&self, id: ChangeId) -> Result<ChangeRecord, JournalError> {
        self.records
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .ok_or(JournalError::NotFound(id))
    }

    fn undo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        self.undo_inner(id, applier, false)
    }

    fn undo_checked(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        reader: &mut dyn ValueReader,
    ) -> Result<ChangeRecord, JournalError> {
        let record = self.get(id)?;
        if record.can_undo() {
            let stale = find_stale(&record.undo_ops(), reader).map_err(|error| {
                JournalError::ApplyFailed {
                    error,
                    rolled_back: true,
                }
            })?;
            if !stale.is_empty() {
                return Err(JournalError::StateChanged {
                    id,
                    stale: stale.into_iter().map(|(s, _)| s).collect(),
                    rolled_back: true,
                });
            }
        }
        self.undo_inner(id, applier, true)
    }

    fn redo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        let record = self.find_mut(id)?;
        if record.reversibility == op_core::Reversibility::Irreversible {
            return Err(JournalError::Irreversible(id));
        }
        if record.state == ChangeState::Applied {
            return Err(JournalError::NotUndone(id));
        }
        let ops = record.ops.clone();
        apply_ops(&ops, applier).map_err(|f| failure_to_error(id, &ops, f, true))?;
        record.state = ChangeState::Applied;
        Ok(record.clone())
    }
}

/// A fake applier for tests: a key-value store per `(area, key)` that
/// enforces compare-and-set on `before`, and can be told to fail. Also a
/// [`ValueReader`] over the same store.
#[derive(Debug, Default)]
pub struct FakeApplier {
    pub values: HashMap<(String, String), op_core::Value>,
    /// Keys whose writes fail.
    pub fail_keys: Vec<String>,
    /// Every op applied, in order.
    pub log: Vec<ChangeOp>,
}

impl ChangeApplier for FakeApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        if self.fail_keys.contains(&op.key) {
            return Err(ApplyError::Failed(format!("write to {} failed", op.key)));
        }
        let slot = (op.area.clone(), op.key.clone());
        let current = self
            .values
            .get(&slot)
            .cloned()
            .unwrap_or(op_core::Value::Absent);
        if current != op.before {
            return Err(ApplyError::Conflict(op.key.clone()));
        }
        self.values.insert(slot, op.after.clone());
        self.log.push(op.clone());
        Ok(())
    }
}

impl ValueReader for FakeApplier {
    fn read(&mut self, op: &ChangeOp) -> Result<op_core::Value, ApplyError> {
        Ok(self
            .values
            .get(&(op.area.clone(), op.key.clone()))
            .cloned()
            .unwrap_or(op_core::Value::Absent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_core::{Scope, Value};
    use std::cell::Cell;

    struct TickClock(Cell<u64>);
    impl Clock for TickClock {
        fn now(&self) -> Timestamp {
            let t = self.0.get();
            self.0.set(t + 1);
            Timestamp(t)
        }
    }

    fn op(key: &str, before: i64, after: i64) -> ChangeOp {
        ChangeOp {
            area: "test".into(),
            key: key.into(),
            scope: Scope::User,
            before: Value::Int(before),
            after: Value::Int(after),
        }
    }

    /// Applies `ops` forward to `fake` so the fake matches "after" state.
    fn apply_forward(fake: &mut FakeApplier, ops: &[ChangeOp]) {
        for o in ops {
            fake.values
                .insert((o.area.clone(), o.key.clone()), o.after.clone());
        }
    }

    #[test]
    fn record_assigns_ids_and_lists_newest_first() {
        let mut j = MemoryJournal::with_clock(TickClock(Cell::new(100)));
        let a = j.record(NewChange::reversible("a", vec![])).unwrap();
        let b = j.record(NewChange::irreversible("b")).unwrap();
        assert_eq!(a.id, ChangeId(1));
        assert_eq!(b.id, ChangeId(2));
        assert_eq!(a.timestamp, Timestamp(100));
        let list = j.list().unwrap();
        assert_eq!(list.iter().map(|r| r.id.0).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(j.get(ChangeId(1)).unwrap().description, "a");
        assert_eq!(j.get(ChangeId(9)), Err(JournalError::NotFound(ChangeId(9))));
    }

    #[test]
    fn undo_restores_values_in_reverse_order() {
        let ops = vec![op("x", 1, 2), op("y", 3, 4)];
        let mut fake = FakeApplier::default();
        apply_forward(&mut fake, &ops);
        let mut j = MemoryJournal::new();
        let rec = j.record(NewChange::reversible("two", ops)).unwrap();

        let undone = j.undo(rec.id, &mut fake).unwrap();
        assert!(matches!(undone.state, ChangeState::Undone { .. }));
        assert_eq!(
            fake.log.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(),
            ["y", "x"]
        );
        assert_eq!(fake.values[&("test".into(), "x".into())], Value::Int(1));
        assert_eq!(fake.values[&("test".into(), "y".into())], Value::Int(3));
        assert_eq!(
            j.undo(rec.id, &mut fake),
            Err(JournalError::AlreadyUndone(rec.id))
        );
    }

    #[test]
    fn irreversible_cannot_be_undone() {
        let mut j = MemoryJournal::new();
        let rec = j.record(NewChange::irreversible("uninstall")).unwrap();
        let mut fake = FakeApplier::default();
        assert_eq!(
            j.undo(rec.id, &mut fake),
            Err(JournalError::Irreversible(rec.id))
        );
    }

    #[test]
    fn failed_undo_rolls_back_and_stays_applied() {
        let ops = vec![op("x", 1, 2), op("y", 3, 4)];
        let mut fake = FakeApplier::default();
        apply_forward(&mut fake, &ops);
        fake.fail_keys.push("x".into());
        let mut j = MemoryJournal::new();
        let rec = j.record(NewChange::reversible("two", ops)).unwrap();

        let err = j.undo(rec.id, &mut fake).unwrap_err();
        assert!(matches!(
            err,
            JournalError::ApplyFailed {
                rolled_back: true,
                ..
            }
        ));
        // y was undone then re-applied; the system is back to "after".
        assert_eq!(fake.values[&("test".into(), "y".into())], Value::Int(4));
        assert_eq!(j.get(rec.id).unwrap().state, ChangeState::Applied);
    }

    #[test]
    fn conflict_is_reported() {
        let ops = vec![op("x", 1, 2)];
        let mut fake = FakeApplier::default();
        fake.values
            .insert(("test".into(), "x".into()), Value::Int(99));
        let mut j = MemoryJournal::new();
        let rec = j.record(NewChange::reversible("x", ops)).unwrap();
        let err = j.undo(rec.id, &mut fake).unwrap_err();
        assert!(matches!(
            err,
            JournalError::ApplyFailed {
                error: ApplyError::Conflict(_),
                ..
            }
        ));
    }

    #[test]
    fn router_dispatches_by_area() {
        let mut router = AreaRouter::new();
        router.register("test", Box::new(FakeApplier::default()));
        let mut o = op("x", 0, 1);
        o.before = Value::Absent;
        assert!(router.apply(&o).is_ok());
        o.area = "nope".into();
        assert_eq!(
            router.apply(&o),
            Err(ApplyError::UnknownArea("nope".into()))
        );
    }

    #[test]
    fn memory_journal_redo_and_checked_undo() {
        let ops = vec![op("x", 1, 2)];
        let mut fake = FakeApplier::default();
        apply_forward(&mut fake, &ops);
        let mut j = MemoryJournal::new();
        let rec = j.record(NewChange::reversible("x", ops)).unwrap();
        assert_eq!(
            j.redo(rec.id, &mut fake),
            Err(JournalError::NotUndone(rec.id))
        );

        fake.values
            .insert(("test".into(), "x".into()), Value::Int(9));
        let mut reader = FakeApplier {
            values: fake.values.clone(),
            ..FakeApplier::default()
        };
        match j.undo_checked(rec.id, &mut fake, &mut reader) {
            Err(JournalError::StateChanged { stale, .. }) => {
                assert_eq!(stale[0].actual, Some(Value::Int(9)));
                assert_eq!(stale[0].expected, Value::Int(2));
            }
            other => panic!("{other:?}"),
        }
        fake.values
            .insert(("test".into(), "x".into()), Value::Int(2));
        let mut reader = FakeApplier {
            values: fake.values.clone(),
            ..FakeApplier::default()
        };
        j.undo_checked(rec.id, &mut fake, &mut reader).unwrap();
        assert_eq!(fake.values[&("test".into(), "x".into())], Value::Int(1));
        j.redo(rec.id, &mut fake).unwrap();
        assert_eq!(fake.values[&("test".into(), "x".into())], Value::Int(2));
        assert_eq!(j.get(rec.id).unwrap().state, ChangeState::Applied);
    }

    #[test]
    fn default_query_pages_any_journal() {
        let mut j = MemoryJournal::new();
        for i in 0..5 {
            j.record(NewChange::irreversible(format!("c{i}"))).unwrap();
        }
        let q = Query {
            limit: 2,
            ..Query::default()
        };
        let p = j.query(&q).unwrap();
        assert_eq!(p.entries.iter().map(|e| e.id.0).collect::<Vec<_>>(), [5, 4]);
        assert_eq!(p.next, Some(ChangeId(4)));
        assert_eq!(j.entry(ChangeId(1)).unwrap().description, "c0");
    }

    #[test]
    fn journal_is_object_safe() {
        let mut j: Box<dyn Journal + Send> = Box::new(MemoryJournal::new());
        j.record(NewChange::irreversible("x")).unwrap();
        assert_eq!(j.list().unwrap().len(), 1);
    }
}
