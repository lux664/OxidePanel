//! Encrypting data with the signed-in user's Windows account (DPAPI), for
//! the undo journal's sealed values.
//!
//! [`UserDpapi`] calls `CryptProtectData` / `CryptUnprotectData` for the
//! current user (never `CRYPTPROTECT_LOCAL_MACHINE`), with
//! `CRYPTPROTECT_UI_FORBIDDEN` so Windows never shows a prompt, and a fixed
//! application entropy ([`ENTROPY`]) so a blob is only good for this
//! purpose. Plain buffers this module controls are zeroed before they are
//! freed; DPAPI's own output is freed with `LocalFree`.
//!
//! # What it protects against
//!
//! * **Other accounts on this PC**, including administrators reading the
//!   file without the user's logon secrets: the key derives from the
//!   user's credentials.
//! * **Reading the disk offline** (a stolen or imaged drive, a backup or a
//!   copied journal file): the blob cannot be opened without the user's
//!   master key, which is itself protected by the user's password.
//!
//! # What it does not protect against
//!
//! * **Any program already running as the user.** It can call DPAPI the
//!   same way (the entropy is in this open-source binary) or read the
//!   values from OxidePanel's memory or from the environment itself.
//! * An administrator who can run code as the user or extract the user's
//!   keys while they are signed in, malware with the user's rights, and
//!   values Windows itself keeps elsewhere (the variable in the registry,
//!   the swap file).
//! * A reset password (rather than a change): DPAPI can no longer open
//!   older blobs, and those journal entries become not undoable.
//!
//! Everything here is behind [`DataProtect`]; tests use
//! [`FakeDataProtect`]. One live test round-trips an invented string
//! through the real API, which changes no system state and shows no
//! window.

use crate::Error;
use std::sync::atomic::{AtomicBool, Ordering};

/// Fixed application entropy: a blob sealed for the journal does not open
/// with another caller's (or no) entropy.
pub const ENTROPY: &[u8] = b"OxidePanel undo journal values, v1";

/// Encrypts and decrypts bytes for the current user. Errors carry an OS
/// error code only, never the data.
pub trait DataProtect: Send + Sync {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, Error>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, Error>;
}

/// DPAPI with the current user's key. See the module docs.
#[derive(Clone, Copy, Debug, Default)]
pub struct UserDpapi;

impl DataProtect for UserDpapi {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, Error> {
        dpapi::seal(plain, ENTROPY)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, Error> {
        dpapi::open(sealed, ENTROPY)
    }
}

/// [`UserDpapi::seal`] as a plain function (for `op_journal::FnProtector`).
pub fn seal_for_user(plain: &[u8]) -> Result<Vec<u8>, Error> {
    UserDpapi.seal(plain)
}

/// [`UserDpapi::open`] as a plain function (for `op_journal::FnProtector`).
pub fn open_for_user(sealed: &[u8]) -> Result<Vec<u8>, Error> {
    UserDpapi.open(sealed)
}

/// Overwrites `buf` with zeros in a way the optimiser keeps.
fn zero(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

#[cfg(windows)]
mod dpapi {
    use super::zero;
    use crate::Error;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    /// A buffer DPAPI allocated with `LocalAlloc`; freed on drop, and
    /// zeroed first when it holds plain data.
    struct LocalBlob {
        blob: CRYPT_INTEGER_BLOB,
        plain: bool,
    }

    impl LocalBlob {
        fn bytes(&self) -> &[u8] {
            if self.blob.pbData.is_null() || self.blob.cbData == 0 {
                return &[];
            }
            // SAFETY: DPAPI returned `cbData` bytes at `pbData`, owned by
            // this value until drop.
            unsafe { std::slice::from_raw_parts(self.blob.pbData, self.blob.cbData as usize) }
        }
    }

    impl Drop for LocalBlob {
        fn drop(&mut self) {
            if self.blob.pbData.is_null() {
                return;
            }
            if self.plain && self.blob.cbData > 0 {
                // SAFETY: as in `bytes`; exclusive because we own it.
                let buf = unsafe {
                    std::slice::from_raw_parts_mut(self.blob.pbData, self.blob.cbData as usize)
                };
                zero(buf);
            }
            // SAFETY: `pbData` came from DPAPI, which allocates with
            // LocalAlloc, and is freed exactly once here.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.blob.pbData.cast())));
            }
        }
    }

    /// An input blob over `bytes`. DPAPI only reads it.
    fn input(bytes: &[u8], context: &'static str) -> Result<CRYPT_INTEGER_BLOB, Error> {
        let len = u32::try_from(bytes.len()).map_err(|_| Error::new(context, "too large"))?;
        Ok(CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    /// The OS error code only: never the data.
    fn code(context: &'static str, e: windows::core::Error) -> Error {
        Error::new(context, format!("error {:#010x}", e.code().0 as u32))
    }

    pub fn seal(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Error> {
        const CONTEXT: &str = "encrypt with your Windows account";
        let data = input(plain, CONTEXT)?;
        let entropy = input(entropy, CONTEXT)?;
        let mut out = LocalBlob {
            blob: CRYPT_INTEGER_BLOB::default(),
            plain: false,
        };
        // SAFETY: the input blobs point at live slices for the duration of
        // the call; `out.blob` receives a LocalAlloc'd buffer owned by
        // `out`. Current-user scope (no LOCAL_MACHINE flag), no UI.
        unsafe {
            CryptProtectData(
                &data,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out.blob,
            )
        }
        .map_err(|e| code(CONTEXT, e))?;
        Ok(out.bytes().to_vec())
    }

    pub fn open(sealed: &[u8], entropy: &[u8]) -> Result<Vec<u8>, Error> {
        const CONTEXT: &str = "decrypt with your Windows account";
        let data = input(sealed, CONTEXT)?;
        let entropy = input(entropy, CONTEXT)?;
        let mut out = LocalBlob {
            blob: CRYPT_INTEGER_BLOB::default(),
            plain: true,
        };
        // SAFETY: as in `seal`. No description is asked for, so nothing
        // else is allocated.
        unsafe {
            CryptUnprotectData(
                &data,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out.blob,
            )
        }
        .map_err(|e| code(CONTEXT, e))?;
        // The caller owns (and should zero) the copy; `out` zeroes DPAPI's
        // buffer as it is freed.
        Ok(out.bytes().to_vec())
    }
}

#[cfg(not(windows))]
mod dpapi {
    use crate::Error;

    pub fn seal(_: &[u8], _: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::new(
            "encrypt with your Windows account",
            "Windows only",
        ))
    }

    pub fn open(_: &[u8], _: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::new(
            "decrypt with your Windows account",
            "Windows only",
        ))
    }
}

/// A [`DataProtect`] for tests: a reversible scramble tied to `key`, so the
/// plain bytes never appear in the output and another key cannot open it.
/// Not encryption.
#[derive(Debug, Default)]
pub struct FakeDataProtect {
    key: u8,
    /// Every call fails while set.
    pub fail: AtomicBool,
}

impl FakeDataProtect {
    pub fn new(key: u8) -> FakeDataProtect {
        FakeDataProtect {
            key,
            fail: AtomicBool::new(false),
        }
    }

    fn stream(&self, i: usize) -> u8 {
        (self.key ^ 0xC3).wrapping_add((i as u8).wrapping_mul(31)) | 1
    }
}

impl DataProtect for FakeDataProtect {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, Error> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(Error::new("encrypt (fake)", "injected failure"));
        }
        let mut out = vec![b'F', self.key];
        out.extend(plain.iter().enumerate().map(|(i, b)| b ^ self.stream(i)));
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, Error> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(Error::new("decrypt (fake)", "injected failure"));
        }
        match sealed {
            [b'F', k, body @ ..] if *k == self.key => Ok(body
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ self.stream(i))
                .collect()),
            _ => Err(Error::new("decrypt (fake)", "another key or damaged")),
        }
    }
}

/// Zeroes a plain buffer the caller is done with.
pub fn zero_plain(buf: &mut [u8]) {
    zero(buf);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invented; not a real secret.
    const PLAIN: &[u8] = b"invented-dpapi-test-value-3c9e1f";

    fn contains(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn fake_round_trips_and_refuses_another_key() {
        let p = FakeDataProtect::new(4);
        let sealed = p.seal(PLAIN).unwrap();
        assert!(!contains(&sealed, &PLAIN[..8]));
        assert_eq!(p.open(&sealed).unwrap(), PLAIN);
        assert!(FakeDataProtect::new(5).open(&sealed).is_err());
        p.fail.store(true, Ordering::Relaxed);
        assert!(p.seal(PLAIN).is_err());
    }

    #[test]
    fn zero_plain_clears() {
        let mut b = PLAIN.to_vec();
        zero_plain(&mut b);
        assert!(b.iter().all(|&x| x == 0));
    }

    /// The real DPAPI with an invented value: current-user scope, no UI.
    /// Changes no system state and opens no window.
    #[cfg(windows)]
    #[test]
    fn live_dpapi_round_trip_of_an_invented_value() {
        let sealed = seal_for_user(PLAIN).unwrap();
        assert!(!contains(&sealed, PLAIN));
        assert!(!contains(&sealed, &PLAIN[..12]));
        assert_eq!(open_for_user(&sealed).unwrap(), PLAIN);
        // Sealing twice gives different blobs (random salt).
        assert_ne!(seal_for_user(PLAIN).unwrap(), sealed);
        // Other entropy, and damage, are refused without data in the error.
        let other = dpapi::open(&sealed, b"another purpose").unwrap_err();
        let mut bad = sealed.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x55;
        let damaged = open_for_user(&bad).unwrap_err();
        for e in [other, damaged] {
            let text = format!("{e} {e:?}");
            assert!(text.contains("decrypt with your Windows account"), "{text}");
            assert!(!text.contains("invented"), "{text}");
        }
        // Empty input (an empty file sealed whole) round-trips too.
        let empty = seal_for_user(&[]).unwrap();
        assert!(!empty.is_empty());
        assert_eq!(open_for_user(&empty).unwrap(), Vec::<u8>::new());
    }
}
