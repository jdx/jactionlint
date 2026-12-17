//! The port of rule_environment_file_redirect.go: a `run:` script which writes to the environment files of the
//! runner in a way that loses the data. It reports, with the one ID "environment-file-redirect":
//!
//! - a redirect or `tee` to the bare word GITHUB_OUTPUT, GITHUB_ENV, GITHUB_PATH, GITHUB_STEP_SUMMARY or GITHUB_STATE
//!   (`echo "a=b" >> GITHUB_OUTPUT`). The word is a file name, not the variable, so the shell writes a file of that
//!   name in the working directory and the runner never sees it. The fix writes `"$GITHUB_OUTPUT"`.
//! - a `>` (or `tee` without `-a`) to the file of one of them after the same script has already written to it: `>`
//!   truncates the file, so what the script wrote before is lost. Each step gets new files, so a lone `>` is harmless
//!   and is not reported. The fix (unsafe, because the reset may be meant) writes `>>`.
//!
//! PowerShell (`$env:GITHUB_OUTPUT`) and cmd (`%GITHUB_OUTPUT%`) scripts are not analyzed.

use std::collections::HashSet;

use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_shell::runscript::Redirect;
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::quote;
use crate::support::run_context::{AnalyzedRun, RunContext};
use crate::support::source::SourceIndex;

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
    src: Option<SourceIndex>,
}

fn no_fix(reason: &str) -> Option<NoFix> {
    Some(NoFix { code: NoFixCode::UnsupportedShape, reason: reason.to_string(), option: String::new() })
}

impl RuleEnvironmentFileRedirect {
    /// `NewRuleEnvironmentFileRedirect`. The source of the file lets the rule attach fixes to its findings. It can be
    /// `None`.
    pub fn new(src: Option<&[u8]>) -> RuleEnvironmentFileRedirect {
        RuleEnvironmentFileRedirect {
            base: RuleBase::new(
                ID,
                "Checks for writes to GITHUB_OUTPUT and the other environment files that lose the data at \"run:\"",
            ),
            ctx: RunContext::default(),
            src: src.map(SourceIndex::new),
        }
    }

    /// `bareWord`: reports a redirect to the word GITHUB_OUTPUT, which is a file of that name.
    fn bare_word(&mut self, a: &AnalyzedRun<'_>, r: &Redirect) {
        let target = r.target.as_ref().expect("the caller checks the target");
        let name = &target.value;
        let (start, end) = (a.pos(target.loc.offset), a.pos(target.loc.end));
        let (fix, why) = self.bare_word_fix(a, target);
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
        e.fix = fix;
        e.no_fix = why;
    }

    /// The fix of [`Self::bare_word`], which adds the `$` in front of the name, inside the quotes when the word is double
    /// quoted, or the reason why there is none.
    fn bare_word_fix(
        &self,
        a: &AnalyzedRun<'_>,
        w: &jactionlint_shell::runscript::Word,
    ) -> (Option<Fix>, Option<NoFix>) {
        let name = &w.value;
        if w.raw != *name && w.raw != format!("\"{name}\"") {
            return (None, no_fix("the name is quoted in a way the fix does not edit, add the $ by hand"));
        }
        let prefix = usize::from(w.raw != *name);
        let p = a.with_origin(|s, o| s.position(o, w.loc.offset + prefix));
        let not_exact = || (None, no_fix("the position of the name in the file is not exact, add the $ by hand"));
        let Some(src) = self.src.as_ref().filter(|_| p.exact) else { return not_exact() };
        let Some(off) = src.offset(p.line, p.col).filter(|&off| src.matches(off, name)) else { return not_exact() };
        let Some(dollar) = src.sites().at(off).and_then(|site| site.insert("$")) else {
            return (None, no_fix("the scalar cannot hold the text of the fix, add the $ by hand"));
        };
        let fix = Fix {
            description: format!("Write ${name}"),
            unsafe_: false,
            edits: vec![TextEdit { start: off, end: off, new_text: dollar }],
        };
        (Some(fix), None)
    }

    /// `truncation`: reports a `>` to a file which the script has written to before.
    fn truncation(&mut self, a: &AnalyzedRun<'_>, r: &Redirect, name: &str) {
        let (start, end) = match (&r.target, r.tee) {
            (Some(t), true) => (a.pos(t.loc.offset), a.pos(t.loc.end)),
            _ => (a.pos(r.loc.offset), a.pos(r.loc.end)),
        };
        let op = if r.tee { "`tee` without `-a`" } else { "`>`" };
        let append = if r.tee { "`tee -a`" } else { "`>>`" };
        let fix = self.truncation_fix(a, r);
        let e = self.base.error_id_at(
            ID,
            start,
            format!(
                "{op} empties ${name} before it writes, so what this script wrote to it before is lost. append with {append}"
            ),
        );
        e.end_line = end.line;
        e.end_column = end.col;
        match fix {
            Some(f) => e.fix = Some(f),
            None => {
                e.no_fix = no_fix(
                    "the redirect is not a plain `>` that the fix can edit exactly, append with `>>` (or `tee -a`) by hand",
                )
            }
        }
    }

    /// The fix of [`Self::truncation`], which turns a plain `>` of the script into `>>`. Only a plain `>` of the script
    /// is edited; anything else is appended to by hand.
    fn truncation_fix(&self, a: &AnalyzedRun<'_>, r: &Redirect) -> Option<Fix> {
        if r.tee || r.op != ">" || !r.fd.is_empty() {
            return None;
        }
        let src = self.src.as_ref()?;
        let p = a.with_origin(|s, o| s.position(o, r.loc.offset));
        if !p.exact {
            return None;
        }
        let off = src.offset(p.line, p.col)?;
        if !src.matches(off, ">") || [">>", ">|", ">&"].iter().any(|t| src.matches(off, t)) {
            return None;
        }
        // the reset may be meant, so the fix is not applied unless it is asked for
        Some(Fix {
            description: "Append with >>".to_string(),
            unsafe_: true,
            edits: vec![TextEdit { start: off, end: off + 1, new_text: ">>".to_string() }],
        })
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
    new: |env| vec![Box::new(RuleEnvironmentFileRedirect::new(Some(env.src)))],
};

#[cfg(test)]
mod tests;
