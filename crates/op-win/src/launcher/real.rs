use super::{
    External, LaunchPlan, Launcher, Start, SystemDirs, child_environment, plan, start_of, validate,
};
use crate::Error;
use op_core::SettingTarget;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, ERROR_ELEVATION_REQUIRED};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

/// Opens targets through the shell, always with the `open` verb (never
/// `runas`). What is opened is worked out by [`plan`] from the compiled-in
/// tables only: `ms-settings:` URIs and protocol URLs go to
/// `ShellExecuteW("open", uri)`; Control Panel items and `.cpl` applets run
/// `%SystemRoot%\System32\control.exe` with an argument from the tables;
/// consoles and tools are resolved to an absolute path in the Windows folders.
/// Nothing typed by the user or read from a file reaches this code.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemLauncher;

/// A Windows folder path from `get`, which fills a UTF-16 buffer and returns
/// the number of units written.
fn folder(what: &'static str, get: impl FnOnce(&mut [u16]) -> u32) -> Result<String, Error> {
    let mut buf = [0u16; 260];
    let n = get(&mut buf) as usize;
    if n == 0 || n >= buf.len() {
        return Err(Error::new(what, "could not read the Windows folder"));
    }
    Ok(String::from_utf16_lossy(&buf[..n]))
}

fn system_dirs() -> Result<SystemDirs, Error> {
    let system32 = folder("find System32", |b| {
        // SAFETY: the buffer is valid for its length; the call writes at most
        // that many UTF-16 units and returns the count written.
        unsafe { GetSystemDirectoryW(Some(b)) }
    })?;
    let windows = folder("find the Windows folder", |b| {
        // SAFETY: as above.
        unsafe { GetWindowsDirectoryW(Some(b)) }
    })?;
    Ok(SystemDirs { system32, windows })
}

fn exists(path: &str) -> bool {
    Path::new(path).is_file()
}

fn shell_open(file: &HSTRING, params: Option<&HSTRING>) -> Result<(), Error> {
    // SAFETY: all strings are valid, NUL-terminated HSTRINGs that outlive
    // the call; no window handle is passed.
    let h = unsafe {
        match params {
            Some(p) => ShellExecuteW(None, w!("open"), file, p, None, SW_SHOWNORMAL),
            None => ShellExecuteW(None, w!("open"), file, None, None, SW_SHOWNORMAL),
        }
    };
    // ShellExecuteW returns a value greater than 32 on success.
    if h.0 as usize > 32 {
        Ok(())
    } else {
        Err(Error::new(
            "open external page",
            format!("ShellExecuteW returned {}", h.0 as usize),
        ))
    }
}

/// Starts `control.exe` at `file` (an absolute path from [`plan`]) with
/// `command_line` and `env`, in the system folder, no handles inherited.
/// The environment block is the child's only: this process's own is not
/// touched. `Err(code)` is the Win32 error.
fn start_direct(file: &str, command_line: &str, env: &[u16], dir: &str) -> Result<(), u32> {
    let wide = |s: &str| -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(Some(0))
            .collect()
    };
    let file_w = wide(file);
    let dir_w = wide(dir);
    let mut line_w = wide(command_line);
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: NUL-terminated path, folder and writable command line that
    // outlive the call; `env` is a double-NUL-terminated UTF-16 block and
    // CREATE_UNICODE_ENVIRONMENT is set; valid structures.
    let started = unsafe {
        CreateProcessW(
            PCWSTR(file_w.as_ptr()),
            Some(PWSTR(line_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            Some(env.as_ptr().cast()),
            PCWSTR(dir_w.as_ptr()),
            &si,
            &mut pi,
        )
    };
    if let Err(e) = started {
        return Err((e.code().0 & 0xFFFF) as u32);
    }
    // SAFETY: both handles were returned by CreateProcessW and are closed
    // once.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

impl Launcher for SystemLauncher {
    fn open(&self, target: External) -> Result<(), Error> {
        validate(target)?;
        let dirs = system_dirs()?;
        let p = plan(target, &dirs, &exists)?;
        if let Start::Direct { command_line } = start_of(&p, &dirs) {
            let env = child_environment(std::env::vars_os());
            match start_direct(&p.file, &command_line, &env, &dirs.system32) {
                Ok(()) => return Ok(()),
                // Only through the shell (which cannot pass an environment
                // block): the redirect, if on, may then land in OxidePanel
                // once; never a loop.
                Err(code) if code == ERROR_ELEVATION_REQUIRED.0 => {}
                Err(code) => {
                    return Err(Error::new(
                        "open external page",
                        format!("CreateProcessW failed with {code}"),
                    ));
                }
            }
        }
        let LaunchPlan { file, params } = p;
        shell_open(&HSTRING::from(file), params.map(HSTRING::from).as_ref())
    }
}

/// See [`super::is_present_here`]. Reads the file system only.
pub(super) fn is_present_here(target: SettingTarget) -> bool {
    let Some(ext) = External::from_target(target) else {
        return true;
    };
    match system_dirs() {
        Ok(dirs) => plan(ext, &dirs, &exists).is_ok(),
        // Cannot tell: do not hide anything.
        Err(_) => true,
    }
}
