//! The port of rule_unused_workflow_secret.go: secrets that a reusable workflow declares in
//! "on.workflow_call.secrets" and never reads, the sibling of unused-workflow-input. Every caller has to pass a
//! required secret, and an optional one is passed for nothing, so an unused one hands a credential to a workflow that
//! does not need it.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Event, Workflow};

use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::workflow_refs;

const ID: &str = "unused-workflow-secret";

/// `RuleUnusedWorkflowSecret`.
pub struct RuleUnusedWorkflowSecret {
    base: RuleBase,
}

impl RuleUnusedWorkflowSecret {
    pub fn new() -> RuleUnusedWorkflowSecret {
        RuleUnusedWorkflowSecret { base: RuleBase::new(ID, "Checks that every secret of workflow_call is used") }
    }
}

impl Default for RuleUnusedWorkflowSecret {
    fn default() -> RuleUnusedWorkflowSecret {
        RuleUnusedWorkflowSecret::new()
    }
}

impl Pass for RuleUnusedWorkflowSecret {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        let call = n.on.iter().flatten().rev().find_map(|e| match e {
            Event::WorkflowCall(c) => Some(c),
            _ => None,
        });
        let Some(secrets) = call.and_then(|c| c.secrets.as_ref()).filter(|s| !s.is_empty()) else { return Ok(()) };
        // "secrets: inherit" of a job which calls another workflow passes every secret on
        if n.jobs.iter().flat_map(|m| m.values()).any(|j| j.workflow_call.as_ref().is_some_and(|c| c.inherit_secrets)) {
            return Ok(());
        }
        let rs = workflow_refs(n);
        if rs.unknown {
            return Ok(());
        }
        let mut names: Vec<&String> = secrets.keys().collect();
        names.sort();
        for name in names {
            let s = &secrets[name];
            if rs.reads(&["secrets", name]) {
                continue;
            }
            self.base.report_id(
                ID,
                s.name.pos,
                format!(
                    "secret {} of \"workflow_call\" is never used: no expression reads \"secrets.{name}\". remove it from the workflow and from the callers, so that nothing passes a credential which is not needed, or use it",
                    go_quote(&s.name.value)
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleUnusedWorkflowSecret {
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
    new: |_env| vec![Box::new(RuleUnusedWorkflowSecret::new())],
};

#[cfg(test)]
mod tests;
