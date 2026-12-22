//! The journal's own view of a change: richer than [`op_core::ChangeRecord`].
//!
//! `op_core::ChangeState` only knows `Applied` and `Undone`. A durable
//! journal also has to say "the outcome is unknown" (a crash between writing
//! an intent and its result), "undo was tried and failed", and "redone".
//! [`JournalEntry`] carries that, plus the transition history, and projects
//! back to a [`ChangeRecord`] for the original [`crate::Journal`] methods.

use op_core::{
    ApplyError, ChangeId, ChangeOp, ChangeRecord, ChangeState, NewChange, Reversibility, Scope,
    Timestamp, Value,
};

/// How many transitions an entry keeps (oldest dropped first), so an entry
/// undone and redone many times cannot grow without bound.
pub const HISTORY_CAP: usize = 32;

/// Where a recorded change stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStatus {
    /// An intent was recorded before applying (write-ahead, used by the
    /// elevated helper) and no outcome has been recorded yet.
    Pending,
    /// In effect.
    Applied,
    /// A pending change that was never applied.
    Aborted,
    /// Undone.
    Undone { at: Timestamp },
    /// The system may be anywhere between before and after: an undo or redo
    /// failed part-way and could not be rolled back, or a reconciler could
    /// not tell. Never offered for undo or redo; needs [`Resolution`].
    Unknown,
}

/// An undo or redo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Undo,
    Redo,
}

/// Why an undo or redo did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The live value no longer matched the recorded one, so nothing was
    /// written over it. `keys` are the op keys that had changed.
    StateChanged { keys: Vec<String> },
    /// The applier failed. `rolled_back` is true if the ops already applied
    /// were put back, leaving the system as it was.
    Apply { message: String, rolled_back: bool },
}

/// How an unsettled entry was settled by someone who could read live state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Applied,
    Undone,
    Aborted,
    Unknown,
}

/// One state change of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    Committed,
    Aborted { reason: String },
    UndoStarted,
    Undone,
    UndoFailed { failure: Failure },
    RedoStarted,
    Redone,
    RedoFailed { failure: Failure },
    Resolved { to: Resolution },
}

/// A timestamped state change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub at: Timestamp,
    pub kind: TransitionKind,
}

/// Extra data for [`crate::FileJournal::record_with`] and
/// [`crate::FileJournal::begin`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordOptions {
    /// The entry's scope. Default: `Machine` if any op is machine-scoped,
    /// otherwise the journal's own scope.
    pub scope: Option<Scope>,
    /// An area for filtering when the change has no ops (irreversible
    /// changes carry none), e.g. `apps.uninstall`.
    pub area: Option<String>,
    /// Opaque caller data stored with the entry (the helper keeps the
    /// acting user's SID, its request kind and payload file name here).
    pub ext: Option<Vec<u8>>,
}

/// A change as the journal knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    pub id: ChangeId,
    pub timestamp: Timestamp,
    pub description: String,
    pub reversibility: Reversibility,
    pub ops: Vec<ChangeOp>,
    pub scope: Scope,
    pub area: Option<String>,
    pub ext: Option<Vec<u8>>,
    pub status: EntryStatus,
    /// An undo or redo whose start was recorded but whose outcome was not:
    /// the app stopped in between. Retrying is safe (the applier compares
    /// against the recorded values), and `undo_checked` settles it when the
    /// live values already match.
    pub in_flight: Option<Operation>,
    /// State changes after recording, oldest first (at most
    /// [`HISTORY_CAP`]).
    pub history: Vec<Transition>,
}

impl JournalEntry {
    pub(crate) fn new(
        id: ChangeId,
        timestamp: Timestamp,
        change: NewChange,
        opts: RecordOptions,
        journal_scope: Scope,
        status: EntryStatus,
    ) -> JournalEntry {
        let scope = opts
            .scope
            .unwrap_or_else(|| derive_scope(&change.ops, journal_scope));
        JournalEntry {
            id,
            timestamp,
            description: change.description,
            reversibility: change.reversibility,
            ops: change.ops,
            scope,
            area: opts.area,
            ext: opts.ext,
            status,
            in_flight: None,
            history: Vec::new(),
        }
    }

    /// Converts a record from a journal that only has the basic model.
    pub fn from_record(record: ChangeRecord, journal_scope: Scope) -> JournalEntry {
        let status = match record.state {
            ChangeState::Applied => EntryStatus::Applied,
            ChangeState::Undone { at } => EntryStatus::Undone { at },
        };
        let scope = derive_scope(&record.ops, journal_scope);
        JournalEntry {
            id: record.id,
            timestamp: record.timestamp,
            description: record.description,
            reversibility: record.reversibility,
            ops: record.ops,
            scope,
            area: None,
            ext: None,
            status,
            in_flight: None,
            history: Vec::new(),
        }
    }

    /// True if undo may be offered. Irreversible entries never are.
    pub fn can_undo(&self) -> bool {
        self.reversibility == Reversibility::Reversible
            && self.status == EntryStatus::Applied
            && self.in_flight != Some(Operation::Redo)
    }

    /// True if redo may be offered.
    pub fn can_redo(&self) -> bool {
        self.reversibility == Reversibility::Reversible
            && matches!(self.status, EntryStatus::Undone { .. })
            && self.in_flight != Some(Operation::Undo)
    }

    /// False while the outcome of something is unknown.
    pub fn is_settled(&self) -> bool {
        self.in_flight.is_none()
            && !matches!(self.status, EntryStatus::Pending | EntryStatus::Unknown)
    }

    /// The basic record, for entries the basic model can describe (applied
    /// or undone). `None` for pending, aborted and unknown entries.
    pub fn to_change_record(&self) -> Option<ChangeRecord> {
        let state = match self.status {
            EntryStatus::Applied => ChangeState::Applied,
            EntryStatus::Undone { at } => ChangeState::Undone { at },
            EntryStatus::Pending | EntryStatus::Aborted | EntryStatus::Unknown => return None,
        };
        Some(ChangeRecord {
            id: self.id,
            timestamp: self.timestamp,
            description: self.description.clone(),
            reversibility: self.reversibility,
            ops: self.ops.clone(),
            state,
        })
    }

    /// The ops that undo this change: each inverted, last first.
    pub fn undo_ops(&self) -> Vec<ChangeOp> {
        self.ops.iter().rev().map(ChangeOp::inverse).collect()
    }

    /// True if `area` names this entry's area or one of its ops' areas, or
    /// a dotted prefix of one (`network` matches `network.dns`).
    pub fn touches_area(&self, area: &str) -> bool {
        let hit = |a: &str| {
            a == area
                || (a.len() > area.len() && a.starts_with(area) && a.as_bytes()[area.len()] == b'.')
        };
        self.area.as_deref().is_some_and(hit) || self.ops.iter().any(|o| hit(&o.area))
    }

    /// Applies one state change, or says why it is not valid from the
    /// current state. Used both live and when replaying the log, so the
    /// history after a reopen is exactly what happened.
    pub(crate) fn apply(&mut self, t: Transition) -> Result<(), &'static str> {
        use EntryStatus as S;
        use TransitionKind as K;
        let reversible = self.reversibility == Reversibility::Reversible;
        match &t.kind {
            K::Committed => {
                if self.status != S::Pending {
                    return Err("commit of a change that is not pending");
                }
                self.status = S::Applied;
            }
            K::Aborted { .. } => {
                if self.status != S::Pending {
                    return Err("abort of a change that is not pending");
                }
                self.status = S::Aborted;
            }
            K::UndoStarted => {
                if !reversible || self.status != S::Applied {
                    return Err("undo of a change that is not applied");
                }
                self.in_flight = Some(Operation::Undo);
            }
            K::Undone => {
                if self.in_flight != Some(Operation::Undo) {
                    return Err("undo finished without starting");
                }
                self.status = S::Undone { at: t.at };
                self.in_flight = None;
            }
            K::UndoFailed { failure } => {
                if !reversible || self.status != S::Applied {
                    return Err("failed undo of a change that is not applied");
                }
                self.in_flight = None;
                if matches!(
                    failure,
                    Failure::Apply {
                        rolled_back: false,
                        ..
                    }
                ) {
                    self.status = S::Unknown;
                }
            }
            K::RedoStarted => {
                if !reversible || !matches!(self.status, S::Undone { .. }) {
                    return Err("redo of a change that is not undone");
                }
                self.in_flight = Some(Operation::Redo);
            }
            K::Redone => {
                if self.in_flight != Some(Operation::Redo) {
                    return Err("redo finished without starting");
                }
                self.status = S::Applied;
                self.in_flight = None;
            }
            K::RedoFailed { failure } => {
                if !reversible || !matches!(self.status, S::Undone { .. }) {
                    return Err("failed redo of a change that is not undone");
                }
                self.in_flight = None;
                if matches!(
                    failure,
                    Failure::Apply {
                        rolled_back: false,
                        ..
                    }
                ) {
                    self.status = S::Unknown;
                }
            }
            K::Resolved { to } => {
                if self.is_settled() {
                    return Err("resolution of a settled change");
                }
                self.status = match to {
                    Resolution::Applied => S::Applied,
                    Resolution::Undone => S::Undone { at: t.at },
                    Resolution::Aborted => S::Aborted,
                    Resolution::Unknown => S::Unknown,
                };
                self.in_flight = None;
            }
        }
        self.history.push(t);
        if self.history.len() > HISTORY_CAP {
            let excess = self.history.len() - HISTORY_CAP;
            self.history.drain(..excess);
        }
        Ok(())
    }
}

fn derive_scope(ops: &[ChangeOp], journal_scope: Scope) -> Scope {
    if ops.iter().any(|o| o.scope == Scope::Machine) {
        Scope::Machine
    } else if ops.is_empty() {
        journal_scope
    } else {
        Scope::User
    }
}

/// A history query: newest first, optionally filtered, one page at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Only entries touching this area (or a dotted sub-area of it).
    pub area: Option<String>,
    /// Only entries of this scope.
    pub scope: Option<Scope>,
    /// Only entries older than this id: pass the previous [`Page::next`].
    pub before: Option<ChangeId>,
    /// Page size (at least 1).
    pub limit: usize,
}

impl Default for Query {
    fn default() -> Query {
        Query {
            area: None,
            scope: None,
            before: None,
            limit: 50,
        }
    }
}

impl Query {
    pub fn matches(&self, e: &JournalEntry) -> bool {
        self.before.is_none_or(|b| e.id < b)
            && self.scope.is_none_or(|s| e.scope == s)
            && self.area.as_deref().is_none_or(|a| e.touches_area(a))
    }
}

/// One page of a [`Query`].
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// Newest first.
    pub entries: Vec<JournalEntry>,
    /// `Some` if there are more: pass it as the next query's `before`.
    pub next: Option<ChangeId>,
}

/// Pages `newest_first` with `q`.
pub fn page_of(newest_first: impl Iterator<Item = JournalEntry>, q: &Query) -> Page {
    let limit = q.limit.max(1);
    let mut entries: Vec<JournalEntry> = newest_first
        .filter(|e| q.matches(e))
        .take(limit + 1)
        .collect();
    let next = if entries.len() > limit {
        entries.truncate(limit);
        entries.last().map(|e| e.id)
    } else {
        None
    };
    Page { entries, next }
}

/// A value that was not what the journal recorded, so undo did not write.
/// `Debug` names the setting but not the values, which may be secrets.
#[derive(Clone, PartialEq)]
pub struct StaleValue {
    pub area: String,
    pub key: String,
    /// The value the change left behind (what undo expected to find).
    pub expected: Value,
    /// The live value, when it was read before trying; `None` when the
    /// applier reported the conflict itself.
    pub actual: Option<Value>,
}

impl std::fmt::Debug for StaleValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaleValue")
            .field("area", &self.area)
            .field("key", &self.key)
            .field("expected", &"<hidden>")
            .field("actual", &self.actual.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

/// Reads live values, so the journal can check before writing that nothing
/// changed since it recorded a change. Implemented next to each area's
/// applier; `op_core::ChangeApplier` has no read method.
pub trait ValueReader {
    /// The current value of `op.key` in `op.area`, for `op.scope`.
    fn read(&mut self, op: &ChangeOp) -> Result<Value, ApplyError>;
}

/// Compares each op's expected current value (`op.before`) with the live
/// one. Returns the stale ones, or the read error.
pub fn find_stale(
    ops: &[ChangeOp],
    reader: &mut dyn ValueReader,
) -> Result<Vec<(StaleValue, Value)>, ApplyError> {
    let mut stale = Vec::new();
    for op in ops {
        let actual = reader.read(op)?;
        if actual != op.before {
            stale.push((
                StaleValue {
                    area: op.area.clone(),
                    key: op.key.clone(),
                    expected: op.before.clone(),
                    actual: Some(actual.clone()),
                },
                op.after.clone(),
            ));
        }
    }
    Ok(stale)
}
