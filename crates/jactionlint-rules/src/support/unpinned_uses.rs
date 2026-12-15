//! The pinning policy of the `unpinned-uses` rule (rule_unpinned_uses.go): `usesPolicyFor`, `dockerPolicy` and
//! `unpinnedUsesMessage`, which the rule `action` reports for the `uses:` of steps and `workflow-call` for the
//! `uses:` of jobs. The "policies" option is validated in jactionlint-config.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_workflow::uses::{RefKind, USES_PROBLEM_EMPTY_PART, UsesKind, UsesRef};

/// `usesPolicy`: how strongly a `uses:` value must be pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsesPolicy {
    /// An immutable reference: a full commit SHA for actions and reusable workflows, a digest for Docker images. The
    /// policy of everything which no pattern matches.
    HashPin,
    /// A ref (a tag, a branch or a commit SHA); for Docker images a tag other than "latest" or a digest.
    RefPin,
    /// Nothing.
    Any,
    /// Hash-pin, except that with the online checks a tag of an immutable GitHub release is accepted as well.
    ImmutableRelease,
}

/// `parseUsesPolicy`.
pub fn parse_uses_policy(s: &str) -> Option<UsesPolicy> {
    match s {
        "hash-pin" => Some(UsesPolicy::HashPin),
        "ref-pin" => Some(UsesPolicy::RefPin),
        "any" => Some(UsesPolicy::Any),
        "immutable-release" => Some(UsesPolicy::ImmutableRelease),
        _ => None,
    }
}

/// `usesPattern`: a key of the "policies" option. It matches the repository of a `uses:` value: "*" (everything),
/// "owner/*", "owner/repo" or "owner/repo/path" (the path and everything below it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PolicyPattern {
    owner: String,
    repo: String,
    path: String,
    /// The more specific pattern wins whatever the order they are written in.
    specificity: usize,
}

/// `parseUsesPattern`. The messages of its errors are reported by the validation of the option in
/// jactionlint-config; here an invalid pattern is skipped.
fn parse_pattern(s: &str) -> Option<PolicyPattern> {
    if s.is_empty() || s.contains(['@', ' ', '\t']) || s.contains("://") {
        return None;
    }
    if s == "*" {
        return Some(PolicyPattern::default());
    }
    let mut parts: Vec<&str> = s.strip_suffix('/').unwrap_or(s).split('/').collect();
    if parts.last() == Some(&"*") {
        parts.pop();
    }
    if parts.iter().any(|p| p.is_empty() || p.contains('*')) {
        return None;
    }
    match parts.len() {
        0 => None,
        1 => Some(PolicyPattern { owner: parts[0].to_string(), specificity: 1, ..Default::default() }),
        n => Some(PolicyPattern {
            owner: parts[0].to_string(),
            repo: parts[1].to_string(),
            path: parts[2..].join("/"),
            specificity: n,
        }),
    }
}

impl PolicyPattern {
    fn matches(&self, u: &UsesRef) -> bool {
        if self.owner.is_empty() {
            return true;
        }
        if !go_equal_fold(&self.owner, &u.owner) {
            return false;
        }
        if self.repo.is_empty() {
            return true;
        }
        if !go_equal_fold(&self.repo, &u.repo) {
            return false;
        }
        if self.path.is_empty() {
            return true;
        }
        let sub = u.subpath.trim_end_matches('/');
        sub == self.path || sub.starts_with(&format!("{}/", self.path))
    }
}

/// `usesPolicyFor`: the policy for the repository of the reference: the one of the most specific pattern which
/// matches, or hash-pin when none does. Of two equally specific patterns, the first in sorted order wins.
pub fn uses_policy_for(policies: &BTreeMap<String, String>, u: &UsesRef) -> UsesPolicy {
    let (mut best, mut best_spec) = (UsesPolicy::HashPin, None);
    for (raw, pol) in policies {
        let Some(p) = parse_pattern(raw) else { continue };
        if !p.matches(u) || best_spec.is_some_and(|b| p.specificity <= b) {
            continue;
        }
        if let Some(pol) = parse_uses_policy(pol) {
            best = pol;
            best_spec = Some(p.specificity);
        }
    }
    best
}

/// `dockerPolicy`: the policy for Docker images. Patterns describe repositories, so only "*" applies to an image.
pub fn docker_policy(policies: &BTreeMap<String, String>) -> UsesPolicy {
    policies.get("*").and_then(|p| parse_uses_policy(p)).unwrap_or(UsesPolicy::HashPin)
}

/// The configuration of a rule without one: the default configuration, as a nil `*Config` of v2.
fn or_default(cfg: Option<&Config>) -> &Config {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    cfg.unwrap_or_else(|| DEFAULT.get_or_init(Config::default))
}

/// `unpinnedUsesMessage`: the message to report with the ID `unpinned-uses` when the `uses:` value does not meet the
/// policy of the configuration, or `None` when it does or the rule is disabled. Local paths, invalid values and
/// values with an expression are never reported: they are pinned by definition or checked by other rules.
/// `workflow_call` is true for the `uses:` of a job, which calls a reusable workflow, and false for the one of a
/// step, which runs an action.
pub fn unpinned_uses_message(cfg: Option<&Config>, u: &UsesRef, workflow_call: bool) -> Option<String> {
    let cfg = or_default(cfg);
    if !cfg.rule_enabled("unpinned-uses") || u.dynamic {
        return None;
    }
    let policies = cfg.rule_option_string_map("unpinned-uses", "policies").unwrap_or_default();

    match u.kind {
        UsesKind::Action | UsesKind::ReusableWorkflow | UsesKind::Invalid => {
            // A value with an empty part such as "owner/repo@" is reported as invalid and as unpinned
            if u.kind == UsesKind::Invalid && u.problem != USES_PROBLEM_EMPTY_PART {
                return None;
            }
            // immutable-release is hash-pin here: the tag of an immutable release is accepted by
            // acceptImmutableReleases, which needs GitHub
            let pol = uses_policy_for(&policies, u);
            if (pol != UsesPolicy::HashPin && pol != UsesPolicy::ImmutableRelease) || u.ref_kind == RefKind::FullSha {
                return None;
            }
            let immutable = if pol == UsesPolicy::ImmutableRelease {
                " (or, with --online, to the tag of an immutable release)"
            } else {
                ""
            };
            if workflow_call {
                return Some(format!(
                    "reusable workflow call {} must be pinned to a full-length commit SHA like \"owner/repo/path/to/workflow.yml@{{sha}}\"{immutable} because the \"unpinned-uses\" rule is enabled",
                    go_quote(&u.raw)
                ));
            }
            Some(format!(
                "action {} must be pinned to a full-length commit SHA like \"{{owner}}/{{repo}}@{{sha}}\"{immutable} because the \"unpinned-uses\" rule is enabled",
                go_quote(&u.raw)
            ))
        }
        UsesKind::Docker => match docker_policy(&policies) {
            UsesPolicy::Any => None,
            UsesPolicy::RefPin => {
                if !u.digest.is_empty() || (u.has_tag && !u.tag.is_empty() && u.tag != "latest") {
                    return None;
                }
                Some(format!(
                    "docker image must be pinned to a tag other than \"latest\" like \"docker://{{image}}:{{tag}}\" because the \"unpinned-uses\" rule is enabled: {}",
                    go_quote(&u.raw)
                ))
            }
            _ => {
                if u.ref_kind == RefKind::Digest {
                    return None;
                }
                Some(format!(
                    "docker image must be pinned to a digest like \"docker://{{image}}@sha256:{{digest}}\" because the \"unpinned-uses\" rule is enabled: {}",
                    go_quote(&u.raw)
                ))
            }
        },
        _ => None,
    }
}

/// `readsActionsLock`: whether the Actions lock file is read for `unpinned-uses`: the option "actions-lock" is not
/// false.
pub fn reads_actions_lock(cfg: Option<&Config>) -> bool {
    or_default(cfg).rule_option_bool("unpinned-uses", "actions-lock").unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policies(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn patterns() {
        assert_eq!(parse_pattern("*"), Some(PolicyPattern::default()));
        assert_eq!(parse_pattern("owner/*").map(|p| (p.owner, p.specificity)), Some(("owner".into(), 1)));
        assert_eq!(parse_pattern("o/r/*").map(|p| (p.repo, p.specificity)), Some(("r".into(), 2)));
        assert_eq!(parse_pattern("o/r/a/b").map(|p| (p.path, p.specificity)), Some(("a/b".into(), 4)));
        for bad in ["", "o/r@v1", "o/*/r", "https://x", "o//r", "/"] {
            assert_eq!(parse_pattern(bad), None, "{bad}");
        }
    }

    #[test]
    fn most_specific_policy_wins() {
        let p = policies(&[("*", "any"), ("actions/*", "ref-pin"), ("actions/cache/save", "hash-pin")]);
        let pol = |s: &str| uses_policy_for(&p, &UsesRef::parse(s));
        assert_eq!(pol("foo/bar@v1"), UsesPolicy::Any);
        assert_eq!(pol("Actions/checkout@v4"), UsesPolicy::RefPin);
        assert_eq!(pol("actions/cache/save@v4"), UsesPolicy::HashPin);
        assert_eq!(pol("actions/cache/saver@v4"), UsesPolicy::RefPin);
        assert_eq!(uses_policy_for(&BTreeMap::new(), &UsesRef::parse("a/b@v1")), UsesPolicy::HashPin);
        assert_eq!(docker_policy(&p), UsesPolicy::Any);
    }

    #[test]
    fn policies_of_the_config() {
        let cfg = jactionlint_config::parse_config(
            b"rules:\n  unpinned-uses:\n    level: error\n    policies:\n      '*': ref-pin\n      'me/*': immutable-release\n    actions-lock: false\n",
        )
        .unwrap();
        let msg = |s: &str| unpinned_uses_message(Some(&cfg), &UsesRef::parse(s), false);
        assert_eq!(msg("actions/checkout@v4"), None);
        assert_eq!(
            msg("me/x@v1").as_deref(),
            Some(
                "action \"me/x@v1\" must be pinned to a full-length commit SHA like \"{owner}/{repo}@{sha}\" (or, with --online, to the tag of an immutable release) because the \"unpinned-uses\" rule is enabled"
            )
        );
        assert_eq!(msg("docker://alpine:3"), None);
        assert!(msg("docker://alpine:latest").is_some_and(|m| m.contains("other than \"latest\"")));
        assert!(msg("docker://alpine").is_some());
        assert!(!reads_actions_lock(Some(&cfg)));
        assert!(reads_actions_lock(None));
    }

    #[test]
    fn messages() {
        // the rule is on in the default configuration
        let off = jactionlint_config::parse_config(b"rules:\n  unpinned-uses: off\n").unwrap();
        assert_eq!(unpinned_uses_message(Some(&off), &UsesRef::parse("actions/checkout@v4"), false), None);

        let msg = |s: &str, wc: bool| unpinned_uses_message(None, &UsesRef::parse(s), wc);
        assert_eq!(
            msg("actions/checkout@v4", false).as_deref(),
            Some(
                "action \"actions/checkout@v4\" must be pinned to a full-length commit SHA like \"{owner}/{repo}@{sha}\" because the \"unpinned-uses\" rule is enabled"
            )
        );
        assert_eq!(
            msg("o/r/.github/workflows/w.yml@main", true).as_deref(),
            Some(
                "reusable workflow call \"o/r/.github/workflows/w.yml@main\" must be pinned to a full-length commit SHA like \"owner/repo/path/to/workflow.yml@{sha}\" because the \"unpinned-uses\" rule is enabled"
            )
        );
        assert_eq!(msg("actions/checkout@0123456789abcdef0123456789abcdef01234567", false), None);
        assert_eq!(msg("./local", false), None);
        assert_eq!(msg("${{ x }}@v1", false), None);
        assert!(msg("owner/repo@", false).is_some());
        assert_eq!(msg("owner", false), None);
        assert_eq!(
            msg("docker://alpine:3", false).as_deref(),
            Some(
                "docker image must be pinned to a digest like \"docker://{image}@sha256:{digest}\" because the \"unpinned-uses\" rule is enabled: \"docker://alpine:3\""
            )
        );
    }
}
