//! Reads the helper's `machine.log` (readable by Users) for one thing only:
//! whether the latest Control Panel redirect change was left `Pending` or
//! `Unknown` (protocol 6 B.4 Get, B.10 test 10). Read only, never written,
//! never repaired.
//!
//! **Local shim.** op-app does not depend on op-helper (only its tests do),
//! so this decodes just the prefix of each record that it needs: the frame
//! format of `op_helper::journal` (format version 1) and the postcard
//! layout of `Event`, `NewRecord` up to its `change` tag, and
//! `RecordState`. A test writes a real journal with op-helper's
//! `FileJournal` and reads it back here, so a change to either layout
//! fails that test. Anything it cannot read is "cannot tell", never
//! "interrupted" and never "clean".

use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

/// `op_helper::journal::LOG_MAGIC`.
const LOG_MAGIC: [u8; 8] = *b"OXPHJRN\n";
/// `op_helper::journal::LOG_FORMAT_VERSION`: the newest this reads.
const LOG_FORMAT_VERSION: u16 = 1;
/// `op_helper::journal::FRAME_MAGIC`.
const FRAME_MAGIC: u32 = 0x4A48_5046;
const HEADER_LEN: usize = 16;
const FRAME_HEAD: usize = 16;
/// Largest event body the helper writes (`MAX_EVENT`).
const MAX_EVENT: usize = 64 * 1024;
/// Largest log read: a longer file is "cannot tell". Read a frame at a
/// time, so at most one frame ([`MAX_EVENT`]) is held in memory.
pub const MAX_LOG: u64 = 64 * 1024 * 1024;

/// `Event::Begin` and `Event::Finish`.
const EVENT_BEGIN: u32 = 0;
const EVENT_FINISH: u32 = 1;
/// `Change::ControlPanelRedirect`'s variant index.
pub const CHANGE_REDIRECT: u32 = 17;
/// `RecordState` variants and `Reconciled::Unknown`.
const STATE_PENDING: u32 = 0;
const STATE_ABORTED: u32 = 2;
const STATE_RECONCILED: u32 = 3;
const RECONCILED_UNKNOWN: u32 = 2;

/// Where the helper keeps `machine.log`, and what it says.
pub trait MachineLog: Send + Sync {
    /// What the log says about the latest redirect change. **Blocking**
    /// (disk): off the UI thread.
    fn interrupted(&self) -> Interrupted;
}

/// `%ProgramData%\OxidePanel\journal\machine.log`, the folder from the
/// known-folder API as the helper finds it, never from the environment.
/// Remembers its last answer while the file's length and modified time
/// stay the same (the helper only appends, and cuts a torn tail at its
/// start), so a status read touches only the file's metadata until the
/// helper writes again.
#[derive(Default)]
pub struct RealMachineLog {
    /// Another file, for tests; `None`: the helper's.
    at: Option<PathBuf>,
    memo: Mutex<Option<(u64, SystemTime, Interrupted)>>,
}

impl RealMachineLog {
    /// The reader over another file (tests).
    pub fn at(path: PathBuf) -> Self {
        RealMachineLog {
            at: Some(path),
            ..Self::default()
        }
    }

    #[cfg(windows)]
    fn path() -> Option<PathBuf> {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{
            FOLDERID_ProgramData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
        };
        // SAFETY: the returned string is freed with CoTaskMemFree once.
        let base = unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string();
            CoTaskMemFree(Some(p.0 as *const _));
            s.ok()?
        };
        Some(
            PathBuf::from(base)
                .join(op_core::PRODUCT_NAME)
                .join("journal")
                .join("machine.log"),
        )
    }

    #[cfg(not(windows))]
    fn path() -> Option<PathBuf> {
        None
    }
}

impl MachineLog for RealMachineLog {
    fn interrupted(&self) -> Interrupted {
        let Some(path) = self.at.clone().or_else(Self::path) else {
            return Interrupted::CannotTell;
        };
        // Opened for reading only; std's default share mode lets the
        // helper keep writing.
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Interrupted::No,
            Err(_) => return Interrupted::CannotTell,
        };
        let Ok((len, modified)) = file.metadata().and_then(|m| Ok((m.len(), m.modified()?))) else {
            return Interrupted::CannotTell;
        };
        if len > MAX_LOG {
            return Interrupted::CannotTell;
        }
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((l, m, answer)) = *memo
            && (l, m) == (len, modified)
        {
            return answer;
        }
        let answer = answer(latest_redirect_open(&mut std::io::BufReader::new(
            file.take(len),
        )));
        // A read that failed part-way is asked again next time.
        if answer != Interrupted::CannotTell {
            *memo = Some((len, modified, answer));
        }
        answer
    }
}

/// A fixed log, for tests. The default: no log.
#[derive(Clone)]
pub struct FakeMachineLog(pub std::sync::Arc<std::sync::Mutex<Result<Option<Vec<u8>>, String>>>);

impl Default for FakeMachineLog {
    fn default() -> Self {
        FakeMachineLog(std::sync::Arc::new(std::sync::Mutex::new(Ok(None))))
    }
}

impl FakeMachineLog {
    pub fn set(&self, log: Result<Option<Vec<u8>>, String>) {
        *self.0.lock().unwrap() = log;
    }
}

impl MachineLog for FakeMachineLog {
    fn interrupted(&self) -> Interrupted {
        interrupted(self.0.lock().unwrap().clone())
    }
}

/// What the log says about the latest redirect change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupted {
    /// No redirect record, or the latest one finished.
    No,
    /// The latest redirect record is `Pending` or `Unknown`.
    Yes,
    /// The log could not be read or decoded.
    CannotTell,
}

/// Reads `log` (the whole file; `None`: no file).
pub fn interrupted(log: Result<Option<Vec<u8>>, String>) -> Interrupted {
    match log {
        Ok(None) => Interrupted::No,
        Ok(Some(bytes)) if bytes.len() as u64 > MAX_LOG => Interrupted::CannotTell,
        Ok(Some(bytes)) => answer(latest_redirect_open(&mut bytes.as_slice())),
        Err(_) => Interrupted::CannotTell,
    }
}

fn answer(open: Option<bool>) -> Interrupted {
    match open {
        Some(true) => Interrupted::Yes,
        Some(false) => Interrupted::No,
        None => Interrupted::CannotTell,
    }
}

/// Reads into `buf` until it is full or the input ends; the bytes read.
fn fill(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// `Some(true)` if the redirect record with the highest id is still
/// `Pending` or ended `Unknown`; `None` if the log cannot be read. Frames
/// are read one at a time until the first one that fails a check (a torn
/// tail, or damage the helper will refuse): what came before stands.
fn latest_redirect_open(log: &mut impl Read) -> Option<bool> {
    let mut header = [0u8; HEADER_LEN];
    match fill(log, &mut header).ok()? {
        0 => return Some(false),
        HEADER_LEN => {}
        _ => return None,
    }
    // A log without the header is the format before version 1; the helper
    // converts it at its next start. Not read here.
    if header[..8] != LOG_MAGIC {
        return None;
    }
    let min_reader = u16::from_le_bytes([header[10], header[11]]);
    let crc = u32::from_le_bytes(header[12..16].try_into().ok()?);
    if crc32(&header[..12]) != crc || min_reader > LOG_FORMAT_VERSION {
        return None;
    }
    // (id, open) of the latest redirect record seen.
    let mut latest: Option<(u64, bool)> = None;
    let mut head = [0u8; FRAME_HEAD];
    let mut body = Vec::new();
    while fill(log, &mut head).ok()? == FRAME_HEAD {
        let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
        let len = word(4) as usize;
        if word(0) != FRAME_MAGIC || crc32(&head[..8]) != word(8) || len > MAX_EVENT {
            break;
        }
        body.resize(len, 0);
        if fill(log, &mut body).ok()? < len || crc32(&body) != word(12) {
            break;
        }
        match event(&body)? {
            Event::Begin { id, redirect: true } => {
                if latest.is_none_or(|(l, _)| id > l) {
                    latest = Some((id, true));
                }
            }
            Event::Begin { .. } => {}
            Event::Finish { id, open } => {
                if let Some((l, o)) = &mut latest
                    && *l == id
                {
                    *o = open;
                }
            }
        }
    }
    Some(latest.is_some_and(|(_, open)| open))
}

enum Event {
    Begin { id: u64, redirect: bool },
    Finish { id: u64, open: bool },
}

/// The prefix of one postcard `Event` this needs. `None`: not decodable.
fn event(body: &[u8]) -> Option<Event> {
    let mut r = Reader(body);
    match r.varint32()? {
        EVENT_BEGIN => {
            let id = r.varint64()?;
            // NewRecord: time_unix_ms, acting_for, logon_luid, ui_pid, change.
            r.varint64()?;
            let n = usize::try_from(r.varint64()?).ok()?;
            r.skip(n)?;
            r.varint64()?;
            r.varint32()?;
            let change = r.varint32()?;
            Some(Event::Begin {
                id,
                redirect: change == CHANGE_REDIRECT,
            })
        }
        EVENT_FINISH => {
            let id = r.varint64()?;
            let open = match r.varint32()? {
                STATE_PENDING => true,
                STATE_RECONCILED => r.varint32()? == RECONCILED_UNKNOWN,
                STATE_ABORTED => {
                    r.varint32()?;
                    false
                }
                _ => false,
            };
            Some(Event::Finish { id, open })
        }
        _ => None,
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.0 = self.0.get(n..)?;
        Some(())
    }

    /// Unsigned LEB128, at most `max` bytes.
    fn varint(&mut self, max: u32) -> Option<u64> {
        let mut v = 0u64;
        for i in 0..max {
            let b = self.byte()?;
            v |= u64::from(b & 0x7F) << (7 * i);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn varint32(&mut self) -> Option<u32> {
        u32::try_from(self.varint(5)?).ok()
    }

    fn varint64(&mut self) -> Option<u64> {
        self.varint(10)
    }
}

/// CRC-32 (IEEE 802.3), as the helper's journal uses.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}
