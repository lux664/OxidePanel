//! Minimal read-only registry access.

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::PCWSTR;

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(super) fn utf16_until_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// An open key, closed on drop.
pub(super) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by RegOpenKeyExW and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// Opens `path` under `root` for reading.
    pub(super) fn open(root: HKEY, path: &str) -> Option<Key> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: `p` is NUL-terminated and outlives the call; `k` is a valid out pointer.
        let r = unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) };
        (r == ERROR_SUCCESS).then_some(Key(k))
    }

    /// Wraps a key handle opened elsewhere (closed on drop).
    pub(super) fn from_raw(k: HKEY) -> Key {
        Key(k)
    }

    pub(super) fn raw(&self, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        // SAFETY: size query only; `n` is NUL-terminated and the out pointers are valid.
        let r = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(n.as_ptr()),
                None,
                Some(&mut ty),
                None,
                Some(&mut len),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let mut data = vec![0u8; len as usize];
        // SAFETY: `data` has `len` bytes of storage for the value.
        let r = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(n.as_ptr()),
                None,
                Some(&mut ty),
                Some(data.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        data.truncate(len as usize);
        Some((ty, data))
    }

    pub(super) fn dword(&self, name: &str) -> Option<u32> {
        let (t, d) = self.raw(name)?;
        (t == REG_DWORD && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    pub(super) fn string(&self, name: &str) -> Option<String> {
        let (t, d) = self.raw(name)?;
        if t != REG_SZ && t != REG_EXPAND_SZ {
            return None;
        }
        let u: Vec<u16> = d
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(utf16_until_nul(&u))
    }

    pub(super) fn binary(&self, name: &str) -> Option<Vec<u8>> {
        self.raw(name).map(|(_, d)| d)
    }
}
