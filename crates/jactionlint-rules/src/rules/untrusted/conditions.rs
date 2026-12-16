//! The conditions of jobs and steps which the untrusted rules read: which of them are guards (untrusted_helpers.go and
//! the associations of untrusted_checkout_comment.go), which events they leave (untrusted_checkout_events.go and
//! `neededEvents`), and the steps that check the permission of the user (`isPermissionGate`).

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_workflow::ast::{Exec, Job, Step, Str, Workflow};
use jactionlint_workflow::uses::UsesKind;
use regex::Regex;

use crate::support::gate::{Tri, eval_gate};
use crate::support::posture::{action_input, step_action};
use crate::support::refs::{
    ExprRef, RefParent, calls_status_function, chain_of, collect_expr_refs, condition_exprs, ref_covers,
};

/// `guardContexts`: the contexts that a condition reads to restrict a job or a step to code that someone trusted:
/// the repository the pull request comes from, the labels a maintainer set, the event that started the upstream run
/// and who started it. A job or step with such a condition is not reported, because the rules cannot judge whether
/// the condition is sufficient.
pub const GUARD_CONTEXTS: [&[&str]; 16] = [
    &["github", "event", "pull_request", "head", "repo"],
    &["github", "event", "workflow_run", "head_repository"],
    &["github", "event", "workflow_run", "event"],
    &["github", "event", "label"],
    &["github", "event", "pull_request", "labels"],
    &["github", "event", "pull_request", "user"],
    &["github", "event", "pull_request", "author_association"],
    &["github", "event", "workflow_run", "actor"],
    &["github", "actor"],
    &["github", "triggering_actor"],
    // who wrote the comment that started an issue_comment workflow
    &["github", "event", "comment", "user"],
    &["github", "event", "sender"],
    &["github", "event", "comment", "author_association"],
    &["github", "event", "issue", "author_association"],
    // an earlier job or step decided whether the code is trusted
    &["needs"],
    &["steps"],
];

/// `trustedUpstreamEvents`: the events that only people with write access to the repository can cause.
pub fn trusted_upstream_event(e: &str) -> bool {
    matches!(e, "push" | "schedule" | "workflow_dispatch" | "release" | "merge_group" | "repository_dispatch")
}

/// `conditionIsGuard`: the condition reads one of the guard contexts. An unparsable condition is treated as a guard.
pub fn condition_is_guard(s: Option<&Str>) -> bool {
    let Some(s) = s else { return false };
    let (exprs, ok) = condition_exprs(Some(s));
    if !ok {
        return true;
    }
    let mut refs = Vec::new();
    for e in &exprs {
        collect_expr_refs(e, None, &mut refs);
    }
    for r in &refs {
        for g in GUARD_CONTEXTS {
            if !ref_covers(&r.chain, g) {
                continue;
            }
            if r.chain.len() == 4
                && ref_covers(&r.chain, &["github", "event", "workflow_run", "event"])
                && !workflow_run_event_is_guard(r)
            {
                continue;
            }
            if r.chain.len() == 4 && r.chain[3] == "author_association" && !association_restricts(&exprs) {
                continue;
            }
            return true;
        }
    }
    false
}

/// `workflowRunEventIsGuard`: a comparison of the event of the triggering run restricts it to events that people with
/// write access cause. `== 'pull_request'` does the opposite.
fn workflow_run_event_is_guard(r: &ExprRef) -> bool {
    let Some(RefParent::Compare { kind, other }) = &r.parent else { return true };
    if !kind.is_equality_op() {
        return true;
    }
    let ExprNode::String { value, .. } = other else { return true };
    let trusted = trusted_upstream_event(&go_to_lower(value));
    if *kind == CompareOpKind::Eq { trusted } else { !trusted }
}

/// `trustedAssociations`: the associations of someone who can write; the others (`NONE`, `CONTRIBUTOR`,
/// `FIRST_TIMER`, `FIRST_TIME_CONTRIBUTOR`, `MANNEQUIN`) can be anyone with a merged change or no access at all.
fn trusted_association(a: &str) -> bool {
    matches!(a, "OWNER" | "MEMBER" | "COLLABORATOR")
}

/// `associationRestricts`: a condition that reads `author_association` is true only for people who can write. It
/// follows the polarity of the expression: `contains(['OWNER', 'MEMBER'], association)` and `association == 'OWNER'`
/// restrict, their negations (`!contains(...)`, `association != 'OWNER'`, `... == false`) let everyone else through,
/// a double negation restricts again, `a && b` restricts when one side does, and `a || b` only when both do. A list
/// or a value that is not a literal is given the benefit of the doubt, like the other guards.
pub fn association_restricts(exprs: &[ExprNode]) -> bool {
    exprs.iter().any(|e| association_holds(e, true))
}

/// `isAssociation`: the expression reads the association of the author of a comment, an issue or a pull request.
fn is_association(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    ok && chain.len() == 4 && chain[3] == "author_association"
}

/// `associationHolds`: the expression, when its value is `value`, is only possible for a trusted association.
fn association_holds(n: &ExprNode, value: bool) -> bool {
    match n {
        ExprNode::NotOp { operand, .. } => association_holds(operand, !value),
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (association_holds(left, value), association_holds(right, value));
            if (*kind == LogicalOpKind::And) == value {
                l || r // both sides hold (a && b true, a || b false): one of them is enough
            } else {
                l && r // one of the sides holds (a || b true, a && b false): each of them must
            }
        }
        ExprNode::CompareOp { kind, left, right } => {
            if !kind.is_equality_op() {
                return false;
            }
            let equal = *kind == CompareOpKind::Eq;
            for (a, b) in [(left, right), (right, left)] {
                if let ExprNode::Bool { value: bv, .. } = b.as_ref() {
                    return association_holds(a, value == (equal == *bv)); // `x == false` is `!x`
                }
                if is_association(a) {
                    if let ExprNode::String { value: lit, .. } = b.as_ref() {
                        // association == 'LIT' restricts when it is true, and `!=` when it is false
                        return value == equal && trusted_association(&go_to_upper(lit.trim_matches(go_space)));
                    }
                    return value == equal; // not a literal: the benefit of the doubt for `==`, none for `!=`
                }
            }
            false
        }
        ExprNode::FuncCall { callee, args, .. } => {
            if !go_equal_fold(callee, "contains") || args.len() != 2 || !is_association(&args[1]) {
                return false;
            }
            value && association_list_trusted(&args[0])
        }
        _ => false,
    }
}

static RE_ASSOCIATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Z_]+").unwrap());

/// `associationListTrusted`: the list that is searched for the association only has trusted ones: a literal
/// (`fromJSON('["OWNER","MEMBER"]')`, `'OWNER MEMBER'`) with none of the others in it. What is not a literal is given
/// the benefit of the doubt.
fn association_list_trusted(n: &ExprNode) -> bool {
    let mut lits = Vec::new();
    visit_expr_node(n, |c, _, entering| {
        if let ExprNode::String { value, .. } = c
            && !entering
        {
            lits.push(value.as_str());
        }
    });
    if lits.is_empty() {
        return true;
    }
    let mut found = false;
    for l in lits {
        for m in RE_ASSOCIATION.find_iter(&go_to_upper(l)) {
            let a = m.as_str();
            if !trusted_association(a) {
                if matches!(a, "NONE" | "CONTRIBUTOR" | "FIRST_TIMER" | "FIRST_TIME_CONTRIBUTOR" | "MANNEQUIN") {
                    return false;
                }
                continue; // another word of the text
            }
            found = true;
        }
    }
    found
}

/// Go's `strings.ToUpper`: each character to its upper case, which is one character (Rust's `to_uppercase` makes
/// `ß` two).
pub fn go_to_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

/// Go's `unicode.IsSpace`, which `strings.TrimSpace` trims.
pub use jactionlint_workflow::ast::go_space;

/// `eventsAfterCondition`: the events of the list that the condition may be true for. A condition is evaluated with
/// the name of the event only (`evalGate`, as for the release triggers of cache-poisoning): what it does not know
/// keeps the event, and so does an expression that cannot be parsed.
pub fn events_after_condition(events: &[String], cond: Option<&Str>) -> Vec<String> {
    let Some(cond) = cond else { return events.to_vec() };
    if events.is_empty() {
        return events.to_vec();
    }
    let (exprs, ok) = condition_exprs(Some(cond));
    if !ok || exprs.len() != 1 {
        return events.to_vec();
    }
    events
        .iter()
        .filter(|e| {
            let sc = std::collections::HashMap::from([("event_name".to_string(), (*e).clone())]);
            eval_gate(&exprs[0], &sc).truth() != Tri::False
        })
        .cloned()
        .collect()
}

/// `flattenStepsGroup`: `flattenSteps` with, for each step, the number of the parallel group it is in (0 outside of
/// one).
pub fn flatten_steps_group(steps: &[Step]) -> (Vec<&Step>, Vec<usize>) {
    fn walk<'s>(steps: &'s [Step], g: usize, next: &mut usize, out: &mut Vec<&'s Step>, groups: &mut Vec<usize>) {
        for s in steps {
            if let Some(Exec::Parallel(p)) = &s.exec {
                let mut gid = g;
                if g == 0 {
                    *next += 1;
                    gid = *next;
                }
                walk(p.steps.as_deref().unwrap_or_default(), gid, next, out, groups);
                continue;
            }
            out.push(s);
            groups.push(g);
        }
    }
    let (mut out, mut groups, mut next) = (Vec::new(), Vec::new(), 0);
    walk(steps, 0, &mut next, &mut out, &mut groups);
    (out, groups)
}

/// `permissionGateState`: which steps a permission check holds back. The steps of a parallel group run together: a
/// check in a group does not hold back its siblings, only what comes after the group.
#[derive(Debug, Clone, Copy, Default)]
pub struct PermissionGateState {
    pub set: bool,
    group: usize,
}

impl PermissionGateState {
    /// `see`: records a permission check in the group.
    pub fn see(&mut self, group: usize) {
        if group == 0 || !self.set {
            self.set = true;
            self.group = group;
        }
    }

    /// `holds`: the check holds back a step of the group.
    pub fn holds(&self, group: usize) -> bool {
        self.set && (self.group == 0 || self.group != group)
    }
}

/// `stepRunsAfterFailure`: the step can run after an earlier step failed, so that a permission check that failed
/// does not hold it back. A condition without a status function has an implicit success(); with one it is evaluated
/// for a run in which a step failed and nothing was cancelled. What is not known counts as possibly true.
pub fn step_runs_after_failure(s: &Step) -> bool {
    let Some(cond) = &s.if_ else { return false };
    let (exprs, ok) = condition_exprs(Some(cond));
    if !ok {
        return true;
    }
    if !calls_status_function(&exprs, true) {
        return false;
    }
    !exprs.iter().any(|e| eval_after_failure(e) == Tri::False)
}

/// `evalAfterFailure`: evaluates the condition for a run in which a step failed and that was not cancelled.
fn eval_after_failure(e: &ExprNode) -> Tri {
    match e {
        ExprNode::FuncCall { callee, .. } => match go_to_lower(callee).as_str() {
            "always" | "failure" => Tri::True,
            "success" | "cancelled" => Tri::False,
            _ => Tri::Unknown,
        },
        ExprNode::NotOp { operand, .. } => match eval_after_failure(operand) {
            Tri::True => Tri::False,
            Tri::False => Tri::True,
            Tri::Unknown => Tri::Unknown,
        },
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (eval_after_failure(left), eval_after_failure(right));
            if *kind == LogicalOpKind::And {
                if l == Tri::False || r == Tri::False {
                    return Tri::False;
                }
                if l == Tri::True && r == Tri::True {
                    return Tri::True;
                }
            } else {
                if l == Tri::True || r == Tri::True {
                    return Tri::True;
                }
                if l == Tri::False && r == Tri::False {
                    return Tri::False;
                }
            }
            Tri::Unknown
        }
        _ => Tri::Unknown,
    }
}

/// `runsAfterSkippedNeeds`: the condition lets the job run although a job that it needs was skipped: it calls
/// `always()`, `cancelled()` or `failure()`.
pub fn runs_after_skipped_needs(cond: Option<&Str>) -> bool {
    let (exprs, ok) = condition_exprs(cond);
    !ok || calls_status_function(&exprs, false)
}

/// The job that the name of a `needs:` entry refers to.
pub fn needed_job<'w>(w: &'w Workflow, n: &Str) -> Option<&'w Job> {
    w.jobs.as_ref()?.get(&go_to_lower(&n.value))
}

/// `neededEvents`: narrows the events by the conditions of the jobs that the job needs, at any depth: the job runs
/// for the events for which all of them run, and is skipped for the others (unless its own condition lets it run
/// after a skipped job). `seen` has the jobs by their position.
pub fn needed_events(
    w: &Workflow,
    j: &Job,
    mut events: Vec<String>,
    seen: &mut std::collections::HashSet<*const Job>,
) -> Vec<String> {
    if seen.contains(&(j as *const Job)) || runs_after_skipped_needs(j.if_.as_ref()) {
        return events;
    }
    seen.insert(j as *const Job);
    for n in j.needs.iter().flatten() {
        let Some(need) = needed_job(w, n) else { continue };
        events = events_after_condition(&events, need.if_.as_ref());
        if events.is_empty() {
            return Vec::new();
        }
        events = needed_events(w, need, events, seen);
    }
    events
}

static RE_SCRIPT_CHECKS_USER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("getCollaboratorPermissionLevel|getMembershipForUserInOrg|checkMembershipForUser|checkCollaborator|getMembershipForUser|getTeamMembershipForUserInOrg").unwrap()
});

static RE_PROCESS_EXIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"process\.exit\s*\(([^)]*)\)").unwrap());

/// The script calls `process.exit` with a status that may not be 0. `process.exit(0)` and `process.exit()` end the
/// step with success, so the job goes on. v2 counts any `process.exit`.
fn exits_with_failure(script: &str) -> bool {
    RE_PROCESS_EXIT.captures_iter(script).any(|c| !matches!(c[1].trim_matches(go_space), "" | "0"))
}

/// `isPermissionGate`: the step stops the job unless the user who started it, the author of the comment, has the
/// right to write: an action that checks the permission and fails (not with `continue-on-error`, not with an option
/// that turns the failure off), or a `github-script` that checks the permission or the membership of the user and
/// throws, fails or exits with a status that is not 0. The step must always run.
pub fn is_permission_gate(s: &Step) -> bool {
    let Some(Exec::Action(e)) = &s.exec else { return false };
    if s.if_.is_some() || s.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value) {
        return false;
    }
    let Some((_, u)) = step_action(s) else { return false };
    if u.kind != UsesKind::Action {
        return false;
    }
    let level = |name: &str, def: &str| {
        let v = go_to_lower(action_input(e, name).unwrap_or(def));
        v == "write" || v == "admin"
    };
    match go_to_lower(&u.canonical_name()).as_str() {
        "sushichop/action-repository-permission" => {
            if let Some(v) = action_input(e, "relax")
                && !go_equal_fold(v, "false")
            {
                return false;
            }
            level("required-permission", "admin")
        }
        "prince-chrismc/check-actor-permissions-action" | "lannonbr/repo-permission-check-action" => {
            level("permission", "")
        }
        "xt0rted/slash-command-action" => level("permission-level", "write"),
        "themoddinginquisition/actions-team-membership" => {
            action_input(e, "exit").is_none_or(|v| go_equal_fold(v, "true"))
        }
        "actions-cool/check-user-permission" => {
            if action_input(e, "username").is_some() {
                return false;
            }
            let v = action_input(e, "error-if-missing").unwrap_or("");
            level("require", "") && go_equal_fold(v, "true")
        }
        "actions/github-script" => {
            let script = action_input(e, "script").unwrap_or("");
            if !RE_SCRIPT_CHECKS_USER.is_match(script) {
                return false;
            }
            script.contains("throw ") || script.contains("setFailed") || exits_with_failure(script)
        }
        _ => false,
    }
}
