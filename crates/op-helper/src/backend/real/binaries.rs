//! The real binary-location policy: the section 6.2 ACL check from
//! `op_proto::win::acl` (read-only), environment expansion, and the system
//! root from `GetSystemWindowsDirectoryW`.

use std::path::{Path, PathBuf};

use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::core::PCWSTR;

use crate::backend::BinaryPolicy;
use op_proto::win::acl::check_admin_only_writable;
use op_proto::win::wide;

pub struct RealBinaries;

impl BinaryPolicy for RealBinaries {
    fn check_admin_only_writable(&self, path: &Path) -> Result<(), String> {
        check_admin_only_writable(path).map_err(|f| f.to_string())
    }

    fn expand_env(&self, s: &str) -> Option<String> {
        // Refuse references to variables that are not defined: Windows
        // leaves them unexpanded, which would make a relative-looking path.
        let w = wide(s);
        let mut buf = vec![0u16; 32768];
        // SAFETY: `w` is NUL-terminated; `buf` is writable for its length.
        let n = unsafe { ExpandEnvironmentStringsW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
        if n == 0 || n > buf.len() {
            return None;
        }
        let out = String::from_utf16(&buf[..n - 1]).ok()?;
        (!out.contains('%')).then_some(out)
    }

    fn system_root(&self) -> PathBuf {
        system_root()
    }
}

/// `%SystemRoot%` from the API, not the environment.
pub fn system_root() -> PathBuf {
    let mut buf = vec![0u16; 260];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows");
    }
    use std::os::windows::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))
}
