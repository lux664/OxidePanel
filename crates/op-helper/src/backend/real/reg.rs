//! Minimal HKLM access for the real backends. Key paths are compile-time
//! constants or built from validated names; nothing here takes a key from a
//! request. Never HKCU or `HKU` (5.2).

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE,
    KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_CREATE_KEY_DISPOSITION, REG_CREATED_NEW_KEY,
    REG_OPEN_CREATE_OPTIONS, REG_SAM_FLAGS, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyExW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::backend::{BResult, BackendError};
use op_proto::win::wide;

/// Which registry view to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Native64,
    Wow32,
}

impl View {
    fn flag(self) -> REG_SAM_FLAGS {
        match self {
            View::Native64 => KEY_WOW64_64KEY,
            View::Wow32 => KEY_WOW64_32KEY,
        }
    }
}

/// An open HKLM key, closed on drop.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: we own the key handle.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl Key {
    /// Takes ownership of a key handle opened elsewhere (SetupAPI).
    pub(crate) fn from_raw(h: HKEY) -> Key {
        Key(h)
    }

    /// Opens `HKLM\<path>`; `None` if it does not exist. Reading includes
    /// listing values ([`Key::names`]).
    pub fn open(path: &str, view: View, write: bool) -> BResult<Option<Key>> {
        Self::open_with(path, view, write, false)
    }

    /// Like [`Key::open`] for reading, and also allowed to list subkeys
    /// ([`Key::subkeys`]). Used by the IFEO backend only.
    pub fn open_listing(path: &str, view: View) -> BResult<Option<Key>> {
        Self::open_with(path, view, false, true)
    }

    fn open_with(path: &str, view: View, write: bool, list: bool) -> BResult<Option<Key>> {
        let w = wide(path);
        let mut access = KEY_QUERY_VALUE | view.flag();
        if list {
            access |= KEY_ENUMERATE_SUB_KEYS;
        }
        if write {
            access |= KEY_SET_VALUE;
        }
        let mut h = HKEY::default();
        // SAFETY: `w` is NUL-terminated; `h` is closed by `Key`.
        let r =
            unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(w.as_ptr()), None, access, &mut h) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        super::werr(r)?;
        Ok(Some(Key(h)))
    }

    /// Opens `HKLM\<path>` for writing, creating it if needed.
    pub fn create(path: &str, view: View) -> BResult<Key> {
        let w = wide(path);
        let mut h = HKEY::default();
        // SAFETY: as above; default security (inherited from the parent).
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPEN_CREATE_OPTIONS(0),
                KEY_QUERY_VALUE | KEY_SET_VALUE | view.flag(),
                None,
                &mut h,
                None,
            )
        };
        super::werr(r)?;
        Ok(Key(h))
    }

    /// Like [`Key::create`], and whether this call created the key (its
    /// `RegCreateKeyExW` disposition).
    pub fn create_reporting(path: &str, view: View) -> BResult<(Key, bool)> {
        let w = wide(path);
        let mut h = HKEY::default();
        let mut disposition = REG_CREATE_KEY_DISPOSITION(0);
        // SAFETY: as in `create`; `disposition` is a valid out pointer.
        let r = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPEN_CREATE_OPTIONS(0),
                KEY_QUERY_VALUE | KEY_SET_VALUE | view.flag(),
                None,
                &mut h,
                Some(&mut disposition),
            )
        };
        super::werr(r)?;
        Ok((Key(h), disposition == REG_CREATED_NEW_KEY))
    }

    /// Deletes `HKLM\<path>` in `view`. Windows refuses a key that has
    /// subkeys; values go with the key, so callers check first that it
    /// holds none. A missing key is `Ok(false)`.
    pub fn delete_key(path: &str, view: View) -> BResult<bool> {
        let w = wide(path);
        // SAFETY: valid NUL-terminated path.
        let r =
            unsafe { RegDeleteKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(w.as_ptr()), view.flag().0, None) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        super::werr(r)?;
        Ok(true)
    }

    /// The names of the key's values, as stored (the default value, if
    /// set, is the empty name).
    pub fn names(&self) -> BResult<Vec<String>> {
        self.enumerate(|i, buf, len| {
            // SAFETY: `buf` holds `*len` units; only the name is asked for.
            unsafe { RegEnumValueW(self.0, i, Some(PWSTR(buf)), len, None, None, None, None) }
        })
    }

    /// The names of the key's subkeys; the key must come from
    /// [`Key::open_listing`].
    pub fn subkeys(&self) -> BResult<Vec<String>> {
        self.enumerate(|i, buf, len| {
            // SAFETY: `buf` holds `*len` units; only the name is asked for.
            unsafe { RegEnumKeyExW(self.0, i, Some(PWSTR(buf)), len, None, None, None, None) }
        })
    }

    /// Calls `f(index, buffer, length)` until `ERROR_NO_MORE_ITEMS`. Names
    /// are at most 16383 units (values) or 255 (keys); the buffer fits both.
    fn enumerate(
        &self,
        f: impl Fn(u32, *mut u16, &mut u32) -> windows::Win32::Foundation::WIN32_ERROR,
    ) -> BResult<Vec<String>> {
        let mut out = Vec::new();
        let mut buf = vec![0u16; 16_384];
        for i in 0.. {
            let mut len = buf.len() as u32;
            let r = f(i, buf.as_mut_ptr(), &mut len);
            if r == ERROR_NO_MORE_ITEMS {
                return Ok(out);
            }
            super::werr(r)?;
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        Ok(out)
    }

    /// The value's type and raw bytes, exactly as stored: no expansion of
    /// `REG_EXPAND_SZ`, no trimming; `None` if absent.
    pub fn get(&self, name: &str) -> BResult<Option<(u32, Vec<u8>)>> {
        let w = wide(name);
        let mut len = 0u32;
        let mut ty = REG_VALUE_TYPE(0);
        for _ in 0..4 {
            // SAFETY: size query, then a read into a buffer of that size.
            let r = unsafe {
                RegQueryValueExW(
                    self.0,
                    PCWSTR(w.as_ptr()),
                    None,
                    Some(&mut ty),
                    None,
                    Some(&mut len),
                )
            };
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            super::werr(r)?;
            let mut buf = vec![0u8; len as usize];
            // SAFETY: `buf` holds `len` bytes.
            let r = unsafe {
                RegQueryValueExW(
                    self.0,
                    PCWSTR(w.as_ptr()),
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            if r == ERROR_MORE_DATA {
                continue; // grew in between
            }
            if r == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            super::werr(r)?;
            buf.truncate(len as usize);
            return Ok(Some((ty.0, buf)));
        }
        Err(BackendError::Os(ERROR_MORE_DATA.0))
    }

    pub fn set(&self, name: &str, ty: u32, data: &[u8]) -> BResult<()> {
        let w = wide(name);
        // SAFETY: valid key, name and data.
        super::werr(unsafe {
            RegSetValueExW(
                self.0,
                PCWSTR(w.as_ptr()),
                None,
                REG_VALUE_TYPE(ty),
                Some(data),
            )
        })
    }

    pub fn delete(&self, name: &str) -> BResult<()> {
        let w = wide(name);
        // SAFETY: valid key and name.
        let r = unsafe { RegDeleteValueW(self.0, PCWSTR(w.as_ptr())) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        super::werr(r)
    }
}

/// `REG_SZ` / `REG_EXPAND_SZ` bytes to a string (up to the first NUL).
pub fn reg_string(data: &[u8]) -> String {
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Reads a string value; `None` if the key or value is absent.
pub fn read_string(path: &str, view: View, name: &str) -> BResult<Option<String>> {
    let Some(k) = Key::open(path, view, false)? else {
        return Ok(None);
    };
    Ok(k.get(name)?.map(|(_, d)| reg_string(&d)))
}

/// Reads a `REG_DWORD`; `None` if absent or of another type.
pub fn read_dword(path: &str, view: View, name: &str) -> BResult<Option<u32>> {
    let Some(k) = Key::open(path, view, false)? else {
        return Ok(None);
    };
    Ok(k.get(name)?.and_then(|(ty, d)| {
        (ty == 4 && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }))
}
