//! Sealing journal values on disk.
//!
//! A [`Protector`] encrypts and decrypts bytes; the journal never sees how.
//! The app gives the user's journal one that uses the user's Windows
//! account (see `op_win::protect`); the elevated helper's machine journal
//! has none, because the helper may run as another account and its folder
//! is already admin-only. This crate has no Win32 in it.
//!
//! With a protector set, [`crate::FileJournal`] seals every entry's op
//! values (`before`, `after`) and its `ext` bytes, whatever the area. The id,
//! time, description, area, op keys, scope and status stay readable, so the
//! history can be listed without opening anything. See `file/format.rs`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Encrypts and decrypts journal values. Implementations must never put
/// the bytes they are given (or derive from them) into an error.
pub trait Protector: Send + Sync {
    /// Encrypts `plain`.
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError>;
    /// Decrypts what [`Protector::seal`] produced.
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, ProtectError>;
}

/// Why values could not be sealed or opened. Never carries a value or a
/// sealed blob, only a reason (and an OS error code where there is one).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProtectError {
    /// The history was opened without its key, so its sealed values cannot
    /// be read.
    NoKey,
    /// The key could not open the values: they were sealed by another
    /// Windows account or on another PC (a copied journal), the account's
    /// key was reset, or the data is damaged. Windows does not reliably
    /// tell these apart, so neither does this.
    CannotOpen(String),
    /// The values could not be sealed.
    CannotSeal(String),
    /// The values opened but are not tied to this change: moved from
    /// another entry, or (once the journal holds bound values) an unbound
    /// blob from before binding. They are never used.
    NotThisChange,
}

impl std::fmt::Display for ProtectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtectError::NoKey => f.write_str(
                "its saved values are encrypted and this history was opened without the key",
            ),
            ProtectError::CannotOpen(detail) => write!(
                f,
                "its saved values could not be decrypted with this Windows account: they \
                 were saved by another account or on another PC, or they are damaged \
                 ({detail})"
            ),
            ProtectError::CannotSeal(detail) => {
                write!(f, "the change could not be encrypted ({detail})")
            }
            ProtectError::NotThisChange => f.write_str(
                "its saved values do not belong to this change, so they were not \
                 used (the history file may have been altered or restored from \
                 an older copy)",
            ),
        }
    }
}

impl std::error::Error for ProtectError {}

/// A [`Protector`] made of two functions, so a crate that cannot see this
/// one (such as `op-win`) can supply the encryption. Errors are turned into
/// [`ProtectError`] by their `Display` text, which must not contain data.
pub struct FnProtector<S, O> {
    seal: S,
    open: O,
}

impl<S, O> FnProtector<S, O> {
    pub fn new(seal: S, open: O) -> FnProtector<S, O> {
        FnProtector { seal, open }
    }
}

impl<S, O> std::fmt::Debug for FnProtector<S, O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnProtector")
    }
}

impl<S, O, E1, E2> Protector for FnProtector<S, O>
where
    S: Fn(&[u8]) -> Result<Vec<u8>, E1> + Send + Sync,
    O: Fn(&[u8]) -> Result<Vec<u8>, E2> + Send + Sync,
    E1: std::fmt::Display,
    E2: std::fmt::Display,
{
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
        (self.seal)(plain).map_err(|e| ProtectError::CannotSeal(e.to_string()))
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, ProtectError> {
        (self.open)(sealed).map_err(|e| ProtectError::CannotOpen(e.to_string()))
    }
}

/// Overwrites `buf` with zeros in a way the optimiser keeps.
pub(crate) fn zero(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

const FAKE_MAGIC: &[u8; 4] = b"FAKE";

/// A protector for tests: a reversible scramble tied to `key`, so a plain
/// value never appears in the sealed bytes, another key cannot open them,
/// and damage is detected. Failures can be switched on. Not encryption.
#[derive(Debug, Default)]
pub struct FakeProtector {
    key: u8,
    /// Every seal fails while set.
    pub fail_seal: AtomicBool,
    /// Every open fails while set.
    pub fail_open: AtomicBool,
    /// How many seals and opens were asked for.
    pub seals: AtomicUsize,
    pub opens: AtomicUsize,
}

impl FakeProtector {
    pub fn new(key: u8) -> FakeProtector {
        FakeProtector {
            key,
            ..FakeProtector::default()
        }
    }

    fn stream(&self, i: usize) -> u8 {
        // Odd, so never zero: no byte passes through unchanged.
        (self.key ^ 0x5A).wrapping_add((i as u8).wrapping_mul(29)) | 1
    }
}

impl Protector for FakeProtector {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
        self.seals.fetch_add(1, Ordering::Relaxed);
        if self.fail_seal.load(Ordering::Relaxed) {
            return Err(ProtectError::CannotSeal("fake seal failure".into()));
        }
        let mut out = Vec::with_capacity(plain.len() + 9);
        out.extend_from_slice(FAKE_MAGIC);
        out.push(self.key);
        out.extend(plain.iter().enumerate().map(|(i, b)| b ^ self.stream(i)));
        out.extend_from_slice(&crate::file::checksum(plain).to_le_bytes());
        Ok(out)
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, ProtectError> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        if self.fail_open.load(Ordering::Relaxed) {
            return Err(ProtectError::CannotOpen("fake open failure".into()));
        }
        if sealed.len() < 9 || &sealed[..4] != FAKE_MAGIC {
            return Err(ProtectError::CannotOpen("not sealed data".into()));
        }
        if sealed[4] != self.key {
            return Err(ProtectError::CannotOpen("another key".into()));
        }
        let body = &sealed[5..sealed.len() - 4];
        let plain: Vec<u8> = body
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ self.stream(i))
            .collect();
        let mut sum = [0u8; 4];
        sum.copy_from_slice(&sealed[sealed.len() - 4..]);
        if crate::file::checksum(&plain) != u32::from_le_bytes(sum) {
            return Err(ProtectError::CannotOpen("damaged".into()));
        }
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_round_trips_hides_and_refuses_other_keys() {
        let p = FakeProtector::new(7);
        let plain = b"invented-secret-value-0001";
        let sealed = p.seal(plain).unwrap();
        assert!(!sealed.windows(6).any(|w| plain.windows(6).any(|x| x == w)));
        assert_eq!(p.open(&sealed).unwrap(), plain);
        assert!(matches!(
            FakeProtector::new(8).open(&sealed),
            Err(ProtectError::CannotOpen(_))
        ));
        let mut bad = sealed.clone();
        bad[7] ^= 0x40;
        assert!(matches!(p.open(&bad), Err(ProtectError::CannotOpen(_))));
    }

    #[test]
    fn fn_protector_maps_errors_without_data() {
        let p = FnProtector::new(
            |b: &[u8]| -> Result<Vec<u8>, String> { Ok(b.iter().rev().copied().collect()) },
            |_: &[u8]| -> Result<Vec<u8>, String> { Err("error 0x8009000B".into()) },
        );
        assert_eq!(p.seal(b"ab").unwrap(), b"ba");
        let e = p.open(b"zz").unwrap_err();
        assert_eq!(e, ProtectError::CannotOpen("error 0x8009000B".into()));
        assert!(e.to_string().contains("another account"));
        let boxed: std::sync::Arc<dyn Protector> = std::sync::Arc::new(p);
        assert!(boxed.seal(b"x").is_ok());
    }

    #[test]
    fn zero_clears() {
        let mut b = vec![1u8, 2, 3];
        zero(&mut b);
        assert_eq!(b, [0, 0, 0]);
    }
}
