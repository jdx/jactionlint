//! The time-of-check to time-of-use part of untrusted-checkout (untrusted_checkout_toctou.go, CWE-367). A gate that
//! lets a job run (an environment with reviewers, a label, a comment of a maintainer) holds at one moment, and the
//! code is the one that the reviewer looked at only when it is an immutable commit. With the name of a branch,
//! `github.head_ref` or `refs/pull/N/head`, the author pushes after the review and the job checks out the new head.
//!
//! Three findings, all of untrusted-checkout:
//!
//! - a gate that holds at one moment and a ref that can change (the job runs the code of a branch);
//! - a label condition on `github.event.pull_request.labels` in a workflow that runs again for each push: the label
//!   stays after the review, so the code of the new push runs without one, unless the job takes the label away;
//! - with the option pedantic: `workflow_dispatch` with an input for the number of a pull request and no required
//!   `sha` input, that checks out `refs/pull/<input>/head` or runs `gh pr checkout <input>`.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode};
use jactionlint_workflow::ast::{Event, Exec, Job, Step, Str, Workflow};
use regex::Regex;

use super::sources::sources_mutable;
use super::{Checker, UntrustedCheckout};
use crate::rules::untrusted::conditions::{
    GUARD_CONTEXTS, background_done_before, condition_is_guard, events_after_condition, flatten_steps_group,
    is_permission_gate, needed_job, runs_after_skipped_needs,
};
use crate::support::posture::{action_input, flatten_steps, step_action};
use crate::support::refs::{ExprRef, RefParent, collect_expr_refs, condition_exprs, ref_covers, webhook_events};

/// `gateInfo`: what the gates of a job or step say about the code that runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateInfo {
    /// A gate holds after the code changes (or cannot be judged): the author is checked.
    pub safe: bool,
    /// The gates that hold at one moment, for the message.
    pub stale: Vec<String>,
    /// One of them is a condition on the labels of the pull request, which a push does not take away.
    pub label: bool,
}

impl GateInfo {
    /// `merge`.
    pub fn merge(mut self, o: &GateInfo) -> GateInfo {
        self.safe = self.safe || o.safe;
        self.label = self.label || o.label;
        for s in &o.stale {
            if !self.stale.contains(s) {
                self.stale.push(s.clone());
            }
        }
        self
    }

    /// `both`: the gates that every one of two calls has: a gate counts for the callee only when each call is behind
    /// it.
    pub fn both(&self, o: &GateInfo) -> GateInfo {
        GateInfo {
            safe: self.safe && o.safe,
            label: self.label && o.label,
            stale: self.stale.iter().filter(|s| o.stale.contains(s)).cloned().collect(),
        }
    }

    /// `gated`.
    pub fn gated(&self) -> bool {
        self.safe || !self.stale.is_empty()
    }

    fn stale(s: &str) -> GateInfo {
        GateInfo { stale: vec![s.to_string()], ..Default::default() }
    }
}

const LABELS_CONTEXT: &[&str] = &["github", "event", "pull_request", "labels"];
const EVENT_LABEL_CONTEXT: &[&str] = &["github", "event", "label"];
const COMMENTER_CONTEXTS: [&[&str]; 4] = [
    &["github", "event", "comment"],
    &["github", "event", "sender"],
    &["github", "actor"],
    &["github", "triggering_actor"],
];
const ACTION_EVENT_CONTEXT: &[&str] = &["github", "event", "action"];

/// `classifyCondition`: what the guard condition is. `comment_only` is whether a comment is the only event that starts
/// the run: then the commenter is not the author of the pull request, and a check of the commenter holds at the
/// moment of the comment only.
pub fn classify_condition(cond: Option<&Str>, comment_only: bool) -> GateInfo {
    let mut g = GateInfo::default();
    if cond.is_none() || !condition_is_guard(cond) {
        return g;
    }
    let (exprs, ok) = condition_exprs(cond);
    if !ok {
        g.safe = true; // not parsable: given the benefit of the doubt, like every guard
        return g;
    }
    let mut refs = Vec::new();
    for e in &exprs {
        collect_expr_refs(e, None, &mut refs);
    }
    let tied_to_event = refs.iter().any(|r| {
        ref_covers(&r.chain, EVENT_LABEL_CONTEXT)
            || (ref_covers(&r.chain, ACTION_EVENT_CONTEXT) && requires_labeled_action(r))
    });
    for r in &refs {
        if ref_covers(&r.chain, LABELS_CONTEXT) {
            g.stale.push("a label condition".to_string());
            g.label = !tied_to_event;
        } else if ref_covers(&r.chain, EVENT_LABEL_CONTEXT) {
            g.stale.push("a label condition".to_string());
        } else if comment_only && COMMENTER_CONTEXTS.iter().any(|p| ref_covers(&r.chain, p)) {
            g.stale.push("a check of the user who commented".to_string());
        } else if GUARD_CONTEXTS.iter().any(|p| ref_covers(&r.chain, p)) {
            g.safe = true;
        }
    }
    if !g.safe && g.stale.is_empty() {
        g.safe = true; // a guard that is not one of the above: not judged
    }
    g
}

/// `requiresLabeledAction`: the reference to the action of the event is compared for equality with `labeled`: only
/// then does the condition belong to the one event of the label.
fn requires_labeled_action(r: &ExprRef) -> bool {
    match &r.parent {
        Some(RefParent::Compare { kind: CompareOpKind::Eq, other: ExprNode::String { value, .. } }) => {
            jactionlint_core::gofmt::go_equal_fold(value, "labeled")
        }
        _ => false,
    }
}

/// `permissionGate`: what a permission check of the user who started the run says: for a comment, the commenter is
/// not the author of the pull request.
pub fn permission_gate(comment_only: bool) -> GateInfo {
    if comment_only {
        return GateInfo::stale("a permission check of the user who commented");
    }
    GateInfo { safe: true, ..Default::default() }
}

/// `stepVerifiesRevision`: the step reads the commit that is checked out and can stop the job: taken for a check that
/// it is the commit that was reviewed.
pub fn step_verifies_revision(s: &Step) -> bool {
    let Some(Exec::Run(e)) = &s.exec else { return false };
    let Some(run) = &e.run else { return false };
    let l = go_to_lower(&run.value);
    let reads = l.contains("rev-parse") || l.contains("git log -1") || l.contains("git show");
    let stops =
        l.contains("exit") || (l.contains("[ ") && (l.contains(" = ") || l.contains(" != ") || l.contains(" -eq ")));
    let names = l.contains("sha")
        || l.contains("revision")
        || l.contains("commit")
        || l.contains("expected")
        || l.contains("verified");
    reads && stops && names
}

/// `jobRemovesLabel`: a step of the job takes a label away from the pull request, which ends a label gate that
/// lasts: `gh pr edit --remove-label`, `removeLabel` of github-script, an action that removes labels.
pub fn job_removes_label(j: &Job) -> bool {
    for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        match &s.exec {
            Some(Exec::Run(e)) => {
                if let Some(run) = &e.run {
                    let l = go_to_lower(&run.value);
                    if l.contains("--remove-label")
                        || l.contains("remove-label")
                        || (l.contains("/labels/") && l.contains("delete"))
                    {
                        return true;
                    }
                }
            }
            Some(Exec::Action(e)) => {
                if step_action(s).is_some_and(|(_, u)| go_to_lower(&u.raw).contains("remove-label")) {
                    return true;
                }
                if action_input(e, "script").is_some_and(|v| v.contains("removeLabel") || v.contains("removeAllLabels"))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// `rerunsOnPush`: the workflow runs again for the new commits of a pull request: `pull_request_target` with no
/// `types` (opened, synchronize and reopened are the default) or with one of them.
pub fn reruns_on_push(w: &Workflow) -> bool {
    webhook_events(w, &["pull_request_target"]).into_iter().any(|we| match &we.types {
        None => true,
        Some(t) if t.is_empty() => true,
        Some(t) => t.iter().any(|t| matches!(t.value.as_str(), "synchronize" | "opened" | "reopened")),
    })
}

static RE_DISPATCH_PR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|[_-])(pr|pull|pull_request|pullrequest|pr_number|pr-number|prnumber)([_-]|$)").unwrap()
});

/// `dispatchInputs`: the inputs of a `workflow_dispatch` event that hold the number of a pull request when no
/// required input is a commit (an input with `sha` in its name). It is empty for a workflow that is not at risk.
pub fn dispatch_inputs(w: &Workflow) -> Vec<String> {
    let mut names = Vec::new();
    for e in w.on.iter().flatten() {
        let Event::WorkflowDispatch(d) = e else { continue };
        for (name, input) in d.inputs.iter().flatten() {
            let l = go_to_lower(name);
            if (l.contains("sha") || l.contains("commit") || l.contains("rev"))
                && input.required.as_ref().is_some_and(|r| r.value)
            {
                return Vec::new();
            }
            if RE_DISPATCH_PR.is_match(name) {
                names.push(name.clone());
            }
        }
    }
    names.sort();
    names
}

/// `dispatchInputRefs`: the references read one of the inputs of the dispatch that hold the number of a pull request.
pub fn dispatch_input_refs(refs: &[ExprRef], names: &[String]) -> Option<String> {
    refs.iter()
        .find(|r| {
            let c = &r.chain;
            (c.len() >= 2 && c[0] == "inputs" && names.contains(&c[1]))
                || (c.len() >= 4 && c[0] == "github" && c[1] == "event" && c[2] == "inputs" && names.contains(&c[3]))
        })
        .map(ToString::to_string)
}

impl Checker<'_> {
    /// `neededGates`: the gates of the jobs that the job needs, at any depth: the job runs after them.
    pub(super) fn needed_gates(
        &self,
        w: &Workflow,
        j: &Job,
        events: &[String],
        comment_only: bool,
        seen: &mut HashSet<*const Job>,
    ) -> GateInfo {
        let mut g = GateInfo::default();
        if seen.contains(&(j as *const Job)) || runs_after_skipped_needs(j.if_.as_ref()) {
            return g;
        }
        seen.insert(j as *const Job);
        for n in j.needs.iter().flatten() {
            let Some(need) = needed_job(w, n) else { continue };
            if events_after_condition(events, need.if_.as_ref()).is_empty() {
                g.safe = true; // the job is skipped for these events, and so is the one that needs it
                continue;
            }
            g = g.merge(&self.own_gates(need, comment_only, true));
            g = g.merge(&self.needed_gates(w, need, events, comment_only, seen));
        }
        g
    }

    /// `ownGates`: the gates of the job itself: its condition and, for a job that the job being judged needs, its
    /// environment and the permission checks among its steps.
    pub(super) fn own_gates(&self, j: &Job, comment_only: bool, needed: bool) -> GateInfo {
        let mut g = classify_condition(j.if_.as_ref(), comment_only);
        if !needed {
            return g; // the environment of the job is judged where a finding is made, its steps as they come
        }
        if self.environment_holds(j) {
            g.stale.push("an environment".to_string());
        }
        if j.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value) {
            return g; // a failed permission check does not stop the jobs that need this one
        }
        // a check that runs in the background may still run when the job ends, unless a wait step waits for it
        let (steps, groups) = flatten_steps_group(j.steps.as_deref().unwrap_or_default());
        for (i, s) in steps.iter().copied().enumerate() {
            if is_permission_gate(s) && background_done_before(&steps, &groups, i, steps.len()) {
                g = g.merge(&permission_gate(comment_only));
            }
        }
        g
    }

    /// `reportToctou`: reports a checkout that gates which hold at one moment let through: the gates, and the way the
    /// ref can change. A gate is effective for a commit, so nothing is reported for one; a label that lasts is
    /// reported whatever the ref is. It says whether it reported.
    pub(super) fn report_toctou(&mut self, c: &UntrustedCheckout, how: &str, g: &GateInfo) -> bool {
        let event = self.privileged[0].clone();
        let (source, privileges) = (source_of(&event), self.privilege_text());
        if g.stale.is_empty() {
            // workflow_dispatch: the dispatch is the gate, and it names the pull request, not a commit
            if c.verified || !sources_mutable(&c.sources) {
                return false;
            }
            self.base.report_id(
                "untrusted-checkout",
                c.pos,
                format!(
                    "this step checks out code from {source} ({}) in a {} workflow and {how} runs it afterwards. a maintainer dispatches the workflow after reading the pull request, and whoever can push to it changes the code between that review and the run, because the input names the pull request and not a commit. {privileges}. add a required \"sha\" input and check out that commit",
                    c.what,
                    go_quote(&event)
                ),
            );
            return true;
        }
        let mutable = !c.verified && sources_mutable(&c.sources);
        // an environment with reviewers pauses every run, the one of a new push too: the label is not the only gate then
        let lasts = g.label && self.label_rerun && !g.stale.iter().any(|s| s == "an environment");
        let mut gates = g.stale.join(" and ");
        if event == "workflow_dispatch" {
            // who started the run, not who wrote a comment
            gates = gates
                .replace("who commented", "who dispatched")
                .replace("of the commenter", "of the user who dispatched");
        }
        if lasts {
            self.base.report_id(
                "untrusted-checkout",
                c.pos,
                format!(
                    "this step checks out code from {source} ({}) in a {} workflow and {how} runs it afterwards. {gates} lets the job start, but it stays true after the review: the workflow runs again for each push to the pull request, so the code of a new push runs with the label although nobody has looked at it. {privileges}. run only for the \"labeled\" event and check out the commit of that event, or take the label away in the job (\"gh pr edit --remove-label\")",
                    c.what,
                    go_quote(&event)
                ),
            );
            return true;
        }
        if mutable {
            self.base.report_id(
                "untrusted-checkout",
                c.pos,
                format!(
                    "this step checks out code from {source} ({}) in a {} workflow and {how} runs it afterwards. {gates} lets the job start, but {} is not a commit: whoever wrote the pull request can push to it after the check (an approval, a label, a comment) and the job runs what is there then, not what was reviewed. {privileges}. check out the commit that was reviewed (\"github.event.pull_request.head.sha\") and not the branch",
                    c.what,
                    go_quote(&event),
                    c.what
                ),
            );
            return true;
        }
        false
    }
}

/// `sourceOf`: where the code comes from for the event of the message.
pub fn source_of(event: &str) -> &'static str {
    match event {
        "workflow_run" => "the run that triggered this workflow",
        "issue_comment" => "the pull request that was commented on",
        "workflow_dispatch" => "the pull request that the dispatch names",
        _ => "a pull request",
    }
}
