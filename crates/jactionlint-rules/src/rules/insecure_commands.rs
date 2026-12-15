//! The port of rule_insecure_commands.go: workflows which opt in to the deprecated workflow commands `set-env` and
//! `add-path` by setting ACTIONS_ALLOW_UNSECURE_COMMANDS. Any process which can write to the output of a step can
//! then inject environment variables, which leads to code execution.
//! <https://github.blog/changelog/2020-10-01-github-actions-deprecating-set-env-and-add-path-commands/>

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_workflow::ast::{Env, Job, Step, Workflow, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;

/// `insecureCommandsEnvVar`.
const INSECURE_COMMANDS_ENV_VAR: &str = "ACTIONS_ALLOW_UNSECURE_COMMANDS";

/// `RuleInsecureCommands`.
pub struct RuleInsecureCommands {
    base: RuleBase,
}

impl RuleInsecureCommands {
    pub fn new() -> RuleInsecureCommands {
        RuleInsecureCommands {
            base: RuleBase::new("insecure-commands", "Checks that ACTIONS_ALLOW_UNSECURE_COMMANDS is not enabled"),
        }
    }

    fn check_env(&mut self, env: Option<&Env>, place: &str) {
        let Some(env) = env else { return };
        let Some(v) = env.vars.as_ref().and_then(|vs| vs.get(&go_to_lower(INSECURE_COMMANDS_ENV_VAR))) else {
            return;
        };
        if !is_truthy_env_value(&v.value.value) {
            return;
        }
        let msg = format!(
            "the {place} enables the deprecated insecure workflow commands \"set-env\" and \"add-path\" with {INSECURE_COMMANDS_ENV_VAR}. any output of a step can inject environment variables with them. remove the variable and write to the files $GITHUB_ENV and $GITHUB_PATH instead"
        );
        // TODO(step 11): v2 attaches an unsafe fix which removes the entry (and the `env:` line when the variable is
        // its only entry) when the entry is a single line of a block mapping, and else the NoFix "the variable is not
        // a single-line entry of a block mapping that the fix can remove exactly, remove it by hand".
        self.base.report_id("insecure-commands", v.name.pos, msg);
    }
}

impl Default for RuleInsecureCommands {
    fn default() -> RuleInsecureCommands {
        RuleInsecureCommands::new()
    }
}

/// `isTruthyEnvValue`: the runner reads the value as true. It parses the variable as a boolean, which accepts "true"
/// in any case and nothing else ("1" does not enable the commands).
fn is_truthy_env_value(s: &str) -> bool {
    go_equal_fold(s.trim_matches(go_space), "true")
}

impl Pass for RuleInsecureCommands {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.check_env(n.env.as_ref(), "workflow");
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_env(n.env.as_ref(), "job");
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_env(n.env.as_ref(), "step");
        Ok(())
    }
}

impl Rule for RuleInsecureCommands {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "insecure-commands",
    ids: &["insecure-commands"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "insecure-commands") {
            return vec![];
        }
        vec![Box::new(RuleInsecureCommands::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::{lines, lint};

    /// `TestInsecureCommands` without the fixes, which wait for step 11.
    #[test]
    fn insecure_commands() {
        let cfg = "rules:\n  insecure-commands: error\n";
        let step = |env: &str| {
            format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n{env}")
        };
        let tests: Vec<(&str, String, &[usize])> = vec![
            ("true", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: true\n"), &[8]),
            ("1 does not enable the commands", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: '1'\n"), &[]),
            ("lower case name and True", step("        env:\n          actions_allow_unsecure_commands: TRUE\n"), &[8]),
            ("false", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: false\n"), &[]),
            ("an expression is unknown", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: ${{ inputs.x }}\n"), &[]),
            (
                "one of several entries",
                step("        env:\n          A: a\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: true # opt in\n          B: b\n"),
                &[9],
            ),
            (
                "workflow and job",
                "on: push\nenv:\n  ACTIONS_ALLOW_UNSECURE_COMMANDS: true\njobs:\n  a:\n    env:\n      ACTIONS_ALLOW_UNSECURE_COMMANDS: true\n      K: v\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".to_string(),
                &[3, 7],
            ),
            ("flow mapping", step("        env: {ACTIONS_ALLOW_UNSECURE_COMMANDS: true}\n"), &[7]),
            ("quoted key", step("        env:\n          \"ACTIONS_ALLOW_UNSECURE_COMMANDS\": true\n          K: v\n"), &[8]),
        ];
        for (what, src, want) in tests {
            assert_eq!(lines(&lint(&FACTORY, &src, Some(cfg)), "insecure-commands"), want, "{what}");
        }
    }

    #[test]
    fn message() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      ACTIONS_ALLOW_UNSECURE_COMMANDS: ' True '\n    steps:\n      - run: echo\n";
        let errs = lint(&FACTORY, src, None);
        let got: Vec<String> = errs.iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
        assert_eq!(
            got,
            [
                "6:7: the job enables the deprecated insecure workflow commands \"set-env\" and \"add-path\" with ACTIONS_ALLOW_UNSECURE_COMMANDS. any output of a step can inject environment variables with them. remove the variable and write to the files $GITHUB_ENV and $GITHUB_PATH instead"
            ]
        );
    }
}
