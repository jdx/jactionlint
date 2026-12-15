//! The port of rule_workflow_secret_scope.go: a secret assigned to the workflow-level `env:`, which reaches the steps
//! of several jobs. With the option "job-level", a secret in the `env:` of a job which reaches several of its steps.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_upper};
use jactionlint_expr::visit_expr_node;
use jactionlint_workflow::ast::{Env, Job, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::posture::flatten_steps;
use crate::support::sites::{ExprOccurrence, scan_expressions, secret_name_of};

const ID: &str = "workflow-secret-scope";

/// `envOverrides`: the env may set the variable. An env which is an expression or has an insert key may.
fn env_overrides(env: Option<&Env>, name: &str) -> bool {
    let Some(env) = env else { return false };
    if env.dynamic() {
        return true;
    }
    env.vars.iter().flat_map(|m| m.values()).any(|v| go_equal_fold(&v.name.value, name))
}

/// `jobSeesWorkflowEnv`: some step of the job runs with the workflow-level value of the variable. A job which calls a
/// reusable workflow does not pass `env:` on, and a job or step which sets the variable replaces the value.
fn job_sees_workflow_env(j: &Job, name: &str) -> bool {
    if j.composite || j.workflow_call.is_some() || env_overrides(j.env.as_ref(), name) {
        return false;
    }
    j.steps.iter().flatten().any(|s| !env_overrides(s.env.as_ref(), name))
}

/// `RuleWorkflowSecretScope`.
pub struct RuleWorkflowSecretScope {
    base: RuleBase,
}

impl Default for RuleWorkflowSecretScope {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleWorkflowSecretScope {
    pub fn new() -> RuleWorkflowSecretScope {
        RuleWorkflowSecretScope {
            base: RuleBase::new(
                ID,
                "Checks for secrets which are assigned to the workflow-level \"env:\" and reach multiple jobs",
            ),
        }
    }

    /// Reports each secret of the value, with the message the function makes of its upper-case name.
    fn report_secrets(&mut self, value: &Str, msg: &dyn Fn(&str) -> String) {
        let base = &mut self.base;
        scan_expressions(value, false, &mut |o: &ExprOccurrence<'_>| {
            visit_expr_node(&o.root, |node, _, entering| {
                if !entering {
                    return;
                }
                let Some(secret) = secret_name_of(node) else { return };
                if go_equal_fold(secret, "github_token") {
                    return; // Its permissions are decided by the workflow
                }
                base.report_id(ID, o.pos_of(node), msg(&go_to_upper(secret)));
            });
        });
    }
}

impl Pass for RuleWorkflowSecretScope {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let Some(env) = &n.env else { return Ok(()) };
        let jobs: Vec<&Job> = n.jobs.iter().flat_map(|m| m.values()).collect();
        if env.expression.is_some() || jobs.len() < 2 {
            return Ok(());
        }
        let Some(vars) = &env.vars else { return Ok(()) };
        let mut names: Vec<&String> = vars.keys().collect();
        names.sort();
        for k in names {
            let v = &vars[k];
            let reach = jobs.iter().filter(|j| job_sees_workflow_env(j, &v.name.value)).count();
            if reach < 2 {
                continue;
            }
            let var = go_quote(&v.name.value);
            self.report_secrets(&v.value, &|secret| {
                format!(
                    "secret {} is assigned to the workflow-level env {var}, so it reaches {reach} jobs. set it at the job or the step that needs it instead",
                    go_quote(secret)
                )
            });
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.base.config().and_then(|c| c.rule_option_bool(ID, "job-level")).unwrap_or(false) {
            return Ok(());
        }
        let Some(env) = &n.env else { return Ok(()) };
        if n.composite || env.expression.is_some() {
            return Ok(());
        }
        // The steps of a parallel group get the env of the job too
        let steps = flatten_steps(n.steps.as_deref().unwrap_or_default());
        if steps.len() < 2 {
            return Ok(());
        }
        let Some(vars) = &env.vars else { return Ok(()) };
        let mut names: Vec<&String> = vars.keys().collect();
        names.sort();
        for k in names {
            let v = &vars[k];
            let reach = steps.iter().filter(|s| !env_overrides(s.env.as_ref(), &v.name.value)).count();
            if reach < 2 {
                continue;
            }
            let var = go_quote(&v.name.value);
            self.report_secrets(&v.value, &|secret| {
                format!(
                    "secret {} is assigned to the env {var} of the job, so it reaches {reach} steps of the job, third-party actions included. set it at the step that needs it instead",
                    go_quote(secret)
                )
            });
        }
        Ok(())
    }
}

impl Rule for RuleWorkflowSecretScope {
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
        vec![Box::new(RuleWorkflowSecretScope::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{config, lines, lint, rule_config};

    /// `TestWorkflowSecretScope`.
    #[test]
    fn workflow_secret_scope() {
        const JOBS: &str = "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo b\n";
        let head = "on: workflow_dispatch\nenv:\n  TOKEN: ${{ secrets.TOKEN }}\n";
        for (what, src, want) in [
            ("multiple jobs", format!("{head}{JOBS}"), vec![3]),
            ("index access", format!("on: push\nenv:\n  TOKEN: ${{{{ secrets['TOKEN'] }}}}\n{JOBS}"), vec![3]),
            ("single job", format!("{head}jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"), vec![]),
            ("github token", format!("on: push\nenv:\n  T: ${{{{ secrets.GITHUB_TOKEN }}}}\n{JOBS}"), vec![]),
            ("not a secret", format!("on: push\nenv:\n  T: ${{{{ vars.X }}}}\n{JOBS}"), vec![]),
            (
                "job env at the job",
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      T: ${{ secrets.T }}\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".to_string(),
                vec![],
            ),
            (
                "one job overrides",
                format!("{head}jobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      token: ''\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"),
                vec![],
            ),
            (
                "steps override",
                format!("{head}jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          TOKEN: x\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"),
                vec![],
            ),
            (
                "one step of a job overrides",
                format!("{head}jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          TOKEN: x\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"),
                vec![3],
            ),
            (
                "reusable workflow calls",
                format!("{head}jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n  b:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n  c:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"),
                vec![],
            ),
            (
                "one job and a reusable workflow call",
                format!("{head}jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n  c:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"),
                vec![],
            ),
            ("two vars", format!("on: push\nenv:\n  A: ${{{{ secrets.A }}}}\n  B: ${{{{ secrets.B }}}}\n{JOBS}"), vec![3, 4]),
        ] {
            assert_eq!(lines(&lint(&[&FACTORY], Some(rule_config(&[ID])), &src), ID), want, "{what}");
        }
    }

    #[test]
    fn job_level() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      T: ${{ secrets.t }}\n    steps:\n      - run: echo\n      - parallel:\n          - run: echo\n          - run: echo\n            env:\n              t: x\n";
        assert!(lint(&[&FACTORY], Some(rule_config(&[ID])), src).is_empty());
        let cfg =
            config("profile: correctness\nrules:\n  workflow-secret-scope:\n    level: error\n    job-level: true\n");
        let errs = lint(&[&FACTORY], Some(cfg), src);
        assert_eq!(lines(&errs, ID), [6]);
        assert_eq!(
            errs[0].message,
            "secret \"T\" is assigned to the env \"T\" of the job, so it reaches 2 steps of the job, third-party actions included. set it at the step that needs it instead"
        );
    }
}
