//! The conditions of jobs and steps which the untrusted rules read: which of them are guards (untrusted_helpers.go and
//! the associations of untrusted_checkout_comment.go), which events they leave (untrusted_checkout_events.go and
//! `neededEvents`), and the steps that check the permission of the user (`isPermissionGate`).

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_workflow::ast::{Exec, ExecCancel, ExecWait, Job, Step, Str, Workflow};
use jactionlint_workflow::uses::UsesKind;
use regex::Regex;

use crate::support::gate::{Tri, eval_gate};
use crate::support::posture::{action_input, step_action};
use crate::support::refs::{calls_status_function, chain_of, collect_expr_refs, condition_exprs, ref_covers};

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
                && !event_restricts(&exprs)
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

/// `workflowRunEventIsGuard`: a condition that reads the event of the triggering run restricts it to events that
/// people with write access cause. It follows the polarity of the expression, like [`association_restricts`]:
/// `event == 'push'` restricts, and so does `event != 'pull_request'` as in v2, but `!(event == 'push')` and `event ==
/// 'pull_request'` do not; `a && b` restricts when one side does, and `a || b` only when both do. A comparison with a
/// value that is not a literal, or another use of the event (`contains(...)`), is given the benefit of the doubt, as
/// in v2. v2 reads only the comparison the event is in, so `!(event == 'push')` and `event == 'push' || x` were
/// guards.
fn event_restricts(exprs: &[ExprNode]) -> bool {
    exprs.iter().any(|e| event_holds(e, true))
}

/// The expression is the event of the triggering run.
fn is_workflow_run_event(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    ok && chain == ["github", "event", "workflow_run", "event"]
}

/// The expression reads the event of the triggering run.
fn reads_workflow_run_event(n: &ExprNode) -> bool {
    let mut found = false;
    visit_expr_node(n, |c, _, entering| found |= entering && is_workflow_run_event(c));
    found
}

/// The expression, when its value is `value`, is only possible for a trusted event of the triggering run.
fn event_holds(n: &ExprNode, value: bool) -> bool {
    match n {
        ExprNode::NotOp { operand, .. } => event_holds(operand, !value),
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (event_holds(left, value), event_holds(right, value));
            if (*kind == LogicalOpKind::And) == value { l || r } else { l && r }
        }
        ExprNode::CompareOp { kind, left, right } if kind.is_equality_op() => {
            let equal = *kind == CompareOpKind::Eq;
            for (a, b) in [(left, right), (right, left)] {
                if let ExprNode::Bool { value: bv, .. } = b.as_ref() {
                    return event_holds(a, value == (equal == *bv)); // `x == false` is `!x`
                }
                if is_workflow_run_event(a) {
                    let ExprNode::String { value: lit, .. } = b.as_ref() else { return true };
                    let trusted = trusted_upstream_event(&go_to_lower(lit));
                    // the event is the literal, or is not it
                    return if value == equal { trusted } else { !trusted };
                }
            }
            reads_workflow_run_event(n)
        }
        _ => reads_workflow_run_event(n),
    }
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
pub fn is_association(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    ok && chain.len() == 4 && chain[3] == "author_association"
}

/// `associationHolds`: the expression, when its value is `value`, is only possible for a trusted association.
pub fn association_holds(n: &ExprNode, value: bool) -> bool {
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

/// The step may run in the background: `background: true`, or an expression that may be true. The job goes on with
/// the next step at once, so the step holds nothing back until a `wait` or `wait-all` step waits for it (see
/// [`background_done_before`]).
pub fn runs_in_background(s: &Step) -> bool {
    s.background.as_ref().is_some_and(|b| b.expression.is_some() || b.value)
}

/// The ID of a background step as `wait` and `cancel` name it, in lower case (step IDs do not depend on case).
/// `None` when it has no ID or one with an expression: only `wait-all` is then sure to wait for it.
fn background_id(s: &Step) -> Option<String> {
    s.id.as_ref().filter(|id| !id.contains_expression() && !id.value.is_empty()).map(|id| go_to_lower(&id.value))
}

/// The wait step waits for the background step with the ID: `wait-all`, or `wait` naming the ID. A name with an
/// expression is not known to be it.
fn wait_covers(w: &ExecWait, id: Option<&str>) -> bool {
    w.all
        || id
            .is_some_and(|id| w.names.iter().flatten().any(|n| !n.contains_expression() && go_to_lower(&n.value) == id))
}

/// The wait step runs whenever the job has not failed: it has no `if:`, or only `success()`, `always()`,
/// `!cancelled()` or `true`. A wait with another condition may be skipped (`if: ${{ false }}`), and then waits for
/// nothing.
fn wait_runs(s: &Step) -> bool {
    let Some(cond) = &s.if_ else { return true };
    if cond.contains_expression() && !cond.is_expression_assigned() {
        return false;
    }
    let (exprs, ok) = condition_exprs(Some(cond));
    if !ok || exprs.len() != 1 {
        return false;
    }
    match &exprs[0] {
        ExprNode::Bool { value, .. } => *value,
        ExprNode::FuncCall { callee, args, .. } => {
            args.is_empty() && (go_equal_fold(callee, "success") || go_equal_fold(callee, "always"))
        }
        ExprNode::NotOp { operand, .. } => {
            matches!(operand.as_ref(), ExprNode::FuncCall { callee, args, .. } if args.is_empty() && go_equal_fold(callee, "cancelled"))
        }
        _ => false,
    }
}

/// The cancel step may stop the background step with the ID: it names it, or its name has an expression.
fn cancel_may_stop(c: &ExecCancel, id: Option<&str>) -> bool {
    c.name.as_ref().is_some_and(|n| n.contains_expression() || id.is_some_and(|id| go_to_lower(&n.value) == id))
}

/// The step `steps[c]` has finished, and its result counts for the job, before the step `steps[j]` starts. A step that
/// does not run in the background (see [`runs_in_background`]) finishes before the next one starts. A background step
/// does so only when a `wait` or `wait-all` step between the two that runs (see [`wait_runs`]) waits for it, and no
/// `cancel` step before that wait
/// may stop it: the job then records its result, and a failure stops the steps that have the implicit `success()`
/// (`wait` in internal/runner/bg.go). The steps of a parallel group are left to the group: the group ends when all of
/// them are done, so this is true for them, and the callers judge the steps beside them.
pub fn background_done_before(steps: &[&Step], groups: &[usize], c: usize, j: usize) -> bool {
    if groups[c] != 0 || !runs_in_background(steps[c]) {
        return true;
    }
    let id = background_id(steps[c]);
    for (k, s) in steps.iter().enumerate().take(j).skip(c + 1) {
        match &s.exec {
            Some(Exec::Wait(w)) if groups[k] == 0 && wait_runs(s) && wait_covers(w, id.as_deref()) => return true,
            Some(Exec::Cancel(x)) if cancel_may_stop(x, id.as_deref()) => return false,
            _ => {}
        }
    }
    false
}

/// `permissionGateState`: which steps a permission check holds back. The steps of a parallel group run together: a
/// check in a group does not hold back its siblings, only what comes after the group. A check that runs in the
/// background holds back only the steps after a `wait` that waits for it (see [`background_done_before`]): call
/// [`PermissionGateState::pass`] with every step in order.
#[derive(Debug, Clone, Default)]
pub struct PermissionGateState {
    pub set: bool,
    group: usize,
    /// The IDs of the checks that run in the background and that no `wait` has waited for yet (see
    /// [`background_id`]).
    waiting: Vec<Option<String>>,
}

impl PermissionGateState {
    /// `see`: records the permission check `s`, a step of the group.
    pub fn see(&mut self, s: &Step, group: usize) {
        if group == 0 && runs_in_background(s) {
            self.waiting.push(background_id(s));
            return;
        }
        if group == 0 || !self.set {
            self.set = true;
            self.group = group;
        }
    }

    /// The job reaches the step `s`: a `wait` or `wait-all` makes the background checks it waits for hold, and a
    /// `cancel` that may stop one makes it hold nothing.
    pub fn pass(&mut self, s: &Step, group: usize) {
        match &s.exec {
            Some(Exec::Wait(w)) if group == 0 && wait_runs(s) => {
                let before = self.waiting.len();
                self.waiting.retain(|id| !wait_covers(w, id.as_deref()));
                if self.waiting.len() != before {
                    self.set = true;
                    self.group = 0;
                }
            }
            Some(Exec::Cancel(c)) => self.waiting.retain(|id| !cancel_may_stop(c, id.as_deref())),
            _ => {}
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

/// The JavaScript without its comments (`// ...` to the end of the line, `/* ... */`), each of which becomes a space.
/// The strings (`'...'`, `"..."`, `` `...` ``) are kept as they are, with what looks like a comment in them, and a
/// backslash keeps the character after it, so that the regular expression `/https?:\/\//` is no comment. Only a `//`
/// in a character class of a regular expression (`/[//]/`) is taken for a comment. v2 reads the comments too.
fn strip_js_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                out.extend_from_slice(&b[i..(i + 2).min(b.len())]);
                i += 2;
            }
            q @ (b'\'' | b'"' | b'`') => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != q && (q == b'`' || b[i] != b'\n') {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.extend_from_slice(&b[start..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                out.push(b' ');
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                out.push(b' ');
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
            // what the comments say is not done
            let script = strip_js_comments(action_input(e, "script").unwrap_or(""));
            if !RE_SCRIPT_CHECKS_USER.is_match(&script) {
                return false;
            }
            script.contains("throw ") || script.contains("setFailed") || exits_with_failure(&script)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_comments() {
        assert_eq!(strip_js_comments("a // b\nc /* d\ne */ f"), "a  \nc   f");
        assert_eq!(strip_js_comments("x = 'a // b' + \"/* c */\"; // d"), "x = 'a // b' + \"/* c */\";  ");
        assert_eq!(
            strip_js_comments("u = `http://x`; r = /https?:\\/\\//; throw e"),
            "u = `http://x`; r = /https?:\\/\\//; throw e"
        );
        assert_eq!(strip_js_comments("s = 'it\\'s // not'; t"), "s = 'it\\'s // not'; t");
    }
}
