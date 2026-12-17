//! The few functions of github.com/robfig/cron/v3 (v3.0.1) which rule_events.go uses: `Parser.Parse` with the five
//! fields `Minute | Hour | Dom | Month | Dow` (no descriptors), and `SpecSchedule.Next`.
//!
//! As in v2, the runs are computed in the local time zone of the machine (`time.Local`), or the one of a `TZ=` prefix,
//! read from the zoneinfo files of the system (see `jactionlint_data::timezones`).

use jactionlint_core::gofmt::{go_atoi, go_string_slice};
use std::sync::Arc;

use jactionlint_data::timezones::{Location, load_location, local};

/// `starBit`: set when the field was `*` or `?`.
const STAR_BIT: u64 = 1 << 63;

/// `bounds`: the range of a field and the names of its values.
struct Bounds {
    min: u64,
    max: u64,
    names: &'static [(&'static str, u64)],
}

const SECONDS: Bounds = Bounds { min: 0, max: 59, names: &[] };
const MINUTES: Bounds = Bounds { min: 0, max: 59, names: &[] };
const HOURS: Bounds = Bounds { min: 0, max: 23, names: &[] };
const DOM: Bounds = Bounds { min: 1, max: 31, names: &[] };
const MONTHS: Bounds = Bounds {
    min: 1,
    max: 12,
    names: &[
        ("jan", 1),
        ("feb", 2),
        ("mar", 3),
        ("apr", 4),
        ("may", 5),
        ("jun", 6),
        ("jul", 7),
        ("aug", 8),
        ("sep", 9),
        ("oct", 10),
        ("nov", 11),
        ("dec", 12),
    ],
};
const DOW: Bounds = Bounds {
    min: 0,
    max: 6,
    names: &[("sun", 0), ("mon", 1), ("tue", 2), ("wed", 3), ("thu", 4), ("fri", 5), ("sat", 6)],
};

/// `SpecSchedule`: the bits of the values of each field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSchedule {
    second: u64,
    minute: u64,
    hour: u64,
    dom: u64,
    month: u64,
    dow: u64,
    /// The time zone of a `TZ=` prefix, `None` for `time.Local`.
    location: Option<Loc>,
}

/// `Parser.Parse` of `NewParser(Minute | Hour | Dom | Month | Dow)`. The error is the one of robfig/cron.
pub fn parse(spec: &str) -> Result<SpecSchedule, String> {
    if spec.is_empty() {
        return Err("empty spec string".to_string());
    }
    let mut spec = spec;
    let mut location = None;

    // Extract timezone if present
    if spec.starts_with("TZ=") || spec.starts_with("CRON_TZ=") {
        let eq = spec.find('=').unwrap_or(0);
        // v2 panics when there is no space after the location; the port takes the rest of the spec as the location
        let i = spec.find(' ').unwrap_or(spec.len());
        let name = &spec[(eq + 1).min(i)..i];
        if let Err(e) = load_location(name) {
            return Err(format!("provided bad location {name}: {e}"));
        }
        location = Some(Location::load(name).map_or(Loc::Utc, |l| Loc::Zone(Arc::new(l))));
        spec = spec[i..].trim_matches(jactionlint_workflow::ast::go_space);
    }

    // Handle named schedules (descriptors), which this parser does not accept
    if spec.starts_with('@') {
        return Err(format!("parser does not accept descriptors: {spec}"));
    }

    // Split on whitespace.
    let fields: Vec<&str> = spec.split(jactionlint_workflow::ast::go_space).filter(|f| !f.is_empty()).collect();
    if fields.len() != 5 {
        return Err(format!("expected exactly 5 fields, found {}: {}", fields.len(), go_string_slice(&fields)));
    }

    Ok(SpecSchedule {
        second: 1 << SECONDS.min,
        minute: get_field(fields[0], &MINUTES)?,
        hour: get_field(fields[1], &HOURS)?,
        dom: get_field(fields[2], &DOM)?,
        month: get_field(fields[3], &MONTHS)?,
        dow: get_field(fields[4], &DOW)?,
        location,
    })
}

/// `getField`: the bits of a comma-separated list of ranges.
fn get_field(field: &str, r: &Bounds) -> Result<u64, String> {
    let mut bits = 0;
    for expr in field.split(',').filter(|e| !e.is_empty()) {
        bits |= get_range(expr, r)?;
    }
    Ok(bits)
}

/// `getRange`: `number | number "-" number [ "/" number ]`.
fn get_range(expr: &str, r: &Bounds) -> Result<u64, String> {
    let range_and_step: Vec<&str> = expr.split('/').collect();
    let low_and_high: Vec<&str> = range_and_step[0].split('-').collect();
    let single_digit = low_and_high.len() == 1;

    let (start, mut end, mut extra);
    if low_and_high[0] == "*" || low_and_high[0] == "?" {
        start = r.min;
        end = r.max;
        extra = STAR_BIT;
    } else {
        start = parse_int_or_name(low_and_high[0], r.names)?;
        end = match low_and_high.len() {
            1 => start,
            2 => parse_int_or_name(low_and_high[1], r.names)?,
            _ => return Err(format!("too many hyphens: {expr}")),
        };
        extra = 0;
    }

    let step = match range_and_step.len() {
        1 => 1,
        2 => {
            let step = must_parse_int(range_and_step[1])?;
            // Special handling: "N/step" means "N-max/step".
            if single_digit {
                end = r.max;
            }
            if step > 1 {
                extra = 0;
            }
            step
        }
        _ => return Err(format!("too many slashes: {expr}")),
    };

    if start < r.min {
        return Err(format!("beginning of range ({start}) below minimum ({}): {expr}", r.min));
    }
    if end > r.max {
        return Err(format!("end of range ({end}) above maximum ({}): {expr}", r.max));
    }
    if start > end {
        return Err(format!("beginning of range ({start}) beyond end of range ({end}): {expr}"));
    }
    if step == 0 {
        return Err(format!("step of range should be a positive number: {expr}"));
    }

    Ok(get_bits(start, end, step) | extra)
}

/// `parseIntOrName`.
fn parse_int_or_name(expr: &str, names: &[(&str, u64)]) -> Result<u64, String> {
    let lower = expr.to_lowercase();
    if let Some((_, n)) = names.iter().find(|(n, _)| *n == lower) {
        return Ok(*n);
    }
    must_parse_int(expr)
}

/// `mustParseInt`.
fn must_parse_int(expr: &str) -> Result<u64, String> {
    let num = go_atoi(expr).map_err(|e| format!("failed to parse int from {expr}: {e}"))?;
    if num < 0 {
        return Err(format!("negative number ({num}) not allowed: {expr}"));
    }
    Ok(num as u64)
}

/// `getBits`: the bits in `[min, max]`, modulo the step.
fn get_bits(min: u64, max: u64, step: u64) -> u64 {
    let mut bits = 0u64;
    let mut i = min;
    while i <= max {
        bits |= 1 << i;
        i += step;
    }
    bits
}

/// The time zone of a time: UTC, or a zone read from the zoneinfo files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loc {
    Utc,
    Zone(Arc<Location>),
}

impl Loc {
    /// `time.Local`.
    pub fn local() -> Loc {
        local().map_or(Loc::Utc, Loc::Zone)
    }

    /// The offset from UTC at the Unix time, and the times where it starts and ends (`lookup`).
    fn lookup(&self, unix: i64) -> (i64, i64, i64) {
        match self {
            Loc::Utc => (0, i64::MIN, i64::MAX),
            Loc::Zone(l) => l.lookup(unix),
        }
    }
}

/// A time (`time.Time` without nanoseconds): the Unix time in seconds and its time zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Time {
    pub unix: i64,
    pub loc: Loc,
}

/// The Unix time of the zero time of Go (January 1 of year 1, UTC).
const ZERO_UNIX: i64 = -days_from_civil(1970, 1, 1) * 86400;

impl Time {
    /// `time.Unix(sec, 0)` in the local time zone.
    pub fn unix_local(sec: i64) -> Time {
        Time { unix: sec, loc: Loc::local() }
    }

    /// `time.Time{}`.
    fn zero() -> Time {
        Time { unix: ZERO_UNIX, loc: Loc::Utc }
    }

    /// `Sub` in seconds.
    pub fn sub(&self, other: &Time) -> i64 {
        self.unix - other.unix
    }

    fn add(&self, secs: i64) -> Time {
        Time { unix: self.unix + secs, loc: self.loc.clone() }
    }

    fn fields(&self) -> Fields {
        let local = self.unix + self.loc.lookup(self.unix).0;
        fields(local - ZERO_UNIX)
    }
}

/// The days of the date since January 1 of year 1 (proleptic Gregorian calendar). The month may be out of 1-12 and
/// the day out of the month, as in `time.Date`, which normalizes them.
const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Normalize the month into the year
    let m0 = m - 1;
    let y = y + m0.div_euclid(12);
    let m = m0.rem_euclid(12) + 1;
    // The algorithm of Howard Hinnant, relative to 0000-03-01
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    // 0000-03-01 is day 0, and 0001-01-01 is 306 days later
    era * 146097 + doe - 306 + (d - 1)
}

/// The date of the days since January 1 of year 1.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 306;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The fields of a time: year, month, day, hour, minute, second, weekday (0 is Sunday).
struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    weekday: i64,
}

/// The fields of the local time in seconds since the zero time of Go.
fn fields(t: i64) -> Fields {
    let days = t.div_euclid(86400);
    let s = t.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    // January 1 of year 1 is a Monday
    Fields { year, month, day, hour: s / 3600, minute: s / 60 % 60, second: s % 60, weekday: (days + 1).rem_euclid(7) }
}

/// `time.Date`: the local date and time in the time zone. Out of range months and days are normalized.
fn date(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64, loc: &Loc) -> Time {
    let mut unix = days_from_civil(y, m, d) * 86400 + h * 3600 + mi * 60 + s + ZERO_UNIX;
    // Look for zone offset for expected time, so we can adjust to UTC. The lookup function expects UTC, so first we
    // pass unix in the hope that it will not be too close to a zone transition, and then adjust if it is.
    let (mut offset, start, end) = loc.lookup(unix);
    if offset != 0 {
        let utc = unix - offset;
        if utc < start || utc >= end {
            offset = loc.lookup(utc).0;
        }
        unix -= offset;
    }
    Time { unix, loc: loc.clone() }
}

/// `AddDate`.
fn add_date(t: &Time, months: i64, days: i64) -> Time {
    let f = t.fields();
    date(f.year, f.month + months, f.day + days, f.hour, f.minute, f.second, &t.loc)
}

impl SpecSchedule {
    fn day_matches(&self, f: &Fields) -> bool {
        let dom_match = (1u64 << f.day) & self.dom > 0;
        let dow_match = (1u64 << f.weekday) & self.dow > 0;
        if self.dom & STAR_BIT > 0 || self.dow & STAR_BIT > 0 {
            return dom_match && dow_match;
        }
        dom_match || dow_match
    }

    /// `Next`: the first time after `t` at which the schedule runs, or the zero time when there is none within five
    /// years. A schedule without a `TZ=` prefix runs in the time zone of `t`.
    pub fn next(&self, t: &Time) -> Time {
        let orig = t.loc.clone();
        let loc = self.location.clone().unwrap_or_else(|| t.loc.clone());
        let mut t = Time { unix: t.unix, loc: loc.clone() };

        // Start at the earliest possible time (the upcoming second).
        t = t.add(1);
        // This flag indicates whether a field has been incremented.
        let mut added = false;
        // If no time is found within five years, return zero.
        let year_limit = t.fields().year + 5;

        'wrap: loop {
            if t.fields().year > year_limit {
                return Time::zero();
            }

            // Find the first applicable month.
            while (1u64 << t.fields().month) & self.month == 0 {
                if !added {
                    added = true;
                    let f = t.fields();
                    t = date(f.year, f.month, 1, 0, 0, 0, &loc);
                }
                t = add_date(&t, 1, 0);
                // Wrapped around.
                if t.fields().month == 1 {
                    continue 'wrap;
                }
            }

            // Now get a day in that month.
            //
            // NOTE: This causes issues for daylight savings regimes where midnight does not exist. Handle that by
            // noticing when the Hour ends up != 0.
            while !self.day_matches(&t.fields()) {
                if !added {
                    added = true;
                    let f = t.fields();
                    t = date(f.year, f.month, f.day, 0, 0, 0, &loc);
                }
                t = add_date(&t, 0, 1);
                // Notice if the hour is no longer midnight due to DST. Add an hour if it's 23, subtract an hour if
                // it's 1.
                let h = t.fields().hour;
                if h != 0 {
                    t = if h > 12 { t.add((24 - h) * 3600) } else { t.add(-h * 3600) };
                }
                if t.fields().day == 1 {
                    continue 'wrap;
                }
            }

            while (1u64 << t.fields().hour) & self.hour == 0 {
                if !added {
                    added = true;
                    let f = t.fields();
                    t = date(f.year, f.month, f.day, f.hour, 0, 0, &loc);
                }
                t = t.add(3600);
                if t.fields().hour == 0 {
                    continue 'wrap;
                }
            }

            while (1u64 << t.fields().minute) & self.minute == 0 {
                if !added {
                    added = true;
                    // `Truncate` works on the absolute time
                    t = t.add(-(t.unix - ZERO_UNIX).rem_euclid(60));
                }
                t = t.add(60);
                if t.fields().minute == 0 {
                    continue 'wrap;
                }
            }

            while (1u64 << t.fields().second) & self.second == 0 {
                if !added {
                    added = true;
                }
                t = t.add(1);
                if t.fields().second == 0 {
                    continue 'wrap;
                }
            }

            return Time { unix: t.unix, loc: orig };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil() {
        assert_eq!(days_from_civil(1, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1, 1, 1));
        assert_eq!(fields(0).weekday, 1);
        let f = Time { unix: 0, loc: Loc::Utc }.fields();
        assert_eq!((f.year, f.month, f.day, f.weekday), (1970, 1, 1, 4));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 30)), (2024, 3, 1));
        assert_eq!(civil_from_days(days_from_civil(2024, 13, 1)), (2025, 1, 1));
        assert_eq!(Time::zero().fields().year, 1);
    }

    fn interval_in(spec: &str, loc: Loc) -> i64 {
        let s = parse(spec).unwrap();
        let start = s.next(&Time { unix: 0, loc });
        s.next(&start).sub(&start)
    }

    #[test]
    fn intervals() {
        let interval = |spec| interval_in(spec, Loc::Utc);
        assert_eq!(interval("* * * * *"), 60);
        assert_eq!(interval("*/5 * * * *"), 300);
        assert_eq!(interval("0 * * * *"), 3600);
        assert_eq!(interval("0 0 * * *"), 86400);
        assert_eq!(interval("0 0 * * 1"), 7 * 86400);
        assert_eq!(interval("0 0 1 1 *"), 365 * 86400);
        assert_eq!(interval("0 0 29 2 *"), 4 * 365 * 86400 + 86400);
        assert_eq!(interval("0 0 30 2 *"), 0);
        // The first run after the start of 1970 in UTC is at 00:01, so the second is the next day
        assert_eq!(interval("0,1 0 * * *"), 86340);
    }

    #[test]
    fn intervals_in_a_time_zone() {
        let Some(l) = Location::load("America/Chicago") else { return }; // no zoneinfo on this system
        // The start of 1970 is 18:00 of the day before in Chicago, so the first two runs are a minute apart
        assert_eq!(interval_in("0,1 0 * * *", Loc::Zone(Arc::new(l))), 60);
    }

    #[test]
    fn errors() {
        for (spec, want) in [
            ("", "empty spec string"),
            ("@daily", "parser does not accept descriptors: @daily"),
            ("* * * *", "expected exactly 5 fields, found 4: [* * * *]"),
            ("x * * * *", "failed to parse int from x: strconv.Atoi: parsing \"x\": invalid syntax"),
            ("60 * * * *", "end of range (60) above maximum (59): 60"),
            ("* * 0 * *", "beginning of range (0) below minimum (1): 0"),
            ("5-1 * * * *", "beginning of range (5) beyond end of range (1): 5-1"),
            ("*/0 * * * *", "step of range should be a positive number: */0"),
            ("1-2-3 * * * *", "too many hyphens: 1-2-3"),
            ("1/2/3 * * * *", "too many slashes: 1/2/3"),
            ("-1 * * * *", "failed to parse int from : strconv.Atoi: parsing \"\": invalid syntax"),
            ("TZ=Nowhere/City * * * * *", "provided bad location Nowhere/City: unknown time zone Nowhere/City"),
        ] {
            assert_eq!(parse(spec), Err(want.to_string()), "{spec:?}");
        }
        assert!(parse("0 0 * JAN-mar MON").is_ok());
        assert!(parse("TZ=Asia/Tokyo 0 0 * * *").is_ok());
    }
}
