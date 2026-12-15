//! The port of rule_environment_file_redirect.go: a `run:` script which writes to the environment files of the
//! runner in a way that loses the data. It reports, with the one ID "environment-file-redirect":
//!
//! - a redirect or `tee` to the bare word GITHUB_OUTPUT, GITHUB_ENV, GITHUB_PATH, GITHUB_STEP_SUMMARY or GITHUB_STATE
//!   (`echo "a=b" >> GITHUB_OUTPUT`). The word is a file name, not the variable, so the shell writes a file of that
//!   name in the working directory and the runner never sees it.
//! - a `>` (or `tee` without `-a`) to the file of one of them after the same script has already written to it: `>`
//!   truncates the file, so what the script wrote before is lost. Each step gets new files, so a lone `>` is harmless
//!   and is not reported.
//!
//! PowerShell (`$env:GITHUB_OUTPUT`) and cmd (`%GITHUB_OUTPUT%`) scripts are not analyzed.
//!
//! v2 attaches fixes to both findings (`$` in front of the bare word, `>>` for the `>`); they wait for step 11.

use std::collections::HashSet;

use jactionlint_shell::runscript::Redirect;
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::quote;
use crate::support::run_context::{AnalyzedRun, RunContext};

const ID: &str = "environment-file-redirect";

/// `runnerFiles`: the environment files of the runner, which a step finds in the variable of the same name.
const RUNNER_FILES: [&str; 5] = ["GITHUB_OUTPUT", "GITHUB_ENV", "GITHUB_PATH", "GITHUB_STEP_SUMMARY", "GITHUB_STATE"];

fn is_runner_file(name: &str) -> bool {
    RUNNER_FILES.contains(&name)
}

/// `RuleEnvironmentFileRedirect`.
pub struct RuleEnvironmentFileRedirect {
    base: RuleBase,
    ctx: RunContext,
}

impl RuleEnvironmentFileRedirect {
    pub fn new() -> RuleEnvironmentFileRedirect {
        RuleEnvironmentFileRedirect {
            base: RuleBase::new(
                ID,
                "Checks for writes to GITHUB_OUTPUT and the other environment files that lose the data at \"run:\"",
            ),
            ctx: RunContext::default(),
        }
    }

    /// `bareWord`: reports a redirect to the word GITHUB_OUTPUT, which is a file of that name.
    fn bare_word(&mut self, a: &AnalyzedRun<'_>, r: &Redirect) {
        let target = r.target.as_ref().expect("the caller checks the target");
        let name = &target.value;
        let (start, end) = (a.pos(target.loc.offset), a.pos(target.loc.end));
        let e = self.base.error_id_at(
            ID,
            start,
            format!(
                "writing to {} creates a file with that name in the working directory, because without a `$` it is not the variable: the runner never sees it, so nothing is {}. write `\"${name}\"`",
                quote(name),
                runner_file_effect(name)
            ),
        );
        e.end_line = end.line;
        e.end_column = end.col;
        // TODO(step 11): the fix adds the `$` in front of the name (inside the quotes when the word is double quoted),
        // with a NoFix when the word is quoted otherwise or its place in the file is not exact
    }

    /// `truncation`: reports a `>` to a file which the script has written to before.
    fn truncation(&mut self, a: &AnalyzedRun<'_>, r: &Redirect, name: &str) {
        let (start, end) = match (&r.target, r.tee) {
            (Some(t), true) => (a.pos(t.loc.offset), a.pos(t.loc.end)),
            _ => (a.pos(r.loc.offset), a.pos(r.loc.end)),
        };
        let op = if r.tee { "`tee` without `-a`" } else { "`>`" };
        let append = if r.tee { "`tee -a`" } else { "`>>`" };
        let e = self.base.error_id_at(
            ID,
            start,
            format!(
                "{op} empties ${name} before it writes, so what this script wrote to it before is lost. append with {append}"
            ),
        );
        e.end_line = end.line;
        e.end_column = end.col;
        // TODO(step 11): an unsafe fix turns a plain `>` of the script into `>>`; anything else gets a NoFix
    }
}

impl Default for RuleEnvironmentFileRedirect {
    fn default() -> RuleEnvironmentFileRedirect {
        RuleEnvironmentFileRedirect::new()
    }
}

/// `truncates`: the redirect empties the file before it writes.
fn truncates(r: &Redirect) -> bool {
    if r.tee {
        return !r.append;
    }
    matches!(r.op.as_str(), ">" | ">|" | "&>")
}

/// `runnerFileEffect`.
fn runner_file_effect(name: &str) -> &'static str {
    match name {
        "GITHUB_OUTPUT" => "set as an output of the step",
        "GITHUB_ENV" => "set as an environment variable of the next steps",
        "GITHUB_PATH" => "added to the PATH of the next steps",
        "GITHUB_STEP_SUMMARY" => "shown in the summary of the job",
        _ => "saved as the state of the step",
    }
}

impl Pass for RuleEnvironmentFileRedirect {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        if !run.run.as_ref().is_some_and(|r| r.value.contains("GITHUB_")) {
            return Ok(());
        }
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        let s = &a.script;
        // The variables the script sets itself have another meaning there
        let assigned: HashSet<&str> =
            s.assignments.iter().map(|x| x.name.as_str()).filter(|n| is_runner_file(n)).collect();
        // the files the script has certainly written to so far
        let mut written: HashSet<String> = HashSet::new();
        for r in &s.redirects {
            if !r.write {
                continue;
            }
            let Some(target) = &r.target else { continue };
            if target.literal() && is_runner_file(&target.value) {
                self.bare_word(&a, r);
                continue;
            }
            let Some(name) = target.var() else { continue };
            if !is_runner_file(name) || assigned.contains(name) {
                continue;
            }
            if written.contains(name) && truncates(r) {
                self.truncation(&a, r, name);
            }
            // A write which may not happen (in a branch, a loop, a function) or happens in another process does not
            // make the later `>` lose data for sure
            if r.cmd.is_some_and(|c| !s.commands[c].cond) {
                written.insert(name.to_string());
            }
        }
        Ok(())
    }
}

impl Rule for RuleEnvironmentFileRedirect {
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
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleEnvironmentFileRedirect::new())],
};

#[cfg(test)]
mod tests;
