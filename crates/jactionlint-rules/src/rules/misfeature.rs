//! The port of rule_misfeature.go: features which GitHub Actions has but nobody should rely on: the pip-install input
//! of actions/setup-python, the Windows cmd shell and, with the option pedantic, shells which GitHub does not document.

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Defaults, Exec, Job, Step, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

const ID: &str = "misfeature";

/// `RuleMisfeature`.
pub struct RuleMisfeature {
    base: RuleBase,
}

impl Default for RuleMisfeature {
    fn default() -> RuleMisfeature {
        RuleMisfeature::new()
    }
}

/// `wellKnownShells`: the shells which GitHub documents for "shell:".
const WELL_KNOWN_SHELLS: &[&str] = &["bash", "pwsh", "powershell", "python", "sh", "cmd"];

/// `shellBaseName`: the name of the shell program of the first word of "shell:", lower case, without the directory
/// (both / and \ separate directories, whatever the runner) and without ".exe".
pub fn shell_base_name(program: &str) -> String {
    let mut program = go_to_lower(program);
    if let Some(i) = program.rfind(['/', '\\']) {
        program = program[i + 1..].to_string();
    }
    program.strip_suffix(".exe").map(str::to_string).unwrap_or(program)
}

impl RuleMisfeature {
    /// `NewRuleMisfeature`.
    pub fn new() -> RuleMisfeature {
        RuleMisfeature {
            base: RuleBase::new(ID, "Checks for usages of GitHub Actions features which are considered misfeatures"),
        }
    }

    fn check_defaults(&mut self, d: Option<&Defaults>) {
        if let Some(run) = d.and_then(|d| d.run.as_ref()) {
            self.check_shell(run.shell.as_ref());
        }
    }

    fn check_shell(&mut self, s: Option<&Str>) {
        let Some(s) = s else { return };
        if s.contains_expression() {
            return;
        }
        let lower = go_to_lower(&s.value);
        let Some(first) = lower.split_whitespace().next() else { return };
        let name = shell_base_name(first);
        if name == "cmd" {
            self.base.report_id(
                ID,
                s.pos,
                format!(
                    "shell {} is the Windows cmd shell, which has no formal grammar so scripts cannot be analyzed reliably, and it has not been the default shell of Windows runners since 2019. use \"pwsh\", \"bash\" or another shell instead",
                    go_quote(&s.value)
                ),
            );
        } else if !WELL_KNOWN_SHELLS.contains(&name.as_str()) && self.base.pedantic(ID) {
            let msg = format!(
                "shell {} is not one of the shells documented by GitHub (bash, pwsh, powershell, python, sh and cmd). it may not exist on every runner and scripts for it cannot be analyzed",
                go_quote(&s.value)
            );
            self.base.error_id_at(ID, s.pos, msg).retired_id = "misfeature-custom-shell".to_string();
        }
    }
}

impl Pass for RuleMisfeature {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.check_defaults(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_defaults(n.defaults.as_ref());
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        match &n.exec {
            Some(Exec::Run(e)) => self.check_shell(e.shell.as_ref()),
            Some(Exec::Action(e)) => {
                let Some(uses) = &e.uses else { return Ok(()) };
                let lower = go_to_lower(uses.value.trim());
                let name = lower.split_once('@').map_or(lower.as_str(), |(n, _)| n);
                if name != "actions/setup-python" {
                    return Ok(());
                }
                if let Some(input) = e.inputs.as_ref().and_then(|m| m.get("pip-install")) {
                    self.base.report_id(
                        ID,
                        input.name.pos,
                        "\"pip-install\" of actions/setup-python installs packages into the global Python environment, which is hard to audit and can break the resolution of dependencies. create a virtual environment and install the packages in a \"run:\" step instead",
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleMisfeature {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "misfeature",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleMisfeature::new())],
};

#[cfg(test)]
mod tests;
