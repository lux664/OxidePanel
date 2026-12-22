//! `payload\`'s read check (protocol 6 A.8) and the environment digest key
//! (A.7). **Written for review; the key file is never created by tests or
//! during development.**
//!
//! The logic ([`RealVault`]) is separate from the file and security calls
//! ([`VaultOs`], [`Win32Vault`]) and tested over a fake of them.
//!
//! * `payload\` is private when its owner is Administrators, SYSTEM or
//!   TrustedInstaller, it is not a reparse point, its DACL is protected,
//!   and no allow ACE grants any read right to another SID. Inherit-only
//!   ACEs count too: the payload files inherit them.
//! * The key file `payload\env-digest.key` holds 32 random bytes. It is
//!   created only by [`EnvVault::create_key`], with `CREATE_NEW` and an
//!   explicit protected DACL (owner Administrators; SYSTEM and
//!   Administrators full control; nothing else), then read back with the
//!   same check before first use. A key file that exists but fails a check
//!   is [`EnvKey::Bad`] and is never replaced.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_WRITE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FlushFileBuffers, GetFileInformationByHandle, OPEN_EXISTING, READ_CONTROL, WriteFile,
};
use windows::core::PCWSTR;

use op_proto::win::{Owned, sid_to_string, wide, wide_os, win32_code};

use crate::backend::{BResult, BackendError, EnvKey, EnvVault};

/// The key file's name inside `payload\`.
pub const KEY_FILE: &str = "env-digest.key";

/// The key file's security: owner Administrators, a protected DACL giving
/// SYSTEM and Administrators full control and nobody else anything.
pub const KEY_SDDL: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

/// The file and security calls.
pub trait VaultOs: Send {
    /// A.8's check on a file or folder.
    fn private(&self, path: &Path) -> BResult<bool>;
    /// The file's bytes; `None` if it does not exist.
    fn read_file(&self, path: &Path) -> BResult<Option<Vec<u8>>>;
    /// Creates `path` (never overwriting) with [`KEY_SDDL`], writes `data`
    /// and flushes it.
    fn create_private(&mut self, path: &Path, data: &[u8]) -> BResult<()>;
    fn random_key(&self) -> [u8; 32];
}

/// The real vault over a [`VaultOs`]. `payload` is `None` when the journal
/// folder is unknown: then nothing is private and no key exists.
pub struct RealVault<O> {
    pub os: O,
    pub payload: Option<PathBuf>,
}

impl<O: VaultOs> EnvVault for RealVault<O> {
    fn private(&self) -> BResult<bool> {
        match &self.payload {
            Some(dir) => self.os.private(dir),
            None => Ok(false),
        }
    }

    fn load_key(&self) -> BResult<EnvKey> {
        let Some(dir) = &self.payload else {
            return Ok(EnvKey::Bad);
        };
        let path = dir.join(KEY_FILE);
        let bytes = match self.os.read_file(&path) {
            Ok(None) => return Ok(EnvKey::Missing),
            Ok(Some(b)) => b,
            Err(_) => return Ok(EnvKey::Bad),
        };
        if !matches!(self.os.private(&path), Ok(true)) {
            return Ok(EnvKey::Bad);
        }
        Ok(match <[u8; 32]>::try_from(bytes.as_slice()) {
            Ok(k) => EnvKey::Key(k),
            Err(_) => EnvKey::Bad,
        })
    }

    fn create_key(&mut self) -> BResult<[u8; 32]> {
        let Some(dir) = self.payload.clone() else {
            return Err(BackendError::Unsupported);
        };
        // A.7: after the payload read check, and only where no file is.
        if !self.os.private(&dir)? {
            return Err(BackendError::Os(ERROR_ACCESS_DENIED));
        }
        let key = self.os.random_key();
        self.os.create_private(&dir.join(KEY_FILE), &key)?;
        // Read back, its DACL checked, before first use.
        match self.load_key()? {
            EnvKey::Key(k) if k == key => Ok(k),
            _ => Err(BackendError::Os(ERROR_INVALID_DATA)),
        }
    }
}

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_DATA: u32 = 13;

const TRUSTED: [&str; 3] = [
    "S-1-5-32-544", // BUILTIN\Administrators
    "S-1-5-18",     // NT AUTHORITY\SYSTEM
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", // TrustedInstaller
];

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
const SE_DACL_PROTECTED: u16 = 0x1000;

/// A.8's read rights: `FILE_READ_DATA`, `FILE_READ_EA`,
/// `FILE_READ_ATTRIBUTES`, `READ_CONTROL`, `MAXIMUM_ALLOWED`,
/// `GENERIC_ALL`, `GENERIC_READ`.
const READ_RIGHTS: u32 =
    0x0001 | 0x0008 | 0x0080 | 0x0002_0000 | 0x0200_0000 | 0x1000_0000 | 0x8000_0000;

/// [`VaultOs`] over Win32.
pub struct Win32Vault;

impl VaultOs for Win32Vault {
    fn private(&self, path: &Path) -> BResult<bool> {
        Ok(check_private(path).is_ok())
    }

    fn read_file(&self, path: &Path) -> BResult<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(BackendError::Os(e.raw_os_error().unwrap_or(0) as u32)),
        }
    }

    fn create_private(&mut self, path: &Path, data: &[u8]) -> BResult<()> {
        let sddl = wide(KEY_SDDL);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; `sd` is freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                1, // SDDL_REVISION_1
                &mut sd,
                None,
            )
        }
        .map_err(|e| BackendError::Os(win32_code(&e)))?;
        let _sd = FreeSd(sd);
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let w = wide_os(path.as_os_str());
        // SAFETY: valid path and attributes; `CREATE_NEW` never opens an
        // existing file; the handle is closed by `Owned`.
        let h = unsafe {
            CreateFileW(
                PCWSTR(w.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                Some(&sa),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| BackendError::Os(win32_code(&e)))?;
        let h = Owned(h);
        let mut written = 0u32;
        // SAFETY: valid handle and buffer.
        unsafe { WriteFile(h.0, Some(data), Some(&mut written), None) }
            .map_err(|e| BackendError::Os(win32_code(&e)))?;
        if written as usize != data.len() {
            return Err(BackendError::Os(ERROR_INVALID_DATA));
        }
        // SAFETY: valid handle.
        unsafe { FlushFileBuffers(h.0) }.map_err(|e| BackendError::Os(win32_code(&e)))
    }

    fn random_key(&self) -> [u8; 32] {
        op_proto::win::random_bytes::<32>()
    }
}

struct FreeSd(PSECURITY_DESCRIPTOR);

impl Drop for FreeSd {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: allocated with LocalAlloc by the API that returned it.
            unsafe {
                LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

/// A.8 on one file or folder; the reason it fails otherwise.
pub fn check_private(path: &Path) -> Result<(), String> {
    let w = wide_os(path.as_os_str());
    // SAFETY: NUL-terminated path; read-only access; closed by `Owned`.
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
    .map_err(|e| match win32_code(&e) {
        c if c == ERROR_FILE_NOT_FOUND.0 || c == ERROR_PATH_NOT_FOUND.0 => "missing".to_owned(),
        c => format!("cannot open (error {c})"),
    })?;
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
    let _sd = FreeSd(sd);
    // SAFETY: `owner` points into the descriptor kept alive by `_sd`.
    let owner = unsafe { sid_to_string(owner) }.ok_or("unreadable owner")?;
    if !TRUSTED.contains(&owner.as_str()) {
        return Err("owned by another account".into());
    }
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `sd` is a valid descriptor.
    unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) }
        .map_err(|e| format!("cannot read control (error {})", win32_code(&e)))?;
    if control & SE_DACL_PROTECTED == 0 {
        return Err("inherits permissions".into());
    }
    if dacl.is_null() {
        return Err("has a NULL DACL".into());
    }
    // SAFETY: `dacl` points into the descriptor kept alive by `_sd`.
    unsafe { check_no_foreign_read(dacl) }
}

/// # Safety
/// `dacl` must point to a valid ACL.
unsafe fn check_no_foreign_read(dacl: *const ACL) -> Result<(), String> {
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
        // Inherit-only ACEs are not skipped: payload files inherit them.
        // SAFETY: allowed and allowed-callback ACEs share this layout.
        let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
        if allowed.Mask & READ_RIGHTS == 0 {
            continue;
        }
        let sid_ptr = PSID(&allowed.SidStart as *const u32 as *mut c_void);
        // SAFETY: the SID starts at SidStart inside the ACE.
        let sid = unsafe { sid_to_string(sid_ptr) }.ok_or("unreadable ACE SID")?;
        if !TRUSTED.contains(&sid.as_str()) {
            return Err("can be read by other accounts".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    #[derive(Default)]
    struct FakeOs {
        files: BTreeMap<PathBuf, Vec<u8>>,
        /// Paths that fail the read check.
        public: BTreeSet<PathBuf>,
        unreadable: bool,
        /// What a create writes instead of the data (a torn write).
        corrupt_create: bool,
        creates: u32,
    }

    impl VaultOs for FakeOs {
        fn private(&self, path: &Path) -> BResult<bool> {
            Ok(!self.public.contains(path))
        }
        fn read_file(&self, path: &Path) -> BResult<Option<Vec<u8>>> {
            if self.unreadable {
                return Err(BackendError::Os(5));
            }
            Ok(self.files.get(path).cloned())
        }
        fn create_private(&mut self, path: &Path, data: &[u8]) -> BResult<()> {
            if self.files.contains_key(path) {
                return Err(BackendError::Os(80));
            }
            self.creates += 1;
            let data = if self.corrupt_create {
                data[..16].to_vec()
            } else {
                data.to_vec()
            };
            self.files.insert(path.to_path_buf(), data);
            Ok(())
        }
        fn random_key(&self) -> [u8; 32] {
            [0x42; 32]
        }
    }

    fn dir() -> PathBuf {
        PathBuf::from(r"C:\fake\journal\payload")
    }

    fn vault() -> RealVault<FakeOs> {
        RealVault {
            os: FakeOs::default(),
            payload: Some(dir()),
        }
    }

    #[test]
    fn a_key_is_created_once_and_read_back() {
        let mut v = vault();
        assert_eq!(v.load_key().unwrap(), EnvKey::Missing);
        assert_eq!(v.create_key().unwrap(), [0x42; 32]);
        assert_eq!(v.load_key().unwrap(), EnvKey::Key([0x42; 32]));
        // Never overwritten.
        assert!(v.create_key().is_err());
        assert_eq!(v.os.creates, 1);
    }

    #[test]
    fn a_key_file_failing_a_check_is_bad_and_never_replaced() {
        // Wrong length.
        let mut v = vault();
        v.os.files.insert(dir().join(KEY_FILE), vec![1; 31]);
        assert_eq!(v.load_key().unwrap(), EnvKey::Bad);
        assert!(v.create_key().is_err());
        // Readable by others.
        let mut v = vault();
        v.os.files.insert(dir().join(KEY_FILE), vec![1; 32]);
        v.os.public.insert(dir().join(KEY_FILE));
        assert_eq!(v.load_key().unwrap(), EnvKey::Bad);
        // Unreadable.
        let mut v = vault();
        v.os.unreadable = true;
        assert_eq!(v.load_key().unwrap(), EnvKey::Bad);
        // A torn create is not used.
        let mut v = vault();
        v.os.corrupt_create = true;
        assert!(v.create_key().is_err());
        assert_eq!(v.load_key().unwrap(), EnvKey::Bad);
    }

    #[test]
    fn nothing_is_created_in_a_folder_others_can_read() {
        let mut v = vault();
        v.os.public.insert(dir());
        assert!(!v.private().unwrap());
        assert!(v.create_key().is_err());
        assert_eq!(v.os.creates, 0);
        // No journal folder at all.
        let mut v = RealVault {
            os: FakeOs::default(),
            payload: None,
        };
        assert!(!v.private().unwrap());
        assert_eq!(v.load_key().unwrap(), EnvKey::Bad);
        assert!(v.create_key().is_err());
    }

    /// Live, read-only on a folder this test makes: a folder the user
    /// owns, with inherited permissions, is not private.
    #[test]
    fn live_a_user_folder_is_not_private() {
        let d = std::env::temp_dir().join(format!("oxidepanel-vault-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(check_private(&d).is_err());
        assert!(!Win32Vault.private(&d).unwrap());
        let _ = std::fs::remove_dir(&d);
        assert_eq!(check_private(&d.join("missing")), Err("missing".to_owned()));
    }
}
