//! User and machine environment variables, and PATH as an ordered list.
//!
//! # Layout
//!
//! - This file: plain data and pure logic (validation, the PATH list, the
//!   journal encoding). Unit tested without Windows.
//! - [`EnvRead`]: side-effect-free reads, safe to run live.
//! - [`EnvWrite`]: every mutation. **User** scope is written by the UI
//!   process (`HKCU\Environment`). **Machine** scope is read-only in
//!   OxidePanel for now (owner decision): the real implementation answers
//!   [`EnvError::ReadOnly`], and pages offer "Edit in Windows" instead. No
//!   helper request exists for machine variables.
//! - [`EnvService`]: the object pages use. It validates, captures the prior
//!   state for undo, writes, broadcasts once and returns the
//!   [`op_core::NewChange`]. [`EnvApplier`] undoes those changes.
//! - [`FakeEnvironment`]: in-memory implementation for tests.
//!
//! The registry type is always preserved: a `REG_EXPAND_SZ` value keeps its
//! literal `%VAR%` text and type, and an expanded value is never saved.

mod fake;
#[cfg(windows)]
mod real;
mod service;

pub use fake::FakeEnvironment;
#[cfg(windows)]
pub use real::SystemEnvironment;
pub use service::{AREA_ENV, EnvApplier, EnvService};

use crate::Error;
use op_core::Value;

/// Which set of variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvScope {
    /// `HKCU\Environment`: this user only. Written by the UI process.
    User,
    /// The system-wide variables. Read-only in OxidePanel for now.
    Machine,
}

impl EnvScope {
    pub fn label(self) -> &'static str {
        match self {
            EnvScope::User => "User",
            EnvScope::Machine => "System",
        }
    }

    pub(crate) fn key_prefix(self) -> &'static str {
        match self {
            EnvScope::User => "user",
            EnvScope::Machine => "machine",
        }
    }
}

/// The registry type of a variable. Other types are not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvKind {
    /// `REG_SZ`: a literal string.
    Sz,
    /// `REG_EXPAND_SZ`: `%OTHER%` references are expanded when read.
    ExpandSz,
}

impl EnvKind {
    /// The kind a new variable should get: expandable only if it refers to
    /// another variable.
    pub fn infer(value: &str) -> EnvKind {
        if let Some(i) = value.find('%')
            && value[i + 1..].find('%').is_some_and(|j| j > 0)
        {
            return EnvKind::ExpandSz;
        }
        EnvKind::Sz
    }
}

/// One variable as stored.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvVar {
    pub name: String,
    /// The stored text. For [`EnvKind::ExpandSz`] this still holds `%VAR%`.
    pub value: String,
    pub kind: EnvKind,
}

impl std::fmt::Debug for EnvVar {
    /// The value may be a secret (a failed `assert_eq!` or a stray `{:?}`
    /// prints this): only its length is shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvVar")
            .field("name", &self.name)
            .field(
                "value",
                &format_args!("<{} chars>", self.value.chars().count()),
            )
            .field("kind", &self.kind)
            .finish()
    }
}

impl EnvVar {
    pub fn new(name: &str, value: &str, kind: EnvKind) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: value.into(),
            kind,
        }
    }

    /// True if this is the `PATH` variable (names compare case-insensitively).
    pub fn is_path(&self) -> bool {
        self.name.eq_ignore_ascii_case("path")
    }
}

/// The variable named `name` (case-insensitive) in `vars`.
pub fn find_var<'a>(vars: &'a [EnvVar], name: &str) -> Option<&'a EnvVar> {
    vars.iter().find(|v| v.name.eq_ignore_ascii_case(name))
}

/// Why an environment call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvError {
    /// System (machine) variables are read-only in OxidePanel: Windows'
    /// own dialog changes them.
    ReadOnly,
    /// Windows refused the write.
    AccessDenied(String),
    /// The variable does not exist.
    NotFound(String),
    /// Rejected before anything was written.
    Invalid(String),
    /// The stored value is no longer what the change expected.
    Conflict(String),
    /// A Windows call failed.
    Os(Error),
}

impl std::fmt::Display for EnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnvError::ReadOnly => f.write_str(
                "System variables are read only here. Use \"Edit in Windows\" to change them.",
            ),
            EnvError::AccessDenied(m) => write!(f, "Windows denied the change: {m}"),
            EnvError::NotFound(m) | EnvError::Invalid(m) | EnvError::Conflict(m) => f.write_str(m),
            EnvError::Os(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for EnvError {}

impl From<Error> for EnvError {
    fn from(e: Error) -> EnvError {
        EnvError::Os(e)
    }
}

/// A string value exactly as the registry holds it: its type and its raw
/// bytes (UTF-16LE, with or without a terminator, any length). The helper's
/// conflict guard hashes these bytes, so the page must too.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredValue {
    pub name: String,
    /// `REG_SZ` (1) or `REG_EXPAND_SZ` (2).
    pub reg_type: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for StoredValue {
    /// The bytes are a value, and may be a secret: never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredValue")
            .field("name", &self.name)
            .field("reg_type", &self.reg_type)
            .field("data", &format_args!("<{} bytes>", self.data.len()))
            .finish()
    }
}

const REG_SZ_TYPE: u32 = 1;
const REG_EXPAND_SZ_TYPE: u32 = 2;

impl StoredValue {
    /// The standard stored form of `var` (the text, then one NUL unit).
    pub fn from_var(var: &EnvVar) -> StoredValue {
        StoredValue {
            name: var.name.clone(),
            reg_type: match var.kind {
                EnvKind::Sz => REG_SZ_TYPE,
                EnvKind::ExpandSz => REG_EXPAND_SZ_TYPE,
            },
            data: var
                .value
                .encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect(),
        }
    }

    /// The variable these bytes read as: the text up to the first NUL (or
    /// the end, when there is no terminator), invalid UTF-16 replaced. Both
    /// the real reader and the fake use this, so they cannot drift.
    /// `None` for a type other than the two string types.
    pub fn to_var(&self) -> Option<EnvVar> {
        let kind = match self.reg_type {
            REG_SZ_TYPE => EnvKind::Sz,
            REG_EXPAND_SZ_TYPE => EnvKind::ExpandSz,
            _ => return None,
        };
        let units: Vec<u16> = self
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        Some(EnvVar {
            name: self.name.clone(),
            value: String::from_utf16_lossy(&units[..end]),
            kind,
        })
    }
}

/// Side-effect-free reads. Blocking: call off the UI thread.
pub trait EnvRead: Send + Sync {
    /// Every string variable of `scope`, in registry order. Non-string
    /// values are skipped. Types are preserved.
    fn list(&self, scope: EnvScope) -> Result<Vec<EnvVar>, Error>;

    /// The same variables with their exact stored bytes, in the same order.
    /// The default is the standard stored form of [`EnvRead::list`]; the
    /// registry readers override it with what is really there.
    fn stored(&self, scope: EnvScope) -> Result<Vec<StoredValue>, Error> {
        Ok(self
            .list(scope)?
            .iter()
            .map(StoredValue::from_var)
            .collect())
    }

    /// `value` with `%VAR%` references expanded for this process.
    fn expand(&self, value: &str) -> String;

    /// Whether `path` names an existing directory. May touch the disk (and a
    /// network share): call off the UI thread.
    fn dir_exists(&self, path: &str) -> bool;
}

/// Every mutation. Blocking.
pub trait EnvWrite: Send + Sync {
    /// Creates or replaces a variable, keeping `kind`. Does **not**
    /// broadcast: see [`EnvWrite::broadcast_change`].
    fn set(&self, scope: EnvScope, name: &str, value: &str, kind: EnvKind) -> Result<(), EnvError>;

    /// Removes a variable. Removing one that is absent is an error
    /// ([`EnvError::NotFound`]).
    fn remove(&self, scope: EnvScope, name: &str) -> Result<(), EnvError>;

    /// Tells running programs (Explorer first) that the environment changed:
    /// `WM_SETTINGCHANGE` with `"Environment"`. Programs already running
    /// keep their old copy; new ones see the change. May wait several
    /// seconds for a hung window: call once per batch, off the UI thread.
    fn broadcast_change(&self) -> Result<(), Error>;
}

// --- validation ----------------------------------------------------------

/// Longest variable name the registry-backed environment allows.
pub const MAX_NAME_LEN: usize = 255;
/// Longest value (UTF-16 units) a variable may hold.
pub const MAX_VALUE_LEN: usize = 32_767;
/// Above this length `cmd.exe` and many older programs truncate PATH.
pub const PATH_WARN_LEN: usize = 2_048;

/// Checks a variable name.
pub fn validate_name(name: &str) -> Result<(), EnvError> {
    if name.is_empty() {
        return Err(EnvError::Invalid("A variable needs a name.".into()));
    }
    if name.trim() != name {
        return Err(EnvError::Invalid(
            "A name cannot start or end with a space.".into(),
        ));
    }
    if name.chars().count() > MAX_NAME_LEN {
        return Err(EnvError::Invalid(format!(
            "A name can be at most {MAX_NAME_LEN} characters."
        )));
    }
    if name.contains('=') {
        return Err(EnvError::Invalid("A name cannot contain \"=\".".into()));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(EnvError::Invalid(
            "A name cannot contain control characters.".into(),
        ));
    }
    Ok(())
}

/// Checks a value.
pub fn validate_value(value: &str) -> Result<(), EnvError> {
    if value.encode_utf16().count() > MAX_VALUE_LEN {
        return Err(EnvError::Invalid(format!(
            "A value can be at most {MAX_VALUE_LEN} characters."
        )));
    }
    if value.contains('\0') {
        return Err(EnvError::Invalid("A value cannot contain NUL.".into()));
    }
    Ok(())
}

// --- journal encoding ----------------------------------------------------

/// The state of one variable for the journal: `Absent`, or text starting
/// with `S:` (`REG_SZ`) or `E:` (`REG_EXPAND_SZ`) followed by the value.
pub fn encode_state(var: Option<&EnvVar>) -> Value {
    match var {
        None => Value::Absent,
        Some(v) => {
            let tag = match v.kind {
                EnvKind::Sz => "S:",
                EnvKind::ExpandSz => "E:",
            };
            Value::Text(format!("{tag}{}", v.value))
        }
    }
}

/// The inverse of [`encode_state`]; `None` if the value is malformed.
pub fn decode_state(v: &Value) -> Option<Option<(EnvKind, String)>> {
    match v {
        Value::Absent => Some(None),
        Value::Text(t) => {
            let (kind, rest) = if let Some(r) = t.strip_prefix("S:") {
                (EnvKind::Sz, r)
            } else {
                (EnvKind::ExpandSz, t.strip_prefix("E:")?)
            };
            Some(Some((kind, rest.to_string())))
        }
        _ => None,
    }
}

// --- PATH as a list ------------------------------------------------------

/// Splits a PATH-like value on `;`, keeping empty segments and the exact text
/// of every segment. A `;` inside double quotes belongs to the segment.
/// Joining the result with [`join_path`] gives back the original text.
pub fn split_path(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Joins entries with `;`.
pub fn join_path(entries: &[String]) -> String {
    entries.join(";")
}

/// One PATH entry with what the page highlights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathEntry {
    /// The text as stored (may hold `%VAR%`).
    pub raw: String,
    /// `raw` with variables expanded and quotes removed.
    pub expanded: String,
    /// An empty segment (stray `;`).
    pub empty: bool,
    /// An earlier entry points at the same folder.
    pub duplicate: bool,
    /// The folder does not exist.
    pub missing: bool,
}

fn normalise_for_compare(expanded: &str) -> String {
    let t = expanded.trim().trim_matches('"').trim();
    t.trim_end_matches(['\\', '/']).to_lowercase()
}

/// Works out the flags of every entry. `expand` and `exists` come from an
/// [`EnvRead`]; `exists` is called once per distinct non-empty folder.
pub fn analyse_path(
    entries: &[String],
    expand: &dyn Fn(&str) -> String,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<PathEntry> {
    let mut seen: Vec<String> = Vec::new();
    let mut checked: Vec<(String, bool)> = Vec::new();
    entries
        .iter()
        .map(|raw| {
            let expanded = expand(raw).trim().trim_matches('"').to_string();
            let empty = raw.trim().is_empty();
            if empty {
                return PathEntry {
                    raw: raw.clone(),
                    expanded,
                    empty: true,
                    duplicate: false,
                    missing: false,
                };
            }
            let key = normalise_for_compare(&expanded);
            let duplicate = seen.contains(&key);
            if !duplicate {
                seen.push(key.clone());
            }
            let missing = match checked.iter().find(|(k, _)| *k == key) {
                Some((_, e)) => !*e,
                None => {
                    let e = exists(&expanded);
                    checked.push((key, e));
                    !e
                }
            };
            PathEntry {
                raw: raw.clone(),
                expanded,
                empty: false,
                duplicate,
                missing,
            }
        })
        .collect()
}

/// Moves the entry at `from` so it ends up at index `to`. Out-of-range
/// indices do nothing.
pub fn move_entry(entries: &mut Vec<String>, from: usize, to: usize) {
    if from >= entries.len() || to >= entries.len() || from == to {
        return;
    }
    let e = entries.remove(from);
    entries.insert(to, e);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, terminator: bool) -> Vec<u8> {
        text.encode_utf16()
            .chain(terminator.then_some(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn stored_values_read_as_the_registry_reader_reads_them() {
        let sv = |data: Vec<u8>| StoredValue {
            name: "X".into(),
            reg_type: 1,
            data,
        };
        // The standard form round-trips.
        let var = EnvVar::new("X", "C:\\a;C:\\b", EnvKind::ExpandSz);
        assert_eq!(StoredValue::from_var(&var).to_var(), Some(var));
        // No terminator: the whole text.
        assert_eq!(sv(utf16("abc", false)).to_var().unwrap().value, "abc");
        // An embedded NUL: the text up to it.
        let mut d = utf16("ab", true);
        d.extend(utf16("cd", true));
        assert_eq!(sv(d).to_var().unwrap().value, "ab");
        // An odd length drops the half unit; a lone surrogate is replaced.
        let mut d = utf16("ab", false);
        d.push(0x41);
        assert_eq!(sv(d).to_var().unwrap().value, "ab");
        assert_eq!(
            sv(vec![0x00, 0xD8, 0, 0]).to_var().unwrap().value,
            "\u{FFFD}"
        );
        // Other registry types are not strings.
        let other = StoredValue {
            name: "X".into(),
            reg_type: 4,
            data: vec![1, 0, 0, 0],
        };
        assert_eq!(other.to_var(), None);
        // Debug never prints the bytes.
        assert!(!format!("{:?}", sv(utf16("hunter2", true))).contains("hunter2"));
    }

    #[test]
    fn the_fake_returns_what_it_was_given_byte_for_byte() {
        let f = FakeEnvironment::with_fixture();
        // Untouched values come back in the standard form.
        let all = f.stored(EnvScope::Machine).unwrap();
        let listed = f.list(EnvScope::Machine).unwrap();
        assert_eq!(all.len(), listed.len());
        assert_eq!(all[0], StoredValue::from_var(&listed[0]));
        // A value stored without a terminator keeps its bytes, and reads as
        // the real reader reads it.
        f.set_machine_stored("CONTOSO_RAW", 1, &utf16("raw", false));
        let raw = f
            .stored(EnvScope::Machine)
            .unwrap()
            .into_iter()
            .find(|s| s.name == "CONTOSO_RAW")
            .unwrap();
        assert_eq!(raw.data, utf16("raw", false));
        assert_eq!(
            f.var(EnvScope::Machine, "contoso_raw").unwrap().value,
            "raw"
        );
        // Setting it again replaces it.
        f.set_machine_stored("contoso_raw", 2, &utf16("x", true));
        assert_eq!(
            f.stored(EnvScope::Machine)
                .unwrap()
                .iter()
                .filter(|s| s.name.eq_ignore_ascii_case("contoso_raw"))
                .count(),
            1
        );
    }

    /// Reads the real system variables (read only, nothing written, nothing
    /// printed): the two readers agree and every value is a string type.
    #[cfg(windows)]
    #[test]
    fn the_real_reader_lists_and_stores_the_same_variables() {
        let real = SystemEnvironment;
        let listed = real.list(EnvScope::Machine).unwrap();
        let stored = real.stored(EnvScope::Machine).unwrap();
        assert_eq!(listed.len(), stored.len());
        for (i, (l, s)) in listed.iter().zip(&stored).enumerate() {
            // `assert!`, and the index only: a failure must not print a value.
            assert!(
                s.to_var().as_ref() == Some(l),
                "variable {i} reads differently the second time"
            );
        }
        assert!(find_var(&listed, "Path").is_some());
    }

    #[test]
    fn a_variable_never_prints_its_value() {
        let v = EnvVar::new("API_KEY", "hunter2-not-a-real-secret", EnvKind::Sz);
        let text = format!("{v:?} {:?}", Some(&v));
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("API_KEY") && text.contains("chars"));
        let s = StoredValue::from_var(&v);
        assert!(!format!("{s:?}").contains("hunter2"));
    }

    #[test]
    fn kind_inference() {
        assert_eq!(EnvKind::infer("C:\\x"), EnvKind::Sz);
        assert_eq!(EnvKind::infer("%USERPROFILE%\\bin"), EnvKind::ExpandSz);
        assert_eq!(EnvKind::infer("100%"), EnvKind::Sz);
        assert_eq!(EnvKind::infer(""), EnvKind::Sz);
    }

    #[test]
    fn name_validation() {
        assert!(validate_name("JAVA_HOME").is_ok());
        assert!(validate_name("My Var").is_ok());
        for bad in ["", " x", "x ", "a=b", "a\0b", "a\nb"] {
            assert!(
                matches!(validate_name(bad), Err(EnvError::Invalid(_))),
                "{bad:?}"
            );
        }
        assert!(validate_name(&"n".repeat(255)).is_ok());
        assert!(validate_name(&"n".repeat(256)).is_err());
    }

    #[test]
    fn value_validation() {
        assert!(validate_value("").is_ok());
        assert!(validate_value(&"v".repeat(MAX_VALUE_LEN)).is_ok());
        assert!(validate_value(&"v".repeat(MAX_VALUE_LEN + 1)).is_err());
        assert!(validate_value("a\0b").is_err());
    }

    #[test]
    fn path_round_trips_byte_for_byte() {
        for s in [
            "",
            "C:\\a;C:\\b",
            "C:\\a;;C:\\b;",
            ";",
            ";;",
            "\"C:\\Program Files;x\\bin\";C:\\b",
            "\"unbalanced;C:\\b",
            "%SystemRoot%\\system32;%SystemRoot%;",
        ] {
            assert_eq!(join_path(&split_path(s)), s, "{s:?}");
        }
    }

    #[test]
    fn path_split_keeps_empty_and_quoted_segments() {
        assert_eq!(split_path("a;;b;"), ["a", "", "b", ""]);
        assert_eq!(
            split_path("\"C:\\a;b\";c"),
            ["\"C:\\a;b\"".to_string(), "c".to_string()]
        );
        assert!(split_path("").is_empty());
    }

    #[test]
    fn analysis_marks_empty_duplicate_and_missing() {
        let entries: Vec<String> = [
            "C:\\Tools",
            "",
            "c:\\tools\\",
            "%HOME%\\gone",
            "\"C:\\Tools\"",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let expand = |s: &str| s.replace("%HOME%", "C:\\Users\\contoso");
        let calls = std::cell::Cell::new(0);
        let exists = |p: &str| {
            calls.set(calls.get() + 1);
            p.eq_ignore_ascii_case("C:\\Tools") || p.eq_ignore_ascii_case("c:\\tools\\")
        };
        let a = analyse_path(&entries, &expand, &exists);
        assert!(!a[0].duplicate && !a[0].missing && !a[0].empty);
        assert!(a[1].empty && !a[1].duplicate && !a[1].missing);
        assert!(a[2].duplicate && !a[2].missing, "trailing slash and case");
        assert_eq!(a[3].expanded, "C:\\Users\\contoso\\gone");
        assert!(a[3].missing && !a[3].duplicate);
        assert!(a[4].duplicate, "quotes are ignored when comparing");
        assert_eq!(a[4].expanded, "C:\\Tools");
        assert_eq!(calls.get(), 2, "one disk check per distinct folder");
    }

    #[test]
    fn move_entry_reorders() {
        let mut v: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        move_entry(&mut v, 3, 0);
        assert_eq!(v, ["d", "a", "b", "c"]);
        move_entry(&mut v, 0, 2);
        assert_eq!(v, ["a", "b", "d", "c"]);
        move_entry(&mut v, 9, 0);
        move_entry(&mut v, 0, 9);
        assert_eq!(v, ["a", "b", "d", "c"]);
    }

    #[test]
    fn state_encoding_round_trips() {
        let v = EnvVar::new("P", "%X%;y", EnvKind::ExpandSz);
        let enc = encode_state(Some(&v));
        assert_eq!(
            decode_state(&enc),
            Some(Some((EnvKind::ExpandSz, "%X%;y".into())))
        );
        assert_eq!(decode_state(&encode_state(None)), Some(None));
        let s = EnvVar::new("P", "", EnvKind::Sz);
        assert_eq!(
            decode_state(&encode_state(Some(&s))),
            Some(Some((EnvKind::Sz, String::new())))
        );
        assert_eq!(decode_state(&Value::Text("nope".into())), None);
        assert_eq!(decode_state(&Value::Bool(true)), None);
    }

    #[test]
    fn find_var_ignores_case() {
        let vars = vec![EnvVar::new("Path", "x", EnvKind::Sz)];
        assert!(find_var(&vars, "PATH").is_some());
        assert!(vars[0].is_path());
        assert!(find_var(&vars, "TEMP").is_none());
    }
}
