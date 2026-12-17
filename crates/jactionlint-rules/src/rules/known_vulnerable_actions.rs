//! The port of rule_known_vulnerable_actions.go: actions whose version is affected by a published GitHub security
//! advisory (GHSA) for the GitHub Actions ecosystem.

use std::sync::Arc;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_github::client::{GitHubAdvisory, GitHubVulnerability};
use jactionlint_github::version::{AdvisoryVersion, parse_advisory_version, parse_version_range};
use jactionlint_github::{GhResult, OnlineSession};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "known-vulnerable-actions";

/// `RuleKnownVulnerableActions`. The advisories whose IDs are in `allow` are not reported.
pub struct KnownVulnerableActions {
    allow: Vec<String>,
}

impl OnlineCheck for KnownVulnerableActions {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            let subpath = if s.r.kind == UsesKind::Action { s.r.subpath.as_str() } else { "" };
            let advs = match sess.advisories(&s.r.owner, &s.r.repo, subpath) {
                Ok(a) => a,
                Err(e) => {
                    s.skipped(base, "the advisories", &e);
                    continue;
                }
            };
            if advs.is_empty() {
                continue; // Most actions: no need to work out the version
            }
            let v = match version_of(sess, &s.r) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    base.debug(&format!("{}: the version cannot be determined", s.r.raw));
                    continue;
                }
                Err(e) => {
                    s.skipped(base, "the version", &e);
                    continue;
                }
            };
            for a in advs.iter() {
                if self.allow.contains(&a.id) {
                    continue;
                }
                let Some(vuln) = affected_by(a, &s.r, &v) else { continue };
                let fix = if vuln.first_patched.is_empty() {
                    "no patched version is available, so stop using the action".to_string()
                } else {
                    format!("upgrade to {} or later", vuln.first_patched)
                };
                let sev = if a.severity.is_empty() { String::new() } else { format!("{} severity, ", a.severity) };
                base.report_id(
                    ID,
                    s.pos,
                    format!(
                        "{} {} (version {v}) is affected by {} ({sev}{}): {}. {fix}. to accept the risk add {} to the \"allow\" option of this rule",
                        s.what(),
                        go_quote(&s.r.raw),
                        a.id,
                        a.url,
                        a.summary.trim_end_matches('.'),
                        go_quote(&a.id),
                    ),
                );
            }
        }
    }
}

/// `affectedBy`: the vulnerability of the advisory which covers the version of the action. An advisory names a
/// package as "owner/repo" for the whole repository or as "owner/repo/subpath" for one action of it. For an action in
/// a subdirectory the entries of its own package are the more specific ones: when the advisory has any, only they
/// decide (with their ranges and patched versions), otherwise the entries of the repository do, because a repository
/// wide advisory covers every action in it. An advisory of one subdirectory never applies to the repository itself or
/// to another subdirectory.
pub fn affected_by<'a>(a: &'a GitHubAdvisory, r: &UsesRef, v: &AdvisoryVersion) -> Option<&'a GitHubVulnerability> {
    let name = go_to_lower(&format!("{}/{}", r.owner, r.repo));
    let mut full = name.clone();
    if !r.subpath.is_empty() && r.kind == UsesKind::Action {
        full = format!("{full}/{}", go_to_lower(r.subpath.trim_end_matches('/')));
    }
    let candidates = |pkg: &str| -> Vec<&'a GitHubVulnerability> {
        a.vulnerabilities.iter().filter(|x| go_to_lower(&x.package) == pkg).collect()
    };
    let mut vulns = candidates(&full);
    if vulns.is_empty() && full != name {
        vulns = candidates(&name);
    }
    // A range which is not understood is not guessed at
    vulns.into_iter().find(|vuln| parse_version_range(&vuln.vulnerable_range).is_ok_and(|rng| rng.contains(v)))
}

/// `versionOf`: which version of the action a `uses:` value runs. A version tag is the version. A partial tag ("v4")
/// or a commit SHA is looked up among the tags of the repository and the most specific version tag on the same commit
/// is the version. A branch has no version.
pub fn version_of(s: &OnlineSession, r: &UsesRef) -> GhResult<Option<AdvisoryVersion>> {
    if (r.ref_kind == RefKind::SemverTag || r.ref_kind == RefKind::Other)
        && let Some(v) = parse_advisory_version(&r.reference)
        && v.nums.len() >= 3
    {
        return Ok(Some(v)); // Fully specified: no need to ask
    }
    let idx = s.tags(&r.owner, &r.repo)?;
    if idx.truncated {
        // With more tags than were read, the tag which names the exact version may be missing, and "v4" or a less
        // specific tag would stand for a version which may be an affected one or a patched one.
        return Ok(None);
    }
    let sha = match r.ref_kind {
        RefKind::FullSha => r.reference.to_lowercase(),
        RefKind::SemverTag | RefKind::Other => match s.tag_commit(&r.owner, &r.repo, &r.reference)? {
            (sha, true) => sha,
            _ => return Ok(None), // A branch, or no such tag
        },
        _ => return Ok(None),
    };
    if let Some(v) = most_specific_version(idx.tags_of(&sha)) {
        return Ok(Some(v));
    }
    if r.ref_kind != RefKind::FullSha
        && let Some(v) = parse_advisory_version(&r.reference)
    {
        return Ok(Some(v)); // "v4": the best that is known
    }
    Ok(None)
}

/// `mostSpecificVersion`: the tag name with the most components, and the highest of those.
fn most_specific_version(names: &[String]) -> Option<AdvisoryVersion> {
    let mut best: Option<AdvisoryVersion> = None;
    for n in names {
        let Some(v) = parse_advisory_version(n) else { continue };
        let better = match &best {
            None => true,
            Some(b) => v.nums.len() > b.nums.len() || (v.nums.len() == b.nums.len() && v.compare(b) > 0),
        };
        if better {
            best = Some(v);
        }
    }
    best
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let Some(sess) = &env.online else { return Vec::new() };
    if !rule_enabled(env.config.as_deref(), ID) {
        return Vec::new();
    }
    let allow = env.config.as_deref().and_then(|c| c.rule_option_strings(ID, "allow")).unwrap_or_default();
    vec![Box::new(OnlineUsesRule::new(
        ID,
        "Checks that actions are not affected by known security advisories",
        Arc::clone(sess),
        KnownVulnerableActions { allow },
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_github::FixtureGitHubClient;
    use jactionlint_github::session::SessionOptions;

    fn session() -> OnlineSession {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/online/github.json");
        let c = FixtureGitHubClient::new(&std::fs::read(p).unwrap()).unwrap();
        OnlineSession::new(Arc::new(c), SessionOptions::default())
    }

    /// TestVersionOf.
    #[test]
    fn versions_of_uses() {
        let s = session();
        let e40 = format!("tj-actions/changed-files@{}", "e".repeat(40));
        let tests = [
            ("tj-actions/changed-files@v45.0.7", "45.0.7"),
            ("tj-actions/changed-files@v45", "45.0.2"), // The most specific tag of the commit
            ("tj-actions/changed-files@48d8f15b2aaa3d255ca5af3eba4870f807ce6b3c", "45.0.2"),
            ("tj-actions/changed-files@v46", "46"),
            ("tj-actions/changed-files@main", ""),
            (e40.as_str(), ""),
            ("actions/checkout@v4", "4"),
        ];
        for (spec, want) in tests {
            let got = version_of(&s, &UsesRef::parse(spec)).unwrap().map(|v| v.to_string()).unwrap_or_default();
            assert_eq!(got, want, "{spec}");
        }
    }

    /// TestAffectedByPrefersThePackageOfTheSubdirectory.
    #[test]
    fn affected_by_prefers_the_package_of_the_subdirectory() {
        let vuln = |pkg: &str, rng: &str, patched: &str| GitHubVulnerability {
            package: pkg.into(),
            vulnerable_range: rng.into(),
            first_patched: patched.into(),
        };
        let adv = |vs: &[&GitHubVulnerability]| GitHubAdvisory {
            id: "GHSA-test".into(),
            vulnerabilities: vs.iter().map(|v| (*v).clone()).collect(),
            ..Default::default()
        };
        let root = vuln("o/r", "< 2.0.0", "2.0.0");
        let sub = vuln("o/r/sub", "< 1.5.0", "1.5.0");
        let other = vuln("o/r/other", "< 9.0.0", "9.0.0");
        let cased = vuln("O/R/Sub", "< 3", "3");
        let tests: &[(&str, GitHubAdvisory, &str, &str, Option<&str>)] = &[
            (
                "root advisory, subdirectory action: the root ranges apply",
                adv(&[&root]),
                "o/r/sub@v1",
                "1.9.0",
                Some("2.0.0"),
            ),
            ("root advisory, subdirectory action, patched", adv(&[&root]), "o/r/sub@v1", "2.1.0", None),
            ("root advisory, root action", adv(&[&root]), "o/r@v1", "1.9.0", Some("2.0.0")),
            ("subdirectory advisory, root action: not affected", adv(&[&sub]), "o/r@v1", "1.0.0", None),
            ("subdirectory advisory, another subdirectory: not affected", adv(&[&sub]), "o/r/else@v1", "1.0.0", None),
            ("subdirectory advisory, its action", adv(&[&sub]), "o/r/sub@v1", "1.0.0", Some("1.5.0")),
            ("both listed: the subdirectory ranges win", adv(&[&root, &sub]), "o/r/sub@v1", "1.0.0", Some("1.5.0")),
            ("both listed, order does not matter", adv(&[&sub, &root]), "o/r/sub@v1", "1.0.0", Some("1.5.0")),
            ("both listed: patched for the subdirectory", adv(&[&root, &sub]), "o/r/sub@v1", "1.7.0", None),
            ("both listed, root action uses the root entry", adv(&[&sub, &root]), "o/r@v1", "1.7.0", Some("2.0.0")),
            (
                "another subdirectory does not hide the root entry",
                adv(&[&other, &root]),
                "o/r/sub@v1",
                "1.9.0",
                Some("2.0.0"),
            ),
            ("package names are compared without case", adv(&[&cased]), "o/r/sub@v1", "1.0.0", Some("3")),
        ];
        for (name, a, uses, version, want) in tests {
            let v = parse_advisory_version(version).unwrap();
            let got = affected_by(a, &UsesRef::parse(uses), &v).map(|x| x.first_patched.as_str());
            assert_eq!(got, *want, "{name}");
        }

        // Two advisories for the same action are reported on their own
        let a1 = adv(&[&root]);
        let a2 = adv(&[&sub, &root]);
        let r = UsesRef::parse("o/r/sub@v1");
        let v = parse_advisory_version("1.7.0").unwrap();
        assert_eq!(affected_by(&a1, &r, &v).map(|x| x.first_patched.as_str()), Some("2.0.0"));
        assert!(affected_by(&a2, &r, &v).is_none());
    }
}
