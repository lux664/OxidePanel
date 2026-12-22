//! The admin-only-writable check of section 6.2. Read-only: it opens each
//! path component for `READ_CONTROL | FILE_READ_ATTRIBUTES` and inspects the
//! owner, the DACL and the reparse attribute.
//!
//! A path passes if, for the file and every directory up to the volume root:
//!
//! * the owner is Administrators, SYSTEM or TrustedInstaller;
//! * no allow ACE that applies to the object grants a dangerous right to any
//!   other SID;
//! * it is not a reparse point.
//!
//! "Dangerous" depends on the component. For the file and the directory
//! that contains it, any of `FILE_WRITE_DATA` (add file), `FILE_APPEND_DATA`
//! (add subdirectory), `FILE_DELETE_CHILD`, `DELETE`, `WRITE_DAC`,
//! `WRITE_OWNER`, `GENERIC_WRITE` or `GENERIC_ALL` fails it: a user could
//! replace the binary or plant a DLL beside it. For directories further up,
//! adding new entries cannot replace an existing component, so only the
//! rights that can (`FILE_DELETE_CHILD`, `DELETE`, `WRITE_DAC`, `WRITE_OWNER`,
//! `GENERIC_WRITE`, `GENERIC_ALL`) fail it. This is a deliberate refinement
//! of the design's single list: `C:\` grants Authenticated Users "create
//! folders" on itself, so the literal rule would refuse every path.
//!
//! Deny ACEs are ignored (fail closed); an ACE type the check does not
//! understand fails it. Only drive-letter paths are accepted: UNC, device and
//! `\\?\` forms, and `.`/`..` components, are refused before any call.

use std::ffi::c_void;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    OPEN_EXISTING, READ_CONTROL,
};
use windows::core::PCWSTR;

use super::{Owned, sid_to_string, wide_os, win32_code};

const TRUSTED: [&str; 3] = [
    "S-1-5-32-544", // BUILTIN\Administrators
    "S-1-5-18",     // NT AUTHORITY\SYSTEM
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", // TrustedInstaller
];

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
const INHERIT_ONLY_ACE: u8 = 0x08;

const FILE_WRITE_DATA: u32 = 0x0002; // add file, on a directory
const FILE_APPEND_DATA: u32 = 0x0004; // add subdirectory, on a directory
const FILE_DELETE_CHILD: u32 = 0x0040;
const DELETE: u32 = 0x0001_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// Rights that let a user replace an existing component.
const REPLACE_RIGHTS: u32 =
    FILE_DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;
/// Additionally, rights that let a user add entries (a planted DLL).
const NEAR_RIGHTS: u32 = REPLACE_RIGHTS | FILE_WRITE_DATA | FILE_APPEND_DATA;

/// Why a path is not admin-only-writable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AclFailure {
    /// The component that failed.
    pub path: PathBuf,
    pub reason: String,
}

impl std::fmt::Display for AclFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

/// Section 6.2: only administrators, SYSTEM or TrustedInstaller can change
/// `path` or any directory above it.
pub fn check_admin_only_writable(path: &Path) -> Result<(), AclFailure> {
    let fail = |p: &Path, r: &str| AclFailure {
        path: p.to_path_buf(),
        reason: r.to_owned(),
    };
    let mut comps = path.components();
    match comps.next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => {}
        _ => return Err(fail(path, "not a drive-letter path")),
    }
    if comps.next() != Some(Component::RootDir) {
        return Err(fail(path, "not an absolute path"));
    }
    // `components()` silently drops interior `.`; look at the raw text too.
    let dotted = path
        .as_os_str()
        .to_string_lossy()
        .split(['\\', '/'])
        .any(|seg| seg == "." || seg == "..");
    if dotted || !comps.all(|c| matches!(c, Component::Normal(_))) {
        return Err(fail(path, "contains '.' or '..'"));
    }
    for (depth, p) in path.ancestors().enumerate() {
        let rights = if depth <= 1 {
            NEAR_RIGHTS
        } else {
            REPLACE_RIGHTS
        };
        check_one(p, rights).map_err(|reason| fail(p, &reason))?;
    }
    Ok(())
}

fn check_one(path: &Path, dangerous: u32) -> Result<(), String> {
    let w = wide_os(path.as_os_str());
    // SAFETY: `w` is NUL-terminated; read-only access; closed by `Owned`.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| format!("cannot open (error {})", win32_code(&e)))?;
    let h = Owned(h);

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle and out pointer.
    unsafe { GetFileInformationByHandle(h.0, &mut info) }
        .map_err(|e| format!("cannot read attributes (error {})", win32_code(&e)))?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("is a reparse point".into());
    }

    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle; out pointers point into `sd`, freed below.
    let r = unsafe {
        GetSecurityInfo(
            h.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut sd),
        )
    };
    if r.0 != 0 {
        return Err(format!("cannot read security (error {})", r.0));
    }
    struct FreeSd(PSECURITY_DESCRIPTOR);
    impl Drop for FreeSd {
        fn drop(&mut self) {
            // SAFETY: allocated by GetSecurityInfo with LocalAlloc.
            unsafe {
                LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
    let _sd = FreeSd(sd);

    // SAFETY: `owner` points into the descriptor kept alive by `_sd`.
    let owner = unsafe { sid_to_string(owner) }.ok_or("unreadable owner")?;
    if !TRUSTED.contains(&owner.as_str()) {
        return Err(format!("owned by {owner}"));
    }
    if dacl.is_null() {
        return Err("has a NULL DACL (everyone has full control)".into());
    }
    // SAFETY: `dacl` points into the descriptor kept alive by `_sd`.
    unsafe { check_dacl(dacl, dangerous) }
}

/// # Safety
/// `dacl` must point to a valid ACL.
unsafe fn check_dacl(dacl: *const ACL, dangerous: u32) -> Result<(), String> {
    let mut size = ACL_SIZE_INFORMATION::default();
    // SAFETY: valid ACL and a correctly sized out buffer.
    unsafe {
        GetAclInformation(
            dacl,
            &mut size as *mut _ as *mut c_void,
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|e| format!("cannot read DACL (error {})", win32_code(&e)))?;
    for i in 0..size.AceCount {
        let mut ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: `i` < AceCount; GetAce returns a pointer into the ACL.
        unsafe { GetAce(dacl, i, &mut ace) }
            .map_err(|e| format!("cannot read ACE {i} (error {})", win32_code(&e)))?;
        // SAFETY: every ACE starts with an ACE_HEADER.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        match header.AceType {
            ACCESS_DENIED_ACE_TYPE | ACCESS_DENIED_CALLBACK_ACE_TYPE => continue,
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {}
            other => return Err(format!("has an ACE of unexpected type {other}")),
        }
        if header.AceFlags & INHERIT_ONLY_ACE != 0 {
            continue; // applies to children only, not to this object
        }
        // SAFETY: allowed and allowed-callback ACEs share this layout.
        let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
        if allowed.Mask & dangerous == 0 {
            continue;
        }
        let sid_ptr = PSID(&allowed.SidStart as *const u32 as *mut c_void);
        // SAFETY: the SID starts at SidStart inside the ACE.
        let sid = unsafe { sid_to_string(sid_ptr) }.ok_or("unreadable ACE SID")?;
        if !TRUSTED.contains(&sid.as_str()) {
            return Err(format!("grants {:#x} to {sid}", allowed.Mask & dangerous));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system32() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("System32")
    }

    /// Read-only probes of real files.
    #[test]
    fn system_binaries_pass() {
        let svchost = system32().join("svchost.exe");
        assert_eq!(check_admin_only_writable(&svchost), Ok(()));
        assert_eq!(check_admin_only_writable(&system32()), Ok(()));
    }

    #[test]
    fn user_writable_paths_fail() {
        // The test binary lives in the user's build folder.
        let exe = std::env::current_exe().unwrap();
        assert!(check_admin_only_writable(&exe).is_err());
        let tmp = std::env::temp_dir();
        assert!(check_admin_only_writable(&tmp).is_err());
    }

    #[test]
    fn malformed_paths_refused_before_any_call() {
        for p in [
            r"relative\x.exe",
            r"\\server\share\x.exe",
            r"\\?\C:\Windows\System32\svchost.exe",
            r"\\.\C:\x",
            r"C:\Windows\..\Windows\System32\svchost.exe",
            r"C:\Windows\.\System32",
            r"C:x.exe",
        ] {
            assert!(check_admin_only_writable(Path::new(p)).is_err(), "{p}");
        }
    }

    #[test]
    fn missing_file_fails() {
        assert!(
            check_admin_only_writable(&system32().join("no-such-file-oxidepanel.exe")).is_err()
        );
    }
}
