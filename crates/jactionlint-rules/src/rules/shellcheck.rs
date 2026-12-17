//! The port of rule_shellcheck.go: checks the shell scripts of `run:` with shellcheck.
//!
//! The script is given to shellcheck on stdin, after a first line that sets the options GitHub runs the shell with
//! (`set -eo pipefail` for bash, `set -e` for sh), with each `${{ }}` replaced by underscores of the same length. The
//! commands run concurrently (see [`crate::external::process`]); the findings are added to the rule when the visit of
//! the workflow ends, where v2 waits for them.

use std::sync::{Arc, Mutex};

use jactionlint_config::shellcheck::{SHELLCHECK_DEFAULT_EXCLUDES, shellcheck_rc_file};
use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote_bytes, go_to_lower};
use jactionlint_workflow::ast::{ExecRun, Job, Pos, Step, Str, Workflow};
use serde::Deserialize;

use crate::external::{ExternalCommand, ExternalTool};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
pub use crate::support::helpers::sanitize_expressions_in_script;

/// `shellcheckError`: one element of the JSON output of shellcheck.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ShellcheckError {
    pub line: i64,
    pub column: i64,
    /// The end of the region; the column is the one just after it.
    #[serde(rename = "endLine")]
    pub end_line: i64,
    #[serde(rename = "endColumn")]
    pub end_column: i64,
    pub level: String,
    pub code: i64,
    pub message: String,
}

/// `RuleShellcheck`.
pub struct RuleShellcheck {
    base: RuleBase,
    /// `None` when shellcheck cannot be used: the rule then only counts the scripts it would have checked.
    cmd: Option<ExternalCommand>,
    workflow_shell: String,
    job_shell: String,
    runner_shell: String,
    /// Counts the scripts which were checked, or which were not because the command is unavailable.
    tool: Arc<ExternalTool>,
    /// The shellcheckrc to read instead of --norc.
    rcfile: String,
    /// The arguments which the configuration adds.
    extra_args: Vec<String>,
    /// The codes of the default excludes which the configuration turns back on.
    reenable: Vec<String>,
    /// The findings of the commands, which their threads report.
    found: Arc<Mutex<Vec<Error>>>,
}

impl RuleShellcheck {
    /// `newRuleShellcheck`.
    pub fn new(cmd: Option<ExternalCommand>, tool: Arc<ExternalTool>) -> RuleShellcheck {
        RuleShellcheck {
            base: RuleBase::new("shellcheck", "Checks for shell script sources in \"run:\" using shellcheck"),
            cmd,
            workflow_shell: String::new(),
            job_shell: String::new(),
            runner_shell: String::new(),
            tool,
            rcfile: String::new(),
            extra_args: Vec::new(),
            reenable: Vec::new(),
            found: Arc::default(),
        }
    }

    /// `getShellName`.
    pub fn shell_name(&self, exec: &ExecRun) -> String {
        if let Some(s) = &exec.shell {
            return s.value.clone();
        }
        for s in [&self.job_shell, &self.workflow_shell, &self.runner_shell] {
            if !s.is_empty() {
                return s.clone();
            }
        }
        // The default shell on Windows is pwsh, so this is not always right; without bash a GitHub-hosted runner falls
        // back to sh
        "bash".to_string()
    }

    /// `shellcheckArgs`: the arguments of one call of shellcheck for a script of the shell.
    pub fn shellcheck_args(&self, sh: &str) -> Vec<String> {
        let rc = if self.rcfile.is_empty() { "--norc".to_string() } else { format!("--rcfile={}", self.rcfile) };
        let mut args: Vec<String> =
            [rc.as_str(), "-f", "json", "-x", "--shell", sh].iter().map(|s| s.to_string()).collect();
        let excludes: Vec<&str> =
            SHELLCHECK_DEFAULT_EXCLUDES.iter().copied().filter(|c| !self.reenable.iter().any(|r| r == c)).collect();
        if !excludes.is_empty() {
            args.push("-e".to_string());
            args.push(excludes.join(","));
        }
        args.extend(self.extra_args.iter().cloned());
        args.push("-".to_string());
        args
    }

    /// `runShellcheck`.
    fn run_shellcheck(&mut self, src_ast: &Str, shell: &str, pos: Pos) {
        let sh = if shell == "bash" || shell == "sh" {
            shell
        } else if shell.starts_with("bash ") {
            "bash"
        } else if shell.starts_with("sh ") {
            "sh"
        } else {
            return; // shellcheck does not support the shell
        };
        let Some(cmd) = &self.cmd else {
            self.tool.skip();
            return;
        };
        self.tool.checked();

        let src = sanitize_expressions_in_script(&src_ast.value);
        if self.base.debug_enabled() {
            self.base.debug(&format!("{pos}: Run shellcheck for {sh} script:\n{src}"));
        }

        // The codes excluded by default report the replacement of ${{ }} or the CI environment rather than a mistake
        // of the script (see shellcheckDefaultExcludes)
        let args = self.shellcheck_args(sh);
        if self.base.debug_enabled() {
            self.base.debug(&format!("{pos}: Running {} command with [{}]", cmd.exe, args.join(" ")));
        }

        // The options GitHub runs the shell with
        let setup = if sh == "bash" { "set -eo pipefail" } else { "set -e" };
        let script = format!("{setup}\n{src}\n");
        let map_lines = src_ast.literal && !has_multiline_expression(&src_ast.value);

        let exe = cmd.exe.clone();
        let joined = args.join(" ");
        let found = self.found.clone();
        let str_ast = src_ast.clone();
        cmd.run(&args, script, move |out| {
            let stdout = out.map_err(|e| {
                format!("`{exe} {joined}` did not run successfully while checking script at {pos}: {e}")
            })?;
            let errs: Option<Vec<ShellcheckError>> = serde_json::from_slice(&stdout).map_err(|e| {
                format!("could not parse JSON output from shellcheck: {e}: stdout={}", go_quote_bytes(&stdout))
            })?;
            let errs = errs.unwrap_or_default();
            if errs.is_empty() {
                return Ok(());
            }
            let mut found = found.lock().unwrap();
            for err in &errs {
                // The first line is the setup which was added
                let line = err.line - 1;
                let msg = err.message.strip_suffix('.').unwrap_or(&err.message);
                // The place in the script is mapped to the file where it can be; otherwise a literal block keeps the
                // lines of the script, and else the position of `run:` is used
                let mut loc = pos;
                let mut end = None;
                if let Some((start, e)) = shellcheck_region(&str_ast, &src, err) {
                    loc = start;
                    end = e;
                } else if map_lines && line >= 1 {
                    loc.line = str_ast.pos.line + line as usize;
                }
                let mut e = Error::new(
                    "shellcheck",
                    "shellcheck",
                    loc.line,
                    loc.col,
                    format!(
                        "shellcheck reported issue in this script: SC{}:{}:{line}:{}: {msg}",
                        err.code, err.level, err.column
                    ),
                );
                if let Some(end) = end {
                    e.end_line = end.line;
                    e.end_column = end.col;
                }
                found.push(e);
            }
            Ok(())
        });
    }
}

/// `hasMultilineExpression`: some `${{ }}` of the script contains a line break.
pub fn has_multiline_expression(src: &str) -> bool {
    let mut src = src;
    loop {
        let Some(s) = src.find("${{") else { return false };
        let Some(e) = src[s..].find("}}") else { return false };
        if src[s..s + e].contains('\n') {
            return true;
        }
        src = &src[s + e + 2..];
    }
}

/// `shellcheckRegion`: the region which shellcheck reports, in the file. The line and the column of shellcheck are in
/// the script it got: the setup line and then the sanitized text of the string, which is as long as the string.
fn shellcheck_region(s: &Str, sanitized: &str, e: &ShellcheckError) -> Option<(Pos, Option<Pos>)> {
    if s.src.is_none() || e.line < 2 {
        return None;
    }
    let so = shellcheck_offset(sanitized, e.line - 1, e.column)?;
    let (l, c) = s.value_at(so)?;
    let start = Pos::new(l, c);
    let mut eo = so;
    if e.end_line >= 2
        && (e.end_line > e.line || e.end_column > e.column)
        && let Some(o) = shellcheck_offset(sanitized, e.end_line - 1, e.end_column)
    {
        eo = o;
    }
    if eo <= so && so < sanitized.len() && sanitized.as_bytes()[so] != b'\n' {
        // A region is at least one character
        eo = so + sanitized[so..].chars().next().map_or(1, char::len_utf8);
    }
    match s.value_at(eo) {
        Some((l, c)) => Some((start, Some(Pos::new(l, c)))),
        None => Some((start, None)),
    }
}

/// `shellcheckOffset`: the byte offset in the text of the 1-based line and column of shellcheck. Its columns count the
/// characters of a line, and a tab moves to the next multiple of 8 (plus one).
fn shellcheck_offset(text: &str, line: i64, col: i64) -> Option<usize> {
    let b = text.as_bytes();
    let mut off = 0;
    let mut l = 1;
    while l < line {
        let i = b[off..].iter().position(|&c| c == b'\n')?;
        off += i + 1;
        l += 1;
    }
    let mut c = 1;
    while off < b.len() && b[off] != b'\n' {
        if c >= col {
            break;
        }
        let ch = text[off..].chars().next().expect("off is on a character boundary");
        if ch == '\t' {
            c += 8 - (c - 1) % 8;
        } else {
            c += 1;
        }
        off += ch.len_utf8();
    }
    Some(off)
}

impl Pass for RuleShellcheck {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(jactionlint_workflow::ast::Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = &run.run else { return Ok(()) };
        let shell = self.shell_name(run);
        let pos = run.run_pos.unwrap_or(r.pos);
        self.run_shellcheck(r, &shell, pos);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(s) = n.defaults.as_ref().and_then(|d| d.run.as_ref()).and_then(|r| r.shell.as_ref()) {
            self.job_shell = s.value.clone();
        }
        if let Some(labels) = n.runs_on.as_ref().and_then(|r| r.labels.as_ref()) {
            for label in labels {
                let l = go_to_lower(&label.value);
                // The default shell on Windows is PowerShell
                if l == "windows" || l.starts_with("windows-") {
                    self.runner_shell = "pwsh".to_string();
                    break;
                }
            }
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.job_shell.clear();
        self.runner_shell.clear();
        Ok(())
    }

    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if let Some(s) = n.defaults.as_ref().and_then(|d| d.run.as_ref()).and_then(|r| r.shell.as_ref()) {
            self.workflow_shell = s.value.clone();
        }
        Ok(())
    }

    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        self.workflow_shell.clear();
        let Some(cmd) = &self.cmd else { return Ok(()) };
        // Wait until all the processes of this rule finished
        let res = cmd.wait();
        let found = std::mem::take(&mut *self.found.lock().unwrap());
        for e in found {
            self.base.push(e);
        }
        res
    }
}

impl Rule for RuleShellcheck {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "shellcheck",
    ids: &["shellcheck"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let t = env.external.tools.shellcheck.clone();
        if env.external.shellcheck.is_empty() {
            env.skip("shellcheck command name was empty");
            t.disabled();
            env.observe(Box::new(RuleShellcheck::new(None, t)));
            return vec![];
        }
        let cmd = match env.external.proc.new_command_runner(&env.external.shellcheck, false) {
            Ok(c) => c,
            Err(e) => {
                env.skip(&e);
                t.missing();
                env.observe(Box::new(RuleShellcheck::new(None, t)));
                return vec![];
            }
        };
        t.found();
        let mut r = RuleShellcheck::new(Some(cmd), t);
        let root = env.project_root.unwrap_or("");
        match shellcheck_rc_file(&env.external.shellcheck_rc_file, env.cwd, env.config.as_deref(), root) {
            Ok(rc) => r.rcfile = rc,
            Err(e) => {
                env.err = Some(e);
                return vec![];
            }
        }
        if let Some(c) = env.config.as_deref() {
            r.extra_args = c.shellcheck.extra_args();
            r.reenable = c.shellcheck.reenable.clone().unwrap_or_default();
        }
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
