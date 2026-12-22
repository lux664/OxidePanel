//! File handling: the writer lock, the append-only log writer, generation
//! files, and a fault-injection hook for tests.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = "journal.lock";
const PREFIX: &str = "journal-";
const SUFFIX: &str = ".oxj";

/// The log file of generation `gen` in `dir`.
pub fn generation_path(dir: &Path, generation: u64) -> PathBuf {
    dir.join(format!("{PREFIX}{generation:016x}{SUFFIX}"))
}

/// The generation numbers of every log file in `dir`, newest first.
pub fn list_generations(dir: &Path) -> io::Result<Vec<u64>> {
    let mut gens = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(hex) = name
            .strip_prefix(PREFIX)
            .and_then(|n| n.strip_suffix(SUFFIX))
        else {
            continue;
        };
        if hex.len() == 16
            && let Ok(g) = u64::from_str_radix(hex, 16)
        {
            gens.push(g);
        }
    }
    gens.sort_unstable_by(|a, b| b.cmp(a));
    Ok(gens)
}

/// Takes the single-writer lock on `dir`. The lock is an OS file lock on a
/// file that is never replaced, so it is released when the process exits or
/// crashes; there is no stale lock to clean up.
pub fn acquire_lock(dir: &Path) -> Result<File, LockError> {
    let path = dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(LockError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(LockError::Held),
        Err(fs::TryLockError::Error(e)) => Err(LockError::Io(e)),
    }
}

pub enum LockError {
    Held,
    Io(io::Error),
}

/// Failures to inject, for tests. Each `fail_next_*` fires once.
#[derive(Debug, Default)]
pub struct Faults {
    /// The next write stores only this many bytes, then fails.
    pub fail_next_write: Option<usize>,
    /// Lets this many writes succeed before `fail_next_write` fires.
    pub skip_writes: usize,
    /// The next flush fails (after the data was written).
    pub fail_next_flush: bool,
    /// Every truncation fails (so a failed append cannot be rolled back).
    pub fail_truncate: bool,
    /// Removing a failed generation file fails (a scanner holds it).
    pub fail_remove: bool,
}

impl Faults {
    fn write(&mut self, file: &mut File, bytes: &[u8]) -> io::Result<()> {
        if self.fail_next_write.is_some() {
            if self.skip_writes > 0 {
                self.skip_writes -= 1;
            } else if let Some(n) = self.fail_next_write.take() {
                file.write_all(&bytes[..n.min(bytes.len())])?;
                return Err(io::Error::other("injected write failure"));
            }
        }
        file.write_all(bytes)
    }

    fn flush(&mut self, file: &File) -> io::Result<()> {
        if std::mem::take(&mut self.fail_next_flush) {
            return Err(io::Error::other("injected flush failure"));
        }
        // FlushFileBuffers on Windows: data and the file's metadata reach
        // the device before this returns.
        file.sync_all()
    }

    fn truncate(&mut self, file: &File, len: u64) -> io::Result<()> {
        if self.fail_truncate {
            return Err(io::Error::other("injected truncate failure"));
        }
        file.set_len(len)?;
        file.sync_all()
    }
}

/// The open log of the live generation. Appends are all-or-nothing from
/// the reader's point of view: a failed append is truncated away before the
/// next one, and if that fails the writer refuses further appends.
#[derive(Debug)]
pub struct LogWriter {
    file: File,
    len: u64,
    poisoned: bool,
}

impl LogWriter {
    /// Opens `path` for appending after its first `valid_len` bytes,
    /// truncating anything beyond (a torn tail) durably first.
    pub fn open(path: &Path, valid_len: u64, faults: &mut Faults) -> io::Result<LogWriter> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        if file.metadata()?.len() != valid_len {
            faults.truncate(&file, valid_len)?;
        }
        file.seek(SeekFrom::Start(valid_len))?;
        Ok(LogWriter {
            file,
            len: valid_len,
            poisoned: false,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Refuses every later append.
    pub fn poison(&mut self) {
        self.poisoned = true;
    }

    /// Writes `bytes` at the end and flushes them to the device.
    pub fn append(&mut self, bytes: &[u8], faults: &mut Faults) -> io::Result<()> {
        if self.poisoned {
            return Err(io::Error::other(stopped_writing()));
        }
        let start = self.len;
        let result = faults
            .write(&mut self.file, bytes)
            .and_then(|()| faults.flush(&self.file));
        match result {
            Ok(()) => {
                self.len += bytes.len() as u64;
                Ok(())
            }
            Err(e) => {
                // Remove whatever part reached the file, so the next append
                // does not land after garbage (which would read as
                // corruption in the middle of the log).
                let undone = faults
                    .truncate(&self.file, start)
                    .and_then(|()| self.file.seek(SeekFrom::Start(start)).map(|_| ()));
                if undone.is_err() {
                    self.poisoned = true;
                }
                Err(e)
            }
        }
    }
}

/// Writes a complete new generation file (header, snapshot, seal) and
/// flushes it. On failure the file is first cut to zero length through the
/// handle still held (no delete access needed), then removed. A failed
/// file may be complete despite the error (the flush can fail after the
/// bytes landed), and a complete newer file would win over the live one at
/// the next open; an empty one reads as a creation cut short and is
/// ignored. Whether a non-empty file is left is for the caller to check.
pub fn write_generation(path: &Path, bytes: &[u8], faults: &mut Faults) -> io::Result<()> {
    let mut opened: Option<File> = None;
    let result = (|| {
        let file = opened.insert(OpenOptions::new().write(true).create_new(true).open(path)?);
        faults.write(file, bytes)?;
        faults.flush(file)
    })();
    if result.is_err() {
        if let Some(file) = opened.take() {
            let _ = faults.truncate(&file, 0);
        }
        if !faults.fail_remove {
            let _ = fs::remove_file(path);
        }
    }
    result
}

/// True if `path` exists and holds bytes (a link counts as holding them:
/// it is not ours to judge).
pub fn holds_bytes(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.len() > 0 || !m.is_file())
}

/// Suffix of a file being overwritten before deletion. `list_generations`
/// ignores it, so a scrub cut short never looks like a damaged journal.
pub const SCRUB_SUFFIX: &str = ".scrub";

/// True for the names this journal gives files it is erasing:
/// `journal-<16 hex>.oxj.scrub` and `journal-<16 hex>.oxj.damaged.scrub`.
pub fn is_scrub_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let Some((hex, tail)) = rest.split_at_checked(16) else {
        return false;
    };
    hex.bytes().all(|b| b.is_ascii_hexdigit())
        && (tail == ".oxj.scrub" || tail == ".oxj.damaged.scrub")
}

/// Deletes `path` after overwriting it with zeros, so its old contents do
/// not stay readable in the file's clusters. Best effort against reading
/// the disk: an SSD may keep the old blocks, and copies made earlier
/// (backups, shadow copies, a swap file) are out of reach.
///
/// The file is first renamed to `<path>.scrub` and only then zeroed, so
/// zeros never sit under a journal name (where they would read as a broken
/// journal and stop every later open), and a read-only view still reading
/// the file can tell it was taken away (see `read_generation`). If the
/// rename is refused (another program has the file open without sharing
/// delete), the file is left exactly as it is and the error returned; the
/// next protected open tries again. A scrub cut short is finished by
/// [`finish_scrub`] at the next protected open.
pub fn scrub_and_remove(path: &Path) -> io::Result<()> {
    let tmp = with_scrub_suffix(path);
    fs::rename(path, &tmp)?;
    finish_scrub(&tmp)
}

fn with_scrub_suffix(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(SCRUB_SUFFIX);
    PathBuf::from(tmp)
}

/// Zeroes `path` and deletes it. If zeroing fails the file is kept (a
/// delete would leave the old bytes in free space) and the error returned,
/// so the next protected open tries again. A link is removed, never
/// followed. A file that is already gone counts as done.
pub fn finish_scrub(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        // Remove the link itself; whatever it points at is not ours.
        return fs::remove_file(path).or_else(|_| fs::remove_dir(path));
    }
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    // A hard link shares its data with another file: zeroing would erase
    // that file too, so only this name is removed. Reported this once;
    // with the name gone it is not reported again.
    match has_other_names(path) {
        Ok(false) => {}
        Ok(true) => {
            fs::remove_file(path)?;
            return Err(io::Error::other(
                "it had other hard links, so only this name was removed and its \
                 data was not erased (it stays readable under its other names)",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    match zero_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Overwrites the whole of `path` with zeros and flushes it. Refuses a
/// link or anything else that is not a plain file, without writing.
pub fn zero_file(path: &Path) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself, not its target.
        opts.custom_flags(0x0020_0000);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    // A hard link shares its data with another name: zeroing it would
    // zero that file too. Not ours to erase.
    if link_count(&file)? > 1 {
        return Err(io::Error::other(
            "it has other hard links, so it was left as it is",
        ));
    }
    let len = meta.len();
    let zeros = vec![0u8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    file.sync_all()
}

/// Why a stopped log refuses writes, and what the user can do about it:
/// nothing reopens the journal within a session.
pub fn stopped_writing() -> String {
    format!(
        "the undo history stopped saving after a failed write; restart {} to save changes to it again",
        op_core::PRODUCT_NAME
    )
}

/// True if the file at `path` has more than one name (hard link): its data
/// is shared with another file, so erasing it would erase that file too.
/// A link or anything that cannot be checked counts as shared.
pub fn has_other_names(path: &Path) -> io::Result<bool> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: never follow a link.
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(path)?;
    Ok(link_count(&file)? > 1)
}

/// How many names (hard links) the open file has.
#[cfg(windows)]
fn link_count(file: &File) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    /// `BY_HANDLE_FILE_INFORMATION`.
    #[repr(C)]
    struct FileInfo {
        attributes: u32,
        creation: FileTime,
        last_access: FileTime,
        last_write: FileTime,
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    // std has no stable link count on Windows (`windows_by_handle`), and
    // this crate takes no Windows bindings: declare the one call.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut FileInfo) -> i32;
    }

    let mut info = std::mem::MaybeUninit::<FileInfo>::zeroed();
    // SAFETY: the handle belongs to `file`, which outlives the call, and
    // `info` points at a writable, zeroed struct with the documented
    // layout of BY_HANDLE_FILE_INFORMATION.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded and filled the struct (and it was
    // zero-initialised, which is a valid value of it anyway).
    Ok(unsafe { info.assume_init() }.links)
}

#[cfg(not(windows))]
fn link_count(file: &File) -> io::Result<u32> {
    let _ = file;
    Ok(1)
}

/// Reads a whole generation file. If the file lost its name while it was
/// being read (a writer renames a generation to `.scrub` before zeroing
/// it), the bytes may be partly zeros: that is reported as `NotFound`, so
/// the caller reads the directory again instead of taking zeros for a
/// broken journal or a torn tail. Generation names are never reused, so a
/// file still under its name was never zeroed.
pub fn read_generation(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = File::open(path)?;
    #[cfg(test)]
    test_hooks::after_open(path);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    drop(file);
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(e),
        // Cannot tell: treat it as gone and let the caller retry.
        Err(_) => Err(io::ErrorKind::NotFound.into()),
    }
}

#[cfg(test)]
pub mod test_hooks {
    use std::cell::RefCell;
    use std::path::Path;

    type Hook = Box<dyn FnMut(&Path)>;

    thread_local! {
        static AFTER_OPEN: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Runs `hook` once, right after the next generation file is opened
    /// for reading on this thread and before its bytes are read.
    pub fn set_after_open(hook: impl FnMut(&Path) + 'static) {
        AFTER_OPEN.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn after_open(path: &Path) {
        let hook = AFTER_OPEN.with(|h| h.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(path);
        }
    }
}
