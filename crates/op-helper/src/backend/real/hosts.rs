//! The real hosts file: `<system root>\System32\drivers\etc\hosts`, derived
//! here, never received. Written to a temporary file in the same directory,
//! flushed, then swapped in with `ReplaceFileW`, which keeps the original's
//! DACL; if the replace fails, an in-place truncate-and-write
//! (`docs/research/api-network.md`, section 7).

use std::io::Write;
use std::path::PathBuf;

use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
use windows::core::PCWSTR;

use super::binaries::system_root;
use crate::backend::{BResult, BackendError, HostsBackend};
use op_proto::win::wide_os;

/// Largest hosts file the helper reads.
const MAX_HOSTS_BYTES: u64 = 16 * 1024 * 1024;

pub struct RealHosts;

pub fn hosts_path() -> PathBuf {
    system_root()
        .join("System32")
        .join("drivers")
        .join("etc")
        .join("hosts")
}

fn io(e: std::io::Error) -> BackendError {
    BackendError::Os(e.raw_os_error().map_or(0x1F, |c| c as u32))
}

impl HostsBackend for RealHosts {
    fn read(&self) -> BResult<Vec<u8>> {
        let path = hosts_path();
        match std::fs::metadata(&path) {
            Ok(m) if m.len() > MAX_HOSTS_BYTES => return Err(BackendError::Os(0xDF)), // ERROR_FILE_TOO_LARGE
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io(e)),
        }
        std::fs::read(&path).map_err(io)
    }

    fn write(&mut self, bytes: &[u8]) -> BResult<()> {
        let path = hosts_path();
        let tmp = path.with_file_name("hosts.oxidepanel.tmp");
        let _ = std::fs::remove_file(&tmp);
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(io)?;
            f.write_all(bytes).and_then(|()| f.sync_all()).map_err(io)?;
        }
        let target = wide_os(path.as_os_str());
        let replacement = wide_os(tmp.as_os_str());
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let replaced = unsafe {
            ReplaceFileW(
                PCWSTR(target.as_ptr()),
                PCWSTR(replacement.as_ptr()),
                PCWSTR::null(),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        };
        if replaced.is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(io)?;
        f.write_all(bytes).and_then(|()| f.sync_all()).map_err(io)
    }
}
