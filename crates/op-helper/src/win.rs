//! Server-side Win32: the pipe's security descriptor and creation flags,
//! the UI process and token checks, and process hardening. Lifted from
//! `research-probes/pipe-prototype/src/win.rs`, minus its probe-only parts.
//! Nothing here writes system state.

use std::ffi::c_void;
use std::path::PathBuf;

use op_proto::win::{Owned, last_error, sid_to_string, token_info, wide, win32_code};
use windows::Win32::Foundation::{HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSidSubAuthority, GetSidSubAuthorityCount,
    LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TOKEN_STATISTICS, TOKEN_USER, TokenElevation, TokenImpersonationLevel, TokenIntegrityLevel,
    TokenSessionId, TokenStatistics, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_PROCESS_INFO_EXW, WTSEnumerateProcessesExW, WTSFreeMemoryExW,
    WTSTypeProcessInfoLevel1,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR};

const PROCESS_SYNCHRONIZE: PROCESS_ACCESS_RIGHTS = PROCESS_ACCESS_RIGHTS(0x0010_0000);

/// What the client may do to the pipe and what it asks for: read plus
/// `FILE_WRITE_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES`. Deliberately not
/// `FILE_GENERIC_WRITE`, whose `FILE_APPEND_DATA` is, on a pipe,
/// `FILE_CREATE_PIPE_INSTANCE` (2.3).
pub const CLIENT_ACCESS_MASK: u32 = 0x0012_019B;

/// `SECURITY_MANDATORY_MEDIUM_RID`.
pub const MEDIUM_RID: u32 = 0x2000;

/// `SecurityIdentification`.
pub const IDENTIFICATION_LEVEL: i32 = 1;

/// Makes BUILTIN\Administrators the owner of `file`, a file this helper
/// just created (opened with `WRITE_OWNER`). An elevated administrator's
/// token may set that group as owner. **Real write**: called only by the
/// running helper on its own new journal files, never in tests.
pub fn own_by_administrators(file: &std::fs::File) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Security::Authorization::{SE_FILE_OBJECT, SetSecurityInfo};
    use windows::Win32::Security::{CreateWellKnownSid, WinBuiltinAdministratorsSid};
    // SECURITY_MAX_SID_SIZE; u32s keep the SID aligned.
    let mut sid = [0u32; 17];
    let mut size = std::mem::size_of_val(&sid) as u32;
    let psid = PSID(sid.as_mut_ptr().cast());
    // SAFETY: `psid` points to `size` writable bytes.
    unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(psid), &mut size) }
        .map_err(|e| format!("error {}", win32_code(&e)))?;
    // SAFETY: a valid file handle owned by `file`; `psid` is a valid SID
    // that outlives the call.
    let r = unsafe {
        SetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(psid),
            None,
            None,
            None,
        )
    };
    if r.0 != 0 {
        return Err(format!("error {}", r.0));
    }
    Ok(())
}

/// First statement of the helper's `main` (6.1): load DLLs from System32
/// only, never from the helper's directory or the current directory.
pub fn harden_dll_search() {
    // SAFETY: process-wide setting; no pointers involved.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

/// True if this process's token is elevated. Fails closed to `false`.
pub fn is_elevated() -> bool {
    let mut tok = HANDLE::default();
    // SAFETY: own process token, queried and closed.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let tok = Owned(tok);
        token_info(tok.0, TokenElevation)
            .is_some_and(|b| (*(b.as_ptr() as *const TOKEN_ELEVATION)).TokenIsElevated != 0)
    }
}

/// Parses a SID string and returns its canonical form, but only for account
/// SIDs (`S-1-5-21-…`, Entra ID `S-1-12-1-…`). The descriptor is built only
/// from this re-serialised form, never from command-line text, so a value
/// like `S-1-5-21-1)(A;;GA;;;WD` cannot inject an ACE (1.3).
pub fn canonical_user_sid(s: &str) -> Option<String> {
    if s.is_empty()
        || s.len() > 184
        || !s
            .bytes()
            .all(|c| c.is_ascii_digit() || c == b'-' || c == b'S')
    {
        return None;
    }
    let w = wide(s);
    let mut psid = PSID::default();
    // SAFETY: `w` is NUL-terminated; the SID is freed with LocalFree.
    unsafe {
        ConvertStringSidToSidW(PCWSTR(w.as_ptr()), &mut psid).ok()?;
        let out = sid_to_string(psid);
        LocalFree(Some(HLOCAL(psid.0)));
        let out = out?;
        (out.starts_with("S-1-5-21-") || out.starts_with("S-1-12-1-")).then_some(out)
    }
}

/// The production descriptor (2.3) for the UI user's canonical SID:
/// `D:P(D;;GA;;;NU)(A;;0x12019b;;;<sid>)S:(ML;;NW;;;ME)`.
pub fn production_sddl(ui_sid: &str) -> String {
    format!("D:P(D;;GA;;;NU)(A;;{CLIENT_ACCESS_MASK:#010x};;;{ui_sid})S:(ML;;NW;;;ME)")
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    fn from_sddl(sddl: &str) -> Result<Self, u32> {
        let w = wide(sddl);
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `w` is NUL-terminated; freed in Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(w.as_ptr()),
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
            .map_err(|e| win32_code(&e))?;
        }
        Ok(Self(psd))
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the SDDL conversion with LocalAlloc.
        unsafe {
            LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// Creates the one server instance (2.4): duplex, overlapped,
/// `FILE_FLAG_FIRST_PIPE_INSTANCE`, byte mode, `PIPE_REJECT_REMOTE_CLIENTS`,
/// one instance, 64 KiB buffers, the production descriptor, non-inheritable.
/// Any failure means "the name is taken": the caller exits and never retries
/// without the flag.
pub fn create_server_pipe(name: &str, ui_sid: &str) -> Result<Owned, u32> {
    let sd = SecurityDescriptor::from_sddl(&production_sddl(ui_sid))?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0.0,
        bInheritHandle: false.into(),
    };
    let w = wide(name);
    // SAFETY: `w`, `sa` and the descriptor outlive the call.
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(w.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 * 1024,
            64 * 1024,
            0,
            Some(&sa),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    Ok(Owned(h))
}

/// Owner, DACL and label of a kernel object as SDDL (tests read the pipe's
/// descriptor back with this).
pub fn object_sddl(h: HANDLE) -> Result<String, u32> {
    let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle; both allocations are freed with LocalFree.
    unsafe {
        let r = GetSecurityInfo(
            h,
            SE_KERNEL_OBJECT,
            info,
            None,
            None,
            None,
            None,
            Some(&mut psd),
        );
        if r.0 != 0 {
            return Err(r.0);
        }
        let mut s = PWSTR::null();
        let conv = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            psd,
            SDDL_REVISION_1,
            info,
            &mut s,
            None,
        );
        LocalFree(Some(HLOCAL(psd.0)));
        conv.map_err(|e| win32_code(&e))?;
        let out = s.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(s.0 as *mut c_void)));
        Ok(out)
    }
}

/// Blocks until `process` exits; false if the wait itself failed.
pub fn wait_for_exit(process: &Owned) -> bool {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    // SAFETY: a valid, owned process handle opened with SYNCHRONIZE.
    unsafe { WaitForSingleObject(process.raw(), INFINITE) == WAIT_OBJECT_0 }
}

/// Opens the UI process for waiting and querying (2.6, step 0).
pub fn open_process_for_watch(pid: u32) -> Result<Owned, u32> {
    // SAFETY: plain open; the handle is owned.
    unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .map(Owned)
    .map_err(|e| win32_code(&e))
}

/// Full Win32 image path of a process.
pub fn process_image(h: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer is valid for `len` units.
    unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
    }
    use std::os::windows::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &buf[..len as usize],
    )))
}

/// Executable name of `pid` from the terminal-services process list: the
/// weaker fallback of 5.4, used only when the UI process cannot be opened.
/// A name proves nothing on its own.
pub fn process_name_by_wts(pid: u32) -> Option<String> {
    let mut level = 1u32;
    let mut info = PWSTR::null();
    let mut count = 0u32;
    // SAFETY: the array is freed with WTSFreeMemoryExW; entries are read
    // only within `count`.
    unsafe {
        WTSEnumerateProcessesExW(None, &mut level, u32::MAX, &mut info, &mut count).ok()?;
        let arr = std::slice::from_raw_parts(info.0 as *const WTS_PROCESS_INFO_EXW, count as usize);
        let name = arr
            .iter()
            .find(|p| p.ProcessId == pid)
            .and_then(|p| p.pProcessName.to_string().ok());
        let _ = WTSFreeMemoryExW(WTSTypeProcessInfoLevel1, info.0 as *const c_void, count);
        name
    }
}

/// Terminal-services session of a process.
pub fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0;
    // SAFETY: valid out pointer.
    unsafe { ProcessIdToSessionId(pid, &mut s) }.ok()?;
    Some(s)
}

/// Kernel-sourced facts about the connected client (2.6, step 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    /// 0 anonymous, 1 identification, 2 impersonation, 3 delegation.
    pub impersonation_level: i32,
    pub user_sid: String,
    pub integrity_rid: u32,
    pub logon_luid: u64,
    pub session_id: u32,
    pub elevated: bool,
}

/// Impersonates the client just long enough to open its token, then
/// reverts; aborts the process if reverting fails. Must be called after at
/// least one read from the pipe (impersonation uses the security context of
/// the last message read).
pub fn client_identity(pipe: HANDLE) -> Result<ClientIdentity, u32> {
    let mut tok = HANDLE::default();
    // SAFETY: impersonation is undone before any other work on this thread.
    unsafe {
        ImpersonateNamedPipeClient(pipe).map_err(|e| win32_code(&e))?;
        // OpenAsSelf: an Identification-level token cannot be used for the
        // access check on the thread object itself.
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok);
        if RevertToSelf().is_err() {
            // Never continue running as someone else.
            std::process::abort();
        }
        opened.map_err(|e| win32_code(&e))?;
    }
    let tok = Owned(tok);
    // SAFETY: `tok` is a token opened for query; every buffer is sized by
    // the API and read as the documented structure.
    unsafe {
        let get = |c| token_info(tok.0, c).ok_or_else(last_error);
        let lvl = get(TokenImpersonationLevel)?;
        let impersonation_level = *(lvl.as_ptr() as *const i32);
        let user = get(TokenUser)?;
        let user_sid =
            sid_to_string((*(user.as_ptr() as *const TOKEN_USER)).User.Sid).unwrap_or_default();
        let il = get(TokenIntegrityLevel)?;
        let label = &*(il.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let n = *GetSidSubAuthorityCount(label.Label.Sid);
        let integrity_rid = if n == 0 {
            0
        } else {
            *GetSidSubAuthority(label.Label.Sid, u32::from(n - 1))
        };
        let st = get(TokenStatistics)?;
        let st = &*(st.as_ptr() as *const TOKEN_STATISTICS);
        let logon_luid = (u64::from(st.AuthenticationId.HighPart as u32) << 32)
            | u64::from(st.AuthenticationId.LowPart);
        let sess = get(TokenSessionId)?;
        let el = get(TokenElevation)?;
        Ok(ClientIdentity {
            impersonation_level,
            user_sid,
            integrity_rid,
            logon_luid,
            session_id: *(sess.as_ptr() as *const u32),
            elevated: (*(el.as_ptr() as *const TOKEN_ELEVATION)).TokenIsElevated != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_canonicalisation_refuses_injection() {
        let own = op_proto::win::current_user_sid().unwrap();
        assert_eq!(canonical_user_sid(&own).as_deref(), Some(own.as_str()));
        for bad in [
            "",
            "S-1-5-18",     // SYSTEM: not an account SID
            "S-1-5-32-544", // Administrators
            "S-1-1-0",      // Everyone
            "S-1-5-21-1)(A;;GA;;;WD",
            "S-1-5-21-x",
            "s-1-5-21-1-2-3-1001",
        ] {
            assert_eq!(canonical_user_sid(bad), None, "{bad}");
        }
    }

    #[test]
    fn sddl_shape() {
        assert_eq!(
            production_sddl("S-1-5-21-1-2-3-1001"),
            "D:P(D;;GA;;;NU)(A;;0x0012019b;;;S-1-5-21-1-2-3-1001)S:(ML;;NW;;;ME)"
        );
    }

    #[test]
    fn own_process_facts() {
        let h = open_process_for_watch(std::process::id()).unwrap();
        let img = process_image(h.0).unwrap();
        assert_eq!(img, std::env::current_exe().unwrap());
        assert!(session_of(std::process::id()).is_some());
        let name = process_name_by_wts(std::process::id()).unwrap();
        assert!(
            img.file_name()
                .unwrap()
                .to_string_lossy()
                .eq_ignore_ascii_case(&name),
            "{name}"
        );
        // Tests never run elevated.
        assert!(!is_elevated());
    }
}
