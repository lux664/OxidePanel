//! The helper's command line (1.3):
//!
//! ```text
//! oxidepanel-helper.exe --pipe \\.\pipe\OxidePanel.Helper.<32 hex> --ui-pid <u32> --ui-sid <S-1-...> --nonce <64 hex>
//! ```
//!
//! Every argument is an untrusted claim. Exactly these four flags, each once,
//! each value checked; anything else is "bad arguments". There are no
//! test-only flags: tests configure the server in code.

use std::ffi::OsString;

use op_proto::{Nonce, is_valid_pipe_name};

/// The parsed, shape-checked command line. `ui_sid` is still a claim: the
/// server canonicalises it and checks it against the client's token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperArgs {
    pub pipe: String,
    pub ui_pid: u32,
    pub ui_sid: String,
    pub nonce: Nonce,
}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<HelperArgs, String> {
    let mut pipe = None;
    let mut ui_pid = None;
    let mut ui_sid = None;
    let mut nonce = None;
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let flag = flag.into_string().map_err(|_| "non-Unicode argument")?;
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .into_string()
            .map_err(|_| "non-Unicode argument")?;
        let slot_taken = |taken: bool| {
            if taken {
                Err(format!("{flag} given twice"))
            } else {
                Ok(())
            }
        };
        match flag.as_str() {
            "--pipe" => {
                slot_taken(pipe.is_some())?;
                if !is_valid_pipe_name(&value) {
                    return Err("pipe name is not one the UI could have generated".into());
                }
                pipe = Some(value);
            }
            "--ui-pid" => {
                slot_taken(ui_pid.is_some())?;
                let ok = !value.is_empty()
                    && value.len() <= 10
                    && value.bytes().all(|c| c.is_ascii_digit());
                let pid: u32 = value
                    .parse()
                    .ok()
                    .filter(|p| ok && *p != 0)
                    .ok_or("bad --ui-pid")?;
                ui_pid = Some(pid);
            }
            "--ui-sid" => {
                slot_taken(ui_sid.is_some())?;
                let ok = !value.is_empty()
                    && value.len() <= 184
                    && value.starts_with("S-1-")
                    && value
                        .bytes()
                        .all(|c| c.is_ascii_digit() || c == b'-' || c == b'S');
                if !ok {
                    return Err("bad --ui-sid".into());
                }
                ui_sid = Some(value);
            }
            "--nonce" => {
                slot_taken(nonce.is_some())?;
                if value.len() != 64 {
                    return Err("bad --nonce".into());
                }
                nonce = Some(Nonce::from_hex(&value).ok_or("bad --nonce")?);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(HelperArgs {
        pipe: pipe.ok_or("--pipe is required")?,
        ui_pid: ui_pid.ok_or("--ui-pid is required")?,
        ui_sid: ui_sid.ok_or("--ui-sid is required")?,
        nonce: nonce.ok_or("--nonce is required")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    fn good() -> Vec<String> {
        vec![
            "--pipe".into(),
            format!(r"\\.\pipe\OxidePanel.Helper.{}", "ab".repeat(16)),
            "--ui-pid".into(),
            "1234".into(),
            "--ui-sid".into(),
            "S-1-5-21-1-2-3-1001".into(),
            "--nonce".into(),
            "0f".repeat(32),
        ]
    }

    fn parse_strs(v: &[String]) -> Result<HelperArgs, String> {
        parse(v.iter().map(OsString::from))
    }

    #[test]
    fn accepts_the_ui_command_line() {
        let a = parse_strs(&good()).unwrap();
        assert_eq!(a.ui_pid, 1234);
        assert_eq!(a.nonce, Nonce([0x0f; 32]));
        // Order does not matter.
        let mut v = good();
        v.rotate_left(4);
        assert_eq!(parse_strs(&v).unwrap(), a);
    }

    #[test]
    fn refuses_everything_else() {
        let cases: Vec<Vec<String>> = vec![
            vec![],
            good()[..6].to_vec(),
            [good(), vec!["--pipe".into(), good()[1].clone()]].concat(),
            [good(), vec!["--expect-ui-image".into(), "x.exe".into()]].concat(),
            [good(), vec!["--allow-remote".into()]].concat(),
        ];
        for c in cases {
            assert!(parse_strs(&c).is_err(), "{c:?}");
        }
        let replace = |i: usize, v: &str| {
            let mut g = good();
            g[i] = v.into();
            g
        };
        for bad in [
            replace(1, r"\\.\pipe\Other"),
            replace(
                1,
                &format!(r"\\localhost\pipe\OxidePanel.Helper.{}", "ab".repeat(16)),
            ),
            replace(3, "0"),
            replace(3, "-1"),
            replace(3, "+12"),
            replace(3, "99999999999"),
            replace(5, "S-1-5-21-1)(A;;GA;;;WD"),
            replace(5, "Everyone"),
            replace(7, &"0f".repeat(31)),
            replace(7, &"zz".repeat(32)),
        ] {
            assert!(parse_strs(&bad).is_err(), "{bad:?}");
        }
        assert!(parse(os(&["--pipe"])).is_err());
    }
}
