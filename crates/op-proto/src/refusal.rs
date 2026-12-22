//! The helper's refusal sentences that the UI acts on. The helper sends
//! them as `HelperError::PolicyDenied { reason }`; the UI compares `reason`
//! with these constants (never with its own copies), so a change of wording
//! here changes both sides together.

/// Undo of a record whose outcome is unknown and whose change has not shown
/// (yet): it may still land, for example after a restart. Nothing was
/// written; the record stays unknown.
pub const NOT_YET: &str = "that change has not taken effect (it may still, for example after a restart), so there is nothing to undo yet";

/// Undo or redo of a change whose earlier undo (or redo) has an unknown
/// outcome that has not shown (yet). Nothing was written.
pub const UNDO_NOT_YET: &str = "an earlier undo of this change has not taken effect yet (it may still, for example after a restart); it is not repeated";

/// Undo of a change whose latest undo is in effect, including an earlier
/// undo (or, through a redo, an earlier redo) that was not confirmed when
/// it was sent and has landed since: the UI marks the entry as undone
/// (after a redo: as applied).
pub const ALREADY_UNDONE: &str = "that change was already undone";

/// Redo of a change that is in effect (never undone, or already redone):
/// the UI marks the entry as applied.
pub const NOT_UNDONE: &str = "that change is not undone";

/// Undo of a record that never took effect (aborted).
pub const NEVER_APPLIED: &str = "that change was never applied";

/// Undo of an IPv4 change that repaired an incomplete adapter: that state
/// is not restored.
pub const REPAIR_NOT_UNDONE: &str = "this change repaired the adapter's IPv4 settings (they had no address, or kept a gateway from an earlier manual setting); that state is not restored";
