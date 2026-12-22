//! The elevated helper, seen from the UI: one session for the whole run.
//!
//! - [`HelperSession`] is the single owner of the helper connection. The
//!   first request that needs administrator rights launches the helper (one
//!   UAC prompt); the connection then stays until the app closes. If the
//!   helper dies, the next request launches it again, with a new prompt.
//! - Every request is converted from the op-win shim that asked for it
//!   ([`convert`]) and validated **before** the session is touched, so a
//!   request the helper would refuse never raises a prompt.
//! - [`channels`] implements each op-win area's "machine write" trait over the
//!   session, so pages keep calling op-win and need no helper code.
//! - [`capture`] collects the helper journal ids of the changes a write
//!   made, so the UI journal can store them and route undo to the helper.
//!
//! Launching sits behind [`HelperLauncher`]. The real launcher (`launch.rs`)
//! is not compiled into tests; tests use [`testing::InProcess`], which runs
//! the real handshake, frames and handler over an in-memory pipe against fake
//! backends.

pub mod channels;
pub mod convert;
#[cfg(all(windows, not(test)))]
mod launch;
#[cfg(windows)]
pub mod start;
pub mod status;
#[cfg(test)]
pub mod testing;

pub use status::admin_status;

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use op_proto::{HelperError, MAX_FRAME_LEN, Reply, Request, WriteRecord};

/// Why a request to the helper did not produce a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The helper may not be started here: a development build without the
    /// owner's opt-in, or no protected install. Pages show their "needs
    /// administrator" state.
    NotAllowed(String),
    /// The user declined the UAC prompt. Nothing changed.
    Declined,
    /// The helper started but this build cannot use it, or it could not
    /// start at all. Nothing changed. The sentence shown, whole (details go
    /// to the log).
    StartFailed(String),
    /// The helper speaks another protocol version. Sticky for this run:
    /// launching again would only prompt again.
    VersionMismatch { helper_version: u32 },
    /// The helper stopped or hung while a request was in flight. The change
    /// may or may not have been made; the session is dropped and the next
    /// request starts a new helper.
    Lost,
    /// The helper had already stopped (its process had exited) before this
    /// request was sent, and nothing of the same write had been made: the
    /// request never left the app, so nothing changed. The session is
    /// dropped as for [`Failure::Lost`], and the next change asks again.
    Unsent,
    /// The helper (or the conversion before it) refused this request. The
    /// session continues.
    Refused(HelperError),
    /// The request cannot be expressed in the helper's closed request set
    /// (an owner decision is pending, or the value is not representable).
    Unsupported(String),
    /// Not launched: the process of the helper this session lost has not
    /// exited (it may be stuck in a Windows call, or its last request may
    /// have finished). A new helper would only find the change log in use;
    /// nothing changed and no prompt was raised.
    StillFinishing,
    /// The new helper found its change log in use and stopped before it was
    /// ready. Nothing changed.
    JournalInUse,
    /// Not sent: an earlier request of the same write may still have
    /// changed the setting (or the helper was lost with it), so nothing more
    /// is written on top of it, and no helper is launched for it. Nothing
    /// changed; the earlier answer is the one the page shows.
    Withheld,
}

impl Failure {
    /// The sentence shown to the user. Calm, and says whether anything
    /// changed.
    pub fn message(&self) -> String {
        match self {
            Failure::NotAllowed(why) => format!(
                "This change needs administrator rights, and the administrator helper cannot \
                 start here: {why} Nothing was changed."
            ),
            Failure::Declined => {
                "Administrator permission was declined, so nothing was changed.".into()
            }
            Failure::StartFailed(sentence) => sentence.clone(),
            Failure::VersionMismatch { .. } => {
                "OxidePanel and its administrator helper are different versions, so nothing \
                 was changed. Restarting OxidePanel fixes this if it was updated while open; \
                 otherwise reinstalling OxidePanel does."
                    .into()
            }
            Failure::Lost => format!(
                "The administrator helper stopped before it answered. The change may or may \
                 not have been made; the page now shows what is set. {AGAIN_PROMPT}"
            ),
            // Nothing was sent, and no earlier part of the write was made. The
            // page's standing note (`HELPER_STOPPED`) also follows a helper
            // lost mid-request, so it cannot say this.
            Failure::Unsent => format!("{} Nothing was changed.", status::HELPER_STOPPED),
            Failure::Refused(e) => refusal_message(e),
            Failure::Unsupported(why) => why.clone(),
            Failure::StillFinishing => "An earlier administrator helper is still running, so no \
                                        new one was started and nothing was changed. Try again \
                                        in a moment."
                .into(),
            Failure::JournalInUse => "The administrator helper's change log is in use, usually \
                                      because the previous helper is still finishing a change, \
                                      so nothing was changed. Try again in a moment; if it does \
                                      not clear, restarting Windows does."
                .into(),
            Failure::Withheld => "Not sent: an earlier part of this change may still take \
                                  effect, so nothing more was written on top of it."
                .into(),
        }
    }

    /// [`Self::message`] for the answer to an undo (`redo` false) or a redo
    /// from History: a "not yet" refusal names which of the two waits.
    pub fn message_for(&self, redo: bool) -> String {
        match self {
            Failure::Refused(HelperError::PolicyDenied { reason }) if is_not_yet(reason) => {
                if redo {
                    format!("{NOT_REDONE_YET} {reason}.")
                } else {
                    format!("{NOT_UNDONE_YET} {reason}.")
                }
            }
            _ => self.message(),
        }
    }

    /// True when the helper could not be reached at all, so the page shows
    /// its "needs administrator" state instead of an error.
    pub fn is_not_allowed(&self) -> bool {
        matches!(self, Failure::NotAllowed(_))
    }

    /// What this answer means for the page: see [`Settle`].
    ///
    /// The helper's record of the request decides first: aborted, or no
    /// record at all, means nothing changed whatever the error code; only
    /// an unknown record (or a lost helper) may have changed the setting.
    pub fn settle(&self) -> Settle {
        use op_proto::os_code;
        match self {
            Failure::Lost => Settle::Unconfirmed,
            Failure::Refused(e)
                if matches!(
                    e.record(),
                    Some(WriteRecord::Aborted { .. } | WriteRecord::NotRecorded)
                ) =>
            {
                Settle::Refused
            }
            Failure::Refused(HelperError::Os { code, .. }) => match *code {
                os_code::UNCONFIRMED => Settle::Unconfirmed,
                os_code::ROLLBACK_FAILED => Settle::RollbackFailed,
                os_code::RESTART_REQUIRED => Settle::RestartRequired,
                // Any other code with an unknown record: the setting moved,
                // or Windows had accepted the change before the error.
                _ => Settle::Failed,
            },
            // Made, but its record could not be closed.
            Failure::Refused(HelperError::JournalUnavailable { .. }) => Settle::Unconfirmed,
            Failure::Refused(HelperError::TimedOut { .. }) => Settle::Unconfirmed,
            Failure::Refused(HelperError::PolicyDenied { reason }) if is_not_yet(reason) => {
                Settle::NotYet
            }
            _ => Settle::Refused,
        }
    }
}

/// What a helper answer that was not a plain success means for the page.
/// Every kind but [`Settle::Refused`] and [`Settle::NotYet`] may have
/// changed the setting: the page re-reads it (off the UI thread), shows what
/// is true now, and History is refreshed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settle {
    /// Nothing was changed: declined, refused with a reason, a stale value
    /// (Conflict), an invalid or missing target, a failure before the
    /// request was sent, or an error whose helper record is aborted or that
    /// left no record.
    Refused,
    /// Windows reported an error and the helper's record is unknown: the
    /// change may have been made in part.
    Failed,
    /// Sent, but not confirmed (error 5023, a lost helper, a wait that ran
    /// out, a record the helper could not close): neither success nor
    /// failure.
    Unconfirmed,
    /// The change failed and the previous setting could not be put back
    /// (error 1279).
    RollbackFailed,
    /// Windows accepted the change; it takes effect after a restart
    /// (error 3010). Not a failure.
    RestartRequired,
    /// An undo or redo the helper will not run yet: the change (or an
    /// earlier undo of it) has not taken effect. Not a failure.
    NotYet,
}

impl Settle {
    /// True when the setting may differ from what the page showed.
    pub fn may_have_changed(self) -> bool {
        matches!(
            self,
            Settle::Unconfirmed | Settle::RollbackFailed | Settle::RestartRequired | Settle::Failed
        )
    }

    /// True when the page shows the answer as a warning (something may need
    /// the user), not as information.
    pub fn is_warning(self) -> bool {
        matches!(self, Settle::RollbackFailed | Settle::Failed)
    }
}

/// The helper's refusals for an undo of a change, or of an earlier undo,
/// that has not shown yet: defined once in op-proto, used by both sides.
pub use op_proto::refusal::{NOT_YET, UNDO_NOT_YET};

/// How the answer to an undo the helper will not run yet starts (History
/// reads it back from the journal).
pub const NOT_UNDONE_YET: &str = "Not undone yet:";
/// The same for a redo.
pub const NOT_REDONE_YET: &str = "Not redone yet:";
/// How the answer for a target that is gone ends (History reads it back).
pub const NO_LONGER_EXISTS: &str = "no longer exists.";

/// What the helper calls its own record of a change when it cannot find
/// it (`HelperError::NotFound`, from op-helper's undo and redo; pinned by a
/// test through the real handler).
const RECORD_WHAT: &str = "journal entry";

/// How the answer starts when the helper's record of the change is gone:
/// the change itself may still be in effect (History reads it back).
pub const RECORD_GONE: &str = "Nothing was changed, and this cannot be undone here:";

/// Added to a failed multi-part undo when an earlier undo of one part had
/// landed after all: that part stays undone while the others do not
/// (History reads it back).
pub const EARLIER_UNDO_STAYS: &str = "One part had already been undone by an earlier undo and \
                                      stays undone; check the setting.";
/// The same for a redo.
pub const EARLIER_REDO_STAYS: &str = "One part had already been redone by an earlier redo and \
                                      stays redone; check the setting.";
/// Added to a failed multi-part undo when a part it undid could not be put
/// back (History reads it back).
pub const UNDONE_NOT_PUT_BACK: &str =
    "Part of it was already undone and could not be put back; check the setting.";
/// The same for a redo.
pub const REDONE_NOT_PUT_BACK: &str =
    "Part of it was already redone and could not be put back; check the setting.";

/// The helper's answers that mean "sent, its outcome not known yet" (or
/// waiting for a restart). History reads them back from the journal, so
/// they are said once, here.
pub const SENT_UNCONFIRMED: &str =
    "The change was sent to Windows but could not be confirmed. The page now shows what is set.";
/// See [`SENT_UNCONFIRMED`].
pub const RECORD_UNFINISHED: &str = "The change was made, but the administrator helper could \
    not finish recording it, so it could not be confirmed. The page now shows what is set.";
/// See [`SENT_UNCONFIRMED`].
pub const AFTER_RESTART: &str = "Windows accepted the change. It takes effect after a restart.";
/// See [`SENT_UNCONFIRMED`].
pub const MAY_STILL_FINISH: &str = "Windows did not finish the change in time; it may still finish. The page now shows what is set.";
/// Every answer that means "sent, not settled".
pub const SENT_NOT_SETTLED: [&str; 4] = [
    SENT_UNCONFIRMED,
    RECORD_UNFINISHED,
    AFTER_RESTART,
    MAY_STILL_FINISH,
];

fn is_not_yet(reason: &str) -> bool {
    reason == NOT_YET || reason == UNDO_NOT_YET
}

/// The helper's own reason as a sentence: first letter up, a full stop.
fn as_sentence(reason: &str) -> String {
    let reason = reason.trim();
    let mut chars = reason.chars();
    let mut out: String = match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => return "The administrator helper refused this change.".into(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// After a page write failed: shows the helper's own sentence (or
/// `fallback()` when the helper was not involved) and, whenever the helper
/// answered or was lost, refreshes History. The page always re-reads the
/// setting afterwards (off the UI thread): every helper sentence says it
/// shows what is set.
pub fn report_failure(receipt: &Receipt, fallback: impl FnOnce() -> String, cx: &mut gpui::App) {
    crate::state::toast(
        op_ui::controls::Toast::new(receipt.message_or(fallback)),
        cx,
    );
    if receipt.helper_answered() {
        refresh_history(cx);
    }
}

/// The end of a helper-backed page write, in two steps. `app` does what
/// must happen whether or not the page is still open (the journal entry,
/// the toast, History's refresh) and returns what the page needs; `page`
/// then updates the page (busy flag, note, reload) only if it still exists.
/// So a reply that arrives after the owner left the page (pages are built
/// anew on every visit) still reaches History.
pub fn finish_write<V: 'static, J>(
    this: &gpui::WeakEntity<V>,
    cx: &mut gpui::AsyncApp,
    app: impl FnOnce(&mut gpui::App) -> J,
    page: impl FnOnce(&mut V, J, &mut gpui::Context<V>),
) {
    let done = cx.update(app);
    this.update(cx, |v, cx| page(v, done, cx)).ok();
}

/// Whether History may offer to undo a change that was not confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undo {
    /// Through the helper, by the record its error reply named.
    ByRecord,
    /// Never: the helper refuses every undo of it (an IPv4 repair).
    Never,
}

/// Records a change the helper answered "may have changed" (sent but not
/// confirmed, a restart needed, failed part-way), so History shows it.
///
/// - The helper's reply named an unknown record: the entry keeps that id
///   (after the ids of any parts confirmed before it), so its Undo and Redo
///   go through the helper by id. Until the change has taken effect the
///   helper answers "not yet" and writes nothing; once it has, the undo
///   settles the record and runs. The same when a part already made could
///   not be put back: the entry keeps that part's id.
/// - No record (a lost helper): the entry keeps the ids of the parts the
///   helper confirmed before it was lost, and its Undo goes to the helper by
///   them (a part that is no longer as it left it answers safely). With no
///   confirmed part it cannot be undone from History; the page records it
///   only when its read after the loss shows the setting moved.
///
/// `ops` name the settings the change touched, with the area and key
/// op-win uses for a confirmed change, so a newer change to the same
/// setting marks this entry superseded (and the other way round). Pages
/// that cannot describe the values give [`setting_ops`]: History never
/// applies them itself, the helper's record does. With no ops the entry
/// offers no Undo.
///
/// The description says how Windows answered at the time: a fact that stays
/// true after the change settles. Does nothing unless the receipt says the
/// setting may have changed.
pub fn record_unsettled(
    description: &str,
    ops: Vec<op_core::ChangeOp>,
    area: &str,
    undo: Undo,
    receipt: &Receipt,
    cx: &mut gpui::App,
) {
    let Some(settle) = receipt.settle().filter(|s| s.may_have_changed()) else {
        return;
    };
    let how = match settle {
        Settle::RestartRequired => "accepted by Windows, to take effect after a restart",
        Settle::RollbackFailed => "failed part-way, and the previous setting could not be put back",
        Settle::Failed => "Windows reported an error, so it may have been made in part",
        _ => "sent to Windows, not confirmed when it was made",
    };
    let description = format!("{description} ({how})");
    let ids = receipt.entry_ids();
    // An unknown record, a part that could not be put back, or the parts
    // confirmed before a lost helper: each is a record the helper undoes by
    // id. (Every "may have changed" answer is one of these, or a lost helper
    // with nothing confirmed: no id, nothing to undo by.)
    let by_record = receipt.unknown_record().is_some()
        || (receipt.put_back_failed && !ids.is_empty())
        || (receipt.failure == Some(Failure::Lost) && !ids.is_empty());
    let change = if by_record && undo == Undo::ByRecord && !ops.is_empty() {
        op_core::NewChange::reversible(description, ops)
    } else {
        op_core::NewChange {
            description,
            reversibility: op_core::Reversibility::Irreversible,
            ops,
        }
    };
    let ext = encode_ids(&ids);
    let opts = op_journal::RecordOptions {
        scope: Some(op_core::Scope::Machine),
        area: Some(area.to_string()),
        ext,
    };
    // Quietly: the helper's own sentence is the toast the user needs.
    let journal = cx.global::<crate::state::Services>().journal.clone();
    let task = cx.background_executor().spawn(async move {
        journal
            .lock()
            .map_err(|e| e.to_string())?
            .record_with_options(change, opts)
            .map(drop)
            .map_err(|e| e.to_string())
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if let Err(e) = result {
                log::error!("journal: {e}");
            }
            refresh_history(cx);
        })
    })
    .detach();
}

/// Ops that name the settings a change touched (`area`, one per key), for
/// a History entry whose values the page cannot describe: the keys op-win
/// uses for the same change when it is confirmed.
pub fn setting_ops(area: &str, keys: impl IntoIterator<Item = String>) -> Vec<op_core::ChangeOp> {
    keys.into_iter()
        .map(|key| op_core::ChangeOp {
            area: area.to_string(),
            key,
            scope: op_core::Scope::Machine,
            before: op_core::Value::Absent,
            after: op_core::Value::Absent,
        })
        .collect()
}

/// SHIM (op-journal): a dismissal. The `Journal` trait cannot change an
/// entry's status or `ext`, so dismissing an entry the helper keeps
/// answering "not yet" for records a small marker entry (irreversible, no
/// ops) whose `ext` names it. History hides the marker and shows the
/// target as not confirmed and dismissed, with nothing to undo. Nothing is
/// sent to the helper.
const DISMISS_MAGIC: &[u8; 4] = b"OPD1";

/// The entry a dismissal marker dismisses, if `ext` is one.
pub fn dismissed_target(ext: Option<&[u8]>) -> Option<op_core::ChangeId> {
    let rest = ext?.strip_prefix(DISMISS_MAGIC)?;
    let bytes: [u8; 8] = rest.try_into().ok()?;
    Some(op_core::ChangeId(u64::from_le_bytes(bytes)))
}

/// Takes `id` off the changes to undo: for an entry whose change has not
/// taken effect and may never. It stays in History, as not confirmed and
/// dismissed. Writes only the UI journal.
pub fn dismiss_change(id: op_core::ChangeId, description: &str, cx: &mut gpui::App) {
    let mut ext = DISMISS_MAGIC.to_vec();
    ext.extend_from_slice(&id.0.to_le_bytes());
    let change = op_core::NewChange {
        description: format!("Dismissed: {description}"),
        reversibility: op_core::Reversibility::Irreversible,
        ops: Vec::new(),
    };
    let opts = op_journal::RecordOptions {
        scope: Some(op_core::Scope::Machine),
        area: None,
        ext: Some(ext),
    };
    let journal = cx.global::<crate::state::Services>().journal.clone();
    let task = cx.background_executor().spawn(async move {
        journal
            .lock()
            .map_err(|e| e.to_string())?
            .record_with_options(change, opts)
            .map(drop)
            .map_err(|e| e.to_string())
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            let text = match result {
                Ok(()) => "Dismissed. It stays in History as not confirmed.".to_string(),
                Err(e) => {
                    log::error!("journal: {e}");
                    format!("Could not dismiss it: {e}")
                }
            };
            crate::state::toast(op_ui::controls::Toast::new(text), cx);
            refresh_history(cx);
        })
    })
    .detach();
}

/// Tells an open History page to read the journal again (a change may have
/// landed that no entry describes yet).
pub fn refresh_history(cx: &mut gpui::App) {
    let Some(state) = cx
        .try_global::<crate::state::GlobalState>()
        .map(|g| g.0.clone())
    else {
        return;
    };
    state.update(cx, |s, cx| {
        s.journal_count += 1;
        cx.notify();
    });
}

/// The sentence for a per-request refusal.
pub fn refusal_message(e: &HelperError) -> String {
    match e {
        HelperError::InvalidParameter { field, reason } => {
            format!("The request was refused ({field}: {reason}), so nothing was changed.")
        }
        HelperError::NotFound { what } if what == RECORD_WHAT => format!(
            "{RECORD_GONE} the administrator helper's record of this change {NO_LONGER_EXISTS}"
        ),
        HelperError::NotFound { what } => {
            format!("Nothing was changed: the {what} {NO_LONGER_EXISTS}")
        }
        HelperError::Conflict { .. } => "This setting has changed since it was read, so \
                                         nothing was changed. The page now shows what is set."
            .into(),
        HelperError::PolicyDenied { reason } if is_not_yet(reason) => {
            format!("{NOT_UNDONE_YET} {reason}.")
        }
        HelperError::PolicyDenied { reason } => as_sentence(reason),
        // The helper's record says nothing moved, whatever the code.
        HelperError::Os {
            code,
            record: WriteRecord::Aborted { .. } | WriteRecord::NotRecorded,
        } => format!(
            "Windows refused the change (error {code}), so nothing was changed. The page now \
             shows what is set."
        ),
        HelperError::TimedOut {
            record: WriteRecord::Aborted { .. } | WriteRecord::NotRecorded,
            ..
        } => "Windows did not make the change in time, and nothing was changed. The page now \
              shows what is set."
            .into(),
        HelperError::JournalUnavailable {
            record: WriteRecord::Unknown { .. },
        } => RECORD_UNFINISHED.into(),
        HelperError::Os {
            code: op_proto::os_code::UNCONFIRMED,
            ..
        } => SENT_UNCONFIRMED.into(),
        HelperError::Os {
            code: op_proto::os_code::ROLLBACK_FAILED,
            ..
        } => "The change failed, and the previous setting could not be put back. The page \
              now shows what is set; applying the setting again repairs it."
            .into(),
        HelperError::Os {
            code: op_proto::os_code::RESTART_REQUIRED,
            ..
        } => AFTER_RESTART.into(),
        HelperError::Os { code, .. } => format!(
            "Windows reported an error (error {code}) while making the change, so it may have \
             been made in part. The page now shows what is set."
        ),
        HelperError::TimedOut { .. } => MAY_STILL_FINISH.into(),
        HelperError::Unsupported => "This version of Windows does not support that change.".into(),
        HelperError::JournalUnavailable { .. } => {
            "The administrator helper's undo history could not be read or written, so nothing \
             was changed."
                .into()
        }
        HelperError::NotImplemented => {
            "This change is not available in this build of OxidePanel yet.".into()
        }
    }
}

// ------------------------------------------------------------------ links

/// A request that got no response: the helper is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkLost {
    /// For the log only.
    pub why: String,
    /// False only when the request provably never left the app (the
    /// helper's process had exited before anything was written).
    pub sent: bool,
}

/// One live connection to a running helper.
pub trait HelperLink: Send {
    /// Sends one request and waits for its response. `Ok(Err(_))` is a
    /// per-request error; `Err(_)` means the connection is dead.
    fn request(&mut self, request: Request) -> Result<Result<Reply, HelperError>, LinkLost>;

    /// Lets go of a lost connection and returns its helper process, which
    /// may still be inside a Windows call. Never ends the process.
    fn abandon(self: Box<Self>) -> Option<Box<dyn LeftHelper>> {
        None
    }
}

/// A helper process the session let go of: lost with a request, or left
/// by a start that failed after the process was created.
pub trait LeftHelper: Send {
    /// Waits up to `timeout` for it to exit; true once it has.
    fn wait_exit(&self, timeout: Duration) -> bool;

    /// True if it has exited (does not wait).
    fn has_exited(&self) -> bool {
        self.wait_exit(Duration::ZERO)
    }

    /// Its exit code, once it has exited and if it can be read.
    fn exit_code(&self) -> Option<u32> {
        None
    }
}

/// Said whenever the helper stopped unexpectedly: nothing is started on its
/// own; the next change that needs it raises one new prompt.
pub const AGAIN_PROMPT: &str = "The next administrator change asks for permission again.";

/// Why the helper cannot be started here at all (asked once, off the UI
/// thread; no prompt).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// This build may not start it (a development build without the
    /// owner's opt-in).
    NotPermitted,
    /// Its program is not next to OxidePanel.
    NoHelperProgram,
    /// OxidePanel's folder is not protected (only administrators may change
    /// it): the build folder, or a portable copy.
    NotProtected,
}

impl Unavailable {
    /// Fixed words for the log.
    pub fn reason(self) -> &'static str {
        match self {
            Unavailable::NotPermitted => "this build may not start it",
            Unavailable::NoHelperProgram => "its program is not next to OxidePanel",
            Unavailable::NotProtected => "program folder not protected",
        }
    }
}

/// Said when OxidePanel runs from a folder that is not protected.
pub const NOT_PROTECTED: &str = "Administrator changes need the installed version of \
                                 OxidePanel: this copy is not in a protected folder, so it \
                                 cannot start the administrator helper.";

/// How long a launch waits for a lost helper to exit before it refuses.
pub const LEFT_HELPER_WAIT: Duration = Duration::from_secs(2);

/// Why a launch failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    NotAllowed(String),
    Declined,
    VersionMismatch {
        helper_version: u32,
    },
    /// The helper's change log is in use (another helper, or another
    /// program, holds it): the new helper stopped before it was ready.
    JournalInUse,
    Failed(String),
}

/// A failed launch: why, and the helper process when one was created (it
/// may still be running: the session keeps it until it has exited).
pub struct LaunchFailed {
    pub error: LaunchError,
    pub left: Option<Box<dyn LeftHelper>>,
}

impl From<LaunchError> for LaunchFailed {
    /// A failure before any helper process existed.
    fn from(error: LaunchError) -> Self {
        LaunchFailed { error, left: None }
    }
}

/// Starts the helper and connects to it. **The real one shows a UAC
/// prompt.**
pub trait HelperLauncher: Send + Sync {
    fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed>;

    /// Whether [`Self::launch`] could succeed at all, from what is known
    /// without the disk (no prompt): the answer until
    /// [`Self::unavailable`] has been asked. Never waits.
    fn available(&self) -> bool {
        true
    }

    /// Why [`Self::launch`] cannot succeed here, if it cannot (looks at the
    /// disk and the program folder's permissions; no prompt). Asked once
    /// per session, off the UI thread ([`HelperSession::check`]).
    fn unavailable(&self) -> Option<Unavailable> {
        (!self.available()).then_some(Unavailable::NotPermitted)
    }
}

/// Records that a kept helper process has exited, with its exit code.
fn note_exit(left: &dyn LeftHelper) {
    crate::logger::event(crate::logger::Event::HelperExited {
        code: left.exit_code(),
    });
}

// ---------------------------------------------------------------- session

/// The single owner of the helper connection.
pub struct HelperSession {
    launcher: Box<dyn HelperLauncher>,
    /// `launcher.unavailable()`, asked once: it looks at the disk.
    available: OnceLock<Option<Unavailable>>,
    state: Mutex<SessionState>,
    /// Why a launch was refused before any prompt, as the launcher saw it
    /// right after the refusal (E2): sticky, like every "cannot start".
    refused: OnceLock<Unavailable>,
    /// Where the helper stands (`RUN_*`), kept outside the state lock so
    /// pages can read it while a launch holds that lock.
    run: AtomicU8,
}

/// No start tried yet.
const RUN_NOT_ASKED: u8 = 0;
/// A start was tried and did not end with a helper.
const RUN_NOT_STARTED: u8 = 1;
/// Connected.
const RUN_RUNNING: u8 = 2;
/// Lost with a request.
const RUN_STOPPED: u8 = 3;
/// A helper of another version answered: sticky.
const RUN_OTHER_VERSION: u8 = 4;

#[derive(Default)]
struct SessionState {
    link: Option<Box<dyn HelperLink>>,
    /// The helper this session lost, while it may still run: no new helper
    /// is launched until it has exited.
    left: Option<Box<dyn LeftHelper>>,
    /// Set after a version mismatch: no further launches this run.
    mismatch: Option<u32>,
}

impl HelperSession {
    pub fn new(launcher: Box<dyn HelperLauncher>) -> HelperSession {
        HelperSession {
            launcher,
            available: OnceLock::new(),
            refused: OnceLock::new(),
            state: Mutex::new(SessionState::default()),
            run: AtomicU8::new(RUN_NOT_ASKED),
        }
    }

    /// Sends `request`, launching the helper first if no session is open.
    /// Blocking: call off the UI thread. Validation and the size check run
    /// before any launch. A successful change's journal id goes to the
    /// current [`capture`].
    ///
    /// Inside a [`capture`] that already holds an answer that may have
    /// changed the setting (or a lost helper), every further request is
    /// refused with [`Failure::Withheld`] without being sent: nothing is
    /// written on top of a change that may still land, and a lost helper is
    /// not launched again (a second UAC prompt) within one write. History's
    /// undo and redo, and [`Receipt::put_back`], run outside any capture.
    pub fn send(self: &Arc<Self>, request: Request) -> Result<Reply, Failure> {
        if held_back() {
            return Err(Failure::Withheld);
        }
        let target = target_of(&request);
        let result = self.send_inner(request);
        match &result {
            Ok(reply) => note_reply(self, reply, target),
            Err(f) => note_failure(f),
        }
        result
    }

    fn send_inner(&self, request: Request) -> Result<Reply, Failure> {
        request.validate().map_err(Failure::Refused)?;
        check_size(&request)?;
        // Held across the launch: concurrent first requests share one prompt.
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(helper_version) = s.mismatch {
            return Err(Failure::VersionMismatch { helper_version });
        }
        if s.link.is_none() {
            // A helper lost earlier may still be inside a Windows call; a
            // second one beside it would only find the change log in use.
            // Wait briefly (this runs off the UI thread), and refuse
            // without a prompt if it is still there.
            if let Some(left) = &s.left {
                if !left.wait_exit(LEFT_HELPER_WAIT) {
                    crate::logger::event(crate::logger::Event::HelperStillRunning);
                    return Err(Failure::StillFinishing);
                }
                note_exit(left.as_ref());
                s.left = None;
            }
            // Only here, for a request: never on its own (after a loss, the
            // next change that needs the helper raises one new prompt).
            crate::logger::event(crate::logger::Event::HelperStarting);
            let link = self.launcher.launch().map_err(|f| {
                // A start that failed after its process was created keeps
                // it, as after a lost request: the next launch waits for it
                // (no second prompt beside a helper that is still running).
                // One that has already exited is let go.
                s.left = f.left.filter(|l| {
                    let exited = l.has_exited();
                    if exited {
                        note_exit(l.as_ref());
                    }
                    !exited
                });
                f.error
            });
            let link = link.map_err(|e| {
                use crate::logger::{Code, Event, event};
                // Failures with a code are recorded by the launcher, which
                // has it (see `start.rs`).
                let (failure, run) = match e {
                    // Refused before any prompt. The launcher's own check
                    // says why, so pages stop offering the change (it may
                    // have answered "fine" earlier, or not yet). Off the UI
                    // thread, like every send.
                    LaunchError::NotAllowed(m) => {
                        if let Some(why) = self.launcher.unavailable() {
                            let _ = self.refused.set(why);
                        }
                        (Failure::NotAllowed(m), None)
                    }
                    LaunchError::Declined => {
                        event(Event::HelperDeclined);
                        (Failure::Declined, Some(RUN_NOT_STARTED))
                    }
                    LaunchError::JournalInUse => {
                        event(Event::HelperStartFailed {
                            why: "change log in use",
                            code: Code::None,
                        });
                        (Failure::JournalInUse, Some(RUN_NOT_STARTED))
                    }
                    LaunchError::Failed(m) => (Failure::StartFailed(m), Some(RUN_NOT_STARTED)),
                    LaunchError::VersionMismatch { helper_version } => {
                        event(Event::HelperVersionMismatch { helper_version });
                        s.mismatch = Some(helper_version);
                        (
                            Failure::VersionMismatch { helper_version },
                            Some(RUN_OTHER_VERSION),
                        )
                    }
                };
                if let Some(run) = run {
                    self.run.store(run, Ordering::SeqCst);
                }
                failure
            })?;
            crate::logger::event(crate::logger::Event::HelperStarted);
            s.link = Some(link);
            self.run.store(RUN_RUNNING, Ordering::SeqCst);
        }
        let link = s.link.as_mut().expect("just launched");
        match link.request(request) {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(e)) => Err(Failure::Refused(e)),
            Err(LinkLost { why, sent }) => {
                log::warn!("administrator helper lost: {why}");
                crate::logger::event(crate::logger::Event::HelperLost);
                // Kept, not dropped: the next launch waits for it to exit.
                s.left = s.link.take().and_then(|l| l.abandon());
                self.run.store(RUN_STOPPED, Ordering::SeqCst);
                // A part of this write already made keeps the cautious
                // path: History and put-back key on `Lost`.
                if sent || confirmed_in_capture() {
                    Err(Failure::Lost)
                } else {
                    Err(Failure::Unsent)
                }
            }
        }
    }

    /// Whether a change that needs the helper can be attempted: a helper is
    /// connected, or one may be launched ([`AdminStatus::usable`]).
    ///
    /// Never waits: the state lock is held for a whole launch (the UAC
    /// prompt), page backends ask this while they are built (on the UI
    /// thread), and the disk is never read here. Until [`Self::check`] has
    /// answered, the launcher's quick answer stands (no folder check); a
    /// click in that gap still gets the start's own refusal.
    pub fn can_launch(&self) -> bool {
        self.admin_status().usable
    }

    /// Looks once whether the helper could start here: the disk and the
    /// program folder's permissions. **Reads the disk: off the UI thread
    /// only** (`state::warm_helper`). Returns the answer, and true the first
    /// time (when open windows should be drawn again).
    pub fn check(&self) -> (Option<Unavailable>, bool) {
        let mut fresh = false;
        let why = *self.available.get_or_init(|| {
            fresh = true;
            let why = self.launcher.unavailable();
            use crate::logger::{Event, event};
            event(Event::HelperAvailability(why.map(Unavailable::reason)));
            // The folder is known once the check got that far.
            if matches!(why, None | Some(Unavailable::NotProtected)) {
                event(Event::ProgramFolder {
                    protected: why.is_none(),
                });
            }
            why
        });
        (why, fresh)
    }

    /// Why the helper cannot be started here, once [`Self::check`] has
    /// looked (`None` before that, or when it can). Never waits.
    #[cfg(test)]
    pub fn unavailable(&self) -> Option<Unavailable> {
        self.available.get().copied().flatten()
    }

    /// True once [`Self::check`] has looked at the disk.
    #[cfg(test)]
    pub fn availability_known(&self) -> bool {
        self.available.get().is_some()
    }

    /// True while a helper is connected.
    #[cfg(test)]
    pub fn is_connected(&self) -> bool {
        self.state.lock().map(|s| s.link.is_some()).unwrap_or(false)
    }

    /// Asks a running helper to exit. Nothing is launched for this.
    pub fn shutdown(&self) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut link) = s.link.take() {
            let _ = link.request(Request::Shutdown);
            crate::logger::event(crate::logger::Event::HelperShutdownSent);
        }
    }
}

/// Refuses a request that cannot fit in one frame (a huge hosts file).
fn check_size(request: &Request) -> Result<(), Failure> {
    let frame = op_proto::RequestFrame {
        id: u64::MAX,
        request: request.clone(),
    };
    match op_proto::message::encode(&frame) {
        Ok(body) if body.len() <= MAX_FRAME_LEN => Ok(()),
        _ => Err(Failure::Unsupported(
            "This is too large to send to the administrator helper, so nothing was changed.".into(),
        )),
    }
}

// ---------------------------------------------------------------- the app's session

static SESSION: OnceLock<Arc<HelperSession>> = OnceLock::new();

/// The app's helper session, created on first use (no launch until a
/// request needs one). Tests never reach the real launcher: under `cfg(test)`
/// the session refuses every launch, and tests build their own sessions with
/// [`testing::InProcess`].
pub fn session() -> Arc<HelperSession> {
    SESSION
        .get_or_init(|| Arc::new(HelperSession::new(default_launcher())))
        .clone()
}

/// Closes the helper if one is running. Called when the app quits; if it is
/// not, the helper still exits when the pipe closes with this process.
pub fn shutdown() {
    if let Some(s) = SESSION.get() {
        s.shutdown();
    }
    // The app exits next: write what is queued.
    crate::logger::flush(Duration::from_millis(500));
}

#[cfg(all(windows, not(test)))]
fn default_launcher() -> Box<dyn HelperLauncher> {
    Box::new(launch::RealLauncher)
}

#[cfg(not(all(windows, not(test))))]
fn default_launcher() -> Box<dyn HelperLauncher> {
    struct Never;
    impl HelperLauncher for Never {
        fn launch(&self) -> Result<Box<dyn HelperLink>, LaunchFailed> {
            Err(
                LaunchError::NotAllowed("tests never start the real administrator helper.".into())
                    .into(),
            )
        }
        // Pages in tests see a helper that could start and was not asked
        // for yet (their own fakes say whether controls work); any request
        // is still refused before a launch.
        fn available(&self) -> bool {
            true
        }
        fn unavailable(&self) -> Option<Unavailable> {
            None
        }
    }
    Box::new(Never)
}

/// Whether this build may launch the real helper. Release builds may.
/// Development builds may only with `OXIDEPANEL_ALLOW_ELEVATED_HELPER=1`,
/// which only the owner sets: a worker's build or test never raises a UAC
/// prompt.
pub fn launch_permitted(debug_build: bool, opt_in: Option<&str>) -> Result<(), String> {
    if !debug_build || opt_in == Some("1") {
        Ok(())
    } else {
        Err(
            "this is a development build, which starts it only when the owner sets \
             OXIDEPANEL_ALLOW_ELEVATED_HELPER=1."
                .into(),
        )
    }
}

// ---------------------------------------------------------------- receipts

/// What the helper did during one [`capture`].
#[derive(Clone, Default)]
pub struct Receipt {
    /// Helper journal ids of the changes made (`Applied` and `Undone`
    /// replies), in order.
    pub ids: Vec<u64>,
    /// The last failure, when one happened: its message replaces the page's
    /// generic error text.
    pub failure: Option<Failure>,
    /// The session that made them.
    session: Option<Arc<HelperSession>>,
    /// Each `Applied` reply: its id, the setting it wrote and the values
    /// before and after. Tells a put-back op-win already made from a change
    /// still in effect.
    applied: Vec<Applied>,
    /// The write failed, and a part already made could not be put back:
    /// [`Receipt::ids`] then lists the parts still in effect.
    pub put_back_failed: bool,
    /// The helper was lost with the request ([`Failure::Lost`], so no record
    /// tells what happened) and the setting read the same before and after
    /// ([`capture_write_probed`]): nothing is recorded. It may still change
    /// (a hung helper can finish its write later).
    pub unchanged: bool,
    /// The helper answered [`Reply::Requested`]: Windows was asked and has
    /// not confirmed it yet (it may still finish). Not an error.
    pub requested: bool,
    /// The helper answered some request of this capture (any reply).
    answered: bool,
}

impl std::fmt::Debug for Receipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receipt")
            .field("ids", &self.ids)
            .field("failure", &self.failure)
            .finish()
    }
}

/// One `Applied` reply.
#[derive(Clone)]
struct Applied {
    id: u64,
    target: Option<String>,
    before: op_proto::Snapshot,
    after: op_proto::Snapshot,
}

/// The setting a request writes, for the requests a write may make twice
/// (DNS: one family, then that family put back). `None` for the rest.
fn target_of(request: &Request) -> Option<String> {
    match request {
        Request::SetDnsServers {
            adapter, family, ..
        } => Some(format!("dns {adapter:?} {family:?}")),
        _ => None,
    }
}

impl Receipt {
    /// The changes still in effect, oldest first: `ids` without a change
    /// that a later one in this receipt put back (the same setting, the
    /// values mirrored: op-win's own put-back after a later part failed).
    fn in_effect(&self) -> Vec<u64> {
        let mut gone = std::collections::HashSet::new();
        for (i, a) in self.applied.iter().enumerate() {
            if gone.contains(&a.id) || a.target.is_none() {
                continue;
            }
            if let Some(b) = self.applied[i + 1..].iter().find(|b| {
                !gone.contains(&b.id)
                    && b.target == a.target
                    && b.before == a.after
                    && b.after == a.before
            }) {
                gone.insert(a.id);
                gone.insert(b.id);
            }
        }
        self.ids
            .iter()
            .copied()
            .filter(|id| !gone.contains(id))
            .collect()
    }

    /// Undoes what the helper did and is still in effect, newest first. For
    /// a write that failed after the helper had already made a change: it
    /// has no UI journal entry, so it is put back rather than left behind.
    /// Afterwards `ids` lists what is still in effect: empty, or the parts
    /// that could not be put back ([`Receipt::put_back_failed`]).
    pub fn put_back(&mut self) {
        let todo = self.in_effect();
        let mut left = Vec::new();
        if let Some(session) = &self.session {
            for id in todo.iter().rev() {
                if let Err(e) = session.send(Request::UndoMachineChange { journal_id: *id }) {
                    log::error!("could not put back helper change {id}: {e:?}");
                    left.push(*id);
                }
            }
        } else {
            left = todo;
        }
        left.sort_unstable();
        self.put_back_failed = !left.is_empty();
        self.ids = left;
    }
}

thread_local! {
    static SINK: RefCell<Option<Receipt>> = const { RefCell::new(None) };
}

/// Runs `f` and returns what the helper did meanwhile on this thread. Sinks
/// nest; each starts empty and is removed when `f` returns or unwinds, so a
/// reused executor thread never carries ids into another write.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Receipt) {
    struct Restore(Option<Receipt>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            SINK.with(|s| *s.borrow_mut() = previous);
        }
    }
    let previous = SINK.with(|s| s.borrow_mut().replace(Receipt::default()));
    let restore = Restore(previous);
    let out = f();
    let receipt = SINK.with(|s| s.borrow_mut().take()).unwrap_or_default();
    drop(restore);
    (out, receipt)
}

/// [`capture`] for a page write: when the write fails after the helper
/// already made a change, that change is put back ([`Receipt::put_back`]),
/// since it will have no UI journal entry.
///
/// Not when the failure itself may still land (unconfirmed, a failed
/// rollback, a restart pending, a lost helper): another write on top of an
/// unsettled one could only make the outcome harder to read. The page
/// re-reads and shows what is true instead.
pub fn capture_write<T, E>(f: impl FnOnce() -> Result<T, E>) -> (Result<T, E>, Receipt) {
    let (result, mut receipt) = capture(f);
    let unsettled = receipt
        .failure
        .as_ref()
        .is_some_and(|f| f.settle().may_have_changed());
    if result.is_err() && !receipt.ids.is_empty() && !unsettled {
        receipt.put_back();
    }
    (result, receipt)
}

/// [`capture_write`] that reads the setting with `probe` before the write
/// and, when the helper was lost with the request, again (both off the UI
/// thread, read-only). Every other answer names the helper's record, which
/// says whether anything changed; a lost helper's says nothing. When both
/// reads agree and no part was confirmed, the receipt is marked
/// [`Receipt::unchanged`]: the page shows that nothing changed and records
/// nothing. A read that fails counts as "may have changed".
pub fn capture_write_probed<T, E, P: PartialEq>(
    probe: impl Fn() -> Option<P>,
    f: impl FnOnce() -> Result<T, E>,
) -> (Result<T, E>, Receipt) {
    let before = probe();
    let (result, mut receipt) = capture_write(f);
    if result.is_err()
        && receipt.ids.is_empty()
        && receipt.failure == Some(Failure::Lost)
        && let (Some(before), Some(after)) = (before, probe())
    {
        receipt.unchanged = before == after;
    }
    (result, receipt)
}

impl Receipt {
    /// What the helper's failure means, if a helper request failed.
    pub fn settle(&self) -> Option<Settle> {
        if self.put_back_failed {
            return Some(Settle::RollbackFailed);
        }
        if self.unchanged {
            return Some(Settle::Refused);
        }
        self.failure.as_ref().map(Failure::settle)
    }

    /// True when the setting may differ from what the page showed: the page
    /// re-reads it and refreshes History.
    pub fn may_have_changed(&self) -> bool {
        self.settle().is_some_and(Settle::may_have_changed)
    }

    /// The unknown helper record the failure named: the change may land, and
    /// undo by this id settles it.
    pub fn unknown_record(&self) -> Option<u64> {
        match &self.failure {
            Some(Failure::Refused(e)) => match e.record() {
                Some(WriteRecord::Unknown { journal_id }) => Some(journal_id),
                _ => None,
            },
            _ => None,
        }
    }

    /// The helper ids a History entry for this write keeps: the confirmed
    /// parts, then the unknown record, if any.
    pub fn entry_ids(&self) -> Vec<u64> {
        let mut ids = self.ids.clone();
        ids.extend(self.unknown_record());
        ids
    }

    /// True when a request reached the helper (it answered, or was lost
    /// while it had the request), as opposed to failing before it was sent.
    pub fn helper_answered(&self) -> bool {
        matches!(self.failure, Some(Failure::Refused(_) | Failure::Lost))
    }

    /// The helper's own sentence when it said no, else `fallback()`.
    pub fn message_or(&self, fallback: impl FnOnce() -> String) -> String {
        if self.put_back_failed {
            return "The change failed part-way, and the part already made could not be put \
                    back. The page now shows what is set; applying the setting again repairs it."
                .into();
        }
        match &self.failure {
            // Only what was seen: a hung helper, or a command Windows had
            // accepted, can still finish later.
            Some(Failure::Lost) if self.unchanged => format!(
                "The administrator helper stopped before it answered. The setting still reads \
                 as before; if the change lands later, the page shows it. {AGAIN_PROMPT}"
            ),
            Some(f) if !f.is_not_allowed() => f.message(),
            _ => fallback(),
        }
    }
}

fn note_reply(session: &Arc<HelperSession>, reply: &Reply, target: Option<String>) {
    SINK.with(|s| {
        if let Some(r) = s.borrow_mut().as_mut() {
            r.answered = true;
        }
    });
    let (id, applied) = match reply {
        Reply::Applied {
            journal_id,
            before,
            after,
        } => (
            *journal_id,
            Some(Applied {
                id: *journal_id,
                target,
                before: before.clone(),
                after: after.clone(),
            }),
        ),
        Reply::Undone { journal_id, .. } => (*journal_id, None),
        // Asked, not confirmed (protocol 6, C.4): nothing journalled.
        Reply::Requested => {
            SINK.with(|s| {
                if let Some(r) = s.borrow_mut().as_mut() {
                    r.requested = true;
                }
            });
            return;
        }
        // The control panel redirect reply is not handled by the app yet.
        Reply::Pong | Reply::ShuttingDown | Reply::Done | Reply::ControlPanelRedirect(_) => {
            return;
        }
    };
    SINK.with(|s| {
        if let Some(r) = s.borrow_mut().as_mut() {
            r.ids.push(id);
            r.applied.extend(applied);
            r.session = Some(session.clone());
        }
    });
}

/// True inside a capture whose failure so far may have changed the setting
/// (a lost helper counts: its settle is "unconfirmed"), or found the helper
/// stopped: no new helper (a second prompt) within one write.
fn held_back() -> bool {
    SINK.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(|r| r.failure.as_ref())
            .is_some_and(|f| f.settle().may_have_changed() || *f == Failure::Unsent)
    })
}

/// True inside a capture in which the helper already answered a request:
/// a part of the write may be made (`Done` and `Requested` leave no id).
fn confirmed_in_capture() -> bool {
    SINK.with(|s| s.borrow().as_ref().is_some_and(|r| r.answered))
}

/// Keeps the latest failure, except that one which may have changed the
/// setting is never hidden by a later plain refusal (a put-back refused
/// after an unconfirmed change, say).
pub(super) fn note_failure(f: &Failure) {
    SINK.with(|s| {
        if let Some(r) = s.borrow_mut().as_mut() {
            // `Withheld` only follows a failure that says more.
            let keep = r.failure.as_ref().is_some_and(|old| {
                (old.settle().may_have_changed() && !f.settle().may_have_changed())
                    || *f == Failure::Withheld
            });
            if !keep {
                r.failure = Some(f.clone());
            }
        }
    });
}

// ---------------------------------------------------------------- journal ext

/// The marker at the start of a UI journal entry's `ext` that lists helper
/// journal ids.
const EXT_MAGIC: &[u8; 4] = b"OPH1";

/// Encodes helper journal ids for a UI journal entry's `ext`.
pub fn encode_ids(ids: &[u64]) -> Option<Vec<u8>> {
    if ids.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(4 + ids.len() * 8);
    out.extend_from_slice(EXT_MAGIC);
    for id in ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    Some(out)
}

/// The helper journal ids in a UI journal entry's `ext`, if any. Undo is
/// routed by this, never by the entry's scope.
pub fn decode_ids(ext: Option<&[u8]>) -> Option<Vec<u64>> {
    let rest = ext?.strip_prefix(EXT_MAGIC)?;
    if rest.is_empty() || rest.len() % 8 != 0 {
        return None;
    }
    Some(
        rest.as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect(),
    )
}

#[cfg(test)]
mod tests;
