//! The port of rule_dependabot_execution.go: the updates of a Dependabot configuration do not allow the package
//! managers to run code of the dependencies.
//! <https://docs.github.com/en/code-security/dependabot/working-with-dependabot/dependabot-options-reference#insecure-external-code-execution-->

use jactionlint_core::{Fix, NoFix, NoFixCode};
use jactionlint_dependabot::DependabotUpdate;

use crate::dependabot::source::DependabotSource;
use crate::dependabot::{DependabotPass, DependabotRule, DependabotRuleFactory};
use crate::pass::VisitResult;
use crate::rule::RuleBase;
use crate::support::helpers::rule_enabled;

/// The rule ID.
pub const ID: &str = "dependabot-execution";

/// `RuleDependabotExecution`.
pub struct RuleDependabotExecution {
    base: RuleBase,
    /// The content of the file, which the fix edits. `None` when it is not known.
    src: Option<DependabotSource>,
}

impl RuleDependabotExecution {
    /// `NewRuleDependabotExecution`. `src` is the content of the file, which is used to build the automatic fix.
    pub fn new(src: Option<&[u8]>) -> RuleDependabotExecution {
        RuleDependabotExecution {
            base: RuleBase::new(
                ID,
                "Checks that updates of dependabot.yml do not set insecure-external-code-execution to allow",
            ),
            src: src.map(DependabotSource::new),
        }
    }
}

impl Default for RuleDependabotExecution {
    fn default() -> RuleDependabotExecution {
        RuleDependabotExecution::new(None)
    }
}

impl DependabotPass for RuleDependabotExecution {
    fn visit_dependabot_update(&mut self, u: &DependabotUpdate) -> VisitResult {
        let Some(v) = &u.insecure_external_code_execution else { return Ok(()) };
        if v.value != "allow" {
            return Ok(());
        }
        let msg = "\"insecure-external-code-execution: allow\" lets Dependabot run code from the dependencies it updates, which can expose the credentials Dependabot uses. remove it or set it to \"deny\"";
        if let Some(edit) = self.src.as_ref().and_then(|s| s.replace_scalar(v.pos, &v.value, v.quoted, "deny")) {
            // Dependabot may fail to update dependencies which need the code to be executed
            let fix = Fix {
                description: "Set insecure-external-code-execution to deny".to_string(),
                unsafe_: true,
                edits: vec![edit],
            };
            self.base.report_with_fix(ID, v.pos, msg, Some(fix));
            return Ok(());
        }
        self.base.report_id(ID, v.pos, msg);
        self.base.no_fix_last(NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the value is not written in a way the fix can edit exactly, set it to \"deny\" by hand"
                .to_string(),
            option: String::new(),
        });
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
        Some(Box::new(RuleDependabotExecution::new(Some(ctx.src))))
    },
};
