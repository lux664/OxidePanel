//! The registry-backed environment.
//!
//! - User variables: `HKCU\Environment`.
//! - System variables: `HKLM\SYSTEM\CurrentControlSet\Control\Session
//!   Manager\Environment`, **read only** here.
//!
//! Reads are safe to run live. The **write code in this file is reviewed
//! but never run on the development PC** (tests use [`super::FakeEnvironment`]).
//! Machine writes contain no Win32 code at all: they answer
//! [`EnvError::ReadOnly`].

use super::{
    EnvError, EnvKind, EnvRead, EnvScope, EnvVar, EnvWrite, StoredValue, validate_name,
    validate_value,
};
use crate::Error;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LPARAM, WPARAM,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
    RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{PCWSTR, PWSTR};

const USER_KEY: &str = "Environment";
const MACHINE_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// The real environment: registry reads, user-scope writes, the broadcast.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemEnvironment;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn root_and_path(scope: EnvScope) -> (HKEY, &'static str) {
    match scope {
        EnvScope::User => (HKEY_CURRENT_USER, USER_KEY),
        EnvScope::Machine => (HKEY_LOCAL_MACHINE, MACHINE_KEY),
    }
}

/// An open key, closed on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from RegOpenKeyExW and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open(
    scope: EnvScope,
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Result<Key, u32> {
    let (root, path) = root_and_path(scope);
    let p = wide(path);
    let mut k = HKEY::default();
    // SAFETY: `p` is NUL-terminated and outlives the call; `k` is a valid out pointer.
    let r = unsafe { RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, access, &mut k) };
    if r == ERROR_SUCCESS {
        Ok(Key(k))
    } else {
        Err(r.0)
    }
}

/// Every string value of `scope` with its exact bytes, in registry order.
fn read_all(scope: EnvScope) -> Result<Vec<StoredValue>, Error> {
    let key = open(scope, KEY_READ)
        .map_err(|c| Error::new("open the environment key", format!("error {c}")))?;
    let mut out = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name = vec![0u16; 16_384];
        let mut name_len = name.len() as u32;
        let mut ty = 0u32;
        let mut size = 0u32;
        // First call: learn the type and the data size.
        // SAFETY: all out pointers are valid for the call; `name` has `name_len` units.
        let r = unsafe {
            RegEnumValueW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                None,
                Some(&mut size),
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return Err(Error::new(
                "read environment variables",
                format!("error {}", r.0),
            ));
        }
        index += 1;
        if ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0 {
            continue;
        }
        let mut data = vec![0u8; size as usize];
        let mut name_len = name.len() as u32;
        let mut size2 = size;
        // SAFETY: `data` has `size` bytes; the other pointers are valid.
        let r = unsafe {
            RegEnumValueW(
                key.0,
                index - 1,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data.as_mut_ptr()),
                Some(&mut size2),
            )
        };
        if r != ERROR_SUCCESS {
            continue;
        }
        data.truncate(size2 as usize);
        out.push(StoredValue {
            name: String::from_utf16_lossy(&name[..name_len as usize]),
            reg_type: ty,
            data,
        });
    }
    Ok(out)
}

impl EnvRead for SystemEnvironment {
    fn list(&self, scope: EnvScope) -> Result<Vec<EnvVar>, Error> {
        Ok(read_all(scope)?
            .iter()
            .filter_map(StoredValue::to_var)
            .collect())
    }

    fn stored(&self, scope: EnvScope) -> Result<Vec<StoredValue>, Error> {
        read_all(scope)
    }

    fn expand(&self, value: &str) -> String {
        let src = wide(value);
        // SAFETY: `src` is NUL-terminated; a None buffer asks for the size.
        let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), None) };
        if needed == 0 {
            return value.to_string();
        }
        let mut buf = vec![0u16; needed as usize];
        // SAFETY: `buf` has `needed` units, as the first call asked for.
        let n = unsafe { ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) };
        if n == 0 || n as usize > buf.len() {
            return value.to_string();
        }
        String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
    }

    fn dir_exists(&self, path: &str) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_dir())
    }
}

fn denied_or_os(context: &'static str, code: u32) -> EnvError {
    if code == ERROR_ACCESS_DENIED.0 {
        EnvError::AccessDenied(context.into())
    } else {
        EnvError::Os(Error::new(context, format!("error {code}")))
    }
}

impl EnvWrite for SystemEnvironment {
    fn set(&self, scope: EnvScope, name: &str, value: &str, kind: EnvKind) -> Result<(), EnvError> {
        validate_name(name)?;
        validate_value(value)?;
        if scope == EnvScope::Machine {
            return Err(EnvError::ReadOnly);
        }
        // The key is opened, never created: `HKCU\Environment` always exists.
        let key =
            open(scope, KEY_SET_VALUE).map_err(|c| denied_or_os("open your environment", c))?;
        let n = wide(name);
        let bytes: Vec<u8> = wide(value).iter().flat_map(|u| u.to_le_bytes()).collect();
        let ty = match kind {
            EnvKind::Sz => REG_SZ,
            EnvKind::ExpandSz => REG_EXPAND_SZ,
        };
        // SAFETY: `n` is NUL-terminated; `bytes` holds the UTF-16 value with its NUL.
        let r = unsafe { RegSetValueExW(key.0, PCWSTR(n.as_ptr()), None, ty, Some(&bytes)) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(denied_or_os("save the variable", r.0))
        }
    }

    fn remove(&self, scope: EnvScope, name: &str) -> Result<(), EnvError> {
        validate_name(name)?;
        if scope == EnvScope::Machine {
            return Err(EnvError::ReadOnly);
        }
        let key =
            open(scope, KEY_SET_VALUE).map_err(|c| denied_or_os("open your environment", c))?;
        let n = wide(name);
        // SAFETY: `n` is NUL-terminated and outlives the call.
        let r = unsafe { RegDeleteValueW(key.0, PCWSTR(n.as_ptr())) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else if r == ERROR_FILE_NOT_FOUND {
            Err(EnvError::NotFound(format!("{name} does not exist")))
        } else {
            Err(denied_or_os("delete the variable", r.0))
        }
    }

    fn broadcast_change(&self) -> Result<(), Error> {
        let param = wide("Environment");
        let mut result = 0usize;
        // SAFETY: `param` is NUL-terminated and outlives the call (the call is
        // synchronous); `result` is a valid out pointer. WM_SETTINGCHANGE with
        // a string lParam is the documented way to announce an environment change.
        let r = unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(param.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                5_000,
                Some(&mut result),
            )
        };
        if r.0 == 0 {
            Err(Error::new(
                "tell running programs about the change",
                "a window did not answer in time",
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only: lists this PC's variables (names are never printed).
    #[test]
    fn real_reads_list_something_and_keep_types() {
        let e = SystemEnvironment;
        let user = e.list(EnvScope::User).expect("user environment");
        let machine = e.list(EnvScope::Machine).expect("system environment");
        assert!(machine.iter().any(|v| v.name.eq_ignore_ascii_case("Path")));
        assert!(user.iter().all(|v| !v.name.is_empty()));
    }

    #[test]
    fn expand_resolves_known_variables() {
        let e = SystemEnvironment;
        let out = e.expand("%SystemRoot%\\x");
        assert!(!out.contains('%') && out.ends_with("\\x"), "{out}");
        assert_eq!(e.expand("no variables"), "no variables");
    }

    #[test]
    fn machine_writes_never_touch_the_registry() {
        let e = SystemEnvironment;
        assert!(matches!(
            e.set(EnvScope::Machine, "X", "1", EnvKind::Sz),
            Err(EnvError::ReadOnly)
        ));
        assert!(matches!(
            e.remove(EnvScope::Machine, "X"),
            Err(EnvError::ReadOnly)
        ));
    }
}
