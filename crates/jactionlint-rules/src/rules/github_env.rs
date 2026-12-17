//! The port of rule_github_env.go: dangerous writes to the files $GITHUB_ENV and $GITHUB_PATH in `run:` scripts.
//!
//! What is written to $GITHUB_ENV becomes the environment of every later step of the job, so a value an outsider
//! controls can set LD_PRELOAD or NODE_OPTIONS (a newline in the value is enough to add another variable) and run
//! code. A directory added to $GITHUB_PATH can shadow the executables of the runner. The rule reports
//!
//!   - "github-env": a write of a value that is not a literal in a workflow started by pull_request_target or
//!     workflow_run, which run with secrets and a write token while the event may come from a fork, and
//!   - a write of a value that is known to come from an outsider (an untrusted context or an environment variable
//!     holding one), whatever the trigger.
//!
//! Scripts of bash and sh are analyzed with the run-script analyzer, scripts of pwsh, powershell and cmd by matching
//! their lines. The judgement of the values is [`Flow`](super::taint::Flow), whose documentation has the invariant.

use jactionlint_shell::runscript::Position;
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Pos, Step, Workflow};

use super::taint::flow::{RE_EXPRESSION_SPAN, describe_untrusted, dest_of};
use super::taint::run_exprs::exprs_in;
use super::taint::{Data, DataKind, Flow, FlowOptions, GoRe, StepCursor, go_regex, quote};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::run_context::{RunContext, script_origin};

/// `RuleGitHubEnv`.
pub struct RuleGitHubEnv {
    base: RuleBase,
    ctx: RunContext,
    cursor: StepCursor,
    action: bool,
}

impl RuleGitHubEnv {
    pub fn new() -> RuleGitHubEnv {
        RuleGitHubEnv {
            base: RuleBase::new("github-env", "Checks for dangerous writes to GITHUB_ENV and GITHUB_PATH at \"run:\""),
            ctx: RunContext::default(),
            cursor: StepCursor::default(),
            action: false,
        }
    }
}

impl Default for RuleGitHubEnv {
    fn default() -> RuleGitHubEnv {
        RuleGitHubEnv::new()
    }
}

/// `privileged`: the workflow runs with secrets and a write token for events that may come from a fork, and the
/// event.
fn privileged(ctx: &RunContext) -> Option<&'static str> {
    ["pull_request_target", "workflow_run"].into_iter().find(|t| ctx.has_trigger(&[t]))
}

/// `emit`: reports the write to dest when it is dangerous in this workflow.
fn emit(base: &mut RuleBase, ctx: &RunContext, d: &Data, dest: &str, start: Pos, end: Pos) {
    let (what, effect) = if dest == "$GITHUB_PATH" {
        (
            "a directory",
            "an attacker who controls the directory can shadow executables such as ssh and run code in the next steps",
        )
    } else {
        (
            "a value",
            "an attacker who controls the value can set LD_PRELOAD or NODE_OPTIONS (a newline adds another variable) and run code in the next steps",
        )
    };
    match d.kind {
        DataKind::Untrusted => {
            let src = describe_untrusted(d);
            let e = base.error_id_at(
                "github-env",
                start,
                format!(
                    "untrusted input {src} is written to {dest}. {effect}. do not write input that an outsider controls to {dest}; validate it first, or pass it to the next step with $GITHUB_OUTPUT (only a value without line breaks, or one between a delimiter that nobody can guess, is safe there: see output-clobbering)"
                ),
            );
            e.end_line = end.line;
            e.end_column = end.col;
            e.retired_id = "github-env-untrusted-input".to_string();
        }
        DataKind::Unknown => {
            let Some(trigger) = privileged(ctx) else { return };
            let e = base.error_id_at(
                "github-env",
                start,
                format!(
                    "{what} that is not a literal is written to {dest} in a workflow triggered by {}, which runs with secrets and a write token for events that may come from a fork. {effect}. write only literal values and values computed from trusted sources, or pass state with $GITHUB_OUTPUT (only a value without line breaks, or one between a delimiter that nobody can guess, is safe there: see output-clobbering)",
                    quote(trigger)
                ),
            );
            e.end_line = end.line;
            e.end_column = end.col;
        }
        DataKind::Literal => {}
    }
}

/// `checkBash`.
fn check_bash(base: &mut RuleBase, f: &mut Flow<'_>, run: &ExecRun) {
    let Some(a) = f.ctx.script(Some(run)) else { return };
    let s = &a.script;
    f.errexit = f.ctx.shell_errexit(run);
    for w in s.writes_to(&["GITHUB_ENV", "GITHUB_PATH"]) {
        f.dest = dest_of(&w.var);
        f.at = w.redirect.loc.offset;
        f.in_loop = w.producers.iter().any(|&c| s.commands[c].loop_body || s.commands[c].in_func);
        let d = f.judge_write(s, &w);
        let r = w.redirect;
        emit(base, f.ctx, &d, &format!("${}", w.var), a.pos(r.loc.offset), a.pos(r.loc.end));
    }
}

static RE_PWSH_ENV_FILE: GoRe = GoRe::new(|| go_regex(r"(?i)\$\{?env:GITHUB_(ENV|PATH)\}?"));
static RE_CMD_ENV_FILE: GoRe = GoRe::new(|| go_regex(r"(?i)%GITHUB_(ENV|PATH)%"));
static RE_PWSH_WRITER: GoRe =
    GoRe::new(|| go_regex(r"(?i)(>>?|\bout-file\b|\badd-content\b|\bset-content\b|\btee-object\b)"));

/// `checkLines`: looks for writes to the environment files line by line in the scripts of shells the analyzer does
/// not parse. A line is a write when it mentions the file together with a redirection or a cmdlet that writes.
fn check_lines(base: &mut RuleBase, f: &mut Flow<'_>, run: &ExecRun) {
    let Some(r) = &run.run else { return };
    let shell = f.ctx.shell_name(run);
    let re = if shell == "cmd" { &RE_CMD_ENV_FILE } else { &RE_PWSH_ENV_FILE };
    let origin = script_origin(r, None);
    let mut line_off = 0;
    for (i, line) in r.value.split('\n').enumerate() {
        let off = line_off;
        line_off += line.len() + 1;
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(m) = re.captures(line) else { continue };
        if shell == "cmd" {
            if !line.contains('>') {
                continue;
            }
        } else if !RE_PWSH_WRITER.is_match(line) {
            continue;
        }
        let (m0, g) = (m.get(0).unwrap(), m.get(1).unwrap());
        let dest = format!("$GITHUB_{}", g.as_str().to_ascii_uppercase());
        // only what the script does before the write can change the value it writes
        let before = &r.value[..off + m0.start()];
        let d = judge_line(f, &shell, before, &format!("{}{}", &line[..m0.start()], &line[m0.end()..]));
        let mut start = origin.map(i + 1, m0.start() + 1);
        let mut end = origin.map(i + 1, m0.end() + 1);
        if let Some((l, c)) = r.value_at(off + m0.start()) {
            start = Position { line: l, col: c, exact: true };
            if let Some((l, c)) = r.value_at(off + m0.end()) {
                end = Position { line: l, col: c, exact: true };
            }
        }
        emit(base, f.ctx, &d, &dest, Pos::new(start.line, start.col), Pos::new(end.line, end.col));
    }
}

/// `judgeLine`: judges what a line of pwsh or cmd writes: the line is a literal when it has no variable, no
/// subexpression and no expression apart from the file it writes to. A variable of the environment (`$env:NAME`,
/// `%NAME%`) whose value in the workflow is an outsider's input makes the line untrusted, unless the script sets or
/// checks the variable before the write (`before`: the script up to the file the line names); any other variable
/// leaves it unknown.
fn judge_line(f: &mut Flow<'_>, shell: &str, before: &str, rest: &str) -> Data {
    let mut d = f.judge_expr_list(&exprs_in(rest), 0);
    if d.is_untrusted() {
        return d;
    }
    let refs = if shell == "cmd" { cmd_env_refs(rest) } else { pwsh_env_refs(rest) };
    for name in refs {
        if !env_var_changed(shell, before, &name) {
            let ed = f.judge_initial(&name, 0);
            if ed.is_untrusted() {
                return ed;
            }
        }
    }
    let stripped = RE_EXPRESSION_SPAN.replace_all(rest, "");
    if stripped.contains(['$', '%', '`', '(']) {
        d = d.worse(Data::of(DataKind::Unknown));
    }
    d
}

/// A comparison right after a variable: the line tests the value and does not write it.
static RE_PWSH_COMPARISON: GoRe = GoRe::new(|| {
    go_regex(r"(?i)^\s*-[ci]?(?:eq|ne|gt|ge|lt|le|like|notlike|match|notmatch|contains|notcontains|in|notin)\b")
});

/// The names of the variables of the environment that a line of pwsh expands: `$env:NAME` or `${env:NAME}` outside
/// single quotes and not escaped with a backtick, and not compared with something.
fn pwsh_env_refs(line: &str) -> Vec<String> {
    let b = line.as_bytes();
    let (mut single, mut double) = (false, false);
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'`' if !single => i += 1,
            b'$' if !single => {
                let braced = b.get(i + 1) == Some(&b'{');
                let at = i + 1 + braced as usize;
                if line.get(at..at + 4).is_some_and(|p| p.eq_ignore_ascii_case("env:")) {
                    let start = at + 4;
                    let mut end = start;
                    while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                        end += 1;
                    }
                    let closed = !braced || b.get(end) == Some(&b'}');
                    let after = end + braced as usize;
                    if end > start && closed && !RE_PWSH_COMPARISON.is_match(&line[after..]) {
                        out.push(line[start..end].to_string());
                    }
                    i = after;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// The names of the variables that a line of cmd expands with `%NAME%`, not compared with something (`==`). `%%` is a
/// percent sign in a batch file.
fn cmd_env_refs(line: &str) -> Vec<String> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        if b.get(i + 1) == Some(&b'%') {
            i += 2;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
            end += 1;
        }
        if end > start && b.get(end) == Some(&b'%') {
            if !line[end + 1..].trim_start_matches('"').trim_start().starts_with("==") {
                out.push(line[start..end].to_string());
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
    out
}

/// The script sets the variable of the environment, or checks it with a pattern, so the value it writes may not be
/// the one of the workflow.
fn env_var_changed(shell: &str, script: &str, name: &str) -> bool {
    let re = if shell == "cmd" {
        format!(r#"(?i)\bset\s+(?:/[ap]\s+)?"?{name}\s*=|%{name}%.*\bfindstr\b|\bfindstr\b.*%{name}%"#)
    } else {
        format!(
            r"(?i)\$\{{?env:{name}\}}?\s*[-+*/]?=|\b(?:set|new|remove|clear)-item\b.*\benv:{name}\b|env:{name}\b.*(?:match|replace)|(?:match|replace).*env:{name}\b"
        )
    };
    go_regex(&re).is_match(script)
}

impl Pass for RuleGitHubEnv {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.action = n.action.is_some();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.cursor.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.cursor.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.cursor.visit_step();
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        if run.run.is_none() {
            return Ok(());
        }
        let mut f = Flow::new(&self.ctx, &self.cursor, n, self.action, FlowOptions::default());
        match self.ctx.shell_name(run).as_str() {
            "bash" | "sh" => check_bash(&mut self.base, &mut f, run),
            "pwsh" | "powershell" | "cmd" => check_lines(&mut self.base, &mut f, run),
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleGitHubEnv {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `RuleEnabled` of the configuration of the file, which a factory asks before it creates its rule.
pub(crate) fn rule_enabled(env: &RuleEnv<'_>, id: &str) -> bool {
    match &env.config {
        Some(c) => c.rule_enabled(id),
        None => jactionlint_config::Config::default().rule_enabled(id),
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "github-env",
    ids: &["github-env"],
    action: ActionScope::CallerDependent,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "github-env") {
            return vec![];
        }
        vec![Box::new(RuleGitHubEnv::new())]
    },
};

#[cfg(test)]
mod tests;
