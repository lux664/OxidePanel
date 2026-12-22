//! The real machine-wide startup backend.
//!
//! | Location | Entry | Enabled flag |
//! |---|---|---|
//! | `HklmRun` | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run`, 64-bit view | `...\Explorer\StartupApproved\Run` |
//! | `HklmRun32` | the same key, 32-bit view | `...\Explorer\StartupApproved\Run32` |
//! | `CommonStartupFolder` | a file in `FOLDERID_CommonStartup` | `...\Explorer\StartupApproved\StartupFolder` |
//!
//! The `StartupApproved` value is 12 bytes: a flag (`02` enabled, `03`
//! disabled; an odd first byte means disabled) and, when disabled, the
//! FILETIME of the change. An absent value means enabled.
//!
//! Shortcut targets in the startup folder are not resolved yet (that needs
//! the shell's `IShellLinkW` inside the elevated process), so enabling a
//! folder entry is refused by the binary-location policy; disabling and
//! deleting work.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::UI::Shell::{FOLDERID_CommonStartup, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use super::binaries::RealBinaries;
use super::reg::{Key, View, reg_string};
use crate::backend::{BResult, BackendError, StartupBackend, StartupEntry};
use crate::policy::resolve_executable;
use op_proto::{MachineStartupId, MachineStartupLocation};

const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_BINARY: u32 = 3;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_DATA: u32 = 13;

pub struct RealStartup;

/// What `backup` saves and `restore` re-creates.
#[derive(Serialize, Deserialize)]
enum Backup {
    Reg {
        ty: u32,
        data: Vec<u8>,
        approved: Option<Vec<u8>>,
    },
    File {
        bytes: Vec<u8>,
        approved: Option<Vec<u8>>,
    },
}

fn approved_key(l: MachineStartupLocation) -> String {
    let sub = match l {
        MachineStartupLocation::HklmRun => "Run",
        MachineStartupLocation::HklmRun32 => "Run32",
        MachineStartupLocation::CommonStartupFolder => "StartupFolder",
    };
    format!(r"{APPROVED}\{sub}")
}

fn run_view(l: MachineStartupLocation) -> View {
    if l == MachineStartupLocation::HklmRun32 {
        View::Wow32
    } else {
        View::Native64
    }
}

/// `FOLDERID_CommonStartup`, from the API.
fn common_startup() -> BResult<PathBuf> {
    // SAFETY: the returned string is freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_CommonStartup, KF_FLAG_DEFAULT, None)
            .map_err(|e| super::os_err(&e))?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
            .map_err(|_| BackendError::Os(ERROR_INVALID_DATA))
    }
}

/// The entry's file; the name was validated as a bare file name, and the
/// join is checked to stay in the folder.
fn folder_file(name: &str) -> BResult<PathBuf> {
    let dir = common_startup()?;
    let p = dir.join(name);
    if p.parent() != Some(dir.as_path()) {
        return Err(BackendError::Os(ERROR_INVALID_DATA));
    }
    Ok(p)
}

fn approved_bytes(id: &MachineStartupId) -> BResult<Option<Vec<u8>>> {
    Ok(
        match Key::open(&approved_key(id.location), View::Native64, false)? {
            Some(k) => k.get(&id.name)?.map(|(_, d)| d),
            None => None,
        },
    )
}

fn write_approved(id: &MachineStartupId, data: Option<&[u8]>) -> BResult<()> {
    let k = Key::create(&approved_key(id.location), View::Native64)?;
    match data {
        Some(d) => k.set(&id.name, REG_BINARY, d),
        None => k.delete(&id.name),
    }
}

impl StartupBackend for RealStartup {
    fn read(&self, id: &MachineStartupId) -> BResult<Option<StartupEntry>> {
        let (data, executable) = match id.location {
            MachineStartupLocation::HklmRun | MachineStartupLocation::HklmRun32 => {
                let Some(k) = Key::open(RUN, run_view(id.location), false)? else {
                    return Ok(None);
                };
                let Some((ty, data)) = k.get(&id.name)? else {
                    return Ok(None);
                };
                let exe = (ty == REG_SZ || ty == REG_EXPAND_SZ)
                    .then(|| resolve_executable(&reg_string(&data), &RealBinaries))
                    .flatten();
                (data, exe)
            }
            MachineStartupLocation::CommonStartupFolder => {
                let p = folder_file(&id.name)?;
                match std::fs::read(&p) {
                    Ok(b) => (b, None),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => {
                        return Err(BackendError::Os(
                            e.raw_os_error().map_or(ERROR_INVALID_DATA, |c| c as u32),
                        ));
                    }
                }
            }
        };
        let enabled = approved_bytes(id)?.is_none_or(|d| d.first().is_none_or(|b| b & 1 == 0));
        Ok(Some(StartupEntry {
            enabled,
            data,
            executable,
        }))
    }

    fn set_enabled(&mut self, id: &MachineStartupId, enabled: bool) -> BResult<()> {
        let mut v = vec![0u8; 12];
        if enabled {
            v[0] = 2;
        } else {
            v[0] = 3;
            // SAFETY: no preconditions.
            let ft = unsafe { GetSystemTimeAsFileTime() };
            v[4..8].copy_from_slice(&ft.dwLowDateTime.to_le_bytes());
            v[8..12].copy_from_slice(&ft.dwHighDateTime.to_le_bytes());
        }
        write_approved(id, Some(&v))
    }

    fn backup(&self, id: &MachineStartupId) -> BResult<Vec<u8>> {
        let approved = approved_bytes(id)?;
        let b = match id.location {
            MachineStartupLocation::HklmRun | MachineStartupLocation::HklmRun32 => {
                let k = Key::open(RUN, run_view(id.location), false)?
                    .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
                let (ty, data) = k
                    .get(&id.name)?
                    .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
                Backup::Reg { ty, data, approved }
            }
            MachineStartupLocation::CommonStartupFolder => Backup::File {
                bytes: std::fs::read(folder_file(&id.name)?)
                    .map_err(|_| BackendError::Os(ERROR_FILE_NOT_FOUND))?,
                approved,
            },
        };
        postcard::to_stdvec(&b).map_err(|_| BackendError::Os(ERROR_INVALID_DATA))
    }

    fn delete(&mut self, id: &MachineStartupId) -> BResult<()> {
        match id.location {
            MachineStartupLocation::HklmRun | MachineStartupLocation::HklmRun32 => {
                let k = Key::open(RUN, run_view(id.location), true)?
                    .ok_or(BackendError::Os(ERROR_FILE_NOT_FOUND))?;
                k.delete(&id.name)?;
            }
            MachineStartupLocation::CommonStartupFolder => {
                std::fs::remove_file(folder_file(&id.name)?).map_err(|e| {
                    BackendError::Os(e.raw_os_error().map_or(ERROR_INVALID_DATA, |c| c as u32))
                })?;
            }
        }
        write_approved(id, None)
    }

    fn restore(&mut self, id: &MachineStartupId, backup: &[u8]) -> BResult<()> {
        let b: Backup =
            postcard::from_bytes(backup).map_err(|_| BackendError::Os(ERROR_INVALID_DATA))?;
        let approved = match b {
            Backup::Reg { ty, data, approved } => {
                if !matches!(
                    id.location,
                    MachineStartupLocation::HklmRun | MachineStartupLocation::HklmRun32
                ) {
                    return Err(BackendError::Os(ERROR_INVALID_DATA));
                }
                Key::create(RUN, run_view(id.location))?.set(&id.name, ty, &data)?;
                approved
            }
            Backup::File { bytes, approved } => {
                if id.location != MachineStartupLocation::CommonStartupFolder {
                    return Err(BackendError::Os(ERROR_INVALID_DATA));
                }
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(folder_file(&id.name)?)
                    .map_err(|e| {
                        BackendError::Os(e.raw_os_error().map_or(ERROR_INVALID_DATA, |c| c as u32))
                    })?;
                f.write_all(&bytes)
                    .and_then(|()| f.sync_all())
                    .map_err(|e| {
                        BackendError::Os(e.raw_os_error().map_or(ERROR_INVALID_DATA, |c| c as u32))
                    })?;
                approved
            }
        };
        write_approved(id, approved.as_deref())
    }
}
