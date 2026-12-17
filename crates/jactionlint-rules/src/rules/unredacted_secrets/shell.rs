//! The port of rule_unredacted_secrets_shell.go: the pedantic finding of unredacted-secrets about values that a
//! script derives from a secret (sisakulint's secret-in-log, CodeQL's UnmaskedSecretExposure).
//!
//! The runner masks a secret in the log by its exact value. A value that the script extracts from it is a different
//! string: `KEY=$(jq -r .private_key <<<"$CREDENTIALS")` makes a value that the runner does not know, and
//! `echo "$KEY"` or the trace of `set -x` prints it in clear text. `::add-mask::` before the print tells the runner
//! about it.
//!
//! The analysis follows the variables of one script, in the order of the source:
//!
//!   - a variable is a secret when the `env:` of the step, the job or the workflow gives it a value with
//!     `secrets.X`, and so is a copy of one;
//!   - a variable is derived when it is set from a command substitution which reads a secret with a command that
//!     changes the value (jq, cut, sed, ...), or from a parameter expansion that cuts it, or is a copy of a derived
//!     one;
//!   - it is printed by `echo`, `printf` or `cat` of the variable (or of the substitution itself), unless stdout
//!     goes to a file or into a pipe;
//!   - with `set -x` on, the shell prints the assignment and every later command that uses the value;
//!   - `echo "::add-mask::$KEY"` after the assignment and before the print makes it safe, when it runs whenever the
//!     print does: one in a branch, a loop or after `&&` counts only for the rest of that branch.
//!
//! The model has one question: what does this word hold, in terms of secrets, once the shell has expanded it
//! ([`ShellSecretFlow::word_value`])? The value is "exact" (how is empty: the runner masks it) or "cut" (how names
//! the tool).

use std::collections::{HashMap, HashSet};

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_shell::runscript::{Assignment, Command, Heredoc, Redirect, Script, Word};
use jactionlint_workflow::ast::{Exec, Step};

use crate::rule::RuleBase;
use crate::rules::taint::{GoRe, go_regex, go_to_upper, quote};
use crate::support::refs::expr_refs;
use crate::support::run_context::{AnalyzedRun, RunContext};

/// `derivationTools`: the commands that change the text of a secret into another text that contains a part of it.
const DERIVATION_TOOLS: &[&str] = &[
    "jq", "yq", "cut", "awk", "sed", "tr", "base64", "grep", "head", "tail", "xxd", "rev", "fold", "python", "python3",
    "node", "perl", "ruby",
];

static SECRET_EXPR_RE: GoRe = GoRe::new(|| go_regex(r#"secrets(?:\.([A-Za-z0-9_-]+)|\[\s*['"]([^'"]+)['"]\s*\])"#));
const PARAM_CUT_RE: &str = r"(?:#{1,2}|%{1,2}|/|\^{1,2}|,{1,2}|::?[0-9]|: +-?[0-9])";
static XTRACE_OPTION_RE: GoRe = GoRe::new(|| go_regex(r"^[-+][a-zA-Z]*x[a-zA-Z]*$"));
static PYTHON_TOOL_NAME_RE: GoRe = GoRe::new(|| go_regex(r"^python[0-9.]*$"));
/// `heredocTokenRe`: a parameter expansion in the body of a heredoc: `$NAME` or `${NAME...}`.
static HEREDOC_TOKEN_RE: GoRe = GoRe::new(|| go_regex(r"\$\{[A-Za-z_][A-Za-z0-9_]*[^}]*\}|\$[A-Za-z_][A-Za-z0-9_]*"));
static SHELL_VARS_RE: GoRe = GoRe::new(|| go_regex(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)"));
static MASK_WHOLE_VAR_RE: GoRe =
    GoRe::new(|| go_regex(r"^\$(?:([A-Za-z_][A-Za-z0-9_]*)|\{([A-Za-z_][A-Za-z0-9_]*)\})$"));
const MASK_PREFIX: &str = "::add-mask::";

/// `codeTools`: the derivation tools that take a program as an argument, which can hold the secret as data.
const CODE_TOOLS: &[&str] = &["jq", "yq", "awk", "node", "perl", "ruby"];

/// `derived`: a variable that holds a value cut from a secret.
struct Derived {
    secret: String,
    how: String,
    masked: bool,
    /// The offset where the mask stops counting: the end of the branch (or loop, function, operand of `&&`, ...) of
    /// the mask, since a command after it may run although the mask did not. usize::MAX for a mask that always runs.
    mask_end: usize,
    reported: bool,
}

/// `wval`: what a word holds.
#[derive(Debug, Clone, Default)]
struct WVal {
    /// It holds a secret, exactly or cut.
    ok: bool,
    /// The name of the secret.
    secret: String,
    /// Empty for the exact secret, else how it was cut.
    how: String,
    /// The variable that holds it, when it comes from one.
    name: String,
}

impl WVal {
    fn new(secret: impl Into<String>, how: impl Into<String>, name: impl Into<String>) -> WVal {
        WVal { ok: true, secret: secret.into(), how: how.into(), name: name.into() }
    }

    fn derived(&self) -> bool {
        self.ok && !self.how.is_empty()
    }
}

/// `better`: keeps the value that is the cut one, and the first of two that are alike.
fn better(a: WVal, b: WVal) -> WVal {
    if !a.ok || a.how.is_empty() && b.ok && !b.how.is_empty() { b } else { a }
}

struct ShellSecretFlow<'a, 'r> {
    base: &'a mut RuleBase,
    run: &'a AnalyzedRun<'r>,
    script: &'a Script,
    /// variable -> secret
    secrets: HashMap<String, String>,
    /// variable -> how it was derived
    derived: HashMap<String, Derived>,
    xtrace: bool,
    in_sub: HashSet<usize>,
    /// The redirects attached to each command, and the redirects of compound commands.
    redirects: HashMap<usize, Vec<usize>>,
    groups: Vec<usize>,
}

/// `VisitStep` of the rule.
pub(super) fn visit_step(base: &mut RuleBase, ctx: &RunContext, n: &Step) {
    let Some(Exec::Run(run)) = &n.exec else { return };
    if run.run.is_none() || !base.pedantic("unredacted-secrets") {
        return;
    }
    let Some(a) = ctx.script(Some(run)) else { return };
    let mut secrets = HashMap::new();
    for env in [ctx.workflow_env(), ctx.job_env(), n.env.as_ref()].into_iter().flatten() {
        for v in env.vars.iter().flat_map(|m| m.values()) {
            // a scope that sets the name again replaces what the scope before it set: a literal or another
            // expression is no secret
            secrets.remove(&v.name.value);
            let (refs, ok) = expr_refs(&v.value);
            if ok {
                for r in &refs {
                    if r.chain.len() >= 2 && go_equal_fold(&r.chain[0], "secrets") {
                        secrets.insert(v.name.value.clone(), go_to_upper(&r.chain[1]));
                        break;
                    }
                }
            }
        }
    }
    let mut f = ShellSecretFlow {
        base,
        run: &a,
        script: &a.script,
        secrets,
        derived: HashMap::new(),
        xtrace: false,
        in_sub: HashSet::new(),
        redirects: HashMap::new(),
        groups: Vec::new(),
    };
    f.run();
}

/// `secretFlowEvent`.
enum Event<'s> {
    Assign(&'s Assignment),
    Command(&'s Command),
    /// A command inside a substitution: a subshell, so it prints nothing to the log and sets nothing, but `set -x`
    /// traces it.
    Nested(&'s Command),
}

impl ShellSecretFlow<'_, '_> {
    fn cmd(&self, i: usize) -> &Command {
        &self.script.commands[i]
    }

    fn redirects_of(&self, c: &Command) -> impl Iterator<Item = &Redirect> {
        self.redirects.get(&c.index).into_iter().flatten().map(|&r| &self.script.redirects[r])
    }

    fn run(&mut self) {
        let s = self.script;
        if self.secrets.is_empty() && !s.exprs.iter().any(|e| SECRET_EXPR_RE.is_match(&e.text)) {
            return; // no secret in reach: nothing to derive a value from
        }
        for (i, r) in s.redirects.iter().enumerate() {
            if let Some(c) = r.cmd {
                self.redirects.entry(c).or_default().push(i);
            } else if r.group {
                self.groups.push(i);
            }
        }
        for c in &s.commands {
            for w in &c.words {
                self.in_sub.extend(w.subs.iter().copied());
            }
        }
        for a in &s.assignments {
            if let Some(v) = &a.value {
                self.in_sub.extend(v.subs.iter().copied());
            }
        }
        // the assignments inside a command substitution run in a subshell: they do not set a variable of the script
        let mut sub_spans: Vec<(usize, usize)> = Vec::new();
        for c in &s.commands {
            for w in &c.words {
                if !w.subs.is_empty() {
                    sub_spans.push((w.loc.offset, w.loc.end));
                }
            }
        }
        for a in &s.assignments {
            if let Some(v) = &a.value
                && !v.subs.is_empty()
            {
                sub_spans.push((v.loc.offset, v.loc.end));
            }
        }
        // ... and so do the substitutions of a redirect target (`<<<"$(cmd)"`) and the commands in the body of a
        // heredoc
        for r in &s.redirects {
            if let Some(t) = &r.target {
                self.in_sub.extend(t.subs.iter().copied());
                if !t.subs.is_empty() {
                    sub_spans.push((t.loc.offset, t.loc.end));
                }
            }
            if let Some(h) = &r.heredoc {
                sub_spans.push((h.loc.offset, h.loc.end));
                for c in &s.commands {
                    if c.loc.offset >= h.loc.offset && c.loc.offset < h.loc.end {
                        self.in_sub.insert(c.index);
                    }
                }
            }
        }
        let in_subshell = |offset: usize| sub_spans.iter().any(|&(a, b)| offset >= a && offset < b);
        let mut events: Vec<(usize, Event<'_>)> = Vec::new();
        for a in &s.assignments {
            if a.cmd.is_none_or(|c| s.commands[c].decl) && !in_subshell(a.loc.offset) {
                events.push((a.loc.offset, Event::Assign(a)));
            }
        }
        for c in &s.commands {
            let e = if self.in_sub.contains(&c.index) { Event::Nested(c) } else { Event::Command(c) };
            events.push((c.loc.offset, e));
        }
        events.sort_by_key(|e| e.0);
        for (offset, e) in events {
            for d in self.derived.values_mut() {
                if d.masked && offset >= d.mask_end {
                    d.masked = false;
                }
            }
            match e {
                Event::Assign(a) => self.assign(a),
                Event::Nested(c) => self.trace_nested(c),
                Event::Command(c) => self.command(c),
            }
        }
    }

    /// `wordValue`: what the word holds after it is expanded.
    fn word_value(&self, w: &Word) -> WVal {
        let mut v = WVal::default();
        for name in &w.vars {
            if let Some(s) = self.secrets.get(name) {
                v = better(v, WVal::new(s, "", name));
            }
            if let Some(d) = self.derived.get(name) {
                if d.masked {
                    // the runner knows the value now, as it knows a secret
                    v = better(v, WVal::new(&d.secret, "", name));
                } else {
                    v = better(v, WVal::new(&d.secret, &d.how, name));
                }
            }
        }
        for e in &w.exprs {
            if let Some(m) = SECRET_EXPR_RE.captures(e) {
                let s = format!("{}{}", m.get(1).map_or("", |g| g.as_str()), m.get(2).map_or("", |g| g.as_str()));
                v = better(v, WVal::new(go_to_upper(&s), "", ""));
            }
        }
        if let Some(s) = self.cuts_secret(w) {
            v = better(v, WVal::new(s, "a cut of its value", ""));
        }
        // a process substitution is the name of a file, not its text: it is not followed
        if !w.subs.is_empty() && !w.proc_subst {
            v = better(v, self.substitution_value(w));
        }
        v
    }

    /// `commandInput`: the best value that the command reads as data: a here-string, a heredoc that expands, and,
    /// with args, its arguments (the tools that run a program take the secret there).
    fn command_input(&self, c: &Command, args: bool) -> WVal {
        let mut v = WVal::default();
        for r in self.redirects_of(c) {
            if r.op == "<<<"
                && let Some(t) = &r.target
            {
                v = better(v, self.word_value(t));
            }
            if let Some(h) = &r.heredoc
                && !h.quoted
            {
                v = better(v, self.heredoc_value(h));
            }
        }
        if args {
            for w in &c.words {
                v = better(v, self.word_value(w));
            }
        }
        v
    }

    /// `heredocValue`: the best value that the body of a heredoc that expands holds. Each expansion in it is valued
    /// as the word it would be on a command line.
    fn heredoc_value(&self, h: &Heredoc) -> WVal {
        let mut v = WVal::default();
        for tok in HEREDOC_TOKEN_RE.find_iter(&h.body) {
            let tok = tok.as_str();
            let names = vars_in(tok);
            if names.is_empty() {
                continue;
            }
            let mut w = Word::default();
            w.raw = tok.to_string();
            w.value = tok.to_string();
            w.vars = names;
            v = better(v, self.word_value(&w));
        }
        for e in &h.exprs {
            if let Some(m) = SECRET_EXPR_RE.captures(e) {
                let s = format!("{}{}", m.get(1).map_or("", |g| g.as_str()), m.get(2).map_or("", |g| g.as_str()));
                v = better(v, WVal::new(go_to_upper(&s), "", ""));
            }
        }
        v
    }

    /// `substitutionValue`: what the command substitutions of the word hold: what the last command prints, followed
    /// back along its pipe.
    fn substitution_value(&self, w: &Word) -> WVal {
        // the commands that are inside the words or the here-strings of another command of the substitution are its
        // inputs, not its last command
        let mut nested = HashSet::new();
        for &sub in &w.subs {
            let sub = self.cmd(sub);
            for sw in &sub.words {
                nested.extend(sw.subs.iter().copied());
            }
            for r in self.redirects_of(sub) {
                if let Some(t) = &r.target {
                    nested.extend(t.subs.iter().copied());
                }
                if let Some(h) = &r.heredoc {
                    // the commands in the body of a heredoc
                    for &n in &w.subs {
                        let o = self.cmd(n).loc.offset;
                        if o >= h.loc.offset && o < h.loc.end {
                            nested.insert(n);
                        }
                    }
                }
            }
        }
        let mut last: Option<&Command> = None;
        for &sub in &w.subs {
            let c = self.cmd(sub);
            if !nested.contains(&sub) && last.is_none_or(|l| c.loc.end > l.loc.end) {
                last = Some(c);
            }
        }
        let Some(last) = last else { return WVal::default() };
        self.chain_value(&self.pipe_chain(last, last.stage as isize))
    }

    /// `pipeChain`: the commands of the pipeline of c from the stage back to the first, or c itself when it is in no
    /// pipeline.
    fn pipe_chain<'c>(&'c self, c: &'c Command, stage: isize) -> Vec<&'c Command> {
        let Some(p) = c.pipeline else { return vec![c] };
        let p = &self.script.pipelines[p];
        let mut chain = Vec::new();
        let mut i = stage;
        while i >= 0 {
            let cs = &p.stages[i as usize].commands;
            if cs.len() == 1 {
                chain.push(self.cmd(cs[0]));
            } else {
                break;
            }
            i -= 1;
        }
        chain
    }

    /// `chainValue`: what the output of the first command of the chain holds, the chain going back along a pipe: it
    /// is cut from a secret when only echo, printf, cat and the tools that cut a text stand between them, and holds
    /// nothing when another command is in the way.
    fn chain_value(&self, chain: &[&Command]) -> WVal {
        let mut how = String::new();
        for c in chain {
            if is_derivation_tool(&c.name) {
                if how.is_empty() {
                    how = c.name.clone();
                }
                let input = self
                    .command_input(c, CODE_TOOLS.contains(&c.name.as_str()) || PYTHON_TOOL_NAME_RE.is_match(&c.name));
                if input.ok {
                    return WVal::new(input.secret, how, "");
                }
            } else if c.name == "echo" || c.name == "printf" || c.name == "cat" {
                let input = self.command_input(c, true);
                if input.ok {
                    if how.is_empty() {
                        how = input.how; // a cut value that is only passed on is still that cut
                    }
                    return WVal::new(input.secret, how, "");
                }
            } else {
                return WVal::default();
            }
        }
        WVal::default()
    }

    /// `cutsSecret`: the word expands a variable that holds a secret in a way that cuts it (`${SECRET#prefix}`,
    /// `${SECRET:0:8}`, `${SECRET//x/y}`).
    fn cuts_secret(&self, w: &Word) -> Option<String> {
        for name in &w.vars {
            let Some(s) = self.secret_of(name) else { continue };
            if go_regex(&format!(r"\$\{{{}{PARAM_CUT_RE}", regex::escape(name))).is_match(&w.raw) {
                return Some(s.to_string());
            }
        }
        None
    }

    /// `secretOf`: the secret that a variable holds or was cut from.
    fn secret_of(&self, name: &str) -> Option<&str> {
        if let Some(s) = self.secrets.get(name) {
            return Some(s);
        }
        self.derived.get(name).map(|d| d.secret.as_str())
    }

    /// `set`: gives a variable the value: an exact secret stays one, a cut value is derived, and anything else is
    /// neither. With appends the old value stays in it. Under `set -x` the shell shows the assignment with the value
    /// expanded.
    fn set(&mut self, offset: usize, name: &str, v: WVal, appends: bool) {
        if appends {
            if !self.derived.contains_key(name) && v.derived() {
                self.derived.insert(
                    name.to_string(),
                    Derived { secret: v.secret, how: v.how, masked: false, mask_end: 0, reported: false },
                );
            }
        } else {
            self.derived.remove(name);
            self.secrets.remove(name);
            if v.ok && v.how.is_empty() {
                self.secrets.insert(name.to_string(), v.secret);
            } else if v.derived() {
                self.derived.insert(
                    name.to_string(),
                    Derived { secret: v.secret, how: v.how, masked: false, mask_end: 0, reported: false },
                );
            }
        }
        if self.xtrace {
            self.report_var(offset, name, "xtrace");
        }
    }

    fn assign(&mut self, a: &Assignment) {
        if a.array {
            self.derived.remove(&a.name);
            self.secrets.remove(&a.name);
            return;
        }
        let v = a.value.as_ref().map(|w| self.word_value(w)).unwrap_or_default();
        self.set(a.loc.offset, &a.name, v, a.append);
    }

    fn command(&mut self, c: &Command) {
        if c.name == "set" {
            for (i, w) in c.args.iter().enumerate() {
                if XTRACE_OPTION_RE.is_match(&w.value) {
                    self.xtrace = w.value.starts_with('-');
                } else if w.value == "-o" || w.value == "+o" {
                    // `set -o xtrace`
                    if i + 1 < c.args.len() && c.args[i + 1].value == "xtrace" {
                        self.xtrace = w.value == "-o";
                    }
                }
            }
            return;
        }
        // `printf -v NAME FORMAT ARGS` assigns the text to NAME and prints nothing (only as the first argument: after
        // the format, `-v` is data)
        if c.name == "printf" && c.args.len() >= 3 && c.args[0].value == "-v" && !c.args[1].dynamic() {
            let mut v = WVal::default();
            for w in &c.args[2..] {
                v = better(v, self.word_value(w));
            }
            self.set(c.loc.offset, &c.args[1].value.clone(), v, false);
            return;
        }
        let mask = mask_target(c);
        if self.xtrace {
            // the trace shows every command with its expansions: a variable that is cut from a secret, also inside a
            // substitution, and a substitution that cuts one
            for name in self.all_vars(c) {
                self.report_var(c.loc.offset, &name, "xtrace");
            }
            for w in &c.words {
                if !w.subs.is_empty() {
                    let v = self.substitution_value(w);
                    if v.derived() {
                        self.report(c.loc.offset, "", &v.secret, &v.how, "xtrace");
                    }
                }
            }
        } else if self.prints(c) && mask.is_none() {
            for v in self.printed(c) {
                if !v.derived() {
                    continue;
                }
                if v.name.is_empty() {
                    self.report(c.loc.offset, "", &v.secret, &v.how, "print");
                } else {
                    self.report_var(c.loc.offset, &v.name, "print");
                }
            }
        }
        // the runner only reads the mask from the output of the step: a mask that is redirected to a file or piped on
        // is none. A mask that may not run (in a branch, a loop, after `&&`) counts only for the commands that run
        // only after it: the rest of its branch.
        if let Some(name) = mask
            && !name.is_empty()
            && self.prints(c)
            && let Some(d) = self.derived.get_mut(&name)
        {
            let end = if c.cond { c.cond_end } else { usize::MAX };
            d.mask_end = if d.masked { d.mask_end.max(end) } else { end };
            d.masked = true;
        }
    }

    /// `traceNested`: the part of [`Self::command`] that a command inside a substitution takes: `set -x` shows it and
    /// the values that it expands, wherever the substitution is.
    fn trace_nested(&mut self, c: &Command) {
        if !self.xtrace || c.name == "set" {
            return;
        }
        for name in self.all_vars(c) {
            self.report_var(c.loc.offset, &name, "xtrace");
        }
    }

    /// `printed`: what the command writes: the words of echo and printf, and the input of cat.
    fn printed(&self, c: &Command) -> Vec<WVal> {
        if c.name == "cat" {
            let mut v = self.command_input(c, false);
            if c.pipeline.is_some() && c.stage > 0 {
                // `echo "$KEY" | cat`: the input comes along the pipe
                v = better(v, self.chain_value(&self.pipe_chain(c, c.stage as isize - 1)));
            }
            return vec![v];
        }
        c.words.iter().map(|w| self.word_value(w)).collect()
    }

    /// `allVars`: the shell variables that the command expands: in its words, in the commands inside its
    /// substitutions, in a here-string and in a heredoc that expands them.
    fn all_vars(&self, c: &Command) -> Vec<String> {
        let mut out = Vec::new();
        let mut one = |c: &Command| {
            for w in &c.words {
                out.extend(w.vars.iter().cloned());
            }
            for r in self.redirects_of(c) {
                if r.op == "<<<"
                    && let Some(t) = &r.target
                {
                    out.extend(t.vars.iter().cloned());
                }
                if let Some(h) = &r.heredoc
                    && !h.quoted
                {
                    out.extend(vars_in(&h.body));
                }
            }
        };
        one(c);
        for w in &c.words {
            for &sub in &w.subs {
                // at any depth
                one(self.cmd(sub));
            }
        }
        out
    }

    /// `prints`: the command writes its arguments (or its input) to the log: echo, printf and cat with no
    /// redirection of stdout and not as the stage of a pipeline that feeds another command.
    fn prints(&self, c: &Command) -> bool {
        if !matches!(c.name.as_str(), "echo" | "printf" | "cat") {
            return false;
        }
        if let Some(p) = c.pipeline
            && c.stage + 1 < self.script.pipelines[p].stages.len()
        {
            return false;
        }
        let stdout_redirect =
            |r: &Redirect| r.write && (r.fd.is_empty() || r.fd == "1" || r.op == "&>" || r.op == "&>>");
        if self.redirects_of(c).any(stdout_redirect) {
            return false;
        }
        for &g in &self.groups {
            let r = &self.script.redirects[g];
            if stdout_redirect(r) && r.inner.contains(&c.index) {
                return false;
            }
        }
        // workflow commands that are not printed back
        !c.args.iter().any(|w| w.value.starts_with("::set-output") || w.value.starts_with("::save-state"))
    }

    /// The report of a derived variable that is not masked and not reported yet.
    fn report_var(&mut self, offset: usize, name: &str, kind: &str) {
        let Some(d) = self.derived.get(name) else { return };
        if d.masked || d.reported {
            return;
        }
        let (secret, how) = (d.secret.clone(), d.how.clone());
        self.report(offset, name, &secret, &how, kind);
    }

    fn report(&mut self, offset: usize, name: &str, secret: &str, how: &str, kind: &str) {
        if !name.is_empty()
            && let Some(d) = self.derived.get_mut(name)
        {
            d.reported = true;
        }
        let subject = if name.is_empty() {
            "the value that this command prints".to_string()
        } else {
            format!("the variable {}", quote(name))
        };
        let msg = if kind == "xtrace" {
            format!(
                "{subject} is extracted from the secret {secret} with {how}, and `set -x` prints it, because the shell shows the assignment and every command with the values expanded. the runner masks only the exact value of a secret, not a part of it, so the value is in the log in clear text. turn tracing off with `set +x` first, and mask the value with `echo \"::add-mask::$VALUE\"`"
            )
        } else {
            format!(
                "{subject} is extracted from the secret {secret} with {how} and printed here. the runner masks only the exact value of a secret, not a part of it, so the value is in the log in clear text. mask it first with `echo \"::add-mask::$VALUE\"`"
            )
        };
        let pos = self.run.pos(offset);
        self.base.error_id_at("unredacted-secrets", pos, msg);
    }
}

fn vars_in(text: &str) -> Vec<String> {
    SHELL_VARS_RE.captures_iter(text).map(|m| m[1].to_string()).collect()
}

fn is_derivation_tool(name: &str) -> bool {
    DERIVATION_TOOLS.contains(&name) || PYTHON_TOOL_NAME_RE.is_match(name)
}

/// `maskTarget`: the command is a mask that the runner takes whole: `echo "::add-mask::$VALUE"` with exactly one
/// argument, or `printf '::add-mask::%s\n' "$VALUE"`, where VALUE is exactly one variable (returned by name) or
/// exactly one command substitution (name empty).
fn mask_target(c: &Command) -> Option<String> {
    let text = match c.name.as_str() {
        "echo" => {
            if c.args.len() != 1 {
                return None;
            }
            c.args[0].value.strip_prefix(MASK_PREFIX)?
        }
        "printf" => {
            if c.args.len() != 2 {
                return None;
            }
            let format = &c.args[0].value;
            if *format != format!("{MASK_PREFIX}%s") && *format != format!("{MASK_PREFIX}%s\\n") {
                return None;
            }
            &c.args[1].value
        }
        _ => return None,
    };
    if let Some(m) = MASK_WHOLE_VAR_RE.captures(text) {
        return Some(format!("{}{}", m.get(1).map_or("", |g| g.as_str()), m.get(2).map_or("", |g| g.as_str())));
    }
    if whole_substitution(text) {
        return Some(String::new());
    }
    None
}

/// `wholeSubstitution`: the text is exactly one `$(...)`.
fn whole_substitution(text: &str) -> bool {
    if !text.starts_with("$(") || !text.ends_with(')') {
        return false;
    }
    let b = text.as_bytes();
    let mut depth = 0;
    for (i, &c) in b.iter().enumerate().skip(1) {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 && i != b.len() - 1 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}
