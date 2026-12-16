//! The port of rule_secrets_outside_env.go: a secret used by a job without an `environment:`, where a repository or
//! organization secret is exposed to every job which asks for it, and a secret passed to a reusable workflow by such a
//! job.

use std::borrow::Cow;
use std::sync::Arc;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower, go_to_upper};
use jactionlint_expr::visit_expr_node;
use jactionlint_workflow::ast::{Workflow, WorkflowCall};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::exprs::placeholders;
use crate::support::helpers::only_workflow_call;
use crate::support::reusable_workflow::LocalReusableWorkflowCache;
use crate::support::sites::{secret_name_of, workflow_exprs};

const ID: &str = "secrets-outside-env";

/// `RuleSecretsOutsideEnv`.
pub struct RuleSecretsOutsideEnv {
    base: RuleBase,
    cache: Option<Arc<LocalReusableWorkflowCache>>,
}

impl Default for RuleSecretsOutsideEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleSecretsOutsideEnv {
    pub fn new() -> RuleSecretsOutsideEnv {
        RuleSecretsOutsideEnv {
            base: RuleBase::new(ID, "Checks that jobs which use secrets run in an environment"),
            cache: None,
        }
    }

    /// `calleeReadsInEnvOnly`: the local reusable workflow reads the secret, and only in jobs with an `environment:`,
    /// where a secret of the environment with the same name takes precedence.
    fn callee_reads_in_env_only(&self, call: &WorkflowCall, name: &str) -> bool {
        let (Some(cache), Some(uses)) = (&self.cache, &call.uses) else { return false };
        let name = go_to_lower(name);
        cache
            .secret_use(&uses.value)
            .is_some_and(|u| !u.unknown && u.in_env.contains(&name) && !u.outside_env.contains(&name))
    }
}

impl Pass for RuleSecretsOutsideEnv {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if only_workflow_call(n) {
            // A reusable workflow gets its secrets from the caller, which reports a passed secret that no environment
            // protects. A workflow which also has another trigger runs on its own too, so it is checked.
            return Ok(());
        }
        let allow = self.base.config().and_then(|c| c.rule_option_strings(ID, "allow")).unwrap_or_default();
        let is_allowed = |name: &str| {
            // The permissions of the token are decided by the workflow
            go_equal_fold(name, "github_token") || allow.iter().any(|a| go_equal_fold(a, name))
        };

        let mut found: Vec<(jactionlint_workflow::ast::Pos, String)> = Vec::new();
        workflow_exprs(n, &mut |site, o| {
            let Some(j) = site.job else { return };
            if j.environment.is_some() {
                return;
            }
            if let Some(call) = &j.workflow_call {
                // Only expressions in the values under "secrets:" pass secrets to the callee. Like v2, the strings are
                // compared by their addresses: a YAML alias gives two entries the same position and value, and each
                // entry must be checked with its own key
                let Cow::Borrowed(s) = site.str else { return };
                let Some(key) =
                    call.secrets.iter().flatten().find(|(_, sec)| std::ptr::eq(&sec.value, s)).map(|(k, _)| k)
                else {
                    return;
                };
                // Environment secrets take precedence for a direct, same-name mapping. A string with literal text or
                // more placeholders can transform the passed value.
                if let Some(name) = secret_name_of(&o.root)
                    && go_equal_fold(key, name)
                {
                    let p = placeholders(o.str);
                    if !p.failed
                        && p.list.len() == 1
                        && p.list[0].after == "${{".len()
                        && p.list[0].after + p.list[0].n == o.str.value.len()
                        && self.callee_reads_in_env_only(call, key)
                    {
                        return;
                    }
                }
                visit_expr_node(&o.root, |node, _, entering| {
                    if !entering {
                        return;
                    }
                    let Some(name) = secret_name_of(node) else { return };
                    if is_allowed(name) {
                        return;
                    }
                    found.push((o.pos_of(node), format!("secret {} is passed to a reusable workflow by a job which cannot have an \"environment:\", so a repository or organization secret of this name may be available outside an environment. pass a token that the called workflow mints, let a job of the called workflow use an environment of its own, or inline the workflow in a job with an environment", go_quote(&go_to_upper(name)))));
                });
                return;
            }
            visit_expr_node(&o.root, |node, _, entering| {
                if !entering {
                    return;
                }
                let Some(name) = secret_name_of(node) else { return };
                if is_allowed(name) {
                    return;
                }
                found.push((o.pos_of(node), format!("secret {} is used by a job which has no \"environment:\", so it is a repository or organization secret exposed to every job. move it to an environment with protection rules and set \"environment:\" at the job", go_quote(&go_to_upper(name)))));
            });
        });
        for (pos, msg) in found {
            self.base.report_id(ID, pos, msg);
        }
        Ok(())
    }
}

impl Rule for RuleSecretsOutsideEnv {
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
        let mut r = RuleSecretsOutsideEnv::new();
        r.cache = Some(env.local_reusable_workflows.clone());
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
