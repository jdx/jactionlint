//! The port of rule_credentials.go: passwords of container registries written in the workflow.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Container, Job};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `RuleCredentials`: checks the credentials of the containers of a job.
pub struct RuleCredentials {
    base: RuleBase,
}

impl RuleCredentials {
    pub fn new() -> RuleCredentials {
        RuleCredentials { base: RuleBase::new("credentials", "Checks for credentials in \"services:\" configuration") }
    }

    fn check_container(&mut self, where_: &str, n: &Container) {
        let Some(p) = n.credentials.as_ref().and_then(|c| c.password.as_ref()) else { return };
        if !p.is_expression_assigned() {
            self.base.report_id(
                "hardcoded-container-credentials",
                p.pos,
                format!(
                    "\"password\" section in {where_} should be specified via secrets. do not put password value directly"
                ),
            );
        }
    }
}

impl Default for RuleCredentials {
    fn default() -> RuleCredentials {
        RuleCredentials::new()
    }
}

impl Pass for RuleCredentials {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(c) = &n.container {
            self.check_container("\"container\" section", c);
        }
        if let Some(s) = &n.services {
            for s in s.value.iter().flat_map(|m| m.values()) {
                self.check_container(&format!("{} service", go_quote(&s.name.value)), &s.container);
            }
        }
        Ok(())
    }
}

impl Rule for RuleCredentials {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "credentials",
    ids: &["hardcoded-container-credentials"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleCredentials::new())],
};
