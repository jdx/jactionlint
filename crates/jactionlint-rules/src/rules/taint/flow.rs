//! The judgement of the values a script writes (the judging half of rule_github_env.go, and
//! rule_github_env_flow.go).
//!
//! In v2 github-env, command-injection, argument-injection and output-clobbering each keep a `RuleGitHubEnv` whose
//! fields hold the step and the place that is judged. Here that state is a [`Flow`], which a rule makes for each
//! step from its [`RunContext`] and its [`StepCursor`].
//!
//! # The invariant
//!
//! A value written to $GITHUB_ENV or $GITHUB_PATH is trusted if and only if, at the write, every variable it uses
//! has a value that is provably harmless, where "the value of a variable" is decided in execution order by
//! [`Flow::judge_var`] and the rest of the analysis stays conservative: whatever it cannot prove is untrusted. See
//! rule_github_env.go for the clauses.

use std::collections::{BTreeMap, HashMap};

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_expr::ExprNode;
use jactionlint_shell::runscript::{Assignment, Command, Guard, Heredoc, Script, Word, Write};
use jactionlint_workflow::ast::{Exec, Job, Step};

use super::run_exprs::{
    Data, DataKind, RUNNER_PROVIDED_VARS, chain_path, expr_reads_context, exprs_in, judge_exprs,
    node_reads_untrusted_input, parse_expr_text,
};
use super::sanitize::{
    DEST_OUTPUT_LINE, charset_safe, sanitized_commands, sanitized_expansions, strict_dest, subtract_once,
    validating_regex,
};
use super::{GoRe, go_regex, quote};
use crate::support::helpers::set_option;
use crate::support::posture::step_action;
use crate::support::refs::{ExprRef, collect_expr_refs};
use crate::support::run_context::RunContext;

/// The copy of the job a rule is in, and the step of it that is visited.
///
/// v2 keeps pointers to the job and the step and compares steps by pointer (the steps before this one, the group
/// of a `parallel:` step). A [`Pass`](crate::Pass) gets a node for one call only, so the cursor keeps a copy of the
/// job and finds the visited step in it by the order of the visits: the visitor calls `visit_step` for each step of
/// the job in order, and for the steps of a `parallel:` step after the step. Comparing the nodes of the copy by
/// address is then what v2 does.
#[derive(Default)]
pub struct StepCursor {
    job: Option<Job>,
    /// The number of `visit_step` calls in the job so far.
    visits: usize,
}

/// The steps in the order the visitor visits them: each step, then the steps of its `parallel:` group.
fn visit_order<'j>(steps: &'j [Step], out: &mut Vec<&'j Step>) {
    for s in steps {
        out.push(s);
        if let Some(Exec::Parallel(p)) = &s.exec {
            visit_order(p.steps.as_deref().unwrap_or_default(), out);
        }
    }
}

impl StepCursor {
    pub fn enter_job(&mut self, j: &Job) {
        self.job = Some(j.clone());
        self.visits = 0;
    }

    pub fn leave_job(&mut self) {
        self.job = None;
        self.visits = 0;
    }

    /// Called first in every `visit_step`: moves to the next step.
    pub fn visit_step(&mut self) {
        self.visits += 1;
    }

    /// The copy of the job, `rule.job`.
    pub fn job(&self) -> Option<&Job> {
        self.job.as_ref()
    }

    /// The step of the copy that is visited now, `rule.step`. `n` is the step the visitor gave, which is returned
    /// when the copy does not have it.
    pub fn step<'s>(&'s self, n: &'s Step) -> &'s Step {
        let Some(j) = &self.job else { return n };
        let mut order = Vec::new();
        visit_order(j.steps.as_deref().unwrap_or_default(), &mut order);
        match self.visits.checked_sub(1).and_then(|i| order.get(i)) {
            Some(s) if s.pos == n.pos => s,
            _ => n,
        }
    }
}

/// What the rule which judges counts as untrusted (the fields of `RuleGitHubEnv` which the other rules set).
#[derive(Debug, Clone, Copy, Default)]
pub struct FlowOptions {
    /// Ignore the `${{ }}` expressions written in the script and judge only what reaches it through variables. The
    /// command-injection rule uses it: an expression in the script is a finding of template-injection.
    pub vars_only: bool,
    /// `inputs.*` of a composite action is an ordinary value instead of an outsider's input.
    pub skip_inputs: bool,
    /// An input that is one line (a title, a branch name) is an ordinary value: the output-clobbering rule is about
    /// a line break in the value. Not for a whole line of $GITHUB_OUTPUT ([`DEST_OUTPUT_LINE`]): there one line is
    /// already a record (`approved=true`).
    pub multiline_only: bool,
    /// The name of a branch, of a label or of an account is an ordinary value: the argument-injection rule is about
    /// text that a person types.
    pub free_text_only: bool,
}

/// The judge of the values of one step (`RuleGitHubEnv` as the data flow).
pub struct Flow<'a> {
    pub ctx: &'a RunContext,
    /// The step, a node of `job` when there is one.
    pub step: &'a Step,
    /// The job of the step, `rule.job`.
    pub job: Option<&'a Job>,
    /// The file is the metadata of an action (`rule.wf.Action != nil`).
    pub action: bool,
    pub opts: FlowOptions,
    /// The file of the write that is judged ("GITHUB_ENV", "GITHUB_PATH", or one of the destinations of
    /// sanitize.rs), `validated` the variables the script has checked before it.
    pub dest: &'static str,
    /// The offset of the script where the value that is judged is read: the write, or the assignment whose value is
    /// judged.
    pub at: usize,
    /// The shell of the step stops the script at a failing command (-e).
    pub errexit: bool,
    /// The write is in the body of a loop.
    pub in_loop: bool,
    /// For the earlier steps of the job, whether the script checks out a pull request.
    pub(super) checkouts: HashMap<*const Step, bool>,
}

/// The destination of a write to the file named by the variable.
pub fn dest_of(var: &str) -> &'static str {
    match var {
        "GITHUB_ENV" => "GITHUB_ENV",
        "GITHUB_PATH" => "GITHUB_PATH",
        "GITHUB_OUTPUT" => "GITHUB_OUTPUT",
        _ => "",
    }
}

/// `neutralCommands`: commands that do not produce the data that is written: they only write what they receive (tee)
/// or are tests.
const NEUTRAL_COMMANDS: &[&str] = &["tee", "test", "[", "true", ":", "false"];

/// `benignSubstitutionCommands`: commands whose output does not depend on anything an outsider controls when their
/// arguments do not: they print a fresh name, the time, the working directory or a property of the machine.
const BENIGN_SUBSTITUTION_COMMANDS: &[&str] =
    &["mktemp", "date", "pwd", "uname", "nproc", "hostname", "whoami", "arch", "dirname", "basename", "realpath"];

/// `reExpressionSpan`: a ${{ }} expression with any spacing, `${{github.sha}}` included.
pub static RE_EXPRESSION_SPAN: GoRe = GoRe::new(|| go_regex(r"(?s)\$\{\{.*?\}\}"));

/// `reHeredocVar`: a plain reference to a variable in the body of a here document.
static RE_HEREDOC_VAR: GoRe = GoRe::new(|| go_regex(r"\$(?:[A-Za-z_][A-Za-z0-9_]*|\{[A-Za-z_][A-Za-z0-9_]*\})"));

/// `mintedTokenActions`: actions that create a token of a GitHub App; the token is not data of the event.
const MINTED_TOKEN_ACTIONS: &[&str] = &[
    "actions/create-github-app-token",
    "tibdex/github-app-token",
    "peter-murray/workflow-application-token-action",
    "getsentry/action-github-app-token",
    "wow-actions/use-app-token",
];

/// `benignSubs`: the commands are not empty and all of them are benign. An arithmetic expansion has no commands and
/// is not judged.
fn benign_subs(s: &Script, subs: &[usize]) -> bool {
    !subs.is_empty()
        && subs.iter().all(|&c| {
            let n = &s.commands[c].name;
            !n.is_empty() && BENIGN_SUBSTITUTION_COMMANDS.contains(&n.as_str())
        })
}

/// `envContextVar`: NAME of an expression that is exactly `env.NAME`.
pub fn env_context_var(e: &str) -> Option<String> {
    match parse_expr_text(e)? {
        ExprNode::ObjectDeref { receiver, property } => match *receiver {
            ExprNode::Variable { name, .. } if go_equal_fold(&name, "env") => Some(property),
            _ => None,
        },
        _ => None,
    }
}

/// `describeUntrusted` (rule_command_injection.go): where the untrusted input comes from, for the messages.
pub fn describe_untrusted(d: &Data) -> String {
    if d.cmd {
        return format!("from the output of {}", quote(&d.input));
    }
    if !d.via.is_empty() {
        return format!("from the variable {} ({})", d.via, d.input);
    }
    quote(&d.input)
}

/// `singleLineProps` (rule_output_clobbering.go): the last properties of the untrusted inputs that hold one line: a
/// title, the name of a branch or of an account. The branch name of a pull request cannot hold a line break, git
/// refuses control characters.
const SINGLE_LINE_PROPS: &[&str] = &[
    "title",
    "ref",
    "head_ref",
    "head_branch",
    "label",
    "name",
    "email",
    "login",
    "page_name",
    "default_branch",
    "homepage",
];

/// The references of the expression which read an untrusted input, `None` when it does not parse.
fn untrusted_refs(text: &str) -> Option<Vec<ExprRef>> {
    let n = parse_expr_text(text)?;
    let mut refs = Vec::new();
    collect_expr_refs(&n, None, &mut refs);
    refs.retain(|r| node_reads_untrusted_input(&r.node));
    Some(refs)
}

/// `exprMayHaveNewline` (rule_output_clobbering.go): an untrusted expression can hold a line break: some property
/// that it reads is not known to be one line.
pub fn expr_may_have_newline(text: &str) -> bool {
    let Some(refs) = untrusted_refs(text) else { return true };
    refs.is_empty() || refs.iter().any(|r| !SINGLE_LINE_PROPS.contains(&r.chain[r.chain.len() - 1].as_str()))
}

/// `nameProps` (rule_argument_injection.go): the last properties of the untrusted inputs that are the name of a
/// branch, of a label or of an account.
const NAME_PROPS: &[&str] = &["ref", "head_ref", "head_branch", "default_branch", "label", "login"];

/// `exprIsName` (rule_argument_injection.go): every untrusted input that the expression reads is the name of a
/// branch, of a label or of an account.
pub fn expr_is_name(text: &str) -> bool {
    let Some(refs) = untrusted_refs(text) else { return false };
    !refs.is_empty() && refs.iter().all(|r| NAME_PROPS.contains(&r.chain[r.chain.len() - 1].as_str()))
}

impl<'a> Flow<'a> {
    pub fn new(ctx: &'a RunContext, cursor: &'a StepCursor, n: &'a Step, action: bool, opts: FlowOptions) -> Flow<'a> {
        Flow {
            ctx,
            step: cursor.step(n),
            job: cursor.job(),
            action,
            opts,
            dest: "",
            at: 0,
            errexit: false,
            in_loop: false,
            checkouts: HashMap::new(),
        }
    }

    /// Only an input that can hold a line break counts ([`FlowOptions::multiline_only`]), unless the text is a whole
    /// line of $GITHUB_OUTPUT, which one line can forge. Unlike v2, which dropped a title written as a whole line.
    fn multiline_only(&self) -> bool {
        self.opts.multiline_only && self.dest != DEST_OUTPUT_LINE
    }

    /// `judgeWrite`: judges the data written to the file.
    pub fn judge_write(&mut self, s: &Script, w: &Write<'_>) -> Data {
        let mut d = Data::default();
        let saved = self.at;
        for &ci in &w.producers {
            let c = &s.commands[ci];
            // a producer in a group (`{ echo "$V"; V=x; } >> $GITHUB_ENV`) reads the variables where it runs, not
            // where the redirect of the group is
            self.at = saved.min(c.loc.offset);
            d = d.worse(self.judge_command(s, c));
            if d.is_untrusted() {
                self.at = saved;
                return d;
            }
        }
        self.at = saved;
        if let Some(h) = w.heredoc {
            d = d.worse(self.judge_heredoc(s, h));
        }
        d
    }

    /// `judgeCommand`.
    pub fn judge_command(&mut self, s: &Script, c: &Command) -> Data {
        let mut d = Data::default();
        for &a in &c.assigns {
            if let Some(v) = &s.assignments[a].value {
                d = d.worse(self.judge_word(s, v, 0));
            }
        }
        for &r in &c.redirects {
            let r = &s.redirects[r];
            if r.op == "<<<"
                && let Some(t) = &r.target
            {
                d = d.worse(self.judge_word(s, t, 0));
            }
        }
        if c.name.is_empty() {
            return d.worse(Data::of(DataKind::Unknown));
        }
        if NEUTRAL_COMMANDS.contains(&c.name.as_str()) {
            return d;
        }
        if c.name == "echo" || c.name == "printf" {
            for a in &c.args {
                d = d.worse(self.judge_word(s, a, 0));
            }
            return d;
        }
        if c.name == "cat" && c.positional.is_empty() {
            // `cat <<EOF >> $GITHUB_ENV` is a literal when its here document is
            return d;
        }
        d.worse(Data::of(DataKind::Unknown))
    }

    /// `judgeHeredoc`.
    pub fn judge_heredoc(&mut self, s: &Script, h: &Heredoc) -> Data {
        let mut d = Data::default();
        if !self.opts.vars_only {
            d = self.judge_expr_list(&h.exprs, 0);
        }
        if h.quoted || (!h.body.contains('$') && !h.body.contains('`')) {
            return d;
        }
        // The body is expanded by the shell: `${{ }}` is already judged. A plain variable ($NAME or ${NAME}) is judged
        // by its value like in the argument of echo; any other expansion is not a literal.
        let body = RE_EXPRESSION_SPAN.replace_all(&h.body, "");
        if body.contains('`') {
            d = d.worse(Data::of(DataKind::Unknown));
        }
        let mut rest = String::new();
        let mut last = 0;
        let mut names = Vec::new();
        for m in RE_HEREDOC_VAR.find_iter(&body) {
            rest.push_str(&body[last..m.start()]);
            last = m.end();
            names.push(m.as_str().trim_matches(|c| c == '$' || c == '{' || c == '}').to_string());
        }
        rest.push_str(&body[last..]);
        for name in names {
            d = d.worse(self.judge_var(s, &name, 0));
        }
        if rest.contains('$') {
            d = d.worse(Data::of(DataKind::Unknown));
        }
        d
    }

    /// `judgeWordArgs`: judges the expressions and variables of an argument of a command in a substitution; nested
    /// substitutions are judged on their own, as the commands of `Word::subs` are listed at any depth.
    fn judge_word_args(&mut self, s: &Script, w: &Word, depth: usize) -> Data {
        let mut d = Data::default();
        if !self.opts.vars_only {
            d = self.judge_expr_list(&w.exprs, depth);
        }
        for v in &w.vars {
            d = d.worse(self.judge_var(s, v, depth));
        }
        d
    }

    /// `judgeWord`: judges a word of the script: its expressions, and the environment variables and variables of the
    /// script it expands.
    pub fn judge_word(&mut self, s: &Script, w: &Word, depth: usize) -> Data {
        let mut exprs = if self.opts.vars_only { Vec::new() } else { w.exprs.clone() };
        let mut vars = w.vars.clone();
        let mut subs = w.subs.clone();
        if !self.dest.is_empty() {
            // What a pipeline of the substitution or an expansion has made safe does not count.
            let cover = sanitized_commands(s, w, self.dest);
            if !cover.is_empty() {
                subs = w.subs.iter().copied().filter(|c| !cover.contains(c)).collect();
                // `Word::exprs` lists the expressions inside the substitutions too, `Word::vars` only the direct
                // reads: those stay, whatever the covered command reads (`$BODY $(printf '%q' "$BODY")`). An
                // expression in a word of a covered command is taken away once, by its place in the script: the
                // words of the outer and the inner command of a nested substitution both hold it, and the same
                // expression read directly next to them stays. Unlike v2, which took it away by its text, once for
                // each word that held it.
                let covered: Vec<&str> = s
                    .exprs
                    .iter()
                    .filter(|e| {
                        e.loc.offset >= w.loc.offset
                            && e.loc.end <= w.loc.end
                            && cover.iter().any(|&c| {
                                s.commands[c]
                                    .words
                                    .iter()
                                    .any(|a| e.loc.offset >= a.loc.offset && e.loc.end <= a.loc.end)
                            })
                    })
                    .map(|e| e.text.as_str())
                    .collect();
                exprs = subtract_once(exprs, &covered);
            }
            vars = subtract_once(vars, &sanitized_expansions(&w.raw, self.dest));
        }
        let mut d = self.judge_expr_list(&exprs, depth);
        if d.is_untrusted() {
            return d;
        }
        // the output of `gh pr view --json title` and of `git log --format=%s` is text of outsiders
        for &c in &subs {
            if let Some(src) = self.script_taint(s, &s.commands[c])
                && (!self.multiline_only() || src.multiline())
                && !((src.name_only() && self.dest == "GITHUB_ENV")
                    || (src.ref_or_login_only() && self.opts.free_text_only))
            {
                // the name of a branch or of an account is one line: it cannot add a variable to the environment
                let multiline = src.multiline();
                return Data { kind: DataKind::Untrusted, input: src.desc, cmd: true, multiline, via: String::new() };
            }
        }
        if w.subst && (w.subs.is_empty() || (!subs.is_empty() && !benign_subs(s, &subs))) {
            d = d.worse(Data::of(DataKind::Unknown));
        }
        if w.glob {
            d = d.worse(Data::of(DataKind::Unknown));
        }
        if w.subst {
            // the arguments of the commands of a substitution decide what they print
            for &c in &subs {
                for a in &s.commands[c].args {
                    d = d.worse(self.judge_word_args(s, a, depth));
                }
            }
        }
        if w.vars.is_empty() && !w.subst && w.raw.contains('$') && w.exprs.is_empty() {
            return d.worse(Data::of(DataKind::Unknown)); // $1, $@, $$ ...
        }
        for v in &vars {
            d = d.worse(self.judge_var(s, v, depth));
            if d.is_untrusted() {
                return d;
            }
        }
        d
    }

    /// `judgeExprList`: judges the expressions of a value. An expression that is just a variable of the `env`
    /// context is judged by the value it was given in the workflow file.
    pub fn judge_expr_list<S: AsRef<str>>(&mut self, exprs: &[S], depth: usize) -> Data {
        let mut d = Data::default();
        for e in exprs {
            let e = e.as_ref();
            if let Some(name) = env_context_var(e)
                && depth <= 3
            {
                let (ctx, step) = (self.ctx, self.step);
                if let Some(v) = ctx.env_context_value(step, &name) {
                    let mut ed = self.judge_expr_list(&exprs_in(&v.value), depth + 1);
                    if ed.is_untrusted() && ed.via.is_empty() {
                        ed.via = name;
                    }
                    d = d.worse(ed);
                    continue;
                }
            }
            d = d.worse(self.judge_expr(e));
        }
        d
    }

    /// `judgeExpr`: judges one expression. In the metadata of an action, `inputs.*` is whatever the caller passes,
    /// and a workflow can pass the title of an issue: it is an outsider's input, whichever event runs the action.
    fn judge_expr(&self, e: &str) -> Data {
        let d = if self.action && !self.opts.skip_inputs && expr_reads_context(e, "inputs") {
            Data::untrusted(e)
        } else if self.minted_by_job(e) {
            Data::default()
        } else {
            judge_exprs(&[e])
        };
        // only an untrusted value is asked whether it can hold a line break
        if self.multiline_only() && d.is_untrusted() && !expr_may_have_newline(e) {
            return Data::default();
        }
        if self.opts.free_text_only && d.is_untrusted() && expr_is_name(e) {
            return Data::default();
        }
        d
    }

    /// `mintedByJob`: the expression is the token output of a step of the job that mints an app token.
    fn minted_by_job(&self, e: &str) -> bool {
        let Some(n @ ExprNode::ObjectDeref { .. }) = parse_expr_text(e) else { return false };
        let Some(job) = self.job else { return false };
        let Some(path) = chain_path(&n) else { return false };
        let parts: Vec<&str> = path.split('.').collect();
        if parts.len() != 4
            || parts[0] != "steps"
            || parts[2] != "outputs"
            || (parts[3] != "token" && parts[3] != "installation-token")
        {
            return false;
        }
        for st in job.steps.as_deref().unwrap_or_default() {
            if !st.id.as_ref().is_some_and(|id| go_equal_fold(&id.value, parts[1])) {
                continue;
            }
            let Some((_, u)) = step_action(st) else { return false };
            if MINTED_TOKEN_ACTIONS.iter().any(|a| u.is_repo_action(a)) {
                return true;
            }
        }
        false
    }

    /// `guardHolds`: the guard proves the value harmless for the destination.
    fn guard_holds(&self, s: &Script, g: &Guard, dest: &str) -> bool {
        if g.bare && !errexit_at(s, g.loc.offset, self.errexit) {
            return false; // a failing test does not stop a shell that runs without -e
        }
        if !g.regex.is_empty() {
            return validating_regex(&g.regex, dest);
        }
        !g.literals.is_empty() && g.literals.iter().all(|l| charset_safe(l, strict_dest(dest)))
    }

    /// `judgeVar`: judges the value a shell variable has at `at`. The events that can set it are walked backwards,
    /// from the last one before the point:
    ///
    ///   - an unconditional assignment or read decides the value, whatever came before; the walk stops there;
    ///   - a conditional one (in a branch, a loop, a function, a pipeline) may or may not have happened: its value
    ///     counts, and the walk goes on to what was there before it;
    ///   - `+=` adds to the value there was: it counts and the walk goes on;
    ///   - a guard that holds, with no assignment after it, decides the value: it is harmless;
    ///   - anything the analysis cannot see (eval, source, printf -v) makes the value unknown.
    ///
    /// When the walk does not stop, the variable may still hold what the step's environment gave it, which is
    /// judged last. An assignment in a loop that comes after the write counts when the write is in the loop.
    pub fn judge_var(&mut self, s: &Script, name: &str, depth: usize) -> Data {
        if depth > 3 {
            return Data::of(DataKind::Unknown);
        }
        let at = self.at;
        let mut d = Data::default();
        let mut decided = false;
        let evs = flow_events(s, name, at, self.in_loop);
        for e in evs.iter().rev() {
            if decided {
                break;
            }
            match e.kind {
                FlowKind::Guard => {
                    let g = &s.guards[e.idx];
                    if !e.maybe && (g.scope_end == 0 || at < g.scope_end) && self.guard_holds(s, g, self.dest) {
                        decided = true;
                    }
                }
                FlowKind::Assign => {
                    let a: &Assignment = &s.assignments[e.idx];
                    if a.array {
                        d = d.worse(Data::of(DataKind::Unknown));
                        decided = !a.cond && !e.maybe;
                    } else if let Some(v) = &a.value {
                        d = d.worse(self.judge_word_at(s, v, a.loc.offset, depth + 1));
                        decided = !a.append && !a.cond && !e.maybe;
                    } else {
                        decided = a.cmd.is_none() && !a.cond && !e.maybe; // `A=` empties it, `declare A` leaves it
                    }
                }
                FlowKind::Total => {
                    for &ai in &e.assigns {
                        let a = &s.assignments[ai];
                        if let Some(v) = &a.value {
                            d = d.worse(self.judge_word_at(s, v, a.loc.offset, depth + 1));
                        }
                    }
                    decided = !e.maybe;
                }
                FlowKind::Read => {
                    let c = &s.commands[e.idx];
                    d = d.worse(self.judge_read(s, c, depth + 1));
                    decided = !c.cond && !e.maybe;
                }
                FlowKind::ForVar => {
                    let fv = &s.for_vars[e.idx];
                    for w in &fv.items {
                        d = d.worse(self.judge_word_at(s, w, e.off, depth + 1));
                    }
                    if fv.items.iter().any(|w| w.glob) {
                        d = d.worse(Data::of(DataKind::Unknown));
                    }
                    if fv.items.is_empty() {
                        d = d.worse(Data::of(DataKind::Unknown));
                    }
                    decided = at < fv.loc.end; // in the loop the variable is one of the items
                }
                FlowKind::Unknown => d = d.worse(Data::of(DataKind::Unknown)),
            }
            if d.is_untrusted() {
                return d;
            }
        }
        if decided {
            return d;
        }
        d.worse(self.judge_initial(name, depth))
    }

    /// `judgeWordAt`: judges a word as it is at an offset of the script.
    pub fn judge_word_at(&mut self, s: &Script, w: &Word, at: usize, depth: usize) -> Data {
        let saved = self.at;
        self.at = at;
        let d = self.judge_word(s, w, depth);
        self.at = saved;
        d
    }

    /// `judgeRead`: judges what `read` puts in its variables: the here string, or an unknown input.
    fn judge_read(&mut self, s: &Script, c: &Command, depth: usize) -> Data {
        for &r in &c.redirects {
            let r = &s.redirects[r];
            if r.op == "<<<"
                && let Some(t) = &r.target
            {
                return self.judge_word_at(s, t, c.loc.offset, depth);
            }
        }
        Data::of(DataKind::Unknown)
    }

    /// `judgeInitial`: judges what a variable holds when the script has not set it: the environment of the step, of
    /// the job, of the workflow, or the runner.
    pub fn judge_initial(&mut self, name: &str, depth: usize) -> Data {
        let (ctx, step) = (self.ctx, self.step);
        if let Some(v) = ctx.env_value(step, name) {
            let mut ed = self.judge_expr_list(&exprs_in(&v.value), depth + 1);
            if ed.is_untrusted() && ed.via.is_empty() {
                ed.via = name.to_string();
            }
            return ed;
        }
        if RUNNER_PROVIDED_VARS.contains(&name) {
            return Data::default();
        }
        Data::of(DataKind::Unknown)
    }
}

/// `flowKind`: what happens to a variable at an event of the script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowKind {
    /// NAME=value, NAME+=value, NAME=(...), export NAME=value
    Assign,
    /// read NAME
    Read,
    /// for NAME in items
    ForVar,
    /// a test after which the script only goes on when NAME has a checked shape
    Guard,
    /// an if with an else or a case with a default that sets NAME on every path
    Total,
    /// eval, source, printf -v NAME, mapfile NAME: the value is whatever they make it
    Unknown,
}

/// `flowEvent`: one thing that happens to a variable, at an offset of the script. `idx` is the index of the
/// assignment, the command, the for variable or the guard in the script.
#[derive(Debug, Clone)]
struct FlowEvent {
    off: usize,
    kind: FlowKind,
    idx: usize,
    /// The assignments inside a [`FlowKind::Total`].
    assigns: Vec<usize>,
    /// The event is not known to happen before the write in every run: it is later in a loop.
    maybe: bool,
}

/// `flowEvents`: the events that can change the variable before the offset, in execution order (source order, which
/// is execution order for the straight-line script; the branches and loops are marked cond). When the write is in a
/// loop the events after it are listed as well: the next round runs them first.
fn flow_events(s: &Script, name: &str, at: usize, in_loop: bool) -> Vec<FlowEvent> {
    let mut evs = Vec::new();
    let mut add = |mut e: FlowEvent| {
        if e.off >= at {
            if !in_loop {
                return;
            }
            e.maybe = true;
        }
        evs.push(e);
    };
    let ev = |off, kind, idx| FlowEvent { off, kind, idx, assigns: Vec::new(), maybe: false };
    let mut totals: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (ai, a) in s.assignments.iter().enumerate() {
        if a.name != name {
            continue;
        }
        if let Some(c) = a.cmd {
            let c = &s.commands[c];
            if !c.decl && !s.funcs.contains(&c.name) {
                continue; // NAME=value cmd: only the environment of cmd, unless cmd is a function of the script
            }
        }
        let mut inside = false;
        for (ti, t) in s.totals.iter().enumerate() {
            // a total is one event at its end; a write inside it sees the assignments before the write one by one
            if t.name == name && a.loc.offset >= t.loc.offset && a.loc.offset < t.loc.end && t.loc.end <= at {
                totals.entry(ti).or_default().push(ai);
                inside = true;
            }
        }
        if !inside {
            add(ev(a.loc.offset, FlowKind::Assign, ai));
        }
    }
    for (ti, assigns) in totals {
        add(FlowEvent { assigns, ..ev(s.totals[ti].loc.end, FlowKind::Total, ti) });
    }
    for (i, fv) in s.for_vars.iter().enumerate() {
        if fv.name == name {
            add(ev(fv.loc.offset, FlowKind::ForVar, i));
        }
    }
    for (i, g) in s.guards.iter().enumerate() {
        if g.var == name {
            add(ev(g.loc.end, FlowKind::Guard, i));
        }
    }
    for (i, c) in s.commands.iter().enumerate() {
        let off = c.loc.offset;
        if c.name == "read" {
            for p in &c.positional {
                if p.value == name {
                    add(ev(off, FlowKind::Read, i));
                }
            }
        } else if c.tool == "eval" || c.tool == "source" || c.tool == "." || c.name == "eval" {
            add(ev(off, FlowKind::Unknown, i));
        } else if c.name == "printf" {
            for (j, a) in c.args.iter().enumerate() {
                if a.value == "-v" && j + 1 < c.args.len() && (c.args[j + 1].value == name || c.args[j + 1].dynamic()) {
                    add(ev(off, FlowKind::Unknown, i));
                }
            }
        } else if c.name == "mapfile" || c.name == "readarray" {
            for p in &c.positional {
                if p.value == name {
                    add(ev(off, FlowKind::Unknown, i));
                }
            }
        }
    }
    evs.sort_by_key(|e| e.off);
    evs
}

/// `setsErrexitBefore`: errexit is on at the offset: the last `set -e`, `set -o errexit`, `set +e` or `set +o errexit`
/// before it decides, and the shell's default (`bash -e {0}`) when there is none. A `set` that turns errexit off in a
/// branch, a loop or a function may have run, so errexit is off after it; one that turns it on there may not have.
pub fn errexit_at(s: &Script, off: usize, default: bool) -> bool {
    let mut on = default;
    for c in &s.commands {
        if c.name != "set" || c.loc.offset >= off {
            continue;
        }
        if let Some(v) = set_option(&c.args, "errexit", Some(b'e'))
            && (!c.cond || !v)
        {
            on = v;
        }
    }
    on
}
