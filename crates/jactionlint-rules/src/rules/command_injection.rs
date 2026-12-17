//! The port of rule_command_injection.go: input that an outsider controls and that a script runs as code after it
//! was moved out of the `${{ }}` expression into an environment variable.
//!
//! The advice for template injection is to pass the input to the script as `env:` and to read it as `"$BODY"`. That
//! is safe as long as the shell only expands the variable. It is not when the script parses the value again:
//!
//!   - `eval "$BODY"` and `source <(echo "$BODY")` run the value;
//!   - `bash -c "echo $BODY"` (any shell with -c, also behind docker, sudo or xargs) parses the command string after
//!     the variable was expanded into it, so a `;` or `$(...)` in the value runs. `bash -c 'echo "$1"' _ "$BODY"`
//!     passes the value as data and is fine;
//!   - `$CMD` as the name of a command runs the program that the value names;
//!   - `echo "$BODY" | bash` and `bash <<< "$BODY"` run the value from the input of the shell;
//!   - `xargs -I{} sh -c 'echo {}'` puts each line of its input into the command string of the shell;
//!   - `python -c "...$BODY..."`, `node -e` and `perl -e` run an inline program with the value in its text;
//!   - in the script of actions/github-script, `execSync(`echo ${process.env.BODY}`)`, `exec.exec(process.env.X)`
//!     and the other calls of child_process that go through a shell (see the module `javascript`).
//!
//! A plain `"$BODY"` as an argument of a command is not reported (that is argument injection at most), and neither
//! is a value that the script validated or cut down to harmless characters before, or quoted with `printf %q` or
//! `${v@Q}`. The judgement of the value is the one of github-env ([`Flow`]). What differs is the destination: a value
//! is safe for a shell only when it is cut down to a character set ([`DEST_SHELL`]). An expression written in the
//! script itself is not judged: template-injection reports it. `inputs.*` of a composite action is not judged
//! either, as an action may take a command on purpose.

mod javascript;

use std::sync::Arc;

use jactionlint_shell::runscript::{Command, Pipeline, Script, Word};
use jactionlint_workflow::ast::{Exec, ExecAction, ExecRun, Job, Pos, Step, Str, Workflow};

use super::github_env::rule_enabled;
use super::taint::flow::describe_untrusted;
use super::taint::sanitize::{DEST_SHELL, command_sanitizes, keeps_sanitized};
use super::taint::{Data, Flow, FlowOptions, StepCursor};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::posture::step_action;
use crate::support::run_context::RunContext;

/// `RuleCommandInjection`.
pub struct RuleCommandInjection {
    base: RuleBase,
    ctx: RunContext,
    cursor: StepCursor,
    action: bool,
}

/// What the flow of the rule judges: `RuleGitHubEnv{dest: destShell, varsOnly: true, skipInputs: true}`.
const OPTIONS: FlowOptions =
    FlowOptions { vars_only: true, skip_inputs: true, multiline_only: false, free_text_only: false };

impl RuleCommandInjection {
    pub fn new() -> RuleCommandInjection {
        RuleCommandInjection {
            base: RuleBase::new(
                "command-injection",
                "Checks for input that an outsider controls and that a script runs as shell or JavaScript code",
            ),
            ctx: RunContext::default(),
            cursor: StepCursor::default(),
            action: false,
        }
    }
}

impl Default for RuleCommandInjection {
    fn default() -> RuleCommandInjection {
        RuleCommandInjection::new()
    }
}

/// `ciSink`: a command that runs text as code, and the word of that text.
struct CiSink {
    /// The end of the word that holds the code, or of the command when the input is not a word.
    end: usize,
    d: Data,
    /// How the code reaches the shell; it chooses the message.
    kind: &'static str,
    /// The command in the message: `eval`, `bash -c`.
    what: String,
}

/// `checkScript`.
fn check_script(base: &mut RuleBase, f: &mut Flow<'_>, run: &ExecRun) {
    let Some(a) = f.ctx.script(Some(run)) else { return };
    let s = &a.script;
    f.errexit = f.ctx.shell_errexit(run);
    for c in &s.commands {
        if c.decl {
            continue;
        }
        let Some(sink) = sink_of(f, s, c) else { continue };
        let e = base.error_id_at("command-injection", a.pos(c.loc.offset), ci_message(&sink));
        let end = a.pos(sink.end);
        e.end_line = end.line;
        e.end_column = end.col;
    }
}

/// `judge`: judges a word of the command at the place of the command. Only an untrusted input counts: a value that
/// is merely unknown (the output of a command, a variable of the script that nothing set) is not reported.
fn judge(f: &mut Flow<'_>, s: &Script, c: &Command, w: &Word) -> Data {
    f.at = c.loc.offset;
    f.in_loop = c.loop_body || c.in_func;
    f.dest = DEST_SHELL;
    let d = f.judge_word(s, w, 0);
    if d.is_untrusted() { d } else { Data::default() }
}

fn sink(end: usize, d: Data, kind: &'static str, what: impl Into<String>) -> Option<CiSink> {
    Some(CiSink { end, d, kind, what: what.into() })
}

/// `sinkOf`: the way the command runs untrusted text as code, `None` if it does not.
fn sink_of(f: &mut Flow<'_>, s: &Script, c: &Command) -> Option<CiSink> {
    if c.name == "eval" {
        for a in &c.args {
            let d = judge(f, s, c, a);
            if d.is_untrusted() {
                return sink(a.loc.end, d, "code", "eval");
            }
        }
        return None;
    }
    if c.name == "source" || c.name == "." {
        return source_sink(f, s, c);
    }
    if let Some((shell, str)) = c.shell_string() {
        return shell_string_sink(f, s, c, &shell, &str);
    }
    if c.is_shell() {
        return shell_input_sink(f, s, c);
    }
    if let Some((interp, code)) = c.inline_code() {
        let d = judge(f, s, c, &code);
        if d.is_untrusted() {
            return sink(code.loc.end, d, "inline", format!("{interp} {}", inline_flag_of(c, &code)));
        }
        return None;
    }
    if c.name_word.is_some() && c.name.is_empty() {
        return command_position_sink(f, s, c);
    }
    None
}

/// `inlineFlagOf`: the option that precedes the program text.
fn inline_flag_of(c: &Command, code: &Arc<Word>) -> String {
    for (i, w) in c.words.iter().enumerate() {
        if Arc::ptr_eq(w, code) {
            if i > 0 && c.words[i - 1].value.starts_with('-') {
                return c.words[i - 1].value.clone();
            }
            return w.value.split('=').next().unwrap_or_default().to_string();
        }
    }
    "-c".to_string()
}

/// `shellStringSink`: the command string of `sh -c STRING` is parsed by the shell after the outer shell expanded it.
/// For xargs, the replacement string `{}` of -I puts a line of the input into it.
fn shell_string_sink(f: &mut Flow<'_>, s: &Script, c: &Command, shell: &str, str: &Word) -> Option<CiSink> {
    let what = if c.name == "xargs" { format!("xargs {shell} -c") } else { format!("{shell} -c") };
    let d = judge(f, s, c, str);
    if d.is_untrusted() {
        return sink(str.loc.end, d, "string", what);
    }
    if c.name == "xargs" {
        let repl = c.replace_string();
        if !repl.is_empty() && str.value.contains(&repl) {
            let d = stdin_input(f, s, c);
            if d.is_untrusted() {
                return sink(str.loc.end, d, "xargs", what);
            }
        }
    }
    None
}

/// `sourceSink`: `source <(echo "$BODY")` and `. /dev/stdin <<< "$BODY"`.
fn source_sink(f: &mut Flow<'_>, s: &Script, c: &Command) -> Option<CiSink> {
    for w in &c.positional {
        if w.proc_subst {
            let d = judge(f, s, c, w);
            if d.is_untrusted() {
                return sink(w.loc.end, d, "code", c.name.clone());
            }
        }
    }
    if c.reads_stdin() {
        let d = stdin_input(f, s, c);
        if d.is_untrusted() {
            return sink(c.loc.end, d, "stdin", format!("{} /dev/stdin", c.name));
        }
    }
    None
}

/// `shellInputSink`: a shell that reads its program from a pipe, a here string or document, or a process
/// substitution.
fn shell_input_sink(f: &mut Flow<'_>, s: &Script, c: &Command) -> Option<CiSink> {
    for w in &c.positional {
        if w.proc_subst {
            let d = judge(f, s, c, w);
            if d.is_untrusted() {
                return sink(w.loc.end, d, "stdin", c.name.clone());
            }
        }
    }
    if !c.reads_stdin() {
        return None;
    }
    let d = stdin_input(f, s, c);
    if d.is_untrusted() {
        return sink(c.loc.end, d, "stdin", c.name.clone());
    }
    None
}

/// `stdinInput`: judges what the command gets on its standard input: a here string, an unquoted here document, and
/// the arguments of the earlier stages of its pipeline up to the last one that cuts the data down to a character
/// set.
fn stdin_input(f: &mut Flow<'_>, s: &Script, c: &Command) -> Data {
    f.at = c.loc.offset;
    f.in_loop = c.loop_body || c.in_func;
    f.dest = DEST_SHELL;
    for &r in &c.redirects {
        let r = &s.redirects[r];
        if r.op == "<<<"
            && let Some(t) = &r.target
        {
            let d = judge(f, s, c, t);
            if d.is_untrusted() {
                return d;
            }
        } else if let Some(h) = &r.heredoc
            && !h.quoted
        {
            let d = f.judge_heredoc(s, h);
            if d.is_untrusted() {
                return d;
            }
        }
    }
    let Some(p) = c.pipeline else { return Data::default() };
    if c.stage == 0 {
        return Data::default();
    }
    let p = &s.pipelines[p];
    for i in (0..c.stage).rev() {
        for &sc in &p.stages[i].commands {
            // a stage that cuts the text down to a set makes it safe only if no later stage up to the shell can
            // bring other characters back (a decoder, an interpreter)
            if command_sanitizes(&s.commands[sc], DEST_SHELL).satisfies(DEST_SHELL) && !rewrites_after(s, p, i, c.stage)
            {
                return Data::default();
            }
        }
        for &sc in &p.stages[i].commands {
            let sc = &s.commands[sc];
            for a in &sc.args {
                let d = judge(f, s, sc, a);
                if d.is_untrusted() {
                    return d;
                }
            }
            for &r in &sc.redirects {
                let r = &s.redirects[r];
                if r.op == "<<<"
                    && let Some(t) = &r.target
                {
                    let d = judge(f, s, sc, t);
                    if d.is_untrusted() {
                        return d;
                    }
                } else if let Some(h) = &r.heredoc
                    && !h.quoted
                {
                    // `cat <<EOF | bash`: the text of the here document is what the shell runs
                    let d = f.judge_heredoc(s, h);
                    if d.is_untrusted() {
                        return d;
                    }
                }
            }
        }
    }
    Data::default()
}

/// `rewriters`: the commands that can turn the text they read into other characters: decoders, interpreters, a
/// command that runs another with the text as its arguments. A pipeline that was cut down to a safe set is not safe
/// after one of them.
const REWRITERS: &[&str] = &[
    "base64", "basenc", "xxd", "uudecode", "openssl", "gunzip", "gzip", "zcat", "bzcat", "bunzip2", "xzcat", "unxz",
    "xz", "zstd", "unzstd", "python", "python3", "node", "perl", "ruby", "php", "awk", "gawk", "mawk", "nawk", "lua",
    "xargs", "printf", "echo", "eval",
];

/// `rewritesAfter`: a stage after the stage i, before the stage end, rewrites what it reads. A sed or a tr does
/// unless it can only write harmless characters ([`keeps_sanitized`]): `tr -cd a-z | sed 's/x/;/g' | bash` runs
/// `true;id` for a comment `truexid`. Unlike v2, which let any sed or tr through.
fn rewrites_after(s: &Script, p: &Pipeline, i: usize, end: usize) -> bool {
    p.stages[i + 1..end].iter().any(|st| {
        st.commands.iter().any(|&sc| {
            let c = &s.commands[sc];
            let name = c.name.strip_suffix(".exe").unwrap_or(&c.name);
            REWRITERS.contains(&name)
                || name.starts_with("python")
                || (matches!(name, "sed" | "tr") && !keeps_sanitized(c, DEST_SHELL))
        })
    })
}

/// `commandPositionSink`: `$CMD` or `"$CMD" args` where the name of the program is a variable (or the output of a
/// command) that holds untrusted input. A word that only starts with a variable (`$DIR/tool`) names a program in a
/// directory and is not judged.
fn command_position_sink(f: &mut Flow<'_>, s: &Script, c: &Command) -> Option<CiSink> {
    let w = c.name_word.as_ref()?;
    if w.var().is_none() && !(w.subst && w.vars.is_empty() && w.raw.starts_with("$(")) {
        return None;
    }
    let d = judge(f, s, c, w);
    if d.is_untrusted() {
        return sink(w.loc.end, d, "command", w.raw.clone());
    }
    None
}

const FIX: &str = "validate it against a fixed list or a strict pattern first";

/// `ciMessage`.
fn ci_message(k: &CiSink) -> String {
    let src = format!("untrusted input {}", describe_untrusted(&k.d));
    let what = &k.what;
    match k.kind {
        "code" => format!(
            "{src} is run as shell code by \"{what}\". an attacker who controls the value can run any command in this step: a ; or $(...) in it is enough. do not run input that an outsider controls; pass it to the program as data, or {FIX}"
        ),
        "string" => format!(
            "{src} is expanded into the command string of \"{what}\", which the shell then parses as code: a value with shell syntax (a ;, a quote or $(...)) runs commands in this step. pass the value as an argument of the command string instead ({}), or {FIX}",
            pass_as_argument(what)
        ),
        "xargs" => format!(
            "{src} reaches \"{what}\", which puts each input line into the command string of the shell, where it is parsed as code. pass the line as an argument instead (xargs -I{{}} sh -c 'cmd \"$1\"' _ {{}}), or {FIX}"
        ),
        "command" => format!(
            "{src} is run as a command: {what} is the program that runs, so an attacker who controls the value chooses what runs in this step. do not run input that an outsider controls; {FIX}"
        ),
        "stdin" => format!(
            "{src} is piped into \"{what}\", which runs it as a script. an attacker who controls the value can run any command in this step. do not run input that an outsider controls; {FIX}"
        ),
        "inline" => format!(
            "{src} is expanded into the program text of \"{what}\". a value that closes the string or the expression runs code in this step. read the value from the environment inside the program instead (os.environ, process.env), or {FIX}"
        ),
        _ => format!("{src} is run as code by \"{what}\""),
    }
}

/// `passAsArgument`: how to give the value to the shell as data.
fn pass_as_argument(what: &str) -> String {
    format!("{} -c 'cmd \"$1\"' _ \"$VALUE\"", what.strip_suffix(" -c").unwrap_or(what))
}

/// `checkGitHubScript`: looks at the script of an actions/github-script step.
fn check_github_script(base: &mut RuleBase, f: &mut Flow<'_>, n: &Step, e: &ExecAction) {
    let Some((_, u)) = step_action(n) else { return };
    if !u.is_repo_action("actions/github-script") {
        return;
    }
    let Some(input) = e.inputs.as_ref().and_then(|i| i.get("script")) else { return };
    let str = &input.value;
    if str.value.is_empty() {
        return;
    }
    let mut env = |name: &str| {
        f.dest = DEST_SHELL;
        Some(f.judge_initial(name, 0))
    };
    for h in javascript::scan_js_command_sinks(&str.value, &mut env) {
        let (start, end) = (string_pos(str, h.start), string_pos(str, h.end));
        let e = base.error_id_at("command-injection", start, js_message(&h));
        e.end_line = end.line;
        e.end_column = end.col;
    }
}

/// `stringPos`: the position in the file of an offset of the value of a string.
fn string_pos(s: &Str, off: usize) -> Pos {
    if let Some((l, c)) = s.value_at(off) {
        return Pos::new(l, c);
    }
    s.pos
}

/// `jsMessage`.
fn js_message(h: &javascript::JsHit) -> String {
    let src = format!("untrusted input {}", describe_untrusted(&h.d));
    let call = &h.call;
    match h.kind {
        "command" => format!(
            "{src} is the program that \"{call}\" runs: it is the start of the command line, so an attacker who controls the value chooses what runs in this step. pass a fixed program and give the value as an argument (exec.exec('tool', [value])), or {FIX}"
        ),
        "shellc" => format!(
            "{src} is the script of a shell that \"{call}\" starts with -c, which parses it as code: a value with shell syntax runs commands in this step. pass the value as an argument of the program instead (execFileSync('tool', [value])), or {FIX}"
        ),
        _ => format!(
            "{src} is built into the command line that \"{call}\" runs through a shell: a value with shell syntax (a ;, a quote or $(...)) runs commands in this step. pass the value as an argument instead (execFileSync('tool', [value]) or exec.exec('tool', [value])), or {FIX}"
        ),
    }
}

impl Pass for RuleCommandInjection {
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
        let mut f = Flow::new(&self.ctx, &self.cursor, n, self.action, OPTIONS);
        f.dest = DEST_SHELL;
        match &n.exec {
            Some(Exec::Run(e)) if e.run.is_some() => check_script(&mut self.base, &mut f, e),
            Some(Exec::Action(e)) => check_github_script(&mut self.base, &mut f, n, e),
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleCommandInjection {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "command-injection",
    ids: &["command-injection"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "command-injection") {
            return vec![];
        }
        vec![Box::new(RuleCommandInjection::new())]
    },
};

#[cfg(test)]
mod tests;
