//! What untrusted-checkout knows about the protection of actions/checkout against the code of fork pull requests
//! (untrusted_checkout_guard.go):
//! https://github.blog/changelog/2026-06-18-safer-pull_request_target-defaults-for-github-actions-checkout/
//!
//! Since v7, and backported on 2026-07-20 to the floating tags of every major but v1, `actions/checkout` refuses to
//! check out the code of a fork pull request in a `pull_request_target` workflow, and in a `workflow_run` workflow
//! started by a pull request event: when `repository` is the fork, when `ref` is `refs/pull/N/head` or
//! `refs/pull/N/merge`, or when `ref` is the head or merge commit of the fork pull request. The input
//! `allow-unsafe-pr-checkout: true` turns it off. Not covered by it: `git` and `gh` in a `run:` step, other events,
//! a checkout of a branch name, and versions older than the fix: the release lines v2 to v6 got it in v2.8.0, v3.7.0,
//! v4.4.0, v5.1.0 and v6.1.0, v1 never.

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_atoi;
use jactionlint_workflow::ast::Workflow;
use jactionlint_workflow::comments::Comment;
use jactionlint_workflow::uses::{RefKind, UsesRef};
use regex::Regex;

use crate::rules::untrusted::conditions::go_space;
use crate::rules::untrusted::siblings::SiblingWorkflows;
use crate::rules::untrusted::upstream_workflows_pr_only;
use crate::support::helpers::{refs_match_any, untrusted_refs};
use crate::support::popular::comment_version;
use crate::support::refs::{ExprRef, has_event, string_expr_refs, webhook_events};

/// `checkoutGuardFloors`: the first release of each major version of actions/checkout that has the protection. v7
/// and later have it from the start; v1 never has it.
fn checkout_guard_floor(major: i64) -> Option<[i64; 3]> {
    match major {
        2 => Some([2, 8, 0]),
        3 => Some([3, 7, 0]),
        4 => Some([4, 4, 0]),
        5 => Some([5, 1, 0]),
        6 => Some([6, 1, 0]),
        _ => None,
    }
}

static RE_CHECKOUT_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[vV]?([0-9]+)(?:\.([0-9]+))?(?:\.([0-9]+))?$").unwrap());

/// `checkoutVersion`: the version of actions/checkout a step uses, as far as it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckoutVersion {
    /// False for a reference that does not say which release it is: a branch, a commit without a version comment, a
    /// comment that is only a major version.
    pub known: bool,
    /// How the version is written, for the message.
    pub text: String,
    /// The release has the protection.
    pub guarded: bool,
    /// The first release of the line that has it, "" for v1 and for a version that has it from the start.
    pub floor: String,
}

/// `versionOfCheckout`: judges the ref of an `actions/checkout` step. A tag is read as it is: `v4` is the floating
/// tag, which GitHub moved to the fixed release, and `v4.2.2` is that release. A commit has the version of its comment
/// (`# v4.4.0`), which has to name a full release (major.minor.patch).
pub fn version_of_checkout(u: &UsesRef, comment: Option<&Comment>) -> CheckoutVersion {
    let mut reference = u.reference.clone();
    let mut full = false; // the version has all three numbers
    if u.ref_kind == RefKind::FullSha {
        let Some(c) = comment else { return CheckoutVersion::default() };
        let Some(v) = comment_version(&c.text) else { return CheckoutVersion::default() };
        reference = v;
        full = true;
    }
    let Some(m) = RE_CHECKOUT_VERSION.captures(&reference) else { return CheckoutVersion::default() };
    let mut n = [0i64; 3];
    let mut have = 0;
    for (i, slot) in n.iter_mut().enumerate() {
        let Some(g) = m.get(i + 1) else { continue };
        let Ok(v) = go_atoi(g.as_str()) else { return CheckoutVersion::default() };
        *slot = v;
        have = i + 1;
    }
    if full && have < 3 {
        return CheckoutVersion::default();
    }
    let mut ver = CheckoutVersion { known: true, text: reference.clone(), ..Default::default() };
    match n[0] {
        1 => {}
        major if major >= 7 => ver.guarded = true,
        major => {
            let Some(fl) = checkout_guard_floor(major) else { return CheckoutVersion::default() };
            ver.floor = format!("v{}.{}.{}", fl[0], fl[1], fl[2]);
            // the floating major tag (`v4`) is what GitHub moved
            ver.guarded = have == 1 || n >= fl;
        }
    }
    ver
}

/// `forkCommitContexts`: the contexts that name the head or merge commit of a pull request that the protection
/// refuses.
pub const FORK_COMMIT_CONTEXTS: [&[&str]; 4] = [
    &["github", "event", "pull_request", "head", "sha"],
    &["github", "event", "pull_request", "merge_commit_sha"],
    &["github", "event", "workflow_run", "head_sha"],
    &["github", "event", "workflow_run", "head_commit", "id"],
];

/// `forkRepoContexts`: the contexts that name the repository of the head of a pull request.
pub const FORK_REPO_CONTEXTS: [&[&str]; 2] =
    [&["github", "event", "pull_request", "head", "repo"], &["github", "event", "workflow_run", "head_repository"]];

/// `refIsPullNumber`: the chain is exactly a context that holds the number of a pull request of the event that
/// started the run, so a `refs/pull/<number>/merge` made from it is the pull request that the protection looks at.
pub fn ref_is_pull_number(chain: &[String]) -> bool {
    let is = |want: &[&str]| chain.len() == want.len() && chain.iter().zip(want).all(|(a, b)| a == b);
    // github.event.workflow_run.pull_requests[0].number, and nothing after it
    is(&["github", "event", "number"])
        || is(&["github", "event", "pull_request", "number"])
        || is(&["github", "event", "workflow_run", "pull_requests", "*", "number"])
}

static RE_REFS_PULL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^refs/pull/((?:\$\{\{[^}]*\}\}|[^/])+)/(head|merge)$").unwrap());

/// `checkoutInputForksPR`: the value of the input `ref` or `repository` of `actions/checkout` is a fork pull request
/// that the protection refuses: the head repository, the head or merge commit, or `refs/pull/N/head|merge` where N
/// comes from the event of the pull request (a number from `inputs` or a comment is not one the protection checks).
pub fn checkout_input_forks_pr(name: &str, value: &str) -> bool {
    let value = value.trim_matches(go_space);
    let (refs, _) = string_expr_refs(value);
    match name {
        "repository" => refs_match_any(&refs, &FORK_REPO_CONTEXTS).is_some(),
        "ref" => {
            if refs_match_any(&refs, &FORK_COMMIT_CONTEXTS).is_some() {
                return true;
            }
            let Some(m) = RE_REFS_PULL.captures(value) else { return false };
            // the number must be literal or come from the pull request of the event
            let (nums, ok) = string_expr_refs(&m[1]);
            ok && nums.iter().all(|r| ref_is_pull_number(&r.chain))
        }
        _ => false,
    }
}

/// `uncoveredUntrusted`: the value reads something untrusted that the protection of actions/checkout does not look
/// at: a ref is only refused when every untrusted value in it is one that the protection knows (`github.head_ref`
/// beside `github.event.pull_request.head.sha` is a branch that it lets through). The inputs are judged through their
/// callers.
pub fn uncovered_untrusted(name: &str, value: &str) -> bool {
    let (refs, _) = string_expr_refs(value);
    let covered: &[&[&str]] = if name == "repository" { &FORK_REPO_CONTEXTS } else { &FORK_COMMIT_CONTEXTS };
    for r in &refs {
        if r.chain.first().is_some_and(|c| c == "inputs") {
            continue;
        }
        let one: &[ExprRef] = std::slice::from_ref(r);
        if refs_match_any(one, covered).is_some() || (name != "repository" && ref_is_pull_number(&r.chain)) {
            continue;
        }
        if untrusted_refs(one).is_some() {
            return true;
        }
    }
    false
}

/// `checkoutEvents`: which events of a workflow the protection of actions/checkout covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckoutEvents {
    /// Some event of the workflow is one that the protection covers: `pull_request_target`, or a `workflow_run` that
    /// only waits for workflows that pull requests start.
    pub applies: bool,
    /// The protection covers every event that can reach the checkout: the privileged events of the workflow are all
    /// covered ones, and the workflow has no event that the protection leaves out and that can carry a pull request
    /// (`issue_comment`, `issues`, `workflow_call`).
    pub all: bool,
}

/// `checkoutGuardEvents`: classifies the events of the workflow, `privileged` being what `privilegedEvents` returned
/// (and the events of the calls that reach a reusable workflow). `callee_known` is true for a reusable workflow whose
/// callers are all known.
pub fn checkout_guard_events(
    w: &Workflow,
    privileged: &[String],
    sib: &SiblingWorkflows,
    callee_known: bool,
) -> CheckoutEvents {
    let mut ev = CheckoutEvents { applies: false, all: !privileged.is_empty() };
    for event in privileged {
        match event.as_str() {
            "pull_request_target" => ev.applies = true,
            "workflow_run" => {
                // the upstream workflows are the ones of the events of this file: a reusable workflow that a
                // workflow_run workflow calls has none, so what reaches it is not known to be the run of a pull request
                let evs = webhook_events(w, &[event]);
                let covered = !evs.is_empty() && evs.iter().all(|we| upstream_workflows_pr_only(sib, we));
                if covered {
                    ev.applies = true;
                } else {
                    ev.all = false;
                }
            }
            _ => ev.all = false,
        }
    }
    // workflow_call is a gap, unless every caller is known and the events that reach the workflow are the covered ones
    for e in ["issue_comment", "issues", "workflow_call"] {
        if has_event(w, &[e]) && !(e == "workflow_call" && callee_known) {
            ev.all = false;
        }
    }
    ev
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = |spec: &str, comment: Option<&str>| {
            let c = comment.map(|t| Comment { line: 1, column: 1, text: t.to_string(), inline: true });
            let r = version_of_checkout(&UsesRef::parse(spec), c.as_ref());
            (r.known, r.guarded, r.floor)
        };
        assert_eq!(v("actions/checkout@v4", None), (true, true, "v4.4.0".to_string()));
        assert_eq!(v("actions/checkout@v4.2.2", None), (true, false, "v4.4.0".to_string()));
        assert_eq!(v("actions/checkout@v4.4.0", None), (true, true, "v4.4.0".to_string()));
        assert_eq!(v("actions/checkout@v1", None), (true, false, String::new()));
        assert_eq!(v("actions/checkout@v7", None), (true, true, String::new()));
        assert_eq!(v("actions/checkout@main", None), (false, false, String::new()));
        let sha = "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683";
        assert_eq!(v(sha, None), (false, false, String::new()));
        assert_eq!(v(sha, Some("v4")), (false, false, String::new()));
        assert_eq!(v(sha, Some("v4.2.2")), (true, false, "v4.4.0".to_string()));
        assert_eq!(v(sha, Some("v5.1.0")), (true, true, "v5.1.0".to_string()));
    }

    #[test]
    fn pull_numbers() {
        // TestRefIsPullNumber
        let c = |s: &str| s.split('.').map(str::to_string).collect::<Vec<_>>();
        assert!(ref_is_pull_number(&c("github.event.number")));
        assert!(ref_is_pull_number(&c("github.event.pull_request.number")));
        assert!(ref_is_pull_number(&c("github.event.workflow_run.pull_requests.*.number")));
        assert!(!ref_is_pull_number(&c("github.event.pull_request.title")));
        assert!(!ref_is_pull_number(&c("github.event.pull_request.head.ref")));
        assert!(!ref_is_pull_number(&c("github.event.workflow_run.pull_requests.*.number.x")));
        assert!(checkout_input_forks_pr("ref", "refs/pull/${{ github.event.number }}/merge"));
        assert!(checkout_input_forks_pr("ref", "refs/pull/12/head"));
        assert!(!checkout_input_forks_pr("ref", "refs/pull/${{ inputs.n }}/head"));
        assert!(checkout_input_forks_pr("repository", "${{ github.event.pull_request.head.repo.full_name }}"));
        assert!(!checkout_input_forks_pr("ref", "${{ github.head_ref }}"));
        assert!(uncovered_untrusted("ref", "${{ github.head_ref }}-${{ github.event.pull_request.head.sha }}"));
    }
}
