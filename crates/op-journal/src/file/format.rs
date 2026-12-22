//! On-disk format, version 1.
//!
//! ```text
//! file    := header frame*
//! header  := magic "OXJRNL\x1a\n" (8)
//!            format_version u16 | min_reader_version u16 | header_len u16
//!            scope u8 | reserved u8 | generation u64 | journal_uid u64
//!            reserved u32 | crc32(header[..header_len-4]) u32
//! frame   := FRAME_MAGIC u32 | kind u16 | flags u16 | len u32 | seq u64
//!            crc32(frame header[..20]) u32 | crc32(payload) u32 | payload[len]
//! ```
//!
//! All integers are little-endian. A file is valid once it holds its
//! snapshot frames and a `SEAL` frame; `RECORD` and `TRANSITION` frames are
//! appended after the seal. `seq` counts frames from 0 within a file.
//! Payloads are postcard encodings of the `Disk*` types below, which mirror
//! `op_core` types so another crate's change cannot silently change the
//! format. **Never reorder or remove a `Disk*` field or variant**: postcard
//! is positional. Add new data as a new frame kind or a new format version.
//!
//! Frame kinds with bit 15 set may be skipped by readers that do not know
//! them; any other unknown kind is refused.
//!
//! # Sealed entries (still format version 1)
//!
//! A journal opened with a [`crate::Protector`] writes entries that carry
//! values as `SEALED_SNAPSHOT` (5) and `SEALED_RECORD` (6) frames instead of
//! `SNAPSHOT` and `RECORD`. Their payload is a [`DiskSealedEntry`]: the
//! entry's [`DiskEntry`] with every op's `before` and `after` set to
//! `Absent` and `ext` set to `None` (so id, time, description, area, keys,
//! scope, status and history stay readable), plus `sealed`, the protector's
//! sealing of [`BOUND_SECRET_MAGIC`] followed by a postcard
//! [`DiskBoundSecret`]: the entry's id and op keys and the real values and
//! `ext` (blobs from the first sealing builds hold a bare [`DiskSecret`]).
//! The two kinds are deliberately *not* ignorable: an older build must
//! refuse such a journal rather than read the placeholder `Absent` values
//! as real ones, which an undo would then write. Entries without ops or
//! `ext` have nothing to hide and stay plain `RECORD`/`SNAPSHOT` frames.
//! The header and `FORMAT_VERSION` are unchanged, so a journal without a
//! protector (the helper's) is written byte for byte as before.
//!
//! # Sealed text
//!
//! Transitions carry free text an applier or caller wrote: an abort
//! reason, a failure message, a list of changed keys. A journal with a
//! protector writes each such transition (in a `TRANSITION` frame, and in
//! a snapshot's `history`) with the reason or message replaced by
//! [`SEALED_TEXT_PLACEHOLDER`] and the key list empty, followed by a
//! `SEALED_TEXT` frame ([`KIND_SEALED_TEXT`], ignorable) holding the
//! sealed [`DiskTextSecret`]. A reader that skips the frame, or cannot
//! decrypt it, shows the placeholder; nothing it decides on (status,
//! reversibility, undo) depends on the text.

use crate::entry::{
    EntryStatus, Failure, JournalEntry, Operation, Resolution, Transition, TransitionKind,
};
use op_core::{ChangeId, ChangeOp, Reversibility, Scope, Timestamp, Value};
use serde::{Deserialize, Serialize};

pub const MAGIC: [u8; 8] = *b"OXJRNL\x1a\n";
/// The format this build writes.
pub const FORMAT_VERSION: u16 = 1;
/// The oldest reader that can read what this build writes.
pub const MIN_READER_VERSION: u16 = 1;
pub const HEADER_LEN: usize = 40;
/// Bytes needed to read magic, versions and header length.
pub const HEADER_PREFIX: usize = 14;

pub const FRAME_MAGIC: u32 = 0x524A_4FA5;
pub const FRAME_HEADER_LEN: usize = 28;
/// Largest payload accepted on read or write.
pub const MAX_PAYLOAD: u32 = 16 * 1024 * 1024;

pub const KIND_SEAL: u16 = 1;
pub const KIND_SNAPSHOT: u16 = 2;
pub const KIND_RECORD: u16 = 3;
pub const KIND_TRANSITION: u16 = 4;
/// A snapshot entry whose values are sealed ([`DiskSealedEntry`]).
pub const KIND_SEALED_SNAPSHOT: u16 = 5;
/// An appended entry whose values are sealed ([`DiskSealedEntry`]).
pub const KIND_SEALED_RECORD: u16 = 6;
/// The sealed free text of one transition (see "Sealed text" above).
/// Ignorable: a reader that skips it shows the placeholder instead.
pub const KIND_SEALED_TEXT: u16 = KIND_IGNORABLE | 7;
/// Payload: `2`, then a postcard `Vec<u64>` of entry ids ([`encode_bound_only`]).
/// First frame of every generation a sealing user journal writes. An
/// unbound blob (as the first sealing builds wrote) is refused, not used,
/// unless its entry is listed: those are the entries whose blobs were kept
/// without being opened (the key failed) when the journal first wrote the
/// marker, so nobody could tell whether they were bound. A listed blob that
/// opens unbound is used and sealed again bound, and drops off the list.
/// A journal without the marker is from before it: its unbound blobs are
/// used and sealed again bound at the writer open. A payload of `1` (one
/// build wrote it, listing nothing, even over blobs it never opened) is not
/// trusted and counts as no marker. Older builds skip the frame (ignorable).
pub const KIND_BOUND_ONLY: u16 = KIND_IGNORABLE | 8;
const BOUND_ONLY_V2: u8 = 2;

/// The [`KIND_BOUND_ONLY`] payload listing `unopened` entry ids.
pub fn encode_bound_only(unopened: &[u64]) -> Vec<u8> {
    let mut out = vec![BOUND_ONLY_V2];
    out.extend(encode(&unopened.to_vec()));
    out
}

/// The entry ids a [`KIND_BOUND_ONLY`] payload lists, or `None` if it is
/// not a marker to trust (the first version's `1`). Anything unreadable is
/// a marker that lists nothing: damage never widens what is accepted.
pub fn decode_bound_only(payload: &[u8]) -> Option<std::collections::BTreeSet<u64>> {
    match payload.split_first() {
        Some((&1, [])) => None,
        Some((&BOUND_ONLY_V2, rest)) => Some(
            decode::<Vec<u64>>(rest)
                .map(|ids| ids.into_iter().collect())
                .unwrap_or_default(),
        ),
        _ => Some(Default::default()),
    }
}
/// Written in place of an abort reason or failure message whose real text
/// is in a following [`KIND_SEALED_TEXT`] frame (changed-key lists are
/// written empty). Also what is shown when that text cannot be decrypted.
pub const SEALED_TEXT_PLACEHOLDER: &str = "(details are saved encrypted and cannot be shown here)";
/// Written when the text could not be encrypted: it was not saved.
pub const UNSAVED_TEXT: &str = "(details were not saved: they could not be encrypted)";
pub const KIND_IGNORABLE: u16 = 0x8000;

// ---------------------------------------------------------------- CRC-32

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32 (IEEE 802.3, as in zip and PNG).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in bytes {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

// ---------------------------------------------------------------- header

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub min_reader: u16,
    pub header_len: usize,
    pub scope: Scope,
    pub generation: u64,
    pub uid: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// Shorter than a header: a file whose creation was cut short.
    Truncated,
    NotAJournal,
    /// Written by a newer format this build cannot read.
    TooNew {
        version: u16,
        min_reader: u16,
    },
    Corrupt(&'static str),
}

pub fn encode_header(scope: Scope, generation: u64, uid: u64) -> Vec<u8> {
    let mut h = Vec::with_capacity(HEADER_LEN);
    h.extend_from_slice(&MAGIC);
    h.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    h.extend_from_slice(&MIN_READER_VERSION.to_le_bytes());
    h.extend_from_slice(&(HEADER_LEN as u16).to_le_bytes());
    h.push(scope_byte(scope));
    h.push(0);
    h.extend_from_slice(&generation.to_le_bytes());
    h.extend_from_slice(&uid.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    let crc = crc32(&h);
    h.extend_from_slice(&crc.to_le_bytes());
    debug_assert_eq!(h.len(), HEADER_LEN);
    h
}

pub fn decode_header(buf: &[u8]) -> Result<Header, HeaderError> {
    if buf.len() < MAGIC.len() {
        return Err(if MAGIC.starts_with(buf) {
            HeaderError::Truncated
        } else {
            HeaderError::NotAJournal
        });
    }
    if buf[..8] != MAGIC {
        return Err(HeaderError::NotAJournal);
    }
    if buf.len() < HEADER_PREFIX {
        return Err(HeaderError::Truncated);
    }
    let version = u16_at(buf, 8);
    let min_reader = u16_at(buf, 10);
    let header_len = u16_at(buf, 12) as usize;
    // Checked before the CRC so a newer layout is refused clearly.
    if min_reader > FORMAT_VERSION {
        return Err(HeaderError::TooNew {
            version,
            min_reader,
        });
    }
    // Formats this build knows have exactly this header; only a newer one
    // may extend it. (Otherwise a damaged length could make a whole file
    // look like a creation that was cut short.)
    let len_ok = if version <= FORMAT_VERSION {
        header_len == HEADER_LEN
    } else {
        header_len >= HEADER_LEN
    };
    if version == 0 || !len_ok {
        return Err(HeaderError::Corrupt("bad version or header length"));
    }
    if buf.len() < header_len {
        return Err(HeaderError::Truncated);
    }
    let crc = u32_at(buf, header_len - 4);
    if crc32(&buf[..header_len - 4]) != crc {
        return Err(HeaderError::Corrupt("header checksum"));
    }
    let scope = match buf[14] {
        0 => Scope::User,
        1 => Scope::Machine,
        _ => return Err(HeaderError::Corrupt("bad scope")),
    };
    Ok(Header {
        version,
        min_reader,
        header_len,
        scope,
        generation: u64_at(buf, 16),
        uid: u64_at(buf, 24),
    })
}

fn scope_byte(s: Scope) -> u8 {
    match s {
        Scope::User => 0,
        Scope::Machine => 1,
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

// ---------------------------------------------------------------- frames

pub fn encode_frame(kind: u16, seq: u64, payload: &[u8]) -> Vec<u8> {
    assert!(!payload.is_empty() && payload.len() <= MAX_PAYLOAD as usize);
    let mut f = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    f.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
    f.extend_from_slice(&kind.to_le_bytes());
    f.extend_from_slice(&0u16.to_le_bytes());
    f.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    f.extend_from_slice(&seq.to_le_bytes());
    let hcrc = crc32(&f);
    f.extend_from_slice(&hcrc.to_le_bytes());
    f.extend_from_slice(&crc32(payload).to_le_bytes());
    f.extend_from_slice(payload);
    f
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: u16,
    pub seq: u64,
    pub start: usize,
    pub payload_start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The frame runs past the end of the buffer.
    Truncated,
    BadMagic,
    BadHeaderCrc,
    BadLength,
    BadPayloadCrc,
}

/// Parses the frame starting at `pos`. All-zero bytes never parse: the
/// magic is non-zero and empty payloads are refused.
pub fn parse_frame(buf: &[u8], pos: usize) -> Result<Frame, FrameError> {
    let rest = &buf[pos..];
    if rest.len() < 4 {
        return Err(if FRAME_MAGIC.to_le_bytes().starts_with(rest) {
            FrameError::Truncated
        } else {
            FrameError::BadMagic
        });
    }
    if u32_at(rest, 0) != FRAME_MAGIC {
        return Err(FrameError::BadMagic);
    }
    if rest.len() < FRAME_HEADER_LEN {
        return Err(FrameError::Truncated);
    }
    if crc32(&rest[..20]) != u32_at(rest, 20) {
        return Err(FrameError::BadHeaderCrc);
    }
    let len = u32_at(rest, 8);
    if len == 0 || len > MAX_PAYLOAD {
        return Err(FrameError::BadLength);
    }
    let payload_start = pos + FRAME_HEADER_LEN;
    let end = payload_start + len as usize;
    if end > buf.len() {
        return Err(FrameError::Truncated);
    }
    if crc32(&buf[payload_start..end]) != u32_at(rest, 24) {
        return Err(FrameError::BadPayloadCrc);
    }
    Ok(Frame {
        kind: u16_at(rest, 4),
        seq: u64_at(rest, 12),
        start: pos,
        payload_start,
        end,
    })
}

/// The first offset at or after `from` where a complete, valid frame
/// starts.
pub fn find_valid_frame(buf: &[u8], from: usize) -> Option<usize> {
    let magic = FRAME_MAGIC.to_le_bytes();
    let mut pos = from;
    while pos + FRAME_HEADER_LEN <= buf.len() {
        let at = pos + buf[pos..].windows(4).position(|w| w == magic)?;
        if parse_frame(buf, at).is_ok() {
            return Some(at);
        }
        pos = at + 1;
    }
    None
}

// ---------------------------------------------------------------- payloads

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskSeal {
    pub next_id: u64,
    pub entry_count: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskTransitionEvent {
    pub id: u64,
    pub transition: DiskTransition,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskEntry {
    pub id: u64,
    pub at: u64,
    pub description: String,
    pub reversible: bool,
    pub scope: DiskScope,
    pub area: Option<String>,
    pub ext: Option<Vec<u8>>,
    pub ops: Vec<DiskOp>,
    pub status: DiskStatus,
    pub in_flight: Option<DiskOperation>,
    pub history: Vec<DiskTransition>,
}

/// An entry whose values are sealed. `entry` holds placeholders (`Absent`
/// values, no `ext`); `sealed` is the protector's output for a
/// [`DiskSecret`]. `Debug` shows only the blob's length.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskSealedEntry {
    pub entry: DiskEntry,
    pub sealed: Vec<u8>,
}

impl std::fmt::Debug for DiskSealedEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskSealedEntry")
            .field("id", &self.entry.id)
            .field("sealed_len", &self.sealed.len())
            .finish()
    }
}

/// What a [`DiskSealedEntry`] seals: one `(before, after)` per op, in op
/// order, and the entry's `ext`. No `Debug`: it holds the values.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskSecret {
    pub ops: Vec<DiskSecretOp>,
    pub ext: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskSecretOp {
    pub before: DiskValue,
    pub after: DiskValue,
}

/// Starts the plain text of a [`DiskBoundSecret`]. A plain [`DiskSecret`]
/// (as the first sealing builds wrote it) starts with its op count and
/// then an `Option` tag (0 or 1), so it never starts `00 FF`.
pub const BOUND_SECRET_MAGIC: [u8; 4] = [0x00, 0xFF, b'O', b'B'];

/// What a sealed entry's blob holds: [`BOUND_SECRET_MAGIC`], then this.
/// The entry's id and op keys are sealed with the values, so a blob moved
/// to another entry (by someone who can write the folder but not decrypt)
/// does not open there. Blobs written before this (a bare [`DiskSecret`])
/// still open, and are sealed again bound at the next rewrite. No `Debug`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskBoundSecret {
    pub id: u64,
    pub keys: Vec<DiskOpKey>,
    pub secret: DiskSecret,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskOpKey {
    pub area: String,
    pub key: String,
}

/// Payload of a [`KIND_SEALED_TEXT`] frame: the sealed text of one
/// transition of entry `id`. `index`: its position in the entry's history
/// (in a snapshot), or `None` for the transition just before this frame.
/// `Debug` shows only the blob's length.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskSealedText {
    pub id: u64,
    pub index: Option<u32>,
    pub sealed: Vec<u8>,
}

impl std::fmt::Debug for DiskSealedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskSealedText")
            .field("id", &self.id)
            .field("index", &self.index)
            .field("sealed_len", &self.sealed.len())
            .finish()
    }
}

/// What a [`DiskSealedText`] seals: the entry's id (so it does not open
/// for another entry) and the transition's texts in order (one reason or
/// message, or the changed keys). No `Debug`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskTextSecret {
    pub id: u64,
    pub texts: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskScope {
    User,
    Machine,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskOp {
    pub area: String,
    pub key: String,
    pub scope: DiskScope,
    pub before: DiskValue,
    pub after: DiskValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskValue {
    Absent,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Text(String),
    TextList(Vec<String>),
    Bytes(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskStatus {
    Pending,
    Applied,
    Aborted,
    Undone { at: u64 },
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskOperation {
    Undo,
    Redo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskTransition {
    pub at: u64,
    pub kind: DiskTransitionKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskTransitionKind {
    Committed,
    Aborted { reason: String },
    UndoStarted,
    Undone,
    UndoFailed { failure: DiskFailure },
    RedoStarted,
    Redone,
    RedoFailed { failure: DiskFailure },
    Resolved { to: DiskResolution },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskFailure {
    StateChanged { keys: Vec<String> },
    Apply { message: String, rolled_back: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiskResolution {
    Applied,
    Undone,
    Aborted,
    Unknown,
}

pub fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    // Serialising these plain types into a Vec cannot fail.
    postcard::to_allocvec(v).unwrap_or_default()
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Option<T> {
    match postcard::take_from_bytes::<T>(bytes) {
        Ok((v, [])) => Some(v),
        _ => None,
    }
}

// ---------------------------------------------------------------- mapping

impl From<Scope> for DiskScope {
    fn from(s: Scope) -> DiskScope {
        match s {
            Scope::User => DiskScope::User,
            Scope::Machine => DiskScope::Machine,
        }
    }
}
impl From<DiskScope> for Scope {
    fn from(s: DiskScope) -> Scope {
        match s {
            DiskScope::User => Scope::User,
            DiskScope::Machine => Scope::Machine,
        }
    }
}

impl From<&Value> for DiskValue {
    fn from(v: &Value) -> DiskValue {
        match v {
            Value::Absent => DiskValue::Absent,
            Value::Bool(b) => DiskValue::Bool(*b),
            Value::Int(i) => DiskValue::Int(*i),
            Value::UInt(u) => DiskValue::UInt(*u),
            Value::Text(s) => DiskValue::Text(s.clone()),
            Value::TextList(l) => DiskValue::TextList(l.clone()),
            Value::Bytes(b) => DiskValue::Bytes(b.clone()),
        }
    }
}
impl From<DiskValue> for Value {
    fn from(v: DiskValue) -> Value {
        match v {
            DiskValue::Absent => Value::Absent,
            DiskValue::Bool(b) => Value::Bool(b),
            DiskValue::Int(i) => Value::Int(i),
            DiskValue::UInt(u) => Value::UInt(u),
            DiskValue::Text(s) => Value::Text(s),
            DiskValue::TextList(l) => Value::TextList(l),
            DiskValue::Bytes(b) => Value::Bytes(b),
        }
    }
}

impl From<&ChangeOp> for DiskOp {
    fn from(o: &ChangeOp) -> DiskOp {
        DiskOp {
            area: o.area.clone(),
            key: o.key.clone(),
            scope: o.scope.into(),
            before: (&o.before).into(),
            after: (&o.after).into(),
        }
    }
}
impl From<DiskOp> for ChangeOp {
    fn from(o: DiskOp) -> ChangeOp {
        ChangeOp {
            area: o.area,
            key: o.key,
            scope: o.scope.into(),
            before: o.before.into(),
            after: o.after.into(),
        }
    }
}

impl From<&Failure> for DiskFailure {
    fn from(f: &Failure) -> DiskFailure {
        match f {
            Failure::StateChanged { keys } => DiskFailure::StateChanged { keys: keys.clone() },
            Failure::Apply {
                message,
                rolled_back,
            } => DiskFailure::Apply {
                message: message.clone(),
                rolled_back: *rolled_back,
            },
        }
    }
}
impl From<DiskFailure> for Failure {
    fn from(f: DiskFailure) -> Failure {
        match f {
            DiskFailure::StateChanged { keys } => Failure::StateChanged { keys },
            DiskFailure::Apply {
                message,
                rolled_back,
            } => Failure::Apply {
                message,
                rolled_back,
            },
        }
    }
}

impl From<Resolution> for DiskResolution {
    fn from(r: Resolution) -> DiskResolution {
        match r {
            Resolution::Applied => DiskResolution::Applied,
            Resolution::Undone => DiskResolution::Undone,
            Resolution::Aborted => DiskResolution::Aborted,
            Resolution::Unknown => DiskResolution::Unknown,
        }
    }
}
impl From<DiskResolution> for Resolution {
    fn from(r: DiskResolution) -> Resolution {
        match r {
            DiskResolution::Applied => Resolution::Applied,
            DiskResolution::Undone => Resolution::Undone,
            DiskResolution::Aborted => Resolution::Aborted,
            DiskResolution::Unknown => Resolution::Unknown,
        }
    }
}

impl From<&Transition> for DiskTransition {
    fn from(t: &Transition) -> DiskTransition {
        use DiskTransitionKind as D;
        use TransitionKind as K;
        let kind = match &t.kind {
            K::Committed => D::Committed,
            K::Aborted { reason } => D::Aborted {
                reason: reason.clone(),
            },
            K::UndoStarted => D::UndoStarted,
            K::Undone => D::Undone,
            K::UndoFailed { failure } => D::UndoFailed {
                failure: failure.into(),
            },
            K::RedoStarted => D::RedoStarted,
            K::Redone => D::Redone,
            K::RedoFailed { failure } => D::RedoFailed {
                failure: failure.into(),
            },
            K::Resolved { to } => D::Resolved { to: (*to).into() },
        };
        DiskTransition { at: t.at.0, kind }
    }
}
impl From<DiskTransition> for Transition {
    fn from(t: DiskTransition) -> Transition {
        use DiskTransitionKind as D;
        use TransitionKind as K;
        let kind = match t.kind {
            D::Committed => K::Committed,
            D::Aborted { reason } => K::Aborted { reason },
            D::UndoStarted => K::UndoStarted,
            D::Undone => K::Undone,
            D::UndoFailed { failure } => K::UndoFailed {
                failure: failure.into(),
            },
            D::RedoStarted => K::RedoStarted,
            D::Redone => K::Redone,
            D::RedoFailed { failure } => K::RedoFailed {
                failure: failure.into(),
            },
            D::Resolved { to } => K::Resolved { to: to.into() },
        };
        Transition {
            at: Timestamp(t.at),
            kind,
        }
    }
}

impl From<&JournalEntry> for DiskEntry {
    fn from(e: &JournalEntry) -> DiskEntry {
        DiskEntry {
            id: e.id.0,
            at: e.timestamp.0,
            description: e.description.clone(),
            reversible: e.reversibility == Reversibility::Reversible,
            scope: e.scope.into(),
            area: e.area.clone(),
            ext: e.ext.clone(),
            ops: e.ops.iter().map(DiskOp::from).collect(),
            status: match e.status {
                EntryStatus::Pending => DiskStatus::Pending,
                EntryStatus::Applied => DiskStatus::Applied,
                EntryStatus::Aborted => DiskStatus::Aborted,
                EntryStatus::Undone { at } => DiskStatus::Undone { at: at.0 },
                EntryStatus::Unknown => DiskStatus::Unknown,
            },
            in_flight: e.in_flight.map(|o| match o {
                Operation::Undo => DiskOperation::Undo,
                Operation::Redo => DiskOperation::Redo,
            }),
            history: e.history.iter().map(DiskTransition::from).collect(),
        }
    }
}
impl From<DiskEntry> for JournalEntry {
    fn from(e: DiskEntry) -> JournalEntry {
        JournalEntry {
            id: ChangeId(e.id),
            timestamp: Timestamp(e.at),
            description: e.description,
            reversibility: if e.reversible {
                Reversibility::Reversible
            } else {
                Reversibility::Irreversible
            },
            scope: e.scope.into(),
            area: e.area,
            ext: e.ext,
            ops: e.ops.into_iter().map(ChangeOp::from).collect(),
            status: match e.status {
                DiskStatus::Pending => EntryStatus::Pending,
                DiskStatus::Applied => EntryStatus::Applied,
                DiskStatus::Aborted => EntryStatus::Aborted,
                DiskStatus::Undone { at } => EntryStatus::Undone { at: Timestamp(at) },
                DiskStatus::Unknown => EntryStatus::Unknown,
            },
            in_flight: e.in_flight.map(|o| match o {
                DiskOperation::Undo => Operation::Undo,
                DiskOperation::Redo => Operation::Redo,
            }),
            history: e.history.into_iter().map(Transition::from).collect(),
        }
    }
}
