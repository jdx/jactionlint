//! The port of rule_concurrency_deadlock.go. A reusable workflow runs inside the run of the workflow which calls it,
//! and the `github` context in it is the one of the caller: `github.workflow` is the name of the caller, `github.ref`
//! is its ref. So a group which the caller and the called workflow both write as
//! `${{ github.workflow }}-${{ github.ref }}` is one group. The caller holds it while it waits for the called
//! workflow, and the called workflow waits for it: GitHub detects the deadlock and cancels the run ("a deadlock for
//! concurrency group ... was detected", actionlint#538).
//!
//! The rule looks at the workflows of the repository that this workflow calls (`uses: ./.github/workflows/x.yaml`),
//! whose groups the linter puts in `Workflow::callee_groups` from the call graph, which [`groups_of_workflow`] fills.
//! A group is compared only when it is written with text and with the parts of the `github` context that have the
//! same value in the caller and in the called workflow (see `SAME_IN_CALLEE`). Whatever else it reads (`inputs`,
//! `matrix`, `github.job`, a function of another kind) is not compared, so an expression that is not known is silent.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{Concurrency, Workflow, go_space};
use jactionlint_workflow::graph::{GroupRef, NodeKind, WorkflowGroups, local_target};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::{placeholders, scan_exprs};

const ID: &str = "concurrency-deadlock";

/// `sameInCallee`: the properties of the github context which a called workflow sees with the value of the caller.
/// `github.job`, `github.action` and the other properties which belong to the job or the step that runs are not in
/// the list.
const SAME_IN_CALLEE: &[&str] = &[
    "workflow",
    "ref",
    "ref_name",
    "ref_type",
    "sha",
    "event_name",
    "event",
    "head_ref",
    "base_ref",
    "repository",
    "repository_owner",
    "run_id",
    "run_number",
    "run_attempt",
    "actor",
    "triggering_actor",
    "server_url",
    "ref_protected",
];

/// `sameInCalleeFuncs`: the functions which keep a group comparable.
const SAME_IN_CALLEE_FUNCS: &[&str] = &["format", "contains", "startswith", "endswith", "join"];

/// `groupOf`: the group in the form which is compared, `None` when the group is not known: it has an expression which
/// the caller and the called workflow may evaluate differently, or it does not parse.
fn group_of(c: Option<&Concurrency>, where_: &str) -> Option<GroupRef> {
    let c = c?;
    let s = c.group.as_ref()?;
    if c.expression.is_some() || placeholders(s).failed {
        return None;
    }
    let mut sb = String::new();
    let mut last = 0;
    for sp in scan_exprs(s) {
        sb += &go_to_lower(&s.value[last..sp.start]);
        let canon = canonical_expression(&sp.src, &sp.node)?;
        sb += &format!("${{{{{canon}}}}}");
        last = sp.end;
    }
    sb += &go_to_lower(&s.value[last..]);
    Some(GroupRef {
        norm: sb.trim_matches(go_space).to_string(),
        raw: s.value.clone(),
        line: s.pos.line,
        where_: where_.to_string(),
    })
}

/// `canonicalExpression`: the text of the expression without spaces and in lower case outside of strings, `None`
/// when the expression reads anything that is not the same in a caller and in the workflow it calls.
fn canonical_expression(src: &str, node: &ExprNode) -> Option<String> {
    let mut ok = true;
    let is_github = |n: &ExprNode| matches!(n, ExprNode::Variable { name, .. } if go_equal_fold(name, "github"));
    visit_expr_node(node, |n, _, entering| {
        if !entering || !ok {
            return;
        }
        match n {
            ExprNode::Variable { name, .. } => {
                if !go_equal_fold(name, "github") {
                    ok = false;
                }
            }
            // The first property of github.<property>
            ExprNode::ObjectDeref { receiver, property } => {
                if is_github(receiver) && !SAME_IN_CALLEE.contains(&go_to_lower(property).as_str()) {
                    ok = false;
                }
            }
            ExprNode::FuncCall { callee, .. } => {
                if !SAME_IN_CALLEE_FUNCS.contains(&go_to_lower(callee).as_str()) {
                    ok = false;
                }
            }
            ExprNode::ArrayDeref { .. } => ok = false,
            // github['ref'] is the same as github.ref, but it is not worth following
            ExprNode::IndexAccess { operand, .. } if is_github(operand) => ok = false,
            _ => {}
        }
    });
    if !ok {
        return None;
    }
    Some(canonical_text(src))
}

/// The text of [`canonical_expression`], byte for byte like Go: the bytes in strings are kept, white space outside of
/// them is dropped and any other byte is replaced by the lower case of the rune with its value (`string(c)`).
fn canonical_text(src: &str) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(src.len());
    let mut in_string = false;
    for &c in src.as_bytes() {
        if c == b'\'' {
            in_string = !in_string;
            out.push(c);
        } else if in_string {
            out.push(c);
        } else if !matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            let mut buf = [0u8; 4];
            for l in char::from(c).to_lowercase() {
                out.extend_from_slice(l.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    // Only compared with other groups, never shown: an invalid sequence does not matter
    String::from_utf8_lossy(&out).into_owned()
}

/// `groupsOfWorkflow`: the groups of a workflow which can be compared, for the call graph
/// ([`CallGraph::with_groups`](jactionlint_workflow::graph::CallGraph::with_groups)).
pub fn groups_of_workflow(w: &Workflow) -> Option<WorkflowGroups> {
    let mut g = WorkflowGroups { top: group_of(w.concurrency.as_ref(), "workflow"), jobs: Vec::new() };
    if let Some(jobs) = &w.jobs {
        let mut ids: Vec<&String> = jobs.keys().collect();
        ids.sort();
        for id in ids {
            let j = &jobs[id];
            if let Some(r) = group_of(j.concurrency.as_ref(), &format!("job {}", go_quote(&j.id.value))) {
                g.jobs.push(r);
            }
        }
    }
    if g.top.is_none() && g.jobs.is_empty() {
        return None;
    }
    Some(g)
}

/// `RuleConcurrencyDeadlock`: reports the group of a workflow which a workflow that it calls has too.
pub struct RuleConcurrencyDeadlock {
    base: RuleBase,
}

impl RuleConcurrencyDeadlock {
    pub fn new() -> RuleConcurrencyDeadlock {
        RuleConcurrencyDeadlock {
            base: RuleBase::new(
                ID,
                "Checks for a concurrency group which a workflow and the reusable workflow it calls share",
            ),
        }
    }
}

impl Default for RuleConcurrencyDeadlock {
    fn default() -> RuleConcurrencyDeadlock {
        RuleConcurrencyDeadlock::new()
    }
}

impl Pass for RuleConcurrencyDeadlock {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let Some(callee_groups) = n.callee_groups.as_ref().filter(|g| !g.is_empty()) else { return Ok(()) };
        if n.action.is_some() {
            return Ok(());
        }
        let Some(top) = group_of(n.concurrency.as_ref(), "workflow") else { return Ok(()) };
        let group_pos = n.concurrency.as_ref().and_then(|c| c.group.as_ref()).map(|g| g.pos);
        let Some(group_pos) = group_pos.filter(|p| p.line != 0) else { return Ok(()) };
        let Some(jobs) = &n.jobs else { return Ok(()) };
        let mut ids: Vec<&String> = jobs.keys().collect();
        ids.sort();
        for id in ids {
            let j = &jobs[id];
            let Some(uses) = j.workflow_call.as_ref().and_then(|c| c.uses.as_ref()) else { continue };
            let Some(target) = local_target(&uses.value) else { continue };
            if target.kind != NodeKind::Workflow {
                continue;
            }
            let Some(callee) = callee_groups.get(&target.path) else { continue };
            if let Some(g) = callee.top.iter().chain(&callee.jobs).find(|g| g.norm == top.norm) {
                self.base.report_id(
                    ID,
                    group_pos,
                    format!(
                        "the concurrency group {} is the same as the group of the {} of {} (line {}), which job {} calls. the called workflow runs inside this one with its `github` context, so both groups are one: this run holds the group while it waits for the called workflow, which waits for the group. GitHub detects the deadlock and cancels the run. give one of the groups a part of its own, for example a suffix such as \"-caller\"",
                        go_quote(&top.raw),
                        g.where_,
                        target.path,
                        g.line,
                        go_quote(&j.id.value),
                    ),
                );
            }
        }
        Ok(())
    }
}

impl Rule for RuleConcurrencyDeadlock {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleConcurrencyDeadlock::new())],
};

#[cfg(test)]
mod tests;
