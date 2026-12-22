//! The change and undo model.
//!
//! Every change OxidePanel makes is described by a [`NewChange`]: a sentence
//! for the user, whether it can be undone, and a list of [`ChangeOp`]s. Each
//! op records the value it replaced and the value it wrote, as plain
//! serialisable data, so the undo journal can persist it and invert it later
//! without holding any closure.
//!
//! Ops are keyed by *area* (a dotted string such as `power.plan`), and each
//! area supplies a [`ChangeApplier`] that knows how to write values for its
//! own keys. There is deliberately no central enum of every possible change:
//! a page worker adds an area and an applier without touching shared code.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A journal-assigned change id, unique within one journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChangeId(pub u64);

/// Milliseconds since the Unix epoch, UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Timestamp(pub u64);

impl Timestamp {
    /// The current wall-clock time.
    pub fn now() -> Timestamp {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Timestamp(ms)
    }
}

/// Whether a change can be undone from the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reversibility {
    /// Undo restores the previous values exactly.
    Reversible,
    /// Cannot be undone (uninstalling an app, deleting a Wi-Fi profile).
    /// Only these changes ask for confirmation before they run.
    Irreversible,
}

/// Who may apply an op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Per-user state (HKCU, user environment, per-user startup). Written by
    /// the unelevated UI process, never by the helper.
    User,
    /// Machine-wide state. Written only by the elevated helper, through a
    /// typed `op-proto` request.
    Machine,
}

/// A value before or after a change. Areas choose the variant that fits
/// their key; [`Value::Absent`] means "did not exist" (so undoing a creation
/// deletes, and undoing a deletion recreates).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Absent,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Text(String),
    TextList(Vec<String>),
    Bytes(Vec<u8>),
}

/// One reversible write: `key` in `area` went from `before` to `after`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangeOp {
    /// The area that owns `key` and has a [`ChangeApplier`], e.g. `power.plan`.
    pub area: String,
    /// The area's own key, e.g. the adapter GUID plus `dns`. Interpreted only
    /// by the area's applier, which must validate it.
    pub key: String,
    pub scope: Scope,
    pub before: Value,
    pub after: Value,
}

impl ChangeOp {
    /// The op that undoes this one.
    pub fn inverse(&self) -> ChangeOp {
        ChangeOp {
            area: self.area.clone(),
            key: self.key.clone(),
            scope: self.scope,
            before: self.after.clone(),
            after: self.before.clone(),
        }
    }
}

/// A change about to be recorded. The journal assigns id and timestamp.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewChange {
    /// One sentence for the user: "Set DNS for Wi-Fi to 1.1.1.1".
    pub description: String,
    pub reversibility: Reversibility,
    /// The writes, in the order they were applied.
    pub ops: Vec<ChangeOp>,
}

impl NewChange {
    /// A reversible change.
    pub fn reversible(description: impl Into<String>, ops: Vec<ChangeOp>) -> NewChange {
        NewChange {
            description: description.into(),
            reversibility: Reversibility::Reversible,
            ops,
        }
    }

    /// An irreversible change (recorded for history only).
    pub fn irreversible(description: impl Into<String>) -> NewChange {
        NewChange {
            description: description.into(),
            reversibility: Reversibility::Irreversible,
            ops: Vec::new(),
        }
    }
}

/// Whether a recorded change is still in effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeState {
    Applied,
    Undone { at: Timestamp },
}

/// A change as stored in the journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangeRecord {
    pub id: ChangeId,
    pub timestamp: Timestamp,
    pub description: String,
    pub reversibility: Reversibility,
    pub ops: Vec<ChangeOp>,
    pub state: ChangeState,
}

impl ChangeRecord {
    /// True if the journal may undo this record now.
    pub fn can_undo(&self) -> bool {
        self.reversibility == Reversibility::Reversible && self.state == ChangeState::Applied
    }

    /// The ops that undo this change: each op inverted, last op first.
    pub fn undo_ops(&self) -> Vec<ChangeOp> {
        self.ops.iter().rev().map(ChangeOp::inverse).collect()
    }
}

/// Why an applier could not apply an op.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// No applier is registered for the op's area.
    UnknownArea(String),
    /// The applier rejected the key or value as invalid.
    Invalid(String),
    /// The current value is no longer `before` (someone else changed it), so
    /// applying would clobber their change.
    Conflict(String),
    /// The write failed.
    Failed(String),
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApplyError::UnknownArea(a) => write!(f, "no applier for area `{a}`"),
            ApplyError::Invalid(m) => write!(f, "invalid change: {m}"),
            ApplyError::Conflict(m) => write!(f, "value changed elsewhere: {m}"),
            ApplyError::Failed(m) => write!(f, "could not apply change: {m}"),
        }
    }
}

impl std::error::Error for ApplyError {}

/// Writes [`ChangeOp`]s for one or more areas. Implementations validate the
/// key and value, should check that the current value still equals
/// `op.before` (returning [`ApplyError::Conflict`] otherwise), and must route
/// [`Scope::Machine`] ops through the elevated helper.
///
/// Called off the UI thread.
pub trait ChangeApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(key: &str, before: i64, after: i64) -> ChangeOp {
        ChangeOp {
            area: "test.area".into(),
            key: key.into(),
            scope: Scope::User,
            before: Value::Int(before),
            after: Value::Int(after),
        }
    }

    #[test]
    fn inverse_swaps_values() {
        let o = op("k", 1, 2);
        let inv = o.inverse();
        assert_eq!(inv.before, Value::Int(2));
        assert_eq!(inv.after, Value::Int(1));
        assert_eq!(inv.inverse(), o);
    }

    #[test]
    fn undo_ops_reverse_order() {
        let rec = ChangeRecord {
            id: ChangeId(1),
            timestamp: Timestamp(0),
            description: "two".into(),
            reversibility: Reversibility::Reversible,
            ops: vec![op("a", 1, 2), op("b", 3, 4)],
            state: ChangeState::Applied,
        };
        let undo = rec.undo_ops();
        assert_eq!(undo[0].key, "b");
        assert_eq!(undo[0].after, Value::Int(3));
        assert_eq!(undo[1].key, "a");
        assert!(rec.can_undo());
    }

    #[test]
    fn irreversible_cannot_undo() {
        let rec = ChangeRecord {
            id: ChangeId(1),
            timestamp: Timestamp(0),
            description: "uninstall".into(),
            reversibility: Reversibility::Irreversible,
            ops: vec![],
            state: ChangeState::Applied,
        };
        assert!(!rec.can_undo());
    }
}
