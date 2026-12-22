//! Machine-wide environment variables (protocol 6, `docs/design/protocol-6.md`
//! part A): the wire types, the one text rule the UI and the helper share
//! (A.4), the canonical bytes of a stored value (A.5) and the name policy
//! (A.6).
//!
//! **Secrecy.** A value may be a secret. [`EnvText`] and [`EnvExpect`] print
//! `<redacted>` in `Debug` and have no `Display`; every refusal sentence
//! names a rule or the variable's name, never the value or a piece of it.

use serde::{Deserialize, Serialize};

/// Longest variable name accepted, in UTF-16 units.
pub const MAX_ENV_NAME_UNITS: usize = 255;
/// Longest value a request may carry, in UTF-16 units. Windows allows
/// 32,767, but one request must fit one frame: postcard sends UTF-8, at
/// most 3 bytes per unit, so 16,383 units take at most 49,149 bytes.
pub const MAX_ENV_VALUE_UNITS: usize = 16_383;

/// `REG_SZ`.
pub const REG_SZ: u32 = 1;
/// `REG_EXPAND_SZ`.
pub const REG_EXPAND_SZ: u32 = 2;

/// A machine variable's name: 1..=255 characters of printable ASCII
/// (U+0021..=U+007E) other than `=` and `%`. A strict subset of what Windows
/// accepts; names outside it are shown read-only.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvName(pub String);

impl EnvName {
    /// The A.4 name rule; the error names the rule.
    pub fn check(&self) -> Result<(), &'static str> {
        let s = &self.0;
        if s.is_empty() {
            return Err("must not be empty");
        }
        if s.len() > MAX_ENV_NAME_UNITS {
            return Err("longer than 255 characters");
        }
        if !s
            .bytes()
            .all(|c| (0x21..=0x7E).contains(&c) && c != b'=' && c != b'%')
        {
            return Err("only printable ASCII without spaces, '=' or '%'");
        }
        Ok(())
    }

    /// True if `other` is this name ignoring ASCII case (how Windows matches
    /// environment and registry value names).
    pub fn is(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }
}

/// `REG_SZ` or `REG_EXPAND_SZ`. Always explicit; the helper never picks or
/// changes it on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EnvKind {
    Plain,
    Expandable,
}

impl EnvKind {
    pub const fn reg_type(self) -> u32 {
        match self {
            EnvKind::Plain => REG_SZ,
            EnvKind::Expandable => REG_EXPAND_SZ,
        }
    }

    pub const fn from_reg_type(t: u32) -> Option<Self> {
        match t {
            REG_SZ => Some(EnvKind::Plain),
            REG_EXPAND_SZ => Some(EnvKind::Expandable),
            _ => None,
        }
    }
}

/// A value's text. Serialised as a plain string. `Debug` prints
/// `EnvText(<redacted>)`; there is no `Display`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvText(pub String);

impl std::fmt::Debug for EnvText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnvText(<redacted>)")
    }
}

/// A value to set: its kind and its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvValue {
    pub kind: EnvKind,
    pub text: EnvText,
}

/// What the UI last read, for the conflict guard: SHA-256 over
/// [`digest_input`] of the stored bytes. Crosses the pipe, never stored.
/// `Debug` redacts the digest.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvExpect {
    Absent,
    Present { kind: EnvKind, sha256: [u8; 32] },
}

impl std::fmt::Debug for EnvExpect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnvExpect::Absent => f.write_str("Absent"),
            EnvExpect::Present { kind, .. } => {
                write!(f, "Present {{ kind: {kind:?}, sha256: <redacted> }}")
            }
        }
    }
}

/// A machine variable as the journal and the UI may see it: never its data.
/// `digest` is HMAC-SHA256 under the helper's digest key ([`keyed_input`]),
/// `key_id` names that key ([`KEY_ID_LABEL`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EnvSnap {
    Absent,
    Present {
        kind: EnvKind,
        key_id: [u8; 8],
        digest: [u8; 32],
    },
}

/// The one text rule (A.4) for a value of `kind` under `name`, shared by
/// static validation and the helper's "editable" check (A.5). The error
/// names the rule, never the text.
pub fn check_env_text(name: &str, kind: EnvKind, text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        return Err("must not be empty");
    }
    if text.encode_utf16().count() > MAX_ENV_VALUE_UNITS {
        return Err("longer than 16383 characters");
    }
    if text.chars().any(char::is_control) {
        return Err("contains a control character");
    }
    if kind == EnvKind::Expandable && refers_to(text, name) {
        return Err("refers to its own variable");
    }
    let path_list = ["Path", "PATHEXT"]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name));
    if path_list && text.contains(['"', '<', '>', '|']) {
        return Err("contains a character a path list cannot hold (\" < > |)");
    }
    Ok(())
}

/// True if `text` contains `%name%`, ignoring ASCII case.
fn refers_to(text: &str, name: &str) -> bool {
    let needle = format!("%{name}%").to_ascii_uppercase();
    text.to_ascii_uppercase().contains(&needle)
}

/// The bytes a request writes: UTF-16LE of the text and one NUL unit (A.5
/// step 4).
pub fn request_data(text: &str) -> Vec<u8> {
    let mut out: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    out.extend([0, 0]);
    out
}

/// A stored value's text if it is **editable** (A.5 step 2): REG_SZ or
/// REG_EXPAND_SZ, even length, at most one NUL unit and only as the last
/// unit, valid UTF-16, and passing [`check_env_text`] for `name`. Anything
/// else is shown read-only and the helper refuses Set and Delete on it.
pub fn editable_text(name: &str, reg_type: u32, data: &[u8]) -> Option<(EnvKind, String)> {
    let kind = EnvKind::from_reg_type(reg_type)?;
    if !data.len().is_multiple_of(2) {
        return None;
    }
    let mut units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return None;
    }
    let text = String::from_utf16(&units).ok()?;
    check_env_text(name, kind, &text).ok()?;
    Some((kind, text))
}

/// What the UI's plain digest covers: `type (u32 LE) || data bytes exactly
/// as stored` (A.5 step 3).
pub fn digest_input(reg_type: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend(reg_type.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// What the keyed digest covers (A.7): a domain label, the name upper-cased
/// in ASCII as UTF-16LE with a NUL unit (names hold no NUL, so the split is
/// unambiguous), then [`digest_input`].
pub fn keyed_input(name: &str, reg_type: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + data.len());
    out.extend_from_slice(b"oxidepanel-env-v1\0");
    out.extend(
        name.to_ascii_uppercase()
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    out.extend([0, 0]);
    out.extend(digest_input(reg_type, data));
    out
}

/// Set or Delete refused: the stored value is not one OxidePanel can
/// restore exactly through the same path (A.5 step 2, A.6 step 2).
pub const ENV_NOT_EDITABLE: &str = "this variable can only be changed in Windows' own dialog";
/// Undo or redo refused: the digest key is missing, failing its check or
/// not the one the record was made with (A.7).
pub const ENV_UNCHECKABLE: &str = "this change can no longer be checked, so it is not undone";

/// HMAC input whose first 8 bytes of output are a key's id (A.7).
pub const KEY_ID_LABEL: &[u8] = b"oxidepanel-env-key-id";

/// Which row of the A.6 policy table a name falls in. Names match ignoring
/// ASCII case; the lists are closed, a name not listed is [`EnvClass::Other`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvClass {
    /// Selects code in other programs (runtime options, loaders, OxidePanel's
    /// own opt-ins): Set refused, Delete allowed.
    CodeLoading,
    /// Defined by Windows itself or relied on by its own programs (`ComSpec`,
    /// `windir`, `PSModulePath`, `SystemRoot`, `ProgramFiles*`, the per-user
    /// names, `PROCESSOR_*`, ...): Set and Delete refused.
    Windows,
    /// `Path`, `PATHEXT`, `TEMP`, `TMP`: Set allowed after the UI's extra
    /// confirmation, Delete refused.
    Essential,
    /// Everything else: Set allowed, Delete after the UI's confirmation.
    Other,
}

const CODE_LOADING: &[&str] = &[
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "DOTNET_STARTUP_HOOKS",
    "DOTNET_ADDITIONAL_DEPS",
    "DOTNET_SHARED_STORE",
    "__COMPAT_LAYER",
    "OPENSSL_CONF",
    "OPENSSL_ENGINES",
    "QT_PLUGIN_PATH",
];
const CODE_LOADING_PREFIXES: &[&str] = &["COR_", "CORECLR_", "OXIDEPANEL_"];

const WINDOWS: &[&str] = &[
    "ComSpec",
    "windir",
    "PSModulePath",
    "SystemRoot",
    "SystemDrive",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ProgramData",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "HOMESHARE",
    "USERNAME",
    "USERDOMAIN",
    "USERDOMAIN_ROAMINGPROFILE",
    "COMPUTERNAME",
    "LOGONSERVER",
    "OS",
    "DriverData",
    "NUMBER_OF_PROCESSORS",
];
const WINDOWS_PREFIXES: &[&str] = &["PROCESSOR_"];

const ESSENTIAL: &[&str] = &["Path", "PATHEXT", "TEMP", "TMP"];

/// The A.6 row for `name`.
pub fn env_class(name: &str) -> EnvClass {
    let listed = |l: &[&str]| l.iter().any(|n| n.eq_ignore_ascii_case(name));
    let prefixed = |l: &[&str]| {
        l.iter().any(|p| {
            name.len() >= p.len() && name.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
        })
    };
    if listed(WINDOWS) || prefixed(WINDOWS_PREFIXES) {
        EnvClass::Windows
    } else if listed(CODE_LOADING) || prefixed(CODE_LOADING_PREFIXES) {
        EnvClass::CodeLoading
    } else if listed(ESSENTIAL) {
        EnvClass::Essential
    } else {
        EnvClass::Other
    }
}

/// The refusal sentence for a forward Set (`delete == false`) or Delete of
/// `name`, or `None` if the policy allows it (A.6). Names the variable,
/// never a value.
pub fn env_refusal(name: &str, delete: bool) -> Option<String> {
    match (env_class(name), delete) {
        (EnvClass::CodeLoading, false) => Some(format!(
            "{name} can make programs run other code, so OxidePanel does not set it for the \
             whole machine; set it for your account only, or in Windows' own dialog"
        )),
        (EnvClass::Windows, _) => Some(format!(
            "Windows defines {name} and its own programs rely on it; OxidePanel does not \
             change or delete it"
        )),
        (EnvClass::Essential, true) => Some(format!(
            "Windows needs {name}; it can be edited but not deleted"
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "inv3nted-s3cret-VALUE";

    #[test]
    fn names() {
        for ok in ["Path", "MY_VAR", "ProgramFiles(x86)", "a", &"x".repeat(255)] {
            assert_eq!(EnvName(ok.into()).check(), Ok(()), "{ok}");
        }
        for bad in [
            "",
            &"x".repeat(256),
            "a b",
            "a=b",
            "=C:",
            "a%b",
            "a\u{7f}",
            "n\u{e4}me",
            "tab\t",
        ] {
            assert!(EnvName(bad.into()).check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn text_rule() {
        let ok = |n: &str, k, t: &str| check_env_text(n, k, t);
        assert_eq!(ok("X", EnvKind::Plain, SECRET), Ok(()));
        assert_eq!(ok("X", EnvKind::Plain, &"a".repeat(16_383)), Ok(()));
        for bad in ["", "a\rb", "a\nb", "a\tb", "a\0b", &"a".repeat(16_384)] {
            let e = ok("X", EnvKind::Plain, bad).unwrap_err();
            assert!(!e.contains(SECRET));
        }
        // Self-reference, case ignored, only when expandable.
        assert!(ok("Path", EnvKind::Expandable, r"C:\x;%path%").is_err());
        assert!(ok("Path", EnvKind::Plain, r"C:\x;%path%").is_ok());
        assert!(ok("MyVar", EnvKind::Expandable, "%MYVAR%x").is_err());
        assert!(ok("MyVar", EnvKind::Expandable, "%MyVarX%").is_ok());
        // Path lists refuse " < > |, allow & and ^.
        for c in ['"', '<', '>', '|'] {
            assert!(ok("PATHEXT", EnvKind::Plain, &format!(".A{c}")).is_err());
            assert!(ok("path", EnvKind::Plain, &format!(r"C:\a{c}")).is_err());
            assert!(ok("Other", EnvKind::Plain, &format!("a{c}")).is_ok());
        }
        assert!(ok("Path", EnvKind::Plain, r"C:\R&D;C:\a^b").is_ok());
        // Errors never carry the text.
        let e = ok("Path", EnvKind::Expandable, &format!("{SECRET}%PATH%")).unwrap_err();
        assert!(!e.contains(SECRET));
    }

    #[test]
    fn canonical_bytes() {
        let d = request_data("Ab");
        assert_eq!(d, [b'A', 0, b'b', 0, 0, 0]);
        assert_eq!(
            editable_text("X", REG_SZ, &d),
            Some((EnvKind::Plain, "Ab".into()))
        );
        // No terminator: still editable, but a different digest input.
        assert_eq!(
            editable_text("X", REG_EXPAND_SZ, &d[..4]),
            Some((EnvKind::Expandable, "Ab".into()))
        );
        assert_ne!(digest_input(REG_SZ, &d), digest_input(REG_SZ, &d[..4]));
        // Odd length, embedded NUL, lone surrogate, other types, empty.
        assert_eq!(editable_text("X", REG_SZ, &d[..5]), None);
        assert_eq!(editable_text("X", REG_SZ, &[b'A', 0, 0, 0, b'b', 0]), None);
        assert_eq!(editable_text("X", REG_SZ, &[0x00, 0xD8, 0, 0]), None);
        assert_eq!(editable_text("X", 4, &[1, 0, 0, 0]), None);
        assert_eq!(editable_text("X", 7, &d), None);
        assert_eq!(editable_text("X", REG_SZ, &[0, 0]), None);
        assert_eq!(editable_text("X", REG_SZ, &[]), None);
        // A stored value that breaks the text rule is not editable either.
        assert_eq!(editable_text("X", REG_SZ, &request_data("a\tb")), None);
        // The keyed input carries the name upper-cased, then the bytes.
        let k = keyed_input("path", REG_SZ, &d);
        assert!(k.starts_with(b"oxidepanel-env-v1\0P\0A\0T\0H\0\0\0\x01\0\0\0A\0"));
        assert_eq!(keyed_input("PATH", REG_SZ, &d), k);
    }

    #[test]
    fn policy_rows() {
        use EnvClass::*;
        for n in CODE_LOADING {
            assert_eq!(env_class(n), CodeLoading, "{n}");
            assert_eq!(env_class(&n.to_ascii_lowercase()), CodeLoading, "{n}");
            assert!(
                env_refusal(n, false)
                    .unwrap()
                    .contains("for your account only")
            );
            assert_eq!(env_refusal(n, true), None);
        }
        for n in [
            "COR_PROFILER",
            "cor_enable_profiling",
            "CORECLR_X",
            "OxidePanel_Allow",
        ] {
            assert_eq!(env_class(n), CodeLoading, "{n}");
        }
        for n in WINDOWS
            .iter()
            .chain(&["PROCESSOR_ARCHITECTURE", "Processor_Level"])
        {
            assert_eq!(env_class(n), Windows, "{n}");
            assert_eq!(env_class(&n.to_ascii_uppercase()), Windows, "{n}");
            assert!(env_refusal(n, false).is_some(), "{n}");
            assert!(env_refusal(n, true).is_some(), "{n}");
        }
        assert_eq!(env_class("programfiles(x86)"), Windows);
        for n in ESSENTIAL.iter().chain(&["path", "Temp"]) {
            assert_eq!(env_class(n), Essential, "{n}");
            assert_eq!(env_refusal(n, false), None);
            assert!(env_refusal(n, true).unwrap().contains("not deleted"));
        }
        for n in ["MY_VAR", "COR", "PROCESSOR", "OSX", "PATH2", "TEMPDIR"] {
            assert_eq!(env_class(n), Other, "{n}");
            assert_eq!(env_refusal(n, false), None);
            assert_eq!(env_refusal(n, true), None);
        }
    }

    #[test]
    fn debug_redacts_values_and_expected_digests() {
        let v = EnvValue {
            kind: EnvKind::Plain,
            text: EnvText(SECRET.into()),
        };
        let e = EnvExpect::Present {
            kind: EnvKind::Plain,
            sha256: [0xAB; 32],
        };
        let s = format!("{v:?} {e:?}");
        assert!(!s.contains(SECRET), "{s}");
        assert!(
            !s.contains("171") && !s.to_ascii_lowercase().contains("ab, ab"),
            "{s}"
        );
    }
}
