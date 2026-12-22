//! The real installed-apps reader and uninstaller.
//!
//! Reads (uninstall keys, package manager, icon extraction, folder sizes)
//! are side-effect free and may run live. [`SystemApps::uninstall`] is
//! written for review and **never run** during development or tests: it
//! executes only an [`UninstallPlan`] produced by `plan_uninstall`, never a
//! raw registry string, and never through a shell.

use super::{
    AppEntry, AppIcon, AppsRead, AppsWrite, RawPackage, RawUninstall, SignatureKind,
    UninstallError, UninstallOutcome, UninstallPlan, YmdDate, build_entries, directory_size,
    package_entries, parse_icon_ref, plan_uninstall,
};
use crate::Error;
use crate::startup::reg::{ComGuard, Key, WOW64_32, WOW64_64, expand_env, wide};
use crate::startup::{RegView, Scope};
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::{CloseHandle, ERROR_ELEVATION_REQUIRED};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{ExtractIconExW, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, HICON, ICONINFO, SW_SHOWNORMAL,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

/// Reads one uninstall hive: every subkey's values.
fn read_hive(root: HKEY, wow: u32, scope: Scope, view: RegView) -> Vec<RawUninstall> {
    let Ok(base) = Key::open(root, UNINSTALL, wow) else {
        return Vec::new();
    };
    base.subkeys()
        .into_iter()
        .filter_map(|name| {
            let k = Key::open(root, &format!(r"{UNINSTALL}\{name}"), wow).ok()?;
            Some(RawUninstall {
                scope: Some(scope),
                view: Some(view),
                display_name: k.get_string("DisplayName"),
                display_version: k.get_string("DisplayVersion"),
                publisher: k.get_string("Publisher"),
                install_date: k.get_string("InstallDate"),
                estimated_size_kib: k.get_dword("EstimatedSize"),
                install_location: k.get_string("InstallLocation"),
                display_icon: k.get_string("DisplayIcon"),
                uninstall_string: k.get_string("UninstallString"),
                quiet_uninstall_string: k.get_string("QuietUninstallString"),
                system_component: k.get_dword("SystemComponent") == Some(1),
                parent_key_name: k.get_string("ParentKeyName"),
                release_type: k.get_string("ReleaseType"),
                windows_installer: k.get_dword("WindowsInstaller") == Some(1),
                no_remove: k.get_dword("NoRemove") == Some(1),
                key_last_write: k.last_write(),
                key_name: name,
            })
        })
        .collect()
}

fn read_packages() -> Result<Vec<RawPackage>, Error> {
    let _com = ComGuard::new();
    let pm = PackageManager::new().map_err(|e| Error::win("create the package manager", e))?;
    // An empty user id means the current user: no elevation needed.
    let packages = pm
        .FindPackagesByUserSecurityId(&HSTRING::new())
        .map_err(|e| Error::win("list Store packages", e))?;
    let mut out = Vec::new();
    for p in packages {
        let Ok(id) = p.Id() else { continue };
        let v = id.Version().ok();
        out.push(RawPackage {
            full_name: id.FullName().map(|s| s.to_string()).unwrap_or_default(),
            package_name: id.Name().map(|s| s.to_string()).unwrap_or_default(),
            display_name: p.DisplayName().map(|s| s.to_string()).unwrap_or_default(),
            version: v
                .map(|v| format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision))
                .unwrap_or_default(),
            publisher: p
                .PublisherDisplayName()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            install_date: p
                .InstalledDate()
                .ok()
                .and_then(|d| YmdDate::from_filetime(d.UniversalTime.max(0) as u64)),
            install_location: p.InstalledPath().ok().map(|s| s.to_string()),
            is_framework: p.IsFramework().unwrap_or(false),
            is_resource: p.IsResourcePackage().unwrap_or(false),
            is_bundle: p.IsBundle().unwrap_or(false),
            signature: p
                .SignatureKind()
                .map(|s| SignatureKind::from_raw(s.0))
                .unwrap_or(SignatureKind::None),
        });
    }
    Ok(out)
}

/// Extracts the first small icon of `path,index` as RGBA.
fn extract_icon(path: &str, index: i32) -> Option<AppIcon> {
    let w = wide(path);
    let mut small = HICON::default();
    // SAFETY: valid NUL-terminated path and a valid out pointer for one icon.
    let n = unsafe { ExtractIconExW(PCWSTR(w.as_ptr()), index, None, Some(&mut small), 1) };
    if n == 0 || small.is_invalid() {
        return None;
    }
    let icon = icon_to_rgba(small);
    // SAFETY: `small` was created by `ExtractIconExW` and is destroyed once.
    unsafe {
        let _ = DestroyIcon(small);
    }
    icon
}

fn icon_to_rgba(icon: HICON) -> Option<AppIcon> {
    let mut info = ICONINFO::default();
    // SAFETY: `icon` is a valid icon handle; `info` is a valid out value.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let result = (|| {
        if info.hbmColor.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        // SAFETY: `bm` is a BITMAP and the size passed is its size.
        let got = unsafe {
            GetObjectW(
                HGDIOBJ(info.hbmColor.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut _),
            )
        };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 512 || bm.bmHeight > 512
        {
            return None;
        }
        let (w, h) = (bm.bmWidth as usize, bm.bmHeight as usize);
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; w * h * 4];
        // SAFETY: a screen DC is borrowed and released; `bgra` holds exactly
        // w*h 32-bit pixels as the header describes.
        let lines = unsafe {
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                info.hbmColor,
                0,
                h as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut header,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            lines
        };
        if lines == 0 {
            return None;
        }
        // Old icons carry no alpha: make them opaque.
        let opaque = bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        let mut rgba = bgra;
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            if opaque {
                p[3] = 255;
            }
        }
        Some(AppIcon {
            width: w as u32,
            height: h as u32,
            rgba,
        })
    })();
    // SAFETY: the bitmaps came from `GetIconInfo` and are deleted once.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
    }
    result
}

/// The real installed-apps reader and uninstaller.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemApps;

impl AppsRead for SystemApps {
    fn list_programs(&self) -> Result<Vec<AppEntry>, Error> {
        // The three hives are independent: read them in parallel.
        let raw = std::thread::scope(|s| {
            let machine = s.spawn(|| {
                read_hive(
                    HKEY_LOCAL_MACHINE,
                    WOW64_64,
                    Scope::Machine,
                    RegView::Native,
                )
            });
            let machine32 =
                s.spawn(|| read_hive(HKEY_LOCAL_MACHINE, WOW64_32, Scope::Machine, RegView::Wow32));
            // HKCU is not redirected: read it once.
            let user = read_hive(HKEY_CURRENT_USER, 0, Scope::User, RegView::Native);
            let mut all = machine.join().unwrap_or_default();
            all.extend(machine32.join().unwrap_or_default());
            all.extend(user);
            all
        });
        Ok(build_entries(raw))
    }

    fn list_packages(&self, include_system: bool) -> Result<Vec<AppEntry>, Error> {
        Ok(package_entries(read_packages()?, include_system))
    }

    fn measure_size(&self, entry: &AppEntry) -> Result<Option<u64>, Error> {
        let Some(loc) = entry.install_location.as_deref() else {
            return Ok(None);
        };
        let dir = expand_env(loc.trim_matches('"'));
        Ok(directory_size(std::path::Path::new(&dir), 200_000))
    }

    fn icon(&self, entry: &AppEntry) -> Result<Option<AppIcon>, Error> {
        let Some(r) = entry.icon_ref.as_deref().and_then(parse_icon_ref) else {
            return Ok(None);
        };
        Ok(extract_icon(&expand_env(&r.path), r.index))
    }
}

fn system_exe(name: &str) -> Result<String, Error> {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer is valid for its length.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(Error::new(
            "find the system folder",
            "GetSystemDirectoryW failed",
        ));
    }
    Ok(format!("{}\\{name}", String::from_utf16_lossy(&buf[..n])))
}

/// `ShellExecuteExW` with the default verb: the program's own manifest
/// decides whether Windows shows an elevation prompt.
fn shell_execute(file: &str, params: &str) -> Result<(), Error> {
    let f = HSTRING::from(file);
    let p = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpFile: PCWSTR(f.as_ptr()),
        lpParameters: if params.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(p.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and the strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| Error::win("start the uninstaller", e))
}

fn run_exe(program: &str, args: &str) -> Result<(), Error> {
    let app = wide(program);
    let cmdline = if args.is_empty() {
        format!("\"{program}\"")
    } else {
        format!("\"{program}\" {args}")
    };
    let mut cmd = wide(&cmdline);
    let dir = std::path::Path::new(program)
        .parent()
        .map(|d| wide(&d.to_string_lossy()));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: `app` and `cmd` are NUL-terminated and mutable where required;
    // the program path is given explicitly, so no PATH search or shell parsing
    // takes place.
    let r = unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
    };
    match r {
        Ok(()) => {
            // SAFETY: both handles were returned by `CreateProcessW`.
            unsafe {
                let _ = CloseHandle(pi.hProcess);
                let _ = CloseHandle(pi.hThread);
            }
            Ok(())
        }
        // The uninstaller's manifest asks for elevation: let the shell show
        // the prompt on its behalf.
        Err(e) if e.code() == ERROR_ELEVATION_REQUIRED.to_hresult() => shell_execute(program, args),
        Err(e) => Err(Error::win("start the uninstaller", e)),
    }
}

fn remove_package(full_name: &str) -> Result<(), Error> {
    let _com = ComGuard::new();
    let pm = PackageManager::new().map_err(|e| Error::win("create the package manager", e))?;
    let op = pm
        .RemovePackageAsync(&HSTRING::from(full_name))
        .map_err(|e| Error::win("remove the package", e))?;
    // Poll instead of blocking on a completion handler: this runs on a
    // worker thread and removal takes seconds.
    // `AsyncStatus::Started` is 0.
    while op
        .Status()
        .map_err(|e| Error::win("remove the package", e))?
        .0
        == 0
    {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let result = op
        .GetResults()
        .map_err(|e| Error::win("remove the package", e))?;
    let code = result
        .ExtendedErrorCode()
        .map_err(|e| Error::win("read the result", e))?;
    if code.is_err() {
        let text = result
            .ErrorText()
            .map(|t| t.to_string())
            .unwrap_or_default();
        return Err(Error::new(
            "remove the package",
            if text.is_empty() {
                format!("error {:#010x}", code.0)
            } else {
                text
            },
        ));
    }
    Ok(())
}

impl AppsWrite for SystemApps {
    fn uninstall(
        &self,
        entry: &AppEntry,
        silent: bool,
    ) -> Result<UninstallOutcome, UninstallError> {
        let plan = plan_uninstall(entry, silent, &expand_env)?;
        match plan {
            UninstallPlan::Exe { program, args } => {
                run_exe(&program, &args).map_err(UninstallError::Failed)?;
                Ok(UninstallOutcome::Launched)
            }
            UninstallPlan::Msiexec { .. } => {
                let msiexec = system_exe("msiexec.exe").map_err(UninstallError::Failed)?;
                shell_execute(&msiexec, &plan.msiexec_args()).map_err(UninstallError::Failed)?;
                Ok(UninstallOutcome::Launched)
            }
            UninstallPlan::RemovePackage { full_name } => {
                remove_package(&full_name).map_err(UninstallError::Failed)?;
                Ok(UninstallOutcome::Removed)
            }
        }
    }
}
