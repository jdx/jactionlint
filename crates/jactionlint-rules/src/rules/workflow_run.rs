//! The port of rule_workflow_run.go: the workflow names at `workflows:` of a `workflow_run` event.

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Event, Workflow};

use super::untrusted::rule_enabled;
use super::untrusted::siblings::SiblingWorkflows;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `RuleWorkflowRun`: the workflow names specified at `workflows:` of a `workflow_run` event must be the names of
/// workflows existing in the same repository.
pub struct RuleWorkflowRun {
    base: RuleBase,
    /// The workflows of the project; the rule does nothing without a project.
    siblings: SiblingWorkflows,
}

impl RuleWorkflowRun {
    /// `NewRuleWorkflowRun`: the root of the project can be `None`. In the case, this rule does nothing.
    pub fn new(project_root: Option<&str>) -> RuleWorkflowRun {
        RuleWorkflowRun {
            base: RuleBase::new(
                "workflow-run",
                "Checks workflow names at \"workflows:\" of \"workflow_run\" event exist in the repository",
            ),
            siblings: SiblingWorkflows::new(project_root),
        }
    }
}

impl Pass for RuleWorkflowRun {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if self.siblings.root().is_none() || !rule_enabled(self.base.config(), "workflow-run-names") {
            return Ok(());
        }
        for e in n.on.iter().flatten() {
            let Event::Webhook(w) = e else { continue };
            if w.hook.value != "workflow_run" {
                continue;
            }
            for name in w.workflows.iter().flatten() {
                if name.value.is_empty()
                    || name.contains_expression()
                    || name.value.contains(['*', '?', '[', ']', '!', '+'])
                {
                    continue; // Dynamic or glob pattern
                }
                let Some(names) = self.siblings.names() else { return Ok(()) };
                if names.contains(&go_to_lower(&name.value)) {
                    continue;
                }
                let msg = format!(
                    "workflow {} specified at \"workflows\" of \"workflow_run\" event is not found in the repository. a workflow is specified by its \"name:\" or its file path when it has no name",
                    go_quote(&name.value)
                );
                match name.end_pos() {
                    // the whole name, quotes included
                    Some(end) => self.base.report_range("workflow-run-names", name.pos, end, msg),
                    None => self.base.report_id("workflow-run-names", name.pos, msg),
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleWorkflowRun {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "workflow-run",
    ids: &["workflow-run-names"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| vec![Box::new(RuleWorkflowRun::new(env.project_root))],
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pass::Visitor;

    #[test]
    fn no_project() {
        // TestRuleWorkflowRunNoProject: without a repository there is nothing to look the names up in
        let (w, errs) = jactionlint_workflow::parse(
            "on:\n  workflow_run:\n    workflows: [x]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleWorkflowRun::new(None);
        r.base.set_config(Arc::new(jactionlint_config::Config::default()));
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        assert!(r.base.errs().is_empty(), "{:?}", r.base.errs());
    }
}
