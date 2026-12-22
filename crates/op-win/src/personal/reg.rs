//! Registry helpers for the personal area. Reads open with `KEY_READ`; the
//! write helpers open (creating if needed) with only the right to set and
//! delete values. Writes are only reachable from the real implementations,
//! which tests never construct.

use crate::Error;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD,
    REG_OPEN_CREATE_OPTIONS, REG_QWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

/// Which hive a path is under.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Root {
    User,
    Machine,
}

impl Root {
    fn hkey(self) -> HKEY {
        match self {
            Root::User => HKEY_CURRENT_USER,
            Root::Machine => HKEY_LOCAL_MACHINE,
        }
    }
}

/// NUL-terminated UTF-16.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to the first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// An open key, closed on drop.
pub(crate) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn werr(context: &'static str, e: WIN32_ERROR) -> Error {
    Error::new(context, format!("Windows error {}", e.0))
}

impl Key {
    /// Opens a key for reading. `None` when it does not exist or cannot be
    /// read.
    pub(crate) fn open(root: Root, path: &str) -> Option<Key> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: `p` is NUL-terminated and outlives the call; `k` is a valid
        // out pointer.
        let r = unsafe { RegOpenKeyExW(root.hkey(), PCWSTR(p.as_ptr()), None, KEY_READ, &mut k) };
        (r == ERROR_SUCCESS).then_some(Key(k))
    }

    /// Opens (creating if needed) a key for setting and deleting values.
    pub(crate) fn create_for_write(
        root: Root,
        path: &str,
        context: &'static str,
    ) -> Result<Key, Error> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: valid NUL-terminated path and out pointer; no security
        // attributes and no disposition are requested.
        let r = unsafe {
            RegCreateKeyExW(
                root.hkey(),
                PCWSTR(p.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPEN_CREATE_OPTIONS(0),
                KEY_SET_VALUE,
                None,
                &mut k,
                None,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(Key(k))
        } else {
            Err(werr(context, r))
        }
    }

    /// Names of the subkeys.
    pub(crate) fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: `buf` and `len` describe a valid writable buffer.
            let r = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        out
    }

    fn raw(&self, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        // SAFETY: `n` is NUL-terminated; this call only asks for the size.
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
        // SAFETY: `data` is `len` bytes long.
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

    pub(crate) fn dword(&self, name: &str) -> Option<u32> {
        let (t, d) = self.raw(name)?;
        (t == REG_DWORD && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    pub(crate) fn qword(&self, name: &str) -> Option<u64> {
        let (t, d) = self.raw(name)?;
        (t == REG_QWORD && d.len() >= 8)
            .then(|| u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]))
    }

    pub(crate) fn string(&self, name: &str) -> Option<String> {
        let (t, d) = self.raw(name)?;
        if t != REG_SZ {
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

    pub(crate) fn binary(&self, name: &str) -> Option<Vec<u8>> {
        let (t, d) = self.raw(name)?;
        (t == REG_BINARY).then_some(d)
    }

    // --- Writes. Only the real implementations call these. ---

    pub(crate) fn set_dword(&self, name: &str, v: u32, context: &'static str) -> Result<(), Error> {
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated and the data slice is valid.
        let r = unsafe {
            RegSetValueExW(
                self.0,
                PCWSTR(n.as_ptr()),
                None,
                REG_DWORD,
                Some(&v.to_le_bytes()),
            )
        };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(werr(context, r))
        }
    }

    pub(crate) fn set_binary(
        &self,
        name: &str,
        data: &[u8],
        context: &'static str,
    ) -> Result<(), Error> {
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated and `data` is a valid slice.
        let r = unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_BINARY, Some(data)) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(werr(context, r))
        }
    }

    /// Deletes a value; a value that is not there is the state we want.
    pub(crate) fn delete_value(&self, name: &str, context: &'static str) -> Result<(), Error> {
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated.
        let r = unsafe { RegDeleteValueW(self.0, PCWSTR(n.as_ptr())) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(werr(context, r))
        }
    }
}

/// Reads one `DWORD` from `path`, `None` if the key or value is missing.
pub(crate) fn read_dword(root: Root, path: &str, name: &str) -> Option<u32> {
    Key::open(root, path)?.dword(name)
}

/// Writes (`Some`) or deletes (`None`) a `DWORD`.
pub(crate) fn write_dword(
    root: Root,
    path: &str,
    name: &str,
    v: Option<u32>,
    context: &'static str,
) -> Result<(), Error> {
    let k = Key::create_for_write(root, path, context)?;
    match v {
        Some(v) => k.set_dword(name, v, context),
        None => k.delete_value(name, context),
    }
}

/// Writes (`Some`) or deletes (`None`) a binary value.
pub(crate) fn write_binary(
    root: Root,
    path: &str,
    name: &str,
    v: Option<&[u8]>,
    context: &'static str,
) -> Result<(), Error> {
    let k = Key::create_for_write(root, path, context)?;
    match v {
        Some(v) => k.set_binary(name, v, context),
        None => k.delete_value(name, context),
    }
}
