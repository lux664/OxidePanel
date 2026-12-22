//! [`FileJournal`]: the durable journal, kept in a directory the caller
//! chooses. The same format and code serve the per-user journal (written by
//! the unelevated UI) and the machine journal (written only by the elevated
//! helper); nothing here assumes a location.
//!
//! # Files
//!
//! ```text
//! <dir>\journal.lock               OS lock held by the one writer
//! <dir>\journal-<gen:016x>.oxj     the log of generation <gen>
//! ```
//!
//! # Write discipline
//!
//! * The log is append-only. Each change or state transition is one frame
//!   with its own header checksum and payload checksum, written and then
//!   flushed to the device (`FlushFileBuffers`) before the call returns.
//! * A write or flush that fails is truncated away (and flushed) before
//!   anything else is appended. If even that fails, the writer refuses
//!   further writes until the journal is reopened.
//! * Undo and redo are write-ahead: `UndoStarted` is durable before the
//!   applier runs, and the outcome is appended after. A crash in between
//!   shows as an interrupted undo, never as a silent "still applied".
//! * Compaction writes a whole new generation (snapshot of live entries,
//!   then a `SEAL` frame), flushes it, and only then deletes the old one.
//!   The newest *sealed* generation wins at open; an unsealed one is a
//!   compaction that was cut short and is deleted. No rename is involved.
//!   A compaction that fails is emptied, then deleted. If it can be neither
//!   (another program holds it), it may still be complete and would win
//!   at the next open: the writer then stops writing until reopened, so
//!   nothing recorded after it is lost behind it.
//!
//! # Reading
//!
//! At open the newest sealed generation is replayed. A damaged frame with
//! no valid frame after it is a torn tail: it is dropped (and truncated
//! away by a writer). A damaged frame *followed by* a valid one is
//! corruption in the middle: the open fails with [`OpenError::Corrupt`]
//! unless the caller asks for [`CorruptionPolicy::Salvage`], which keeps
//! every readable frame, keeps the damaged file for inspection and reports
//! exactly what was skipped.
//!
//! # Sealed values
//!
//! Opened with a [`Protector`] ([`FileJournal::open_protected`]), the
//! journal seals every entry's op values and `ext` (bound to the entry's id
//! and op keys) and every transition's free text (abort reason, failure
//! message, changed keys) before they reach a file (see `format.rs`), keeps
//! each entry's sealed blob in memory so a compaction writes it again
//! verbatim, and:
//!
//! * rewrites a journal that still holds plain values or text (from before
//!   protection), or has a torn tail, as a new sealed generation at open,
//!   and fails the open rather than keep using plain files if it cannot;
//! * in a user journal, overwrites every journal file it deletes with zeros
//!   first (renamed to `*.scrub` before a byte is changed, so zeros never
//!   sit under a journal name), and keeps a salvaged damaged file only
//!   sealed (`*.oxj.damaged-sealed`), converting older plain
//!   `*.oxj.damaged` copies the same way;
//! * never falls back to writing a value in plain;
//! * in a user journal, starts every generation with a `BOUND_ONLY` marker
//!   and refuses an unbound blob (as the first sealing builds wrote) in a
//!   marked file, unless the marker lists its entry: the entries whose
//!   blobs were kept unread because the key failed, so a temporary failure
//!   during the upgrade never locks values out. A file without the marker
//!   is from before it: its unbound blobs are used, and sealed again bound
//!   under the marker at the writer open.
//!
//! A leftover with other hard links has only its own name removed, never
//! its data (zeroing would erase the other file too), and is reported
//! once. A file it cannot erase, seal or remove (another program holds
//! it open) is left as it is, listed in [`OpenReport::cleanup`] and in
//! [`Journal::maintenance_problem`], and tried again at the next open: it
//! never fails the open. A read-only view that was reading a generation
//! while it was erased sees it vanish and reads the directory again.
//!
//! An entry whose values cannot be opened (another Windows account, a
//! copied journal, damage) stays listed with its readable fields, cannot be
//! undone or redone ([`Journal::values_unavailable`] says why), and is
//! written back unchanged by compaction; so is text that cannot be opened
//! (shown as a placeholder). A journal without a protector writes exactly
//! what it wrote before sealing existed.

mod format;
mod io;
#[cfg(test)]
mod protect_tests;
#[cfg(test)]
mod tests;

use crate::entry::{
    EntryStatus, Failure, JournalEntry, Operation, Page, Query, RecordOptions, Resolution,
    Transition, TransitionKind, ValueReader, find_stale, page_of,
};
use crate::protect::{ProtectError, Protector, zero};
use crate::{ApplyFailure, Clock, Journal, JournalError, SystemClock, apply_ops, failure_to_error};
use format::{
    DiskBoundSecret, DiskEntry, DiskOpKey, DiskSeal, DiskSealedEntry, DiskSealedText, DiskSecret,
    DiskSecretOp, DiskTextSecret, DiskTransitionEvent, DiskValue, FRAME_HEADER_LEN, Header,
    HeaderError, KIND_BOUND_ONLY, KIND_IGNORABLE, KIND_RECORD, KIND_SEAL, KIND_SEALED_RECORD,
    KIND_SEALED_SNAPSHOT, KIND_SEALED_TEXT, KIND_SNAPSHOT, KIND_TRANSITION, MAX_PAYLOAD,
    SEALED_TEXT_PLACEHOLDER, UNSAVED_TEXT, decode, decode_header, encode, encode_frame,
    encode_header, find_valid_frame, parse_frame,
};
pub use format::{FORMAT_VERSION, MIN_READER_VERSION};
pub(crate) use io::Faults;
use io::{
    LockError, LogWriter, acquire_lock, generation_path, holds_bytes, list_generations,
    read_generation, scrub_and_remove, write_generation,
};
use op_core::{ChangeApplier, ChangeId, ChangeRecord, NewChange, Reversibility, Scope, Timestamp};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// CRC-32 of `bytes` (for the test protector's damage check).
pub(crate) fn checksum(bytes: &[u8]) -> u32 {
    format::crc32(bytes)
}

/// What the journal keeps for an entry whose values are sealed on disk.
#[derive(Clone, PartialEq)]
struct Sealed {
    /// The sealed values, written again verbatim at every compaction.
    blob: Vec<u8>,
    /// Set when the values could not be opened: why, and the entry's real
    /// reversibility. The in-memory entry is then marked irreversible and
    /// holds `Absent` placeholders, so nothing can apply them.
    locked: Option<(ProtectError, Reversibility)>,
    /// False for an unbound blob from the first sealing builds that was
    /// opened while migrating such a journal: sealed again, bound, at the
    /// next write instead of being written back.
    bound: bool,
}

impl Sealed {
    /// Written back verbatim (anything but an opened unbound blob).
    fn keep(&self) -> bool {
        self.bound || self.locked.is_some()
    }
}

impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealed")
            .field("blob_len", &self.blob.len())
            .field("locked", &self.locked)
            .field("bound", &self.bound)
            .finish()
    }
}

/// True if the entry carries anything to seal.
fn has_values(e: &JournalEntry) -> bool {
    !e.ops.is_empty() || e.ext.is_some()
}

/// The entry with its values and `ext` replaced by placeholders, and its
/// real reversibility.
fn clear_part(e: &JournalEntry, reversibility: Reversibility) -> DiskEntry {
    let mut d = DiskEntry::from(e);
    d.reversible = reversibility == Reversibility::Reversible;
    for o in &mut d.ops {
        o.before = DiskValue::Absent;
        o.after = DiskValue::Absent;
    }
    d.ext = None;
    d
}

/// The id and op keys a sealed blob is bound to.
fn binding(e: &JournalEntry) -> (u64, Vec<DiskOpKey>) {
    let keys = e
        .ops
        .iter()
        .map(|o| DiskOpKey {
            area: o.area.clone(),
            key: o.key.clone(),
        })
        .collect();
    (e.id.0, keys)
}

/// Seals `e`'s values and `ext`, bound to its id and op keys. The plain
/// encoding is zeroed afterwards.
fn seal_entry(e: &JournalEntry, protector: &dyn Protector) -> Result<Vec<u8>, ProtectError> {
    let (id, keys) = binding(e);
    let bound = DiskBoundSecret {
        id,
        keys,
        secret: DiskSecret {
            ops: e
                .ops
                .iter()
                .map(|o| DiskSecretOp {
                    before: (&o.before).into(),
                    after: (&o.after).into(),
                })
                .collect(),
            ext: e.ext.clone(),
        },
    };
    let mut plain = format::BOUND_SECRET_MAGIC.to_vec();
    plain.extend(encode(&bound));
    drop(bound);
    let sealed = protector.seal(&plain);
    zero(&mut plain);
    sealed
}

/// The values in a decrypted blob for `entry`, and whether the blob was
/// bound to it (`false`: written before binding).
fn read_secret(plain: &[u8], entry: &JournalEntry) -> Result<(DiskSecret, bool), ProtectError> {
    let unreadable = || ProtectError::CannotOpen("the decrypted values are unreadable".into());
    let (secret, bound) = match plain.strip_prefix(&format::BOUND_SECRET_MAGIC) {
        Some(rest) => {
            let b: DiskBoundSecret = decode(rest).ok_or_else(unreadable)?;
            if (b.id, b.keys) != binding(entry) {
                return Err(ProtectError::NotThisChange);
            }
            (b.secret, true)
        }
        None => (decode::<DiskSecret>(plain).ok_or_else(unreadable)?, false),
    };
    if secret.ops.len() != entry.ops.len() {
        return Err(ProtectError::NotThisChange);
    }
    Ok((secret, bound))
}

/// Opens a sealed entry. On failure the entry keeps its placeholders and
/// the returned [`Sealed`] says why; reversibility is fixed up by the
/// caller once the whole file is replayed. A blob written before binding
/// that opened comes back with `bound: false`; the caller refuses it
/// unless the file is from before binding (see [`apply_bound_marker`]).
fn open_sealed(d: DiskSealedEntry, protector: Option<&dyn Protector>) -> (JournalEntry, Sealed) {
    let mut entry: JournalEntry = d.entry.into();
    let opened = match protector {
        None => Err(ProtectError::NoKey),
        Some(p) => p.open(&d.sealed).and_then(|mut plain| {
            let read = read_secret(&plain, &entry);
            zero(&mut plain);
            read
        }),
    };
    match opened {
        Ok((secret, bound)) => {
            for (op, v) in entry.ops.iter_mut().zip(secret.ops) {
                op.before = v.before.into();
                op.after = v.after.into();
            }
            entry.ext = secret.ext;
            let sealed = Sealed {
                blob: d.sealed,
                locked: None,
                bound,
            };
            (entry, sealed)
        }
        Err(e) => {
            let locked = Some((e, entry.reversibility));
            (
                entry,
                Sealed {
                    blob: d.sealed,
                    locked,
                    bound: true,
                },
            )
        }
    }
}

/// Applies the [`KIND_BOUND_ONLY`] marker read from a file (`None`: no
/// marker to trust, so the file is from before it) and returns the
/// entries the next marker must list.
///
/// An unbound blob in a marked file whose entry is not listed is not one
/// an earlier build left: it was put there. Its values are put back to
/// placeholders and the entry locked, so they are never applied. A blob
/// that could not be opened (the key failed) may be unbound or bound;
/// unless it was already shown to be one or the other, its entry stays
/// listed, so the marker never locks out values nobody has read yet.
fn apply_bound_marker(
    entries: &mut BTreeMap<u64, JournalEntry>,
    sealed: &mut BTreeMap<u64, Sealed>,
    marker: Option<&BTreeSet<u64>>,
) -> BTreeSet<u64> {
    let mut unopened = BTreeSet::new();
    for (id, s) in sealed.iter_mut() {
        if marker.is_none_or(|listed| listed.contains(id)) {
            if s.locked
                .as_ref()
                .is_some_and(|(e, _)| *e != ProtectError::NotThisChange)
            {
                unopened.insert(*id);
            }
            continue;
        }
        if s.bound || s.locked.is_some() {
            continue;
        }
        if let Some(e) = entries.get_mut(id) {
            for op in &mut e.ops {
                op.before = op_core::Value::Absent;
                op.after = op_core::Value::Absent;
            }
            e.ext = None;
            s.locked = Some((ProtectError::NotThisChange, e.reversibility));
        }
        s.bound = true;
    }
    unopened
}

// ---------------------------------------------------------------- sealed text

/// The free texts of a transition, in order: an abort reason, a failure
/// message, or the changed keys.
fn texts_of(kind: &TransitionKind) -> Vec<String> {
    match kind {
        TransitionKind::Aborted { reason } => vec![reason.clone()],
        TransitionKind::UndoFailed { failure } | TransitionKind::RedoFailed { failure } => {
            match failure {
                Failure::Apply { message, .. } => vec![message.clone()],
                Failure::StateChanged { keys } => keys.clone(),
            }
        }
        _ => Vec::new(),
    }
}

/// True if the transition carries text that would be written plain: not
/// empty, and not one of the journal's own placeholders.
fn has_plain_text(kind: &TransitionKind) -> bool {
    texts_of(kind)
        .iter()
        .any(|t| !t.is_empty() && t != SEALED_TEXT_PLACEHOLDER && t != UNSAVED_TEXT)
}

/// `kind` with its reason or message replaced by `text` and its key list
/// emptied.
fn redact(kind: &TransitionKind, text: &str) -> TransitionKind {
    let failure = |f: &Failure| match f {
        Failure::Apply { rolled_back, .. } => Failure::Apply {
            message: text.into(),
            rolled_back: *rolled_back,
        },
        Failure::StateChanged { .. } => Failure::StateChanged { keys: Vec::new() },
    };
    match kind {
        TransitionKind::Aborted { .. } => TransitionKind::Aborted {
            reason: text.into(),
        },
        TransitionKind::UndoFailed { failure: f } => TransitionKind::UndoFailed {
            failure: failure(f),
        },
        TransitionKind::RedoFailed { failure: f } => TransitionKind::RedoFailed {
            failure: failure(f),
        },
        other => other.clone(),
    }
}

/// True if `kind` is a text-carrying transition as written with the
/// placeholder (reason or message replaced, key list empty).
fn awaits_sealed_text(kind: &TransitionKind) -> bool {
    match kind {
        TransitionKind::Aborted { reason } => reason == SEALED_TEXT_PLACEHOLDER,
        TransitionKind::UndoFailed { failure } | TransitionKind::RedoFailed { failure } => {
            match failure {
                Failure::Apply { message, .. } => message == SEALED_TEXT_PLACEHOLDER,
                Failure::StateChanged { keys } => keys.is_empty(),
            }
        }
        _ => false,
    }
}

/// `kind` (written with the placeholder) with its real `texts` back, or
/// `None` if they do not fit it.
fn restore(kind: &TransitionKind, texts: Vec<String>) -> Option<TransitionKind> {
    if !awaits_sealed_text(kind) {
        return None;
    }
    let one = |texts: &[String]| (texts.len() == 1).then(|| texts[0].clone());
    Some(match kind {
        TransitionKind::Aborted { .. } => TransitionKind::Aborted {
            reason: one(&texts)?,
        },
        TransitionKind::UndoFailed { failure } | TransitionKind::RedoFailed { failure } => {
            let failure = match failure {
                Failure::Apply { rolled_back, .. } => Failure::Apply {
                    message: one(&texts)?,
                    rolled_back: *rolled_back,
                },
                Failure::StateChanged { .. } => Failure::StateChanged { keys: texts },
            };
            match kind {
                TransitionKind::UndoFailed { .. } => TransitionKind::UndoFailed { failure },
                _ => TransitionKind::RedoFailed { failure },
            }
        }
        _ => return None,
    })
}

/// Seals the texts of a transition of entry `id`.
fn seal_texts(
    id: u64,
    texts: Vec<String>,
    protector: &dyn Protector,
) -> Result<Vec<u8>, ProtectError> {
    let secret = DiskTextSecret { id, texts };
    let mut plain = encode(&secret);
    drop(secret);
    let sealed = protector.seal(&plain);
    zero(&mut plain);
    sealed
}

/// Opens the sealed texts of a transition of entry `id`.
fn open_texts(
    id: u64,
    blob: &[u8],
    protector: Option<&dyn Protector>,
) -> Result<Vec<String>, ProtectError> {
    let mut plain = protector.ok_or(ProtectError::NoKey)?.open(blob)?;
    let secret: Option<DiskTextSecret> = decode(&plain);
    zero(&mut plain);
    match secret {
        Some(s) if s.id == id => Ok(s.texts),
        _ => Err(ProtectError::CannotOpen(
            "the decrypted text does not belong to this change".into(),
        )),
    }
}

/// Every transition text's sealed blob, by entry id and history index,
/// whether it could be opened or not: a compaction writes each back
/// verbatim, never sealing again (so it cannot fail on the key), and a
/// later open with the right key shows text another key could not.
type TextBlobs = BTreeMap<u64, BTreeMap<usize, Vec<u8>>>;

/// Sealed transition texts by history index.
type IndexedTexts = Vec<(usize, Vec<u8>)>;

/// After entry `id`'s history lost its oldest `drained` transitions.
fn shift_text_blobs(locked: &mut TextBlobs, id: u64, drained: usize) {
    if drained == 0 {
        return;
    }
    if let Some(map) = locked.get_mut(&id) {
        *map = std::mem::take(map)
            .into_iter()
            .filter_map(|(i, b)| i.checked_sub(drained).map(|i| (i, b)))
            .collect();
        if map.is_empty() {
            locked.remove(&id);
        }
    }
}

/// `e` as a snapshot writes it, and the sealed texts to write after it by
/// history index: each text's kept blob, or (with a protector, for plain
/// text that has none) one sealed now; the placeholder is written in place
/// of every text that has a blob. Without any, `e` itself and nothing.
fn history_for_disk<'e>(
    e: &'e JournalEntry,
    blobs: &TextBlobs,
    protector: Option<&dyn Protector>,
) -> Result<(std::borrow::Cow<'e, JournalEntry>, IndexedTexts), ProtectError> {
    let kept = blobs.get(&e.id.0);
    let mut texts = IndexedTexts::new();
    let mut redacted: Option<JournalEntry> = None;
    for (i, t) in e.history.iter().enumerate() {
        let plain = has_plain_text(&t.kind);
        let blob = match (kept.and_then(|m| m.get(&i)), protector) {
            (Some(b), _) => b.clone(),
            (None, Some(p)) if plain => seal_texts(e.id.0, texts_of(&t.kind), p)?,
            _ => continue,
        };
        if plain {
            redacted.get_or_insert_with(|| e.clone()).history[i].kind =
                redact(&t.kind, SEALED_TEXT_PLACEHOLDER);
        }
        texts.push((i, blob));
    }
    let e = match redacted {
        Some(d) => std::borrow::Cow::Owned(d),
        None => std::borrow::Cow::Borrowed(e),
    };
    Ok((e, texts))
}

/// The frame kind and payload for `e`. Sealed if it was read sealed, or if
/// a protector is set and it carries values; plain otherwise. A newly made
/// seal is returned for the caller to keep once the write succeeded.
fn entry_payload(
    e: &JournalEntry,
    sealed: &BTreeMap<u64, Sealed>,
    protector: Option<&dyn Protector>,
    snapshot: bool,
) -> Result<(u16, Vec<u8>, Option<Sealed>), ProtectError> {
    let (plain_kind, sealed_kind) = if snapshot {
        (KIND_SNAPSHOT, KIND_SEALED_SNAPSHOT)
    } else {
        (KIND_RECORD, KIND_SEALED_RECORD)
    };
    if let Some(s) = sealed
        .get(&e.id.0)
        .filter(|s| s.keep() || protector.is_none())
    {
        let reversibility = s.locked.as_ref().map_or(e.reversibility, |l| l.1);
        let payload = encode(&DiskSealedEntry {
            entry: clear_part(e, reversibility),
            sealed: s.blob.clone(),
        });
        return Ok((sealed_kind, payload, None));
    }
    match protector {
        Some(p) if has_values(e) => {
            let blob = seal_entry(e, p)?;
            let payload = encode(&DiskSealedEntry {
                entry: clear_part(e, e.reversibility),
                sealed: blob.clone(),
            });
            Ok((
                sealed_kind,
                payload,
                Some(Sealed {
                    blob,
                    locked: None,
                    bound: true,
                }),
            ))
        }
        _ => Ok((plain_kind, encode(&DiskEntry::from(e)), None)),
    }
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// How long and how much history to keep. Entries whose outcome is unknown
/// are never dropped. Applied when the journal opens and after each write;
/// the space is reclaimed at the next compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub max_entries: Option<usize>,
    pub max_age_ms: Option<u64>,
    /// Upper bound on the encoded size of the kept entries.
    pub max_bytes: Option<u64>,
}

impl Default for Retention {
    fn default() -> Retention {
        Retention {
            max_entries: Some(1000),
            max_age_ms: Some(90 * DAY_MS),
            max_bytes: Some(8 * 1024 * 1024),
        }
    }
}

/// What to do when the middle of the log is damaged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CorruptionPolicy {
    /// Fail the open with [`OpenError::Corrupt`].
    #[default]
    Refuse,
    /// Keep every readable record, set the damaged file aside as
    /// `journal-<gen>.oxj.damaged`, and describe what was lost in
    /// [`OpenReport::salvage`]. Writers only.
    Salvage,
}

/// How to open a journal for writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalConfig {
    /// The journal's scope: `User` for the UI's journal, `Machine` for the
    /// helper's. Written into a new journal; an existing journal of the
    /// other scope is refused.
    pub scope: Scope,
    pub retention: Retention,
    /// Compact once the log has grown by more than this many bytes (or by
    /// more than its compacted size, whichever is larger).
    pub compact_slack_bytes: u64,
    /// Create the directory if it does not exist. Leave off where the
    /// directory's ownership and ACL must be checked first (the helper).
    pub create_dir: bool,
    pub on_corruption: CorruptionPolicy,
}

impl JournalConfig {
    pub fn user() -> JournalConfig {
        JournalConfig {
            scope: Scope::User,
            retention: Retention::default(),
            compact_slack_bytes: 256 * 1024,
            create_dir: false,
            on_corruption: CorruptionPolicy::Refuse,
        }
    }

    pub fn machine() -> JournalConfig {
        JournalConfig {
            scope: Scope::Machine,
            ..JournalConfig::user()
        }
    }
}

impl Default for JournalConfig {
    fn default() -> JournalConfig {
        JournalConfig::user()
    }
}

/// Why a journal could not be opened.
#[derive(Debug)]
pub enum OpenError {
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
    /// Another process (or another handle in this one) is the writer.
    /// Open read-only to show its history.
    Locked { dir: PathBuf },
    /// The file is not an OxidePanel journal.
    NotAJournal { path: PathBuf },
    /// Written by a newer OxidePanel. `min_reader` is the oldest format
    /// that can read it; a writer also needs `version` to be supported.
    UnsupportedVersion {
        path: PathBuf,
        version: u16,
        min_reader: u16,
        supported: u16,
    },
    /// A record kind this build does not know and may not skip.
    UnsupportedRecord { path: PathBuf, kind: u16 },
    /// Damage in the middle of the log, at byte `offset`.
    Corrupt {
        path: PathBuf,
        offset: u64,
        detail: String,
    },
    /// The journal in `dir` has the other scope.
    ScopeMismatch {
        dir: PathBuf,
        expected: Scope,
        found: Scope,
    },
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Io { path, error } => write!(f, "{}: {error}", path.display()),
            OpenError::Locked { dir } => write!(
                f,
                "the journal in {} is open in another OxidePanel window",
                dir.display()
            ),
            OpenError::NotAJournal { path } => {
                write!(f, "{} is not an OxidePanel journal", path.display())
            }
            OpenError::UnsupportedVersion {
                path,
                version,
                supported,
                ..
            } => write!(
                f,
                "{} was written by a newer OxidePanel (journal format {version}; \
                 this version supports up to {supported})",
                path.display()
            ),
            OpenError::UnsupportedRecord { path, kind } => write!(
                f,
                "{} holds a record of kind {kind} from a newer OxidePanel",
                path.display()
            ),
            OpenError::Corrupt {
                path,
                offset,
                detail,
            } => write!(
                f,
                "{} is damaged at byte {offset} ({detail})",
                path.display()
            ),
            OpenError::ScopeMismatch {
                dir,
                expected,
                found,
            } => write!(
                f,
                "the journal in {} is a {found:?} journal, not {expected:?}",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<OpenError> for JournalError {
    fn from(e: OpenError) -> JournalError {
        JournalError::Storage(e.to_string())
    }
}

/// What opening found and did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    pub generation: u64,
    /// Bytes of an incomplete last record that were dropped.
    pub torn_tail_bytes: u64,
    /// Files deleted: unfinished compactions and superseded generations.
    pub removed_files: Vec<PathBuf>,
    pub salvage: Option<SalvageReport>,
    /// A compaction that failed (not fatal).
    pub maintenance_error: Option<String>,
    /// Files the journal meant to erase, seal or tidy but could not (not
    /// fatal; tried again at the next open). See
    /// [`Journal::maintenance_problem`](crate::Journal::maintenance_problem)
    /// for a summary to show.
    pub cleanup: Vec<CleanupProblem>,
}

/// A file left behind by the journal's tidying. Holds no value: a file
/// name, a flag, and an OS error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupProblem {
    /// The file's name, without its folder.
    pub file: String,
    /// True if the file may still hold earlier values in readable form (a
    /// plain journal or salvage copy that could not be erased).
    pub may_hold_values: bool,
    /// What went wrong.
    pub error: String,
}

impl CleanupProblem {
    fn new(path: &Path, may_hold_values: bool, error: impl std::fmt::Display) -> CleanupProblem {
        CleanupProblem {
            file: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            may_hold_values,
            error: error.to_string(),
        }
    }
}

impl OpenReport {
    /// One line on what the journal could not tidy, or `None`. Names files
    /// only (no folder, no value).
    pub fn problem_summary(&self) -> Option<String> {
        let mut parts = Vec::new();
        let list = |plain: bool| -> Vec<String> {
            self.cleanup
                .iter()
                .filter(|p| p.may_hold_values == plain)
                .map(|p| format!("{} ({})", p.file, p.error))
                .collect()
        };
        let (plain, other) = (list(true), list(false));
        if !plain.is_empty() {
            parts.push(format!(
                "some old undo-history files could not be erased and may still hold \
                 earlier settings in readable form: {}",
                plain.join(", ")
            ));
        }
        if !other.is_empty() {
            parts.push(format!(
                "some old undo-history files could not be removed: {}",
                other.join(", ")
            ));
        }
        if let Some(e) = &self.maintenance_error {
            parts.push(format!("the undo history could not be compacted: {e}"));
        }
        if parts.is_empty() {
            return None;
        }
        Some(format!(
            "{}. OxidePanel tries again the next time it opens the history; a \
             program holding these files open (backup, sync or antivirus) can \
             cause this.",
            parts.join("; ")
        ))
    }
}

/// What [`CorruptionPolicy::Salvage`] skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SalvageReport {
    /// The damaged log, kept for inspection.
    pub damaged_file: PathBuf,
    /// `(offset, length)` of each unreadable byte range.
    pub skipped: Vec<(u64, u64)>,
    /// Readable records that no longer made sense without the lost ones
    /// (for example a transition of a change whose record was lost).
    pub dropped_records: usize,
}

/// The durable journal. See the module docs for the format and guarantees.
///
/// Opened either as the single writer ([`FileJournal::open`]) or as a
/// read-only view ([`FileJournal::open_read_only`]) that needs only read
/// access to the directory, takes no lock, and never modifies a file.
pub struct FileJournal<C: Clock = SystemClock> {
    dir: PathBuf,
    config: JournalConfig,
    clock: C,
    /// The writer lock; `None` for a read-only view.
    lock: Option<File>,
    log: Option<LogWriter>,
    header: Header,
    entries: BTreeMap<u64, JournalEntry>,
    next_id: u64,
    next_seq: u64,
    compacted_len: u64,
    report: OpenReport,
    evicted: Vec<ChangeId>,
    /// Seals values before they reach a file; `None` writes them plain.
    protector: Option<Arc<dyn Protector>>,
    /// Entries read or written sealed, by id.
    sealed: BTreeMap<u64, Sealed>,
    /// The sealed blob of every transition text.
    text_blobs: TextBlobs,
    /// Entries whose blobs were kept unread and may be unbound: listed in
    /// the bound-only marker (see [`apply_bound_marker`]).
    unopened: BTreeSet<u64>,
    /// The highest generation number of a file this journal wrote or could
    /// not remove: a new generation is numbered above it, so a file left
    /// behind never blocks a rewrite (and with none left behind, numbering
    /// is what it always was).
    top_generation: u64,
    /// The live generation may hold plain values (it was written before
    /// sealing, or has a torn tail): erasing it counts as such.
    live_may_be_plain: bool,
    pub(crate) faults: Faults,
}

impl<C: Clock> std::fmt::Debug for FileJournal<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileJournal")
            .field("dir", &self.dir)
            .field("read_only", &self.lock.is_none())
            .field("generation", &self.header.generation)
            .field("entries", &self.entries.len())
            .field("protected", &self.protector.is_some())
            .finish()
    }
}

impl FileJournal<SystemClock> {
    /// Opens (or creates) the journal in `dir` as its single writer.
    pub fn open(dir: impl AsRef<Path>, config: JournalConfig) -> Result<Self, OpenError> {
        FileJournal::open_with_clock(dir, config, SystemClock)
    }

    /// Opens the journal in `dir` read-only: for a second window, or the
    /// UI showing the machine journal. Needs only read access. An empty
    /// view if no journal exists yet. Call [`FileJournal::refresh`] to see
    /// the writer's later changes.
    pub fn open_read_only(dir: impl AsRef<Path>) -> Result<Self, OpenError> {
        let mut j = FileJournal::blank(dir.as_ref(), JournalConfig::default(), SystemClock);
        j.reload()?;
        Ok(j)
    }

    /// [`FileJournal::open`] with values sealed by `protector` (see the
    /// module docs). A journal holding plain values is rewritten sealed
    /// before this returns; if that fails, so does the open.
    pub fn open_protected(
        dir: impl AsRef<Path>,
        config: JournalConfig,
        protector: Arc<dyn Protector>,
    ) -> Result<Self, OpenError> {
        FileJournal::open_protected_with_clock(dir, config, SystemClock, protector)
    }

    /// [`FileJournal::open_read_only`] that can open sealed values. Never
    /// writes, so plain values already on disk stay as they are.
    pub fn open_read_only_protected(
        dir: impl AsRef<Path>,
        protector: Arc<dyn Protector>,
    ) -> Result<Self, OpenError> {
        let mut j = FileJournal::blank(dir.as_ref(), JournalConfig::default(), SystemClock);
        j.protector = Some(protector);
        j.reload()?;
        Ok(j)
    }
}

/// Cleared on every load.
struct Loaded {
    header: Header,
    path: PathBuf,
    entries: BTreeMap<u64, JournalEntry>,
    next_id: u64,
    next_seq: u64,
    valid_len: u64,
    file_len: u64,
    /// Generations other than the loaded one (unsealed newer, older).
    others: Vec<u64>,
    salvage: Option<(Vec<(u64, u64)>, usize)>,
    sealed: BTreeMap<u64, Sealed>,
    text_blobs: TextBlobs,
    /// A transition's free text is on disk unsealed.
    plain_texts: bool,
    /// The file has a [`KIND_BOUND_ONLY`] marker to trust.
    bound_marker: bool,
    /// Entries to list in the next marker (see [`apply_bound_marker`]).
    unopened: BTreeSet<u64>,
}

enum FileOutcome {
    Sealed(Box<Loaded>),
    /// Header or seal missing: a creation or compaction cut short, unless
    /// the file holds complete frames and nothing older exists.
    Unsealed {
        /// Complete frames read.
        frames: usize,
        /// Where reading stopped.
        offset: u64,
        /// With [`CorruptionPolicy::Salvage`]: the snapshot entries read.
        partial: Option<Box<Loaded>>,
    },
}

impl<C: Clock> FileJournal<C> {
    /// [`FileJournal::open`] with a custom clock.
    pub fn open_with_clock(
        dir: impl AsRef<Path>,
        config: JournalConfig,
        clock: C,
    ) -> Result<Self, OpenError> {
        FileJournal::open_inner(dir.as_ref(), config, clock, Faults::default(), None)
    }

    /// [`FileJournal::open_protected`] with a custom clock.
    pub fn open_protected_with_clock(
        dir: impl AsRef<Path>,
        config: JournalConfig,
        clock: C,
        protector: Arc<dyn Protector>,
    ) -> Result<Self, OpenError> {
        FileJournal::open_inner(
            dir.as_ref(),
            config,
            clock,
            Faults::default(),
            Some(protector),
        )
    }

    pub(crate) fn open_inner(
        dir: &Path,
        config: JournalConfig,
        clock: C,
        faults: Faults,
        protector: Option<Arc<dyn Protector>>,
    ) -> Result<Self, OpenError> {
        let io_err = |path: &Path| {
            let path = path.to_path_buf();
            move |error| OpenError::Io { path, error }
        };
        if config.create_dir {
            std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        }
        let lock = match acquire_lock(dir) {
            Ok(f) => f,
            Err(LockError::Held) => {
                return Err(OpenError::Locked {
                    dir: dir.to_path_buf(),
                });
            }
            Err(LockError::Io(e)) => return Err(io_err(&dir.join(io::LOCK_FILE))(e)),
        };
        let mut j = FileJournal::blank(dir, config, clock);
        j.faults = faults;
        j.lock = Some(lock);
        j.protector = protector;
        let salvage = j.config.on_corruption == CorruptionPolicy::Salvage;
        match load_dir(dir, salvage, j.protector.as_deref())? {
            None => {
                // A new journal. Any files present are unfinished creations.
                let gens = list_generations(dir).map_err(io_err(dir))?;

                j.header = Header {
                    version: FORMAT_VERSION,
                    min_reader: MIN_READER_VERSION,
                    header_len: format::HEADER_LEN,
                    scope: j.config.scope,
                    generation: gens.first().map_or(0, |g| g + 1),
                    uid: new_uid(),
                };
                j.remove_generations(&gens, true);
                let generation = j.header.generation.max(1);
                j.write_generation(generation)
                    .map_err(io_err(&generation_path(dir, generation)))?;
            }
            Some(loaded) => {
                let loaded = *loaded;
                if loaded.header.scope != j.config.scope {
                    return Err(OpenError::ScopeMismatch {
                        dir: dir.to_path_buf(),
                        expected: j.config.scope,
                        found: loaded.header.scope,
                    });
                }
                if loaded.header.version > FORMAT_VERSION {
                    // Readable (min_reader passed) but not ours to rewrite.
                    return Err(OpenError::UnsupportedVersion {
                        path: loaded.path,
                        version: loaded.header.version,
                        min_reader: loaded.header.min_reader,
                        supported: FORMAT_VERSION,
                    });
                }
                j.top_generation = loaded.header.generation;
                // Unfinished newer files and superseded older ones: either
                // may have been written before this journal sealed values.
                j.remove_generations(&loaded.others, true);
                j.report.torn_tail_bytes = loaded.file_len - loaded.valid_len;
                j.header = loaded.header;
                j.entries = loaded.entries;
                j.sealed = loaded.sealed;
                j.text_blobs = loaded.text_blobs;
                j.unopened = loaded.unopened;
                j.next_id = loaded.next_id;
                j.next_seq = loaded.next_seq;
                // Plain values or text on disk that this journal must seal.
                let unsealed = j.protector.is_some()
                    && (loaded.plain_texts
                        || j.entries.values().any(|e| {
                            has_values(e) && !j.sealed.get(&e.id.0).is_some_and(Sealed::keep)
                        }));
                // A torn tail may hold part of a plain value: appending
                // would only cut it off, leaving it in free space, so the
                // file is rewritten and erased whole instead.
                let torn = j.protector.is_some() && loaded.file_len > loaded.valid_len;
                // Without the marker, unbound blobs from the first sealing
                // build were accepted above: they are sealed again bound,
                // under the marker, now, so none is accepted afterwards.
                let unmarked = j.marks_bound() && !loaded.bound_marker;
                j.live_may_be_plain =
                    j.protector.is_some() && (unsealed || torn || loaded.salvage.is_some());
                if let Some((skipped, dropped_records)) = loaded.salvage {
                    // Keep a copy of the damaged file (sealed whole if this
                    // journal seals), then write the readable records as a
                    // new generation (which deletes the old one).
                    let damaged = match &j.protector {
                        Some(p) => {
                            let target = with_suffix(&loaded.path, ".damaged-sealed");
                            seal_copy(&loaded.path, &target, p.as_ref())?;
                            target
                        }
                        None => {
                            let mut damaged = loaded.path.clone().into_os_string();
                            damaged.push(".damaged");
                            let damaged = PathBuf::from(damaged);
                            if let Err(e) = std::fs::copy(&loaded.path, &damaged) {
                                return Err(io_err(&damaged)(e));
                            }
                            damaged
                        }
                    };
                    let next = j.next_generation();
                    j.write_generation(next)
                        .map_err(io_err(&generation_path(dir, next)))?;
                    j.report.salvage = Some(SalvageReport {
                        damaged_file: damaged,
                        skipped,
                        dropped_records,
                    });
                } else if j.header.version < FORMAT_VERSION || unsealed || torn || unmarked {
                    // Upgrade, or seal plain values: rewrite before appending.
                    // The old generation is overwritten and deleted after.
                    let next = j.next_generation();
                    j.write_generation(next)
                        .map_err(io_err(&generation_path(dir, next)))?;
                } else {
                    let log = LogWriter::open(&loaded.path, loaded.valid_len, &mut j.faults)
                        .map_err(io_err(&loaded.path))?;
                    j.compacted_len = log.len();
                    j.log = Some(log);
                }
            }
        }
        // Side files, only once the journal is known to be this scope's.
        if j.scrubs()
            && let Some(p) = j.protector.clone()
        {
            j.tidy_side_files(p.as_ref());
        }
        j.report.generation = j.header.generation;
        j.maintain();
        Ok(j)
    }

    fn blank(dir: &Path, config: JournalConfig, clock: C) -> Self {
        FileJournal {
            dir: dir.to_path_buf(),
            header: Header {
                version: FORMAT_VERSION,
                min_reader: MIN_READER_VERSION,
                header_len: format::HEADER_LEN,
                scope: config.scope,
                generation: 0,
                uid: 0,
            },
            config,
            clock,
            lock: None,
            log: None,
            entries: BTreeMap::new(),
            next_id: 1,
            next_seq: 0,
            compacted_len: 0,
            report: OpenReport::default(),
            evicted: Vec::new(),
            protector: None,
            sealed: BTreeMap::new(),
            text_blobs: BTreeMap::new(),
            unopened: BTreeSet::new(),
            top_generation: 0,
            live_may_be_plain: false,
            faults: Faults::default(),
        }
    }

    /// True if removed files are overwritten first: only a user journal
    /// that seals its values. Never the machine journal (the elevated
    /// helper's), so an elevated process never zeroes a file a planted
    /// link points at.
    fn scrubs(&self) -> bool {
        self.protector.is_some() && self.config.scope == Scope::User
    }

    /// Whether this journal writes the [`KIND_BOUND_ONLY`] marker: a
    /// sealing user journal. The helper's machine journal never does, so
    /// its bytes stay as they were.
    fn marks_bound(&self) -> bool {
        self.protector.is_some() && self.config.scope == Scope::User
    }

    /// The number for the next generation file.
    fn next_generation(&self) -> u64 {
        self.header.generation.max(self.top_generation) + 1
    }

    // ------------------------------------------------------------ queries

    /// The directory this journal lives in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The journal's scope (from its header).
    pub fn scope(&self) -> Scope {
        self.header.scope
    }

    /// A random id fixed when the journal was created; lets a merged
    /// history view tell two journals' `ChangeId`s apart.
    pub fn journal_uid(&self) -> u64 {
        self.header.uid
    }

    pub fn is_read_only(&self) -> bool {
        self.lock.is_none()
    }

    /// What the last open (or refresh) found.
    pub fn open_report(&self) -> &OpenReport {
        &self.report
    }

    /// Ids dropped by retention since the last call, so the owner can
    /// delete files that belong to them (the helper's restore payloads).
    pub fn take_evicted(&mut self) -> Vec<ChangeId> {
        std::mem::take(&mut self.evicted)
    }

    /// Every entry whose outcome is unknown (pending, interrupted or
    /// unknown), oldest first: what a reconciler has to look at.
    pub fn unsettled(&self) -> Vec<JournalEntry> {
        self.entries
            .values()
            .filter(|e| !e.is_settled())
            .cloned()
            .collect()
    }

    /// Re-reads the directory (read-only views; a writer already knows
    /// everything).
    pub fn refresh(&mut self) -> Result<(), JournalError> {
        if self.lock.is_some() {
            return Ok(());
        }
        self.reload().map_err(JournalError::from)
    }

    fn reload(&mut self) -> Result<(), OpenError> {
        // A compaction may delete the generation being read; try again.
        let mut last = None;
        for _ in 0..5 {
            match load_dir(&self.dir, false, self.protector.as_deref()) {
                Ok(loaded) => {
                    match loaded {
                        Some(l) => {
                            self.report.torn_tail_bytes = l.file_len - l.valid_len;
                            self.header = l.header;
                            self.entries = l.entries;
                            self.sealed = l.sealed;
                            self.text_blobs = l.text_blobs;
                            self.unopened = l.unopened;
                            self.next_id = l.next_id;
                        }
                        None => {
                            self.entries.clear();
                            self.sealed.clear();
                            self.text_blobs.clear();
                        }
                    }
                    self.report.generation = self.header.generation;
                    return Ok(());
                }
                Err(OpenError::Io { error, path })
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    last = Some(OpenError::Io { error, path });
                }
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| OpenError::Io {
            path: self.dir.clone(),
            error: std::io::ErrorKind::NotFound.into(),
        }))
    }

    // ------------------------------------------------------------ writes

    /// Records a change that has already been applied.
    pub fn record_with(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
    ) -> Result<JournalEntry, JournalError> {
        self.append_entry(change, opts, EntryStatus::Applied)
    }

    /// Records the intent to apply a change, before applying it (write-ahead,
    /// for the elevated helper). Follow with [`FileJournal::commit`] or
    /// [`FileJournal::abort`]; after a crash the entry shows as pending.
    pub fn begin(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
    ) -> Result<JournalEntry, JournalError> {
        self.append_entry(change, opts, EntryStatus::Pending)
    }

    /// The pending change `id` was applied.
    pub fn commit(&mut self, id: ChangeId) -> Result<JournalEntry, JournalError> {
        self.checked_transition(id, TransitionKind::Committed)
    }

    /// The pending change `id` was not applied.
    pub fn abort(
        &mut self,
        id: ChangeId,
        reason: impl Into<String>,
    ) -> Result<JournalEntry, JournalError> {
        self.checked_transition(
            id,
            TransitionKind::Aborted {
                reason: reason.into(),
            },
        )
    }

    /// Settles an entry whose outcome was unknown, after reading live state.
    pub fn resolve(&mut self, id: ChangeId, to: Resolution) -> Result<JournalEntry, JournalError> {
        self.checked_transition(id, TransitionKind::Resolved { to })
    }

    /// Rewrites the log with only the kept entries. Runs automatically as
    /// the log grows; returns (and clears) the ids evicted so far.
    pub fn compact(&mut self) -> Result<Vec<ChangeId>, JournalError> {
        self.writable()?;
        self.prune();
        let generation = self.next_generation();
        self.write_generation(generation)
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        Ok(self.take_evicted())
    }

    fn append_entry(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
        status: EntryStatus,
    ) -> Result<JournalEntry, JournalError> {
        self.writable()?;
        let id = ChangeId(self.next_id);
        let entry = JournalEntry::new(
            id,
            self.clock.now(),
            change,
            opts,
            self.header.scope,
            status,
        );
        // Never written plain when a protector is set: if sealing fails,
        // the change is not recorded.
        let (kind, payload, new_seal) =
            entry_payload(&entry, &self.sealed, self.protector.as_deref(), false).map_err(|e| {
                JournalError::Storage(format!("the undo history could not store it: {e}"))
            })?;
        if payload.len() > MAX_PAYLOAD as usize {
            return Err(JournalError::Storage("change too large to record".into()));
        }
        self.append(kind, &payload)?;
        self.next_id += 1;
        if let Some(sealed) = new_seal {
            self.sealed.insert(id.0, sealed);
        }
        self.entries.insert(id.0, entry.clone());
        self.maintain();
        Ok(entry)
    }

    fn checked_transition(
        &mut self,
        id: ChangeId,
        kind: TransitionKind,
    ) -> Result<JournalEntry, JournalError> {
        self.writable()?;
        let mut probe = self
            .entries
            .get(&id.0)
            .cloned()
            .ok_or(JournalError::NotFound(id))?;
        probe
            .apply(Transition {
                at: Timestamp(0),
                kind: kind.clone(),
            })
            .map_err(|reason| JournalError::InvalidTransition { id, reason })?;
        self.transition(id, kind)
    }

    /// Appends a transition, then applies it in memory. If the append
    /// fails, memory is unchanged, so it always matches the disk.
    fn transition(
        &mut self,
        id: ChangeId,
        kind: TransitionKind,
    ) -> Result<JournalEntry, JournalError> {
        let mut t = Transition {
            at: self.clock.now(),
            kind,
        };
        // Free text is never written plain when a protector is set: it is
        // sealed into a frame of its own, or (if sealing fails) not saved.
        let mut disk = t.clone();
        let mut sealed_text = None;
        let mut new_blob = None;
        if let Some(p) = self.protector.as_deref()
            && has_plain_text(&t.kind)
        {
            match seal_texts(id.0, texts_of(&t.kind), p) {
                Ok(blob) => {
                    disk.kind = redact(&t.kind, SEALED_TEXT_PLACEHOLDER);
                    sealed_text = Some(encode(&DiskSealedText {
                        id: id.0,
                        index: None,
                        sealed: blob.clone(),
                    }));
                    new_blob = Some(blob);
                }
                Err(_) => {
                    t.kind = redact(&t.kind, UNSAVED_TEXT);
                    disk = t.clone();
                }
            }
        }
        let mut updated = self
            .entries
            .get(&id.0)
            .cloned()
            .ok_or(JournalError::NotFound(id))?;
        let before = updated.history.len();
        updated
            .apply(t)
            .map_err(|reason| JournalError::InvalidTransition { id, reason })?;
        let payload = encode(&DiskTransitionEvent {
            id: id.0,
            transition: (&disk).into(),
        });
        match &sealed_text {
            Some(text) => {
                self.append_frames(&[(KIND_TRANSITION, &payload), (KIND_SEALED_TEXT, text)])?
            }
            None => self.append(KIND_TRANSITION, &payload)?,
        }
        shift_text_blobs(
            &mut self.text_blobs,
            id.0,
            before + 1 - updated.history.len(),
        );
        if let Some(blob) = new_blob {
            let index = updated.history.len() - 1;
            self.text_blobs.entry(id.0).or_default().insert(index, blob);
        }
        self.entries.insert(id.0, updated.clone());
        self.maintain();
        Ok(updated)
    }

    fn writable(&self) -> Result<(), JournalError> {
        match &self.log {
            None => Err(JournalError::ReadOnly),
            Some(log) if log.is_poisoned() => Err(JournalError::Storage(io::stopped_writing())),
            Some(_) => Ok(()),
        }
    }

    fn append(&mut self, kind: u16, payload: &[u8]) -> Result<(), JournalError> {
        self.append_frames(&[(kind, payload)])
    }

    /// Appends `frames` in one write: all of them, or (after a failure or
    /// a crash) none or a torn tail.
    fn append_frames(&mut self, frames: &[(u16, &[u8])]) -> Result<(), JournalError> {
        let log = self.log.as_mut().ok_or(JournalError::ReadOnly)?;
        let mut buf = Vec::new();
        for (seq, (kind, payload)) in (self.next_seq..).zip(frames) {
            buf.extend(encode_frame(*kind, seq, payload));
        }
        log.append(&buf, &mut self.faults)
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        self.next_seq += frames.len() as u64;
        Ok(())
    }

    /// Retention, then compaction if the log has grown enough. Failures
    /// here are not the caller's: the write itself is already durable.
    fn maintain(&mut self) {
        if self.log.as_ref().is_none_or(LogWriter::is_poisoned) {
            return;
        }
        self.prune();
        let len = self.log.as_ref().map_or(0, LogWriter::len);
        let grown = len.saturating_sub(self.compacted_len);
        if grown > self.config.compact_slack_bytes.max(self.compacted_len) {
            let generation = self.next_generation();
            if let Err(e) = self.write_generation(generation) {
                self.report.maintenance_error = Some(e.to_string());
            }
        }
    }

    /// Drops settled entries outside the retention policy.
    fn prune(&mut self) {
        let r = self.config.retention;
        let now = self.clock.now().0;
        let mut evict: Vec<u64> = Vec::new();
        if let Some(age) = r.max_age_ms {
            evict.extend(
                self.entries
                    .values()
                    .filter(|e| e.is_settled() && now.saturating_sub(e.timestamp.0) > age)
                    .map(|e| e.id.0),
            );
        }
        self.evict(&evict);
        // Count and size limits never evict the newest entry (just
        // recorded: its toast may still offer Undo), and unsettled entries
        // neither count nor go.
        let newest = self.entries.keys().next_back().copied();
        if let Some(max) = r.max_entries {
            let settled: Vec<u64> = self
                .entries
                .values()
                .filter(|e| e.is_settled() && Some(e.id.0) != newest)
                .map(|e| e.id.0)
                .collect();
            let newest_settled = newest
                .and_then(|id| self.entries.get(&id))
                .is_some_and(JournalEntry::is_settled);
            let count = settled.len() + usize::from(newest_settled);
            let excess = count.saturating_sub(max.max(1));
            self.evict(&settled[..excess.min(settled.len())]);
        }
        if let Some(max) = r.max_bytes {
            let sizes: Vec<(u64, u64, bool)> = self
                .entries
                .values()
                .map(|e| {
                    (
                        e.id.0,
                        entry_size(e, self.sealed.get(&e.id.0)),
                        e.is_settled() && Some(e.id.0) != newest,
                    )
                })
                .collect();
            let mut total: u64 = sizes.iter().map(|s| s.1).sum();
            let mut ids = Vec::new();
            for (id, size, settled) in sizes {
                if total <= max {
                    break;
                }
                if settled {
                    total -= size;
                    ids.push(id);
                }
            }
            self.evict(&ids);
        }
    }

    fn evict(&mut self, ids: &[u64]) {
        for id in ids {
            if self.entries.remove(id).is_some() {
                self.sealed.remove(id);
                self.text_blobs.remove(id);
                self.evicted.push(ChangeId(*id));
            }
        }
    }

    /// Writes generation `generation` holding every kept entry, then makes
    /// it the live log and deletes the previous one.
    fn write_generation(&mut self, generation: u64) -> std::io::Result<()> {
        let mut buf = encode_header(self.header.scope, generation, self.header.uid);
        let mut seq = 0u64;
        if self.marks_bound() {
            // Still unread blobs that may be unbound stay listed, so the
            // marker never refuses them once the key works again.
            let listed: Vec<u64> = self
                .unopened
                .iter()
                .copied()
                .filter(|id| {
                    self.entries.contains_key(id)
                        && self.sealed.get(id).is_some_and(|s| s.locked.is_some())
                })
                .collect();
            let marker = format::encode_bound_only(&listed);
            buf.extend(encode_frame(KIND_BOUND_ONLY, seq, &marker));
            seq += 1;
        }
        let mut new_seals = Vec::new();
        for e in self.entries.values() {
            let (e, texts) = history_for_disk(e, &self.text_blobs, self.protector.as_deref())
                .map_err(std::io::Error::other)?;
            let (kind, payload, new_seal) =
                entry_payload(&e, &self.sealed, self.protector.as_deref(), true)
                    .map_err(std::io::Error::other)?;
            if payload.len() > MAX_PAYLOAD as usize {
                return Err(std::io::Error::other("a change is too large to rewrite"));
            }
            buf.extend(encode_frame(kind, seq, &payload));
            if let Some(sealed) = new_seal {
                new_seals.push((e.id.0, sealed));
            }
            seq += 1;
            for (index, sealed) in texts {
                let text = encode(&DiskSealedText {
                    id: e.id.0,
                    index: Some(index as u32),
                    sealed,
                });
                buf.extend(encode_frame(KIND_SEALED_TEXT, seq, &text));
                seq += 1;
            }
        }
        // The seals belong to entries whose values never change: keeping
        // them is right whether or not the write below succeeds.
        self.sealed.extend(new_seals);
        let seal = DiskSeal {
            next_id: self.next_id,
            entry_count: self.entries.len() as u64,
        };
        buf.extend(encode_frame(KIND_SEAL, seq, &encode(&seal)));
        seq += 1;
        let path = generation_path(&self.dir, generation);
        if let Err(e) = write_generation(&path, &buf, &mut self.faults) {
            // A failed file that could not be removed: the next one goes
            // above it, or its `create_new` would fail every time.
            if std::fs::symlink_metadata(&path).is_ok() {
                self.top_generation = self.top_generation.max(generation);
            }
            // Still holding bytes (it could be neither removed nor
            // emptied): it may be complete, and the next open would take
            // it for the journal. Anything appended to the old one from
            // here would be lost behind it, so stop writing until reopened.
            if holds_bytes(&path)
                && let Some(log) = self.log.as_mut()
            {
                log.poison();
            }
            return Err(e);
        }
        self.top_generation = self.top_generation.max(generation);
        // The new generation is durable and sealed: from here on it is the
        // journal, whatever happens to the old one.
        match LogWriter::open(&path, buf.len() as u64, &mut self.faults) {
            Ok(log) => {
                let old = self.header.generation;
                self.log = Some(log);
                self.header.generation = generation;
                self.header.version = FORMAT_VERSION;
                self.header.min_reader = MIN_READER_VERSION;
                self.next_seq = seq;
                self.compacted_len = buf.len() as u64;
                let old_plain = std::mem::take(&mut self.live_may_be_plain);
                if old != 0 && old != generation {
                    self.remove_generations(&[old], old_plain);
                }
                Ok(())
            }
            Err(e) => {
                // Appending to the old generation would be lost behind the
                // new one: stop writing until reopened.
                if let Some(log) = self.log.as_mut() {
                    log.poison();
                }
                Err(e)
            }
        }
    }

    /// Deletes generation files. A user journal that seals values
    /// overwrites each with zeros first, since it may hold values written
    /// before sealing. A file that cannot be removed is left as it is and
    /// listed in [`OpenReport::cleanup`]; the next open tries again.
    /// `may_hold_values`: whether such a file may hold plain values.
    fn remove_generations(&mut self, gens: &[u64], may_hold_values: bool) {
        for g in gens {
            let path = generation_path(&self.dir, *g);
            let removed = if self.scrubs() {
                scrub_and_remove(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match removed {
                Ok(()) => self.report.removed_files.push(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    // Still there: the next generation is numbered above it.
                    self.top_generation = self.top_generation.max(*g);
                    self.report.cleanup.push(CleanupProblem::new(
                        &path,
                        may_hold_values && self.protector.is_some(),
                        e,
                    ));
                }
            }
        }
    }

    /// Finishes erasures cut short and replaces every plain salvage copy
    /// (`*.oxj.damaged`) with a sealed one, erasing the plain file. Never
    /// fails the open: whatever cannot be done is listed in
    /// [`OpenReport::cleanup`] and tried again at the next open. A plain
    /// copy left behind holds only what was already on disk; refusing the
    /// open would not remove it, and every new value is still sealed.
    fn tidy_side_files(&mut self, protector: &dyn Protector) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let path = entry.path();
            if io::is_scrub_name(name) {
                // An erasure cut short (or refused before): finish it.
                if let Err(e) = io::finish_scrub(&path) {
                    self.report
                        .cleanup
                        .push(CleanupProblem::new(&path, true, e));
                }
                continue;
            }
            if !is_damaged_copy_name(name) {
                continue;
            }
            // Only plain files of ours; a link or folder is left alone.
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
                    if m.len() == 0 {
                        // Nothing to seal.
                        if let Err(e) = std::fs::remove_file(&path)
                            && e.kind() != std::io::ErrorKind::NotFound
                        {
                            self.report
                                .cleanup
                                .push(CleanupProblem::new(&path, false, e));
                        }
                        continue;
                    }
                }
                _ => continue,
            }
            // `<x>.oxj.damaged` becomes `<x>.oxj.damaged-sealed`.
            let done = seal_copy(&path, &with_suffix(&path, "-sealed"), protector)
                .map_err(|e| match e {
                    OpenError::Io { error, .. } => error.to_string(),
                    other => other.to_string(),
                })
                .and_then(|()| scrub_and_remove(&path).map_err(|e| e.to_string()));
            if let Err(e) = done {
                self.report
                    .cleanup
                    .push(CleanupProblem::new(&path, true, e));
            }
        }
    }

    // ------------------------------------------------------------ undo/redo

    /// Refuses before anything is written or applied if `id`'s values are
    /// sealed and could not be opened: its ops hold placeholders.
    fn values_available(&self, id: ChangeId) -> Result<(), JournalError> {
        match self.sealed.get(&id.0).and_then(|s| s.locked.as_ref()) {
            Some((reason, _)) => Err(JournalError::ValuesUnavailable {
                id,
                reason: reason.clone(),
            }),
            None => Ok(()),
        }
    }

    fn undo_impl(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        reader: Option<&mut dyn ValueReader>,
        typed: bool,
    ) -> Result<ChangeRecord, JournalError> {
        let entry = self
            .entries
            .get(&id.0)
            .cloned()
            .ok_or(JournalError::NotFound(id))?;
        self.values_available(id)?;
        if entry.reversibility == Reversibility::Irreversible {
            return Err(JournalError::Irreversible(id));
        }
        match entry.status {
            EntryStatus::Applied => {}
            EntryStatus::Undone { .. } => return Err(JournalError::AlreadyUndone(id)),
            _ => return Err(JournalError::Unsettled(id)),
        }
        self.writable()?;
        let ops = entry.undo_ops();
        if let Some(reader) = reader {
            let stale = find_stale(&ops, reader).map_err(|error| JournalError::ApplyFailed {
                error,
                rolled_back: true,
            })?;
            if !stale.is_empty() {
                let already_done = entry.in_flight == Some(Operation::Undo)
                    && stale.len() == ops.len()
                    && stale
                        .iter()
                        .all(|(s, target)| s.actual.as_ref() == Some(target));
                if already_done {
                    // The interrupted undo had completed before the crash.
                    let e = self.transition(
                        id,
                        TransitionKind::Resolved {
                            to: Resolution::Undone,
                        },
                    )?;
                    return e.to_change_record().ok_or(JournalError::Unsettled(id));
                }
                let keys = stale.iter().map(|(s, _)| s.key.clone()).collect();
                let kind = if entry.in_flight.is_some() {
                    // An interrupted undo left the system somewhere in
                    // between: do not let it look settled as "applied".
                    TransitionKind::Resolved {
                        to: Resolution::Unknown,
                    }
                } else {
                    TransitionKind::UndoFailed {
                        failure: Failure::StateChanged { keys },
                    }
                };
                self.transition(id, kind)?;
                return Err(JournalError::StateChanged {
                    id,
                    stale: stale.into_iter().map(|(s, _)| s).collect(),
                    rolled_back: true,
                });
            }
        }
        let interrupted = entry.in_flight.is_some();
        self.run(id, &ops, applier, Operation::Undo, typed, interrupted)
    }

    fn redo_impl(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        let entry = self
            .entries
            .get(&id.0)
            .cloned()
            .ok_or(JournalError::NotFound(id))?;
        self.values_available(id)?;
        if entry.reversibility == Reversibility::Irreversible {
            return Err(JournalError::Irreversible(id));
        }
        match entry.status {
            EntryStatus::Undone { .. } => {}
            EntryStatus::Applied => return Err(JournalError::NotUndone(id)),
            _ => return Err(JournalError::Unsettled(id)),
        }
        self.writable()?;
        let interrupted = entry.in_flight.is_some();
        self.run(id, &entry.ops, applier, Operation::Redo, true, interrupted)
    }

    /// Write-ahead start, apply, then record the outcome. `interrupted`:
    /// this retries an undo or redo whose earlier outcome is unknown.
    fn run(
        &mut self,
        id: ChangeId,
        ops: &[op_core::ChangeOp],
        applier: &mut dyn ChangeApplier,
        op: Operation,
        typed: bool,
        interrupted: bool,
    ) -> Result<ChangeRecord, JournalError> {
        let (started, done) = match op {
            Operation::Undo => (TransitionKind::UndoStarted, TransitionKind::Undone),
            Operation::Redo => (TransitionKind::RedoStarted, TransitionKind::Redone),
        };
        // If this fails nothing has been applied.
        self.transition(id, started)?;
        match apply_ops(ops, applier) {
            Ok(()) => match self.transition(id, done) {
                Ok(e) => e.to_change_record().ok_or(JournalError::Unsettled(id)),
                Err(e) => Err(JournalError::Storage(format!(
                    "the change took effect but the journal could not record it, \
                     so it will show as interrupted ({e})"
                ))),
            },
            Err(f) => {
                let failure = failure_of(&f);
                let kind = match op {
                    // The earlier attempt may have changed things; this
                    // failure says nothing about where the system is.
                    _ if interrupted => TransitionKind::Resolved {
                        to: Resolution::Unknown,
                    },
                    Operation::Undo => TransitionKind::UndoFailed { failure },
                    Operation::Redo => TransitionKind::RedoFailed { failure },
                };
                // If this append fails the entry stays "interrupted" in
                // memory and on disk alike; the apply error matters more.
                let _ = self.transition(id, kind);
                Err(failure_to_error(id, ops, f, typed))
            }
        }
    }
}

fn failure_of(f: &ApplyFailure) -> Failure {
    match (&f.error, f.rolled_back) {
        (op_core::ApplyError::Conflict(key), true) => Failure::StateChanged {
            keys: vec![key.clone()],
        },
        (error, rolled_back) => Failure::Apply {
            message: error.to_string(),
            rolled_back,
        },
    }
}

/// About the size of `e`'s frame as written: the plain entry, or for a
/// sealed one the entry without its values plus the blob.
fn entry_size(e: &JournalEntry, sealed: Option<&Sealed>) -> u64 {
    let payload = match sealed {
        Some(s) => encode(&clear_part(e, e.reversibility)).len() + s.blob.len(),
        None => encode(&DiskEntry::from(e)).len(),
    };
    (payload + FRAME_HEADER_LEN) as u64
}

fn new_uid() -> u64 {
    use std::hash::BuildHasher;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::collections::hash_map::RandomState::new().hash_one((nanos, std::process::id()))
}

impl<C: Clock> Journal for FileJournal<C> {
    fn record(&mut self, change: NewChange) -> Result<ChangeRecord, JournalError> {
        let e = self.record_with(change, RecordOptions::default())?;
        e.to_change_record().ok_or(JournalError::Unsettled(e.id))
    }

    /// Applied and undone entries, newest first. Pending, aborted and
    /// unknown entries (which `ChangeRecord` cannot describe) are only in
    /// [`Journal::query`].
    fn list(&self) -> Result<Vec<ChangeRecord>, JournalError> {
        Ok(self
            .entries
            .values()
            .rev()
            .filter_map(JournalEntry::to_change_record)
            .collect())
    }

    fn get(&self, id: ChangeId) -> Result<ChangeRecord, JournalError> {
        self.entries
            .get(&id.0)
            .ok_or(JournalError::NotFound(id))?
            .to_change_record()
            .ok_or(JournalError::Unsettled(id))
    }

    fn undo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        self.undo_impl(id, applier, None, false)
    }

    fn entry(&self, id: ChangeId) -> Result<JournalEntry, JournalError> {
        self.entries
            .get(&id.0)
            .cloned()
            .ok_or(JournalError::NotFound(id))
    }

    fn query(&self, q: &Query) -> Result<Page, JournalError> {
        Ok(page_of(self.entries.values().rev().cloned(), q))
    }

    fn maintenance_problem(&self) -> Option<String> {
        self.report.problem_summary()
    }

    fn undo_checked(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
        reader: &mut dyn ValueReader,
    ) -> Result<ChangeRecord, JournalError> {
        self.undo_impl(id, applier, Some(reader), true)
    }

    fn redo(
        &mut self,
        id: ChangeId,
        applier: &mut dyn ChangeApplier,
    ) -> Result<ChangeRecord, JournalError> {
        self.redo_impl(id, applier)
    }

    fn record_with_options(
        &mut self,
        change: NewChange,
        opts: RecordOptions,
    ) -> Result<ChangeRecord, JournalError> {
        let e = self.record_with(change, opts)?;
        e.to_change_record().ok_or(JournalError::Unsettled(e.id))
    }

    fn uid(&self) -> Result<u64, JournalError> {
        Ok(self.journal_uid())
    }

    fn read_only(&self) -> Result<bool, JournalError> {
        Ok(self.is_read_only())
    }

    fn values_unavailable(&self, id: ChangeId) -> Result<Option<ProtectError>, JournalError> {
        if !self.entries.contains_key(&id.0) {
            return Err(JournalError::NotFound(id));
        }
        Ok(self
            .sealed
            .get(&id.0)
            .and_then(|s| s.locked.as_ref())
            .map(|l| l.0.clone()))
    }
}

// ---------------------------------------------------------------- loading

fn load_dir(
    dir: &Path,
    salvage: bool,
    protector: Option<&dyn Protector>,
) -> Result<Option<Box<Loaded>>, OpenError> {
    let gens = list_generations(dir).map_err(|error| OpenError::Io {
        path: dir.to_path_buf(),
        error,
    })?;
    let others = |g: u64| gens.iter().copied().filter(|&o| o != g).collect::<Vec<_>>();
    // The newest unsealed file that has complete frames in it.
    let mut incomplete = None;
    for &g in &gens {
        let path = generation_path(dir, g);
        let bytes = read_generation(&path).map_err(|error| OpenError::Io {
            path: path.clone(),
            error,
        })?;
        match load_file(&bytes, g, &path, salvage, protector)? {
            FileOutcome::Sealed(mut loaded) => {
                loaded.others = others(g);
                return Ok(Some(loaded));
            }
            FileOutcome::Unsealed {
                frames,
                offset,
                partial,
            } => {
                if frames > 0 && incomplete.is_none() {
                    incomplete = Some((g, path, offset, partial));
                }
            }
        }
    }
    // No sealed generation. Files without a single complete frame are a
    // creation cut short; anything more is damage, not to be discarded.
    match incomplete {
        None => Ok(None),
        Some((g, _, _, Some(mut partial))) => {
            partial.others = others(g);
            Ok(Some(partial))
        }
        Some((_, path, offset, None)) => Err(OpenError::Corrupt {
            path,
            offset,
            detail: "the journal file has no seal and there is no older one".into(),
        }),
    }
}

/// Rebuilds state from frames, validating every step.
struct Replay<'p> {
    salvage: bool,
    entries: BTreeMap<u64, JournalEntry>,
    next_id: u64,
    sealed: bool,
    protector: Option<&'p dyn Protector>,
    /// Entries read from sealed frames.
    sealed_entries: BTreeMap<u64, Sealed>,
    text_blobs: TextBlobs,
    /// Some transition text was read unsealed.
    plain_texts: bool,
    /// The entries a trusted [`KIND_BOUND_ONLY`] frame lists, if one was read.
    bound_marker: Option<BTreeSet<u64>>,
}

enum FrameProblem {
    /// Damage or inconsistency (salvage may skip it).
    Bad(&'static str),
    /// Fatal regardless of policy.
    Unsupported(u16),
}

impl Replay<'_> {
    /// A snapshot entry (before the seal).
    fn snapshot(&mut self, e: JournalEntry, sealed: Option<Sealed>) -> Result<(), FrameProblem> {
        use FrameProblem::Bad;
        if self.sealed {
            return Err(Bad("snapshot after the seal"));
        }
        let id = e.id.0;
        self.plain_texts |= e.history.iter().any(|t| has_plain_text(&t.kind));
        if self.entries.insert(id, e).is_some() {
            return Err(Bad("duplicate snapshot"));
        }
        if let Some(s) = sealed {
            self.sealed_entries.insert(id, s);
        }
        Ok(())
    }

    /// An appended entry (after the seal).
    fn record(&mut self, e: JournalEntry, sealed: Option<Sealed>) -> Result<(), FrameProblem> {
        use FrameProblem::Bad;
        if !self.sealed {
            return Err(Bad("record before the seal"));
        }
        let id = e.id.0;
        let in_order = if self.salvage {
            id >= self.next_id
        } else {
            id == self.next_id
        };
        if !in_order {
            return Err(Bad("record id out of order"));
        }
        self.next_id = id + 1;
        self.plain_texts |= e.history.iter().any(|t| has_plain_text(&t.kind));
        self.entries.insert(id, e);
        if let Some(s) = sealed {
            self.sealed_entries.insert(id, s);
        }
        Ok(())
    }

    fn open(&self, payload: &[u8]) -> Result<(JournalEntry, Option<Sealed>), FrameProblem> {
        let d: DiskSealedEntry =
            decode(payload).ok_or(FrameProblem::Bad("unreadable sealed record"))?;
        let (e, s) = open_sealed(d, self.protector);
        Ok((e, Some(s)))
    }

    /// A transition's sealed text: put back in place of its placeholder.
    /// Never fails the load: a frame that does not fit leaves the
    /// placeholder, and one that cannot be opened is kept to write back.
    fn sealed_text(&mut self, payload: &[u8]) {
        let Some(d) = decode::<DiskSealedText>(payload) else {
            return;
        };
        let Some(entry) = self.entries.get_mut(&d.id) else {
            return;
        };
        let index = match d.index {
            Some(i) => i as usize,
            None => match entry.history.len().checked_sub(1) {
                Some(i) => i,
                None => return,
            },
        };
        let Some(t) = entry.history.get_mut(index) else {
            return;
        };
        if !awaits_sealed_text(&t.kind) {
            return;
        }
        // Restored if it opens and fits; kept either way, to write back.
        if let Some(kind) = open_texts(d.id, &d.sealed, self.protector)
            .ok()
            .and_then(|texts| restore(&t.kind, texts))
        {
            t.kind = kind;
        }
        self.text_blobs
            .entry(d.id)
            .or_default()
            .insert(index, d.sealed);
    }

    fn apply(&mut self, kind: u16, payload: &[u8]) -> Result<(), FrameProblem> {
        use FrameProblem::Bad;
        match kind {
            KIND_SEAL => {
                let seal: DiskSeal = decode(payload).ok_or(Bad("unreadable seal"))?;
                if self.sealed {
                    return Err(Bad("second seal"));
                }
                if seal.entry_count != self.entries.len() as u64 && !self.salvage {
                    return Err(Bad("seal does not match the snapshot"));
                }
                if self
                    .entries
                    .keys()
                    .next_back()
                    .is_some_and(|&id| id >= seal.next_id)
                {
                    return Err(Bad("snapshot id beyond the seal"));
                }
                self.next_id = seal.next_id;
                self.sealed = true;
            }
            KIND_SNAPSHOT => {
                let e: DiskEntry = decode(payload).ok_or(Bad("unreadable snapshot"))?;
                self.snapshot(e.into(), None)?;
            }
            KIND_RECORD => {
                let e: DiskEntry = decode(payload).ok_or(Bad("unreadable record"))?;
                self.record(e.into(), None)?;
            }
            KIND_SEALED_SNAPSHOT => {
                let (e, s) = self.open(payload)?;
                self.snapshot(e, s)?;
            }
            KIND_SEALED_RECORD => {
                let (e, s) = self.open(payload)?;
                self.record(e, s)?;
            }
            KIND_TRANSITION => {
                let ev: DiskTransitionEvent =
                    decode(payload).ok_or(Bad("unreadable transition"))?;
                if !self.sealed {
                    return Err(Bad("transition before the seal"));
                }
                let entry = self
                    .entries
                    .get_mut(&ev.id)
                    .ok_or(Bad("transition of an unknown change"))?;
                let t: Transition = ev.transition.into();
                self.plain_texts |= has_plain_text(&t.kind);
                let before = entry.history.len();
                entry
                    .apply(t)
                    .map_err(|_| Bad("transition not valid in that state"))?;
                let drained = before + 1 - entry.history.len();
                shift_text_blobs(&mut self.text_blobs, ev.id, drained);
            }
            KIND_SEALED_TEXT => self.sealed_text(payload),
            KIND_BOUND_ONLY => self.bound_marker = format::decode_bound_only(payload),
            k if k & KIND_IGNORABLE != 0 => {}
            k => return Err(FrameProblem::Unsupported(k)),
        }
        Ok(())
    }
}

fn load_file(
    bytes: &[u8],
    generation: u64,
    path: &Path,
    salvage: bool,
    protector: Option<&dyn Protector>,
) -> Result<FileOutcome, OpenError> {
    let corrupt = |offset: usize, detail: &str| OpenError::Corrupt {
        path: path.to_path_buf(),
        offset: offset as u64,
        detail: detail.to_string(),
    };
    let header = match decode_header(bytes) {
        Ok(h) => h,
        Err(HeaderError::Truncated) => {
            return Ok(FileOutcome::Unsealed {
                frames: 0,
                offset: 0,
                partial: None,
            });
        }
        Err(HeaderError::NotAJournal) => {
            return Err(OpenError::NotAJournal {
                path: path.to_path_buf(),
            });
        }
        Err(HeaderError::TooNew {
            version,
            min_reader,
        }) => {
            return Err(OpenError::UnsupportedVersion {
                path: path.to_path_buf(),
                version,
                min_reader,
                supported: FORMAT_VERSION,
            });
        }
        Err(HeaderError::Corrupt(d)) => return Err(corrupt(0, d)),
    };
    if header.generation != generation {
        return Err(corrupt(16, "generation does not match the file name"));
    }
    let mut replay = Replay {
        salvage,
        entries: BTreeMap::new(),
        next_id: 1,
        sealed: false,
        protector,
        sealed_entries: BTreeMap::new(),
        text_blobs: BTreeMap::new(),
        plain_texts: false,
        bound_marker: None,
    };
    let mut skipped = Vec::new();
    let mut dropped = 0usize;
    let mut pos = header.header_len;
    let mut seq = 0u64;
    let mut torn_at = None;
    let mut frames = 0usize;
    while pos < bytes.len() {
        match parse_frame(bytes, pos) {
            Ok(frame) => {
                frames += 1;
                if frame.seq != seq && !salvage {
                    return Err(corrupt(pos, "record sequence"));
                }
                match replay.apply(frame.kind, &bytes[frame.payload_start..frame.end]) {
                    Ok(()) => {}
                    Err(FrameProblem::Unsupported(kind)) => {
                        return Err(OpenError::UnsupportedRecord {
                            path: path.to_path_buf(),
                            kind,
                        });
                    }
                    Err(FrameProblem::Bad(detail)) => {
                        if !salvage {
                            return Err(corrupt(pos, detail));
                        }
                        dropped += 1;
                    }
                }
                seq = frame.seq + 1;
                pos = frame.end;
            }
            Err(_) => match find_valid_frame(bytes, pos + 1) {
                Some(next) => {
                    if !salvage {
                        return Err(corrupt(pos, "damaged record followed by valid ones"));
                    }
                    skipped.push((pos as u64, (next - pos) as u64));
                    pos = next;
                }
                None => {
                    torn_at = Some(pos);
                    break;
                }
            },
        }
    }
    let valid_len = torn_at.unwrap_or(bytes.len());
    let unopened = apply_bound_marker(
        &mut replay.entries,
        &mut replay.sealed_entries,
        replay.bound_marker.as_ref(),
    );
    // Transitions were replayed with each entry's real reversibility; from
    // here on an entry whose values could not be opened is irreversible, so
    // no caller can apply its placeholders.
    for (id, s) in &replay.sealed_entries {
        if s.locked.is_some()
            && let Some(e) = replay.entries.get_mut(id)
        {
            e.reversibility = Reversibility::Irreversible;
        }
    }
    let sealed = replay.sealed;
    let salvaged = !skipped.is_empty() || dropped > 0 || !sealed;
    if !sealed {
        // Ids below the highest one seen may have been used: never reuse.
        replay.next_id = replay.entries.keys().next_back().map_or(1, |id| id + 1);
    }
    let loaded = Box::new(Loaded {
        header,
        path: path.to_path_buf(),
        entries: replay.entries,
        next_id: replay.next_id,
        next_seq: seq,
        valid_len: valid_len as u64,
        file_len: bytes.len() as u64,
        others: Vec::new(),
        salvage: salvaged.then_some((skipped, dropped)),
        sealed: replay.sealed_entries,
        text_blobs: replay.text_blobs,
        plain_texts: replay.plain_texts,
        bound_marker: replay.bound_marker.is_some(),
        unopened,
    });
    if !sealed {
        return Ok(FileOutcome::Unsealed {
            frames,
            offset: valid_len as u64,
            partial: salvage.then_some(loaded),
        });
    }
    Ok(FileOutcome::Sealed(loaded))
}

// ---------------------------------------------------------------- damaged copies

/// True for `journal-<16 hex>.oxj.damaged`, the plain salvage copy.
fn is_damaged_copy_name(name: &str) -> bool {
    name.strip_prefix("journal-")
        .and_then(|rest| rest.strip_suffix(".oxj.damaged"))
        .is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `path` with `suffix` appended to its file name.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// Writes `path` sealed whole to `target`, flushed. The original is left
/// for the caller. An existing `target` is removed first (a link is
/// removed, never followed) and the new file created fresh.
fn seal_copy(path: &Path, target: &Path, protector: &dyn Protector) -> Result<(), OpenError> {
    let io_err = |p: &Path| {
        let p = p.to_path_buf();
        move |error| OpenError::Io { path: p, error }
    };
    let mut plain = std::fs::read(path).map_err(io_err(path))?;
    let sealed = protector.seal(&plain);
    zero(&mut plain);
    let sealed = sealed.map_err(|e| io_err(path)(std::io::Error::other(e)))?;
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        match std::fs::remove_file(target) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        f.write_all(&sealed)?;
        f.sync_all()
    };
    write().map_err(io_err(target))
}
