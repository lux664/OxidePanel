//! The hosts file as a list of lines. Parsing never loses information:
//! every line keeps its original text, so rendering an unchanged document
//! gives back exactly what was read (comments, blank lines, odd spacing, the
//! line ending style).

use super::NetError;
use std::net::IpAddr;

/// One address and the names it maps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostsEntry {
    pub addr: IpAddr,
    pub names: Vec<String>,
    /// The trailing `# comment`, without the `#`.
    pub comment: Option<String>,
}

/// One line of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostsLine {
    Blank,
    /// A whole-line comment (the original text).
    Comment(String),
    /// A mapping. `raw` is the original text, or the rendered text for a
    /// line added by the UI.
    Entry {
        entry: HostsEntry,
        raw: String,
    },
    /// Anything else (malformed): kept verbatim, never edited.
    Other(String),
}

/// The parsed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostsDoc {
    pub lines: Vec<HostsLine>,
    /// `\r\n` or `\n`; Windows uses `\r\n`.
    pub newline: &'static str,
    /// The file ended with a line ending.
    pub trailing_newline: bool,
    /// The file started with a UTF-8 byte order mark.
    pub bom: bool,
}

/// The longest hostname DNS allows.
const MAX_NAME_LEN: usize = 253;

impl HostsDoc {
    /// A valid empty file.
    pub fn empty() -> HostsDoc {
        HostsDoc {
            lines: Vec::new(),
            newline: "\r\n",
            trailing_newline: true,
            bom: false,
        }
    }

    /// Parses the text of the file (UTF-8 or ASCII).
    pub fn parse(text: &str) -> HostsDoc {
        let (bom, text) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count() - crlf;
        let newline = if lf > crlf { "\n" } else { "\r\n" };
        let trailing_newline = text.ends_with('\n') || text.is_empty();
        let body = text.strip_suffix('\n').unwrap_or(text);
        let body = body.strip_suffix('\r').unwrap_or(body);
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            body.split('\n')
                .map(|l| parse_line(l.strip_suffix('\r').unwrap_or(l)))
                .collect()
        };
        HostsDoc {
            lines,
            newline,
            trailing_newline,
            bom,
        }
    }

    /// The text to write. An unchanged document renders byte for byte as it
    /// was read (except that mixed line endings become one style). The BOM is
    /// dropped on purpose: a leading BOM breaks the first entry on some
    /// resolvers.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push_str(self.newline);
            }
            match l {
                HostsLine::Blank => {}
                HostsLine::Comment(t) | HostsLine::Other(t) => out.push_str(t),
                HostsLine::Entry { raw, .. } => out.push_str(raw),
            }
        }
        if self.trailing_newline && !self.lines.is_empty() {
            out.push_str(self.newline);
        }
        out
    }

    /// The mappings in file order, with their line index.
    pub fn entries(&self) -> impl Iterator<Item = (usize, &HostsEntry)> {
        self.lines.iter().enumerate().filter_map(|(i, l)| match l {
            HostsLine::Entry { entry, .. } => Some((i, entry)),
            _ => None,
        })
    }

    /// Adds a mapping at the end.
    pub fn add_entry(&mut self, entry: HostsEntry) -> Result<(), NetError> {
        validate_entry(&entry)?;
        let raw = render_entry(&entry);
        self.lines.push(HostsLine::Entry { entry, raw });
        self.trailing_newline = true;
        Ok(())
    }

    /// Removes the line at `line` if it is a mapping.
    pub fn remove_line(&mut self, line: usize) -> Result<HostsEntry, NetError> {
        match self.lines.get(line) {
            Some(HostsLine::Entry { .. }) => match self.lines.remove(line) {
                HostsLine::Entry { entry, .. } => Ok(entry),
                _ => unreachable!("checked above"),
            },
            _ => Err(NetError::NotFound(
                "That entry is no longer in the hosts file.".into(),
            )),
        }
    }

    /// Replaces the mapping at `line`.
    pub fn replace_line(&mut self, line: usize, entry: HostsEntry) -> Result<(), NetError> {
        validate_entry(&entry)?;
        match self.lines.get_mut(line) {
            Some(slot @ HostsLine::Entry { .. }) => {
                let raw = render_entry(&entry);
                *slot = HostsLine::Entry { entry, raw };
                Ok(())
            }
            _ => Err(NetError::NotFound(
                "That entry is no longer in the hosts file.".into(),
            )),
        }
    }
}

fn parse_line(line: &str) -> HostsLine {
    let t = line.trim();
    if t.is_empty() {
        return HostsLine::Blank;
    }
    if t.starts_with('#') {
        return HostsLine::Comment(line.to_string());
    }
    let (body, comment) = match t.split_once('#') {
        Some((b, c)) => (b.trim(), Some(c.trim().to_string())),
        None => (t, None),
    };
    let mut tokens = body.split_whitespace();
    let Some(ip) = tokens.next() else {
        return HostsLine::Other(line.to_string());
    };
    let Ok(addr) = ip.parse::<IpAddr>() else {
        return HostsLine::Other(line.to_string());
    };
    let names: Vec<String> = tokens.map(str::to_string).collect();
    if names.is_empty() {
        return HostsLine::Other(line.to_string());
    }
    HostsLine::Entry {
        entry: HostsEntry {
            addr,
            names,
            comment: comment.filter(|c| !c.is_empty()),
        },
        raw: line.to_string(),
    }
}

/// `127.0.0.1  example.test  # note`
pub fn render_entry(e: &HostsEntry) -> String {
    let mut s = format!("{}\t{}", e.addr, e.names.join(" "));
    if let Some(c) = &e.comment {
        s.push_str("\t# ");
        s.push_str(c);
    }
    s
}

/// Checks an entry the UI is about to write.
pub fn validate_entry(e: &HostsEntry) -> Result<(), NetError> {
    if e.names.is_empty() {
        return Err(NetError::Invalid("Enter at least one host name.".into()));
    }
    for n in &e.names {
        validate_hostname(n)?;
    }
    if let Some(c) = &e.comment
        && c.contains(|ch: char| ch.is_control())
    {
        return Err(NetError::Invalid(
            "The comment contains invalid characters.".into(),
        ));
    }
    Ok(())
}

fn validate_hostname(n: &str) -> Result<(), NetError> {
    let bad = || NetError::Invalid(format!("\"{n}\" is not a valid host name."));
    if n.is_empty() || n.len() > MAX_NAME_LEN || n.starts_with('.') || n.ends_with("..") {
        return Err(bad());
    }
    let ok = n
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok || n.split('.').any(|label| label.len() > 63) {
        return Err(bad());
    }
    Ok(())
}

/// Parses what the user typed in the "add entry" row.
pub fn parse_entry_input(addr: &str, names: &str, comment: &str) -> Result<HostsEntry, NetError> {
    let addr: IpAddr = addr
        .trim()
        .parse()
        .map_err(|_| NetError::Invalid(format!("\"{}\" is not an IP address.", addr.trim())))?;
    let names: Vec<String> = names
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect();
    let comment = Some(comment.trim().to_string()).filter(|c| !c.is_empty());
    let e = HostsEntry {
        addr,
        names,
        comment,
    };
    validate_entry(&e)?;
    Ok(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Copyright (c) Microsoft\r\n#\r\n127.0.0.1       localhost\r\n::1             localhost  # loopback\r\n\r\n#\t102.54.94.97     rhino.acme.com\r\n10.0.0.5 a.test b.test\r\n";

    #[test]
    fn unchanged_document_renders_identically() {
        let doc = HostsDoc::parse(SAMPLE);
        assert_eq!(doc.render(), SAMPLE);
        assert_eq!(doc.newline, "\r\n");
        assert!(doc.trailing_newline);
        assert!(!doc.bom);
    }

    #[test]
    fn lf_files_and_missing_final_newline_round_trip() {
        let t = "127.0.0.1 localhost\n# c\n10.0.0.1 x.test";
        let doc = HostsDoc::parse(t);
        assert_eq!(doc.newline, "\n");
        assert!(!doc.trailing_newline);
        assert_eq!(doc.render(), t);
    }

    #[test]
    fn empty_file() {
        let doc = HostsDoc::parse("");
        assert!(doc.lines.is_empty());
        assert_eq!(doc.render(), "");
    }

    #[test]
    fn bom_is_detected_and_not_rewritten() {
        let doc = HostsDoc::parse("\u{feff}127.0.0.1 localhost\r\n");
        assert!(doc.bom);
        assert_eq!(doc.entries().count(), 1);
        assert_eq!(doc.render(), "127.0.0.1 localhost\r\n");
    }

    #[test]
    fn entries_are_parsed_with_comments() {
        let doc = HostsDoc::parse(SAMPLE);
        let e: Vec<_> = doc.entries().collect();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1].1.addr, "::1".parse::<IpAddr>().unwrap());
        assert_eq!(e[1].1.comment.as_deref(), Some("loopback"));
        assert_eq!(e[2].1.names, ["a.test", "b.test"]);
        // A commented-out example is a comment, not an entry.
        assert!(
            doc.lines
                .iter()
                .any(|l| matches!(l, HostsLine::Comment(c) if c.contains("rhino")))
        );
    }

    #[test]
    fn malformed_lines_are_kept_verbatim() {
        let t = "notanip host\r\n10.0.0.1\r\n";
        let doc = HostsDoc::parse(t);
        assert_eq!(doc.entries().count(), 0);
        assert_eq!(doc.render(), t);
    }

    #[test]
    fn add_remove_replace_keep_other_lines() {
        let mut doc = HostsDoc::parse(SAMPLE);
        doc.add_entry(parse_entry_input("192.168.0.9", "nas.home, nas", "my nas").unwrap())
            .unwrap();
        let text = doc.render();
        assert!(text.starts_with(SAMPLE));
        assert!(text.ends_with("192.168.0.9\tnas.home nas\t# my nas\r\n"));

        let reparsed = HostsDoc::parse(&text);
        assert_eq!(reparsed.entries().count(), 4);

        let mut doc = reparsed;
        let (line, _) = doc.entries().nth(1).unwrap();
        let removed = doc.remove_line(line).unwrap();
        assert_eq!(removed.addr, "::1".parse::<IpAddr>().unwrap());
        assert!(!doc.render().contains("loopback"));
        assert!(doc.remove_line(0).is_err(), "line 0 is a comment");
        assert!(doc.remove_line(999).is_err());

        let (line, _) = doc.entries().next().unwrap();
        doc.replace_line(
            line,
            parse_entry_input("127.0.0.2", "localhost", "").unwrap(),
        )
        .unwrap();
        assert!(doc.render().contains("127.0.0.2\tlocalhost\r\n"));
    }

    #[test]
    fn adding_to_a_file_without_final_newline_ends_with_one() {
        let mut doc = HostsDoc::parse("127.0.0.1 localhost");
        doc.add_entry(parse_entry_input("10.0.0.1", "x.test", "").unwrap())
            .unwrap();
        assert_eq!(doc.render(), "127.0.0.1 localhost\r\n10.0.0.1\tx.test\r\n");
    }

    #[test]
    fn input_validation() {
        assert!(parse_entry_input("10.0.0.1", "ok.test", "").is_ok());
        assert!(parse_entry_input("10.0.0.1", "", "").is_err());
        assert!(parse_entry_input("nope", "ok.test", "").is_err());
        assert!(parse_entry_input("10.0.0.1", "bad name!", "").is_err());
        assert!(parse_entry_input("10.0.0.1", "-ok_underscore.test", "").is_ok());
        assert!(parse_entry_input("10.0.0.1", ".leading.dot", "").is_err());
        assert!(parse_entry_input("10.0.0.1", &"a".repeat(64), "").is_err());
        assert!(parse_entry_input("10.0.0.1", "a.test", "line\nbreak").is_err());
        assert!(parse_entry_input("::1", "v6.test", "").is_ok());
    }
}
