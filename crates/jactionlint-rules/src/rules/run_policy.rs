//! The port of rule_run_policy.go: the opt-in style policies of `run:` steps.
//!
//! - `require-shell`: every `run:` step must have an explicit shell, by `shell:` of the step or `defaults.run.shell`
//!   of the job or the workflow. The default shell differs between `bash -e {0}` (when the shell is omitted) and
//!   `bash --noprofile --norc -eo pipefail {0}` (when `shell: bash` is set).
//! - `max-run-lines`: a `run:` script must not have more non-blank lines than the configured value.

use jactionlint_workflow::ast::{Defaults, Exec, Job, Step, Str, Workflow, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;

/// `RuleRunPolicy`: does nothing unless `require-shell` or `max-run-lines` is enabled in the configuration.
pub struct RuleRunPolicy {
    base: RuleBase,
    workflow_shell: Option<Str>,
    job_shell: Option<Str>,
}

fn defaults_shell(d: Option<&Defaults>) -> Option<Str> {
    d?.run.as_ref()?.shell.clone()
}

impl RuleRunPolicy {
    pub fn new() -> RuleRunPolicy {
        RuleRunPolicy {
            base: RuleBase::new(
                "run-policy",
                "Checks opt-in policies for scripts in \"run:\" (\"require-shell\" and \"max-run-lines\" in the config)",
            ),
            workflow_shell: None,
            job_shell: None,
        }
    }
}

impl Default for RuleRunPolicy {
    fn default() -> RuleRunPolicy {
        RuleRunPolicy::new()
    }
}

/// `countScriptLines`: the non-blank lines of the script.
fn count_script_lines(s: &str) -> usize {
    s.split('\n').filter(|l| !l.trim_matches(go_space).is_empty()).count()
}

impl Pass for RuleRunPolicy {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.workflow_shell = defaults_shell(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.job_shell = defaults_shell(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.job_shell = None;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(script) = &run.run else { return Ok(()) };
        if rule_enabled(self.base.config(), "require-shell")
            && run.shell.is_none()
            && self.job_shell.is_none()
            && self.workflow_shell.is_none()
        {
            self.base.report_id(
                "require-shell",
                run.run_pos.unwrap_or(n.pos),
                "shell is not set explicitly. set \"shell:\" at the step or \"defaults.run.shell\" because \"require-shell\" is enabled",
            );
        }

        // `ruleOptionNumber` on a nil *Config reads the default of the option
        let max = match self.base.config() {
            Some(c) => c.rule_option_number("max-run-lines", "max"),
            None => jactionlint_config::Config::default().rule_option_number("max-run-lines", "max"),
        };
        if let Some(m) = max
            && rule_enabled(self.base.config(), "max-run-lines")
            && m > 0.0
        {
            let max = m as i64;
            let lines = count_script_lines(&script.value);
            if lines as i64 > max {
                self.base.report_id(
                    "max-run-lines",
                    script.pos,
                    format!(
                        "script in \"run:\" has {lines} lines but at most {max} lines are allowed because \"max-run-lines\" is set. consider moving it to a script file or an action"
                    ),
                );
            }
        }
        Ok(())
    }
}

impl Rule for RuleRunPolicy {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "run-policy",
    ids: &["max-run-lines", "require-shell"],
    action: ActionScope::Applies,
    action_except: &["require-shell"],
    new: |_env| vec![Box::new(RuleRunPolicy::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::{lint, lint_with_syntax_errors};

    fn run_policy(cfg: Option<&str>, src: &str) -> Vec<String> {
        lint_with_syntax_errors(&FACTORY, src, cfg).into_iter().map(|e| e.message).collect()
    }

    /// `TestRunPolicyRequireShell`.
    #[test]
    fn require_shell() {
        let pre = "on: push\n";
        let tests: &[(&str, &str, usize)] = &[
            ("no shell", "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", 1),
            (
                "step shell",
                "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        shell: bash\n",
                0,
            ),
            (
                "job default",
                "jobs:\n  j:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash\n    steps:\n      - run: echo\n",
                0,
            ),
            (
                "workflow default",
                "defaults:\n  run:\n    shell: bash\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
                0,
            ),
            (
                "default does not leak between jobs",
                "jobs:\n  a:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
                1,
            ),
            (
                "defaults without shell",
                "jobs:\n  j:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        working-directory: x\n    steps:\n      - run: echo\n",
                1,
            ),
            (
                "uses step",
                "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
                0,
            ),
            (
                "expression shell",
                "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        shell: ${{ matrix.shell }}\n",
                0,
            ),
            ("reusable workflow call", "jobs:\n  j:\n    uses: ./.github/workflows/x.yml\n", 0),
        ];
        for (what, src, want) in tests {
            let src = format!("{pre}{src}");
            let got = run_policy(Some("rules:\n  require-shell: error\n"), &src);
            assert_eq!(got.len(), *want, "{what}: {got:?}");
            let got = run_policy(Some("config-variables: null\n"), &src);
            assert!(got.is_empty(), "{what}: the rule must be disabled by default but got {got:?}");
            let got = run_policy(None, &src);
            assert!(got.is_empty(), "{what}: the rule must be disabled without config but got {got:?}");
        }
    }

    /// `TestRunPolicyMaxRunLines`.
    #[test]
    fn max_run_lines() {
        let wf =
            |run: &str| format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {run}\n");
        let tests: &[(&str, &str, i64, usize)] = &[
            ("single line", "echo", 1, 0),
            ("at limit", "|\n          echo 1\n          echo 2\n", 2, 0),
            ("over limit", "|\n          echo 1\n          echo 2\n          echo 3\n", 2, 1),
            ("blank lines not counted", "|\n          echo 1\n\n          echo 2\n\n", 2, 0),
            ("keep chomping", "|+\n          echo 1\n          echo 2\n\n\n\n", 2, 0),
            ("disabled", "|\n          echo 1\n          echo 2\n          echo 3\n", 0, 0),
            ("empty script", "''", 1, 0),
        ];
        for (what, run, max, want) in tests {
            let cfg = if *max == 0 {
                "config-variables: null\n".to_string()
            } else {
                format!("rules:\n  max-run-lines: {{level: error, max: {max}}}\n")
            };
            let got = run_policy(Some(&cfg), &wf(run));
            assert_eq!(got.len(), *want, "{what}: {got:?}");
            for m in &got {
                assert!(m.contains("max-run-lines"), "{what}: unexpected message {m:?}");
            }
        }
    }

    #[test]
    fn max_run_lines_message() {
        let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          a\n          b\n          c\n";
        let errs = lint(&FACTORY, src, Some("rules:\n  max-run-lines: {level: error, max: 2}\n"));
        let got: Vec<String> =
            errs.iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect();
        assert_eq!(
            got,
            [
                "6:14: script in \"run:\" has 3 lines but at most 2 lines are allowed because \"max-run-lines\" is set. consider moving it to a script file or an action [max-run-lines]"
            ]
        );
    }
}
