//! The port of rule_dependabot_execution.go: the updates of a Dependabot configuration do not allow the package
//! managers to run code of the dependencies.
//! <https://docs.github.com/en/code-security/dependabot/working-with-dependabot/dependabot-options-reference#insecure-external-code-execution-->
//!
//! TODO(step 11): the unsafe fix which sets the value to "deny" (`replaceScalar` of dependabot_fix.go), or the NoFix
//! of a value which is not written in a way the fix can edit exactly.

use jactionlint_dependabot::DependabotUpdate;

use crate::dependabot::{DependabotPass, DependabotRule, DependabotRuleFactory};
use crate::pass::VisitResult;
use crate::rule::RuleBase;
use crate::support::helpers::rule_enabled;

/// The rule ID.
pub const ID: &str = "dependabot-execution";

/// `RuleDependabotExecution`.
pub struct RuleDependabotExecution {
    base: RuleBase,
}

impl RuleDependabotExecution {
    /// `NewRuleDependabotExecution`.
    pub fn new() -> RuleDependabotExecution {
        RuleDependabotExecution {
            base: RuleBase::new(
                ID,
                "Checks that updates of dependabot.yml do not set insecure-external-code-execution to allow",
            ),
        }
    }
}

impl Default for RuleDependabotExecution {
    fn default() -> RuleDependabotExecution {
        RuleDependabotExecution::new()
    }
}

impl DependabotPass for RuleDependabotExecution {
    fn visit_dependabot_update(&mut self, u: &DependabotUpdate) -> VisitResult {
        let Some(v) = &u.insecure_external_code_execution else { return Ok(()) };
        if v.value != "allow" {
            return Ok(());
        }
        self.base.report_id(
            ID,
            v.pos,
            "\"insecure-external-code-execution: allow\" lets Dependabot run code from the dependencies it updates, which can expose the credentials Dependabot uses. remove it or set it to \"deny\"",
        );
        Ok(())
    }
}

impl DependabotRule for RuleDependabotExecution {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

pub static FACTORY: DependabotRuleFactory = DependabotRuleFactory {
    name: ID,
    ids: &[ID],
    new: |ctx| {
        if !rule_enabled(ctx.config.as_deref(), ID) {
            return None;
        }
        Some(Box::new(RuleDependabotExecution::new()))
    },
};
