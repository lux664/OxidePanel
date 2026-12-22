//! The hosts-file line model, shared by the UI (which reads the file and
//! edits lines) and the helper (which renders and writes them).
//!
//! The helper derives the file's location itself
//! (`%SystemRoot%\System32\drivers\etc\hosts`); requests carry only typed
//! [`HostsLine`]s. Rendering normalises whitespace inside entries (one space
//! between fields) and always writes UTF-8 without a BOM and CRLF line ends
//! (`docs/research/api-network.md`, section 7).

use std::net::IpAddr;

use crate::types::{HostsEntry, HostsLine, MAX_HOSTS_NAMES_PER_LINE, is_valid_hostname};

/// Parses file bytes. A UTF-8 BOM is skipped. `None` if the file is not
/// UTF-8: the UI then shows it read-only.
pub fn parse_bytes(bytes: &[u8]) -> Option<Vec<HostsLine>> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    std::str::from_utf8(bytes).ok().map(parse)
}

/// Parses file text into lines. A final line ending does not produce a
/// trailing [`HostsLine::Blank`].
pub fn parse(text: &str) -> Vec<HostsLine> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() {
        return Vec::new();
    }
    text.split('\n')
        .map(|l| parse_line(l.strip_suffix('\r').unwrap_or(l)))
        .collect()
}

fn parse_line(line: &str) -> HostsLine {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return HostsLine::Blank;
    }
    if let Some(rest) = line.trim_start().strip_prefix('#') {
        return match parse_entry(rest) {
            Some(mut e) => {
                e.enabled = false;
                HostsLine::Entry(e)
            }
            None => HostsLine::Comment(rest.to_owned()),
        };
    }
    match parse_entry(line) {
        Some(e) => HostsLine::Entry(e),
        None => HostsLine::Other(line.to_owned()),
    }
}

fn parse_entry(s: &str) -> Option<HostsEntry> {
    let (body, comment) = match s.split_once('#') {
        Some((b, c)) => (b, Some(c.to_owned())),
        None => (s, None),
    };
    let mut fields = body.split_whitespace();
    let address: IpAddr = fields.next()?.parse().ok()?;
    let hostnames: Vec<String> = fields.map(str::to_owned).collect();
    if hostnames.is_empty()
        || hostnames.len() > MAX_HOSTS_NAMES_PER_LINE
        || !hostnames.iter().all(|h| is_valid_hostname(h))
    {
        return None;
    }
    Some(HostsEntry {
        address,
        hostnames,
        enabled: true,
        comment,
    })
}

/// Renders lines to file bytes: UTF-8, no BOM, CRLF after every line.
pub fn render(lines: &[HostsLine]) -> Vec<u8> {
    let mut out = String::new();
    for line in lines {
        match line {
            HostsLine::Blank => {}
            HostsLine::Comment(t) => {
                out.push('#');
                out.push_str(t);
            }
            HostsLine::Entry(e) => {
                if !e.enabled {
                    out.push_str("# ");
                }
                out.push_str(&e.address.to_string());
                for h in &e.hostnames {
                    out.push(' ');
                    out.push_str(h);
                }
                if let Some(c) = &e.comment {
                    out.push_str(" #");
                    out.push_str(c);
                }
            }
            HostsLine::Other(t) => out.push_str(t),
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Copyright (c) 1993-2009 Microsoft Corp.\r\n\
#\r\n\
#      127.0.0.1       localhost\r\n\
\r\n\
10.0.0.5   nas nas.home   # storage\r\n\
::1 localhost6\r\n\
this line is junk\r\n";

    #[test]
    fn parses_the_windows_layout() {
        let lines = parse_bytes(SAMPLE.as_bytes()).unwrap();
        assert_eq!(lines.len(), 7);
        assert_eq!(
            lines[0],
            HostsLine::Comment(" Copyright (c) 1993-2009 Microsoft Corp.".into())
        );
        assert_eq!(lines[1], HostsLine::Comment(String::new()));
        let HostsLine::Entry(disabled) = &lines[2] else {
            panic!("{:?}", lines[2])
        };
        assert!(!disabled.enabled);
        assert_eq!(disabled.hostnames, ["localhost"]);
        assert_eq!(lines[3], HostsLine::Blank);
        assert_eq!(
            lines[4],
            HostsLine::Entry(HostsEntry {
                address: "10.0.0.5".parse().unwrap(),
                hostnames: vec!["nas".into(), "nas.home".into()],
                enabled: true,
                comment: Some(" storage".into()),
            })
        );
        assert!(matches!(&lines[5], HostsLine::Entry(e) if e.address.is_ipv6()));
        assert_eq!(lines[6], HostsLine::Other("this line is junk".into()));
    }

    #[test]
    fn render_is_stable_after_one_normalisation() {
        let once = render(&parse_bytes(SAMPLE.as_bytes()).unwrap());
        let text = String::from_utf8(once.clone()).unwrap();
        assert!(text.contains("# 127.0.0.1 localhost\r\n"));
        assert!(text.contains("10.0.0.5 nas nas.home # storage\r\n"));
        assert!(text.ends_with("this line is junk\r\n"));
        let twice = render(&parse_bytes(&once).unwrap());
        assert_eq!(once, twice);
    }

    #[test]
    fn bom_skipped_and_non_utf8_refused() {
        let mut b = b"\xEF\xBB\xBF".to_vec();
        b.extend_from_slice(b"1.2.3.4 a\n");
        assert!(matches!(&parse_bytes(&b).unwrap()[0], HostsLine::Entry(_)));
        assert!(parse_bytes(b"\xFF\xFE1\x00").is_none());
        assert!(parse_bytes(b"").unwrap().is_empty());
    }

    #[test]
    fn too_many_or_bad_names_are_not_entries() {
        let ten = format!("1.2.3.4 {}", ["a"; 10].join(" "));
        assert!(matches!(parse(&ten)[0], HostsLine::Other(_)));
        assert!(matches!(parse("1.2.3.4 bad..name")[0], HostsLine::Other(_)));
        assert!(matches!(parse("1.2.3.4")[0], HostsLine::Other(_)));
    }
}
