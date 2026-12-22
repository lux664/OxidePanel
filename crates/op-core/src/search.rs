//! Search over setting entries.
//!
//! The query is split into tokens. Filler tokens ("change", "how", "to",
//! "settings"...) never exclude an entry: they only add a little when they
//! happen to match. Every other token must match the entry somewhere (title,
//! keywords, description or category). Each token scores by where and how it
//! matched, best first:
//!
//! | match                         | title | keyword | description |
//! |-------------------------------|-------|---------|-------------|
//! | whole field / word            | 1000  | 450     | 80          |
//! | start of a word               | 400   | 220     | 70          |
//! | initials (`uac`)              | 380   | -       | -           |
//! | inside a word                 | 200   | 110     | 45          |
//! | ignoring separators (`wifi`)  | 180   | 100     | -           |
//! | one or two typos              | 150   | 90      | -           |
//! | in order, with gaps (`pwr`)   | 60-120| -       | -           |
//!
//! Short tokens (one or two letters) only match whole words or the start of a
//! word, so `ip` does not match every word with an `i` and a `p`. A plural
//! token (`apps`) also tries its singular. When the content tokens appear
//! together as a phrase in the title or a keyword (`time zone`) the entry
//! earns a phrase bonus. Keywords are written most representative first and
//! earn a small bonus for an early position.
//!
//! Typos are only forgiven when the exact search finds nothing: a second pass
//! then accepts words within one edit (two for long words) of a token of four
//! letters or more, which keeps the common path cheap.
//!
//! Entries that share a `group` are one setting reachable several ways; they
//! collapse into one hit. The representative is the best route (native page,
//! then Settings app, then classic) among the members that matched at least
//! half as well as the best member; the other members are `alternates`.
//! Entries named in another entry's `replaces` list are hidden.
//!
//! # Speed
//!
//! Building the index normalises every string once into two shared text
//! buffers (the words, and the same text without separators). All the text of
//! one entry is contiguous, so a token that is not a substring of it is
//! rejected with two `contains` calls before any scoring. A search is a linear
//! scan over the entries with no allocation per non-matching entry. The index
//! is immutable and `Send + Sync`: it can be shared in an `Arc` and searched
//! from a background thread.

use crate::SettingEntry;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

/// One search result.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// The entry to open: the best route to the setting.
    pub entry: SettingEntry,
    pub score: u32,
    /// Byte ranges in `entry.title` to highlight, sorted and non-overlapping.
    pub highlights: Vec<Range<usize>>,
    /// The other routes to the same setting (same group), best route first.
    /// Empty for an entry without a group.
    pub alternates: Vec<SettingEntry>,
}

/// A prebuilt, immutable search index.
#[derive(Clone, Debug, Default)]
pub struct SearchIndex {
    items: Vec<Item>,
    keywords: Vec<Fld>,
    /// Normalised words of every field, entry by entry.
    text: String,
    /// The same text without separators.
    compact: String,
    /// For each group, the items that belong to it.
    groups: Vec<Vec<u32>>,
    /// `(entry id, missing id)` for every `replaces` id that names no entry.
    dangling: Vec<(&'static str, &'static str)>,
    /// Distinct words of titles and keywords, built on the first typo
    /// correction.
    vocab: OnceLock<Vec<String>>,
}

/// A normalised field: spans in the index's two text buffers.
#[derive(Clone, Copy, Debug, Default)]
struct Fld {
    t0: u32,
    t1: u32,
    c0: u32,
    c1: u32,
}

#[derive(Clone, Debug)]
struct Item {
    entry: SettingEntry,
    /// Index into `SearchIndex::groups`, or `NO_GROUP`.
    group: u32,
    /// A sub-page of another entry (`ms.a-b` under `ms.a`): ties go to the
    /// parent.
    child: bool,
    title: Fld,
    /// First letters of the title's words (`uac` for "User Account
    /// Control"), as a span of `text`; empty when the title is one word.
    initials: Fld,
    /// `keywords[k0..k1]`.
    k0: u32,
    k1: u32,
    description: Fld,
    category: Fld,
    /// Everything above, contiguous: the prefilter haystack.
    hay: Fld,
}

const NO_GROUP: u32 = u32::MAX;

/// A borrowed normalised string.
#[derive(Clone, Copy)]
struct View<'a> {
    text: &'a str,
    compact: &'a str,
}

impl SearchIndex {
    fn view(&self, f: Fld) -> View<'_> {
        View {
            text: &self.text[f.t0 as usize..f.t1 as usize],
            compact: &self.compact[f.c0 as usize..f.c1 as usize],
        }
    }

    /// Appends the normalised form of `s`: lowercase alphanumerics, every run
    /// of other characters collapsed to one space.
    fn push_field(&mut self, s: &str) -> Fld {
        let (t0, c0) = (self.text.len(), self.compact.len());
        normalize_into(s, &mut self.text, &mut self.compact);
        let f = Fld {
            t0: t0 as u32,
            t1: self.text.len() as u32,
            c0: c0 as u32,
            c1: self.compact.len() as u32,
        };
        self.text.push(' ');
        f
    }
}

/// Appends the normalised words of `s` to `text` (single spaces between
/// words, nothing before the first or after the last) and the same letters
/// without spaces to `compact`.
fn normalize_into(s: &str, text: &mut String, compact: &mut String) {
    let start = text.len();
    let mut in_word = false;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            if !in_word && text.len() > start {
                text.push(' ');
            }
            in_word = true;
            for lc in ch.to_lowercase() {
                text.push(lc);
                compact.push(lc);
            }
        } else {
            in_word = false;
        }
    }
}

fn normalized(s: &str) -> (String, String) {
    let (mut t, mut c) = (
        String::with_capacity(s.len()),
        String::with_capacity(s.len()),
    );
    normalize_into(s, &mut t, &mut c);
    (t, c)
}

/// The words of a normalised string with the byte offset of each.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut pos = 0;
    text.split(' ').map(move |w| {
        let at = pos;
        pos += w.len() + 1;
        (at, w)
    })
}

const SKIP_IN_INITIALS: [&str; 9] = ["a", "an", "and", "of", "the", "to", "for", "in", "on"];

/// Offsets and first letters of the words that make up a title's initials.
fn initial_words(text: &str) -> Vec<(usize, char)> {
    if !text.contains(' ') {
        return Vec::new();
    }
    let v: Vec<(usize, char)> = words(text)
        .filter(|(_, w)| !SKIP_IN_INITIALS.contains(w))
        .filter_map(|(at, w)| w.chars().next().map(|c| (at, c)))
        .collect();
    if v.len() < 2 { Vec::new() } else { v }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Fuzzy,
    Typo,
    Compact,
    Inside,
    Initials,
    WordStart,
    Whole,
}

/// A match of one token in one field.
struct Match {
    kind: Kind,
    bonus: u32,
    /// Byte range of the match, in `text` (or in `compact` for `Compact`).
    at: Range<usize>,
}

/// One query token.
struct Tok<'a> {
    text: &'a str,
    /// Length in chars.
    len: usize,
    /// The singular, when the token looks like a plural.
    stem: Option<&'a str>,
    /// Filler: never excludes an entry.
    stop: bool,
    /// Words of the index within a typo or two of the token (second pass).
    alts: Vec<String>,
}

/// Words that say what the user wants to do rather than which setting.
const STOP: [&str; 32] = [
    "a",
    "an",
    "the",
    "to",
    "how",
    "my",
    "for",
    "of",
    "in",
    "on",
    "off",
    "and",
    "or",
    "change",
    "changing",
    "set",
    "turn",
    "open",
    "enable",
    "disable",
    "configure",
    "setup",
    "windows",
    "settings",
    "setting",
    "manage",
    "show",
    "fix",
    "use",
    // File extensions of classic launchers (`ncpa.cpl`, `devmgmt.msc`).
    "cpl",
    "msc",
    "exe",
];

/// Finds `tok` in a normalised field: the whole field, the start of a word,
/// inside a word, or across a separator (`wifi` in `wi fi`).
fn find_text(v: View, tok: &str, len: usize) -> Option<Match> {
    if v.text.is_empty() {
        return None;
    }
    if v.text == tok {
        return Some(Match {
            kind: Kind::Whole,
            bonus: 0,
            at: 0..tok.len(),
        });
    }
    let bytes = v.text.as_bytes();
    for (i, _) in v.text.match_indices(tok) {
        if i == 0 || bytes[i - 1] == b' ' {
            // A whole word that is not the whole field beats a prefix.
            let whole_word = bytes.get(i + tok.len()).is_none_or(|&b| b == b' ');
            let bonus = if i == 0 { 60 } else { 0 } + if whole_word { 120 } else { 0 };
            return Some(Match {
                kind: Kind::WordStart,
                bonus,
                at: i..i + tok.len(),
            });
        }
    }
    if len < 3 {
        return None;
    }
    if let Some(i) = v.text.find(tok) {
        return Some(Match {
            kind: Kind::Inside,
            bonus: 0,
            at: i..i + tok.len(),
        });
    }
    if let Some(i) = v.compact.find(tok) {
        // "wifi" for "Wi-Fi": the same word written without its separator.
        let bonus = if v.compact == tok { 500 } else { 0 };
        return Some(Match {
            kind: Kind::Compact,
            bonus,
            at: i..i + tok.len(),
        });
    }
    None
}

/// `a` and `b` are within `max` edits (insert, delete, substitute, swap two
/// neighbours). Words longer than 32 chars never match.
fn within_edits(a: &str, b: &str, max: usize) -> bool {
    const N: usize = 32;
    let (mut x, mut y) = ([' '; N], [' '; N]);
    let (mut xl, mut yl) = (0, 0);
    for c in a.chars() {
        if xl == N {
            return false;
        }
        x[xl] = c;
        xl += 1;
    }
    for c in b.chars() {
        if yl == N {
            return false;
        }
        y[yl] = c;
        yl += 1;
    }
    if xl.abs_diff(yl) > max {
        return false;
    }
    let mut prev2 = [0usize; N + 1];
    let mut prev: [usize; N + 1] = std::array::from_fn(|j| j);
    let mut cur = [0usize; N + 1];
    for i in 1..=xl {
        cur[0] = i;
        for j in 1..=yl {
            let cost = usize::from(x[i - 1] != y[j - 1]);
            let mut d = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && x[i - 1] == y[j - 2] && x[i - 2] == y[j - 1] {
                d = d.min(prev2[j - 2] + 1);
            }
            cur[j] = d;
        }
        prev2 = prev;
        prev = cur;
    }
    prev[yl] <= max
}

/// `w` is within one or two typos of `tok`, or its first letters are (the
/// user may still be typing it: "printr" for "printer").
fn is_near(tok: &str, len: usize, w: &str) -> bool {
    if len < 4 || w.len() < 4 {
        return false;
    }
    let max = if len >= 8 { 2 } else { 1 };
    let near = |cand: &str| cand.len().abs_diff(tok.len()) <= max && within_edits(tok, cand, max);
    if near(w) {
        return true;
    }
    len >= 5
        && w.len() > tok.len()
        && w.char_indices()
            .nth(len)
            .is_some_and(|(i, _)| near(&w[..i]))
}

/// A word of `text` near `tok` (see [`is_near`]); used for highlights.
fn find_typo(text: &str, tok: &str, len: usize) -> Option<Match> {
    words(text)
        .find(|&(_, w)| is_near(tok, len, w))
        .map(|(at, w)| Match {
            kind: Kind::Typo,
            bonus: 0,
            at: at..at + w.len(),
        })
}

/// `tok` is a subsequence of `compact` that starts at a word start in
/// `text`: the cheap necessary condition for `find_fuzzy`.
fn maybe_fuzzy(v: View, tok: &str) -> bool {
    let mut it = v.compact.chars();
    tok.chars().all(|t| it.any(|c| c == t))
}

/// In-order subsequence match, greedy from the start of a word that begins
/// with the token's first letter. Returns a bonus that rewards short spans
/// and the matched ranges in `text`.
fn find_fuzzy(text: &str, tok: &str) -> Option<(u32, Vec<Range<usize>>)> {
    let first = tok.chars().next()?;
    for (at, w) in words(text) {
        if !w.starts_with(first) {
            continue;
        }
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut chars = text[at..].char_indices().filter(|(_, c)| *c != ' ');
        let mut ok = true;
        for t in tok.chars() {
            match chars.by_ref().find(|(_, c)| *c == t) {
                Some((off, c)) => {
                    let (s, e) = (at + off, at + off + c.len_utf8());
                    match ranges.last_mut() {
                        Some(last) if last.end == s => last.end = e,
                        _ => ranges.push(s..e),
                    }
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            // Letters from the first to the last matched; short spans score
            // higher.
            let end = ranges.last().map_or(at, |r| r.end);
            let covered = text[at..end].chars().filter(|c| *c != ' ').count();
            let tlen = tok.chars().count();
            let extra = covered.saturating_sub(tlen);
            // Letters scattered over several words are not an abbreviation.
            if extra > (tlen / 2).max(2) {
                continue;
            }
            return Some((60u32.saturating_sub(extra as u32 * 6), ranges));
        }
    }
    None
}

fn initials_match(letters: &str, tok: &str, len: usize) -> bool {
    !letters.is_empty() && ((len >= 2 && letters == tok) || (len >= 3 && letters.starts_with(tok)))
}

fn title_weight(k: Kind) -> u32 {
    match k {
        Kind::Whole => 1000,
        Kind::WordStart => 400,
        Kind::Initials => 380,
        Kind::Inside => 200,
        Kind::Compact => 180,
        Kind::Typo => 150,
        Kind::Fuzzy => 60,
    }
}

fn keyword_weight(k: Kind) -> u32 {
    match k {
        Kind::Whole => 450,
        Kind::WordStart => 220,
        Kind::Inside => 110,
        Kind::Compact => 100,
        Kind::Typo => 90,
        Kind::Initials | Kind::Fuzzy => 0,
    }
}

fn description_weight(k: Kind) -> u32 {
    match k {
        Kind::Whole => 80,
        Kind::WordStart => 70,
        Kind::Inside => 45,
        _ => 0,
    }
}

fn category_weight(k: Kind) -> u32 {
    match k {
        Kind::Whole | Kind::WordStart => 40,
        _ => 0,
    }
}

impl SearchIndex {
    /// Best score of one token string against an item (0: no match).
    fn eval(&self, item: &Item, tok: &str, len: usize) -> u32 {
        let mut best = 0u32;
        let hay = self.view(item.hay);
        if hay.text.contains(tok) || hay.compact.contains(tok) {
            if let Some(m) = find_text(self.view(item.title), tok, len) {
                best = title_weight(m.kind) + m.bonus;
            }
            for (i, kw) in self.keywords[item.k0 as usize..item.k1 as usize]
                .iter()
                .enumerate()
            {
                if let Some(m) = find_text(self.view(*kw), tok, len) {
                    // Keywords are written most representative first.
                    let order = 30u32.saturating_sub(i as u32 * 5);
                    best = best.max(keyword_weight(m.kind) + m.bonus.min(40) + order);
                }
            }
            if best < 80
                && let Some(m) = find_text(self.view(item.description), tok, len)
            {
                best = best.max(description_weight(m.kind));
            }
            if best < 40
                && let Some(m) = find_text(self.view(item.category), tok, len)
            {
                best = best.max(category_weight(m.kind));
            }
        }
        if best < 380 && initials_match(self.view(item.initials).text, tok, len) {
            best = best.max(title_weight(Kind::Initials));
        }
        if best == 0 && len >= 3 {
            let title = self.view(item.title);
            if maybe_fuzzy(title, tok)
                && let Some((bonus, _)) = find_fuzzy(title.text, tok)
            {
                best = title_weight(Kind::Fuzzy) + bonus;
            }
        }
        best
    }

    fn score_item(&self, item: &Item, toks: &[Tok], phrase: &str) -> Option<u32> {
        let mut total = 0u32;
        for t in toks {
            let mut best = self.eval(item, t.text, t.len);
            if let Some(stem) = t.stem
                && best < 400
            {
                let s = self.eval(item, stem, t.len - 1) * 19 / 20;
                best = best.max(s);
            }
            // Second pass only: words of the index close to the token.
            for alt in &t.alts {
                best = best.max(self.eval(item, alt, alt.chars().count()) * 6 / 10);
            }
            if best == 0 {
                if t.stop {
                    continue;
                }
                return None;
            }
            total += if t.stop { best / 4 } else { best };
        }
        if total == 0 {
            return None;
        }
        if !phrase.is_empty() {
            let mut bonus = 0u32;
            let title = self.view(item.title).text;
            if title == phrase {
                bonus = 700;
            } else if title.starts_with(phrase) {
                bonus = 300;
            } else if title.contains(phrase) {
                bonus = 150;
            }
            for kw in &self.keywords[item.k0 as usize..item.k1 as usize] {
                let k = self.view(*kw).text;
                let b = if k == phrase {
                    500
                } else if k.starts_with(phrase) {
                    250
                } else if k.contains(phrase) {
                    150
                } else {
                    0
                };
                bonus = bonus.max(b);
            }
            if bonus == 0 && self.view(item.description).text.contains(phrase) {
                bonus = 60;
            }
            total += bonus;
        }
        if item.entry.target.is_native() {
            total += 5;
        }
        if item.child {
            total = total.saturating_sub(10);
        }
        Some(total)
    }

    /// Distinct words of titles and keywords.
    fn vocab(&self) -> &[String] {
        self.vocab.get_or_init(|| {
            let mut set: HashSet<&str> = HashSet::new();
            for item in &self.items {
                set.extend(self.view(item.title).text.split(' '));
                for kw in &self.keywords[item.k0 as usize..item.k1 as usize] {
                    set.extend(self.view(*kw).text.split(' '));
                }
            }
            let mut v: Vec<String> = set
                .into_iter()
                .filter(|w| w.len() >= 4)
                .map(str::to_string)
                .collect();
            v.sort();
            v
        })
    }

    /// Words of the index near `tok`, closest in length first (at most 6).
    fn corrections(&self, tok: &str, len: usize) -> Vec<String> {
        let mut v: Vec<&String> = self
            .vocab()
            .iter()
            .filter(|w| w.as_str() != tok && is_near(tok, len, w))
            .collect();
        v.sort_by_key(|w| w.len().abs_diff(tok.len()));
        v.into_iter().take(6).cloned().collect()
    }

    /// Byte ranges of `title` to highlight for `toks`.
    fn highlights(&self, title: &str, toks: &[Tok]) -> Vec<Range<usize>> {
        let n = TitleMap::new(title);
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for t in toks {
            let mut found = false;
            let mut variants = vec![(t.text, t.len)];
            if let Some(s) = t.stem {
                variants.push((s, t.len - 1));
            }
            for (tok, len) in variants {
                let v = View {
                    text: &n.text,
                    compact: &n.compact,
                };
                if let Some(m) = find_text(v, tok, len) {
                    if m.kind == Kind::Compact {
                        ranges.push(n.compact_range_to_text(m.at));
                    } else {
                        ranges.push(m.at);
                    }
                    found = true;
                } else {
                    let ini = initial_words(&n.text);
                    let letters: String = ini.iter().map(|&(_, c)| c).collect();
                    if initials_match(&letters, tok, len) {
                        for &(at, c) in ini.iter().take(len) {
                            ranges.push(at..at + c.len_utf8());
                        }
                        found = true;
                    } else if len >= 3
                        && maybe_fuzzy(v, tok)
                        && let Some((_, r)) = find_fuzzy(&n.text, tok)
                    {
                        ranges.extend(r);
                        found = true;
                    } else if let Some(m) = find_typo(&n.text, tok, len) {
                        ranges.push(m.at);
                        found = true;
                    }
                }
                if found {
                    break;
                }
            }
        }
        ranges.sort_by_key(|r| r.start);
        let mut highlights = Vec::new();
        for r in ranges {
            n.to_orig(r, &mut highlights);
        }
        highlights.sort_by_key(|r| r.start);
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(highlights.len());
        for r in highlights {
            match merged.last_mut() {
                Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
                _ => merged.push(r),
            }
        }
        merged
    }
}

/// A title's normalised text with maps back to the original, for highlights.
struct TitleMap {
    text: String,
    compact: String,
    /// For each byte of `text`, the original byte range of its source char.
    /// Separator spaces map to an empty range.
    orig: Vec<Range<usize>>,
    /// For each byte of `compact`, its offset in `text`.
    compact_to_text: Vec<usize>,
}

impl TitleMap {
    fn new(s: &str) -> TitleMap {
        let mut n = TitleMap {
            text: String::with_capacity(s.len()),
            compact: String::with_capacity(s.len()),
            orig: Vec::with_capacity(s.len()),
            compact_to_text: Vec::with_capacity(s.len()),
        };
        let mut in_word = false;
        for (i, ch) in s.char_indices() {
            let end = i + ch.len_utf8();
            if ch.is_alphanumeric() {
                if !in_word && !n.text.is_empty() {
                    n.text.push(' ');
                    n.orig.push(i..i);
                }
                in_word = true;
                for lc in ch.to_lowercase() {
                    let before = n.text.len();
                    n.text.push(lc);
                    n.compact.push(lc);
                    for k in before..n.text.len() {
                        n.orig.push(i..end);
                        n.compact_to_text.push(k);
                    }
                }
            } else {
                in_word = false;
            }
        }
        n
    }

    /// Maps a byte range of `text` to original byte ranges (one per char run).
    fn to_orig(&self, r: Range<usize>, out: &mut Vec<Range<usize>>) {
        for o in &self.orig[r] {
            if o.is_empty() {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end >= o.start => last.end = last.end.max(o.end),
                _ => out.push(o.clone()),
            }
        }
    }

    fn compact_range_to_text(&self, r: Range<usize>) -> Range<usize> {
        let start = self.compact_to_text[r.start];
        let end = self.compact_to_text[r.end - 1] + 1;
        start..end
    }
}

impl SearchIndex {
    /// Builds an index. Duplicate ids are allowed here; the registry tests
    /// reject them. Entries named by another entry's `replaces` are dropped.
    pub fn new(entries: impl IntoIterator<Item = SettingEntry>) -> SearchIndex {
        let all: Vec<SettingEntry> = entries.into_iter().collect();
        let by_id: HashMap<&str, usize> = all.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        let mut hidden: HashSet<&str> = HashSet::new();
        let mut dangling = Vec::new();
        for e in &all {
            for &r in e.replaces {
                if by_id.contains_key(r) {
                    hidden.insert(r);
                } else {
                    dangling.push((e.id, r));
                }
            }
        }
        let bytes: usize = all
            .iter()
            .map(|e| {
                e.title.len()
                    + e.description.len()
                    + e.keywords.iter().map(|k| k.len() + 1).sum::<usize>()
                    + 24
            })
            .sum();
        let mut idx = SearchIndex {
            items: Vec::with_capacity(all.len()),
            keywords: Vec::with_capacity(all.iter().map(|e| e.keywords.len()).sum()),
            text: String::with_capacity(bytes),
            compact: String::with_capacity(bytes),
            groups: Vec::new(),
            dangling,
            vocab: OnceLock::new(),
        };
        let mut group_ids: HashMap<&'static str, u32> = HashMap::new();
        for e in &all {
            if hidden.contains(e.id) {
                continue;
            }
            // A replacing entry joins the group of what it replaces, so the
            // classic routes stay reachable from the native page's result.
            let group = e.group.or_else(|| {
                e.replaces
                    .iter()
                    .find_map(|r| by_id.get(r).and_then(|&i| all[i].group))
            });
            let group = match group {
                Some(g) => {
                    let next = idx.groups.len() as u32;
                    let id = *group_ids.entry(g).or_insert(next);
                    if id == next {
                        idx.groups.push(Vec::new());
                    }
                    idx.groups[id as usize].push(idx.items.len() as u32);
                    id
                }
                None => NO_GROUP,
            };
            // Native entries are never demoted: a page's anchored entries
            // (`system.power.plan`) have the page's own id as a prefix.
            let child = !e.target.is_native()
                && e.id
                    .rfind(['-', '.'])
                    .is_some_and(|i| by_id.contains_key(&e.id[..i]));
            let h0 = (idx.text.len() as u32, idx.compact.len() as u32);
            let title = idx.push_field(e.title);
            let k0 = idx.keywords.len() as u32;
            for k in e.keywords {
                let f = idx.push_field(k);
                idx.keywords.push(f);
            }
            let k1 = idx.keywords.len() as u32;
            let description = idx.push_field(e.description);
            let category = idx.push_field(e.category.label());
            let hay = Fld {
                t0: h0.0,
                t1: idx.text.len() as u32,
                c0: h0.1,
                c1: idx.compact.len() as u32,
            };
            // Initials go after the haystack so they never match as words.
            let letters: String = initial_words(idx.view(title).text)
                .iter()
                .map(|&(_, c)| c)
                .collect();
            let initials = idx.push_field(&letters);
            idx.items.push(Item {
                entry: *e,
                group,
                child,
                title,
                initials,
                k0,
                k1,
                description,
                category,
                hay,
            });
        }
        idx
    }

    /// Number of entries (replaced entries are not counted).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True if the index has no entries.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Every visible entry, in insertion order. Entries hidden because a
    /// native page replaces them are not listed.
    pub fn entries(&self) -> impl Iterator<Item = &SettingEntry> {
        self.items.iter().map(|i| &i.entry)
    }

    /// `(entry id, id)` pairs where the entry's `replaces` names an id that is
    /// not in the index. Pages and the registry test this is empty.
    pub fn dangling_replaces(&self) -> &[(&'static str, &'static str)] {
        &self.dangling
    }

    /// Ranked results for `query`, at most `limit`. An empty query returns
    /// nothing.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let (qtext, _) = normalized(query);
        let words: Vec<&str> = qtext.split(' ').filter(|t| !t.is_empty()).collect();
        if words.is_empty() || limit == 0 {
            return Vec::new();
        }
        let all_stop = words.iter().all(|w| STOP.contains(w));
        let mut toks: Vec<Tok> = words
            .iter()
            .map(|&w| {
                let len = w.chars().count();
                Tok {
                    text: w,
                    len,
                    stem: (len >= 4 && w.ends_with('s') && !w.ends_with("ss"))
                        .then(|| &w[..w.len() - 1]),
                    stop: !all_stop && STOP.contains(&w),
                    alts: Vec::new(),
                }
            })
            .collect();
        let content: Vec<&str> = toks.iter().filter(|t| !t.stop).map(|t| t.text).collect();
        let phrase = if content.len() >= 2 {
            content.join(" ")
        } else {
            String::new()
        };

        let scan = |toks: &[Tok]| -> Vec<(u32, usize)> {
            self.items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| self.score_item(item, toks, &phrase).map(|s| (s, i)))
                .collect()
        };
        let mut scored = scan(&toks);
        // Typos are only forgiven when the exact search finds nothing or
        // only weak matches (letters scattered over a title).
        if scored.iter().map(|&(s, _)| s).max().unwrap_or(0) < 150 {
            let mut any = false;
            for t in toks.iter_mut().filter(|t| !t.stop && t.len >= 4) {
                t.alts = self.corrections(t.text, t.len);
                any |= !t.alts.is_empty();
            }
            if any {
                scored = scan(&toks);
            }
        }

        // Collapse each group into its representative.
        let mut group_best = vec![0u32; self.groups.len()];
        for &(s, i) in &scored {
            let g = self.items[i].group;
            if g != NO_GROUP {
                group_best[g as usize] = group_best[g as usize].max(s);
            }
        }
        let mut rep: Vec<Option<(u8, u32, usize)>> = vec![None; self.groups.len()];
        for &(s, i) in &scored {
            let g = self.items[i].group;
            if g == NO_GROUP || s * 2 < group_best[g as usize] {
                continue;
            }
            let cand = (self.items[i].entry.target.route_rank(), s, i);
            let slot = &mut rep[g as usize];
            let better = match *slot {
                None => true,
                Some((r, sc, _)) => cand.0 < r || (cand.0 == r && cand.1 > sc),
            };
            if better {
                *slot = Some(cand);
            }
        }
        let mut ranked: Vec<(u32, usize)> = Vec::with_capacity(scored.len());
        for &(s, i) in &scored {
            let g = self.items[i].group;
            if g == NO_GROUP {
                ranked.push((s, i));
            } else if let Some((_, _, r)) = rep[g as usize]
                && r == i
            {
                ranked.push((group_best[g as usize], i));
            }
        }
        ranked.sort_by(|&(sa, a), &(sb, b)| {
            let (ia, ib) = (&self.items[a], &self.items[b]);
            sb.cmp(&sa)
                .then(
                    ia.entry
                        .target
                        .route_rank()
                        .cmp(&ib.entry.target.route_rank()),
                )
                .then(ia.entry.title.len().cmp(&ib.entry.title.len()))
                .then(ia.entry.title.cmp(ib.entry.title))
        });
        ranked.truncate(limit);

        ranked
            .into_iter()
            .map(|(score, i)| {
                let item = &self.items[i];
                let mut alternates: Vec<SettingEntry> = if item.group == NO_GROUP {
                    Vec::new()
                } else {
                    self.groups[item.group as usize]
                        .iter()
                        .filter(|&&m| m as usize != i)
                        .map(|&m| self.items[m as usize].entry)
                        .collect()
                };
                alternates.sort_by_key(|e| e.target.route_rank());
                SearchHit {
                    entry: item.entry,
                    score,
                    highlights: self.highlights(item.entry.title, &toks),
                    alternates,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, PageId, SettingTarget};

    const P: PageId = PageId::new("test.page");

    fn e(id: &'static str, title: &'static str, kw: &'static [&'static str]) -> SettingEntry {
        SettingEntry::new(
            id,
            title,
            "",
            kw,
            Category::Network,
            SettingTarget::ms_settings("ms-settings:"),
        )
    }

    fn index() -> SearchIndex {
        SearchIndex::new([
            e("dns", "DNS servers", &["name server", "resolver"]),
            e("wifi", "Wi-Fi", &["wireless", "wlan"]),
            e("power", "Power mode", &["battery", "performance"]),
            e("bt", "Bluetooth devices", &[]),
            e("adapter", "Network adapters", &["nic", "ethernet"]),
            e("display", "Display resolution", &["screen"]),
            e("proxy", "Proxy", &[]),
            e("sharing", "Advanced sharing settings", &["dns"]),
        ])
    }

    fn ids(hits: &[SearchHit]) -> Vec<&'static str> {
        hits.iter().map(|h| h.entry.id).collect()
    }

    #[test]
    fn is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<SearchIndex>();
    }

    #[test]
    fn empty_query_returns_nothing() {
        assert!(index().search("", 10).is_empty());
        assert!(index().search("  - ", 10).is_empty());
    }

    #[test]
    fn title_beats_keyword() {
        let hits = index().search("dns", 10);
        assert_eq!(ids(&hits), ["dns", "sharing"]);
    }

    #[test]
    fn separators_are_ignored() {
        let hits = index().search("wifi", 10);
        assert_eq!(ids(&hits)[0], "wifi");
        assert_eq!(hits[0].highlights, vec![0..2, 3..5]);
    }

    #[test]
    fn case_insensitive_and_prefix() {
        let hits = index().search("BLUE", 10);
        assert_eq!(ids(&hits), ["bt"]);
        assert_eq!(hits[0].highlights, vec![0..4]);
    }

    #[test]
    fn keywords_find_entries() {
        assert_eq!(ids(&index().search("nic", 10)), ["adapter"]);
        assert_eq!(ids(&index().search("battery", 10)), ["power"]);
    }

    #[test]
    fn fuzzy_abbreviation() {
        let hits = index().search("pwr", 10);
        assert_eq!(ids(&hits), ["power"]);
        assert_eq!(hits[0].highlights, vec![0..1, 2..3, 4..5]);
    }

    #[test]
    fn all_tokens_must_match() {
        assert_eq!(ids(&index().search("network adapt", 10)), ["adapter"]);
        assert!(index().search("network zebra", 10).is_empty());
    }

    #[test]
    fn filler_tokens_do_not_exclude() {
        assert_eq!(ids(&index().search("change dns", 10))[0], "dns");
        assert_eq!(
            ids(&index().search("how to change the proxy", 10)),
            ["proxy"]
        );
        // A query of only filler still searches.
        assert!(!index().search("settings", 10).is_empty());
    }

    #[test]
    fn typos_and_plurals() {
        assert_eq!(ids(&index().search("blutooth", 10))[0], "bt");
        assert_eq!(ids(&index().search("prxoy", 10))[0], "proxy");
        assert_eq!(ids(&index().search("adapter", 10))[0], "adapter");
        assert_eq!(ids(&index().search("proxys", 10))[0], "proxy");
        assert_eq!(ids(&index().search("servers", 10))[0], "dns");
    }

    #[test]
    fn initials_find_titles() {
        let idx = SearchIndex::new([
            e("uac", "User Account Control settings", &[]),
            e("other", "Uniform access", &[]),
        ]);
        let hits = idx.search("uac", 10);
        assert_eq!(ids(&hits)[0], "uac");
        assert_eq!(hits[0].highlights, vec![0..1, 5..6, 13..14]);
    }

    #[test]
    fn short_tokens_do_not_match_inside_words() {
        let idx = SearchIndex::new([e("a", "Display options", &[]), e("b", "IP address", &[])]);
        assert_eq!(ids(&idx.search("ip", 10)), ["b"]);
    }

    #[test]
    fn phrase_bonus_for_keyword_phrase() {
        let idx = SearchIndex::new([
            e("a", "Date & time", &["time zone"]),
            e("b", "Zone alarm time", &[]),
        ]);
        assert_eq!(ids(&idx.search("time zone", 10))[0], "a");
    }

    #[test]
    fn word_prefix_beats_inside_match() {
        let idx = SearchIndex::new([e("a", "Reproxy thing", &[]), e("b", "Proxy", &[])]);
        assert_eq!(ids(&idx.search("proxy", 10)), ["b", "a"]);
    }

    #[test]
    fn limit_is_respected() {
        assert_eq!(index().search("s", 2).len(), 2);
    }

    #[test]
    fn native_pages_win_ties() {
        let mut native = e("n", "Proxy", &[]);
        native.target = SettingTarget::page(P);
        let idx = SearchIndex::new([e("w", "Proxy", &[]), native]);
        assert_eq!(ids(&idx.search("proxy", 10)), ["n", "w"]);
    }

    #[test]
    fn anchored_native_entries_are_not_demoted_as_sub_pages() {
        // The registry adds an entry named after the page ("x.y") next to the
        // page's anchored entries ("x.y.z"); a Windows entry with the same
        // title must not beat the anchored one.
        let page = PageId::new("x.y");
        let mut anchored = e("x.y.z", "Proxy", &[]);
        anchored.target = SettingTarget::anchor(page, "z");
        let mut top = e("x.y", "Proxy settings page", &[]);
        top.target = SettingTarget::page(page);
        let idx = SearchIndex::new([e("w", "Proxy", &[]), anchored, top]);
        assert_eq!(ids(&idx.search("proxy", 10))[0], "x.y.z");
    }

    #[test]
    fn sub_pages_lose_ties_to_their_parent() {
        let idx = SearchIndex::new([
            e("ms.lang-options", "Language options", &[]),
            e("ms.lang", "Language and region", &[]),
        ]);
        assert_eq!(ids(&idx.search("language", 10))[0], "ms.lang");
    }

    #[test]
    fn non_ascii_highlights_map_back() {
        let idx = SearchIndex::new([e("a", "Énergie", &[])]);
        let hits = idx.search("ÉNER", 10);
        assert_eq!(hits[0].highlights, vec![0..5]);
        assert_eq!(&"Énergie"[0..5], "Éner");
    }

    #[test]
    fn group_members_collapse_to_the_best_route() {
        let mut classic = e("classic", "Network Connections", &["adapters"]);
        classic.target = SettingTarget::ControlPanel(crate::ControlPanelItem::NetworkConnections);
        let classic = classic.in_group("g.net");
        let modern = e("modern", "Advanced network settings", &["adapters"]).in_group("g.net");
        let idx = SearchIndex::new([classic, modern]);
        let hits = idx.search("adapters", 10);
        assert_eq!(ids(&hits), ["modern"]);
        assert_eq!(hits[0].alternates, vec![classic]);
        // A query that only the classic route answers well shows that route.
        let hits = idx.search("network connections", 10);
        assert_eq!(ids(&hits), ["classic"]);
        assert_eq!(hits[0].alternates, vec![modern]);
    }

    #[test]
    fn a_native_page_replaces_and_hides_entries() {
        let win = e("ms.dns", "DNS servers", &["resolver"]).in_group("g.dns");
        let classic = e("cpl.dns", "DNS client", &["resolver"]).in_group("g.dns");
        let mut native = e("network.dns", "DNS servers", &[]).replacing(&["ms.dns"]);
        native.target = SettingTarget::page(P);
        let idx = SearchIndex::new([win, classic, native]);
        assert_eq!(idx.len(), 2);
        let hits = idx.search("dns", 10);
        assert_eq!(ids(&hits), ["network.dns"]);
        // The classic route stays reachable from the native result.
        assert_eq!(hits[0].alternates, vec![classic]);
        assert!(idx.entries().all(|e| e.id != "ms.dns"));
        assert!(idx.dangling_replaces().is_empty());
    }

    #[test]
    fn dangling_replaces_are_reported() {
        let native = e("n", "Thing", &[]).replacing(&["ms.nothing"]);
        let idx = SearchIndex::new([native]);
        assert_eq!(idx.dangling_replaces(), [("n", "ms.nothing")]);
    }
}
