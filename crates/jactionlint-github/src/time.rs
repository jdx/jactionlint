//! RFC 3339 times, as the GitHub API writes them and as `time.Time` reads and writes them in JSON.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Seconds and nanoseconds since the Unix epoch, negative before it.
pub fn unix(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let (s, n) = (d.as_secs() as i64, d.subsec_nanos());
            if n == 0 { (-s, 0) } else { (-s - 1, 1_000_000_000 - n) }
        }
    }
}

/// The time of the seconds and nanoseconds since the Unix epoch.
pub fn from_unix(secs: i64, nanos: u32) -> SystemTime {
    if secs >= 0 {
        UNIX_EPOCH + Duration::new(secs as u64, nanos)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs()) + Duration::from_nanos(nanos as u64)
    }
}

/// Parses an RFC 3339 time (`2006-01-02T15:04:05Z`, `2006-01-02T15:04:05.999+02:00`), as `time.Parse(time.RFC3339,
/// s)` does.
pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    // no RFC 3339 time has other characters, and the slices below are of bytes
    if !s.is_ascii()
        || b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b'T' || b[10] == b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = &s[r];
        if t.bytes().all(|c| c.is_ascii_digit()) { t.parse().ok() } else { None }
    };
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let mut i = 19;
    let mut nanos: u32 = 0;
    if b.get(i) == Some(&b'.') || b.get(i) == Some(&b',') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &s[start..i.min(start + 9)];
        let mut n: u32 = digits.parse().ok()?;
        for _ in digits.len()..9 {
            n *= 10;
        }
        nanos = n;
    }
    let off = match &s[i..] {
        "Z" | "z" => 0,
        rest if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && &rest[3..4] == ":" => {
            let oh: i64 = rest[1..3].parse().ok()?;
            let om: i64 = rest[4..6].parse().ok()?;
            let o = oh * 3600 + om * 60;
            if rest.starts_with('-') { -o } else { o }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - off;
    Some(from_unix(secs, nanos))
}

/// The fields of the time in UTC: year, month, day, hour, minute, second.
pub fn utc_fields(t: SystemTime) -> (i64, i64, i64, i64, i64, i64) {
    let (secs, _) = unix(t);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The time in UTC as `time.RFC3339` writes it: `2006-01-02T15:04:05Z`, without the fraction.
pub fn format_rfc3339_utc(t: SystemTime) -> String {
    let (y, m, d, h, mi, s) = utc_fields(t);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// The time in UTC as `time.Time` writes it in JSON (`time.RFC3339Nano`): the fraction without its trailing zeros.
pub fn format_rfc3339_nano_utc(t: SystemTime) -> String {
    let (y, m, d, h, mi, s) = utc_fields(t);
    let (_, nanos) = unix(t);
    let mut out = format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}");
    if nanos != 0 {
        let f = format!("{nanos:09}");
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Serde helpers for an optional time in RFC 3339, absent or `"0001-01-01T00:00:00Z"` for the zero time of Go.
pub mod opt_rfc3339 {
    use std::time::SystemTime;

    use serde::{Deserialize, Deserializer, Serializer};

    /// The zero time of Go, which `json.Marshal` writes for a `time.Time` that is not set.
    pub const GO_ZERO: &str = "0001-01-01T00:00:00Z";

    pub fn serialize<S: Serializer>(t: &Option<SystemTime>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_str(&super::format_rfc3339_nano_utc(*t)),
            None => s.serialize_str(GO_ZERO),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SystemTime>, D::Error> {
        let s: Option<String> = Option::deserialize(d)?;
        match s {
            None => Ok(None),
            Some(s) if s == GO_ZERO => Ok(None),
            Some(s) => super::parse_rfc3339(&s)
                .map(Some)
                .ok_or_else(|| serde::de::Error::custom(format!("parsing time {s:?} as RFC 3339"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let t = parse_rfc3339("2026-10-13T12:00:00Z").unwrap();
        assert_eq!(format_rfc3339_utc(t), "2026-10-13T12:00:00Z");
        let t2 = parse_rfc3339("2026-10-13T14:00:00.250+02:00").unwrap();
        assert_eq!(format_rfc3339_nano_utc(t2), "2026-10-13T12:00:00.25Z");
        assert!(parse_rfc3339("2026-10-13").is_none());
        let old = parse_rfc3339("1960-01-01T00:00:00Z").unwrap();
        assert_eq!(format_rfc3339_utc(old), "1960-01-01T00:00:00Z");
    }

    /// A time with other characters than ASCII is rejected, not a panic of a slice inside a character.
    #[test]
    fn non_ascii() {
        for s in
            ["2026-01-02T03:04:0éZ", "2026-01-02T03:04:05.é1Z", "2026-01-02T03:04:05+0é:00", "2026-01-02T03:04:05Zé"]
        {
            assert!(parse_rfc3339(s).is_none(), "{s}");
        }
    }
}
