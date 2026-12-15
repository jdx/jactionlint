//! The port of rule_unredacted_secrets.go: secrets which are parsed as structured data with fromJSON(), e.g.
//! `fromJSON(secrets.CREDENTIALS).password`. The runner redacts the exact value of a secret from the logs, but not
//! the fields which are extracted from it.
//! <https://docs.github.com/en/actions/security-for-github-actions/security-guides/using-secrets-in-github-actions#redacting-secrets>
//!
//! With the option pedantic, the rule also follows the values that a `run:` script cuts from a secret (the module
//! `shell`, rule_unredacted_secrets_shell.go).

mod shell;

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{Job, Step, Workflow};

use super::github_env::rule_enabled;
use super::taint::go_to_upper;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::run_context::RunContext;
use crate::support::sites::{secret_name_of, workflow_exprs};

/// `RuleUnredactedSecrets`.
pub struct RuleUnredactedSecrets {
    base: RuleBase,
    ctx: RunContext,
}

impl RuleUnredactedSecrets {
    pub fn new() -> RuleUnredactedSecrets {
        RuleUnredactedSecrets {
            base: RuleBase::new("unredacted-secrets", "Checks for secrets which are parsed as JSON"),
            ctx: RunContext::default(),
        }
    }
}

impl Default for RuleUnredactedSecrets {
    fn default() -> RuleUnredactedSecrets {
        RuleUnredactedSecrets::new()
    }
}

fn is_from_json(n: &ExprNode) -> bool {
    matches!(n, ExprNode::FuncCall { callee, .. } if go_equal_fold(callee, "fromjson"))
}

/// `firstSecretIn`: the name of the first secret referenced in the expression. A nested fromJSON() call is not looked
/// into, since it is reported for its own secret.
fn first_secret_in(root: &ExprNode) -> Option<String> {
    let mut name = None;
    let mut nested = 0;
    visit_expr_node(root, |node, _, entering| {
        if is_from_json(node) {
            if entering {
                nested += 1;
            } else {
                nested -= 1;
            }
            return;
        }
        if name.is_some() || !entering || nested > 0 {
            return;
        }
        if let Some(s) = secret_name_of(node) {
            name = Some(go_to_upper(s));
        }
    });
    name
}

impl Pass for RuleUnredactedSecrets {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        let base = &mut self.base;
        workflow_exprs(n, &mut |_, o| {
            visit_expr_node(&o.root, |node, _, entering| {
                if !entering {
                    return;
                }
                let ExprNode::FuncCall { callee, args, .. } = node else { return };
                if !go_equal_fold(callee, "fromjson") || args.len() != 1 {
                    return;
                }
                let Some(name) = first_secret_in(&args[0]) else { return };
                base.report_id(
                    "unredacted-secrets",
                    o.pos_of(node),
                    format!(
                        "secret {} is parsed with fromJSON(), and the runner does not redact the fields of a parsed secret from the logs. store each field in its own secret and reference it by name",
                        go_quote(&name)
                    ),
                );
            });
        });
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        shell::visit_step(&mut self.base, &self.ctx, n);
        Ok(())
    }
}

impl Rule for RuleUnredactedSecrets {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unredacted-secrets",
    ids: &["unredacted-secrets"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "unredacted-secrets") {
            return vec![];
        }
        vec![Box::new(RuleUnredactedSecrets::new())]
    },
};

#[cfg(test)]
mod tests;
