//! The Control Panel redirect's two IFEO `control.exe` keys and its stub
//! (protocol 6, `docs/design/protocol-6.md` B.3 and B.9).
//!
//! A backend reads each view's key raw ([`RawIfeoKey`]) and [`classify`]
//! decides, the same way for the real backend and the fake, what the
//! helper may do with it: `Ours`, `Other`, stale ours, and whether the key
//! holds nothing but our value (so undo of an enable may delete it).

use op_proto::env::REG_SZ;
use op_proto::{DebuggerValue, IfeoView, StubState};

use super::BResult;

/// The redirect program's file name, beside the helper.
pub const STUB_FILE: &str = "oxide-redirect.exe";

/// Which IFEO view: the 64-bit key or the 32-bit (`WOW6432Node`) one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfeoBitness {
    Native,
    Wow32,
}

impl IfeoBitness {
    /// Both views, in write order (B.5: the 64-bit view first).
    pub const BOTH: [IfeoBitness; 2] = [IfeoBitness::Native, IfeoBitness::Wow32];
}

/// The canonical stub path (B.3 steps 1-5): a regular file's final path on
/// a local fixed volume under admin-only-writable folders. Only a
/// backend's stub check makes one; nothing builds it from a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubPath(String);

impl StubPath {
    /// For the backends' stub checks only.
    pub(crate) fn checked(canonical: String) -> Self {
        StubPath(canonical)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The `Debugger` value written: the path in quotes.
    pub fn debugger_value(&self) -> String {
        format!("\"{}\"", self.0)
    }
}

/// The stub check's answer: the path to write, or why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stub {
    Ready(StubPath),
    Refused(StubState),
}

impl Stub {
    pub fn state(&self) -> StubState {
        match self {
            Stub::Ready(_) => StubState::Ready,
            Stub::Refused(s) => *s,
        }
    }
}

/// One view's `control.exe` key as read, before classification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawIfeoKey {
    pub present: bool,
    /// The root `Debugger` value: registry type and bytes.
    pub debugger: Option<(u32, Vec<u8>)>,
    /// A root `UseFilter` that is not a zero DWORD.
    pub use_filter: bool,
    /// A root `MonitorProcess` value.
    pub monitor_process: bool,
    /// A subkey holding `FilterFullPath` together with `Debugger`.
    pub filter_debugger: bool,
    /// Any other root value, or any subkey at all.
    pub other_content: bool,
}

impl RawIfeoKey {
    fn foreign(&self) -> bool {
        self.use_filter || self.monitor_process || self.filter_debugger
    }
}

/// A classified view: what goes on the wire, and what only the helper
/// needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IfeoRead {
    pub view: IfeoView,
    /// `Other` that is ours by shape (exactly `"<X:\...>\oxide-redirect.exe"`)
    /// in another folder that is admin-only-writable or no longer exists:
    /// left by an older or removed install. Only a disable removes it, and
    /// nothing restores it (B.3): putting back a path to a folder that is
    /// gone, or that may stop being protected, would let whoever creates
    /// that folder run a program on every Control Panel start.
    pub stale_ours: bool,
    /// The key holds a root `Debugger` and nothing else.
    pub only_debugger: bool,
}

impl IfeoRead {
    pub fn is_ours(&self) -> bool {
        self.view.debugger == DebuggerValue::Ours
    }

    pub fn is_other(&self) -> bool {
        matches!(self.view.debugger, DebuggerValue::Other { .. })
    }
}

/// The two IFEO views and the stub (B.9). Reads classify per B.3; the
/// writes touch only the root `Debugger` value and the `control.exe` key.
pub trait IfeoOs: Send {
    fn read(&self, view: IfeoBitness) -> BResult<IfeoRead>;
    /// Creates the key if needed; `true` if this call created it.
    fn create_key(&mut self, view: IfeoBitness) -> BResult<bool>;
    fn set_debugger(&mut self, view: IfeoBitness, stub: &StubPath) -> BResult<()>;
    /// Removes the root `Debugger`; a missing value or key is success.
    fn delete_debugger(&mut self, view: IfeoBitness) -> BResult<()>;
    /// Deletes the key only if it holds nothing; `true` if deleted. A
    /// missing key is success (`false`).
    fn delete_key_if_empty(&mut self, view: IfeoBitness) -> BResult<bool>;
    fn stub(&self) -> BResult<Stub>;
}

/// Paths compare ignoring case, as Windows does.
pub fn same_path(a: &str, b: &str) -> bool {
    a.to_uppercase() == b.to_uppercase()
}

/// REG_SZ bytes as text, without trailing NULs; `None` if not REG_SZ or
/// not whole UTF-16.
fn reg_sz_text(ty: u32, data: &[u8]) -> Option<String> {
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

/// The folder of a path (`C:\a\b.exe` -> `C:\a`).
fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('\\').map(|(dir, _)| dir)
}

/// True if `path`, as text alone, is an absolute path on a drive letter:
/// `X:\` followed by non-empty components, none `.` or `..`, with no
/// forward slash, no `\\?\`, UNC or device form, and no character a file
/// name cannot hold. Nothing is opened to decide it.
pub fn local_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return false;
    }
    let bad = |c: char| matches!(c, '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c < ' ';
    path[3..].split('\\').all(|seg| {
        !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(bad) && !device_name(seg)
    })
}

/// A reserved device name as a path segment (`CON`, `NUL`, `COM1`, also
/// with an extension or trailing spaces): Windows opens the device for it.
/// Kept in step with the copy in `op-app/src/redirect/mod.rs`.
fn device_name(seg: &str) -> bool {
    let base = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
    let up = base.to_ascii_uppercase();
    if matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let num = up.strip_prefix("COM").or_else(|| up.strip_prefix("LPT"));
    num.is_some_and(|n| {
        matches!(
            n,
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{b9}"
                | "\u{b2}"
                | "\u{b3}"
        )
    })
}

/// A folder named by a registry value, for the stale check. Only asked
/// for a [`local_drive_path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldFolder {
    /// It does not exist.
    Missing,
    /// It exists, on a local fixed drive, and only administrators can
    /// change it or anything above it (6.2).
    AdminOnly,
    /// Anything else: not a fixed drive, others can change it, not a plain
    /// folder, or it could not be checked.
    Other,
}

/// Classifies one view (B.3). `expected` is our stub's path, canonical
/// when the stub can be opened, else the canonical path beside the
/// helper; `None` if even that is unknown, when nothing is `Ours`.
/// `folder` answers [`OldFolder`] for a folder; it is called only for a
/// value that is ours by shape, so a path from the registry is touched
/// only once its text is a local drive path.
pub fn classify(
    raw: &RawIfeoKey,
    expected: Option<&str>,
    folder: &dyn Fn(&str) -> OldFolder,
) -> IfeoRead {
    if !raw.present {
        return IfeoRead {
            view: IfeoView::ABSENT,
            stale_ours: false,
            only_debugger: false,
        };
    }
    let foreign = raw.foreign();
    let text = raw.debugger.as_ref().and_then(|(t, d)| reg_sz_text(*t, d));
    let quoted = text.as_deref().and_then(|t| {
        t.strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .filter(|p| !p.contains('"'))
    });
    let ours = !foreign
        && match (quoted, expected) {
            (Some(path), Some(stub)) => same_path(path, stub),
            _ => false,
        };
    let stale_ours = !foreign
        && !ours
        && quoted.is_some_and(|path| {
            // Ours by shape, on the text alone.
            let named = path
                .rsplit_once('\\')
                .is_some_and(|(_, file)| same_path(file, STUB_FILE));
            if !named || !local_drive_path(path) {
                return false;
            }
            let Some(dir) = parent(path).filter(|d| d.len() > 2) else {
                return false;
            };
            let elsewhere = expected
                .and_then(parent)
                .is_none_or(|ours| !same_path(dir, ours));
            // Only now is the disk asked.
            elsewhere && matches!(folder(dir), OldFolder::Missing | OldFolder::AdminOnly)
        });
    let debugger = if ours {
        DebuggerValue::Ours
    } else if raw.debugger.is_none() && !foreign {
        DebuggerValue::Absent
    } else {
        DebuggerValue::Other {
            digest: other_digest(raw),
        }
    };
    IfeoRead {
        view: IfeoView {
            key_present: true,
            debugger,
        },
        stale_ours,
        only_debugger: raw.debugger.is_some() && !foreign && !raw.other_content,
    }
}

/// SHA-256 of what makes a view `Other`: the forms found and the root
/// value's type and bytes. A path or command, not a secret.
fn other_digest(raw: &RawIfeoKey) -> [u8; 32] {
    let mut input = vec![
        u8::from(raw.use_filter),
        u8::from(raw.monitor_process),
        u8::from(raw.filter_debugger),
    ];
    if let Some((ty, data)) = &raw.debugger {
        input.extend(op_proto::env::digest_input(*ty, data));
    }
    op_proto::win::sha256(&input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use op_proto::env::request_data;

    const STUB: &str = r"C:\Program Files\OxidePanel\oxide-redirect.exe";

    fn protected(dir: &str) -> OldFolder {
        let d = dir.to_uppercase();
        if d.contains("GONE") {
            OldFolder::Missing
        } else if d.starts_with(r"C:\PROGRAM FILES") {
            OldFolder::AdminOnly
        } else {
            OldFolder::Other
        }
    }

    fn with(value: &str) -> RawIfeoKey {
        RawIfeoKey {
            present: true,
            debugger: Some((REG_SZ, request_data(value))),
            ..RawIfeoKey::default()
        }
    }

    fn read(raw: &RawIfeoKey) -> IfeoRead {
        classify(raw, Some(STUB), &protected)
    }

    #[test]
    fn ours_is_the_quoted_stub_path_ignoring_case_and_nothing_else() {
        let r = read(&with(&format!("\"{STUB}\"")));
        assert!(r.is_ours() && r.only_debugger && !r.stale_ours);
        assert!(read(&with(&format!("\"{}\"", STUB.to_lowercase()))).is_ours());
        // Unterminated and multiply terminated forms read the same.
        let mut bare = with("");
        bare.debugger = Some((
            REG_SZ,
            format!("\"{STUB}\"")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
        ));
        assert!(read(&bare).is_ours());
        // Unquoted, with arguments, another type: not ours.
        for raw in [
            with(STUB),
            with(&format!("\"{STUB}\" /x")),
            RawIfeoKey {
                debugger: Some((2, request_data(&format!("\"{STUB}\"")))),
                ..with("")
            },
        ] {
            assert!(read(&raw).is_other(), "{raw:?}");
        }
        // With nothing known about the stub, nothing is ours.
        assert!(classify(&with(&format!("\"{STUB}\"")), None, &protected).is_other());
    }

    #[test]
    fn every_other_form_is_other_even_beside_our_value() {
        let ours = with(&format!("\"{STUB}\""));
        for raw in [
            RawIfeoKey {
                use_filter: true,
                ..ours.clone()
            },
            RawIfeoKey {
                monitor_process: true,
                ..ours.clone()
            },
            RawIfeoKey {
                filter_debugger: true,
                ..ours.clone()
            },
            RawIfeoKey {
                present: true,
                use_filter: true,
                ..RawIfeoKey::default()
            },
        ] {
            let r = read(&raw);
            assert!(r.is_other() && !r.stale_ours && !r.only_debugger, "{raw:?}");
        }
        // A plain foreign value is `Other`, and still the key's only value.
        let r = read(&with(r#""C:\Tools\viewer.exe""#));
        assert!(r.is_other() && !r.stale_ours && r.only_debugger);
    }

    #[test]
    fn absent_and_key_contents() {
        assert_eq!(read(&RawIfeoKey::default()).view, IfeoView::ABSENT);
        let empty = RawIfeoKey {
            present: true,
            other_content: true,
            ..RawIfeoKey::default()
        };
        let r = read(&empty);
        assert_eq!(r.view.debugger, DebuggerValue::Absent);
        assert!(r.view.key_present && !r.only_debugger);
        let mut shared = with(&format!("\"{STUB}\""));
        shared.other_content = true;
        let r = read(&shared);
        assert!(r.is_ours() && !r.only_debugger);
    }

    #[test]
    fn stale_ours_needs_our_file_name_another_protected_folder_and_quotes() {
        let old = r#""C:\Program Files (x86)\OxidePanel\oxide-redirect.exe""#;
        let r = read(&with(old));
        assert!(r.is_other() && r.stale_ours);
        // A removed install's folder: removable too (R1).
        let gone = r#""C:\Program Files\OxidePanel-gone\oxide-redirect.exe""#;
        assert!(read(&with(gone)).stale_ours);
        for value in [
            r#""C:\Users\me\Downloads\oxide-redirect.exe""#,
            r#""C:\Program Files\Other\viewer.exe""#,
            r"C:\Program Files (x86)\OxidePanel\oxide-redirect.exe",
            r#""C:\Program Files (x86)\OxidePanel\oxide-redirect.exe" /x"#,
        ] {
            assert!(!read(&with(value)).stale_ours, "{value}");
        }
        let foreign = RawIfeoKey {
            use_filter: true,
            ..with(old)
        };
        assert!(!read(&foreign).stale_ours);
    }

    /// A path from the registry reaches the disk check only when its text
    /// is a local drive path ending in our file name (C1).
    #[test]
    fn the_folder_is_asked_only_for_local_drive_paths() {
        let never = |dir: &str| -> OldFolder { panic!("asked about {dir}") };
        for value in [
            r#""\\host\share\OxidePanel\oxide-redirect.exe""#,
            r#""\\?\C:\Program Files\Old\oxide-redirect.exe""#,
            r#""\\.\C:\Old\oxide-redirect.exe""#,
            r#""C:oxide-redirect.exe""#,
            r#""C:\oxide-redirect.exe""#,
            r#""C:/Program Files/Old/oxide-redirect.exe""#,
            r#""C:\Program Files\..\Old\oxide-redirect.exe""#,
            r#""C:\Program Files\.\Old\oxide-redirect.exe""#,
            r#""C:\Program Files\\Old\oxide-redirect.exe""#,
            r#""C:\Program Files\Old\oxide-redirect.exe" /x"#,
            r#""C:\Program Files\Old\oxide-redirect.exe:stream""#,
            r#""C:\Program Files\Old\viewer.exe""#,
            r"C:\Program Files\Old\oxide-redirect.exe",
        ] {
            let r = classify(&with(value), Some(STUB), &never);
            assert!(r.is_other() && !r.stale_ours, "{value}");
        }
        assert!(local_drive_path(r"C:\Program Files\Old\oxide-redirect.exe"));
        assert!(!local_drive_path(r"\\host\share\x.exe"));
    }

    #[test]
    fn reserved_device_names_are_not_local_drive_paths() {
        // Reserved device names, in any case, with an extension or trailing
        // spaces, anywhere in the path: never a folder to look at.
        for dev in [
            r"C:\CON\oxide-redirect.exe",
            r"C:\Old\nul.txt\oxide-redirect.exe",
            r"C:\Old\Com1\oxide-redirect.exe",
            r"C:\Old\LPT9 \oxide-redirect.exe",
            "C:\\Old\\COM\u{b9}\\oxide-redirect.exe",
            r"C:\Old\conout$\oxide-redirect.exe",
            r"C:\Old\aux",
        ] {
            assert!(!local_drive_path(dev), "{dev}");
        }
        for fine in [
            r"C:\Console\x",
            r"C:\COM10\x",
            r"C:\NULL\x",
            r"C:\Old\LPT\x",
        ] {
            assert!(local_drive_path(fine), "{fine}");
        }
    }

    #[test]
    fn other_digests_tell_forms_and_values_apart() {
        let d = |raw: &RawIfeoKey| match read(raw).view.debugger {
            DebuggerValue::Other { digest } => digest,
            other => panic!("{other:?}"),
        };
        let a = with(r#""C:\a.exe""#);
        let b = with(r#""C:\b.exe""#);
        let a_filtered = RawIfeoKey {
            use_filter: true,
            ..a.clone()
        };
        assert_ne!(d(&a), d(&b));
        assert_ne!(d(&a), d(&a_filtered));
        assert_eq!(d(&a), d(&a.clone()));
    }
}
