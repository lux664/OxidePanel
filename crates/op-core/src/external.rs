//! Targets outside OxidePanel that come from the compiled-in settings index:
//! Control Panel items by canonical name, `.cpl` applets, `.msc` consoles,
//! programs and protocol URLs.
//!
//! These are *opaque handles*. Their fields are private and the only
//! constructors are `pub(crate)` `const fn`s used by the generated index
//! table, which validate the shape at compile time (a malformed table row
//! fails the build). Code outside `op-core` cannot build one from a string,
//! so nothing the user typed or a file supplied can reach a launcher. The
//! launcher also re-checks that a target is a member of the compiled-in
//! table before it opens anything (see `op_core::index::is_listed`).

// ---- const string helpers ---------------------------------------------------

/// `s` starts with `p`; returns the rest.
const fn strip_prefix<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let (sb, pb) = (s.as_bytes(), p.as_bytes());
    if sb.len() < pb.len() {
        return None;
    }
    let mut i = 0;
    while i < pb.len() {
        if sb[i] != pb[i] {
            return None;
        }
        i += 1;
    }
    let (_, rest) = sb.split_at(pb.len());
    // `p` matched byte for byte; the callers pass ASCII prefixes, so the rest
    // is valid UTF-8. A non-ASCII `p` that splits a char returns `None`.
    match str::from_utf8(rest) {
        Ok(r) => Some(r),
        Err(_) => None,
    }
}

const fn strip_suffix<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let (sb, pb) = (s.as_bytes(), p.as_bytes());
    if sb.len() < pb.len() {
        return None;
    }
    let cut = sb.len() - pb.len();
    let mut i = 0;
    while i < pb.len() {
        if sb[cut + i] != pb[i] {
            return None;
        }
        i += 1;
    }
    let (head, _) = sb.split_at(cut);
    match str::from_utf8(head) {
        Ok(r) => Some(r),
        Err(_) => None,
    }
}

/// Byte classes the validators accept.
#[derive(Clone, Copy)]
enum Class {
    /// `[A-Za-z0-9]`
    Alnum,
    /// `[A-Za-z0-9_-]`
    Stem,
    /// `[0-9]`
    Digit,
    /// `[a-z0-9/-]`
    Url,
    /// Argument characters: letters, digits, space and `_ . , : \ / { } -`.
    /// No quotes and no shell metacharacters, so an argument can be quoted by
    /// wrapping it in double quotes when it holds a space.
    Arg,
}

const fn in_class(c: Class, b: u8) -> bool {
    match c {
        Class::Alnum => b.is_ascii_alphanumeric(),
        Class::Stem => b.is_ascii_alphanumeric() || b == b'_' || b == b'-',
        Class::Digit => b.is_ascii_digit(),
        Class::Url => b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'/',
        Class::Arg => {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b' ' | b'_' | b'.' | b',' | b':' | b'\\' | b'/' | b'{' | b'}' | b'-'
                )
        }
    }
}

const fn all_bytes(s: &str, c: Class) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !in_class(c, b[i]) {
            return false;
        }
        i += 1;
    }
    true
}

/// A file name `<stem><ext>` where the stem is `[A-Za-z0-9_-]+`.
const fn is_file_name(s: &str, ext: &str) -> bool {
    match strip_suffix(s, ext) {
        Some(stem) => !stem.is_empty() && all_bytes(stem, Class::Stem),
        None => false,
    }
}

const fn is_arg(s: &str) -> bool {
    !s.is_empty() && all_bytes(s, Class::Arg)
}

const fn all_args(args: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        if !is_arg(args[i]) {
            return false;
        }
        i += 1;
    }
    true
}

// ---- Control Panel item by canonical name -----------------------------------

/// A classic Control Panel item opened as `control.exe /name <name>`, with an
/// optional `/page <page>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ControlPanelName {
    name: &'static str,
    page: Option<&'static str>,
}

impl ControlPanelName {
    pub(crate) const fn new(name: &'static str, page: Option<&'static str>) -> Self {
        let v = ControlPanelName { name, page };
        assert!(v.is_well_formed(), "malformed control panel name");
        v
    }

    /// The canonical name, for example `Microsoft.Sound`.
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// The `/page` argument, if any.
    pub const fn page(self) -> Option<&'static str> {
        self.page
    }

    /// `Microsoft.<alphanumerics>`, and a page that is alphanumeric.
    pub const fn is_well_formed(self) -> bool {
        let name_ok = match strip_prefix(self.name, "Microsoft.") {
            Some(rest) => !rest.is_empty() && all_bytes(rest, Class::Alnum),
            None => false,
        };
        let page_ok = match self.page {
            Some(p) => !p.is_empty() && all_bytes(p, Class::Alnum),
            None => true,
        };
        name_ok && page_ok
    }

    /// The argument string for `control.exe`, built from the table only.
    pub fn control_exe_args(self) -> String {
        match self.page {
            Some(p) => format!("/name {} /page {}", self.name, p),
            None => format!("/name {}", self.name),
        }
    }
}

// ---- .cpl applet -------------------------------------------------------------

/// A `.cpl` applet opened as `control.exe <file><tab>`, where the optional
/// tab is the long-standing `,,N` suffix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CplApplet {
    file: &'static str,
    tab: Option<&'static str>,
}

impl CplApplet {
    pub(crate) const fn new(file: &'static str, tab: Option<&'static str>) -> Self {
        let v = CplApplet { file, tab };
        assert!(v.is_well_formed(), "malformed cpl applet");
        v
    }

    /// The file name, for example `mmsys.cpl`.
    pub const fn file(self) -> &'static str {
        self.file
    }

    /// The tab suffix, for example `,,1`.
    pub const fn tab(self) -> Option<&'static str> {
        self.tab
    }

    /// `<stem>.cpl`, and a tab of the form `,,<digits>`.
    pub const fn is_well_formed(self) -> bool {
        let tab_ok = match self.tab {
            Some(t) => match strip_prefix(t, ",,") {
                Some(d) => !d.is_empty() && d.len() <= 2 && all_bytes(d, Class::Digit),
                None => false,
            },
            None => true,
        };
        is_file_name(self.file, ".cpl") && tab_ok
    }

    /// The single argument for `control.exe`: file and tab with no space.
    pub fn control_exe_args(self) -> String {
        match self.tab {
            Some(t) => format!("{}{}", self.file, t),
            None => self.file.to_string(),
        }
    }
}

// ---- .msc console -----------------------------------------------------------

/// A Microsoft Management Console file in `System32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MscConsole {
    file: &'static str,
}

impl MscConsole {
    pub(crate) const fn new(file: &'static str) -> Self {
        let v = MscConsole { file };
        assert!(v.is_well_formed(), "malformed msc file");
        v
    }

    /// The file name, for example `services.msc`.
    pub const fn file(self) -> &'static str {
        self.file
    }

    /// `<stem>.msc`.
    pub const fn is_well_formed(self) -> bool {
        is_file_name(self.file, ".msc")
    }
}

// ---- program ----------------------------------------------------------------

/// A program in the Windows folders (`System32`, then the Windows folder)
/// with fixed arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProgramCommand {
    exe: &'static str,
    args: &'static [&'static str],
}

impl ProgramCommand {
    pub(crate) const fn new(exe: &'static str, args: &'static [&'static str]) -> Self {
        let v = ProgramCommand { exe, args };
        assert!(v.is_well_formed(), "malformed program command");
        v
    }

    /// The file name, for example `regedit.exe`. Never a path.
    pub const fn exe(self) -> &'static str {
        self.exe
    }

    /// The arguments, each a separate argument.
    pub const fn args(self) -> &'static [&'static str] {
        self.args
    }

    /// `<stem>.exe` and arguments from the restricted character set.
    pub const fn is_well_formed(self) -> bool {
        is_file_name(self.exe, ".exe") && all_args(self.args)
    }

    /// The parameter string: arguments joined by spaces, each wrapped in
    /// double quotes if it contains a space. Arguments cannot contain quotes.
    pub fn parameters(self) -> String {
        let mut out = String::new();
        for (i, a) in self.args.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            if a.contains(' ') {
                out.push('"');
                out.push_str(a);
                out.push('"');
            } else {
                out.push_str(a);
            }
        }
        out
    }
}

// ---- protocol URL -----------------------------------------------------------

/// URL schemes the index may open. Each is a Windows-provided handler.
pub const PROTOCOL_SCHEMES: &[&str] = &[
    "ms-availablenetworks",
    "ms-screenclip",
    "ms-settings-connectabledevices",
    "ms-settings-displays-topology",
    "ms-windows-store",
    "windowsdefender",
];

/// A URL for a Windows protocol handler, such as `windowsdefender://threat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProtocolUri {
    uri: &'static str,
}

impl ProtocolUri {
    pub(crate) const fn new(uri: &'static str) -> Self {
        let v = ProtocolUri { uri };
        assert!(v.is_well_formed(), "malformed protocol uri");
        v
    }

    /// The full URL.
    pub const fn as_str(self) -> &'static str {
        self.uri
    }

    /// `<known scheme>:` followed by `[a-z0-9/-]*`.
    pub const fn is_well_formed(self) -> bool {
        let mut i = 0;
        while i < PROTOCOL_SCHEMES.len() {
            let scheme = PROTOCOL_SCHEMES[i];
            if let Some(rest) = strip_prefix(self.uri, scheme)
                && let Some(rest) = strip_prefix(rest, ":")
            {
                return all_bytes(rest, Class::Url);
            }
            i += 1;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_panel_names() {
        let ok = ControlPanelName::new("Microsoft.Sound", None);
        assert_eq!(ok.control_exe_args(), "/name Microsoft.Sound");
        let page = ControlPanelName::new("Microsoft.WindowsFirewall", Some("pageConfigureApps"));
        assert_eq!(
            page.control_exe_args(),
            "/name Microsoft.WindowsFirewall /page pageConfigureApps"
        );
        for bad in ["Microsoft.", "Sound", "Microsoft.A B", "Microsoft.A&b"] {
            let c = ControlPanelName {
                name: bad,
                page: None,
            };
            assert!(!c.is_well_formed(), "{bad}");
        }
    }

    #[test]
    fn cpl_applets() {
        let c = CplApplet::new("mmsys.cpl", Some(",,1"));
        assert_eq!(c.control_exe_args(), "mmsys.cpl,,1");
        assert_eq!(
            CplApplet::new("ncpa.cpl", None).control_exe_args(),
            "ncpa.cpl"
        );
        for (f, t) in [
            ("a b.cpl", None),
            ("..\\x.cpl", None),
            ("x.exe", None),
            (".cpl", None),
            ("x.cpl", Some(",,")),
            ("x.cpl", Some(" ,,1")),
            ("x.cpl", Some(",,1&calc")),
        ] {
            assert!(!CplApplet { file: f, tab: t }.is_well_formed(), "{f} {t:?}");
        }
    }

    #[test]
    fn programs_and_args() {
        let p = ProgramCommand::new("explorer.exe", &["shell:common startup"]);
        assert_eq!(p.parameters(), "\"shell:common startup\"");
        let p = ProgramCommand::new(
            "rundll32.exe",
            &["shell32.dll,Control_RunDLL", "hotplug.dll"],
        );
        assert_eq!(p.parameters(), "shell32.dll,Control_RunDLL hotplug.dll");
        for (exe, args) in [
            ("..\\evil.exe", &[][..]),
            ("C:\\x.exe", &[]),
            ("x.exe", &["a\"b"]),
            ("x.exe", &["a&b"]),
            ("x.exe", &["a|b"]),
            ("x.exe", &["%PATH%"]),
            ("x.exe", &[""]),
            ("x.bat", &[]),
        ] {
            assert!(
                !ProgramCommand { exe, args }.is_well_formed(),
                "{exe} {args:?}"
            );
        }
    }

    #[test]
    fn protocol_uris() {
        for ok in [
            "windowsdefender:",
            "windowsdefender://threat",
            "ms-settings-connectabledevices:devicediscovery",
        ] {
            assert!(ProtocolUri { uri: ok }.is_well_formed(), "{ok}");
        }
        for bad in [
            "http://example.com",
            "file:///c:/x",
            "windowsdefender://a b",
            "windowsdefender://A",
            "javascript:alert",
            "cmd:",
        ] {
            assert!(!ProtocolUri { uri: bad }.is_well_formed(), "{bad}");
        }
    }

    #[test]
    fn msc() {
        assert!(MscConsole::new("services.msc").is_well_formed());
        assert!(!MscConsole { file: "x.exe" }.is_well_formed());
        assert!(!MscConsole { file: "a\\b.msc" }.is_well_formed());
    }
}
