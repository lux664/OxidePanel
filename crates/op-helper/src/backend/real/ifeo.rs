//! The Control Panel redirect's IFEO keys and stub check (protocol 6 B.3,
//! B.9). **Written for review; never run on writes.** Nothing in a session
//! switches the redirect on (`CLAUDE.md`); the stub `oxide-redirect.exe`
//! does not exist yet, so the stub check refuses and enable cannot write.
//!
//! The logic ([`RealIfeo`]: B.3's canonical path and the classification)
//! is separate from the calls ([`IfeoRaw`], [`Win32Ifeo`]) and tested over
//! a fake of them. The only key touched is [`IFEO_KEY`] in each view; the
//! only value written is the root `Debugger`, always the quoted canonical
//! stub path.

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS, GetDriveTypeW, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_DOS,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::core::PCWSTR;

use op_proto::StubState;
use op_proto::env::{REG_SZ, request_data};
use op_proto::win::{Owned, wide, win32_code};

use super::reg::{Key, View};
use crate::backend::BResult;
use crate::backend::BackendError;
use crate::backend::ifeo::{
    IfeoBitness, IfeoOs, IfeoRead, OldFolder, RawIfeoKey, STUB_FILE, Stub, StubPath, classify,
};

/// `control.exe`'s Image File Execution Options key.
pub const IFEO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe";

const REG_DWORD: u32 = 4;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_FIXED: u32 = 3;

/// What opening the stub path found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StubFile {
    /// A directory or a reparse point.
    NotRegular,
    /// A regular file and its `GetFinalPathNameByHandleW` path, as
    /// returned (with its `\\?\` prefix).
    Regular { final_path: String },
}

/// The calls under [`RealIfeo`].
pub trait IfeoRaw: Send {
    fn read_key(&self, view: IfeoBitness) -> BResult<RawIfeoKey>;
    /// `true` if this call created the key.
    fn create_key(&mut self, view: IfeoBitness) -> BResult<bool>;
    fn set_debugger(&mut self, view: IfeoBitness, value: &str) -> BResult<()>;
    fn delete_debugger(&mut self, view: IfeoBitness) -> BResult<()>;
    fn delete_key_if_empty(&mut self, view: IfeoBitness) -> BResult<bool>;
    /// The helper's own folder, canonical: the final path of the helper's
    /// file (long names, no `\\?\` prefix), whatever spelling started it.
    fn module_dir(&self) -> BResult<String>;
    /// What is at `path`, not following a final reparse point: `None` if
    /// nothing, `Some(true)` for a plain folder, `Some(false)` otherwise.
    fn folder(&self, path: &str) -> BResult<Option<bool>>;
    /// Opens `path` without following a reparse point; `None` if missing.
    fn open_stub(&self, path: &str) -> BResult<Option<StubFile>>;
    /// `GetDriveTypeW(root)`.
    fn drive_type(&self, root: &str) -> u32;
    /// 6.2's admin-only-writable check.
    fn admin_only(&self, path: &str) -> bool;
}

/// The real IFEO backend over an [`IfeoRaw`].
pub struct RealIfeo<O>(pub O);

impl<O: IfeoRaw> RealIfeo<O> {
    /// B.3 steps 1-5. Also the path that counts as ours when classifying:
    /// the canonical one when the file opens, else the path beside the
    /// helper (so a disable still recognises our value with the stub gone).
    fn check_stub(&self) -> BResult<(String, Stub)> {
        let dir = self.0.module_dir()?;
        let beside = format!("{}\\{STUB_FILE}", dir.trim_end_matches('\\'));
        let final_path = match self.0.open_stub(&beside)? {
            None => return Ok((beside, Stub::Refused(StubState::Missing))),
            Some(StubFile::NotRegular) => {
                return Ok((beside, Stub::Refused(StubState::NotRegularFile)));
            }
            Some(StubFile::Regular { final_path }) => final_path,
        };
        let Some(canonical) = local_drive_path(&final_path) else {
            return Ok((beside, Stub::Refused(StubState::NotLocalFixedVolume)));
        };
        let stub = if self.0.drive_type(&canonical[..3]) != DRIVE_FIXED {
            Stub::Refused(StubState::NotLocalFixedVolume)
        } else if !self.0.admin_only(&canonical) {
            Stub::Refused(StubState::NotProtected)
        } else {
            Stub::Ready(StubPath::checked(canonical.clone()))
        };
        Ok((canonical, stub))
    }
}

impl<O: IfeoRaw> RealIfeo<O> {
    /// The stale check's view of a folder named by a registry value (B.3,
    /// R1). `classify` asks only once the text is a local drive path; the
    /// drive type is asked of its root first, so a mapped network drive is
    /// never opened. Then each folder from the root down is looked at
    /// without following it: the first missing one makes the answer
    /// `Missing`, and a link or file on the way makes it `Other`, so no
    /// link (which could lead to a share) is ever followed. Only a path of
    /// plain folders gets 6.2's check.
    fn old_folder(&self, dir: &str) -> OldFolder {
        let Some(root) = dir.get(..3) else {
            return OldFolder::Other;
        };
        match self.0.drive_type(root) {
            DRIVE_FIXED => {}
            // No drive with that letter (a removed disk): the folder is
            // gone. Removal only, so a letter this account cannot see
            // (another account's mapped drive) only lets disable remove
            // a value of our shape.
            DRIVE_NO_ROOT_DIR => return OldFolder::Missing,
            _ => return OldFolder::Other,
        }
        let mut prefix = root.trim_end_matches('\\').to_owned();
        for seg in dir[3..].split('\\') {
            prefix.push('\\');
            prefix.push_str(seg);
            match self.0.folder(&prefix) {
                Ok(Some(true)) => {}
                Ok(None) => return OldFolder::Missing,
                Ok(Some(false)) | Err(_) => return OldFolder::Other,
            }
        }
        if self.0.admin_only(dir) {
            OldFolder::AdminOnly
        } else {
            OldFolder::Other
        }
    }
}

/// `\\?\C:\...` to `C:\...`; `None` for UNC (`\\?\UNC\...`, a mapped
/// drive's final path), volume GUID and other forms.
fn local_drive_path(final_path: &str) -> Option<String> {
    let p = final_path.strip_prefix(r"\\?\").unwrap_or(final_path);
    let b = p.as_bytes();
    let drive = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    drive.then(|| p.to_owned())
}

impl<O: IfeoRaw> IfeoOs for RealIfeo<O> {
    fn read(&self, view: IfeoBitness) -> BResult<IfeoRead> {
        let raw = self.0.read_key(view)?;
        // With no path at all nothing is ours; a stale value is still told
        // apart.
        let expected = self.check_stub().ok().map(|(p, _)| p);
        Ok(classify(&raw, expected.as_deref(), &|dir| {
            self.old_folder(dir)
        }))
    }

    fn create_key(&mut self, view: IfeoBitness) -> BResult<bool> {
        self.0.create_key(view)
    }

    fn set_debugger(&mut self, view: IfeoBitness, stub: &StubPath) -> BResult<()> {
        self.0.set_debugger(view, &stub.debugger_value())
    }

    fn delete_debugger(&mut self, view: IfeoBitness) -> BResult<()> {
        self.0.delete_debugger(view)
    }

    fn delete_key_if_empty(&mut self, view: IfeoBitness) -> BResult<bool> {
        self.0.delete_key_if_empty(view)
    }

    fn stub(&self) -> BResult<Stub> {
        Ok(self.check_stub()?.1)
    }
}

/// [`IfeoRaw`] over Win32.
pub struct Win32Ifeo;

fn reg_view(view: IfeoBitness) -> View {
    match view {
        IfeoBitness::Native => View::Native64,
        IfeoBitness::Wow32 => View::Wow32,
    }
}

impl IfeoRaw for Win32Ifeo {
    fn read_key(&self, view: IfeoBitness) -> BResult<RawIfeoKey> {
        let v = reg_view(view);
        let Some(k) = Key::open_listing(IFEO_KEY, v)? else {
            return Ok(RawIfeoKey::default());
        };
        let names = k.names()?;
        let subkeys = k.subkeys()?;
        let use_filter = match k.get("UseFilter")? {
            None => false,
            Some((REG_DWORD, d)) => d.iter().any(|b| *b != 0),
            Some(_) => true,
        };
        let mut filter_debugger = false;
        for s in &subkeys {
            // A name read from this key, under the constant path; read only.
            // One that cannot be opened by its name (an invalid UTF-16 name
            // read lossily) counts as a filter: fail closed.
            match Key::open(&format!("{IFEO_KEY}\\{s}"), v, false)? {
                Some(sub) => {
                    filter_debugger |=
                        sub.get("FilterFullPath")?.is_some() && sub.get("Debugger")?.is_some();
                }
                None => filter_debugger = true,
            }
        }
        Ok(RawIfeoKey {
            present: true,
            debugger: k.get("Debugger")?,
            use_filter,
            monitor_process: k.get("MonitorProcess")?.is_some(),
            filter_debugger,
            other_content: !subkeys.is_empty()
                || names.iter().any(|n| !n.eq_ignore_ascii_case("Debugger")),
        })
    }

    fn create_key(&mut self, view: IfeoBitness) -> BResult<bool> {
        Ok(Key::create_reporting(IFEO_KEY, reg_view(view))?.1)
    }

    fn set_debugger(&mut self, view: IfeoBitness, value: &str) -> BResult<()> {
        match Key::open(IFEO_KEY, reg_view(view), true)? {
            Some(k) => k.set("Debugger", REG_SZ, &request_data(value)),
            None => Err(BackendError::Os(ERROR_FILE_NOT_FOUND.0)),
        }
    }

    fn delete_debugger(&mut self, view: IfeoBitness) -> BResult<()> {
        match Key::open(IFEO_KEY, reg_view(view), true)? {
            Some(k) => k.delete("Debugger"),
            None => Ok(()),
        }
    }

    /// Checks that the key holds no value and no subkey, then deletes it.
    /// Windows refuses a key that gained a subkey meanwhile; a value added
    /// between the check and the delete would go with the key (a window of
    /// two calls, on a key only administrators can write).
    fn delete_key_if_empty(&mut self, view: IfeoBitness) -> BResult<bool> {
        let v = reg_view(view);
        let Some(k) = Key::open_listing(IFEO_KEY, v)? else {
            return Ok(false);
        };
        if !k.names()?.is_empty() || !k.subkeys()?.is_empty() {
            return Ok(false);
        }
        drop(k);
        Key::delete_key(IFEO_KEY, v)
    }

    fn module_dir(&self) -> BResult<String> {
        let mut buf = vec![0u16; 32_768];
        // SAFETY: `buf` is a valid buffer; NULL is this process's module.
        let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(BackendError::Os(op_proto::win::last_error()));
        }
        let path = String::from_utf16(&buf[..n]).map_err(|_| BackendError::Unsupported)?;
        // R2: the spelling that started the helper may use short (8.3)
        // names; the final path of its own file, which exists, does not.
        let Some(StubFile::Regular { final_path }) = self.open_stub(&path)? else {
            return Err(BackendError::Unsupported);
        };
        let canonical = local_drive_path(&final_path).ok_or(BackendError::Unsupported)?;
        match canonical.rsplit_once('\\') {
            Some((dir, _)) if dir.len() > 2 => Ok(dir.to_owned()),
            _ => Err(BackendError::Unsupported),
        }
    }

    fn folder(&self, path: &str) -> BResult<Option<bool>> {
        match std::fs::symlink_metadata(path) {
            // A junction or symbolic link reads as a link, not a folder.
            Ok(m) => Ok(Some(m.is_dir())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(BackendError::Os(e.raw_os_error().unwrap_or(0) as u32)),
        }
    }

    fn open_stub(&self, path: &str) -> BResult<Option<StubFile>> {
        let w = wide(path);
        // SAFETY: NUL-terminated path; attribute access only; the handle is
        // closed by `Owned`. A reparse point is opened, not followed.
        let h = match unsafe {
            CreateFileW(
                PCWSTR(w.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        } {
            Ok(h) => Owned(h),
            Err(e) => {
                let c = win32_code(&e);
                if c == ERROR_FILE_NOT_FOUND.0 || c == ERROR_PATH_NOT_FOUND.0 {
                    return Ok(None);
                }
                return Err(BackendError::Os(c));
            }
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid handle and out pointer.
        unsafe { GetFileInformationByHandle(h.0, &mut info) }
            .map_err(|e| BackendError::Os(win32_code(&e)))?;
        let not_regular = FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0;
        if info.dwFileAttributes & not_regular != 0 {
            return Ok(Some(StubFile::NotRegular));
        }
        let mut buf = vec![0u16; 32_768];
        // SAFETY: valid handle and buffer.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                h.0,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if n == 0 || n >= buf.len() {
            return Err(BackendError::Os(op_proto::win::last_error()));
        }
        let final_path = String::from_utf16(&buf[..n]).map_err(|_| BackendError::Unsupported)?;
        Ok(Some(StubFile::Regular { final_path }))
    }

    fn drive_type(&self, root: &str) -> u32 {
        let w = wide(root);
        // SAFETY: NUL-terminated root path.
        unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) }
    }

    fn admin_only(&self, path: &str) -> bool {
        op_proto::win::acl::check_admin_only_writable(Path::new(path)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use op_proto::DebuggerValue;

    use super::*;

    const DRIVE_REMOTE: u32 = 4;
    const LONG: &str = r"C:\Program Files\OxidePanel";
    const SHORT: &str = r"C:\PROGRA~1\OXIDEP~1";

    struct FakeRaw {
        keys: [RawIfeoKey; 2],
        dir: &'static str,
        stub: Option<StubFile>,
        drive: u32,
        protected: bool,
    }

    impl Default for FakeRaw {
        fn default() -> Self {
            FakeRaw {
                keys: Default::default(),
                dir: LONG,
                stub: Some(StubFile::Regular {
                    final_path: format!(r"\\?\{LONG}\{STUB_FILE}"),
                }),
                drive: DRIVE_FIXED,
                protected: true,
            }
        }
    }

    impl IfeoRaw for FakeRaw {
        fn read_key(&self, view: IfeoBitness) -> BResult<RawIfeoKey> {
            Ok(self.keys[view as usize].clone())
        }
        fn create_key(&mut self, _: IfeoBitness) -> BResult<bool> {
            unreachable!("no write in these tests")
        }
        fn set_debugger(&mut self, _: IfeoBitness, _: &str) -> BResult<()> {
            unreachable!("no write in these tests")
        }
        fn delete_debugger(&mut self, _: IfeoBitness) -> BResult<()> {
            unreachable!("no write in these tests")
        }
        fn delete_key_if_empty(&mut self, _: IfeoBitness) -> BResult<bool> {
            unreachable!("no write in these tests")
        }
        fn module_dir(&self) -> BResult<String> {
            Ok(self.dir.into())
        }
        fn folder(&self, path: &str) -> BResult<Option<bool>> {
            Ok(match path {
                p if p.contains("Gone") => None,
                p if p.contains("NotAFolder") => Some(false),
                _ => Some(true),
            })
        }
        fn open_stub(&self, _: &str) -> BResult<Option<StubFile>> {
            Ok(self.stub.clone())
        }
        fn drive_type(&self, _: &str) -> u32 {
            self.drive
        }
        fn admin_only(&self, path: &str) -> bool {
            self.protected && path.to_uppercase().starts_with(r"C:\PROGRAM FILES")
        }
    }

    fn ours_raw() -> RawIfeoKey {
        RawIfeoKey {
            present: true,
            debugger: Some((REG_SZ, request_data(&format!("\"{LONG}\\{STUB_FILE}\"")))),
            ..RawIfeoKey::default()
        }
    }

    #[test]
    fn the_stub_check_refuses_every_unsafe_state() {
        let state = |raw: FakeRaw| RealIfeo(raw).stub().unwrap().state();
        assert_eq!(state(FakeRaw::default()), StubState::Ready);
        assert_eq!(
            state(FakeRaw {
                stub: None,
                ..FakeRaw::default()
            }),
            StubState::Missing
        );
        assert_eq!(
            state(FakeRaw {
                stub: Some(StubFile::NotRegular),
                ..FakeRaw::default()
            }),
            StubState::NotRegularFile
        );
        assert_eq!(
            state(FakeRaw {
                protected: false,
                ..FakeRaw::default()
            }),
            StubState::NotProtected
        );
        assert_eq!(
            state(FakeRaw {
                drive: DRIVE_REMOTE,
                ..FakeRaw::default()
            }),
            StubState::NotLocalFixedVolume
        );
        for unc in [
            r"\\?\UNC\server\share\OxidePanel\oxide-redirect.exe",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\oxide-redirect.exe",
        ] {
            assert_eq!(
                state(FakeRaw {
                    stub: Some(StubFile::Regular {
                        final_path: unc.into()
                    }),
                    ..FakeRaw::default()
                }),
                StubState::NotLocalFixedVolume,
                "{unc}"
            );
        }
    }

    /// B.10 test 5: launched from a short-name path, the canonical form is
    /// the final path, so our long-form value is still ours, and the stub
    /// path written is the long form.
    #[test]
    fn short_and_long_launch_paths_give_the_same_canonical_stub() {
        for dir in [LONG, SHORT] {
            let mut raw = FakeRaw {
                dir,
                ..FakeRaw::default()
            };
            raw.keys[0] = ours_raw();
            let ifeo = RealIfeo(raw);
            assert_eq!(
                ifeo.read(IfeoBitness::Native).unwrap().view.debugger,
                DebuggerValue::Ours,
                "{dir}"
            );
            match ifeo.stub().unwrap() {
                Stub::Ready(p) => assert_eq!(p.as_str(), format!(r"{LONG}\{STUB_FILE}")),
                other => panic!("{other:?}"),
            }
        }
    }

    /// With the stub gone, the value beside the helper still reads as ours,
    /// so a disable can remove it.
    #[test]
    fn our_value_is_recognised_with_the_stub_missing() {
        let mut raw = FakeRaw {
            stub: None,
            ..FakeRaw::default()
        };
        raw.keys[1] = ours_raw();
        let ifeo = RealIfeo(raw);
        assert!(ifeo.read(IfeoBitness::Wow32).unwrap().is_ours());
        assert!(matches!(
            ifeo.stub().unwrap(),
            Stub::Refused(StubState::Missing)
        ));
    }

    /// R1: a value naming a folder that is gone is removable; one on a
    /// drive that is not fixed (a mapped share) is never opened; one in a
    /// folder others can change, or that is not a folder, stays `Other`.
    #[test]
    fn old_folders() {
        let ifeo = RealIfeo(FakeRaw::default());
        assert_eq!(
            ifeo.old_folder(r"C:\Program Files\Gone"),
            OldFolder::Missing
        );
        assert_eq!(
            ifeo.old_folder(r"C:\Program Files\Old"),
            OldFolder::AdminOnly
        );
        assert_eq!(ifeo.old_folder(r"C:\Users\Public\Old"), OldFolder::Other);
        assert_eq!(
            ifeo.old_folder(r"C:\Program Files\NotAFolder"),
            OldFolder::Other
        );
        // A link partway down is never followed, even if what lies past it
        // is missing.
        assert_eq!(
            ifeo.old_folder(r"C:\Program Files\NotAFolder\Gone"),
            OldFolder::Other
        );
        assert_eq!(
            ifeo.old_folder(r"C:\Gone\Program Files"),
            OldFolder::Missing
        );
        let mapped = RealIfeo(FakeRaw {
            drive: DRIVE_REMOTE,
            ..FakeRaw::default()
        });
        assert_eq!(mapped.old_folder(r"Z:\Gone"), OldFolder::Other);
        // A letter with no drive behind it: the folder is gone.
        let removed = RealIfeo(FakeRaw {
            drive: DRIVE_NO_ROOT_DIR,
            ..FakeRaw::default()
        });
        assert_eq!(removed.old_folder(r"E:\OxidePanel"), OldFolder::Missing);
        // Classified through the backend: a dangling value is stale ours.
        let mut raw = FakeRaw::default();
        raw.keys[0] = RawIfeoKey {
            present: true,
            debugger: Some((
                REG_SZ,
                request_data(&format!(
                    "\"C:\\Program Files\\OxidePanel-Gone\\{STUB_FILE}\""
                )),
            )),
            ..RawIfeoKey::default()
        };
        let r = RealIfeo(raw).read(IfeoBitness::Native).unwrap();
        assert!(r.is_other() && r.stale_ours);
    }

    #[test]
    fn local_drive_paths() {
        assert_eq!(
            local_drive_path(r"\\?\D:\x\oxide-redirect.exe").as_deref(),
            Some(r"D:\x\oxide-redirect.exe")
        );
        assert_eq!(local_drive_path(r"\\?\UNC\s\x.exe"), None);
        assert_eq!(local_drive_path(r"\\?\C:"), None);
    }

    /// Live, read-only (R2): the helper's folder is the canonical long
    /// path of its own file.
    #[test]
    fn live_the_module_folder_is_canonical() {
        let dir = Win32Ifeo.module_dir().unwrap();
        let exe = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let exe = exe.to_string_lossy();
        let want = exe.strip_prefix(r"\\?\").unwrap_or(&exe);
        assert_eq!(Some(dir.as_str()), want.rsplit_once('\\').map(|(d, _)| d));

        // The canonicalising step turns a short (8.3) spelling of the test
        // binary into its long final path. A volume with 8.3 names turned
        // off gives the long spelling back; then this part shows nothing.
        let long = want.to_string();
        let w = wide(&long);
        let mut buf = vec![0u16; 32_768];
        // SAFETY: NUL-terminated input, valid output buffer; read-only.
        let n = unsafe {
            windows::Win32::Storage::FileSystem::GetShortPathNameW(
                PCWSTR(w.as_ptr()),
                Some(&mut buf),
            )
        } as usize;
        assert!(n > 0 && n < buf.len());
        let short = String::from_utf16(&buf[..n]).unwrap();
        let Some(StubFile::Regular { final_path }) = Win32Ifeo.open_stub(&short).unwrap() else {
            panic!("the test binary opens as a regular file")
        };
        assert_eq!(
            local_drive_path(&final_path).as_deref(),
            Some(long.as_str())
        );
    }

    /// Live, read-only: the stub does not exist beside the test binary, so
    /// the real check refuses and nothing could be written; both views read.
    #[test]
    fn live_the_stub_is_missing_and_the_views_read() {
        let ifeo = RealIfeo(Win32Ifeo);
        assert!(matches!(
            ifeo.stub().unwrap(),
            Stub::Refused(StubState::Missing)
        ));
        for v in IfeoBitness::BOTH {
            ifeo.read(v).unwrap();
        }
    }
}
