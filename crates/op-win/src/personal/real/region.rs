//! Regional formats, for real: `GetLocaleInfoEx` reads, `SetLocaleInfoW`
//! writes (per user, no elevation), one `intl` broadcast per write.

use super::broadcast_setting_change;
use crate::Error;
use crate::personal::WriteError;
use crate::personal::reg::{from_wide, wide};
use crate::personal::region::{
    FormatField, Formats, GeoLocation, Measurement, RegionNames, RegionRead, RegionWrite,
    parse_grouping, validate_format,
};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{
    EnumSystemGeoNames, GEO_FRIENDLYNAME, GEOCLASS_NATION, GetGeoInfoEx, GetLocaleInfoEx,
    GetUserDefaultGeoName, GetUserDefaultLocaleName, LOCALE_ICURRDIGITS, LOCALE_ICURRENCY,
    LOCALE_IFIRSTDAYOFWEEK, LOCALE_IMEASURE, LOCALE_NOUSEROVERRIDE, LOCALE_S1159, LOCALE_S2359,
    LOCALE_SABBREVDAYNAME1, LOCALE_SABBREVMONTHNAME1, LOCALE_SCURRENCY, LOCALE_SDAYNAME1,
    LOCALE_SDECIMAL, LOCALE_SGROUPING, LOCALE_SLIST, LOCALE_SLONGDATE, LOCALE_SMONTHNAME1,
    LOCALE_SSHORTDATE, LOCALE_SSHORTTIME, LOCALE_STHOUSAND, LOCALE_STIMEFORMAT,
    LOCALE_USER_DEFAULT, SetLocaleInfoW, SetUserGeoName,
};
use windows::core::BOOL;
use windows::core::PCWSTR;

/// Reads and writes the real regional settings. Cheap to clone.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemRegion;

fn locale_name() -> Vec<u16> {
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is a valid writable buffer.
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    let n = n.max(0) as usize;
    buf[..n.min(85)].to_vec()
}

fn info(locale: &[u16], lctype: u32) -> String {
    let mut buf = [0u16; 256];
    let mut l = locale.to_vec();
    if l.last() != Some(&0) {
        l.push(0);
    }
    // SAFETY: `l` is NUL-terminated and `buf` is writable.
    let n = unsafe { GetLocaleInfoEx(PCWSTR(l.as_ptr()), lctype, Some(&mut buf)) };
    if n <= 0 {
        String::new()
    } else {
        from_wide(&buf)
    }
}

fn read_formats(no_override: bool) -> Formats {
    let loc = locale_name();
    let flag = if no_override {
        LOCALE_NOUSEROVERRIDE
    } else {
        0
    };
    let g = |t: u32| info(&loc, t | flag);
    Formats {
        locale: from_wide(&loc),
        short_date: g(LOCALE_SSHORTDATE),
        long_date: g(LOCALE_SLONGDATE),
        short_time: g(LOCALE_SSHORTTIME),
        long_time: g(LOCALE_STIMEFORMAT),
        first_day: g(LOCALE_IFIRSTDAYOFWEEK).trim().parse().unwrap_or(0).min(6),
        decimal: g(LOCALE_SDECIMAL),
        thousands: g(LOCALE_STHOUSAND),
        grouping: parse_grouping(&g(LOCALE_SGROUPING)),
        currency_symbol: g(LOCALE_SCURRENCY),
        currency_position: g(LOCALE_ICURRENCY).trim().parse().unwrap_or(0),
        currency_digits: g(LOCALE_ICURRDIGITS).trim().parse().unwrap_or(2),
        measurement: Measurement::from_raw(&g(LOCALE_IMEASURE)),
        list_separator: g(LOCALE_SLIST),
    }
}

fn lctype(f: FormatField) -> u32 {
    match f {
        FormatField::ShortDate => LOCALE_SSHORTDATE,
        FormatField::LongDate => LOCALE_SLONGDATE,
        FormatField::ShortTime => LOCALE_SSHORTTIME,
        FormatField::LongTime => LOCALE_STIMEFORMAT,
        FormatField::FirstDay => LOCALE_IFIRSTDAYOFWEEK,
        FormatField::Decimal => LOCALE_SDECIMAL,
        FormatField::Thousands => LOCALE_STHOUSAND,
        FormatField::Currency => LOCALE_SCURRENCY,
        FormatField::Measurement => LOCALE_IMEASURE,
        FormatField::ListSeparator => LOCALE_SLIST,
    }
}

fn geo_name(code: &str) -> String {
    let w = wide(code);
    let mut buf = [0u16; 128];
    // SAFETY: `w` is NUL-terminated and `buf` is writable.
    let n = unsafe { GetGeoInfoEx(PCWSTR(w.as_ptr()), GEO_FRIENDLYNAME, Some(&mut buf)) };
    if n > 0 {
        from_wide(&buf)
    } else {
        code.to_string()
    }
}

unsafe extern "system" fn collect_geo(name: PCWSTR, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `Vec<String>` we passed and `name` is a valid
    // NUL-terminated string for the duration of the callback.
    unsafe {
        let v = &mut *(data.0 as *mut Vec<String>);
        if let Ok(s) = name.to_string() {
            v.push(s);
        }
    }
    BOOL(1)
}

impl RegionRead for SystemRegion {
    fn formats(&self) -> Result<Formats, Error> {
        Ok(read_formats(false))
    }

    fn defaults(&self) -> Result<Formats, Error> {
        Ok(read_formats(true))
    }

    fn names(&self) -> Result<RegionNames, Error> {
        let loc = locale_name();
        let n = |base: u32, i: u32| info(&loc, base + i);
        // The LCTYPEs for the 12 months and 7 days are consecutive.
        Ok(RegionNames {
            months: std::array::from_fn(|i| n(LOCALE_SMONTHNAME1, i as u32)),
            months_short: std::array::from_fn(|i| n(LOCALE_SABBREVMONTHNAME1, i as u32)),
            days: std::array::from_fn(|i| n(LOCALE_SDAYNAME1, i as u32)),
            days_short: std::array::from_fn(|i| n(LOCALE_SABBREVDAYNAME1, i as u32)),
            am: info(&loc, LOCALE_S1159),
            pm: info(&loc, LOCALE_S2359),
        })
    }

    fn home_location(&self) -> Result<GeoLocation, Error> {
        let mut buf = [0u16; 16];
        // SAFETY: `buf` is a valid writable buffer.
        let n = unsafe { GetUserDefaultGeoName(&mut buf) };
        if n <= 0 {
            return Err(Error::new("read home location", "not set"));
        }
        let code = from_wide(&buf);
        Ok(GeoLocation {
            name: geo_name(&code),
            code,
        })
    }

    fn locations(&self) -> Result<Vec<GeoLocation>, Error> {
        let mut codes: Vec<String> = Vec::new();
        // SAFETY: the callback only pushes into `codes`, which outlives the
        // synchronous enumeration.
        unsafe {
            EnumSystemGeoNames(
                GEOCLASS_NATION.0 as u32,
                Some(collect_geo),
                LPARAM(&mut codes as *mut Vec<String> as isize),
            )
        }
        .map_err(|e| Error::win("list locations", e))?;
        let mut v: Vec<GeoLocation> = codes
            .into_iter()
            .filter(|c| GeoLocation::is_valid_code(c))
            .map(|code| GeoLocation {
                name: geo_name(&code),
                code,
            })
            .collect();
        v.sort_by_key(|l| l.name.to_lowercase());
        Ok(v)
    }
}

impl RegionWrite for SystemRegion {
    fn set_format(&self, field: FormatField, value: &str) -> Result<String, WriteError> {
        validate_format(field, value).map_err(WriteError::Invalid)?;
        let before = read_formats(false).get(field);
        let w = wide(value);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        unsafe { SetLocaleInfoW(LOCALE_USER_DEFAULT, lctype(field), PCWSTR(w.as_ptr())) }
            .map_err(|e| Error::win("write regional format", e))?;
        broadcast_setting_change("intl");
        Ok(before)
    }

    fn set_home_location(&self, code: &str) -> Result<GeoLocation, WriteError> {
        if !GeoLocation::is_valid_code(code) {
            return Err(WriteError::Invalid("not a valid location code".into()));
        }
        if !self.locations()?.iter().any(|l| l.code == code) {
            return Err(WriteError::Invalid(format!(
                "{code} is not a known location"
            )));
        }
        let before = self.home_location()?;
        let w = wide(code);
        // SAFETY: `w` is NUL-terminated and outlives the call.
        unsafe { SetUserGeoName(PCWSTR(w.as_ptr())) }
            .map_err(|e| Error::win("write home location", e))?;
        broadcast_setting_change("intl");
        Ok(before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personal::region::{PatternKind, validate_pattern};

    /// Read-only; asserts shape only.
    #[test]
    fn live_reads_have_valid_shape() {
        let r = SystemRegion;
        let f = r.formats().expect("formats");
        assert!(!f.locale.is_empty());
        assert!(validate_pattern(PatternKind::Date, &f.short_date).is_ok());
        assert!(validate_pattern(PatternKind::Time, &f.short_time).is_ok());
        assert!(f.first_day <= 6);
        let d = r.defaults().expect("defaults");
        assert!(!d.short_date.is_empty());
        let n = r.names().expect("names");
        assert!(n.months.iter().all(|m| !m.is_empty()));
        assert!(n.days.iter().all(|m| !m.is_empty()));
        assert!(r.home_location().is_ok());
        assert!(r.locations().expect("locations").len() > 100);
    }
}
