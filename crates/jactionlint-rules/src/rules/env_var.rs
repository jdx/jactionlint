//! The port of rule_env_var.go: the names of environment variables in `env:`.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Env, Job, Step, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `RuleEnvVar`: checks the names of the variables of `env:` sections.
pub struct RuleEnvVar {
    base: RuleBase,
}

impl RuleEnvVar {
    pub fn new() -> RuleEnvVar {
        RuleEnvVar { base: RuleBase::new("env-var", "Checks for environment variables configuration at \"env:\"") }
    }

    fn check_env(&mut self, env: Option<&Env>) {
        let Some(env) = env else { return };
        if env.expression.is_some() {
            return;
        }
        for v in env.vars.iter().flat_map(|m| m.values()) {
            if v.name.contains_expression() {
                continue; // Key name can contain expressions (#312)
            }
            if v.name.value.contains(['&', '=', ' ', '\t']) {
                self.base.report_id(
                    "invalid-env-var-name",
                    v.name.pos,
                    format!(
                        "environment variable name {} is invalid. '&', '=' and spaces should not be contained",
                        go_quote(&v.name.value)
                    ),
                );
            }
        }
    }
}

impl Default for RuleEnvVar {
    fn default() -> RuleEnvVar {
        RuleEnvVar::new()
    }
}

impl Pass for RuleEnvVar {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_env(n.env.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_env(n.env.as_ref());
        if let Some(c) = &n.container {
            self.check_env(c.env.as_ref());
        }
        if let Some(s) = &n.services {
            for s in s.value.iter().flat_map(|m| m.values()) {
                self.check_env(s.container.env.as_ref());
            }
        }
        Ok(())
    }

    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.check_env(n.env.as_ref());
        Ok(())
    }
}

impl Rule for RuleEnvVar {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "env-var",
    ids: &["invalid-env-var-name"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleEnvVar::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::Visitor;

    fn lint(src: &str) -> Vec<String> {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleEnvVar::new();
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs().iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
    }

    #[test]
    fn invalid_names() {
        let src = "on: push\nenv:\n  'FOO BAR': x\n  OK: y\njobs:\n  test:\n    runs-on: ubuntu-latest\n    env:\n      'A=B': z\n      ${{ x }}: 1\n    steps:\n      - run: echo\n        env:\n          'C&D': w\n";
        assert_eq!(
            lint(src),
            [
                "3:3: environment variable name \"FOO BAR\" is invalid. '&', '=' and spaces should not be contained [invalid-env-var-name]",
                "9:7: environment variable name \"A=B\" is invalid. '&', '=' and spaces should not be contained [invalid-env-var-name]",
                "14:11: environment variable name \"C&D\" is invalid. '&', '=' and spaces should not be contained [invalid-env-var-name]",
            ]
        );
    }
}
