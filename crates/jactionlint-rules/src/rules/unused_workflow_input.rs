//! The port of rule_unused_workflow_input.go: inputs of workflow_dispatch and workflow_call that the workflow never
//! reads.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Event, Workflow};

use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::workflow_refs;
use crate::support::walk::walk_workflow_strings;

const ID: &str = "unused-workflow-input";

/// `RuleUnusedWorkflowInput`.
pub struct RuleUnusedWorkflowInput {
    base: RuleBase,
}

impl RuleUnusedWorkflowInput {
    pub fn new() -> RuleUnusedWorkflowInput {
        RuleUnusedWorkflowInput {
            base: RuleBase::new(ID, "Checks that every input of workflow_dispatch and workflow_call is used"),
        }
    }
}

impl Default for RuleUnusedWorkflowInput {
    fn default() -> RuleUnusedWorkflowInput {
        RuleUnusedWorkflowInput::new()
    }
}

impl Pass for RuleUnusedWorkflowInput {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        let (mut dispatch, mut call) = (None, None);
        for e in n.on.iter().flatten() {
            match e {
                Event::WorkflowDispatch(e) => dispatch = Some(e),
                Event::WorkflowCall(e) => call = Some(e),
                _ => {}
            }
        }
        let dispatch_inputs = dispatch.and_then(|d| d.inputs.as_ref()).filter(|i| !i.is_empty());
        let call_inputs = call.and_then(|c| c.inputs.as_ref()).filter(|i| !i.is_empty());
        if dispatch_inputs.is_none() && call_inputs.is_none() {
            return Ok(());
        }
        let rs = workflow_refs(n);
        if rs.unknown {
            return Ok(());
        }
        // A script can read the inputs of a manual run from the event payload: a file for a shell script, and
        // context.payload.inputs for actions/github-script
        let mut reads_payload = false;
        walk_workflow_strings(n, &mut |s| {
            if s.value.contains("GITHUB_EVENT_PATH") || s.value.contains("payload.inputs") {
                reads_payload = true;
            }
        });

        if let Some(inputs) = dispatch_inputs
            && !reads_payload
        {
            let mut names: Vec<&String> = inputs.keys().collect();
            names.sort();
            for name in names {
                let input = &inputs[name];
                if rs.reads(&["inputs", name]) || rs.reads(&["github", "event", "inputs", name]) {
                    continue;
                }
                self.base.report_id(
                    ID,
                    input.name.pos,
                    format!(
                        "input {} of \"workflow_dispatch\" is never used: no expression reads \"inputs.{name}\". remove it or use it",
                        go_quote(&input.name.value)
                    ),
                );
            }
        }
        for input in call_inputs.into_iter().flatten() {
            if rs.reads(&["inputs", &input.id]) {
                continue;
            }
            self.base.report_id(
                ID,
                input.name.pos,
                format!(
                    "input {} of \"workflow_call\" is never used: no expression reads \"inputs.{}\". remove it from the workflow and from the callers, or use it",
                    go_quote(&input.name.value),
                    input.id
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleUnusedWorkflowInput {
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
    new: |_env| vec![Box::new(RuleUnusedWorkflowInput::new())],
};

#[cfg(test)]
mod tests;
