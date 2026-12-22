//! Small registry helpers shared by the startup, apps and services readers.
//!
//! Reads open with `KEY_READ` only. The single write helper
//! ([`Key::create_for_write`]) exists for the per-user `StartupApproved`
//! value and is never reached in tests.

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, FILETIME, WIN32_ERROR};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{
    HKEY, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_OPEN_CREATE_OPTIONS,
    REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

/// NUL-terminated UTF-16.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to the first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// An open registry key, closed on drop.
pub(crate) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// View flags for `open`.
pub(crate) const WOW64_32: u32 = 0x0200;
pub(crate) const WOW64_64: u32 = 0x0100;

impl Key {
    /// Opens `path` under `root` read-only. `wow` is 0, `WOW64_32` or `WOW64_64`.
    pub(crate) fn open(root: HKEY, path: &str, wow: u32) -> Result<Key, WIN32_ERROR> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: `p` is a valid NUL-terminated string that outlives the call
        // and `k` is a valid out pointer.
        let r = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(p.as_ptr()),
                None,
                REG_SAM_FLAGS(KEY_READ.0 | wow),
                &mut k,
            )
        };
        if r == ERROR_SUCCESS {
            Ok(Key(k))
        } else {
            Err(r)
        }
    }

    /// Opens (creating if needed) `path` under `root` with only the right to
    /// set values. Used for the per-user `StartupApproved` write; never run
    /// in tests.
    pub(crate) fn create_for_write(root: HKEY, path: &str) -> Result<Key, WIN32_ERROR> {
        let p = wide(path);
        let mut k = HKEY::default();
        // SAFETY: valid NUL-terminated string and out pointer; no security
        // attributes and no disposition are requested.
        let r = unsafe {
            RegCreateKeyExW(
                root,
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
            Err(r)
        }
    }

    /// Names of the subkeys.
    pub(crate) fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: `buf`/`len` describe a valid writable buffer.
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

    /// (name, type, data) of every value.
    pub(crate) fn values(&self) -> Vec<(String, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut name = vec![0u16; 16384];
            let mut nlen = name.len() as u32;
            let mut ty = 0u32;
            let mut dlen = 0u32;
            // SAFETY: valid buffers; the first call only asks for the size.
            let r = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut nlen,
                    None,
                    Some(&mut ty),
                    None,
                    Some(&mut dlen),
                )
            };
            if r != ERROR_SUCCESS && r != ERROR_MORE_DATA {
                break;
            }
            let mut data = vec![0u8; dlen as usize];
            let mut nlen2 = name.len() as u32;
            let mut dlen2 = dlen;
            // SAFETY: `data` is `dlen` bytes; `name` is large enough.
            let r2 = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut nlen2,
                    None,
                    Some(&mut ty),
                    Some(data.as_mut_ptr()),
                    Some(&mut dlen2),
                )
            };
            if r2 == ERROR_SUCCESS {
                data.truncate(dlen2 as usize);
                out.push((String::from_utf16_lossy(&name[..nlen2 as usize]), ty, data));
            }
            i += 1;
        }
        out
    }

    /// Raw value: (type, bytes).
    pub(crate) fn get(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        // SAFETY: `n` is NUL-terminated; first call asks only for the size.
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
        // SAFETY: `data` is `len` bytes.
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
        Some((ty.0, data))
    }

    pub(crate) fn get_dword(&self, name: &str) -> Option<u32> {
        let (t, d) = self.get(name)?;
        (t == REG_DWORD.0 && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// A `REG_SZ` or `REG_EXPAND_SZ` value as text (not expanded).
    pub(crate) fn get_string(&self, name: &str) -> Option<String> {
        let (t, d) = self.get(name)?;
        if t != REG_SZ.0 && t != REG_EXPAND_SZ.0 {
            return None;
        }
        Some(from_wide(&bytes_to_u16(&d)))
    }

    /// A `REG_BINARY` value.
    pub(crate) fn get_binary(&self, name: &str) -> Option<Vec<u8>> {
        let (t, d) = self.get(name)?;
        (t == REG_BINARY.0).then_some(d)
    }

    /// The key's last write time as a FILETIME tick count.
    pub(crate) fn last_write(&self) -> Option<u64> {
        let mut ft = FILETIME::default();
        // SAFETY: only the last-write out parameter is requested.
        let r = unsafe {
            RegQueryInfoKeyW(
                self.0,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&mut ft),
            )
        };
        (r == ERROR_SUCCESS)
            .then(|| (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime))
    }

    /// Writes a `REG_BINARY` value. Only for keys from `create_for_write`.
    pub(crate) fn set_binary(&self, name: &str, data: &[u8]) -> Result<(), WIN32_ERROR> {
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated and `data` is a valid slice.
        let r = unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_BINARY, Some(data)) };
        if r == ERROR_SUCCESS { Ok(()) } else { Err(r) }
    }

    /// Deletes a value. Only for keys from `create_for_write`.
    pub(crate) fn delete_value(&self, name: &str) -> Result<(), WIN32_ERROR> {
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated.
        let r = unsafe { RegDeleteValueW(self.0, PCWSTR(n.as_ptr())) };
        // Deleting a value that is not there is the state we want.
        if r == ERROR_SUCCESS || r.0 == 2 {
            Ok(())
        } else {
            Err(r)
        }
    }
}

fn bytes_to_u16(d: &[u8]) -> Vec<u16> {
    d.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

/// Expands `%VAR%` references in `s` with `ExpandEnvironmentStringsW`.
pub(crate) fn expand_env(s: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    if !s.contains('%') {
        return s.to_string();
    }
    let w = wide(s);
    let mut buf = vec![0u16; 32768];
    // SAFETY: `w` is NUL-terminated and `buf` is a valid writable buffer.
    let n = unsafe { ExpandEnvironmentStringsW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        s.to_string()
    } else {
        from_wide(&buf[..n])
    }
}

/// Keeps COM initialised for the duration of a call on a worker thread.
pub(crate) struct ComGuard(bool);

impl ComGuard {
    pub(crate) fn new() -> ComGuard {
        // SAFETY: plain COM initialisation of the calling thread. A thread
        // already in a different apartment returns an error; COM is then
        // usable as it is and must not be uninitialised by us.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
}
