//! online_pin_version.go: the version tag which names a commit in the comment of a pin. The option
//! `short-pin-comment` of unpinned-uses, which chooses between the two, is in the registry of jactionlint-config;
//! the pinning fix which reads it is `pin_fix` of the linter (`linter::pin`).

use jactionlint_github::version::{AdvisoryVersion, parse_advisory_version};
use jactionlint_workflow::uses::is_semver_tag;

/// `specificVersionTag`: picks, from the names of the tags which point to one commit, the version tag to write in
/// the comment of a pinned action: the one with the most components ("v4.2.4" over "v4.2" and "v4"), the way zizmor,
/// pinact and Renovate name a pin.
///
/// `given` is the tag that was written before the pin ("v4"), or "" when there was none. The result must refine it:
/// "v4" can become "v4.2.4" but never "v5.0.0", even when a mislabeled commit carries both, so the comment never
/// contradicts what the author asked for. A given tag that is not a version ("release", "v1.0.0-rc.1", a tag with
/// build metadata) is kept as it is, and so is the choice when the commit has two different versions of the same
/// specificity: nothing then says which one the author means. The result is `None` in all of those cases.
pub fn specific_version_tag(names: &[String], given: &str) -> Option<String> {
    pick_version_tag(names, given, given.is_empty() || has_v_prefix(given))
}

/// `pickVersionTag`: [`specific_version_tag`] with the spelling of the result chosen by the caller: `want_v` prefers
/// the tag written with the "v" when the commit has the same version both ways.
pub fn pick_version_tag(names: &[String], given: &str, want_v: bool) -> Option<String> {
    let mut gv = AdvisoryVersion::default();
    if !given.is_empty() {
        match parse_advisory_version(given) {
            Some(v) if is_semver_tag(given) && v.pre.is_empty() && !given.contains('+') => gv = v,
            _ => return None,
        }
    }
    let mut cands: Vec<(&str, AdvisoryVersion)> = Vec::new();
    let mut release = false;
    for n in names {
        if !is_semver_tag(n) || n.contains('+') {
            continue;
        }
        let Some(v) = parse_advisory_version(n) else { continue };
        if v.nums.len() < gv.nums.len() || !same_leading_numbers(&v, &gv) {
            continue;
        }
        release = release || v.pre.is_empty();
        cands.push((n, v));
    }
    let mut best: Vec<&(&str, AdvisoryVersion)> = Vec::new();
    for c in &cands {
        if release && !c.1.pre.is_empty() {
            continue; // a prerelease does not name the version of a commit which is also a release
        }
        if best.is_empty() || c.1.nums.len() > best[0].1.nums.len() {
            best = vec![c];
        } else if c.1.nums.len() == best[0].1.nums.len() {
            best.push(c);
        }
    }
    let (&first, rest) = best.split_first()?;
    // The same version may be spelled with and without the "v": follow the way the author writes
    let mut pick = first;
    for &c in rest {
        if c.1.compare(&pick.1) != 0 {
            return None; // two versions of the same specificity
        }
        if has_v_prefix(c.0) == want_v && has_v_prefix(pick.0) != want_v {
            pick = c;
        }
    }
    Some(pick.0.to_string())
}

/// `hasVPrefix`.
pub fn has_v_prefix(name: &str) -> bool {
    name.starts_with('v') || name.starts_with('V')
}

/// `sameLeadingNumbers`: whether `v` starts with the numbers of `prefix`.
fn same_leading_numbers(v: &AdvisoryVersion, prefix: &AdvisoryVersion) -> bool {
    prefix.nums.iter().enumerate().all(|(i, n)| v.nums.get(i) == Some(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specific_version_tags() {
        // The expected tag, or "" when the given tag is kept
        let tests: &[(&str, &[&str], &str, &str)] = &[
            ("most specific", &["v4", "v4.2", "v4.2.4"], "v4", "v4.2.4"),
            ("from the middle", &["v4", "v4.2"], "v4", "v4.2"),
            ("already the most specific", &["v4", "v4.2.4"], "v4.2.4", "v4.2.4"),
            ("no longer tag", &["v4"], "v4", "v4"),
            ("without v", &["4", "4.2.4"], "4", "4.2.4"),
            ("the spelling of the author", &["v4.2.4", "4.2.4"], "v4", "v4.2.4"),
            ("the spelling of the author without v", &["v4.2.4", "4.2.4"], "4", "4.2.4"),
            ("not a version in the way", &["v4", "latest", "stable-4", "v4.2.4"], "v4", "v4.2.4"),
            ("a version which does not refine the tag", &["v4", "v5.0.0"], "v4", "v4"),
            ("two versions of the same specificity", &["v4", "v4.2.3", "v4.2.4"], "v4", ""),
            ("a release over its prerelease", &["v4", "v4.2.4-rc.1", "v4.2.4"], "v4", "v4.2.4"),
            ("a prerelease is not more specific than a release", &["v4", "v4.3.0-rc.1"], "v4", "v4"),
            ("build metadata is not used", &["v4", "v4.2.4+build.5"], "v4", "v4"),
            ("a prerelease as given is kept", &["v4.0.0-rc.1", "v4.0.0-rc.1.1"], "v4.0.0-rc.1", ""),
            ("a tag which is not a version", &["release", "v4.2.4"], "release", ""),
            ("four numbers", &["v4", "v4.2.4.1"], "v4", "v4"),
            ("no given tag", &["v4", "v4.2.4", "foo"], "", "v4.2.4"),
            ("no given tag, none is a version", &["foo"], "", ""),
        ];
        for (name, names, given, want) in tests {
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            let got = specific_version_tag(&names, given);
            let want = (!want.is_empty()).then(|| want.to_string());
            assert_eq!(got, want, "{name}");
        }
    }
}
