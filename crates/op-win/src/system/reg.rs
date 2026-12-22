//! Read-only registry helpers shared by the `system` and `power` modules.
//! Nothing here writes.

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::PCWSTR;

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// An open key, closed on drop.
pub(crate) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from RegOpenKeyExW and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// Opens `path` under `root` for reading.
    pub(crate) fn open(root: HKEY, path: &str) -> Option<Key> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: `p` is NUL-terminated and outlives the call; `k` is a valid out pointer.
        let r = unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) };
        (r == ERROR_SUCCESS).then_some(Key(k))
    }

    /// Opens a key under `HKEY_LOCAL_MACHINE`.
    pub(crate) fn hklm(path: &str) -> Option<Key> {
        Key::open(HKEY_LOCAL_MACHINE, path)
    }

    /// A value's type and bytes.
    pub(crate) fn raw(&self, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        // SAFETY: size query; `n` is NUL-terminated and the out pointers are valid.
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

    pub(crate) fn exists(&self, name: &str) -> bool {
        self.raw(name).is_some()
    }

    pub(crate) fn dword(&self, name: &str) -> Option<u32> {
        let (t, d) = self.raw(name)?;
        (t == REG_DWORD && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    pub(crate) fn string(&self, name: &str) -> Option<String> {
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
        Some(from_wide(&u))
    }
}

/// True if `HKLM\path` can be opened for reading.
pub(crate) fn hklm_key_exists(path: &str) -> bool {
    Key::hklm(path).is_some()
}
