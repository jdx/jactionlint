//! What untrusted-checkout knows about workflows that a comment starts (untrusted_checkout_comment.go): where the pull
//! request comes from, and what names its head.
//!
//! An `issue_comment` workflow runs in the context of the default branch with a write token and secrets, like
//! `pull_request_target`, but its payload carries no head: a bot that wants to build the pull request has to find it
//! from the number of the issue (`gh pr checkout ${{ github.event.issue.number }}`, `refs/pull/<number>/head`) or from
//! an action that looks it up (`xt0rted/pull-request-comment-branch`).

use jactionlint_workflow::ast::Str;

use super::Preds;
use super::callers::inputs_of_refs;
use super::toctou::dispatch_input_refs;
use crate::support::helpers::{refs_match_any, untrusted_refs};
use crate::support::refs::{ExprRef, expr_refs, string_expr_refs};

/// `issueNumberContexts`: the contexts that name the pull request that was commented on. They are only a revision
/// for `gh pr checkout`: `git checkout -b fix-${{ github.event.issue.number }}` creates a branch.
const ISSUE_NUMBER_CONTEXTS: [&[&str]; 4] = [
    &["github", "event", "issue", "number"],
    &["github", "event", "issue", "html_url"],
    &["github", "event", "issue", "pull_request", "html_url"],
    &["github", "event", "issue", "pull_request", "url"],
];

/// `issueNumberRefs`: the references read one of the contexts that name the pull request that was commented on.
pub fn issue_number_refs(refs: &[ExprRef]) -> Option<String> {
    refs_match_any(refs, &ISSUE_NUMBER_CONTEXTS).map(ToString::to_string)
}

/// `commentBranchOutputs`: the outputs of the actions that find the branch of the pull request that a comment is on
/// (or the origin of a workflow run), by the lower case name of the action. A step that uses one of them gives the
/// head of the pull request to whoever reads these outputs.
fn comment_branch_outputs(action: &str) -> &'static [&'static str] {
    match action {
        "xt0rted/pull-request-comment-branch" => &["head_ref", "head_sha"],
        "alessbell/pull-request-comment-branch" => &["head_ref", "head_sha", "head_owner", "head_repo"],
        "eficode/resolve-pr-refs" => &["head_ref"],
        "potiuk/get-workflow-origin" => {
            &["sourceheadrepo", "sourceheadbranch", "sourceheadsha", "mergecommitsha", "targetcommitsha"]
        }
        "github/branch-deploy" => &["ref", "sha", "fork_ref", "fork_full_name"],
        _ => &[],
    }
}

impl Preds {
    /// `actionOutput`: the references read an output of an earlier step of the job that gives the head of a pull
    /// request (`steps.x.outputs.head_sha` of `xt0rted/pull-request-comment-branch`).
    fn action_output(&self, refs: &[ExprRef]) -> Option<String> {
        if self.step_actions.is_empty() {
            return None;
        }
        for r in refs {
            let c = &r.chain;
            if c.len() < 4 || c[0] != "steps" || c[2] != "outputs" {
                continue;
            }
            let action = self.step_actions.get(&c[1]).map_or("", String::as_str);
            if comment_branch_outputs(action).contains(&c[3].as_str()) {
                return Some(r.to_string());
            }
        }
        None
    }

    /// `untrusted`: the string names the head of a pull request: what `untrustedValue` knows and the outputs of the
    /// actions that look it up.
    pub fn untrusted(&self, value: &str) -> Option<String> {
        self.untrusted_in(value, &string_expr_refs(value).0)
    }

    /// `untrustedStr`: [`Preds::untrusted`] for a string of the workflow.
    pub fn untrusted_str(&self, s: &Str) -> Option<String> {
        self.untrusted_in(&s.value, &expr_refs(s).0)
    }

    fn untrusted_in(&self, value: &str, refs: &[ExprRef]) -> Option<String> {
        if self.gh_any || !self.comment {
            if value.contains("refs/pull/") {
                return Some(value.to_string());
            }
            if let Some(what) = untrusted_refs(refs) {
                return Some(what);
            }
        } else if value.contains("refs/pull/") {
            // a comment starts the workflow and nothing else does: github.head_ref and the contexts of a pull request
            // are empty, only a ref that is built from the number of the issue names the pull request
            return Some(value.to_string());
        }
        if let Some(what) = self.action_output(refs) {
            return Some(what);
        }
        self.input_untrusted(refs)
    }

    /// `inputUntrusted` (untrusted_checkout_callers.go): the references read an input that a call gives an untrusted
    /// value.
    fn input_untrusted(&self, refs: &[ExprRef]) -> Option<String> {
        if self.input_taint.is_empty() {
            return None;
        }
        inputs_of_refs(refs)
            .into_iter()
            .find_map(|name| self.input_taint.get(&name).map(|i| format!("inputs.{name}, given {}", i.desc)))
    }

    /// `numberValue`: the string reads the number of the pull request that a comment is on, an input of a dispatch
    /// that holds one, or an input that the calls fill with it.
    pub fn number_value(&self, value: &str) -> Option<String> {
        self.number_refs(&string_expr_refs(value).0)
    }

    /// `numberStr`: [`Preds::number_value`] for a string of the workflow.
    pub fn number_str(&self, s: &Str) -> Option<String> {
        self.number_refs(&expr_refs(s).0)
    }

    fn number_refs(&self, refs: &[ExprRef]) -> Option<String> {
        if let Some(what) = issue_number_refs(refs) {
            return Some(what);
        }
        for name in inputs_of_refs(refs) {
            if let Some(d) = self.input_number.get(&name) {
                return Some(format!("inputs.{name}, given {d}"));
            }
        }
        if !self.dispatch.is_empty() {
            return dispatch_input_refs(refs, &self.dispatch);
        }
        None
    }
}
