//! The port of rule_overprovisioned_secrets.go: an expression which uses the whole `secrets` context, such as
//! `toJSON(secrets)`, instead of single secrets.

use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::Workflow;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::sites::{is_context_variable, workflow_exprs};

const ID: &str = "overprovisioned-secrets";

/// `RuleOverprovisionedSecrets`.
pub struct RuleOverprovisionedSecrets {
    base: RuleBase,
}

impl Default for RuleOverprovisionedSecrets {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleOverprovisionedSecrets {
    pub fn new() -> RuleOverprovisionedSecrets {
        RuleOverprovisionedSecrets {
            base: RuleBase::new(ID, "Checks for expressions which use the whole \"secrets\" context"),
        }
    }
}

impl Pass for RuleOverprovisionedSecrets {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let base = &mut self.base;
        workflow_exprs(n, &mut |_, o| {
            visit_expr_node(&o.root, |node, parent, entering| {
                if !entering || !is_context_variable(node, "secrets") {
                    return;
                }
                match parent {
                    Some(ExprNode::ObjectDeref { .. }) => return, // secrets.NAME
                    Some(ExprNode::IndexAccess { operand, index }) if std::ptr::eq(&**operand, node) => {
                        if matches!(**index, ExprNode::String { .. }) {
                            return; // secrets['NAME']
                        }
                        base.report_id(ID, o.pos_of(node), "secrets are looked up by a computed name, which exposes the whole \"secrets\" context to the runner. reference each secret by its name, e.g. \"secrets.NAME\"");
                        return;
                    }
                    _ => {}
                }
                base.report_id(ID, o.pos_of(node), "the whole \"secrets\" context is used, which exposes every secret to the runner even if only one is needed. reference each secret by its name, e.g. \"secrets.NAME\"");
            });
        });
        Ok(())
    }
}

impl Rule for RuleOverprovisionedSecrets {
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
        if !config_or_default(env.config.as_deref()).rule_enabled(ID) {
            return Vec::new();
        }
        vec![Box::new(RuleOverprovisionedSecrets::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{lint, rule_config, with_id};

    /// `TestOverprovisionedSecrets`.
    #[test]
    fn overprovisioned() {
        for (expr, want) in [
            ("toJSON(secrets)", 1),
            ("toJson(SECRETS)", 1),
            ("secrets[matrix.name]", 1),
            ("secrets.*", 1),
            ("format('{0}', secrets)", 1),
            ("secrets", 1),
            ("secrets.A", 0),
            ("secrets['A']", 0),
            ("secrets.A || secrets.B", 0),
            ("toJSON(env)", 0),
            ("toJSON(secrets) && toJSON(secrets)", 2),
        ] {
            let src = format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        name: [a]\n    steps:\n      - run: echo\n        env:\n          X: ${{{{ {expr} }}}}\n"
            );
            assert_eq!(with_id(lint(&[&FACTORY], Some(rule_config(&[ID])), &src), ID).len(), want, "{expr}");
        }
    }
}
