//! The real [`Os`]: reads, and the two process starts. Written for review;
//! no test calls the starts (tests use the fake in `decide.rs`), and no
//! development session runs this program.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Diagnostics::Debug::{
    DebugActiveProcessStop, DebugSetProcessKillOnExit,
};
use windows::Win32::System::Environment::GetCommandLineW;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DEBUG_ONLY_THIS_PROCESS, DEBUG_PROCESS,
    GetCurrentProcess, OpenProcessToken, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::decide::{HOPS_VAR, Os};
use crate::route::VERB_ARGS;

/// The per-user `.cpl` verb Switch A writes (op-app `redirect::cpl`).
const VERB_KEY: &str = r"Software\Classes\cplfile\shell\cplopen\command";
/// This program's file name.
const STUB_FILE: &str = "oxide-redirect.exe";

/// A handle closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this program opened, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// This program's whole command line, as Windows gave it.
pub fn command_line() -> String {
    // SAFETY: returns a pointer to the process's own NUL-terminated command
    // line, valid for the process lifetime; read only.
    let p = unsafe { GetCommandLineW() };
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is non-null and NUL-terminated (above).
    String::from_utf16_lossy(unsafe { p.as_wide() })
}

/// The real system.
pub struct RealOs;

impl Os for RealOs {
    fn system_dir(&self) -> Option<String> {
        let mut buf = [0u16; 260];
        // SAFETY: valid buffer; returns the length, or 0 on failure.
        let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        (n > 0 && n < buf.len()).then(|| {
            String::from_utf16_lossy(&buf[..n])
                .trim_end_matches('\\')
                .to_owned()
        })
    }

    fn own_dir(&self) -> Option<PathBuf> {
        let mut buf = vec![0u16; 32_768];
        // SAFETY: valid buffer; NULL is this process's module.
        let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        let exe = PathBuf::from(OsString::from_wide(&buf[..n]));
        // The final path of this file (long names), whatever spelling
        // started it; then without the `\\?\` prefix.
        let canonical = std::fs::canonicalize(exe).ok()?;
        let text = canonical.to_str()?;
        let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
        if plain.starts_with(r"UNC\") {
            return None;
        }
        Path::new(plain).parent().map(Path::to_path_buf)
    }

    fn opted_in(&self, own_dir: &Path) -> bool {
        let expected = format!("\"{}\"{VERB_ARGS}", own_dir.join(STUB_FILE).display());
        let key = wide(VERB_KEY);
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: constant key path, the default value, REG_SZ only, into a
        // buffer whose size in bytes is passed; read only.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR::null(),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if r != ERROR_SUCCESS {
            return false;
        }
        let units = (bytes as usize / 2).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..units]);
        text.trim_end_matches('\0').eq_ignore_ascii_case(&expected)
    }

    fn elevated(&self) -> Option<bool> {
        let mut token = HANDLE::default();
        // SAFETY: this process's own pseudo-handle; query access only;
        // valid out pointer.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
        let token = Owned(token);
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        // SAFETY: open token; a TOKEN_ELEVATION buffer and its size.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                Some((&mut e as *mut TOKEN_ELEVATION).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        }
        .ok()?;
        Some(e.TokenIsElevated != 0)
    }

    fn hops_var(&self) -> Option<String> {
        std::env::var_os(HOPS_VAR).map(|v| v.to_string_lossy().into_owned())
    }

    fn start_app(&self, exe: &Path, args: &[&'static str]) -> Result<(), u32> {
        // The arguments are the route table's plain words: no quoting needed
        // (route tests check), and nothing from the input.
        let mut line = format!("\"{}\"", exe.display());
        for a in args {
            line.push(' ');
            line.push_str(a);
        }
        start(exe, &line, PROCESS_CREATION_FLAGS(0), None, false)
    }

    fn start_control(&self, exe: &Path, command_line: &str, hops: u32) -> Result<(), u32> {
        let env = environment_with_hops(hops);
        start(
            exe,
            command_line,
            // Both debug flags (a documented combination: this process
            // only): whichever of the two Windows tests for the IFEO
            // exemption, it is set.
            DEBUG_PROCESS | DEBUG_ONLY_THIS_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            Some(&env),
            true,
        )
    }
}

/// This process's environment with [`HOPS_VAR`] set to `hops`, as a
/// `CREATE_UNICODE_ENVIRONMENT` block sorted by name ignoring case.
pub fn environment_with_hops(hops: u32) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(HOPS_VAR))
        .collect();
    vars.push((HOPS_VAR.into(), hops.to_string().into()));
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// `CreateProcessW` of `exe` by full path (no search), handles not
/// inherited, in `exe`'s own folder (the system folder for Control Panel,
/// OxidePanel's for OxidePanel), never the caller's working folder. With `detach`, the process was created as a debuggee: this
/// program stops debugging it at once, and never kills it.
fn start(
    exe: &Path,
    line: &str,
    flags: PROCESS_CREATION_FLAGS,
    env: Option<&[u16]>,
    detach: bool,
) -> Result<(), u32> {
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut line_w = wide(line);
    let dir_w: Option<Vec<u16>> = exe
        .parent()
        .map(|d| d.as_os_str().encode_wide().chain(Some(0)).collect());
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: NUL-terminated program path and a writable NUL-terminated
    // command line that outlive the call; `env` is a double-NUL-terminated
    // UTF-16 block (CREATE_UNICODE_ENVIRONMENT is set whenever it is
    // given); valid startup and process information structures.
    let started = unsafe {
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(line_w.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            env.map(|e| e.as_ptr().cast()),
            dir_w
                .as_ref()
                .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
    };
    if let Err(e) = started {
        return Err((e.code().0 & 0xFFFF) as u32);
    }
    if detach {
        // SAFETY: this thread created the debuggee just now; neither call
        // takes a pointer. Leaving it running is the point: kill-on-exit off
        // first, so even a failed stop never ends it when this program exits.
        unsafe {
            let _ = DebugSetProcessKillOnExit(false);
            let _ = DebugActiveProcessStop(pi.dwProcessId);
        }
    }
    // SAFETY: both handles were returned by CreateProcessW above and are
    // closed once.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read only: the block replaces any inherited count and is sorted.
    #[test]
    fn the_environment_block_carries_one_count() {
        let block = environment_with_hops(3);
        assert_eq!(block[block.len() - 2..], [0, 0]);
        let text = String::from_utf16(&block[..block.len() - 1]).unwrap();
        let entries: Vec<&str> = text.split_terminator('\0').collect();
        let ours: Vec<&&str> = entries
            .iter()
            .filter(|e| e.to_ascii_uppercase().starts_with(&format!("{HOPS_VAR}=")))
            .collect();
        assert_eq!(ours, [&format!("{HOPS_VAR}=3").as_str()]);
        let names: Vec<String> = entries
            .iter()
            .map(|e| e.split('=').next().unwrap().to_uppercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    /// Read only, live: the system folder and this test binary's folder.
    #[test]
    fn live_reads() {
        let sys = RealOs.system_dir().unwrap();
        assert!(Path::new(&sys).join("control.exe").is_file());
        let own = RealOs.own_dir().unwrap();
        assert!(own.is_dir());
        assert!(!own.to_string_lossy().starts_with(r"\\"));
        // No verb points at the test binary's folder.
        assert!(!RealOs.opted_in(&own));
        assert!(RealOs.elevated().is_some());
    }
}
