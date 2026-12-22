//! Switch B, read unelevated (protocol 6 B.4 Get: "the UI's start-up
//! health check reads both views itself, unelevated (HKLM is readable by
//! Users)"). Writes go only through the helper (`machine.rs`).
//!
//! Classified like the helper's `backend::ifeo::classify` (B.3), on the
//! text alone: this process never opens a path read from the registry.
//! So a value of our shape for another folder is [`ViewKind::Stale`]
//! here whatever its folder; the helper, which checks the folder, may
//! still leave it (a folder others can change). The status says so.

use super::{STUB_FILE, local_drive_path};

/// The constant IFEO path, in both registry views.
pub const IFEO_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\control.exe";

pub const REG_SZ: u32 = 1;

/// One registry view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Native,
    Wow32,
}

/// What one view holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawView {
    pub key_present: bool,
    /// The root `Debugger` value: its type and bytes.
    pub debugger: Option<(u32, Vec<u8>)>,
    /// `UseFilter` non-zero, a `MonitorProcess` value, a filter subkey with
    /// `Debugger`, or a subkey that cannot be read: another redirection
    /// form, never ours.
    pub foreign: bool,
}

/// Reads of the two views. Read only; the real one runs unelevated.
pub trait IfeoReader: Send + Sync {
    fn read(&self, view: View) -> Result<RawView, String>;
}

/// A view, for OxidePanel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewKind {
    Absent,
    Ours,
    /// Our shape for another folder.
    Stale,
    Other,
}

/// The value the helper writes for the stub at `stub`.
pub fn debugger_for(stub: &str) -> String {
    format!("\"{stub}\"")
}

/// `REG_SZ` bytes to text, without the terminating NULs.
fn sz(ty: u32, data: &[u8]) -> Option<String> {
    if ty != REG_SZ || !data.len().is_multiple_of(2) {
        return None;
    }
    let mut units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16(&units).ok()
}

/// Classifies a view against the value for this install's stub.
pub fn classify(raw: &RawView, ours: Option<&str>) -> ViewKind {
    if !raw.key_present {
        return ViewKind::Absent;
    }
    if raw.foreign {
        return ViewKind::Other;
    }
    let Some((ty, data)) = &raw.debugger else {
        return ViewKind::Absent;
    };
    let Some(text) = sz(*ty, data) else {
        return ViewKind::Other;
    };
    if ours.is_some_and(|o| text.eq_ignore_ascii_case(o)) {
        return ViewKind::Ours;
    }
    let shape = text
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .filter(|p| !p.contains('"'))
        .and_then(|p| p.rsplit_once('\\'))
        .is_some_and(|(dir, file)| {
            file.eq_ignore_ascii_case(STUB_FILE) && local_drive_path(dir) && dir.len() > 3
        });
    if shape {
        ViewKind::Stale
    } else {
        ViewKind::Other
    }
}

/// An in-memory reader; both views absent at first.
#[derive(Clone)]
pub struct FakeIfeo {
    pub views: std::sync::Arc<std::sync::Mutex<[Result<RawView, String>; 2]>>,
}

impl FakeIfeo {
    pub fn set(&self, view: View, raw: RawView) {
        self.views.lock().unwrap()[view as usize] = Ok(raw);
    }
    pub fn fail(&self, view: View) {
        self.views.lock().unwrap()[view as usize] = Err("access denied".into());
    }
}

impl Default for FakeIfeo {
    fn default() -> Self {
        FakeIfeo {
            views: std::sync::Arc::new(std::sync::Mutex::new([
                Ok(RawView::default()),
                Ok(RawView::default()),
            ])),
        }
    }
}

impl IfeoReader for FakeIfeo {
    fn read(&self, view: View) -> Result<RawView, String> {
        self.views.lock().unwrap()[view as usize].clone()
    }
}

/// The real, unelevated reader. Never called in tests that check results;
/// a live test only reads.
#[cfg(windows)]
pub struct RealIfeo;

#[cfg(windows)]
mod real {
    use super::{IFEO_KEY, IfeoReader, RawView, RealIfeo, View};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_WOW64_32KEY,
        KEY_WOW64_64KEY, REG_SAM_FLAGS, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: opened by RegOpenKeyExW, closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(path: &[u16], parent: HKEY, access: REG_SAM_FLAGS) -> Result<Option<Key>, String> {
        let mut h = HKEY::default();
        // SAFETY: NUL-terminated path; read access only; valid out pointer.
        let r = unsafe { RegOpenKeyExW(parent, PCWSTR(path.as_ptr()), None, access, &mut h) };
        match r {
            ERROR_SUCCESS => Ok(Some(Key(h))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            e => Err(format!("read the Control Panel redirect: error {}", e.0)),
        }
    }

    fn value(k: &Key, name: &str) -> Result<Option<(u32, Vec<u8>)>, String> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut buf = vec![0u8; 4096];
        let mut len = buf.len() as u32;
        // SAFETY: open key, NUL-terminated name, buffer and its size.
        let r = unsafe {
            RegQueryValueExW(
                k.0,
                PCWSTR(n.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        match r {
            ERROR_SUCCESS => {
                buf.truncate(len as usize);
                Ok(Some((ty.0, buf)))
            }
            ERROR_FILE_NOT_FOUND => Ok(None),
            // Too large or unreadable: not ours.
            _ => Ok(Some((u32::MAX, Vec::new()))),
        }
    }

    impl IfeoReader for RealIfeo {
        fn read(&self, view: View) -> Result<RawView, String> {
            let flag = match view {
                View::Native => KEY_WOW64_64KEY,
                View::Wow32 => KEY_WOW64_32KEY,
            };
            let access = KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | flag;
            let Some(k) = open(&wide(IFEO_KEY), HKEY_LOCAL_MACHINE, access)? else {
                return Ok(RawView::default());
            };
            let debugger = value(&k, "Debugger")?;
            let use_filter =
                value(&k, "UseFilter")?.is_some_and(|(_, d)| d.iter().any(|b| *b != 0));
            let monitor = value(&k, "MonitorProcess")?.is_some();
            let mut filter = false;
            for i in 0u32.. {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                // SAFETY: open key; buffer and its length in characters.
                let r = unsafe {
                    RegEnumKeyExW(
                        k.0,
                        i,
                        Some(PWSTR(name.as_mut_ptr())),
                        &mut len,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                if r == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if r != ERROR_SUCCESS {
                    filter = true;
                    break;
                }
                let mut sub_name = name[..len as usize].to_vec();
                sub_name.push(0);
                match open(&sub_name, k.0, KEY_QUERY_VALUE | flag) {
                    Ok(Some(sub)) => {
                        filter |= value(&sub, "FilterFullPath")?.is_some()
                            && value(&sub, "Debugger")?.is_some();
                    }
                    _ => filter = true,
                }
            }
            Ok(RawView {
                key_present: true,
                debugger,
                foreign: use_filter || monitor || filter,
            })
        }
    }
}
