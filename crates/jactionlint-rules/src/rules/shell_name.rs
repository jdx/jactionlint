//! The port of rule_shell_name.go: the names of the shells at `shell:` and `defaults.run.shell`.
//! <https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#using-a-specific-shell>

use jactionlint_core::gofmt::{go_quote, go_to_lower, sorted_quotes};
use jactionlint_workflow::ast::{Exec, Job, Runner, Step, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `platformKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlatformKind {
    Any,
    MacOrLinux,
    Windows,
}

/// `RuleShellName`: checks the `shell:` fields.
pub struct RuleShellName {
    base: RuleBase,
    platform: PlatformKind,
}

impl RuleShellName {
    pub fn new() -> RuleShellName {
        RuleShellName {
            base: RuleBase::new("shell-name", "Checks for shell names used for scripts in \"run:\""),
            platform: PlatformKind::Any,
        }
    }

    fn check_shell_name(&mut self, node: Option<&Str>) {
        let Some(node) = node else { return };
        // Ignore custom shell
        // https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#custom-shell
        if node.value.contains("{0}") {
            return;
        }
        // Ignore dynamic shell name
        if node.contains_expression() {
            return;
        }

        let name = go_to_lower(&node.value);
        let available = available_shell_names(self.platform);
        if available.contains(&name.as_str()) {
            return; // ok
        }

        let any = available_shell_names(PlatformKind::Any);
        let on_platform = match self.platform {
            // only when the shell is unavailable on the platform
            PlatformKind::Windows if any.contains(&name.as_str()) => " on Windows",
            PlatformKind::MacOrLinux if any.contains(&name.as_str()) => " on macOS or Linux",
            _ => "",
        };

        self.base.report_id(
            "invalid-shell-name",
            node.pos,
            format!(
                "shell name {} is invalid{on_platform}. available names are {}",
                go_quote(&node.value),
                sorted_quotes(available)
            ),
        );
    }
}

impl Default for RuleShellName {
    fn default() -> RuleShellName {
        RuleShellName::new()
    }
}

/// `getAvailableShellNames`.
fn available_shell_names(kind: PlatformKind) -> &'static [&'static str] {
    // https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#using-a-specific-shell
    match kind {
        PlatformKind::Any => &["bash", "pwsh", "python", "sh", "cmd", "powershell"],
        PlatformKind::Windows => &["bash", "pwsh", "python", "cmd", "powershell"],
        PlatformKind::MacOrLinux => &["bash", "pwsh", "python", "sh"],
    }
}

/// `getPlatformFromRunner`. Labels of self-hosted runners:
/// <https://docs.github.com/en/actions/hosting-your-own-runners/using-labels-with-self-hosted-runners>
fn platform_from_runner(runner: &Runner) -> PlatformKind {
    let mut ret = PlatformKind::Any;
    for label in runner.labels.iter().flatten() {
        let l = go_to_lower(&label.value);
        let k = if l.starts_with("windows-") || l == "windows" {
            PlatformKind::Windows
        } else if l.starts_with("macos-") || l.starts_with("ubuntu-") || l == "macos" || l == "linux" {
            PlatformKind::MacOrLinux
        } else {
            continue;
        };
        if ret != PlatformKind::Any && ret != k {
            // Conflicts are reported by runner-label rule so simply ignore here
            return PlatformKind::Any;
        }
        ret = k;
    }
    ret
}

impl Pass for RuleShellName {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if let Some(Exec::Run(run)) = &n.exec {
            self.check_shell_name(run.shell.as_ref());
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        // v2 returns before it checks the defaults of a job without runs-on
        let Some(r) = &n.runs_on else { return Ok(()) };
        self.platform = platform_from_runner(r);
        if let Some(run) = n.defaults.as_ref().and_then(|d| d.run.as_ref()) {
            self.check_shell_name(run.shell.as_ref());
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.platform = PlatformKind::Any; // Clear
        Ok(())
    }

    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if let Some(run) = n.defaults.as_ref().and_then(|d| d.run.as_ref()) {
            self.check_shell_name(run.shell.as_ref());
        }
        Ok(())
    }
}

impl Rule for RuleShellName {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "shell-name",
    ids: &["invalid-shell-name"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleShellName::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::lint_with_syntax_errors;

    fn check(src: &str) -> Vec<String> {
        lint_with_syntax_errors(&FACTORY, src, None)
            .iter()
            .map(|e| format!("{}:{}: {}", e.line, e.column, e.message))
            .collect()
    }

    #[test]
    fn shell_names() {
        let src = "on: push\ndefaults:\n  run:\n    shell: fish\njobs:\n  w:\n    runs-on: windows-latest\n    defaults:\n      run:\n        shell: sh\n    steps:\n      - run: echo\n        shell: Bash\n      - run: echo\n        shell: zsh\n  l:\n    runs-on: [self-hosted, linux]\n    steps:\n      - run: echo\n        shell: cmd\n      - run: echo\n        shell: perl {0}\n      - run: echo\n        shell: ${{ matrix.shell }}\n  c:\n    runs-on: [macos-latest, windows-latest]\n    steps:\n      - run: echo\n        shell: cmd\n";
        assert_eq!(
            check(src),
            [
                "4:12: shell name \"fish\" is invalid. available names are \"bash\", \"cmd\", \"powershell\", \"pwsh\", \"python\", \"sh\"",
                "10:16: shell name \"sh\" is invalid on Windows. available names are \"bash\", \"cmd\", \"powershell\", \"pwsh\", \"python\"",
                "15:16: shell name \"zsh\" is invalid. available names are \"bash\", \"cmd\", \"powershell\", \"pwsh\", \"python\"",
                "20:16: shell name \"cmd\" is invalid on macOS or Linux. available names are \"bash\", \"pwsh\", \"python\", \"sh\"",
            ]
        );
    }

    #[test]
    fn a_job_without_runs_on_does_not_check_its_defaults() {
        let src = "on: push\njobs:\n  j:\n    defaults:\n      run:\n        shell: fish\n    uses: ./.github/workflows/x.yml\n";
        assert_eq!(check(src), Vec::<String>::new());
    }
}
