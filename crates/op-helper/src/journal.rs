//! The machine-change journal (design section 7), behind [`MachineJournal`]
//! so the on-disk journal in `op-journal` can replace these implementations.
//!
//! Write protocol (7.3): append `Pending` and make it durable, **then**
//! apply, then append the terminal state and make it durable. At start the
//! helper reconciles every `Pending` record without a terminal state against
//! live state ([`crate::handler::Handler::reconcile`]).
//!
//! Two implementations:
//!
//! * [`MemJournal`]: an in-memory event log for tests, which can be
//!   truncated at any write point to simulate a crash.
//! * [`FileJournal`]: an append-only file of checksummed postcard events
//!   behind a versioned header (format in [`LOG_MAGIC`]), with
//!   `FlushFileBuffers` (via `File::sync_data`) after each, and restore
//!   payloads in `payload\<id>.bin`. It follows `op-journal`'s file rules
//!   (header with a format and a minimum reader version, a CRC per frame, a
//!   torn tail truncated durably before anything is appended, damage
//!   before valid data refused, a newer format refused) without its record
//!   model, which is the UI's `ChangeRecord`, not the helper's.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use op_proto::{
    AdapterGuid, DnsConfig, EnvName, EnvSnap, Guid, IpFamily, Ipv4Config, MachineStartupId,
    NetworkCategory, NetworkId, PowerSettingId, PowerSource, ServiceAction, ServiceName, Snapshot,
    StartType, TimeZoneSetting, WlanProfileName,
};

/// A machine change, as journalled: what was changed and to what. Values
/// for undo come from here and from the record's `before`, never from the
/// UI (7.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Dns {
        adapter: AdapterGuid,
        family: IpFamily,
        to: DnsConfig,
    },
    Ipv4 {
        adapter: AdapterGuid,
        to: Ipv4Config,
    },
    AdapterEnabled {
        adapter: AdapterGuid,
        to: bool,
    },
    NetworkCategory {
        network: NetworkId,
        to: NetworkCategory,
    },
    /// `present: false` deletes; `true` restores from the payload.
    WlanProfile {
        interface: Guid,
        profile: WlanProfileName,
        present: bool,
    },
    ServiceStartType {
        service: ServiceName,
        to: StartType,
    },
    ServiceControl {
        service: ServiceName,
        action: ServiceAction,
    },
    StartupEnabled {
        entry: MachineStartupId,
        to: bool,
    },
    /// `present: false` deletes; `true` restores from the payload.
    /// `enabled` and `executable` describe the entry when it was deleted,
    /// so a restore applies the same binary-location policy as enabling.
    StartupEntry {
        entry: MachineStartupId,
        present: bool,
        enabled: bool,
        executable: Option<PathBuf>,
    },
    Hibernation {
        to: bool,
    },
    FastStartup {
        to: bool,
    },
    PowerSetting {
        scheme: Guid,
        setting: PowerSettingId,
        source: PowerSource,
        to: u32,
    },
    /// The new file's digest; the bytes written are not journalled, the
    /// previous bytes are the payload.
    HostsFile {
        to_digest: [u8; 32],
    },
    // Protocol 3.
    AutoTime {
        to: bool,
    },
    AutoTimeZone {
        to: bool,
    },
    TimeZone {
        to: TimeZoneSetting,
    },
    // Protocol 6 (`docs/design/protocol-6.md`).
    /// A machine environment variable becomes `to` (value-free: a keyed
    /// digest). The bytes before and after live only in the record's
    /// payload, `payload\<id>.bin`, which only administrators can read.
    MachineEnvVar {
        name: EnvName,
        to: EnvSnap,
    },
    /// The Control Panel redirect turned on or off (B.6). Every field is
    /// decided at planning, from the state observed before the write.
    ControlPanelRedirect {
        enabled: bool,
        /// The views this change writes or removes the redirect in.
        changed: ViewFlags,
        /// Enable: the views whose `control.exe` key this change creates
        /// (absent before it). Undo of an enable: the keys it deletes once
        /// empty.
        created_key: ViewFlags,
        /// Disable: the views where it removes a value an older install
        /// left (stale ours), which no undo restores.
        stale_removed: ViewFlags,
    },
}

/// One flag per IFEO view of `control.exe`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ViewFlags {
    pub native: bool,
    pub wow32: bool,
}

impl ViewFlags {
    pub const NONE: ViewFlags = ViewFlags {
        native: false,
        wow32: false,
    };

    pub fn any(self) -> bool {
        self.native || self.wow32
    }

    /// The flags set here and not in `other`.
    pub fn without(self, other: ViewFlags) -> ViewFlags {
        ViewFlags {
            native: self.native && !other.native,
            wow32: self.wow32 && !other.wow32,
        }
    }
}

/// How a record ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordState {
    Pending,
    Committed,
    Aborted { os_code: u32 },
    Reconciled(Reconciled),
}

/// What start-up reconciliation concluded about a `Pending` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reconciled {
    /// Live state equals `after`.
    Committed,
    /// Live state equals `before`. No longer concluded (a change that reads
    /// as before may still land, so reconciliation says `Unknown`); kept
    /// because journals written by earlier helpers hold it.
    Aborted,
    /// Anything else, live == before included: shown to the user, never
    /// undone automatically; undo answers "not yet" while it reads as
    /// before.
    Unknown,
}

impl RecordState {
    /// True if the change took effect and may be undone.
    pub fn is_applied(self) -> bool {
        matches!(
            self,
            RecordState::Committed | RecordState::Reconciled(Reconciled::Committed)
        )
    }
}

/// A record before it has an id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRecord {
    pub time_unix_ms: u64,
    /// SID of the UI user the helper acts for (from the client's token).
    pub acting_for: String,
    /// Logon-session LUID of the UI's token.
    pub logon_luid: u64,
    pub ui_pid: u32,
    pub change: Change,
    pub before: Snapshot,
    pub after: Snapshot,
    pub undoes: Option<u64>,
}

/// A journal record (7.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub entry: NewRecord,
    pub state: RecordState,
    pub has_payload: bool,
}

/// A journal failure. A failure before the change (availability check or
/// `begin`) means nothing was changed. A failure of `finish` after a
/// successful apply leaves the change applied with its record `Pending`
/// until start-up reconciliation; the UI must re-read live state whenever
/// it receives `HelperError::JournalUnavailable`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// The location failed its integrity check, or is missing (7.1).
    Unavailable(String),
    /// A read or write failed.
    Io(String),
    /// Another process (a second helper, while the first is still running)
    /// holds `machine.log` open for writing. The journal has one writer at
    /// a time: this open is refused before anything is read or written.
    InUse(String),
}

/// The helper's machine journal.
pub trait MachineJournal: Send {
    /// `Ok` if records can be written now.
    fn available(&self) -> Result<(), JournalError>;
    /// Durably appends a `Pending` record (and its restore payload, which
    /// only admins can read) and returns its id.
    fn begin(&mut self, rec: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError>;
    /// Durably appends the terminal state of record `id`.
    fn finish(&mut self, id: u64, state: RecordState) -> Result<(), JournalError>;
    fn get(&self, id: u64) -> Result<Option<Record>, JournalError>;
    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError>;
    /// Records still `Pending`.
    fn pending(&self) -> Result<Vec<Record>, JournalError>;
    /// The latest applied record whose `undoes` is `id`, if any.
    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError>;
    /// An undo of `id` whose outcome is not confirmed (`Pending` or
    /// `Unknown`) and that is newer than every applied undo of `id`: it may
    /// still take effect, so `id` counts as being undone. The default (for
    /// journals outside this crate) knows of none.
    fn unconfirmed_undo(&self, _id: u64) -> Result<Option<u64>, JournalError> {
        Ok(None)
    }
}

/// One line of the append-only log. `Begin` is much larger than `Finish`;
/// events are short-lived and written one at a time, so boxing would only
/// add an allocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Begin {
        id: u64,
        entry: NewRecord,
        has_payload: bool,
    },
    Finish {
        id: u64,
        state: RecordState,
    },
}

/// Folds an event log into records.
fn replay(events: &[Event]) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for ev in events {
        match ev {
            Event::Begin {
                id,
                entry,
                has_payload,
            } => out.push(Record {
                id: *id,
                entry: entry.clone(),
                state: RecordState::Pending,
                has_payload: *has_payload,
            }),
            Event::Finish { id, state } => {
                if let Some(r) = out.iter_mut().find(|r| r.id == *id) {
                    r.state = *state;
                }
            }
        }
    }
    out
}

/// See [`MachineJournal::unconfirmed_undo`].
fn unconfirmed_undo_in(records: &[Record], id: u64) -> Option<u64> {
    let applied = undone_by_in(records, id).unwrap_or(0);
    records
        .iter()
        .filter(|r| r.entry.undoes == Some(id) && r.id > applied)
        .filter(|r| {
            matches!(
                r.state,
                RecordState::Pending | RecordState::Reconciled(Reconciled::Unknown)
            )
        })
        .map(|r| r.id)
        .max()
}

/// The latest applied record that undoes `id` (a change undone, redone and
/// undone again has two).
fn undone_by_in(records: &[Record], id: u64) -> Option<u64> {
    records
        .iter()
        .filter(|r| r.entry.undoes == Some(id) && r.state.is_applied())
        .map(|r| r.id)
        .max()
}

/// In-memory journal for tests.
#[derive(Debug, Default, Clone)]
pub struct MemJournal {
    events: Vec<Event>,
    payloads: HashMap<u64, Vec<u8>>,
    next_id: u64,
    /// When set, [`MachineJournal::available`] fails with this reason.
    pub unavailable: Option<String>,
    /// When true, `finish` fails: simulates a crash after applying.
    pub fail_finish: bool,
}

impl MemJournal {
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// A copy holding only the first `n` events: the journal as a crash
    /// after `n` durable writes would leave it.
    pub fn truncated(&self, n: usize) -> Self {
        let events = self.events[..n.min(self.events.len())].to_vec();
        let max_id = events
            .iter()
            .map(|e| match e {
                Event::Begin { id, .. } | Event::Finish { id, .. } => *id,
            })
            .max()
            .unwrap_or(0);
        Self {
            payloads: self
                .payloads
                .iter()
                .filter(|(id, _)| **id <= max_id)
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            events,
            next_id: max_id,
            unavailable: None,
            fail_finish: false,
        }
    }

    pub fn records(&self) -> Vec<Record> {
        replay(&self.events)
    }

    /// Replaces a saved payload: a journal file altered on disk.
    #[cfg(test)]
    pub fn replace_payload(&mut self, id: u64, payload: Vec<u8>) {
        self.payloads.insert(id, payload);
    }
}

impl MachineJournal for MemJournal {
    fn available(&self) -> Result<(), JournalError> {
        match &self.unavailable {
            Some(r) => Err(JournalError::Unavailable(r.clone())),
            None => Ok(()),
        }
    }

    fn begin(&mut self, entry: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.available()?;
        self.next_id += 1;
        let id = self.next_id;
        let has_payload = payload.is_some();
        if let Some(p) = payload {
            self.payloads.insert(id, p);
        }
        self.events.push(Event::Begin {
            id,
            entry,
            has_payload,
        });
        Ok(id)
    }

    fn finish(&mut self, id: u64, state: RecordState) -> Result<(), JournalError> {
        if self.fail_finish {
            return Err(JournalError::Io("simulated crash".into()));
        }
        self.events.push(Event::Finish { id, state });
        Ok(())
    }

    fn get(&self, id: u64) -> Result<Option<Record>, JournalError> {
        Ok(self.records().into_iter().find(|r| r.id == id))
    }

    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError> {
        Ok(self.payloads.get(&id).cloned())
    }

    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        Ok(self
            .records()
            .into_iter()
            .filter(|r| r.state == RecordState::Pending)
            .collect())
    }

    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError> {
        Ok(undone_by_in(&self.records(), id))
    }

    fn unconfirmed_undo(&self, id: u64) -> Result<Option<u64>, JournalError> {
        Ok(unconfirmed_undo_in(&self.records(), id))
    }
}

/// Largest event body the file journal writes or reads back.
const MAX_EVENT: usize = 64 * 1024;

/// `machine.log`, format version 1. All integers little-endian.
///
/// ```text
/// file   := header frame*
/// header := LOG_MAGIC (8) | format_version u16 | min_reader_version u16
///           | crc32(the 12 bytes before) u32
/// frame  := FRAME_MAGIC u32 | len u32 | crc32(the 8 bytes before) u32
///           | crc32(body) u32 | body[len]          (body: postcard Event)
/// ```
///
/// Reading follows `op-journal`'s rules (`op_journal::file`):
///
/// * An empty file, or one holding only a torn header (shorter than the
///   header and only a prefix of it or zeros, or exactly a header whose
///   checksum fails, with nothing after it), is a new journal: the header
///   is written and made durable. It held no record.
/// * A header whose checksum fails with anything after it is damage: the
///   journal is unavailable.
/// * A header whose `min_reader_version` is above [`LOG_FORMAT_VERSION`]
///   was written by a newer OxidePanel: unavailable, never "repaired".
/// * A frame that fails any check (magic, header checksum, length, body
///   checksum, or runs past the end of the file) is a **torn tail** only
///   if no valid frame (all four checks passing) starts anywhere after
///   it; then it is cut off durably at open, before anything is appended,
///   so a new record never lands behind it. A torn append was never
///   acknowledged (its `sync_data` had not returned), so nothing that
///   happened is lost. With a valid frame after it, it is **damage**: the
///   journal is unavailable and nothing is cut. So damage to a length
///   field in the middle of the file cannot pass for a torn tail.
/// * A frame that passes every check but does not decode was written by a
///   newer OxidePanel (a new `Change` or `Snapshot` variant): unavailable.
///   A new record kind therefore needs no version bump to be refused by an
///   older helper; a change to the meaning of existing fields needs
///   [`LOG_FORMAT_VERSION`] and the minimum reader version raised. Never
///   add fields to `Event`, `NewRecord` or `RecordState`: postcard ignores
///   unused trailing bytes, so an older reader would accept such a frame
///   and drop the field.
///
/// A file without the header is the format before version 1 (`len u32 |
/// body`, no magic, no checksum), from builds up to `89a50bd`. It is
/// converted to version 1 once, at open, and only if it reads cleanly to
/// its last byte: nothing in that format tells a torn end from damage or
/// from a newer build's record, so one that does not (a torn or damaged
/// end, or a log the old defect already hit) is unavailable, and nothing
/// is cut. The conversion never leaves the log half-written: the new file
/// is written beside it as `machine.log.convert.tmp`, made durable, moved
/// to `machine.log.convert` with a write-through move (durable before
/// `machine.log` is touched), copied over `machine.log`, made durable, and
/// only then removed. An open that finds `.convert` finishes the copy,
/// unless `machine.log` already starts with `.convert`'s content (the copy
/// finished and records may have been appended since; only the removal
/// was lost), and refuses if `.convert` does not read cleanly. One that
/// finds only `.convert.tmp` removes it when `machine.log` is still in the
/// old format (not yet touched); if `machine.log` was touched (the move
/// was lost, which the write-through move should rule out), `.convert.tmp`
/// is treated as `.convert`. A header-less file holding no record at all, and no valid
/// version 1 frame either (a version 1 journal whose magic is damaged is
/// unavailable, not empty), becomes a version 1 journal.
pub const LOG_MAGIC: [u8; 8] = *b"OXPHJRN\n";
/// The `machine.log` format this build writes.
pub const LOG_FORMAT_VERSION: u16 = 1;
/// The oldest reader that can read what this build writes.
const LOG_MIN_READER_VERSION: u16 = 1;
const LOG_HEADER_LEN: usize = 16;
/// Start of every version 1 frame (non-zero, so zeros never parse).
const FRAME_MAGIC: u32 = 0x4A48_5046;
const FRAME_HEADER_LEN: usize = 16;

/// Which framing the open log uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFormat {
    /// Before version 1: `len u32 | body`.
    Unversioned,
    /// Version 1: see [`LOG_MAGIC`].
    V1,
}

/// CRC-32 (IEEE 802.3, reflected, as zip and `op-journal` use).
fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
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
    let mut c = !0u32;
    for &b in bytes {
        c = TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn log_header() -> [u8; LOG_HEADER_LEN] {
    let mut h = [0u8; LOG_HEADER_LEN];
    h[..8].copy_from_slice(&LOG_MAGIC);
    h[8..10].copy_from_slice(&LOG_FORMAT_VERSION.to_le_bytes());
    h[10..12].copy_from_slice(&LOG_MIN_READER_VERSION.to_le_bytes());
    let c = crc32(&h[..12]);
    h[12..16].copy_from_slice(&c.to_le_bytes());
    h
}

/// One version 1 frame around `body`.
fn v1_frame(body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(FRAME_HEADER_LEN + body.len());
    f.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
    f.extend_from_slice(&(body.len() as u32).to_le_bytes());
    let c = crc32(&f[..8]);
    f.extend_from_slice(&c.to_le_bytes());
    f.extend_from_slice(&crc32(body).to_le_bytes());
    f.extend_from_slice(body);
    f
}

/// The body of the version 1 frame at `at`, if every check passes.
fn v1_frame_at(bytes: &[u8], at: usize) -> Option<&[u8]> {
    let rest = &bytes[at..];
    if rest.len() < FRAME_HEADER_LEN
        || u32_at(rest, 0) != FRAME_MAGIC
        || crc32(&rest[..8]) != u32_at(rest, 8)
    {
        return None;
    }
    let n = u32_at(rest, 4) as usize;
    if n == 0 || n > MAX_EVENT || rest.len() < FRAME_HEADER_LEN + n {
        return None;
    }
    let body = &rest[FRAME_HEADER_LEN..FRAME_HEADER_LEN + n];
    (crc32(body) == u32_at(rest, 12)).then_some(body)
}

/// Whether a complete, valid version 1 frame starts anywhere at or after
/// `from` (`op-journal`'s `find_valid_frame`).
fn v1_valid_frame_after(bytes: &[u8], from: usize) -> bool {
    let magic = FRAME_MAGIC.to_le_bytes();
    (from..bytes.len().saturating_sub(FRAME_HEADER_LEN - 1))
        .any(|at| bytes[at..at + 4] == magic && v1_frame_at(bytes, at).is_some())
}

/// The unversioned frame at `at`: `Some(Ok(event, end))` when it is
/// complete and decodes, `Some(Err(()))` when complete but undecodable,
/// `None` when it is not a complete frame.
fn legacy_frame_at(bytes: &[u8], at: usize) -> Option<Result<(Event, usize), ()>> {
    let rest = &bytes[at..];
    if rest.len() < 4 {
        return None;
    }
    let n = u32_at(rest, 0) as usize;
    if n == 0 || n > MAX_EVENT || rest.len() < 4 + n {
        return None;
    }
    Some(
        postcard::from_bytes::<Event>(&rest[4..4 + n])
            .map(|ev| (ev, at + 4 + n))
            .map_err(|_| ()),
    )
}

/// Whether, from some offset after `from`, unversioned frames that decode
/// run exactly to the end of the file: then what failed at `from - 1` is
/// damage with records behind it, not a torn tail.
fn legacy_records_after(bytes: &[u8], from: usize) -> bool {
    (from..bytes.len()).any(|start| {
        let mut at = start;
        loop {
            match legacy_frame_at(bytes, at) {
                Some(Ok((_, end))) if end == bytes.len() => return true,
                Some(Ok((_, end))) => at = end,
                _ => return false,
            }
        }
    })
}

/// What reading `machine.log` found.
#[derive(Debug)]
struct LoadedLog {
    format: LogFormat,
    events: Vec<Event>,
    /// Bytes to keep; anything after is a torn tail to cut off.
    keep: usize,
    /// The file has no (complete) header yet: write one at `keep` = 0.
    needs_header: bool,
}

impl LoadedLog {
    fn is_v1(&self) -> bool {
        self.format == LogFormat::V1
    }
}

/// Reads the log by the rules on [`LOG_MAGIC`]. `Err` is a sentence for
/// `JournalError::Unavailable`.
fn load_log(bytes: &[u8]) -> Result<LoadedLog, String> {
    let header = log_header();
    let fresh = LoadedLog {
        format: LogFormat::V1,
        events: Vec::new(),
        keep: 0,
        needs_header: true,
    };
    let starts_with_magic = bytes.len() >= 8 && bytes[..8] == LOG_MAGIC;
    if !starts_with_magic {
        if bytes.len() < LOG_HEADER_LEN
            && (bytes == &header[..bytes.len()] || bytes.iter().all(|b| *b == 0))
        {
            return Ok(fresh);
        }
        let old = parse_legacy(bytes)?;
        if !old.events.is_empty() {
            if old.keep < bytes.len() {
                return Err(format!(
                    "the journal is in the format before version 1 and does not read cleanly \
                     to its end (from byte {}); it is not converted, and nothing is cut",
                    old.keep
                ));
            }
            return Ok(old);
        }
        // No unversioned record either. A version 1 journal whose header
        // is damaged must not pass for an empty file and be cut.
        if v1_valid_frame_after(bytes, 0) {
            return Err("the journal's header is damaged".into());
        }
        return Ok(fresh);
    }
    if bytes.len() < LOG_HEADER_LEN {
        return Ok(fresh); // a header torn after its magic
    }
    if crc32(&bytes[..12]) != u32_at(bytes, 12) {
        if bytes.len() == LOG_HEADER_LEN {
            return Ok(fresh); // a header torn while it was written, nothing after it
        }
        return Err("the journal's header is damaged".into());
    }
    let format_version = u16::from_le_bytes([bytes[8], bytes[9]]);
    let min_reader = u16::from_le_bytes([bytes[10], bytes[11]]);
    if min_reader > LOG_FORMAT_VERSION {
        return Err(format!(
            "the journal was written by a newer OxidePanel (format {format_version}, needs a \
             reader of format {min_reader}; this helper reads format {LOG_FORMAT_VERSION})"
        ));
    }
    parse_v1(bytes)
}

fn parse_v1(bytes: &[u8]) -> Result<LoadedLog, String> {
    let mut events = Vec::new();
    let mut at = LOG_HEADER_LEN;
    while at < bytes.len() {
        let Some(body) = v1_frame_at(bytes, at) else {
            if v1_valid_frame_after(bytes, at + 1) {
                return Err(format!(
                    "the journal is damaged at byte {at}, with records after the damage"
                ));
            }
            break; // torn tail
        };
        match postcard::from_bytes::<Event>(body) {
            Ok(ev) => events.push(ev),
            Err(_) => {
                return Err(format!(
                    "the journal holds a record written by a newer OxidePanel (at byte {at})"
                ));
            }
        }
        at += FRAME_HEADER_LEN + body.len();
    }
    Ok(LoadedLog {
        format: LogFormat::V1,
        events,
        keep: at,
        needs_header: false,
    })
}

fn parse_legacy(bytes: &[u8]) -> Result<LoadedLog, String> {
    let mut events = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match legacy_frame_at(bytes, at) {
            Some(Ok((ev, end))) => {
                events.push(ev);
                at = end;
            }
            Some(Err(())) if at + 4 + (u32_at(bytes, at) as usize) < bytes.len() => {
                return Err(format!("the journal is damaged at byte {at}"));
            }
            _ if legacy_records_after(bytes, at + 1) => {
                return Err(format!(
                    "the journal is damaged at byte {at}, with records after the damage"
                ));
            }
            _ => break, // torn tail
        }
    }
    Ok(LoadedLog {
        format: LogFormat::Unversioned,
        events,
        keep: at,
        needs_header: false,
    })
}

/// Removes every payload file (`<id>.bin`) in `payload_dir` that no
/// record names: one left by a `begin` whose record never became durable
/// (torn, or cut back). Returns the highest id among the payload files
/// left, so an id whose file could not be removed is never handed out
/// again.
fn sweep_payloads(payload_dir: &Path, named: &HashSet<u64>) -> Result<u64, JournalError> {
    let mut max = 0;
    let entries = std::fs::read_dir(payload_dir)
        .map_err(|e| JournalError::Io(format!("{}: {e}", payload_dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| JournalError::Io(e.to_string()))?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".bin"))
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        if named.contains(&id) || std::fs::remove_file(entry.path()).is_err() {
            max = max.max(id);
        }
    }
    Ok(max)
}

/// The operations the journal does on `machine.log` once it is open,
/// behind a trait so tests can make any of them fail.
trait LogIo: Send {
    fn write_at(&mut self, at: u64, buf: &[u8]) -> std::io::Result<()>;
    /// `FlushFileBuffers`: data and size durable.
    fn sync(&mut self) -> std::io::Result<()>;
    fn truncate(&mut self, len: u64) -> std::io::Result<()>;
}

impl LogIo for File {
    fn write_at(&mut self, at: u64, buf: &[u8]) -> std::io::Result<()> {
        self.seek(SeekFrom::Start(at))?;
        self.write_all(buf)
    }
    fn sync(&mut self) -> std::io::Result<()> {
        self.sync_all()
    }
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        self.set_len(len)
    }
}

/// Replaces the whole content of `log` with `bytes`, durably.
fn rewrite(log: &mut File, bytes: &[u8]) -> std::io::Result<()> {
    log.write_at(0, bytes)?;
    log.set_len(bytes.len() as u64)?;
    log.sync_all()
}

/// A complete version 1 log holding `events`.
fn v1_log(events: &[Event]) -> Result<Vec<u8>, JournalError> {
    let mut out = log_header().to_vec();
    for ev in events {
        let body = postcard::to_stdvec(ev).map_err(|e| JournalError::Io(e.to_string()))?;
        out.extend_from_slice(&v1_frame(&body));
    }
    Ok(out)
}

const CONVERT: &str = "machine.log.convert";
/// Access for a file the journal creates: read and write data, and set its
/// owner (`own`).
#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const WRITE_OWNER: u32 = 0x0008_0000;
const CONVERT_TMP: &str = "machine.log.convert.tmp";

fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>, JournalError> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(JournalError::Io(format!("{}: {e}", path.display()))),
    }
}

/// Moves `from` to `to` (which must not exist), returning only once the
/// move is on disk: `MoveFileExW` with `MOVEFILE_WRITE_THROUGH`, so a
/// crash after it cannot bring back `from` without `to`.
fn durable_move(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        use windows::core::PCWSTR;
        let wide = |p: &Path| -> Vec<u16> {
            p.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        let (f, t) = (wide(from), wide(to));
        // SAFETY: both are NUL-terminated paths that outlive the call.
        unsafe {
            MoveFileExW(
                PCWSTR(f.as_ptr()),
                PCWSTR(t.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)
    }
}

fn remove_if_present(path: &Path) -> Result<(), JournalError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(JournalError::Io(format!("{}: {e}", path.display()))),
    }
}

/// Append-only file journal: `<dir>\machine.log` plus `<dir>\payload\`.
///
/// The helper never creates or repairs `dir` (the installer does, with
/// protected DACLs); it only opens it after `verify` accepted it. The log
/// is read by the rules on [`LOG_MAGIC`]: a torn final event (a crash
/// mid-write) is cut off durably at open, before anything is appended;
/// damage before valid data, or a newer format, makes the journal
/// unavailable.
///
/// **One writer.** `machine.log` is held open for the journal's whole life
/// with read sharing only, so a second `open` of the same folder (a second
/// helper started while the first is still finishing a request) fails with
/// [`JournalError::InUse`] instead of appending beside it with its own id
/// counter. Readers that ask for read access only still can. The log
/// itself is never renamed, compacted or deleted (a conversion from the
/// old format copies over it in place, see [`LOG_MAGIC`]), so no delete
/// sharing is needed. Payload
/// files are created once (`create_new`) under ids only the writer hands
/// out (above every id in the log and every payload file), and read with
/// ordinary shared reads.
///
/// **A failed append is cut back.** When writing a frame or making it
/// durable fails (a full disk, a failing device), the file is cut back to
/// its length before that frame and made durable, so the next record never
/// lands behind part of a frame. If the cut-back fails too, the journal
/// stops: every later write is refused as unavailable until the helper
/// opens it again (which then cuts the torn tail or keeps a frame that did
/// land). An id handed to a `begin` is never handed out again in the same
/// session, whether or not its record became durable.
pub struct FileJournal {
    dir: PathBuf,
    log: Box<dyn LogIo>,
    /// Length of the log as last made durable: where the next frame goes.
    end: u64,
    /// Why the journal stopped writing, after a failed cut-back.
    broken: Option<String>,
    events: Vec<Event>,
    next_id: u64,
}

impl std::fmt::Debug for FileJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileJournal")
            .field("dir", &self.dir)
            .finish()
    }
}

impl FileJournal {
    /// Opens the journal in `dir`, which must already exist with its
    /// `payload` subdirectory. `verify` is the location integrity check
    /// (section 7.1: owner, DACL, no reparse points); the helper passes the
    /// real ACL check, tests a permissive one. Files it creates are left
    /// with the folder's default owner (tests); the helper uses
    /// [`FileJournal::open_owned`].
    pub fn open(
        dir: &Path,
        verify: impl Fn(&Path) -> Result<(), String>,
    ) -> Result<Self, JournalError> {
        Self::open_owned(dir, verify, |_| Ok(()))
    }

    /// [`FileJournal::open`], with `own` run on every file this call
    /// creates (`machine.log`, the conversion file), before anything is
    /// written to it. The helper passes one that makes Administrators the
    /// owner, so the check of an existing file at the next start never
    /// depends on the token's default owner. A failure refuses the
    /// journal.
    pub fn open_owned(
        dir: &Path,
        verify: impl Fn(&Path) -> Result<(), String>,
        own: impl Fn(&File) -> Result<(), String>,
    ) -> Result<Self, JournalError> {
        verify(dir).map_err(JournalError::Unavailable)?;
        let payload_dir = dir.join("payload");
        verify(&payload_dir).map_err(JournalError::Unavailable)?;
        let path = dir.join("machine.log");
        // Files already there are checked like the folder before anything
        // is read, opened for writing or copied over the log: a file
        // another account owns or can change is never trusted. Only "not
        // found" skips the check; any other answer runs it (and the check
        // refuses what it cannot read). A file this helper creates gets
        // `own`.
        let mut log_existed = true;
        for file in [&path, &dir.join(CONVERT), &dir.join(CONVERT_TMP)] {
            match std::fs::symlink_metadata(file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if file == &path {
                        log_existed = false;
                    }
                }
                _ => verify(file).map_err(JournalError::Unavailable)?,
            }
        }
        let mut options = OpenOptions::new();
        // Write access (not append-only), so a torn tail can be cut off.
        // A missing log is created here and only here (`create_new`), so
        // a file that appears in between is never taken for ours.
        options.read(true).write(true);
        if log_existed {
            options.create(false);
        } else {
            options.create_new(true);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ only: no second writer, no delete or rename
            // while this journal holds the file.
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            options.share_mode(FILE_SHARE_READ);
            if !log_existed {
                options.access_mode(GENERIC_READ | GENERIC_WRITE | WRITE_OWNER);
            }
        }
        let mut log = options.open(&path).map_err(|e| {
            let what = format!("{}: {e}", path.display());
            if is_sharing_violation(&e) {
                JournalError::InUse(what)
            } else {
                JournalError::Unavailable(what)
            }
        })?;
        if !log_existed && let Err(why) = own(&log) {
            // Remove the empty file this open just created (create_new),
            // so the next start creates it afresh instead of refusing a
            // file with the wrong owner. Closed first: no delete sharing.
            drop(log);
            let _ = std::fs::remove_file(&path);
            return Err(JournalError::Unavailable(format!(
                "{}: setting its owner failed: {why}",
                path.display()
            )));
        }
        let io = |e: std::io::Error| JournalError::Io(format!("{}: {e}", path.display()));

        // A conversion from the earlier format that did not finish (see
        // LOG_MAGIC).
        let mut bytes = Vec::new();
        log.seek(SeekFrom::Start(0)).map_err(io)?;
        log.read_to_end(&mut bytes).map_err(io)?;
        let touched = bytes.starts_with(&LOG_MAGIC);
        let tmp = dir.join(CONVERT_TMP);
        let convert = dir.join(CONVERT);
        let pending = match read_if_present(&convert)? {
            Some(new) => {
                remove_if_present(&tmp)?;
                Some((convert.clone(), new))
            }
            None => match read_if_present(&tmp)? {
                Some(new) if touched => Some((tmp.clone(), new)),
                _ => {
                    remove_if_present(&tmp)?;
                    None
                }
            },
        };
        if let Some((file, new)) = pending {
            match load_log(&new) {
                Ok(l) if !l.needs_header && l.keep == new.len() && l.is_v1() => {}
                _ => {
                    return Err(JournalError::Unavailable(format!(
                        "{}: an interrupted conversion left a file that does not read \
                         cleanly; nothing was changed",
                        file.display()
                    )));
                }
            }
            // Copied already (only the removal was lost): records appended
            // since stay.
            if !bytes.starts_with(&new) {
                rewrite(&mut log, &new).map_err(io)?;
            }
            remove_if_present(&file)?;
        }

        bytes.clear();
        log.seek(SeekFrom::Start(0)).map_err(io)?;
        log.read_to_end(&mut bytes).map_err(io)?;
        let mut loaded = load_log(&bytes)
            .map_err(|why| JournalError::Unavailable(format!("{}: {why}", path.display())))?;
        if !loaded.is_v1() {
            // Convert once (see LOG_MAGIC): beside it, durable, renamed,
            // copied over, durable, removed.
            let new = v1_log(&loaded.events)?;
            let tmp = dir.join(CONVERT_TMP);
            let mut tmp_options = OpenOptions::new();
            tmp_options.write(true).create_new(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                tmp_options.access_mode(GENERIC_WRITE | WRITE_OWNER);
            }
            let mut f = tmp_options.open(&tmp).map_err(io)?;
            if let Err(why) = own(&f) {
                // The same for the conversion file this open just created.
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                return Err(JournalError::Unavailable(format!(
                    "{}: setting its owner failed: {why}",
                    tmp.display()
                )));
            }
            f.write_all(&new).and_then(|()| f.sync_all()).map_err(io)?;
            drop(f);
            durable_move(&tmp, &convert).map_err(io)?;
            rewrite(&mut log, &new).map_err(io)?;
            remove_if_present(&convert)?;
            loaded.keep = new.len();
        } else if loaded.keep < bytes.len() || loaded.needs_header {
            // Cut the torn tail (or a torn header) off, durably, before
            // anything is appended.
            log.set_len(loaded.keep as u64).map_err(io)?;
            if loaded.needs_header {
                log.write_at(0, &log_header()).map_err(io)?;
                loaded.keep = LOG_HEADER_LEN;
            }
            log.sync_all().map_err(io)?;
        }
        let named: HashSet<u64> = loaded
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Begin {
                    id,
                    has_payload: true,
                    ..
                } => Some(*id),
                _ => None,
            })
            .collect();
        let next_id = loaded
            .events
            .iter()
            .map(|e| match e {
                Event::Begin { id, .. } | Event::Finish { id, .. } => *id,
            })
            .max()
            .unwrap_or(0)
            .max(sweep_payloads(&payload_dir, &named)?);
        Ok(Self {
            dir: dir.to_path_buf(),
            log: Box::new(log),
            end: loaded.keep as u64,
            broken: None,
            events: loaded.events,
            next_id,
        })
    }

    fn append(&mut self, ev: Event) -> Result<(), JournalError> {
        if let Some(why) = &self.broken {
            return Err(JournalError::Unavailable(why.clone()));
        }
        let body = postcard::to_stdvec(&ev).map_err(|e| JournalError::Io(e.to_string()))?;
        if body.len() > MAX_EVENT {
            return Err(JournalError::Io("journal event too large".into()));
        }
        let frame = v1_frame(&body);
        let written = self
            .log
            .write_at(self.end, &frame)
            .and_then(|()| self.log.sync());
        if let Err(e) = written {
            // Cut back to the last durable length, so the next frame never
            // lands behind part of this one.
            let cut = self.log.truncate(self.end).and_then(|()| self.log.sync());
            return Err(match cut {
                Ok(()) => JournalError::Io(format!("writing the journal failed: {e}")),
                Err(e2) => {
                    let why = format!(
                        "writing the journal failed ({e}) and cutting it back failed too \
                         ({e2}); it takes no more records until the helper starts again"
                    );
                    self.broken = Some(why.clone());
                    JournalError::Unavailable(why)
                }
            });
        }
        self.end += frame.len() as u64;
        self.events.push(ev);
        Ok(())
    }

    fn payload_path(&self, id: u64) -> PathBuf {
        self.dir.join("payload").join(format!("{id}.bin"))
    }
}

/// `ERROR_SHARING_VIOLATION` (32) or `ERROR_LOCK_VIOLATION` (33): another
/// handle's sharing mode excludes this open.
fn is_sharing_violation(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 33))
}

impl MachineJournal for FileJournal {
    fn available(&self) -> Result<(), JournalError> {
        match &self.broken {
            Some(why) => Err(JournalError::Unavailable(why.clone())),
            None => Ok(()),
        }
    }

    fn begin(&mut self, entry: NewRecord, payload: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.available()?;
        // Taken before anything is written: an id whose record may or may
        // not have landed is never handed out again.
        let id = self.next_id + 1;
        self.next_id = id;
        let has_payload = payload.is_some();
        let path = self.payload_path(id);
        if let Some(p) = payload {
            // The payload is durable before the record that names it.
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| JournalError::Io(format!("{}: {e}", path.display())))?;
            if let Err(e) = f.write_all(&p).and_then(|()| f.sync_data()) {
                drop(f);
                let _ = std::fs::remove_file(&path);
                return Err(JournalError::Io(e.to_string()));
            }
        }
        match self.append(Event::Begin {
            id,
            entry,
            has_payload,
        }) {
            Ok(()) => Ok(id),
            Err(e) => {
                // Cut back: no record names the payload. Stopped: the
                // record may have landed, so its payload stays.
                if has_payload && matches!(e, JournalError::Io(_)) {
                    let _ = std::fs::remove_file(&path);
                }
                Err(e)
            }
        }
    }

    fn finish(&mut self, id: u64, state: RecordState) -> Result<(), JournalError> {
        self.append(Event::Finish { id, state })
    }

    fn get(&self, id: u64) -> Result<Option<Record>, JournalError> {
        Ok(replay(&self.events).into_iter().find(|r| r.id == id))
    }

    fn payload(&self, id: u64) -> Result<Option<Vec<u8>>, JournalError> {
        match std::fs::read(self.payload_path(id)) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(JournalError::Io(e.to_string())),
        }
    }

    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        Ok(replay(&self.events)
            .into_iter()
            .filter(|r| r.state == RecordState::Pending)
            .collect())
    }

    fn undone_by(&self, id: u64) -> Result<Option<u64>, JournalError> {
        Ok(undone_by_in(&replay(&self.events), id))
    }

    fn unconfirmed_undo(&self, id: u64) -> Result<Option<u64>, JournalError> {
        Ok(unconfirmed_undo_in(&replay(&self.events), id))
    }
}

/// The journal the shipping helper uses when its location fails
/// verification: every machine change is refused with
/// `JournalUnavailable` (7.1). The helper never repairs the location.
#[derive(Debug, Clone)]
pub struct UnavailableJournal(pub String);

/// The journal the helper serves with, from the result of opening the
/// machine journal. `None` when another helper still holds it: the helper
/// must then exit with `server::Exit::JournalInUse` before it creates its
/// pipe (one writer). Any other failure serves with an
/// [`UnavailableJournal`], which refuses every machine change.
pub fn serving_journal(
    opened: Result<FileJournal, JournalError>,
) -> Option<Box<dyn MachineJournal>> {
    match opened {
        Ok(j) => Some(Box::new(j)),
        Err(JournalError::InUse(_)) => None,
        Err(e) => Some(Box::new(UnavailableJournal(format!("{e:?}")))),
    }
}

impl MachineJournal for UnavailableJournal {
    fn available(&self) -> Result<(), JournalError> {
        Err(JournalError::Unavailable(self.0.clone()))
    }
    fn begin(&mut self, _: NewRecord, _: Option<Vec<u8>>) -> Result<u64, JournalError> {
        self.available().map(|()| 0)
    }
    fn finish(&mut self, _: u64, _: RecordState) -> Result<(), JournalError> {
        self.available()
    }
    fn get(&self, _: u64) -> Result<Option<Record>, JournalError> {
        self.available().map(|()| None)
    }
    fn payload(&self, _: u64) -> Result<Option<Vec<u8>>, JournalError> {
        self.available().map(|()| None)
    }
    fn pending(&self) -> Result<Vec<Record>, JournalError> {
        Ok(Vec::new())
    }
    fn undone_by(&self, _: u64) -> Result<Option<u64>, JournalError> {
        self.available().map(|()| None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(n: u32) -> NewRecord {
        NewRecord {
            time_unix_ms: 1,
            acting_for: "S-1-5-21-1-2-3-1001".into(),
            logon_luid: 7,
            ui_pid: n,
            change: Change::Hibernation { to: false },
            before: Snapshot::Enabled(true),
            after: Snapshot::Enabled(false),
            undoes: None,
        }
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "oxidepanel-helper-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(d.join("payload")).unwrap();
        d
    }

    #[test]
    fn mem_journal_lifecycle_and_truncation() {
        let mut j = MemJournal::default();
        let a = j.begin(rec(1), Some(vec![1, 2])).unwrap();
        j.finish(a, RecordState::Committed).unwrap();
        let b = j.begin(rec(2), None).unwrap();
        assert_eq!((a, b), (1, 2));
        assert_eq!(j.pending().unwrap().len(), 1);
        assert_eq!(j.payload(a).unwrap(), Some(vec![1, 2]));
        let t = j.truncated(1);
        assert_eq!(t.pending().unwrap()[0].id, 1);
        assert_eq!(t.get(2).unwrap(), None);
    }

    /// An unknown record settled later (by undo) keeps its payload, and the
    /// later state wins after a reopen.
    #[test]
    fn file_journal_resettles_unknown_and_keeps_its_payload() {
        let dir = scratch_dir("resettle");
        let ok = |_: &Path| Ok(());
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            let a = j.begin(rec(1), Some(b"saved".to_vec())).unwrap();
            j.finish(a, RecordState::Reconciled(Reconciled::Unknown))
                .unwrap();
            j.finish(a, RecordState::Reconciled(Reconciled::Committed))
                .unwrap();
        }
        let j = FileJournal::open(&dir, ok).unwrap();
        assert_eq!(
            j.get(1).unwrap().unwrap().state,
            RecordState::Reconciled(Reconciled::Committed)
        );
        assert_eq!(j.payload(1).unwrap(), Some(b"saved".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_journal_survives_reopen_and_torn_tail() {
        let dir = scratch_dir("file");
        let ok = |_: &Path| Ok(());
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            let a = j.begin(rec(1), Some(b"old".to_vec())).unwrap();
            j.finish(a, RecordState::Committed).unwrap();
            let mut undo = rec(2);
            undo.undoes = Some(a);
            let b = j.begin(undo, None).unwrap();
            j.finish(b, RecordState::Committed).unwrap();
            j.begin(rec(3), None).unwrap();
        }
        // A torn final event: half a length prefix.
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join("machine.log"))
            .unwrap();
        f.write_all(&[9, 0]).unwrap();
        drop(f);

        let j = FileJournal::open(&dir, ok).unwrap();
        assert_eq!(j.get(1).unwrap().unwrap().state, RecordState::Committed);
        assert_eq!(j.payload(1).unwrap(), Some(b"old".to_vec()));
        assert_eq!(j.payload(2).unwrap(), None);
        assert_eq!(j.undone_by(1).unwrap(), Some(2));
        let pending = j.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `machine.log` (or a conversion file) that fails the folder check
    /// makes the journal unavailable before anything is read, written or
    /// cut; one the helper is about to create is not asked about.
    #[test]
    fn a_journal_file_that_fails_the_check_is_not_touched() {
        let dir = scratch_dir("untrusted-log");
        let fresh = |_: &Path| Ok(());
        let refuse_files = |p: &Path| {
            if p.is_dir() {
                Ok(())
            } else {
                Err(format!(
                    "{} refused",
                    p.file_name().unwrap().to_string_lossy()
                ))
            }
        };
        // Nothing there yet: created without asking about the file.
        drop(FileJournal::open(&dir, refuse_files).unwrap());
        {
            let mut j = FileJournal::open(&dir, fresh).unwrap();
            let id = j.begin(rec(1), None).unwrap();
            j.finish(id, RecordState::Committed).unwrap();
        }
        append_raw(&dir, &[9, 0]); // a torn tail the open would cut
        let before = std::fs::read(dir.join("machine.log")).unwrap();
        let why = match FileJournal::open(&dir, refuse_files) {
            Err(JournalError::Unavailable(why)) => why,
            other => panic!("expected Unavailable, got {other:?}"),
        };
        assert_eq!(why, "machine.log refused");
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), before);
        // A conversion file is checked too, and left where it is.
        std::fs::write(dir.join(CONVERT), b"planted").unwrap();
        let only_log = |p: &Path| {
            if p.ends_with(CONVERT) {
                Err("convert refused".to_string())
            } else {
                Ok(())
            }
        };
        assert!(matches!(
            FileJournal::open(&dir, only_log),
            Err(JournalError::Unavailable(w)) if w == "convert refused"
        ));
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), before);
        assert_eq!(std::fs::read(dir.join(CONVERT)).unwrap(), b"planted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The owner hook runs once, on a log this open created, before
    /// anything is written to it; never on one that was already there. A
    /// failing hook refuses the journal.
    #[test]
    fn the_owner_is_set_only_on_a_file_the_journal_creates() {
        use std::cell::RefCell;
        let dir = scratch_dir("owner");
        let ok = |_: &Path| Ok(());
        let seen = RefCell::new(Vec::new());
        let own = |f: &File| {
            seen.borrow_mut().push(f.metadata().unwrap().len());
            Ok(())
        };
        {
            let mut j = FileJournal::open_owned(&dir, ok, own).unwrap();
            let id = j.begin(rec(1), None).unwrap();
            j.finish(id, RecordState::Committed).unwrap();
        }
        assert_eq!(*seen.borrow(), [0], "once, on the empty new file");
        drop(FileJournal::open_owned(&dir, ok, own).unwrap());
        assert_eq!(seen.borrow().len(), 1, "never on an existing log");
        let _ = std::fs::remove_dir_all(&dir);

        let dir = scratch_dir("owner-fails");
        let refused = FileJournal::open_owned(&dir, ok, |_| Err("error 1307".into()));
        match refused {
            Err(JournalError::Unavailable(why)) => {
                assert!(
                    why.ends_with("setting its owner failed: error 1307"),
                    "{why}"
                )
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
        assert!(
            !dir.join("machine.log").exists(),
            "the file it created is removed"
        );
        // The next start, with a working setter, creates it afresh.
        let mut j = FileJournal::open_owned(&dir, ok, own).unwrap();
        assert_eq!(j.begin(rec(1), None).unwrap(), 1);
        drop(j);
        assert_eq!(seen.borrow().len(), 2);
        // An existing log is never removed: the hook is not even asked.
        drop(FileJournal::open_owned(&dir, ok, |_| Err("unused".into())).unwrap());
        assert!(log_len(&dir) > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn append_raw(dir: &Path, bytes: &[u8]) {
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join("machine.log"))
            .unwrap();
        f.write_all(bytes).unwrap();
    }

    /// The review's defect: a crash in the middle of an append leaves a
    /// torn tail; the next helper appends; the one after must still see
    /// every record written after the crash, and hand out a fresh id.
    #[test]
    fn records_appended_after_a_torn_tail_stay_visible_and_ids_unique() {
        let dir = scratch_dir("torn-append");
        let ok = |_: &Path| Ok(());
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            let a = j.begin(rec(1), None).unwrap();
            j.finish(a, RecordState::Committed).unwrap();
            j.begin(rec(2), None).unwrap();
        }
        append_raw(&dir, &[9, 0]); // half a length prefix
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            let c = j.begin(rec(3), None).unwrap();
            assert_eq!(c, 3);
            j.finish(c, RecordState::Committed).unwrap();
        }
        let mut j = FileJournal::open(&dir, ok).unwrap();
        for id in 1..=3 {
            assert!(j.get(id).unwrap().is_some(), "record {id} hidden");
        }
        assert_eq!(j.get(3).unwrap().unwrap().state, RecordState::Committed);
        assert_eq!(
            j.begin(rec(4), None).unwrap(),
            4,
            "an id was handed out twice"
        );
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn log_len(dir: &Path) -> u64 {
        std::fs::metadata(dir.join("machine.log")).unwrap().len()
    }

    fn unavailable(dir: &Path) -> String {
        match FileJournal::open(dir, |_: &Path| Ok(())) {
            Err(JournalError::Unavailable(why)) => why,
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    /// Two committed records, then `tail`; the next open must cut exactly
    /// `tail` off, keep both records, and append after them.
    fn tail_is_cut_off(tag: &str, tail: &[u8]) {
        let dir = scratch_dir(tag);
        let ok = |_: &Path| Ok(());
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            for n in 1..=2 {
                let id = j.begin(rec(n), None).unwrap();
                j.finish(id, RecordState::Committed).unwrap();
            }
        }
        let good = log_len(&dir);
        append_raw(&dir, tail);
        {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            assert_eq!(log_len(&dir), good, "{tag}: torn tail not cut off");
            let id = j.begin(rec(3), None).unwrap();
            assert_eq!(id, 3);
        }
        let j = FileJournal::open(&dir, ok).unwrap();
        assert_eq!(j.pending().unwrap()[0].id, 3, "{tag}");
        assert!(j.get(1).unwrap().is_some() && j.get(2).unwrap().is_some());
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_kind_of_torn_tail_is_cut_off_before_appending() {
        let frame = v1_frame(&[1; 12]);
        // Part of a frame header.
        tail_is_cut_off("torn-hdr", &frame[..7]);
        // A frame with fewer body bytes than its length says.
        tail_is_cut_off("torn-body", &frame[..frame.len() - 3]);
        // Zeros only (the file grew before its data was durable).
        tail_is_cut_off("torn-zeros", &[0; 40]);
        // A whole frame header over a zero-filled body.
        let mut zero_body = frame[..FRAME_HEADER_LEN].to_vec();
        zero_body.extend_from_slice(&[0; 12]);
        tail_is_cut_off("torn-zero-body", &zero_body);
        // The old defect's bytes: half a length prefix.
        tail_is_cut_off("torn-old", &[9, 0]);
    }

    /// Damage at byte `at` of a journal holding three records (XOR
    /// `mask`): unavailable, and the file is left exactly as it was.
    fn damage_is_refused(tag: &str, at: usize, mask: u8) {
        let dir = scratch_dir(tag);
        {
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            for n in 1..=3 {
                let id = j.begin(rec(n), None).unwrap();
                j.finish(id, RecordState::Committed).unwrap();
            }
        }
        let path = dir.join("machine.log");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[at] ^= mask;
        std::fs::write(&path, &bytes).unwrap();
        let why = unavailable(&dir);
        assert!(why.contains("damaged"), "{tag}: {why}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "{tag}: a damaged journal was changed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damage_before_valid_data_is_unavailable_and_nothing_is_cut() {
        let first = LOG_HEADER_LEN;
        // A body byte of the first frame.
        damage_is_refused("dmg-body", first + FRAME_HEADER_LEN + 2, 0xFF);
        // Its length raised to run past the end of the file (still under
        // the size limit): must not pass for a torn tail.
        damage_is_refused("dmg-len", first + 5, 0x80);
        // Its length lowered.
        damage_is_refused("dmg-len-low", first + 4, 0x01);
        // Its frame magic.
        damage_is_refused("dmg-magic", first, 0x01);
        // The file's magic: not mistaken for an empty unversioned file.
        damage_is_refused("dmg-file-magic", 0, 0x01);
    }

    #[test]
    fn a_newer_format_or_record_is_refused_never_cut() {
        // A header that needs a newer reader.
        let dir = scratch_dir("newer-header");
        let mut h = log_header();
        h[10..12].copy_from_slice(&(LOG_FORMAT_VERSION + 1).to_le_bytes());
        let c = crc32(&h[..12]);
        h[12..16].copy_from_slice(&c.to_le_bytes());
        std::fs::write(dir.join("machine.log"), h).unwrap();
        let why = unavailable(&dir);
        assert!(why.contains("newer OxidePanel"), "{why}");
        let _ = std::fs::remove_dir_all(&dir);

        // A frame whose checksum holds but which this build cannot decode
        // (a record kind from a newer build), even as the last frame.
        let dir = scratch_dir("newer-record");
        {
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            j.begin(rec(1), None).unwrap();
        }
        append_raw(&dir, &v1_frame(&[0xFFu8; 6]));
        let before = std::fs::read(dir.join("machine.log")).unwrap();
        let why = unavailable(&dir);
        assert!(why.contains("newer OxidePanel"), "{why}");
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);

        // A header whose checksum fails, with a record after it, is damage.
        let dir = scratch_dir("bad-header");
        let mut bytes = log_header().to_vec();
        bytes[9] ^= 1;
        bytes.extend_from_slice(&v1_frame(
            &postcard::to_stdvec(&Event::Finish {
                id: 1,
                state: RecordState::Committed,
            })
            .unwrap(),
        ));
        std::fs::write(dir.join("machine.log"), &bytes).unwrap();
        assert!(unavailable(&dir).contains("header is damaged"));
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A crash while the file was being created leaves part of the header
    /// (or zeros): that is a new, empty journal.
    #[test]
    fn a_torn_header_is_a_new_journal() {
        for (tag, bytes) in [
            ("hdr-part", log_header()[..5].to_vec()),
            ("hdr-zeros", vec![0u8; 9]),
            ("hdr-empty", Vec::new()),
            ("hdr-bad-crc", {
                let mut h = log_header().to_vec();
                h[14] ^= 1; // the checksum itself torn; nothing after it
                h
            }),
        ] {
            let dir = scratch_dir(tag);
            std::fs::write(dir.join("machine.log"), &bytes).unwrap();
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            assert_eq!(j.begin(rec(1), None).unwrap(), 1);
            drop(j);
            let log = std::fs::read(dir.join("machine.log")).unwrap();
            assert_eq!(log[..LOG_HEADER_LEN], log_header(), "{tag}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn old_events() -> Vec<Event> {
        vec![
            Event::Begin {
                id: 1,
                entry: rec(1),
                has_payload: false,
            },
            Event::Finish {
                id: 1,
                state: RecordState::Committed,
            },
        ]
    }

    /// A log in the format before version 1 that reads cleanly is
    /// converted to version 1 once, and keeps its records.
    #[test]
    fn a_clean_unversioned_log_is_converted_once() {
        let dir = scratch_dir("convert");
        std::fs::write(dir.join("machine.log"), legacy_bytes(&old_events())).unwrap();
        {
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            assert_eq!(j.get(1).unwrap().unwrap().state, RecordState::Committed);
            let id = j.begin(rec(2), None).unwrap();
            assert_eq!(id, 2);
            j.finish(id, RecordState::Committed).unwrap();
        }
        let bytes = std::fs::read(dir.join("machine.log")).unwrap();
        assert_eq!(bytes[..LOG_HEADER_LEN], log_header());
        let loaded = load_log(&bytes).unwrap();
        assert!(loaded.is_v1() && loaded.keep == bytes.len());
        assert_eq!(loaded.events.len(), 4);
        assert!(!dir.join(CONVERT).exists() && !dir.join(CONVERT_TMP).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One that does not read cleanly to its end is refused, never cut.
    #[test]
    fn an_unversioned_log_with_a_torn_end_is_refused_not_cut() {
        let dir = scratch_dir("unversioned-torn");
        let mut old = legacy_bytes(&old_events());
        old.extend_from_slice(&[7, 0]);
        std::fs::write(dir.join("machine.log"), &old).unwrap();
        let why = unavailable(&dir);
        assert!(why.contains("not converted"), "{why}");
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), old);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A conversion interrupted before the rename left only `.convert.tmp`:
    /// it is removed, and the untouched old log is converted again.
    /// Interrupted after the rename: `.convert` is the converted log and is
    /// copied over whatever `machine.log` then holds.
    #[test]
    fn an_interrupted_conversion_is_finished_or_redone() {
        let dir = scratch_dir("convert-tmp");
        std::fs::write(dir.join("machine.log"), legacy_bytes(&old_events())).unwrap();
        std::fs::write(dir.join(CONVERT_TMP), b"half a file").unwrap();
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(1).unwrap().unwrap().state, RecordState::Committed);
        drop(j);
        assert!(!dir.join(CONVERT_TMP).exists());
        let _ = std::fs::remove_dir_all(&dir);

        let dir = scratch_dir("convert-done");
        let converted = v1_log(&old_events()).unwrap();
        std::fs::write(dir.join(CONVERT), &converted).unwrap();
        std::fs::write(dir.join("machine.log"), &converted[..20]).unwrap(); // torn copy
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(1).unwrap().unwrap().state, RecordState::Committed);
        drop(j);
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), converted);
        assert!(!dir.join(CONVERT).exists());
        let _ = std::fs::remove_dir_all(&dir);

        // The copy finished and records were appended; only the removal of
        // `.convert` was lost: the appended records stay.
        let dir = scratch_dir("convert-appended");
        std::fs::write(dir.join("machine.log"), &converted).unwrap();
        let id = {
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            j.begin(rec(2), None).unwrap()
        };
        let appended = std::fs::read(dir.join("machine.log")).unwrap();
        assert!(appended.len() > converted.len());
        std::fs::write(dir.join(CONVERT), &converted).unwrap();
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert!(j.get(id).unwrap().is_some(), "the appended record is kept");
        drop(j);
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), appended);
        assert!(!dir.join(CONVERT).exists());
        let _ = std::fs::remove_dir_all(&dir);

        // The move to `.convert` was lost after the copy began (the
        // write-through move should rule it out): `.convert.tmp` is complete
        // and the log is touched, so the copy is finished from it, not cut.
        let dir = scratch_dir("convert-lost-move");
        std::fs::write(dir.join(CONVERT_TMP), &converted).unwrap();
        std::fs::write(dir.join("machine.log"), &converted[..20]).unwrap(); // torn copy
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(1).unwrap().unwrap().state, RecordState::Committed);
        drop(j);
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), converted);
        assert!(!dir.join(CONVERT_TMP).exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Same, with records appended after the copy: they stay.
        let dir = scratch_dir("convert-lost-move-appended");
        std::fs::write(dir.join(CONVERT_TMP), &converted).unwrap();
        std::fs::write(dir.join("machine.log"), &appended).unwrap();
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert!(j.get(id).unwrap().is_some());
        drop(j);
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), appended);
        assert!(!dir.join(CONVERT_TMP).exists());
        let _ = std::fs::remove_dir_all(&dir);

        // A touched log beside a `.convert.tmp` that does not read cleanly:
        // refused, nothing changed.
        let dir = scratch_dir("convert-lost-move-bad");
        std::fs::write(dir.join(CONVERT_TMP), &converted[..converted.len() - 2]).unwrap();
        std::fs::write(dir.join("machine.log"), &converted[..20]).unwrap();
        assert!(unavailable(&dir).contains("interrupted conversion"));
        assert_eq!(
            std::fs::read(dir.join("machine.log")).unwrap(),
            &converted[..20]
        );
        assert!(dir.join(CONVERT_TMP).exists());
        let _ = std::fs::remove_dir_all(&dir);

        // A `.convert` that does not read cleanly: refused, nothing changed.
        let dir = scratch_dir("convert-bad");
        std::fs::write(dir.join(CONVERT), &converted[..converted.len() - 2]).unwrap();
        let old = legacy_bytes(&old_events());
        std::fs::write(dir.join("machine.log"), &old).unwrap();
        assert!(unavailable(&dir).contains("interrupted conversion"));
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), old);
        assert!(dir.join(CONVERT).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The write-through move moves, and never replaces an existing file.
    #[test]
    fn the_durable_move_moves_and_never_replaces() {
        let dir = scratch_dir("durable-move");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, b"one").unwrap();
        durable_move(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"one");
        std::fs::write(&a, b"two").unwrap();
        assert!(durable_move(&a, &b).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A payload left by a `begin` whose record never became durable is
    /// removed at open; one a record names is kept.
    #[test]
    fn a_payload_no_record_names_is_removed_at_open() {
        let dir = scratch_dir("orphan");
        {
            let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
            j.begin(rec(1), Some(b"kept".to_vec())).unwrap();
        }
        std::fs::write(dir.join("payload").join("2.bin"), b"orphan").unwrap();
        let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert!(!dir.join("payload").join("2.bin").exists());
        assert_eq!(j.payload(1).unwrap(), Some(b"kept".to_vec()));
        let id = j.begin(rec(2), Some(b"new".to_vec())).unwrap();
        assert_eq!(id, 2);
        assert_eq!(j.payload(2).unwrap(), Some(b"new".to_vec()));
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Faults for the open log: the next write lands only `partial` bytes
    /// then fails; the next `failing_syncs` syncs fail; truncation fails.
    #[derive(Default)]
    struct Faults {
        partial: Option<usize>,
        failing_syncs: u32,
        failing_truncate: bool,
    }

    struct Faulty {
        inner: Box<dyn LogIo>,
        f: std::sync::Arc<std::sync::Mutex<Faults>>,
    }

    impl LogIo for Faulty {
        fn write_at(&mut self, at: u64, buf: &[u8]) -> std::io::Result<()> {
            let partial = self.f.lock().unwrap().partial.take();
            match partial {
                Some(n) => {
                    self.inner.write_at(at, &buf[..n.min(buf.len())])?;
                    Err(std::io::Error::other("disk full (test)"))
                }
                None => self.inner.write_at(at, buf),
            }
        }
        fn sync(&mut self) -> std::io::Result<()> {
            let mut f = self.f.lock().unwrap();
            if f.failing_syncs > 0 {
                f.failing_syncs -= 1;
                drop(f);
                return Err(std::io::Error::other("device failed (test)"));
            }
            drop(f);
            self.inner.sync()
        }
        fn truncate(&mut self, len: u64) -> std::io::Result<()> {
            if self.f.lock().unwrap().failing_truncate {
                return Err(std::io::Error::other("cannot cut (test)"));
            }
            self.inner.truncate(len)
        }
    }

    struct NoIo;
    impl LogIo for NoIo {
        fn write_at(&mut self, _: u64, _: &[u8]) -> std::io::Result<()> {
            unreachable!()
        }
        fn sync(&mut self) -> std::io::Result<()> {
            unreachable!()
        }
        fn truncate(&mut self, _: u64) -> std::io::Result<()> {
            unreachable!()
        }
    }

    /// A journal holding committed record 1, with fault injection.
    fn faulty_journal(
        tag: &str,
    ) -> (
        PathBuf,
        FileJournal,
        std::sync::Arc<std::sync::Mutex<Faults>>,
    ) {
        let dir = scratch_dir(tag);
        let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        let a = j.begin(rec(1), None).unwrap();
        j.finish(a, RecordState::Committed).unwrap();
        let f = std::sync::Arc::new(std::sync::Mutex::new(Faults::default()));
        let inner = std::mem::replace(&mut j.log, Box::new(NoIo));
        j.log = Box::new(Faulty {
            inner,
            f: f.clone(),
        });
        (dir, j, f)
    }

    /// A write that fails part-way (a full disk) is cut back: the file is
    /// as before, the journal keeps working, the id is not handed out
    /// again, and its payload is removed.
    #[test]
    fn a_failed_write_is_cut_back_and_its_id_never_reused() {
        let (dir, mut j, f) = faulty_journal("fault-write");
        let before = log_len(&dir);
        f.lock().unwrap().partial = Some(7);
        match j.begin(rec(2), Some(b"p".to_vec())) {
            Err(JournalError::Io(_)) => {}
            other => panic!("expected Io, got {other:?}"),
        }
        assert_eq!(log_len(&dir), before, "part of a frame was left behind");
        assert!(!dir.join("payload").join("2.bin").exists());
        assert!(j.available().is_ok());
        let c = j.begin(rec(3), None).unwrap();
        assert_eq!(c, 3, "the failed record's id was handed out again");
        j.finish(c, RecordState::Committed).unwrap();
        drop(j);
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(2).unwrap(), None);
        assert_eq!(j.get(3).unwrap().unwrap().state, RecordState::Committed);
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bytes landed but making them durable failed: cut back too, so
    /// a record `begin` reported as failed never stays in the log.
    #[test]
    fn a_failed_sync_is_cut_back_and_its_id_never_reused() {
        let (dir, mut j, f) = faulty_journal("fault-sync");
        let before = log_len(&dir);
        f.lock().unwrap().failing_syncs = 1;
        assert!(matches!(j.begin(rec(2), None), Err(JournalError::Io(_))));
        assert_eq!(log_len(&dir), before);
        assert_eq!(j.begin(rec(3), None).unwrap(), 3);
        // A failed `finish` is cut back the same way; the record stays
        // pending (reconciled at the next start).
        f.lock().unwrap().failing_syncs = 1;
        let mid = log_len(&dir);
        assert!(matches!(
            j.finish(3, RecordState::Committed),
            Err(JournalError::Io(_))
        ));
        assert_eq!(log_len(&dir), mid);
        assert_eq!(j.get(3).unwrap().unwrap().state, RecordState::Pending);
        drop(j);
        let j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(2).unwrap(), None);
        assert_eq!(j.pending().unwrap()[0].id, 3);
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the cut-back fails too, the journal stops: every later write is
    /// refused as unavailable until it is opened again. The open after
    /// that keeps a frame that landed whole (its record is pending, its id
    /// counted) and cuts a torn one.
    #[test]
    fn a_failed_cut_back_stops_the_journal_until_reopened() {
        // The whole frame landed, then sync and cut-back failed.
        let (dir, mut j, f) = faulty_journal("fault-cut-landed");
        {
            let mut g = f.lock().unwrap();
            g.failing_syncs = 1;
            g.failing_truncate = true;
        }
        match j.begin(rec(2), Some(b"p".to_vec())) {
            Err(JournalError::Unavailable(why)) => {
                assert!(why.contains("cutting it back"), "{why}")
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
        assert!(matches!(j.available(), Err(JournalError::Unavailable(_))));
        assert!(matches!(
            j.begin(rec(3), None),
            Err(JournalError::Unavailable(_))
        ));
        assert!(matches!(
            j.finish(1, RecordState::Committed),
            Err(JournalError::Unavailable(_))
        ));
        drop(j);
        let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(j.get(2).unwrap().unwrap().state, RecordState::Pending);
        assert_eq!(j.payload(2).unwrap(), Some(b"p".to_vec()));
        assert_eq!(j.begin(rec(3), None).unwrap(), 3);
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);

        // Part of the frame landed, and the cut-back failed.
        let (dir, mut j, f) = faulty_journal("fault-cut-torn");
        let before = log_len(&dir);
        {
            let mut g = f.lock().unwrap();
            g.partial = Some(9);
            g.failing_truncate = true;
        }
        assert!(matches!(
            j.begin(rec(2), None),
            Err(JournalError::Unavailable(_))
        ));
        drop(j);
        let mut j = FileJournal::open(&dir, |_: &Path| Ok(())).unwrap();
        assert_eq!(log_len(&dir), before, "the torn frame was not cut at open");
        assert_eq!(j.get(2).unwrap(), None);
        assert!(j.begin(rec(3), None).is_ok());
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn legacy_bytes(events: &[Event]) -> Vec<u8> {
        let mut out = Vec::new();
        for ev in events {
            let body = postcard::to_stdvec(ev).unwrap();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        out
    }

    /// An unversioned log that the old defect already hit (a tear, then
    /// a record appended behind it) is unavailable, and nothing is cut.
    #[test]
    fn an_unversioned_log_hit_by_the_old_defect_is_refused_not_cut() {
        let dir = scratch_dir("old-defect");
        let begin = |id: u64| Event::Begin {
            id,
            entry: rec(id as u32),
            has_payload: false,
        };
        let mut old = legacy_bytes(&[begin(1)]);
        old.extend_from_slice(&[9, 0]);
        old.extend_from_slice(&legacy_bytes(&[begin(2)]));
        std::fs::write(dir.join("machine.log"), &old).unwrap();
        let why = unavailable(&dir);
        assert!(why.contains("damaged"), "{why}");
        assert_eq!(std::fs::read(dir.join("machine.log")).unwrap(), old);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crc32_is_the_ieee_checksum() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    /// One writer: a second open of the same folder is refused while the
    /// first is alive, the first keeps working, and the folder opens again
    /// once the first is dropped.
    #[cfg(windows)]
    #[test]
    fn a_second_journal_on_the_same_folder_is_refused_while_the_first_lives() {
        let dir = scratch_dir("one-writer");
        let ok = |_: &Path| Ok(());
        let mut first = FileJournal::open(&dir, ok).unwrap();
        let a = first.begin(rec(1), Some(b"one".to_vec())).unwrap();

        match FileJournal::open(&dir, ok) {
            Err(JournalError::InUse(why)) => assert!(why.contains("machine.log"), "{why}"),
            other => panic!("expected InUse, got {other:?}"),
        }

        // The refused attempt read and wrote nothing: the first journal
        // goes on as before.
        first.finish(a, RecordState::Committed).unwrap();
        let b = first.begin(rec(2), None).unwrap();
        first.finish(b, RecordState::Committed).unwrap();
        assert_eq!((a, b), (1, 2));
        assert_eq!(first.payload(a).unwrap(), Some(b"one".to_vec()));

        // A reader that asks for read access only is not a second writer.
        let bytes = std::fs::read(dir.join("machine.log")).unwrap();
        assert_eq!(load_log(&bytes).unwrap().events.len(), 4);

        drop(first);
        let again = FileJournal::open(&dir, ok).unwrap();
        assert_eq!(again.get(2).unwrap().unwrap().state, RecordState::Committed);
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Record ids keep counting across close and reopen, also when the
    /// last record is still pending, so no id is ever handed out twice.
    #[test]
    fn record_ids_stay_unique_across_close_and_reopen() {
        let dir = scratch_dir("ids");
        let ok = |_: &Path| Ok(());
        let mut seen = Vec::new();
        for round in 0..3u32 {
            let mut j = FileJournal::open(&dir, ok).unwrap();
            let a = j.begin(rec(round), None).unwrap();
            j.finish(a, RecordState::Committed).unwrap();
            // Left pending: a crash before its terminal state.
            let b = j.begin(rec(round), Some(vec![round as u8])).unwrap();
            seen.extend([a, b]);
        }
        let mut unique = seen.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), seen.len(), "{seen:?}");
        assert_eq!(seen, vec![1, 2, 3, 4, 5, 6]);
        let j = FileJournal::open(&dir, ok).unwrap();
        assert_eq!(j.pending().unwrap().len(), 3);
        assert_eq!(j.payload(6).unwrap(), Some(vec![2]));
        drop(j);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_journal_refuses_unverified_location() {
        let dir = scratch_dir("refuse");
        let r = FileJournal::open(&dir, |_| Err("owned by a user".into()));
        assert!(matches!(r, Err(JournalError::Unavailable(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A held journal means "do not serve"; any other open failure serves
    /// with a journal that refuses every change.
    #[cfg(windows)]
    #[test]
    fn a_held_journal_stops_the_helper_and_other_failures_serve_refusing() {
        let dir = scratch_dir("serving");
        let ok = |_: &Path| Ok(());
        let first = FileJournal::open(&dir, ok).unwrap();
        assert!(serving_journal(FileJournal::open(&dir, ok)).is_none());
        drop(first);
        let mut j = serving_journal(FileJournal::open(&dir, ok)).expect("free again");
        assert!(j.available().is_ok());
        let id = j.begin(rec(1), None).unwrap();
        j.finish(id, RecordState::Committed).unwrap();
        drop(j);

        let refused = FileJournal::open(&dir, |_| Err("owned by a user".into()));
        let mut j = serving_journal(refused).expect("serves, refusing");
        assert!(j.available().is_err());
        assert!(j.begin(rec(2), None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_journal_refuses_everything() {
        let mut j = UnavailableJournal("missing".into());
        assert!(j.available().is_err());
        assert!(j.begin(rec(1), None).is_err());
    }
}
