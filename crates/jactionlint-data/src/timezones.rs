//! The time zones of `time.LoadLocation`, which the schedules of workflows and of Dependabot name, and the local time
//! zone of Go (`time.Local`), in which v2 computes the runs of a schedule.
//!
//! Go looks a name up in the directory of `ZONEINFO`, then in the zoneinfo directories of the system, then in the
//! database which time/tzdata embeds in the binary of v2 ([`crate::timezones_data`], the names of Go 1.27, edited by hand). The
//! port has the names of that database, not its data: a zone which only it has is known, and [`Location::load`] does
//! not load it.

use std::sync::{Arc, LazyLock};

use crate::timezones_data::EMBEDDED_TIMEZONES;

/// `platformZoneSources` of Go on Unix.
#[cfg(unix)]
const PLATFORM_ZONE_SOURCES: &[&str] =
    &["/usr/share/zoneinfo/", "/usr/share/lib/zoneinfo/", "/usr/lib/locale/TZ/", "/etc/zoneinfo"];
#[cfg(not(unix))]
const PLATFORM_ZONE_SOURCES: &[&str] = &[];

/// Whether the file is time zone information: `LoadLocationFromTZData` accepts it.
fn is_tzif_file(path: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| Location::from_tzif(&b).is_some())
}

/// `alpha` and `omega` of Go: the times before and after every transition.
const ALPHA: i64 = i64::MIN;
const OMEGA: i64 = i64::MAX;

/// A time zone read from a TZif file (`Location`): its zones (the offset from UTC in seconds, and whether it is
/// daylight saving time) and the transitions between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    zones: Vec<(i64, bool)>,
    /// The Unix time of each transition and the index of the zone from then on.
    tx: Vec<(i64, usize)>,
    /// The offset of the POSIX TZ string at the end of the file, for the times after the last transition, when the
    /// string has no daylight saving time. `None` when there is no string or it has daylight saving time: the zone
    /// of the last transition is taken then, where Go computes the rule of the string.
    extend: Option<i64>,
}

impl Location {
    /// `LoadLocationFromTZData`: the time zone of a TZif file, or `None` when Go rejects the data.
    pub fn from_tzif(b: &[u8]) -> Option<Location> {
        let mut d = b;
        let mut read = |n: usize| -> Option<&[u8]> {
            let (h, t) = (d.get(..n)?, d.get(n..)?);
            d = t;
            Some(h)
        };
        if read(4)? != b"TZif" {
            return None;
        }
        let version = match read(16)?[0] {
            0 => 1,
            b'2' => 2,
            b'3' => 3,
            _ => return None,
        };
        let counts = |h: &[u8]| -> [usize; 6] {
            std::array::from_fn(|i| u32::from_be_bytes(h[i * 4..i * 4 + 4].try_into().unwrap()) as usize)
        };
        // The counts of UTC/local indicators, standard/wall indicators, leap seconds, transitions, zones, characters
        let mut n = counts(read(24)?);
        let mut size = 4;
        if version > 1 {
            // Skip the 32-bit data and the second header, and read the 64-bit data
            read(n[3] * 4 + n[3] + n[4] * 6 + n[5] + n[2] * 8 + n[1] + n[0] + 4 + 16)?;
            n = counts(read(24)?);
            size = 8;
        }
        let txtimes = read(n[3] * size)?.to_vec();
        let txzones = read(n[3])?.to_vec();
        let zonedata = read(n[4] * 6)?.to_vec();
        let abbrev = read(n[5])?.to_vec();
        read(n[2] * (size + 4))?;
        read(n[1])?;
        read(n[0])?;
        let rest = d;
        let extend = if rest.len() > 2 && rest[0] == b'\n' && rest[rest.len() - 1] == b'\n' {
            Some(String::from_utf8_lossy(&rest[1..rest.len() - 1]).into_owned())
        } else {
            None
        };

        if n[4] == 0 {
            return None;
        }
        let mut zones = Vec::with_capacity(n[4]);
        for z in zonedata.chunks(6) {
            if usize::from(z[5]) >= abbrev.len() {
                return None;
            }
            zones.push((i64::from(i32::from_be_bytes(z[..4].try_into().unwrap())), z[4] != 0));
        }
        let mut tx = Vec::with_capacity(n[3]);
        for (i, &zi) in txzones.iter().enumerate() {
            let when = if size == 4 {
                i64::from(i32::from_be_bytes(txtimes[i * 4..i * 4 + 4].try_into().unwrap()))
            } else {
                i64::from_be_bytes(txtimes[i * 8..i * 8 + 8].try_into().unwrap())
            };
            if usize::from(zi) >= zones.len() {
                return None;
            }
            tx.push((when, usize::from(zi)));
        }
        if tx.is_empty() {
            // Build fake transition to cover all time. This happens in fixed locations like "Etc/GMT0".
            tx.push((ALPHA, 0));
        }
        Some(Location { zones, tx, extend: extend.as_deref().and_then(fixed_tzset) })
    }

    /// The time zone of the name, read from the directory of `ZONEINFO` or of the system (`LoadLocation`). `None`
    /// for UTC, or when it cannot be read.
    pub fn load(name: &str) -> Option<Location> {
        if name.is_empty() || name == "UTC" || name.contains("..") || name.starts_with(['/', '\\']) {
            return None;
        }
        if name == "Local" {
            return local().map(|l| (*l).clone());
        }
        let mut dirs: Vec<String> = Vec::new();
        if let Ok(dir) = std::env::var("ZONEINFO")
            && !dir.is_empty()
            && !dir.ends_with(".zip")
        {
            dirs.push(dir);
        }
        dirs.extend(PLATFORM_ZONE_SOURCES.iter().map(|s| s.trim_end_matches('/').to_string()));
        dirs.iter().find_map(|d| Location::from_tzif(&std::fs::read(format!("{d}/{name}")).ok()?))
    }

    /// `lookupFirstZone`: the zone of the times before the first transition.
    fn first_zone(&self) -> usize {
        // 1. If the first zone is unused by the transitions, use it.
        if !self.tx.iter().any(|t| t.1 == 0) {
            return 0;
        }
        // 2. If the first transition is to a zone in daylight time, the zone of standard time closest before it
        if let Some(&(_, i)) = self.tx.first()
            && self.zones[i].1
            && let Some(zi) = (0..i).rev().find(|&zi| !self.zones[zi].1)
        {
            return zi;
        }
        // 3. The first zone of standard time, else 4. the first zone
        self.zones.iter().position(|z| !z.1).unwrap_or(0)
    }

    /// `lookup`: the offset from UTC in seconds at the Unix time, and the times where that offset starts and ends.
    pub fn lookup(&self, sec: i64) -> (i64, i64, i64) {
        if self.tx.is_empty() || sec < self.tx[0].0 {
            let end = self.tx.first().map_or(OMEGA, |t| t.0);
            return (self.zones[self.first_zone()].0, ALPHA, end);
        }
        let lo = self.tx.partition_point(|t| t.0 <= sec) - 1;
        let end = self.tx.get(lo + 1).map_or(OMEGA, |t| t.0);
        let (start, zi) = self.tx[lo];
        if lo == self.tx.len() - 1
            && let Some(off) = self.extend
        {
            return (off, start, OMEGA);
        }
        (self.zones[zi].0, start, end)
    }
}

/// The offset of a POSIX TZ string without daylight saving time (the first part of `tzset`), such as `JST-9`.
fn fixed_tzset(s: &str) -> Option<i64> {
    // tzsetName
    let rest = if let Some(r) = s.strip_prefix('<') {
        &r[r.find('>')? + 1..]
    } else {
        let i = s.find(|c: char| c.is_ascii_digit() || matches!(c, ',' | '-' | '+')).unwrap_or(s.len());
        if i < 3 {
            return None;
        }
        &s[i..]
    };
    // tzsetOffset: [+-]hh[:mm[:ss]]
    let (neg, r) = match rest.as_bytes().first()? {
        b'-' => (true, &rest[1..]),
        b'+' => (false, &rest[1..]),
        _ => (false, rest),
    };
    let mut off = 0i64;
    let mut parts = r.splitn(4, ':');
    let mut tail = "";
    for (k, mul) in [3600, 60, 1].into_iter().enumerate() {
        let Some(p) = parts.next() else { break };
        let digits = p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len());
        if digits == 0 {
            if k == 0 {
                return None;
            }
            break;
        }
        off += p[..digits].parse::<i64>().ok()? * mul;
        tail = &p[digits..];
        if !tail.is_empty() {
            break;
        }
    }
    if !(tail.is_empty() || tail.starts_with(',')) {
        return None; // there is a daylight saving time part
    }
    // The numbers of a TZ string are added to local time to get UTC
    Some(if neg { off } else { -off })
}

/// `time.Local`: the local time zone of the machine (`initLocal`). `None` is UTC.
pub fn local() -> Option<Arc<Location>> {
    static LOCAL: LazyLock<Option<Arc<Location>>> = LazyLock::new(|| local_zone().map(Arc::new));
    LOCAL.clone()
}

/// `initLocal` on Unix: the zone of `TZ`, or of /etc/localtime when it is not set. A name in `TZ` is looked up in
/// the zoneinfo directories of the system only, not in `ZONEINFO`, and `Local` is a name like any other there.
#[cfg(unix)]
fn local_zone() -> Option<Location> {
    let read = |p: &str| std::fs::read(p).ok().and_then(|b| Location::from_tzif(&b));
    match std::env::var("TZ") {
        Err(_) => read("/etc/localtime"),
        Ok(tz) => {
            let tz = tz.strip_prefix(':').unwrap_or(&tz);
            if tz.starts_with('/') {
                read(tz)
            } else if !tz.is_empty() && tz != "UTC" {
                PLATFORM_ZONE_SOURCES.iter().find_map(|d| read(&format!("{}/{tz}", d.trim_end_matches('/'))))
            } else {
                None
            }
        }
    }
}

/// `initLocal` on Windows: the time zone of the system settings.
#[cfg(windows)]
fn local_zone() -> Option<Location> {
    let year = civil_from_days(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
            / SECONDS_PER_DAY,
    )
    .0;
    windows::time_zone_information().map(|tzi| Location::from_tzi(&tzi, year))
}

#[cfg(not(any(unix, windows)))]
fn local_zone() -> Option<Location> {
    None
}

/// `GetTimeZoneInformation`, the source of the local time zone of Go on Windows.
#[cfg(windows)]
mod windows {
    use super::{Tzi, TziDate};

    #[repr(C)]
    struct Systemtime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: Systemtime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: Systemtime,
        daylight_bias: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(tzi: *mut TimeZoneInformation) -> u32;
    }

    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;

    fn date(t: &Systemtime) -> TziDate {
        TziDate {
            month: t.month,
            day_of_week: t.day_of_week,
            day: t.day,
            hour: t.hour,
            minute: t.minute,
            second: t.second,
        }
    }

    pub(super) fn time_zone_information() -> Option<Tzi> {
        // SAFETY: TimeZoneInformation is the TIME_ZONE_INFORMATION of the Windows API, which the call fills.
        let i = unsafe {
            let mut i = std::mem::zeroed::<TimeZoneInformation>();
            if GetTimeZoneInformation(&mut i) == TIME_ZONE_ID_INVALID {
                return None;
            }
            i
        };
        Some(Tzi {
            bias: i.bias,
            standard_date: date(&i.standard_date),
            standard_bias: i.standard_bias,
            daylight_date: date(&i.daylight_date),
            daylight_bias: i.daylight_bias,
        })
    }
}

const SECONDS_PER_DAY: i64 = 86_400;

/// The fields of a `SYSTEMTIME` which say when daylight saving time starts or ends in a year: in the month, the
/// weekday (Sunday is 0) of the week `day` (1 to 5, where 5 is the last), at the time of day.
#[derive(Debug, Clone, Copy, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct TziDate {
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
}

/// The fields of `TIME_ZONE_INFORMATION` which Go reads: the biases are minutes to add to local time to get UTC.
#[derive(Debug, Clone, Copy, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Tzi {
    bias: i32,
    standard_date: TziDate,
    standard_bias: i32,
    daylight_date: TziDate,
    daylight_bias: i32,
}

/// The days since 1970-01-01 of a date of the proleptic Gregorian calendar, the month normalized as `time.Date`
/// does.
#[cfg_attr(not(windows), allow(dead_code))]
fn days_from_civil(year: i64, month: i64) -> i64 {
    let (y, m) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The year and the month of the days since 1970-01-01.
#[cfg_attr(not(windows), allow(dead_code))]
fn civil_from_days(days: i64) -> (i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m)
}

/// `pseudoUnix`: the Unix time of the date of `d` in the year, as if the time of day were UTC.
#[cfg_attr(not(windows), allow(dead_code))]
fn pseudo_unix(year: i64, d: &TziDate) -> i64 {
    let first = days_from_civil(year, i64::from(d.month));
    let t = first * SECONDS_PER_DAY + i64::from(d.hour) * 3600 + i64::from(d.minute) * 60 + i64::from(d.second);
    // The weekday of t, which the time of day can move past the first of the month
    let weekday = (t.div_euclid(SECONDS_PER_DAY) + 4).rem_euclid(7);
    let mut day = 1 + (i64::from(d.day_of_week) - weekday).rem_euclid(7);
    let week = i64::from(d.day) - 1;
    if week < 4 {
        day += week * 7;
    } else {
        // "Last" instance of the day.
        day += 4 * 7;
        let days_in = days_from_civil(year, i64::from(d.month) + 1) - first;
        if day > days_in {
            day -= 7;
        }
    }
    t + (day - 1) * SECONDS_PER_DAY
}

impl Location {
    /// `initLocalFromTZI`: the zone of the settings of Windows, with the transitions of daylight saving time of the
    /// rule of the settings for the 100 years before and after `year`, the current one.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn from_tzi(i: &Tzi, year: i64) -> Location {
        if i.standard_date.month == 0 {
            // No daylight savings.
            return Location { zones: vec![(-i64::from(i.bias) * 60, false)], tx: vec![(ALPHA, 0)], extend: None };
        }
        // StandardBias must be ignored if StandardDate is not set.
        let zones =
            vec![(-i64::from(i.bias + i.standard_bias) * 60, false), (-i64::from(i.bias + i.daylight_bias) * 60, true)];
        // Arrange so that d0 is first transition date, d1 second, i0 is index of zone after first transition, i1
        // second.
        let (mut d0, mut d1, mut i0, mut i1) = (&i.standard_date, &i.daylight_date, 0, 1);
        if d0.month > d1.month {
            (d0, d1, i0, i1) = (d1, d0, i1, i0);
        }
        let mut tx = Vec::with_capacity(400);
        for y in year - 100..year + 100 {
            tx.push((pseudo_unix(y, d0) - zones[i1].0, i0));
            tx.push((pseudo_unix(y, d1) - zones[i0].0, i1));
        }
        Location { zones, tx, extend: None }
    }
}

/// Whether the name is one of the time zones which time/tzdata embeds.
pub fn is_embedded_timezone(name: &str) -> bool {
    EMBEDDED_TIMEZONES.binary_search(&name).is_ok()
}

/// `time.LoadLocation`: `Ok` when Go loads the time zone of the name, else the text of its error. `""`, `"UTC"` and
/// `"Local"` are the special names of Go.
///
/// The error is "unknown time zone" when no source has the name. Go reports the error of reading a file of the
/// system instead when one fails for another reason than a missing file (a directory, for example); the port does
/// not.
pub fn load_location(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "UTC" || name == "Local" {
        return Ok(());
    }
    if name.contains("..") || name.starts_with('/') || name.starts_with('\\') {
        // No valid IANA Time Zone name contains a single dot, much less dot dot. Likewise, none begin with a slash.
        return Err("time: invalid location name".to_string());
    }
    if let Ok(dir) = std::env::var("ZONEINFO")
        && !dir.is_empty()
        && !dir.ends_with(".zip")
        && is_tzif_file(&format!("{dir}/{name}"))
    {
        return Ok(());
    }
    for source in PLATFORM_ZONE_SOURCES {
        let dir = source.trim_end_matches('/');
        if is_tzif_file(&format!("{dir}/{name}")) {
            return Ok(());
        }
    }
    if is_embedded_timezone(name) {
        return Ok(());
    }
    Err(format!("unknown time zone {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["", "UTC", "Local", "Asia/Tokyo", "America/New_York", "Etc/GMT+9"] {
            assert_eq!(load_location(ok), Ok(()), "{ok:?}");
        }
        assert!(is_embedded_timezone("Europe/Berlin"));
        assert_eq!(load_location("Asia/Nowhere"), Err("unknown time zone Asia/Nowhere".to_string()));
        assert_eq!(load_location("../etc/passwd"), Err("time: invalid location name".to_string()));
        assert_eq!(load_location("/etc/passwd"), Err("time: invalid location name".to_string()));
    }

    #[test]
    fn tzset_strings() {
        assert_eq!(fixed_tzset("JST-9"), Some(9 * 3600));
        assert_eq!(fixed_tzset("<+0545>-5:45"), Some(5 * 3600 + 45 * 60));
        assert_eq!(fixed_tzset("UTC0"), Some(0));
        assert_eq!(fixed_tzset("EST5EDT,M3.2.0,M11.1.0"), None);
        assert_eq!(fixed_tzset("AB-1"), None);
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1), 0);
        assert_eq!(days_from_civil(2024, 3) - days_from_civil(2024, 2), 29);
        assert_eq!(days_from_civil(2023, 13), days_from_civil(2024, 1));
        assert_eq!(civil_from_days(1_709_164_800 / SECONDS_PER_DAY), (2024, 2));
        assert_eq!(civil_from_days(-1), (1969, 12));
    }

    #[test]
    fn windows_settings() {
        let date = |month, day, hour| TziDate { month, day_of_week: 0, day, hour, ..TziDate::default() };
        // Eastern Time: from the second Sunday of March to the first Sunday of November
        let eastern = Tzi {
            bias: 300,
            standard_date: date(11, 1, 2),
            daylight_date: date(3, 2, 2),
            daylight_bias: -60,
            ..Tzi::default()
        };
        let l = Location::from_tzi(&eastern, 2026);
        assert_eq!(l.tx.len(), 400);
        assert_eq!(l.lookup(0).0, -5 * 3600);
        assert_eq!(l.lookup(1_782_864_000).0, -4 * 3600); // 2026-07-01
        assert_eq!(l.lookup(1_772_953_200), (-4 * 3600, 1_772_953_200, 1_793_512_800)); // 2026-03-08 07:00 UTC
        // Central European Time: from the last Sunday of March to the last Sunday of October
        let central = Tzi {
            bias: -60,
            standard_date: date(10, 5, 3),
            daylight_date: date(3, 5, 2),
            daylight_bias: -60,
            ..Tzi::default()
        };
        let l = Location::from_tzi(&central, 2026);
        assert_eq!(l.lookup(0).0, 3600);
        assert_eq!(l.lookup(1_774_746_000), (7200, 1_774_746_000, 1_792_890_000)); // 2026-03-29 01:00 UTC
        // No daylight saving time: the standard bias is ignored
        let tokyo = Tzi { bias: -540, standard_bias: 60, ..Tzi::default() };
        assert_eq!(Location::from_tzi(&tokyo, 2026).lookup(0), (9 * 3600, ALPHA, OMEGA));
    }

    /// Run by `local_named_local` in a process of its own, where `TZ` is set.
    #[test]
    fn local_in_child() {
        if std::env::var_os("JACTIONLINT_LOCAL_CHILD").is_some() {
            assert_eq!(local(), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_of_windows() {
        // GetTimeZoneInformation fails only on a broken system; a machine in UTC has a zone with an offset of 0
        assert!(local().is_some());
    }

    /// `TZ=Local` is a name of the zoneinfo directories for Go, which have no such file, so the local zone is UTC.
    /// Looking it up must not ask for the local zone while computing it. Go does not parse a POSIX TZ string such as
    /// `JST-9` for the local zone either: it is UTC too.
    #[cfg(unix)]
    #[test]
    fn local_named_local() {
        use std::time::{Duration, Instant};
        for tz in ["Local", ":Local", "JST-9"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "timezones::tests::local_in_child", "--quiet"])
                .env("TZ", tz)
                .env("JACTIONLINT_LOCAL_CHILD", "1")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let start = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if start.elapsed() > Duration::from_secs(30) {
                    child.kill().unwrap();
                    panic!("the local time zone hangs with TZ={tz}");
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(status.success(), "TZ={tz}");
        }
    }

    #[test]
    fn lookup() {
        let Some(l) = Location::load("America/New_York") else { return }; // no zoneinfo on this system
        // 1970-01-01 is in standard time, 1970-07-01 in daylight saving time
        assert_eq!(l.lookup(0).0, -5 * 3600);
        assert_eq!(l.lookup(15_638_400).0, -4 * 3600);
        if let Some(t) = Location::load("Asia/Tokyo") {
            assert_eq!(t.lookup(0).0, 9 * 3600);
        }
    }
}
