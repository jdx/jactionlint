//! The port of rule_gate_job_skipped_on_failure.go: jobs that read the result of the jobs they need but are skipped
//! by GitHub when one of them fails, so the check never sees a failure.

use std::collections::HashMap;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode};
use jactionlint_workflow::ast::{Job, Workflow};

use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::{
    ExprRef, RefParent, calls_status_function, collect_expr_refs, condition_exprs, job_refs, ref_covers,
};

const ID: &str = "gate-job-skipped-on-failure";

/// `RuleGateJobSkippedOnFailure`.
pub struct RuleGateJobSkippedOnFailure {
    base: RuleBase,
    /// Whether each job (by its lower-case ID) has a `continue-on-error` which may be true.
    continue_on_error: HashMap<String, bool>,
}

impl RuleGateJobSkippedOnFailure {
    pub fn new() -> RuleGateJobSkippedOnFailure {
        RuleGateJobSkippedOnFailure {
            base: RuleBase::new(
                ID,
                "Checks that a job which reads the result of the jobs it needs runs when they fail",
            ),
            continue_on_error: HashMap::new(),
        }
    }
}

impl Default for RuleGateJobSkippedOnFailure {
    fn default() -> RuleGateJobSkippedOnFailure {
        RuleGateJobSkippedOnFailure::new()
    }
}

/// `firstResultRead`: the first reference to the result of a needed job that expects to see a failure, `None` if
/// there is none. In a job condition (`in_condition`) a comparison that selects the jobs which went well is not one.
fn first_result_read(refs: &[ExprRef], in_condition: bool) -> Option<String> {
    refs.iter()
        .filter(|r| ref_covers(&r.chain, &["needs", "*", "result"]) || ref_covers(&r.chain, &["needs", "*", "outcome"]))
        .find(|r| !(is_success_comparison(r) || in_condition && selects_good_result(r)))
        .map(ExprRef::to_string)
}

/// The kind of the comparison the reference is an operand of and the string literal it is compared with, when the
/// reference is not negated.
fn compared_string(r: &ExprRef) -> Option<(CompareOpKind, &str)> {
    let Some(RefParent::Compare { kind, other }) = &r.parent else { return None };
    if r.negated {
        return None;
    }
    let ExprNode::String { value, .. } = other else { return None };
    Some((*kind, value))
}

/// `selectsGoodResult`: the reference is compared with == to "success" or "skipped", or with != to "skipped",
/// "failure" or "cancelled": the comparisons of a job that runs after its needs went well.
fn selects_good_result(r: &ExprRef) -> bool {
    let Some((kind, s)) = compared_string(r) else { return false };
    if !kind.is_equality_op() {
        return false;
    }
    let v = go_to_lower(s);
    if kind == CompareOpKind::Eq {
        return v == "success" || v == "skipped";
    }
    v == "skipped" || v == "failure" || v == "cancelled"
}

/// `isSuccessComparison`: the reference is only compared with 'success' with ==. Such a check is redundant in a job
/// that is skipped unless its needs succeeded, but it does not expect to see a failure.
fn is_success_comparison(r: &ExprRef) -> bool {
    compared_string(r).is_some_and(|(kind, s)| kind == CompareOpKind::Eq && go_equal_fold(s, "success"))
}

impl Pass for RuleGateJobSkippedOnFailure {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.continue_on_error = n
            .jobs
            .iter()
            .flat_map(|m| m.iter())
            .map(|(id, j)| {
                (id.clone(), j.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value))
            })
            .collect();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let needs = n.needs.as_deref().unwrap_or_default();
        if needs.is_empty() || !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        let (cond, ok) = condition_exprs(n.if_.as_ref());
        if !ok || calls_status_function(&cond, false) {
            return Ok(());
        }
        // A job that needs a job with continue-on-error may see a failure as a success or the other way round. Do not
        // judge those.
        if needs.iter().any(|need| self.continue_on_error.get(&go_to_lower(&need.value)).copied().unwrap_or(false)) {
            return Ok(());
        }

        if job_refs(n).unknown {
            return Ok(());
        }
        // A gate reports what happened to the jobs it needs, so it reads their results in its steps or in the values
        // it passes on. A job that only tests the results in its own "if:" is a job that runs when they went well (a
        // publish or a cleanup that needs `result == 'success' || result == 'skipped'`): GitHub skipping it on a
        // failure is what its author wants, so only a condition that expects a failure or a cancellation is a gate.
        let mut body = n.clone();
        body.if_ = None;
        let mut read = first_result_read(&job_refs(&body).refs, false);
        if read.is_none() && n.if_.is_some() {
            let mut if_refs = Vec::new();
            for e in &cond {
                collect_expr_refs(e, None, &mut if_refs);
            }
            read = first_result_read(&if_refs, true);
        }
        let Some(read) = read else { return Ok(()) };
        let pos = match &n.if_ {
            Some(c) if c.pos.line != 0 => c.pos,
            _ => n.pos,
        };
        let msg = if n.if_.is_some() {
            format!(
                "job {} reads {} but its \"if\" has no status check function, so GitHub skips the job when a job it needs fails or is skipped, and a skipped job counts as passing for a required check. add \"!cancelled()\" or \"always()\" to the condition",
                go_quote(&n.id.value),
                go_quote(&read),
            )
        } else {
            format!(
                "job {} reads {} but has no \"if\" with a status check function, so GitHub skips the job when a job it needs fails or is skipped, and a skipped job counts as passing for a required check. add \"if: ${{{{ !cancelled() }}}}\" (or \"always()\") to the job",
                go_quote(&n.id.value),
                go_quote(&read),
            )
        };
        self.base.report_id(ID, pos, msg);
        Ok(())
    }
}

impl Rule for RuleGateJobSkippedOnFailure {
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
    new: |_env| vec![Box::new(RuleGateJobSkippedOnFailure::new())],
};

#[cfg(test)]
mod tests;
