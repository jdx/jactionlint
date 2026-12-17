//! Small helpers of the HTTP client which Go has in its standard library: base64, the `String` of a
//! `time.Duration`, `net/url` escaping, random jitter and waits which a cancellation ends.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::client::Ctx;
use crate::error::GhResult;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `base64.StdEncoding.EncodeToString`.
pub(crate) fn base64_encode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n =
            (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `base64.StdEncoding.DecodeString` (which skips `\r` and `\n`): padded standard base64.
pub(crate) fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = s.bytes().filter(|&c| c != b'\r' && c != b'\n').collect();
    if !bytes.len().is_multiple_of(4) {
        return Err(format!("illegal base64 data at input byte {}", bytes.len() / 4 * 4));
    }
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let quads = bytes.len() / 4;
    for (qi, q) in bytes.chunks(4).enumerate() {
        let last = qi + 1 == quads;
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return Err(format!("illegal base64 data at input byte {}", qi * 4 + 4 - pad));
        }
        let mut n = 0u32;
        for (i, &c) in q[..4 - pad].iter().enumerate() {
            let v = val(c).ok_or_else(|| format!("illegal base64 data at input byte {}", qi * 4 + i))?;
            n |= v << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// `time.Duration.String`: "1h2m3.5s", "500ms", "0s".
pub(crate) fn go_duration(nanos: i128) -> String {
    if nanos == 0 {
        return "0s".to_string();
    }
    let neg = nanos < 0;
    let u = nanos.unsigned_abs();
    let mut out = String::new();
    if u < 1_000_000_000 {
        // Below a second: the largest unit of ns, µs and ms, with a fraction
        let (unit, div) = if u < 1_000 {
            ("ns", 1)
        } else if u < 1_000_000 {
            ("µs", 1_000)
        } else {
            ("ms", 1_000_000)
        };
        out.push_str(&fraction(u, div));
        out.push_str(unit);
    } else {
        let secs = u / 1_000_000_000;
        let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
        if h > 0 {
            out.push_str(&format!("{h}h"));
        }
        if h > 0 || m > 0 {
            out.push_str(&format!("{m}m"));
        }
        out.push_str(&fraction(s * 1_000_000_000 + u % 1_000_000_000, 1_000_000_000));
        out.push('s');
    }
    if neg { format!("-{out}") } else { out }
}

fn fraction(v: u128, div: u128) -> String {
    let (i, f) = (v / div, v % div);
    if f == 0 {
        return i.to_string();
    }
    let width = div.ilog10() as usize;
    let digits = format!("{f:0width$}");
    format!("{i}.{}", digits.trim_end_matches('0'))
}

/// `Duration.Round(m)`: rounds half away from zero.
pub(crate) fn round_nanos(d: i128, m: i128) -> i128 {
    let r = d % m;
    if d < 0 {
        let r = -r;
        if r + r < m { d + r } else { d + r - m }
    } else if r + r < m {
        d - r
    } else {
        d + m - r
    }
}

/// The nanoseconds since the Unix epoch.
pub(crate) fn nanos_of(t: SystemTime) -> i128 {
    let (s, n) = crate::time::unix(t);
    s as i128 * 1_000_000_000 + n as i128
}

/// `a.Sub(b)` in nanoseconds.
pub(crate) fn sub(a: SystemTime, b: SystemTime) -> i128 {
    nanos_of(a) - nanos_of(b)
}

pub(crate) fn dur_nanos(d: Duration) -> i128 {
    d.as_nanos() as i128
}

pub(crate) fn nanos_dur(n: i128) -> Duration {
    if n <= 0 { Duration::ZERO } else { Duration::from_nanos(n.min(u64::MAX as i128) as u64) }
}

/// `t.Add(d)`.
pub(crate) fn add(t: SystemTime, d: i128) -> SystemTime {
    if d >= 0 { t + nanos_dur(d) } else { t - nanos_dur(-d) }
}

static SEED: AtomicU64 = AtomicU64::new(0);

/// A random number in `0..n` (`rand.Int64N`). It needs no quality, only spread.
pub(crate) fn random_below(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    let mut h = RandomState::new().build_hasher();
    h.write_u64(SEED.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed));
    h.write_u128(nanos_of(SystemTime::now()) as u128);
    h.finish() % n
}

/// `jitterBackoff`: a random duration in `[d/2, d]`.
pub(crate) fn jitter_backoff(d: Duration) -> Duration {
    let n = d.as_nanos() as u64;
    if n <= 1 {
        return d;
    }
    Duration::from_nanos(n / 2 + random_below(n / 2 + 1))
}

/// How often a wait looks at the cancellation of the run.
const POLL: Duration = Duration::from_millis(20);

/// `sleepContext`: waits, or returns the error of the cancelled run.
pub(crate) fn sleep_context(ctx: &Ctx, d: Duration) -> GhResult<()> {
    if let Some(e) = ctx.err() {
        return Err(e);
    }
    let end = std::time::Instant::now() + d;
    loop {
        let now = std::time::Instant::now();
        if now >= end {
            return Ok(());
        }
        std::thread::sleep((end - now).min(POLL));
        if let Some(e) = ctx.err() {
            return Err(e);
        }
    }
}

pub(crate) const POLL_INTERVAL: Duration = POLL;

fn unreserved(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~')
}

fn hex_upper(c: u8, out: &mut String) {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(H[(c >> 4) as usize] as char);
    out.push(H[(c & 15) as usize] as char);
}

/// `url.PathEscape`: a path segment, in which `/`, `;`, `,` and `?` are escaped.
pub(crate) fn path_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if unreserved(c) || matches!(c, b'$' | b'&' | b'+' | b':' | b'=' | b'@') {
            out.push(c as char);
        } else {
            hex_upper(c, &mut out);
        }
    }
    out
}

/// `url.QueryEscape`: a space is `+`.
pub(crate) fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if unreserved(c) {
            out.push(c as char);
        } else if c == b' ' {
            out.push('+');
        } else {
            hex_upper(c, &mut out);
        }
    }
    out
}

/// `url.Values.Encode`: the pairs sorted by key.
pub(crate) fn encode_query(pairs: &[(&str, &str)]) -> String {
    let mut v: Vec<&(&str, &str)> = pairs.iter().collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    v.iter().map(|(k, val)| format!("{}={}", query_escape(k), query_escape(val))).collect::<Vec<_>>().join("&")
}

/// `url.PathUnescape`: `None` for a malformed escape.
pub(crate) fn path_unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = |c: u8| (c as char).to_digit(16);
            let (Some(hi), Some(lo)) = (b.get(i + 1).and_then(|&c| h(c)), b.get(i + 2).and_then(|&c| h(c))) else {
                return None;
            };
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// The parts of an absolute URL which the client looks at (`url.URL`): the scheme in lower case, the host (with
/// the port) as written, the path as written (`EscapedPath`) and the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Url {
    pub scheme: String,
    pub user: bool,
    pub host: String,
    pub path: String,
    pub query: String,
}

impl Url {
    /// `url.Parse` of an absolute URL. `None` when it is not one or has a malformed escape in its path.
    pub fn parse(s: &str) -> Option<Url> {
        let (scheme, rest) = s.split_once("://")?;
        if scheme.is_empty() || !scheme.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')) {
            return None;
        }
        if s.bytes().any(|c| c < 0x20 || c == 0x7f) {
            return None;
        }
        let rest = rest.split('#').next().unwrap_or("");
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let (user, host) = match authority.rsplit_once('@') {
            Some((_, h)) => (true, h),
            None => (false, authority),
        };
        if host.contains(char::is_whitespace) {
            return None;
        }
        let tail = &rest[end..];
        let (path, query) = match tail.split_once('?') {
            Some((p, q)) => (p, q),
            None => (tail, ""),
        };
        path_unescape(path)?;
        Some(Url {
            scheme: scheme.to_ascii_lowercase(),
            user,
            host: host.to_string(),
            path: path.to_string(),
            query: query.to_string(),
        })
    }

    /// `u.Hostname()`: the host without the port and the brackets of IPv6.
    pub fn hostname(&self) -> &str {
        let h = &self.host;
        if let Some(rest) = h.strip_prefix('[') {
            return rest.split(']').next().unwrap_or("");
        }
        match h.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|c| c.is_ascii_digit()) => name,
            _ => h,
        }
    }

    /// `u.String()` without the user information.
    pub fn to_url_string(&self) -> String {
        let mut s = format!("{}://{}{}", self.scheme, self.host, self.path);
        if !self.query.is_empty() {
            s.push('?');
            s.push_str(&self.query);
        }
        s
    }

    /// The path decoded (`u.Path`).
    pub fn decoded_path(&self) -> String {
        path_unescape(&self.path).unwrap_or_else(|| self.path.clone())
    }
}

/// `sameOrigin`: the same scheme and host, without regard to case.
pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme.eq_ignore_ascii_case(&b.scheme) && a.host.eq_ignore_ascii_case(&b.host)
}

/// The text before the first `?` (`strings.SplitN(target, "?", 2)[0]`).
pub(crate) fn before_query(s: &str) -> &str {
    s.split('?').next().unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            let e = base64_encode(s.as_bytes());
            assert_eq!(base64_decode(&e).unwrap(), s.as_bytes(), "{e}");
        }
        assert_eq!(base64_encode(b"jactionlint:ghp_secret"), "amFjdGlvbmxpbnQ6Z2hwX3NlY3JldA==");
        assert_eq!(base64_decode("Zm9v\nYmFy\n").unwrap(), b"foobar");
        assert!(base64_decode("Zm9").is_err());
        assert!(base64_decode("Zm=v").is_err());
        assert!(base64_decode("Z!9v").is_err());
    }

    #[test]
    fn durations_as_go_prints_them() {
        let s = 1_000_000_000i128;
        for (n, want) in [
            (0, "0s"),
            (500_000_000, "500ms"),
            (1_500_000_000, "1.5s"),
            (s, "1s"),
            (61 * s, "1m1s"),
            (3600 * s, "1h0m0s"),
            (599 * s, "9m59s"),
            (1500, "1.5µs"),
            (-2 * s, "-2s"),
        ] {
            assert_eq!(go_duration(n), want);
        }
        assert_eq!(round_nanos(1_499_999_999, s), s);
        assert_eq!(round_nanos(1_500_000_000, s), 2 * s);
    }

    #[test]
    fn escaping() {
        assert_eq!(path_escape("a#b?c"), "a%23b%3Fc");
        assert_eq!(path_escape("base...feature/x"), "base...feature%2Fx");
        assert_eq!(query_escape("feature/x y"), "feature%2Fx+y");
        assert_eq!(encode_query(&[("per_page", "100"), ("ecosystem", "actions")]), "ecosystem=actions&per_page=100");
        assert_eq!(path_unescape("a%2Fb").as_deref(), Some("a/b"));
        assert_eq!(path_unescape("a%zz"), None);
    }

    #[test]
    fn urls() {
        let u = Url::parse("HTTPS://api.github.com:443/repos/o/r?per_page=1#x").unwrap();
        assert_eq!(
            (u.scheme.as_str(), u.host.as_str(), u.path.as_str(), u.query.as_str()),
            ("https", "api.github.com:443", "/repos/o/r", "per_page=1")
        );
        assert_eq!(u.hostname(), "api.github.com");
        assert_eq!(Url::parse("http://[::1]:8080/x").unwrap().hostname(), "::1");
        assert!(Url::parse("not a url").is_none());
        assert!(Url::parse("http://x/%zz").is_none());
    }
}
