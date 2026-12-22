//! What Control Panel was asked for. Pure: no I/O, no allocation of
//! anything that is later run. Unknown, malformed or hostile input is
//! [`Route::NotOurs`], which the caller passes to the real Control Panel.
//!
//! Grammar (research `control-panel-redirect.md` 4.1): nothing (home);
//! `/name <canonical>` or `-name <canonical>`; `<file>.cpl[,applet[,tab]]`
//! (bare or quoted, a bare name or a path in the system folder); a legacy
//! keyword. Only the plain form of an item opens OxidePanel: a `/page`, an
//! applet or a tab always passes through, because OxidePanel's page may not
//! hold that sub-page (the more conservative reading of 4.2's proposal).
//! Items 4.2 marks "Personal and devices / pass" (Date and Time, Region)
//! pass through too, until the owner decides.

/// Longest command line tail this program reads as Control Panel input.
/// Anything longer is passed through untouched.
pub const MAX_INPUT: usize = 2048;

/// The `.cpl` verb's arguments after the program, as Switch A writes them
/// (op-app `redirect::cpl::VERB_ARGS` holds the same text; a test checks).
pub const VERB_ARGS: &str = r#" --cpl "%1",%*"#;

/// How this program was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invocation<'a> {
    /// Through IFEO: `original` is `control.exe`'s own command line,
    /// verbatim (its first token is the `control.exe` the caller named).
    Control { original: &'a str },
    /// Through the per-user `.cpl` verb (Switch A): `tail` is what followed
    /// `--cpl `, verbatim (the verb's `"%1",%*`).
    CplVerb { tail: &'a str },
}

/// Where a start goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// An OxidePanel page (`None`: OxidePanel's home). The id comes from
    /// the tables below, never from the input.
    Page(Option<&'static str>),
    /// Not something OxidePanel opens: the real Control Panel gets it.
    NotOurs,
}

/// Canonical names (`/name`) OxidePanel has a page for. Matched ignoring
/// ASCII case. Every other name passes through.
pub const CANONICAL: &[(&str, &str)] = &[
    ("Microsoft.Keyboard", "devices.input"),
    ("Microsoft.Mouse", "devices.input"),
    ("Microsoft.NetworkAndSharingCenter", "network.overview"),
    ("Microsoft.PowerOptions", "system.power"),
    ("Microsoft.ProgramsAndFeatures", "apps.installed"),
    ("Microsoft.Sound", "devices.sound"),
    ("Microsoft.System", "system.info"),
];

/// Deprecated canonical names Microsoft documents as aliases, normalised
/// before the lookup (only those whose target is in [`CANONICAL`]; none
/// is today: `Microsoft.RegionalAndLanguageOptions` would be, once Region
/// is routed).
pub const ALIASES: &[(&str, &str)] = &[];

/// `.cpl` files in the system folder OxidePanel has a page for, opened
/// with no applet and no tab.
pub const CPL: &[(&str, &str)] = &[
    ("appwiz.cpl", "apps.installed"),
    ("main.cpl", "devices.input"),
    ("mmsys.cpl", "devices.sound"),
    ("ncpa.cpl", "network.overview"),
    ("powercfg.cpl", "system.power"),
];

/// Legacy keywords (research 4.4) whose target OxidePanel has a page for.
pub const KEYWORDS: &[(&str, &str)] = &[
    ("keyboard", "devices.input"),
    ("mouse", "devices.input"),
    ("netconnections", "network.overview"),
    ("system", "system.info"),
];

/// Splits off the first token, Windows style: a token that starts with a
/// quote runs to the next quote (and may be glued to what follows, as in
/// `"C:\WINDOWS\System32\control.exe"/name X`); otherwise it runs to the
/// next space or tab. Returns the token without quotes and the rest.
/// `None` if a quote is never closed.
pub fn first_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start_matches([' ', '\t']);
    if let Some(inner) = s.strip_prefix('"') {
        let end = inner.find('"')?;
        Some((&inner[..end], &inner[end + 1..]))
    } else {
        let end = s.find([' ', '\t']).unwrap_or(s.len());
        Some((&s[..end], &s[end..]))
    }
}

/// Reads this program's own command line (`GetCommandLineW`): its own
/// token first, then either `--cpl <tail>` or `control.exe`'s line.
pub fn invocation(own: &str) -> Option<Invocation<'_>> {
    let (_, rest) = first_token(own)?;
    let rest = rest.trim_start_matches([' ', '\t']);
    if let Some(tail) = rest.strip_prefix("--cpl")
        && (tail.is_empty() || tail.starts_with([' ', '\t']))
    {
        return Some(Invocation::CplVerb {
            tail: tail.trim_start_matches([' ', '\t']),
        });
    }
    Some(Invocation::Control { original: rest })
}

/// The route for an invocation. `system_dirs` are the folders whose
/// `.cpl` files count (the system folder and `SysWOW64`), without a
/// trailing backslash.
pub fn route(inv: Invocation<'_>, system_dirs: &[&str]) -> Route {
    match inv {
        Invocation::Control { original } => {
            if !plain_input(original) {
                return Route::NotOurs;
            }
            let Some((first, args)) = first_token(original) else {
                return Route::NotOurs;
            };
            if !is_control(first) {
                return Route::NotOurs;
            }
            control_args(args, system_dirs)
        }
        Invocation::CplVerb { tail } => {
            if !plain_input(tail) {
                return Route::NotOurs;
            }
            match tokens(tail).as_deref() {
                Some([spec]) => cpl(spec, system_dirs),
                _ => Route::NotOurs,
            }
        }
    }
}

/// Short enough, and nothing but printable characters, spaces and tabs.
fn plain_input(s: &str) -> bool {
    s.len() <= MAX_INPUT && !s.chars().any(|c| c.is_control() && c != '\t')
}

/// The caller named `control` or `control.exe`, bare or as a path.
fn is_control(token: &str) -> bool {
    let name = token.rsplit(['\\', '/']).next().unwrap_or(token);
    name.eq_ignore_ascii_case("control.exe") || name.eq_ignore_ascii_case("control")
}

/// Splits arguments on spaces and tabs; a quote groups and is dropped.
/// `None` if a quote is never closed.
fn tokens(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            ' ' | '\t' if !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if any {
        out.push(cur);
    }
    Some(out)
}

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| *v)
}

fn control_args(args: &str, system_dirs: &[&str]) -> Route {
    let Some(t) = tokens(args) else {
        return Route::NotOurs;
    };
    let t: Vec<&str> = t.iter().map(String::as_str).collect();
    match t.as_slice() {
        [] => Route::Page(None),
        [flag, name]
            if flag.eq_ignore_ascii_case("/name") || flag.eq_ignore_ascii_case("-name") =>
        {
            let name: &str = name;
            let name = lookup(ALIASES, name).unwrap_or(name);
            lookup(CANONICAL, name).map_or(Route::NotOurs, |p| Route::Page(Some(p)))
        }
        [one] if contains_cpl(one) => cpl(one, system_dirs),
        [one] => lookup(KEYWORDS, one).map_or(Route::NotOurs, |p| Route::Page(Some(p))),
        _ => Route::NotOurs,
    }
}

fn contains_cpl(s: &str) -> bool {
    s.to_ascii_lowercase().contains(".cpl")
}

/// `<file>.cpl[,applet[,tab]]`: our page only for a known file, bare or in
/// a system folder, with every applet and tab part empty (the verb's
/// `"%1",` with nothing after the comma).
fn cpl(spec: &str, system_dirs: &[&str]) -> Route {
    let lower = spec.to_ascii_lowercase();
    let Some(end) = lower.find(".cpl").map(|i| i + 4) else {
        return Route::NotOurs;
    };
    let (file, rest) = spec.split_at(end);
    if !rest.chars().all(|c| c == ',') || rest.len() > 2 {
        return Route::NotOurs;
    }
    let name = match file.rsplit_once('\\') {
        None if !file.contains(['/', ':']) => file,
        None => return Route::NotOurs,
        Some((dir, name)) => {
            if file.contains('/')
                || !system_dirs
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(dir) && is_drive_path(d))
            {
                return Route::NotOurs;
            }
            name
        }
    };
    lookup(CPL, name).map_or(Route::NotOurs, |p| Route::Page(Some(p)))
}

/// `X:\` and plain components only.
fn is_drive_path(dir: &str) -> bool {
    let b = dir.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && dir[3..]
            .split('\\')
            .all(|s| !s.is_empty() && s != "." && s != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYS: &[&str] = &[r"C:\WINDOWS\system32", r"C:\WINDOWS\SysWOW64"];
    const STUB: &str = r#""C:\Program Files\OxidePanel\oxide-redirect.exe""#;

    /// What IFEO hands the stub: our value, a space, the original line.
    fn ifeo(original: &str) -> Route {
        let own = format!("{STUB} {original}");
        route(invocation(&own).unwrap(), SYS)
    }

    fn verb(tail: &str) -> Route {
        let own = format!("{STUB} --cpl {tail}");
        route(invocation(&own).unwrap(), SYS)
    }

    fn page(p: &'static str) -> Route {
        Route::Page(Some(p))
    }

    #[test]
    fn every_canonical_name_routes_in_any_case_and_both_flag_forms() {
        for (name, p) in CANONICAL {
            for flag in ["/name", "-name", "/NAME"] {
                assert_eq!(ifeo(&format!("control {flag} {name}")), page(p), "{name}");
                let upper = name.to_ascii_uppercase();
                assert_eq!(ifeo(&format!("control.exe {flag} {upper}")), page(p));
            }
        }
        for (alias, name) in ALIASES {
            let p = lookup(CANONICAL, name).unwrap();
            assert_eq!(ifeo(&format!("control /name {alias}")), page(p));
        }
    }

    #[test]
    fn every_cpl_routes_bare_quoted_in_the_system_folders_and_through_the_verb() {
        for (file, p) in CPL {
            assert_eq!(ifeo(&format!("control {file}")), page(p), "{file}");
            assert_eq!(ifeo(&format!("control {file},")), page(p));
            assert_eq!(ifeo(&format!("control {}", file.to_uppercase())), page(p));
            for dir in SYS {
                assert_eq!(ifeo(&format!(r#"control "{dir}\{file}""#)), page(p));
                // The verb's own form: `"%1",%*` with nothing after.
                assert_eq!(verb(&format!(r#""{dir}\{file}","#)), page(p));
            }
        }
    }

    #[test]
    fn every_keyword_routes() {
        for (k, p) in KEYWORDS {
            assert_eq!(ifeo(&format!("control {k}")), page(p), "{k}");
            assert_eq!(ifeo(&format!("CONTROL.EXE {}", k.to_uppercase())), page(p));
        }
    }

    #[test]
    fn the_caller_token_may_be_quoted_glued_or_a_full_path() {
        let full = r#""C:\WINDOWS\System32\control.exe""#;
        assert_eq!(
            ifeo(&format!("{full}/name Microsoft.Mouse")),
            page("devices.input")
        );
        assert_eq!(
            ifeo(&format!("{full} /name Microsoft.Mouse")),
            page("devices.input")
        );
        assert_eq!(
            ifeo(r"C:\WINDOWS\SysWOW64\control.exe ncpa.cpl"),
            page("network.overview")
        );
        // Bare start: OxidePanel's home.
        assert_eq!(ifeo("control"), Route::Page(None));
        assert_eq!(ifeo(full), Route::Page(None));
        assert_eq!(ifeo(&format!("{full}   ")), Route::Page(None));
    }

    #[test]
    fn sub_pages_applets_tabs_and_unknown_names_pass_through() {
        for line in [
            "control /name Microsoft.Mouse /page 2",
            "control /name Microsoft.PowerOptions /page pageGlobalSettings",
            "control /name Microsoft.DeviceManager",
            "control /name Microsoft.WindowsUpdate",
            "control /name Microsoft.DateAndTime",
            "control /name Microsoft.RegionAndLanguage",
            "control /name Microsoft.RegionalAndLanguageOptions",
            "control timedate.cpl",
            "control intl.cpl",
            "control date/time",
            "control international",
            "control /name",
            "control /page 1",
            "control sysdm.cpl,,3",
            "control main.cpl,@1",
            "control powercfg.cpl,,3",
            "control desk.cpl",
            "control mlcfg32.cpl",
            "control ports",
            "control netware",
            "control admintools",
            "control userpasswords2",
        ] {
            assert_eq!(ifeo(line), Route::NotOurs, "{line}");
        }
        assert_eq!(verb(r#""C:\WINDOWS\system32\main.cpl",@1"#), Route::NotOurs);
    }

    #[test]
    fn hostile_input_is_never_ours() {
        let long = format!("control /name Microsoft.Mouse{}", " ".repeat(MAX_INPUT));
        let many = format!("control {}", "x".repeat(10 * MAX_INPUT));
        for line in [
            long.as_str(),
            many.as_str(),
            // Quotes.
            r#"control "/name Microsoft.Mouse"#,
            r#"control /name "Microsoft.Mouse"#,
            r#""control.exe"#,
            // Paths outside the system folders, `..`, UNC, device, slashes.
            r#"control "C:\Users\me\ncpa.cpl""#,
            r#"control "C:\WINDOWS\system32\..\system32\ncpa.cpl""#,
            r#"control "C:\WINDOWS\system32\.\ncpa.cpl""#,
            r#"control "\\host\share\ncpa.cpl""#,
            r#"control "\\?\C:\WINDOWS\system32\ncpa.cpl""#,
            r#"control "\\.\C:\WINDOWS\system32\ncpa.cpl""#,
            r"control C:/WINDOWS/system32/ncpa.cpl",
            r"control C:ncpa.cpl",
            r"control ncpa.cpl:stream",
            r"control ..\ncpa.cpl",
            // NUL and other control characters.
            "control /name Microsoft.Mouse\0",
            "control\0 ncpa.cpl",
            "control ncpa.cpl\r\n",
            // Trailing garbage.
            "control ncpa.cpl extra",
            "control /name Microsoft.Mouse extra",
            "control ncpa.cpl,x",
            "control ncpa.cpl,,,",
            "control ncpa.cplx",
            "control mouse!",
            // Not control.exe at all.
            "notcontrol.exe ncpa.cpl",
            r"C:\evil\controls.exe mouse",
            "",
        ] {
            assert_eq!(ifeo(line), Route::NotOurs, "{line:?}");
        }
        for tail in [
            "",
            "ncpa.cpl extra",
            r#""C:\Users\me\ncpa.cpl","#,
            r#""\\host\share\ncpa.cpl","#,
            r#""C:\WINDOWS\system32\ncpa.cpl"#,
            r#""C:\WINDOWS\system32\ncpa.cpl",,,,"#,
            "--page app.gallery",
        ] {
            assert_eq!(verb(tail), Route::NotOurs, "{tail:?}");
        }
    }

    #[test]
    fn the_own_token_and_the_verb_marker_are_read_exactly() {
        assert_eq!(
            invocation(&format!("{STUB} --cpl x")),
            Some(Invocation::CplVerb { tail: "x" })
        );
        assert_eq!(
            invocation(&format!("{STUB} --cplx")),
            Some(Invocation::Control { original: "--cplx" })
        );
        assert_eq!(
            invocation(&format!("{STUB} control mouse")),
            Some(Invocation::Control {
                original: "control mouse"
            })
        );
        assert_eq!(invocation(r#""C:\unclosed"#), None);
        assert_eq!(first_token(r#""a b"c"#), Some(("a b", "c")));
        assert_eq!(first_token("a\tb"), Some(("a", "\tb")));
    }

    /// Page ids are plain, so the typed argument list never needs quoting.
    #[test]
    fn page_ids_are_plain() {
        for (_, p) in CANONICAL.iter().chain(CPL).chain(KEYWORDS) {
            assert!(
                p.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.')
            );
        }
    }

    /// Every page id names a page OxidePanel has, and the verb text matches
    /// op-app's. Read from op-app's sources: this crate cannot depend on the
    /// UI binary.
    #[test]
    fn page_ids_and_the_verb_match_op_app() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../op-app/src");
        let mut all = String::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    all.push_str(&std::fs::read_to_string(&p).unwrap());
                }
            }
        }
        for (_, p) in CANONICAL.iter().chain(CPL).chain(KEYWORDS) {
            assert!(all.contains(&format!("PageId::new(\"{p}\")")), "{p}");
        }
        let cpl = std::fs::read_to_string(root.join("redirect/cpl.rs")).unwrap();
        assert!(
            cpl.contains(&format!("pub const VERB_ARGS: &str = r#\"{VERB_ARGS}\"#;")),
            "op-app's VERB_ARGS differs"
        );
    }
}
