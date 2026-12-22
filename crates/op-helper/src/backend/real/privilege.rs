//! Enabling one token privilege around one call.
//!
//! An administrator's token holds `SeCreatePagefilePrivilege`,
//! `SeSystemtimePrivilege` and `SeTimeZonePrivilege`, but disabled. The
//! calls that need them (reserving the hibernation file, setting the clock
//! or the time zone) fail with `ERROR_PRIVILEGE_NOT_HELD` unless the
//! privilege is enabled first. [`Enabled`] enables it and puts the previous
//! state back when dropped, so the helper never keeps a privilege on longer
//! than the one call.

use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCWSTR;

use crate::backend::{BResult, BackendError};

/// A privilege enabled on the process token until this is dropped.
pub struct Enabled {
    token: HANDLE,
    previous: TOKEN_PRIVILEGES,
}

impl Enabled {
    /// Enables `name` (one of the `SE_*_NAME` constants). Fails with
    /// `ERROR_NOT_ALL_ASSIGNED` (1300) if the token does not hold it.
    pub fn new(name: PCWSTR) -> BResult<Enabled> {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo-handle needs no closing; `token` is closed below
        // or by `Drop`.
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
        }
        .map_err(|e| super::os_err(&e))?;
        let close = |e: BackendError| {
            // SAFETY: opened above and not yet owned by an `Enabled`.
            let _ = unsafe { CloseHandle(token) };
            e
        };
        let mut luid = LUID::default();
        // SAFETY: `name` is a static NUL-terminated string; `luid` is valid.
        unsafe { LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) }
            .map_err(|e| close(super::os_err(&e)))?;
        let new = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let mut previous = TOKEN_PRIVILEGES::default();
        let mut len = 0u32;
        // SAFETY: both structures hold exactly one privilege and outlive the
        // call; the buffer length is the previous-state structure's size.
        unsafe {
            AdjustTokenPrivileges(
                token,
                false,
                Some(&new),
                size_of::<TOKEN_PRIVILEGES>() as u32,
                Some(&mut previous),
                Some(&mut len),
            )
        }
        .map_err(|e| close(super::os_err(&e)))?;
        // AdjustTokenPrivileges succeeds even when the token lacks the
        // privilege; only the last error says so.
        // SAFETY: no call in between.
        if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            return Err(close(BackendError::Os(ERROR_NOT_ALL_ASSIGNED.0)));
        }
        Ok(Enabled { token, previous })
    }
}

impl Drop for Enabled {
    fn drop(&mut self) {
        // SAFETY: restores what the enabling call reported (an empty list if
        // it was already enabled), then closes the token we opened.
        unsafe {
            let _ = AdjustTokenPrivileges(self.token, false, Some(&self.previous), 0, None, None);
            let _ = CloseHandle(self.token);
        }
    }
}
