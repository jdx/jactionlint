//! The port of rule_pyflakes.go: checks the Python scripts of `run:` (`shell: python`) with pyflakes, or with ruff and
//! its rules F of pyflakes when `--ruff` is given. Both report the rule ID `pyflakes`.

use std::sync::{Arc, Mutex};

use jactionlint_core::Error;
use jactionlint_core::gofmt::go_quote_bytes;
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Pos, Step, Str, Workflow};
use serde::Deserialize;

use crate::external::{ExternalCommand, ExternalTool};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::sanitize_expressions_in_script;

/// `shellIsPythonKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellIsPython {
    Unspecified,
    Python,
    NotPython,
}

/// `getShellIsPythonKind`.
pub fn shell_is_python(shell: Option<&Str>) -> ShellIsPython {
    match shell {
        None => ShellIsPython::Unspecified,
        Some(s) if s.value == "python" || s.value.starts_with("python ") => ShellIsPython::Python,
        Some(_) => ShellIsPython::NotPython,
    }
}

/// `ruffArgs`: ruff checks the script on stdin with the rules F of pyflakes only, whatever the configuration of the
/// directory it runs in says, and prints JSON.
pub const RUFF_ARGS: &[&str] = &["check", "--isolated", "--no-cache", "--select", "F", "--output-format", "json", "-"];

/// `ruffDiagnostic`: one element of the JSON array of ruff.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RuffDiagnostic {
    code: Option<String>,
    message: String,
    location: RuffLocation,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RuffLocation {
    row: i64,
    column: i64,
}

/// `RulePyflakes`.
pub struct RulePyflakes {
    base: RuleBase,
    /// `None` when pyflakes cannot be used: the rule then only counts the scripts it would have checked.
    cmd: Option<ExternalCommand>,
    workflow_shell_is_python: ShellIsPython,
    job_shell_is_python: ShellIsPython,
    /// The command is ruff instead of pyflakes (`--ruff`).
    ruff: bool,
    tool: Arc<ExternalTool>,
    /// The findings of the commands, which their threads report.
    found: Arc<Mutex<Vec<Error>>>,
}

fn finding(pos: Pos, msg: String) -> Error {
    Error::new("pyflakes", "pyflakes", pos.line, pos.col, msg)
}

impl RulePyflakes {
    /// `newRulePyflakes`.
    pub fn new(cmd: Option<ExternalCommand>, tool: Arc<ExternalTool>) -> RulePyflakes {
        RulePyflakes {
            base: RuleBase::new(
                "pyflakes",
                "Checks for Python script when \"shell: python\" is configured using Pyflakes",
            ),
            cmd,
            workflow_shell_is_python: ShellIsPython::Unspecified,
            job_shell_is_python: ShellIsPython::Unspecified,
            ruff: false,
            tool,
            found: Arc::default(),
        }
    }

    /// `NewRuleRuff`: the rule which runs ruff.
    pub fn new_ruff(cmd: ExternalCommand, tool: Arc<ExternalTool>) -> RulePyflakes {
        let mut r = RulePyflakes::new(Some(cmd), tool);
        r.ruff = true;
        r.base = RuleBase::new("pyflakes", "Checks for Python script when \"shell: python\" is configured using ruff");
        r
    }

    /// `isPythonShell`.
    pub fn is_python_shell(&self, r: &ExecRun) -> bool {
        match shell_is_python(r.shell.as_ref()) {
            ShellIsPython::Unspecified => {}
            k => return k == ShellIsPython::Python,
        }
        if self.job_shell_is_python != ShellIsPython::Unspecified {
            return self.job_shell_is_python == ShellIsPython::Python;
        }
        self.workflow_shell_is_python == ShellIsPython::Python
    }

    /// `runPyflakes`.
    fn run_pyflakes(&mut self, src: &str, pos: Pos) {
        let Some(cmd) = &self.cmd else {
            self.tool.skip();
            return;
        };
        self.tool.checked();
        let src = sanitize_expressions_in_script(src);
        if self.base.debug_enabled() {
            self.base.debug(&format!("{pos}: Running {} for Python script:\n{src}", cmd.exe));
        }
        let exe = cmd.exe.clone();
        let found = self.found.clone();
        if self.ruff {
            let args: Vec<String> = RUFF_ARGS.iter().map(|s| s.to_string()).collect();
            cmd.run(&args, src, move |out| {
                let stdout =
                    out.map_err(|e| format!("`{exe}` did not run successfully while checking script at {pos}: {e}"))?;
                let ds: Option<Vec<RuffDiagnostic>> = serde_json::from_slice(&stdout).map_err(|e| {
                    format!(
                        "could not parse JSON output from ruff while checking script at {pos}: {e}: stdout={}",
                        go_quote_bytes(&stdout)
                    )
                })?;
                let mut found = found.lock().unwrap();
                for d in ds.unwrap_or_default() {
                    let code = d.code.unwrap_or_default();
                    // A syntax error ("invalid-syntax") has no code of pyflakes
                    let msg = if code.starts_with('F') { format!("{code} {}", d.message) } else { d.message };
                    found.push(finding(
                        pos,
                        format!("ruff reported issue in this script: {}:{}: {msg}", d.location.row, d.location.column),
                    ));
                }
                Ok(())
            });
            return;
        }
        cmd.run(&[], src, move |out| {
            let stdout =
                out.map_err(|e| format!("`{exe}` did not run successfully while checking script at {pos}: {e}"))?;
            let mut rest: &[u8] = &stdout;
            let mut found = found.lock().unwrap();
            while !rest.is_empty() {
                rest = parse_next_error(rest, pos, &mut found)?;
            }
            Ok(())
        });
    }
}

/// `parseNextError`: reads the next finding of the output of pyflakes and returns the rest of the output.
pub fn parse_next_error<'a>(stdout: &'a [u8], pos: Pos, found: &mut Vec<Error>) -> Result<&'a [u8], String> {
    const PREFIX: &[u8] = b"<stdin>:";
    // A syntax error of pyflakes has more lines, which are skipped (#411)
    let Some(idx) = stdout.windows(PREFIX.len()).position(|w| w == PREFIX) else { return Ok(&[]) };
    let b = &stdout[idx + PREFIX.len()..];
    let Some(nl) = b.iter().position(|&c| c == b'\n') else {
        return Err(format!(
            "error message from pyflakes does not end with \\n nor \\r\\n while checking script at {pos}. output: {}",
            go_quote_bytes(stdout)
        ));
    };
    let mut msg = &b[..nl];
    if let Some(m) = msg.strip_suffix(b"\r") {
        msg = m;
    }
    found.push(finding(pos, format!("pyflakes reported issue in this script: {}", String::from_utf8_lossy(msg))));
    Ok(&b[nl + 1..])
}

impl Pass for RulePyflakes {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(r) = n.defaults.as_ref().and_then(|d| d.run.as_ref()) {
            self.job_shell_is_python = shell_is_python(r.shell.as_ref());
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.job_shell_is_python = ShellIsPython::Unspecified;
        Ok(())
    }

    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if let Some(r) = n.defaults.as_ref().and_then(|d| d.run.as_ref()) {
            self.workflow_shell_is_python = shell_is_python(r.shell.as_ref());
        }
        Ok(())
    }

    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        self.workflow_shell_is_python = ShellIsPython::Unspecified;
        let Some(cmd) = &self.cmd else { return Ok(()) };
        let res = cmd.wait();
        let found = std::mem::take(&mut *self.found.lock().unwrap());
        for e in found {
            self.base.push(e);
        }
        res
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = &run.run else { return Ok(()) };
        if !self.is_python_shell(run) {
            return Ok(());
        }
        let pos = run.run_pos.unwrap_or(r.pos);
        self.run_pyflakes(&r.value, pos);
        Ok(())
    }
}

impl Rule for RulePyflakes {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "pyflakes",
    ids: &["pyflakes"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let t = env.external.tools.pyflakes.clone();
        if !env.external.ruff.is_empty() {
            return match env.external.proc.new_command_runner(&env.external.ruff, false) {
                Ok(cmd) => {
                    t.found();
                    vec![Box::new(RulePyflakes::new_ruff(cmd, t))]
                }
                Err(e) => {
                    env.skip(&e);
                    t.missing();
                    env.observe(Box::new(RulePyflakes::new(None, t)));
                    vec![]
                }
            };
        }
        if env.external.pyflakes.is_empty() {
            env.skip("pyflakes command name was empty");
            t.disabled();
            env.observe(Box::new(RulePyflakes::new(None, t)));
            return vec![];
        }
        // pyflakes prints the findings on stdout and a syntax error on stderr (#411)
        match env.external.proc.new_command_runner(&env.external.pyflakes, true) {
            Ok(cmd) => {
                t.found();
                vec![Box::new(RulePyflakes::new(Some(cmd), t))]
            }
            Err(e) => {
                env.skip(&e);
                t.missing();
                env.observe(Box::new(RulePyflakes::new(None, t)));
                vec![]
            }
        }
    },
};

#[cfg(test)]
mod tests;
