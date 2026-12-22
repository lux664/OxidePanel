//! Local accounts, read-only, through the NetApi.

use crate::Error;
use crate::personal::accounts::{Account, AccountsRead, CurrentUser, sort_accounts};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::NetworkManagement::NetManagement::{
    LOCALGROUP_MEMBERS_INFO_3, MAX_PREFERRED_LENGTH, NERR_Success, NetApiBufferFree,
    NetLocalGroupGetMembers, NetUserEnum, USER_INFO_20,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::core::{PCWSTR, PWSTR};

const UF_ACCOUNTDISABLE: u32 = 0x2;
const UF_LOCKOUT: u32 = 0x10;

/// Reads the real local accounts. Cheap to clone.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAccounts;

fn net_err(context: &'static str, code: u32) -> Error {
    Error::new(context, format!("NetApi error {code}"))
}

/// The user names (without the domain) in the local Administrators group.
fn admin_names() -> Vec<String> {
    let group: Vec<u16> = "Administrators".encode_utf16().chain([0]).collect();
    let mut buf: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total) = (0u32, 0u32);
    // SAFETY: valid NUL-terminated group name and out pointers; the buffer
    // is freed below.
    let r = unsafe {
        NetLocalGroupGetMembers(
            PCWSTR::null(),
            PCWSTR(group.as_ptr()),
            3,
            &mut buf,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
            None,
        )
    };
    let mut out = Vec::new();
    if r == NERR_Success && !buf.is_null() {
        // SAFETY: on success `buf` holds `read` LOCALGROUP_MEMBERS_INFO_3.
        let items = unsafe {
            std::slice::from_raw_parts(buf as *const LOCALGROUP_MEMBERS_INFO_3, read as usize)
        };
        for it in items {
            // SAFETY: the name is a NUL-terminated string inside the buffer.
            let full = unsafe { it.lgrmi3_domainandname.to_string() }.unwrap_or_default();
            out.push(full.rsplit('\\').next().unwrap_or("").to_lowercase());
        }
    }
    if !buf.is_null() {
        // SAFETY: allocated by NetLocalGroupGetMembers.
        unsafe {
            let _ = NetApiBufferFree(Some(buf as *const _));
        }
    }
    out
}

fn user_name() -> String {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` and `len` describe a valid writable buffer.
    let ok = unsafe { GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len) };
    if ok.is_ok() && len > 0 {
        String::from_utf16_lossy(&buf[..(len as usize - 1).min(buf.len())])
    } else {
        String::new()
    }
}

fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: opens our own process token for query and closes it below.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

impl AccountsRead for SystemAccounts {
    fn list(&self) -> Result<Vec<Account>, Error> {
        let admins = admin_names();
        let me = user_name().to_lowercase();
        let mut buf: *mut u8 = std::ptr::null_mut();
        let (mut read, mut total) = (0u32, 0u32);
        // SAFETY: valid out pointers; the buffer is freed below.
        let r = unsafe {
            NetUserEnum(
                PCWSTR::null(),
                20,
                Default::default(),
                &mut buf,
                MAX_PREFERRED_LENGTH,
                &mut read,
                &mut total,
                None,
            )
        };
        if r != NERR_Success {
            return Err(net_err("list local accounts", r));
        }
        let mut out = Vec::new();
        // SAFETY: on success `buf` holds `read` USER_INFO_20 entries whose
        // strings live in the same buffer.
        unsafe {
            let items = std::slice::from_raw_parts(buf as *const USER_INFO_20, read as usize);
            for u in items {
                let name = u.usri20_name.to_string().unwrap_or_default();
                let full = u.usri20_full_name.to_string().unwrap_or_default();
                let flags = u.usri20_flags.0;
                let lower = name.to_lowercase();
                out.push(Account {
                    is_admin: admins.contains(&lower),
                    is_current: lower == me,
                    name,
                    full_name: full,
                    enabled: flags & UF_ACCOUNTDISABLE == 0,
                    locked_out: flags & UF_LOCKOUT != 0,
                    built_in: u.usri20_user_id < 1000,
                });
            }
            let _ = NetApiBufferFree(Some(buf as *const _));
        }
        sort_accounts(&mut out);
        Ok(out)
    }

    fn current(&self) -> Result<CurrentUser, Error> {
        let name = user_name();
        let is_admin = admin_names().contains(&name.to_lowercase());
        Ok(CurrentUser {
            name,
            elevated: is_elevated(),
            is_admin,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only; asserts shape only, never names.
    #[test]
    fn live_list_reads() {
        let a = SystemAccounts;
        let list = a.list().expect("accounts");
        assert!(!list.is_empty());
        let me = a.current().expect("current");
        assert!(!me.name.is_empty());
        assert!(list.iter().any(|x| x.is_current));
    }
}
