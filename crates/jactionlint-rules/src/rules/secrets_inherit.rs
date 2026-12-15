//! The port of rule_secrets_inherit.go: a reusable workflow called with "secrets: inherit", which passes every secret
//! of the caller to it.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Job;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;

const ID: &str = "secrets-inherit";

/// `RuleSecretsInherit`.
pub struct RuleSecretsInherit {
    base: RuleBase,
}

impl Default for RuleSecretsInherit {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleSecretsInherit {
    pub fn new() -> RuleSecretsInherit {
        RuleSecretsInherit {
            base: RuleBase::new(ID, "Checks that reusable workflows are not called with \"secrets: inherit\""),
        }
    }
}

impl Pass for RuleSecretsInherit {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(c) = &n.workflow_call else { return Ok(()) };
        if !c.inherit_secrets {
            return Ok(());
        }
        let mut pos = c.inherit_secrets_pos;
        let mut callee = "";
        if let Some(u) = &c.uses {
            callee = &u.value;
            pos = Some(u.pos); // Where the workflow which receives the secrets is named
        }
        let msg = format!(
            "\"secrets: inherit\" passes every secret of this workflow to the reusable workflow {}. list only the secrets it needs in a \"secrets:\" mapping, e.g. \"NAME: ${{{{ secrets.NAME }}}}\"",
            go_quote(callee)
        );
        self.base.report_id(ID, pos.unwrap_or(n.pos), msg);
        Ok(())
    }
}

impl Rule for RuleSecretsInherit {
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
        vec![Box::new(RuleSecretsInherit::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{lines, lint, rule_config};

    /// `TestSecretsInheritAnchor`.
    #[test]
    fn anchor() {
        let src = "on: push\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n    secrets: inherit\n  b:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n    secrets:\n      x: ${{ secrets.X }}\n";
        let errs = lint(&[&FACTORY], Some(rule_config(&[ID])), src);
        assert_eq!(lines(&errs, ID), [4]);
        assert!(errs[0].fix.is_none());
        assert_eq!(
            errs[0].message,
            "\"secrets: inherit\" passes every secret of this workflow to the reusable workflow \"octo/repo/.github/workflows/w.yaml@v1\". list only the secrets it needs in a \"secrets:\" mapping, e.g. \"NAME: ${{ secrets.NAME }}\""
        );
    }
}
