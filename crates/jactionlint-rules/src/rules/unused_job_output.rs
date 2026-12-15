//! The port of rule_unused_job_output.go: job outputs that nothing reads: no job reads them through the needs
//! context and no output of a reusable workflow uses them through the jobs context.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Workflow;

use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::{job_ids_in_order, workflow_refs};

const ID: &str = "unused-job-output";

/// `RuleUnusedJobOutput`.
pub struct RuleUnusedJobOutput {
    base: RuleBase,
}

impl RuleUnusedJobOutput {
    pub fn new() -> RuleUnusedJobOutput {
        RuleUnusedJobOutput {
            base: RuleBase::new(
                ID,
                "Checks that every output of a job is read by another job or by a workflow_call output",
            ),
        }
    }
}

impl Default for RuleUnusedJobOutput {
    fn default() -> RuleUnusedJobOutput {
        RuleUnusedJobOutput::new()
    }
}

impl Pass for RuleUnusedJobOutput {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        let Some(jobs) = &n.jobs else { return Ok(()) };
        if !jobs.values().any(|j| j.outputs.as_ref().is_some_and(|o| !o.is_empty())) {
            return Ok(());
        }
        let rs = workflow_refs(n);
        if rs.unknown {
            return Ok(()); // a reference may be in the expression that does not parse
        }
        let callable = n.find_workflow_call_event().is_some();
        for id in job_ids_in_order(n) {
            let j = &jobs[&id];
            let Some(outputs) = &j.outputs else { continue };
            let mut names: Vec<&String> = outputs.keys().collect();
            names.sort();
            for name in names {
                let o = &outputs[name];
                if rs.reads(&["needs", &id, "outputs", name]) || rs.reads(&["jobs", &id, "outputs", name]) {
                    continue;
                }
                let mut where_ = format!("no other job reads \"needs.{id}.outputs.{name}\"");
                if callable {
                    where_ += " and no output of the workflow uses it";
                }
                self.base.report_id(
                    ID,
                    o.name.pos,
                    format!(
                        "output {} of job {} is never used: {where_}. remove it",
                        go_quote(&o.name.value),
                        go_quote(&j.id.value)
                    ),
                );
            }
        }
        Ok(())
    }
}

impl Rule for RuleUnusedJobOutput {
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
    new: |_env| vec![Box::new(RuleUnusedJobOutput::new())],
};

#[cfg(test)]
mod tests;
