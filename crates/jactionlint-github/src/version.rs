//! github_version.go: the versions of tags and of the ranges of security advisories, and their order.

use std::cmp::Ordering;
use std::fmt;

use jactionlint_core::gofmt::{go_atoi, go_quote};

/// `advisoryVersion`: a version as written in tags and in the ranges of security advisories: "1.2.3", "v1.2", "v4",
/// "2.0.0-rc.1". It is deliberately not general: a string which does not look like this is not a version, and the
/// callers then say nothing instead of guessing an order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdvisoryVersion {
    /// At least one number.
    pub nums: Vec<i64>,
    pub pre: String,
}

/// `parseAdvisoryVersion`: a dotted version with an optional leading "v" and an optional "-prerelease" suffix. Build
/// metadata ("+...") is dropped.
pub fn parse_advisory_version(s: &str) -> Option<AdvisoryVersion> {
    let s = s.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    let mut s = s.strip_prefix('V').unwrap_or(s);
    if let Some(i) = s.find('+') {
        s = &s[..i];
    }
    let mut v = AdvisoryVersion::default();
    if let Some(i) = s.find('-') {
        v.pre = s[i + 1..].to_string();
        s = &s[..i];
        if v.pre.is_empty() {
            return None;
        }
    }
    if s.is_empty() {
        return None;
    }
    for p in s.split('.') {
        match go_atoi(p) {
            Ok(n) if n >= 0 && !p.is_empty() && !p.starts_with('+') => v.nums.push(n),
            _ => return None,
        }
    }
    Some(v)
}

impl fmt::Display for AdvisoryVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.nums.iter().map(|n| n.to_string()).collect();
        f.write_str(&parts.join("."))?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

impl AdvisoryVersion {
    /// `compare`: -1, 0 or 1. Missing components count as zero ("1.2" equals "1.2.0"), and a prerelease is older
    /// than the release.
    pub fn compare(&self, o: &AdvisoryVersion) -> i32 {
        for i in 0..self.nums.len().max(o.nums.len()) {
            let a = self.nums.get(i).copied().unwrap_or(0);
            let b = o.nums.get(i).copied().unwrap_or(0);
            if a != b {
                return if a < b { -1 } else { 1 };
            }
        }
        if self.pre == o.pre {
            0
        } else if self.pre.is_empty() {
            1
        } else if o.pre.is_empty() {
            -1
        } else {
            compare_prerelease(&self.pre, &o.pre)
        }
    }
}

/// `comparePrerelease`: dot-separated prerelease identifiers compared like semver does: numbers numerically and
/// before words, words lexically, and a shorter list before a longer one.
fn compare_prerelease(a: &str, b: &str) -> i32 {
    let (xs, ys): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    for (x, y) in xs.iter().zip(ys.iter()) {
        match (go_atoi(x), go_atoi(y)) {
            (Ok(x), Ok(y)) => {
                if x != y {
                    return if x < y { -1 } else { 1 };
                }
            }
            (Ok(_), Err(_)) => return -1,
            (Err(_), Ok(_)) => return 1,
            (Err(_), Err(_)) => match x.cmp(y) {
                Ordering::Less => return -1,
                Ordering::Greater => return 1,
                Ordering::Equal => {}
            },
        }
    }
    match xs.len().cmp(&ys.len()) {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}

/// `versionComparator`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionComparator {
    pub op: &'static str,
    pub v: AdvisoryVersion,
}

/// `versionRange`: the "vulnerable_version_range" of an advisory: comparators joined with commas, all of which must
/// hold. For example ">= 1.0.0, < 1.2.3", "< 4.1.2" or "= 2.0.0".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionRange(pub Vec<VersionComparator>);

/// `parseVersionRange`.
pub fn parse_version_range(s: &str) -> Result<VersionRange, String> {
    let mut r = Vec::new();
    for c in s.split(',') {
        let c = c.trim();
        if c.is_empty() {
            return Err(format!("empty comparator in {}", go_quote(s)));
        }
        let Some(op) = ["<=", ">=", "==", "<", ">", "="].into_iter().find(|o| c.starts_with(o)) else {
            return Err(format!("unknown comparator {} in {}", go_quote(c), go_quote(s)));
        };
        let Some(v) = parse_advisory_version(c[op.len()..].trim()) else {
            return Err(format!("invalid version in comparator {} of {}", go_quote(c), go_quote(s)));
        };
        r.push(VersionComparator { op: if op == "==" { "=" } else { op }, v });
    }
    Ok(VersionRange(r))
}

impl VersionRange {
    /// `contains`: whether the version satisfies every comparator of the range.
    pub fn contains(&self, v: &AdvisoryVersion) -> bool {
        for c in &self.0 {
            let d = v.compare(&c.v);
            let ok = match c.op {
                "<" => d < 0,
                "<=" => d <= 0,
                ">" => d > 0,
                ">=" => d >= 0,
                "=" => d == 0,
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        !self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_advisory_versions() {
        let tests = [
            ("1.2.3", Some("1.2.3")),
            ("v4", Some("4")),
            ("V4.1", Some("4.1")),
            ("v1.0.0-rc.1", Some("1.0.0-rc.1")),
            ("1.2.3+build5", Some("1.2.3")),
            (" 2 ", Some("2")),
            ("", None),
            ("main", None),
            ("v", None),
            ("1..2", None),
            ("1.x", None),
            ("-1", None),
            ("+1", None),
            ("1.2.3-", None),
            ("releases/v1", None),
        ];
        for (input, want) in tests {
            let got = parse_advisory_version(input).map(|v| v.to_string());
            assert_eq!(got.as_deref(), want, "{input:?}");
        }
    }

    #[test]
    fn advisory_version_compare() {
        // Each line is in ascending order
        let order = [
            "0.9",
            "1",
            "1.0.1",
            "1.1",
            "1.10",
            "2.0.0-alpha",
            "2.0.0-alpha.1",
            "2.0.0-alpha.beta",
            "2.0.0-beta",
            "2.0.0-beta.2",
            "2.0.0-beta.11",
            "2.0.0-rc.1",
            "2",
            "2.0.1",
            "10",
        ];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                let va = parse_advisory_version(a).unwrap();
                let vb = parse_advisory_version(b).unwrap();
                let want = match i.cmp(&j) {
                    Ordering::Less => -1,
                    Ordering::Greater => 1,
                    Ordering::Equal => 0,
                };
                assert_eq!(va.compare(&vb), want, "compare({a:?}, {b:?})");
            }
        }
        let a = parse_advisory_version("1.2").unwrap();
        let b = parse_advisory_version("1.2.0").unwrap();
        assert_eq!(a.compare(&b), 0, "1.2 should equal 1.2.0");
    }

    #[test]
    fn version_ranges() {
        let tests = [
            ("<= 45.0.7", "45.0.7", true),
            ("<= 45.0.7", "45.0.8", false),
            ("<= 45.0.7", "44", true),
            ("< 41", "40.9", true),
            ("< 41", "41", false),
            (">= 1.0.0, < 1.2.3", "1.2.2", true),
            (">= 1.0.0, < 1.2.3", "1.2.3", false),
            (">= 1.0.0, < 1.2.3", "0.9", false),
            ("= 2.0.0", "2", true),
            ("== 2.0.0", "2.0.1", false),
            ("> 3", "3.0.1", true),
            (">= 0", "0.0.1", true),
            ("< 2.0.0", "2.0.0-rc.1", true),
        ];
        for (rng, version, want) in tests {
            let r = parse_version_range(rng).unwrap();
            let v = parse_advisory_version(version).unwrap();
            assert_eq!(r.contains(&v), want, "{rng:?} contains {version:?}");
        }
    }

    #[test]
    fn version_range_errors() {
        for s in ["", ",", "1.0", "~> 1.0", "< ", "< x", ">= 1, ", "! 1"] {
            assert!(parse_version_range(s).is_err(), "{s:?} should fail");
        }
        assert_eq!(parse_version_range("~> 1.0").unwrap_err(), r#"unknown comparator "~> 1.0" in "~> 1.0""#);
    }
}
