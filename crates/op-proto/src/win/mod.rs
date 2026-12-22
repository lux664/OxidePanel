//! Windows pieces shared by the UI and the helper: handle ownership, random
//! bytes, SHA-256, SIDs, the overlapped pipe transport, the admin-only-writable
//! check, and the UI-side client.
//!
//! Everything here is read-only with respect to the system except
//! [`client::launch_elevated`], which starts the helper through a UAC prompt
//! and is never called by tests.

pub mod acl;
pub mod client;
pub mod pipe;

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash,
};
use windows::Win32::Security::{
    GetTokenInformation, PSID, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{Error, PWSTR};

/// The Win32 error code inside an `HRESULT_FROM_WIN32` error, or the raw
/// `HRESULT` for anything else.
pub fn win32_code(e: &Error) -> u32 {
    let h = e.code().0 as u32;
    if h & 0xFFFF_0000 == 0x8007_0000 {
        h & 0xFFFF
    } else {
        h
    }
}

/// `GetLastError()`.
pub fn last_error() -> u32 {
    // SAFETY: reads the calling thread's last-error value; no preconditions.
    unsafe { GetLastError().0 }
}

/// NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// NUL-terminated UTF-16 of an OS string (paths keep unpaired surrogates).
pub fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// An owned kernel handle, closed on drop.
#[derive(Debug)]
pub struct Owned(pub HANDLE);

impl Owned {
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: we own this handle and close it exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: kernel handles may be used and closed from any thread.
unsafe impl Send for Owned {}
// SAFETY: every use through `&Owned` is a kernel call that is thread-safe.
unsafe impl Sync for Owned {}

/// `N` bytes from the system-preferred CSPRNG.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    // SAFETY: `b` is a valid writable buffer of the given length.
    let st = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(st.is_ok(), "BCryptGenRandom failed: {st:?}");
    b
}

/// SHA-256 through CNG's pseudo-handle (Windows 10+).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    // SAFETY: the pseudo-handle needs no open/close; the buffers are valid.
    let st = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    assert!(st.is_ok(), "BCryptHash failed: {st:?}");
    out
}

/// HMAC-SHA256 (RFC 2104) over [`sha256`]. For the environment digests of
/// protocol 6 (`docs/design/protocol-6.md` A.7).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + data.len());
    inner.extend(k.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(data);
    let mut outer = Vec::with_capacity(BLOCK + 32);
    outer.extend(k.iter().map(|b| b ^ 0x5c));
    outer.extend(sha256(&inner));
    sha256(&outer)
}

/// The UI's conflict guard for a stored environment value (A.5 step 3):
/// `Absent`, or the kind and SHA-256 of `type || data` exactly as stored.
/// `None` for a value of another registry type (never editable).
pub fn env_expect(stored: Option<(u32, &[u8])>) -> Option<crate::EnvExpect> {
    Some(match stored {
        None => crate::EnvExpect::Absent,
        Some((ty, data)) => crate::EnvExpect::Present {
            kind: crate::EnvKind::from_reg_type(ty)?,
            sha256: sha256(&crate::env::digest_input(ty, data)),
        },
    })
}

/// The id of a digest key: the first 8 bytes of
/// HMAC-SHA256(key, [`crate::env::KEY_ID_LABEL`]).
pub fn env_key_id(key: &[u8; 32]) -> [u8; 8] {
    let mac = hmac_sha256(key, crate::env::KEY_ID_LABEL);
    let mut id = [0u8; 8];
    id.copy_from_slice(&mac[..8]);
    id
}

/// What the journal records of a stored environment value (A.7):
/// `Absent`, or its kind, the key's id and the keyed digest. `None` for a
/// value of another registry type.
pub fn env_snap(
    key: &[u8; 32],
    name: &str,
    stored: Option<(u32, &[u8])>,
) -> Option<crate::EnvSnap> {
    Some(match stored {
        None => crate::EnvSnap::Absent,
        Some((ty, data)) => crate::EnvSnap::Present {
            kind: crate::EnvKind::from_reg_type(ty)?,
            key_id: env_key_id(key),
            digest: hmac_sha256(key, &crate::env::keyed_input(name, ty, data)),
        },
    })
}

/// The digest `DeleteWlanProfile.expected_profile_digest` carries: SHA-256
/// of [`crate::wlan_profile_canonical`] (the XML without its key text). The
/// UI and the helper both call this.
pub fn wlan_profile_digest(xml: &[u8]) -> [u8; 32] {
    sha256(&crate::wlan_profile_canonical(xml))
}

/// A fresh pipe name: the prefix plus 128 random bits in lowercase hex.
pub fn new_pipe_name() -> String {
    format!(
        "{}{}",
        crate::PIPE_PREFIX,
        crate::to_hex(&random_bytes::<16>())
    )
}

/// `S-1-...` form of a SID.
///
/// # Safety
/// `sid` must point to a valid SID.
pub unsafe fn sid_to_string(sid: PSID) -> Option<String> {
    let mut s = PWSTR::null();
    // SAFETY: the caller guarantees `sid`; `s` is freed with LocalFree.
    unsafe {
        ConvertSidToStringSidW(sid, &mut s).ok()?;
        let out = s.to_string().ok();
        LocalFree(Some(HLOCAL(s.0 as *mut c_void)));
        out
    }
}

/// Reads a variable-length token information class into an 8-byte-aligned
/// buffer.
///
/// # Safety
/// `tok` must be a token handle opened with `TOKEN_QUERY`.
pub unsafe fn token_info(tok: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<Vec<u64>> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the size; the second fills a
    // buffer of at least that size.
    unsafe {
        let _ = GetTokenInformation(tok, class, None, 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(
            tok,
            class,
            Some(buf.as_mut_ptr() as *mut c_void),
            len,
            &mut len,
        )
        .ok()?;
        Some(buf)
    }
}

/// The SID of the user this process runs as.
pub fn current_user_sid() -> Option<String> {
    let mut tok = HANDLE::default();
    // SAFETY: opens our own process token for query; closed by `Owned`.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let tok = Owned(tok);
        let buf = token_info(tok.0, TokenUser)?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        sid_to_string(tu.User.Sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            crate::to_hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            crate::to_hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// RFC 4231 test cases 1, 2, 3 and 6 (a key longer than the block).
    #[test]
    fn hmac_sha256_known_vectors() {
        let hex = |k: &[u8], d: &[u8]| crate::to_hex(&hmac_sha256(k, d));
        assert_eq!(
            hex(&[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&[0xaa; 20], &[0xdd; 50]),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        assert_eq!(
            hex(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    /// The keyed digest depends on the key, the name (case ignored), the
    /// type and every byte; the plain one ignores the name.
    #[test]
    fn environment_digests() {
        let k1 = [1u8; 32];
        let k2 = [2u8; 32];
        let d = crate::env::request_data("x");
        let snap = |k: &[u8; 32], n: &str, t: u32, b: &[u8]| env_snap(k, n, Some((t, b)));
        assert_eq!(snap(&k1, "path", 1, &d), snap(&k1, "PATH", 1, &d));
        assert_ne!(snap(&k1, "PATH", 1, &d), snap(&k1, "PATHX", 1, &d));
        assert_ne!(snap(&k1, "PATH", 1, &d), snap(&k1, "PATH", 2, &d));
        assert_ne!(snap(&k1, "PATH", 1, &d), snap(&k1, "PATH", 1, &d[..2]));
        assert_ne!(snap(&k1, "PATH", 1, &d), snap(&k2, "PATH", 1, &d));
        assert_ne!(env_key_id(&k1), env_key_id(&k2));
        assert_eq!(env_snap(&k1, "X", None), Some(crate::EnvSnap::Absent));
        assert_eq!(env_snap(&k1, "X", Some((4, &d))), None);
        assert_eq!(env_expect(Some((7, &d))), None);
        assert_ne!(env_expect(Some((1, &d))), env_expect(Some((1, &d[..2]))));
    }

    #[test]
    fn wlan_digest_ignores_only_the_key_and_formatting() {
        let xml = |key: &str, name: &str| {
            format!(
                "<WLANProfile><name>{name}</name><MSM><security><sharedKey>\
                 <keyMaterial>{key}</keyMaterial></sharedKey></security></MSM></WLANProfile>"
            )
        };
        let a = xml("ENC1", "Invented Cafe");
        let b = xml("ENC2", "Invented Cafe");
        assert_eq!(
            wlan_profile_digest(a.as_bytes()),
            wlan_profile_digest(b.as_bytes())
        );
        let renamed = xml("ENC1", "Invented Bar");
        assert_ne!(
            wlan_profile_digest(a.as_bytes()),
            wlan_profile_digest(renamed.as_bytes())
        );
        // A profile without a key or formatting hashes as it is.
        let open = b"<WLANProfile><name>Open</name></WLANProfile>";
        assert_eq!(wlan_profile_digest(open), sha256(open));
        // Windows' own formatting does not count; a changed setting does.
        let formatted = format!(
            "<?xml version=\"1.0\"?>\r\n{}\r\n",
            a.replace("><", ">\r\n\t<")
        );
        assert_eq!(
            wlan_profile_digest(a.as_bytes()),
            wlan_profile_digest(formatted.as_bytes())
        );
        let spaced_name = xml("ENC1", "Invented  Cafe");
        assert_ne!(
            wlan_profile_digest(a.as_bytes()),
            wlan_profile_digest(spaced_name.as_bytes())
        );
        // An unclosed element is left as it is.
        let broken = b"<keyMaterial>abc";
        assert_eq!(crate::wlan_profile_canonical(broken), broken.to_vec());
    }

    #[test]
    fn pipe_names_are_valid_and_distinct() {
        let a = new_pipe_name();
        let b = new_pipe_name();
        assert!(crate::is_valid_pipe_name(&a), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn own_sid_is_an_account_sid() {
        let sid = current_user_sid().unwrap();
        assert!(
            sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-"),
            "{sid}"
        );
    }
}
