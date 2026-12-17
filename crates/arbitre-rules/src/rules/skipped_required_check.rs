//! The policy rule `skipped-required-check`: a job that reports a check declared in "required-checks" whose `if:`
//! provably skips it for one of the events the check is required for. GitHub treats a skipped job as passing, so the
//! change merges without the validation running.

use std::sync::Arc;

use arbitre_config::required::RequiredCheck;
use arbitre_workflow::ast::Workflow;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::required_checks::{CheckWorkflowFiles, skipped_required_check, with_linted};
use crate::rules::unreachable_required_check::declared_at;

/// The ID of the rule.
pub const ID: &str = "skipped-required-check";

/// The rule `skipped-required-check`.
pub struct RuleSkippedRequiredCheck {
    base: RuleBase,
    checks: Vec<RequiredCheck>,
    workflows: Arc<CheckWorkflowFiles>,
    rel: String,
    root: String,
}

impl Pass for RuleSkippedRequiredCheck {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let ws = with_linted(&self.workflows, [(self.rel.clone(), n)]);
        for rc in &self.checks {
            for p in skipped_required_check(&ws, rc, &declared_at(&self.root, rc)) {
                if p.file == self.rel {
                    self.base.report_id(ID, p.pos, p.msg);
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleSkippedRequiredCheck {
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
    new: |env| {
        let Some(cfg) = env.config.clone() else { return Vec::new() };
        if cfg.required_checks.is_empty() || !cfg.rule_enabled(ID) {
            return Vec::new();
        }
        let (Some(root), Some(workflows)) = (env.project_root, env.check_workflows.clone()) else {
            return Vec::new();
        };
        if env.check_rel.is_empty() {
            return Vec::new();
        }
        vec![Box::new(RuleSkippedRequiredCheck {
            base: RuleBase::new(
                ID,
                "Checks that a job which reports a required check is not skipped for the events it is required for",
            ),
            checks: cfg.required_checks.clone(),
            workflows,
            rel: env.check_rel.clone(),
            root: root.to_string(),
        })]
    },
};
