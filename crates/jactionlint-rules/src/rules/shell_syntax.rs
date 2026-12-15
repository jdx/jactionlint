//! The port of rule_shell_syntax.go: syntax errors of the script of a `run:` step, found without shellcheck.
//!
//! The script is parsed with the bash parser ([`jactionlint_shell::syntax`], the port of mvdan.cc/sh), offline, and
//! only a genuine syntax error is reported (an unclosed quote, a missing "fi" or "done", an unexpected token): see
//! [`syntax_error`]. It is the part of shellcheck that needs no installation (zizmor#2322).
//!
//! The rule is silent when:
//!
//! - shellcheck runs. It reports the same mistakes with its SC1xxx codes (see [`FACTORY`]).
//! - the shell is not bash or sh. A step without "shell:" is read only when the runner is known to be Linux or
//!   macOS: the default shell of a Windows runner is pwsh, and a runner chosen with an expression can be one.
//! - the script is not read faithfully: it has a carriage return, or the parser stops at a construct of another
//!   shell instead of at a syntax error.
//!
//! "sh" is read with the bash grammar, too, and reports only what is an error in bash. `${{ }}` expressions are
//! replaced by underscores of the same length before parsing (see [`sanitize_script_expressions`]), so the offset of
//! an error is also an offset of the script in the workflow.

use jactionlint_config::Config;
use jactionlint_shell::runscript::syntax_error;
use jactionlint_workflow::ast::{Defaults, Exec, ExecRun, Job, Pos, Runner, Step, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::pipeline_without_pipefail::{RunnerLabelKind, classify_runner_label};
use crate::support::exprs::placeholders;
use crate::support::run_context::RunContext;

/// The parts of the job which the rule reads besides the [`RunContext`].
struct JobShell {
    runs_on: Option<Runner>,
    /// The job has `defaults.run.shell`.
    defaults_shell: bool,
}

/// `RuleShellSyntax`.
pub struct RuleShellSyntax {
    base: RuleBase,
    ctx: RunContext,
    /// The workflow has `defaults.run.shell`.
    wf_defaults_shell: bool,
    job: Option<JobShell>,
}

fn has_defaults_shell(d: Option<&Defaults>) -> bool {
    d.and_then(|d| d.run.as_ref()).is_some_and(|r| r.shell.is_some())
}

impl RuleShellSyntax {
    pub fn new() -> RuleShellSyntax {
        RuleShellSyntax {
            base: RuleBase::new(
                "shell-syntax",
                "Checks for syntax errors in shell scripts at \"run:\" without shellcheck",
            ),
            ctx: RunContext::default(),
            wf_defaults_shell: false,
            job: None,
        }
    }

    /// `readsShell`: the script of the step is read: the shell is bash or sh, and the step is not one that runs under
    /// pwsh when the runner is not known.
    fn reads_shell(&self, run: &ExecRun) -> bool {
        let name = self.ctx.shell_name(run);
        if name != "bash" && name != "sh" {
            return false;
        }
        if self.has_explicit_shell(run) {
            return true;
        }
        self.job.as_ref().is_some_and(|j| known_unix_runner(j.runs_on.as_ref()))
    }

    /// `hasExplicitShell`: the shell comes from "shell:" of the step, "defaults.run.shell" of the job or of the
    /// workflow, and not from the default of the runner.
    fn has_explicit_shell(&self, run: &ExecRun) -> bool {
        run.shell.is_some() || self.job.as_ref().is_some_and(|j| j.defaults_shell) || self.wf_defaults_shell
    }

    fn shell_kind(&self, run: &ExecRun) -> String {
        let n = self.ctx.shell_name(run);
        if n.is_empty() { "bash".to_string() } else { n }
    }
}

impl Default for RuleShellSyntax {
    fn default() -> RuleShellSyntax {
        RuleShellSyntax::new()
    }
}

impl Pass for RuleShellSyntax {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.wf_defaults_shell = has_defaults_shell(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.job =
            Some(JobShell { runs_on: n.runs_on.clone(), defaults_shell: has_defaults_shell(n.defaults.as_ref()) });
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.job = None;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = run.run.as_ref().filter(|r| !r.value.is_empty()) else { return Ok(()) };
        if !self.reads_shell(run) {
            return Ok(());
        }

        // A carriage return ends a line for the YAML parser but is a character of the script for bash, which then
        // fails in other ways than the parser here would say.
        if r.value.contains(['\r', '\0']) {
            return Ok(());
        }
        // an expression which cannot be delimited: the text is not what the shell gets
        let Some(src) = sanitize_script_expressions(r) else { return Ok(()) };
        let Some(perr) = syntax_error(&src) else { return Ok(()) };

        let mut loc = run.run_pos.unwrap_or(r.pos);
        // The line is counted in the script as written: the placeholders have the length of the expressions but not
        // their line breaks, so the sanitized text can have fewer lines
        let line = r.value.as_bytes()[..perr.offset].iter().filter(|&&b| b == b'\n').count() + 1;
        if let Some((l, c)) = r.value_at(perr.offset) {
            loc = Pos::new(l, c);
        } else if r.literal {
            loc.line = r.pos.line + line;
        }
        let msg = format!(
            "syntax error in the {} script of this step (line {line} of the script): {}. found by the built-in parser because shellcheck did not run",
            self.shell_kind(run),
            perr.text
        );
        self.base.report_id("shell-syntax", loc, msg);
        Ok(())
    }
}

impl Rule for RuleShellSyntax {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `sanitizeScriptExpressions`: replaces each `${{ }}` expression of the script with underscores of the same byte
/// length, so that an offset of the result is an offset of the script. The end of an expression is found by the lexer
/// of the expressions, as the rule `expression` does, so a "}}" inside a string literal ('}}') does not end it. `None`
/// when an expression cannot be delimited (it is not closed or does not parse): then the text between the expressions
/// is not known, and the script is not read. `sanitize_expressions_in_script`, which the integration of shellcheck
/// uses, closes an expression at the first "}}"; it is left as it is because shellcheck's output depends on it.
pub(crate) fn sanitize_script_expressions(s: &Str) -> Option<String> {
    let value = s.value.as_str();
    let c = placeholders(s);
    if c.failed {
        return None;
    }
    if c.list.is_empty() {
        return (!value.contains("${{")).then(|| value.to_string());
    }
    let mut b = value.as_bytes().to_vec();
    for p in &c.list {
        let end = p.after + p.n;
        let start = p.after.checked_sub(3)?;
        if end > b.len() || end - start < "${{}}".len() || &value.as_bytes()[end - 2..end] != b"}}" {
            return None;
        }
        b[start..end].fill(b'_');
    }
    let out = String::from_utf8(b).ok()?;
    (!out.contains("${{")).then_some(out)
}

/// `knownUnixRunner`: every label of runs-on is written out (no expression and no runner group), none of them is a
/// Windows runner and at least one says Linux or macOS. It is stricter than the check of pipeline-without-pipefail,
/// which reads a matrix: a script that is no bash is a mistake on Linux, but it is a pwsh script on the Windows leg of
/// a matrix, so the rule reads only a job whose runner it can name.
fn known_unix_runner(r: Option<&Runner>) -> bool {
    let Some(r) = r else { return false };
    let labels = r.labels.as_deref().unwrap_or_default();
    if r.labels_expr.is_some() || r.group.is_some() || labels.is_empty() {
        return false;
    }
    let mut unix = false;
    for l in labels {
        if l.contains_expression() {
            return false;
        }
        match classify_runner_label(&l.value) {
            RunnerLabelKind::Windows => return false,
            RunnerLabelKind::Unix => unix = true,
            RunnerLabelKind::Unknown => {}
        }
    }
    unix
}

/// shellcheck is not ported yet (step 9), so it never runs, as in v2 when its command is missing or empty. Step 9
/// removes this constant, and the factory then stays silent when shellcheck runs.
const SHELLCHECK_PORTED: bool = false;

fn rule_enabled(env: &RuleEnv<'_>, id: &str) -> bool {
    match &env.config {
        Some(c) => c.rule_enabled(id),
        None => Config::default().rule_enabled(id),
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "shell-syntax",
    ids: &["shell-syntax"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "shell-syntax") {
            return vec![];
        }
        // shellcheck reports the same mistakes (SC1xxx) when it runs. The factory of shellcheck runs before this one
        // and records that it could not be created; a rule which is switched off in the configuration still runs the
        // command, but its findings are dropped, so the built-in parser is needed then too.
        if SHELLCHECK_PORTED && !env.skipped.contains("shellcheck") && rule_enabled(env, "shellcheck") {
            return vec![];
        }
        vec![Box::new(RuleShellSyntax::new())]
    },
};

#[cfg(test)]
mod tests;
