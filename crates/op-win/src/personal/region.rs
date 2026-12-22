//! Region and formats: the date and time patterns, first day of the week,
//! number and currency formats, and the home location.
//!
//! Per-user (`HKCU\Control Panel\International`), written with
//! `SetLocaleInfoW`. The regional format itself (which locale the defaults
//! come from), the display language and the system locale are not written
//! here: they reset every override or need an administrator and a restart,
//! so the page links to Windows for them.
//!
//! The preview is a pure function over a snapshot of the locale's names, so
//! typing or picking never calls the system.

use crate::Error;
use crate::personal::WriteError;
use crate::personal::clock::LocalTime;

// --- Fields ---------------------------------------------------------------------

/// A setting that can be changed on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatField {
    ShortDate,
    LongDate,
    ShortTime,
    LongTime,
    /// 0 = Monday .. 6 = Sunday.
    FirstDay,
    Decimal,
    Thousands,
    Currency,
    Measurement,
    ListSeparator,
}

impl FormatField {
    pub const ALL: [FormatField; 10] = [
        FormatField::ShortDate,
        FormatField::LongDate,
        FormatField::ShortTime,
        FormatField::LongTime,
        FormatField::FirstDay,
        FormatField::Decimal,
        FormatField::Thousands,
        FormatField::Currency,
        FormatField::Measurement,
        FormatField::ListSeparator,
    ];

    /// Stable id, used in journal keys.
    pub fn key(self) -> &'static str {
        match self {
            FormatField::ShortDate => "short_date",
            FormatField::LongDate => "long_date",
            FormatField::ShortTime => "short_time",
            FormatField::LongTime => "long_time",
            FormatField::FirstDay => "first_day",
            FormatField::Decimal => "decimal",
            FormatField::Thousands => "thousands",
            FormatField::Currency => "currency",
            FormatField::Measurement => "measurement",
            FormatField::ListSeparator => "list_separator",
        }
    }

    pub fn from_key(s: &str) -> Option<FormatField> {
        FormatField::ALL.into_iter().find(|f| f.key() == s)
    }

    /// A name for sentences ("Short date set to ...").
    pub fn label(self) -> &'static str {
        match self {
            FormatField::ShortDate => "Short date",
            FormatField::LongDate => "Long date",
            FormatField::ShortTime => "Short time",
            FormatField::LongTime => "Long time",
            FormatField::FirstDay => "First day of week",
            FormatField::Decimal => "Decimal symbol",
            FormatField::Thousands => "Digit grouping symbol",
            FormatField::Currency => "Currency symbol",
            FormatField::Measurement => "Measurement system",
            FormatField::ListSeparator => "List separator",
        }
    }
}

/// Metric or US units (`LOCALE_IMEASURE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measurement {
    Metric,
    Us,
}

impl Measurement {
    pub fn from_raw(s: &str) -> Measurement {
        if s.trim() == "1" {
            Measurement::Us
        } else {
            Measurement::Metric
        }
    }

    pub fn raw(self) -> &'static str {
        match self {
            Measurement::Metric => "0",
            Measurement::Us => "1",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Measurement::Metric => "Metric",
            Measurement::Us => "US",
        }
    }
}

/// The user's formats, as the locale reports them (overrides included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formats {
    /// The regional format's locale name, e.g. `en-US`.
    pub locale: String,
    pub short_date: String,
    pub long_date: String,
    pub short_time: String,
    pub long_time: String,
    /// 0 = Monday .. 6 = Sunday.
    pub first_day: u8,
    pub decimal: String,
    pub thousands: String,
    /// Digit group sizes from the left of the decimal point, from
    /// `LOCALE_SGROUPING` (`3;0` is 3 digits repeating; `3;2;0` is Indian).
    /// A final 0 means "repeat the last group", which [`group_digits`] honours.
    pub grouping: Vec<u8>,
    pub currency_symbol: String,
    /// `LOCALE_ICURRENCY`: 0 `$1.1`, 1 `1.1$`, 2 `$ 1.1`, 3 `1.1 $`.
    pub currency_position: u8,
    /// `LOCALE_ICURRDIGITS`.
    pub currency_digits: u8,
    pub measurement: Measurement,
    pub list_separator: String,
}

impl Formats {
    /// The value of one field, as it is written back.
    pub fn get(&self, f: FormatField) -> String {
        match f {
            FormatField::ShortDate => self.short_date.clone(),
            FormatField::LongDate => self.long_date.clone(),
            FormatField::ShortTime => self.short_time.clone(),
            FormatField::LongTime => self.long_time.clone(),
            FormatField::FirstDay => self.first_day.to_string(),
            FormatField::Decimal => self.decimal.clone(),
            FormatField::Thousands => self.thousands.clone(),
            FormatField::Currency => self.currency_symbol.clone(),
            FormatField::Measurement => self.measurement.raw().to_string(),
            FormatField::ListSeparator => self.list_separator.clone(),
        }
    }

    /// A copy with one field changed. Does not validate; see
    /// [`validate_format`].
    pub fn with(&self, f: FormatField, v: &str) -> Formats {
        let mut out = self.clone();
        match f {
            FormatField::ShortDate => out.short_date = v.into(),
            FormatField::LongDate => out.long_date = v.into(),
            FormatField::ShortTime => out.short_time = v.into(),
            FormatField::LongTime => out.long_time = v.into(),
            FormatField::FirstDay => out.first_day = v.trim().parse().unwrap_or(out.first_day),
            FormatField::Decimal => out.decimal = v.into(),
            FormatField::Thousands => out.thousands = v.into(),
            FormatField::Currency => out.currency_symbol = v.into(),
            FormatField::Measurement => out.measurement = Measurement::from_raw(v),
            FormatField::ListSeparator => out.list_separator = v.into(),
        }
        out
    }

    /// Whether the short time pattern is a 24-hour one.
    pub fn is_24_hour(&self) -> bool {
        is_24_hour(&self.short_time)
    }
}

/// The home location (`GetUserDefaultGeoName`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeoLocation {
    /// An ISO 3166-1 alpha-2 code (`US`) or a UN M.49 region (`150`).
    pub code: String,
    pub name: String,
}

impl GeoLocation {
    /// Whether `s` has the shape of a geo name: two ASCII letters or three
    /// digits.
    pub fn is_valid_code(s: &str) -> bool {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
            || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
    }
}

/// Day and month names of the regional format, loaded once so previews never
/// call the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionNames {
    pub months: [String; 12],
    pub months_short: [String; 12],
    /// Monday first.
    pub days: [String; 7],
    pub days_short: [String; 7],
    pub am: String,
    pub pm: String,
}

impl RegionNames {
    /// English names (the fake, and a fallback when the locale cannot be read).
    pub fn english() -> RegionNames {
        let m = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let d = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        RegionNames {
            months: m.map(String::from),
            months_short: m.map(|s| s[..3].to_string()),
            days: d.map(String::from),
            days_short: d.map(|s| s[..3].to_string()),
            am: "AM".into(),
            pm: "PM".into(),
        }
    }
}

// --- Patterns -----------------------------------------------------------------------

/// Whether a pattern formats a date or a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternKind {
    Date,
    Time,
}

/// One piece of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Literal(String),
    /// A run of the same pattern letter.
    Token(char, usize),
}

/// Splits a pattern into literals and letter runs. Quoted text is a literal
/// and `''` is one quote. Returns `None` for an unclosed quote.
fn pieces(p: &str) -> Option<Vec<Piece>> {
    let chars: Vec<char> = p.chars().collect();
    let mut out: Vec<Piece> = Vec::new();
    fn push_lit(out: &mut Vec<Piece>, s: &str) {
        if let Some(Piece::Literal(l)) = out.last_mut() {
            l.push_str(s);
        } else {
            out.push(Piece::Literal(s.to_string()));
        }
    }
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                push_lit(&mut out, "'");
                i += 2;
                continue;
            }
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        push_lit(&mut out, "'");
                        i += 2;
                        continue;
                    }
                    closed = true;
                    i += 1;
                    break;
                }
                let mut b = [0u8; 4];
                push_lit(&mut out, chars[i].encode_utf8(&mut b));
                i += 1;
            }
            if !closed {
                return None;
            }
        } else if c.is_ascii_alphabetic() {
            let mut n = 1;
            while chars.get(i + n) == Some(&c) {
                n += 1;
            }
            out.push(Piece::Token(c, n));
            i += n;
        } else {
            let mut b = [0u8; 4];
            push_lit(&mut out, c.encode_utf8(&mut b));
            i += 1;
        }
    }
    Some(out)
}

/// The longest run each letter may have.
fn max_run(c: char) -> usize {
    match c {
        'd' => 4,
        'M' => 4,
        'y' => 5,
        'g' => 2,
        'h' | 'H' | 'm' | 's' | 't' => 2,
        _ => 0,
    }
}

/// Checks a date or time pattern: at most 79 characters, balanced quotes,
/// only the letters the kind allows (each in a run Windows accepts), at least
/// one field.
pub fn validate_pattern(kind: PatternKind, p: &str) -> Result<(), String> {
    if p.is_empty() {
        return Err("the pattern is empty".into());
    }
    if p.chars().count() > 79 {
        return Err("the pattern is too long".into());
    }
    if p.chars().any(char::is_control) {
        return Err("the pattern has control characters".into());
    }
    let ps = pieces(p).ok_or("a quote is not closed")?;
    let allowed: &str = match kind {
        PatternKind::Date => "dMyg",
        PatternKind::Time => "hHmst",
    };
    let mut fields = 0;
    for piece in &ps {
        if let Piece::Token(c, n) = piece {
            if !allowed.contains(*c) {
                return Err(format!(
                    "'{c}' is not a {} pattern letter (quote it to show it as text)",
                    match kind {
                        PatternKind::Date => "date",
                        PatternKind::Time => "time",
                    }
                ));
            }
            if *n > max_run(*c) {
                return Err(format!("too many '{c}' in a row"));
            }
            fields += 1;
        }
    }
    if fields == 0 {
        return Err("the pattern shows nothing".into());
    }
    Ok(())
}

/// Formats `t` with a date or time `pattern`, using `names`. A pattern that
/// does not parse comes back as typed.
pub fn format_pattern(pattern: &str, names: &RegionNames, t: &LocalTime) -> String {
    let Some(ps) = pieces(pattern) else {
        return pattern.to_string();
    };
    let wd = t.weekday() as usize;
    let h12 = match t.hour % 12 {
        0 => 12,
        h => h,
    };
    let pm = t.hour >= 12;
    let mut out = String::new();
    for piece in ps {
        match piece {
            Piece::Literal(s) => out.push_str(&s),
            Piece::Token(c, n) => match (c, n) {
                ('d', 1) => out.push_str(&t.day.to_string()),
                ('d', 2) => out.push_str(&format!("{:02}", t.day)),
                ('d', 3) => out.push_str(&names.days_short[wd]),
                ('d', _) => out.push_str(&names.days[wd]),
                ('M', 1) => out.push_str(&t.month.to_string()),
                ('M', 2) => out.push_str(&format!("{:02}", t.month)),
                ('M', 3) => out.push_str(&names.months_short[t.month as usize - 1]),
                ('M', _) => out.push_str(&names.months[t.month as usize - 1]),
                ('y', 1) => out.push_str(&(t.year % 100).to_string()),
                ('y', 2) => out.push_str(&format!("{:02}", t.year % 100)),
                ('y', _) => out.push_str(&format!("{:04}", t.year)),
                ('g', _) => out.push_str("A.D."),
                ('h', 1) => out.push_str(&h12.to_string()),
                ('h', _) => out.push_str(&format!("{h12:02}")),
                ('H', 1) => out.push_str(&t.hour.to_string()),
                ('H', _) => out.push_str(&format!("{:02}", t.hour)),
                ('m', 1) => out.push_str(&t.minute.to_string()),
                ('m', _) => out.push_str(&format!("{:02}", t.minute)),
                ('s', 1) => out.push_str(&t.second.to_string()),
                ('s', _) => out.push_str(&format!("{:02}", t.second)),
                ('t', 1) => {
                    let s = if pm { &names.pm } else { &names.am };
                    out.extend(s.chars().next());
                }
                ('t', _) => out.push_str(if pm { &names.pm } else { &names.am }),
                (other, _) => out.push(other),
            },
        }
    }
    out
}

/// Whether a time pattern shows hours on the 24-hour clock.
pub fn is_24_hour(pattern: &str) -> bool {
    pieces(pattern).is_some_and(|ps| ps.iter().any(|p| matches!(p, Piece::Token('H', _))))
}

fn render(ps: &[Piece]) -> String {
    let mut out = String::new();
    for p in ps {
        match p {
            Piece::Literal(s) => {
                // Quote letters and quotes, so they are not read as fields.
                let mut quoted = false;
                for c in s.chars() {
                    let special = c.is_ascii_alphabetic() || c == '\'';
                    if special && !quoted {
                        out.push('\'');
                        quoted = true;
                    } else if !special && quoted {
                        out.push('\'');
                        quoted = false;
                    }
                    if c == '\'' {
                        out.push('\'');
                    }
                    out.push(c);
                }
                if quoted {
                    out.push('\'');
                }
            }
            Piece::Token(c, n) => out.extend(std::iter::repeat_n(*c, *n)),
        }
    }
    out
}

/// A 24-hour version of a time pattern: `h` becomes `H` and the AM/PM mark
/// goes (with the space before it).
pub fn to_24_hour(pattern: &str) -> String {
    let Some(mut ps) = pieces(pattern) else {
        return pattern.to_string();
    };
    for p in ps.iter_mut() {
        if let Piece::Token('h', n) = p {
            *p = Piece::Token('H', *n);
        }
    }
    let mut out: Vec<Piece> = Vec::new();
    for p in ps {
        if matches!(p, Piece::Token('t', _)) {
            if let Some(Piece::Literal(l)) = out.last_mut() {
                *l = l.trim_end().to_string();
                if l.is_empty() {
                    out.pop();
                }
            }
            continue;
        }
        out.push(p);
    }
    // A mark at the start leaves a space in front of what follows.
    if let Some(Piece::Literal(l)) = out.first_mut() {
        *l = l.trim_start().to_string();
        if l.is_empty() {
            out.remove(0);
        }
    }
    render(&out)
}

/// A 12-hour version of a time pattern: `H` becomes `h` and ` tt` is added
/// if there is no AM/PM mark.
pub fn to_12_hour(pattern: &str) -> String {
    let Some(mut ps) = pieces(pattern) else {
        return pattern.to_string();
    };
    for p in ps.iter_mut() {
        if let Piece::Token('H', n) = p {
            *p = Piece::Token('h', *n);
        }
    }
    if !ps.iter().any(|p| matches!(p, Piece::Token('t', _))) {
        ps.push(Piece::Literal(" ".into()));
        ps.push(Piece::Token('t', 2));
    }
    render(&ps)
}

// --- Other fields -------------------------------------------------------------------

/// Checks the value for one field before it goes to Windows.
pub fn validate_format(field: FormatField, v: &str) -> Result<(), String> {
    let symbol = |max: usize, min: usize, what: &str| -> Result<(), String> {
        let n = v.chars().count();
        if n < min || n > max {
            return Err(format!("{what} must be {min} to {max} characters"));
        }
        if v.chars().any(|c| c.is_control() || c.is_ascii_digit()) {
            return Err(format!(
                "{what} cannot contain digits or control characters"
            ));
        }
        Ok(())
    };
    match field {
        FormatField::ShortDate | FormatField::LongDate => validate_pattern(PatternKind::Date, v),
        FormatField::ShortTime | FormatField::LongTime => validate_pattern(PatternKind::Time, v),
        FormatField::FirstDay => match v.parse::<u8>() {
            Ok(n) if n <= 6 && v.len() == 1 => Ok(()),
            _ => Err("the first day must be 0 (Monday) to 6 (Sunday)".into()),
        },
        FormatField::Decimal => symbol(3, 1, "the decimal symbol"),
        FormatField::Thousands => symbol(3, 0, "the digit grouping symbol"),
        FormatField::ListSeparator => symbol(3, 1, "the list separator"),
        FormatField::Currency => {
            let n = v.chars().count();
            if !(1..=13).contains(&n) || v.chars().any(char::is_control) {
                Err("the currency symbol must be 1 to 13 characters".into())
            } else {
                Ok(())
            }
        }
        FormatField::Measurement => match v {
            "0" | "1" => Ok(()),
            _ => Err("the measurement system must be metric or US".into()),
        },
    }
}

/// Parses `LOCALE_SGROUPING` (`3;0`, `3;2;0`) into group sizes.
pub fn parse_grouping(s: &str) -> Vec<u8> {
    let v: Vec<u8> = s
        .split(';')
        .filter_map(|p| p.trim().parse::<u8>().ok())
        .collect();
    if v.is_empty() { vec![3, 0] } else { v }
}

/// Splits `digits` (no sign, no separators) into groups per `grouping`,
/// joined with `sep`. A trailing 0 repeats the last group; without one the
/// leftover digits form a single group.
pub fn group_digits(digits: &str, grouping: &[u8], sep: &str) -> String {
    let repeat = grouping.last() == Some(&0);
    let sizes: Vec<usize> = grouping
        .iter()
        .copied()
        .filter(|&n| n != 0)
        .map(usize::from)
        .collect();
    let mut groups: Vec<&str> = Vec::new();
    let mut rest = digits;
    let mut i = 0;
    loop {
        let size = match (sizes.get(i), sizes.last()) {
            (Some(&n), _) => n,
            (None, Some(&n)) if repeat => n,
            _ => break,
        };
        if rest.len() <= size {
            break;
        }
        let (head, tail) = rest.split_at(rest.len() - size);
        groups.push(tail);
        rest = head;
        i += 1;
    }
    groups.push(rest);
    groups.reverse();
    groups.join(sep)
}

/// A number with the user's separators and grouping, to `decimals` places.
pub fn format_number(value: f64, decimals: usize, f: &Formats) -> String {
    let neg = value < 0.;
    let s = format!("{:.*}", decimals, value.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&group_digits(int, &f.grouping, &f.thousands));
    if !frac.is_empty() {
        out.push_str(&f.decimal);
        out.push_str(frac);
    }
    out
}

/// An amount of money with the user's symbol and placement.
pub fn format_currency(value: f64, f: &Formats) -> String {
    let n = format_number(value.abs(), f.currency_digits as usize, f);
    let body = match f.currency_position {
        0 => format!("{}{n}", f.currency_symbol),
        1 => format!("{n}{}", f.currency_symbol),
        2 => format!("{} {n}", f.currency_symbol),
        _ => format!("{n} {}", f.currency_symbol),
    };
    if value < 0. { format!("-{body}") } else { body }
}

/// The live preview shown beside the format controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub short_date: String,
    pub long_date: String,
    pub short_time: String,
    pub long_time: String,
    pub number: String,
    pub currency: String,
}

/// Formats a fixed date, time, number and amount with `formats`. Pure.
pub fn preview(formats: &Formats, names: &RegionNames, now: &LocalTime) -> Preview {
    Preview {
        short_date: format_pattern(&formats.short_date, names, now),
        long_date: format_pattern(&formats.long_date, names, now),
        short_time: format_pattern(&formats.short_time, names, now),
        long_time: format_pattern(&formats.long_time, names, now),
        number: format_number(1_234_567.89, 2, formats),
        currency: format_currency(1_234.56, formats),
    }
}

// --- Traits -----------------------------------------------------------------------------

/// Reads the regional formats. Blocking; call off the UI thread.
pub trait RegionRead: Send + Sync {
    /// The user's formats, overrides included.
    fn formats(&self) -> Result<Formats, Error>;
    /// The locale's own defaults, ignoring user overrides (what "Reset"
    /// returns to).
    fn defaults(&self) -> Result<Formats, Error>;
    /// Day and month names for previews.
    fn names(&self) -> Result<RegionNames, Error>;
    fn home_location(&self) -> Result<GeoLocation, Error>;
    /// Every country or region Windows lists, sorted by name.
    fn locations(&self) -> Result<Vec<GeoLocation>, Error>;
}

/// Changes the regional formats. Blocking; call off the UI thread. Per-user:
/// no elevation. One broadcast per call.
pub trait RegionWrite: Send + Sync {
    /// Validates and writes one field. Returns the value before.
    fn set_format(&self, field: FormatField, value: &str) -> Result<String, WriteError>;
    /// Sets the home location by code. Returns the location before.
    fn set_home_location(&self, code: &str) -> Result<GeoLocation, WriteError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us() -> Formats {
        Formats {
            locale: "en-US".into(),
            short_date: "M/d/yyyy".into(),
            long_date: "dddd, MMMM d, yyyy".into(),
            short_time: "h:mm tt".into(),
            long_time: "h:mm:ss tt".into(),
            first_day: 6,
            decimal: ".".into(),
            thousands: ",".into(),
            grouping: vec![3, 0],
            currency_symbol: "$".into(),
            currency_position: 0,
            currency_digits: 2,
            measurement: Measurement::Us,
            list_separator: ",".into(),
        }
    }

    fn t() -> LocalTime {
        // Monday 2026-12-14 15:04:05
        LocalTime::new(2026, 12, 14, 15, 4, 5)
    }

    #[test]
    fn formats_the_probe_values() {
        let n = RegionNames::english();
        assert_eq!(format_pattern("M/d/yyyy", &n, &t()), "12/14/2026");
        assert_eq!(
            format_pattern("dddd, MMMM d, yyyy", &n, &t()),
            "Monday, December 14, 2026"
        );
        assert_eq!(format_pattern("h:mm tt", &n, &t()), "3:04 PM");
        assert_eq!(format_pattern("h:mm:ss tt", &n, &t()), "3:04:05 PM");
    }

    #[test]
    fn formats_other_common_patterns() {
        let n = RegionNames::english();
        let early = LocalTime::new(2026, 1, 5, 0, 7, 9);
        assert_eq!(format_pattern("dd/MM/yyyy", &n, &early), "05/01/2026");
        assert_eq!(format_pattern("yyyy-MM-dd", &n, &early), "2026-01-05");
        assert_eq!(format_pattern("d MMM yy", &n, &early), "5 Jan 26");
        assert_eq!(format_pattern("ddd d.M.yyyy", &n, &early), "Mon 5.1.2026");
        assert_eq!(format_pattern("HH:mm", &n, &early), "00:07");
        assert_eq!(format_pattern("H:mm:ss", &n, &early), "0:07:09");
        assert_eq!(format_pattern("h:mm t", &n, &early), "12:07 A");
        assert_eq!(format_pattern("hh:mm tt", &n, &t()), "03:04 PM");
        // Noon and midnight on the 12-hour clock.
        assert_eq!(
            format_pattern("h tt", &n, &LocalTime::new(2026, 1, 1, 12, 0, 0)),
            "12 PM"
        );
        assert_eq!(format_pattern("h tt", &n, &early), "12 AM");
    }

    #[test]
    fn quoted_text_and_quotes() {
        let n = RegionNames::english();
        assert_eq!(
            format_pattern("d MMMM yyyy 'г'.", &n, &t()),
            "14 December 2026 г."
        );
        assert_eq!(format_pattern("'Day' d", &n, &t()), "Day 14");
        assert_eq!(format_pattern("d ''o''", &n, &t()), "14 'o'");
        // An unclosed quote is shown as typed.
        assert_eq!(format_pattern("d 'x", &n, &t()), "d 'x");
    }

    #[test]
    fn pattern_validation() {
        for ok in [
            "M/d/yyyy",
            "dddd, MMMM d, yyyy",
            "yyyy-MM-dd",
            "d MMMM yyyy 'г'.",
        ] {
            assert!(validate_pattern(PatternKind::Date, ok).is_ok(), "{ok}");
        }
        for ok in ["h:mm tt", "HH:mm:ss", "H:mm", "h.mm.ss tt"] {
            assert!(validate_pattern(PatternKind::Time, ok).is_ok(), "{ok}");
        }
        for (bad, kind) in [
            ("", PatternKind::Date),
            ("dddddd", PatternKind::Date),
            ("MMMMM", PatternKind::Date),
            ("d 'x", PatternKind::Date),
            ("d x", PatternKind::Date),
            ("h:mm", PatternKind::Date),
            ("d/M", PatternKind::Time),
            ("hhh:mm", PatternKind::Time),
            ("///", PatternKind::Date),
            ("'only text'", PatternKind::Time),
            ("d\nM", PatternKind::Date),
        ] {
            assert!(validate_pattern(kind, bad).is_err(), "{bad:?}");
        }
        assert!(validate_pattern(PatternKind::Date, &"d".repeat(80)).is_err());
    }

    #[test]
    fn twelve_and_twenty_four_hour_conversion() {
        assert!(!is_24_hour("h:mm tt"));
        assert!(is_24_hour("HH:mm"));
        assert_eq!(to_24_hour("h:mm tt"), "H:mm");
        assert_eq!(to_24_hour("h:mm:ss tt"), "H:mm:ss");
        assert_eq!(to_24_hour("hh:mm tt"), "HH:mm");
        assert_eq!(to_24_hour("tt h:mm"), "H:mm");
        assert_eq!(to_24_hour("HH:mm"), "HH:mm");
        assert_eq!(to_12_hour("HH:mm"), "hh:mm tt");
        assert_eq!(to_12_hour("H:mm:ss"), "h:mm:ss tt");
        assert_eq!(to_12_hour("h:mm tt"), "h:mm tt");
        // Quoted letters are text and are left alone.
        assert_eq!(to_24_hour("h 'h' mm tt"), "H 'h' mm");
        // Round trips on the default patterns.
        assert_eq!(to_12_hour(&to_24_hour("h:mm tt")), "h:mm tt");
    }

    #[test]
    fn field_validation() {
        assert!(validate_format(FormatField::FirstDay, "0").is_ok());
        assert!(validate_format(FormatField::FirstDay, "6").is_ok());
        assert!(validate_format(FormatField::FirstDay, "7").is_err());
        assert!(validate_format(FormatField::FirstDay, "-1").is_err());
        assert!(validate_format(FormatField::FirstDay, "01").is_err());
        assert!(validate_format(FormatField::Decimal, ",").is_ok());
        assert!(validate_format(FormatField::Decimal, "").is_err());
        assert!(validate_format(FormatField::Decimal, "1").is_err());
        assert!(validate_format(FormatField::Thousands, "").is_ok());
        assert!(validate_format(FormatField::Thousands, " ").is_ok());
        assert!(validate_format(FormatField::Thousands, "abcd").is_err());
        assert!(validate_format(FormatField::Currency, "€").is_ok());
        assert!(validate_format(FormatField::Currency, "").is_err());
        assert!(validate_format(FormatField::Measurement, "1").is_ok());
        assert!(validate_format(FormatField::Measurement, "2").is_err());
    }

    #[test]
    fn numbers_group_by_the_locale() {
        let mut f = us();
        assert_eq!(format_number(1_234_567.89, 2, &f), "1,234,567.89");
        assert_eq!(format_number(0.5, 2, &f), "0.50");
        assert_eq!(format_number(999., 0, &f), "999");
        assert_eq!(format_number(-1234., 0, &f), "-1,234");
        f.decimal = ",".into();
        f.thousands = ".".into();
        assert_eq!(format_number(1_234_567.89, 2, &f), "1.234.567,89");
        f.thousands = "".into();
        assert_eq!(format_number(1_234_567.89, 2, &f), "1234567,89");
        // Indian grouping: 3;2;0.
        f.thousands = ",".into();
        f.decimal = ".".into();
        f.grouping = parse_grouping("3;2;0");
        assert_eq!(format_number(12_345_678.9, 1, &f), "1,23,45,678.9");
        // No repeat: 3 only.
        f.grouping = parse_grouping("3");
        assert_eq!(format_number(12_345_678., 0, &f), "12345,678");
        assert_eq!(parse_grouping(""), vec![3, 0]);
    }

    #[test]
    fn currency_positions() {
        let mut f = us();
        assert_eq!(format_currency(1234.56, &f), "$1,234.56");
        assert_eq!(format_currency(-5., &f), "-$5.00");
        f.currency_symbol = "€".into();
        f.currency_position = 1;
        assert_eq!(format_currency(1234.56, &f), "1,234.56€");
        f.currency_position = 2;
        assert_eq!(format_currency(1234.56, &f), "€ 1,234.56");
        f.currency_position = 3;
        f.currency_digits = 0;
        assert_eq!(format_currency(1234.56, &f), "1,235 €");
    }

    #[test]
    fn preview_uses_the_given_formats_and_names() {
        let p = preview(&us(), &RegionNames::english(), &t());
        assert_eq!(p.short_date, "12/14/2026");
        assert_eq!(p.short_time, "3:04 PM");
        assert_eq!(p.number, "1,234,567.89");
        assert_eq!(p.currency, "$1,234.56");
        let f = us().with(FormatField::ShortTime, "HH:mm");
        assert_eq!(
            preview(&f, &RegionNames::english(), &t()).short_time,
            "15:04"
        );
    }

    #[test]
    fn with_and_get_round_trip_every_field() {
        let f = us();
        for field in FormatField::ALL {
            let v = f.get(field);
            assert_eq!(f.with(field, &v), f, "{field:?}");
            assert_eq!(FormatField::from_key(field.key()), Some(field));
        }
        assert_eq!(f.with(FormatField::FirstDay, "0").first_day, 0);
        assert_eq!(
            f.with(FormatField::Measurement, "0").measurement,
            Measurement::Metric
        );
    }

    #[test]
    fn geo_codes() {
        for ok in ["US", "de", "150", "001"] {
            assert!(GeoLocation::is_valid_code(ok), "{ok}");
        }
        for bad in ["", "U", "USA", "1", "12", "1234", "U1", "é"] {
            assert!(!GeoLocation::is_valid_code(bad), "{bad}");
        }
    }
}
