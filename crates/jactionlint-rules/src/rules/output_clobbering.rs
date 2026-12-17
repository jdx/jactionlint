//! The port of rule_output_clobbering.go: input that an outsider controls and that is written to $GITHUB_OUTPUT in a
//! way that lets it end the record and add others.
//!
//! The file is read line by line. `name=value` sets an output, and a value that holds a newline ends the record: the
//! rest is read as the next one. The multi-line form `name<<DELIMITER` ... `DELIMITER` has the same flaw when the
//! delimiter is a constant, because the value can hold the delimiter on a line of its own: the one thing that makes
//! the form safe is a delimiter that nobody can guess (`$(uuidgen)`). See CodeQL's actions/output-clobbering/high.
//!
//! The rule judges what is written with the data flow of github-env ([`Flow`]). What differs:
//!
//!   - only input that can hold a line break counts, unless it is written as a whole line (`echo "$TITLE"`), which
//!     is a record of its own (`approved=true`);
//!   - the step needs an `id` and the job (or, in an action, its outputs) must read an output of the step other than
//!     the one that is written: the attacker can only change what is read;
//!   - `inputs.*` of a composite action does not count.

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_shell::runscript::{Command, Heredoc, Redirect, Script, Write};
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

use super::github_env::rule_enabled;
use super::taint::flow::{describe_untrusted, errexit_at, expr_may_have_newline};
use super::taint::run_exprs::{exprs_in, parse_expr_text};
use super::taint::sanitize::{DEST_OUTPUT, DEST_OUTPUT_LINE, command_sanitizes, keeps_sanitized};
use super::taint::{Data, Flow, FlowOptions, GoRe, StepCursor, go_regex, quote, trim_space};
use super::untrusted::conditions::{association_holds, is_association};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::{ExprRef, RefSet, chain_of, collect_expr_refs, condition_exprs, job_refs, workflow_refs};
use crate::support::run_context::{AnalyzedRun, RunContext};

/// `RuleOutputClobbering`.
pub struct RuleOutputClobbering {
    base: RuleBase,
    ctx: RunContext,
    cursor: StepCursor,
    action: bool,
    /// The references of the action file to the outputs of its steps, when the file is one.
    action_refs: Option<RefSet>,
    refs: Option<RefSet>,
}

/// `RuleGitHubEnv{dest: destOutput, skipInputs: true, multilineOnly: true}`.
const OPTIONS: FlowOptions =
    FlowOptions { vars_only: false, skip_inputs: true, multiline_only: true, free_text_only: false };

impl RuleOutputClobbering {
    pub fn new() -> RuleOutputClobbering {
        RuleOutputClobbering {
            base: RuleBase::new(
                "output-clobbering",
                "Checks for input that an outsider controls and that is written to GITHUB_OUTPUT as a record",
            ),
            ctx: RunContext::default(),
            cursor: StepCursor::default(),
            action: false,
            action_refs: None,
            refs: None,
        }
    }
}

impl Default for RuleOutputClobbering {
    fn default() -> RuleOutputClobbering {
        RuleOutputClobbering::new()
    }
}

/// `reUserCheck`: what a script reads to learn the permission or the association of a user, or who the user is.
static RE_USER_CHECK: GoRe = GoRe::new(|| {
    go_regex(
        r#"collaborators/[^\s"]*/permission|author_association|get_?[cC]ollaborator_?[pP]ermission|getCollaboratorPermissionLevel|github\.(triggering_)?actor\b|\.(user|sender)\.login\b"#,
    )
});
/// `reRecordStart`: the first line of a multi-line record: `name<<DELIMITER`.
static RE_RECORD_START: GoRe = GoRe::new(|| go_regex(r"^([A-Za-z_][A-Za-z0-9_.-]*)<<(.+)$"));
/// `reRecordName`: the name of a `name=value` record.
static RE_RECORD_NAME: GoRe = GoRe::new(|| go_regex(r"^([A-Za-z_][A-Za-z0-9_.-]*)="));
/// `reRandomSource`: what makes the delimiter a value that nobody can guess.
static RE_RANDOM_SOURCE: GoRe = GoRe::new(|| {
    go_regex(
        r"\$\{?S?RANDOM\b|\$\(\([^)]*\bS?RANDOM\b|\$\[[^\]]*\bS?RANDOM\b|(?:^|[^$\w{])(?:uuidgen|uuid|mktemp|shuf|secrets)(?:$|\W)|/dev/u?random|\bopenssl\s+rand\b|\bdate\s[^)]*%N",
    )
});
static RE_VAR_REF: GoRe = GoRe::new(|| go_regex(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)"));
/// `reConversion`: a conversion of the format of printf; %% is none.
static RE_CONVERSION: GoRe = GoRe::new(|| go_regex(r"%[-+ #0-9.*]*[a-zA-Z]|%%"));

/// `outputDelimiter`: the open multi-line record: `name<<text`.
struct OutputDelimiter {
    name: String,
    text: String,
    random: bool,
}

/// `outputChunk`: a piece of what a script writes to the file: one command or one line of a here document.
struct OutputChunk<'s> {
    /// The first line of the chunk as written (`$BODY`, `body=$BODY`, `body<<EOF`).
    text: String,
    /// The judgement of the text as the value of a record with a constant name; `d_line` the judgement when the
    /// text is a whole line, which only a strict cut-down makes safe.
    d: Data,
    d_line: Data,
    cmd: Option<&'s Command>,
    /// The names of the records of the lines that hold a value.
    names: Vec<String>,
    /// The printed line of each of the names.
    name_lines: Vec<usize>,
}

/// `gated`: the step runs only for people that the workflow trusts: its condition or the condition of the job lets
/// through only trusted users (see [`user_holds`]). A condition that only reads who the user is
/// (`github.actor != 'dependabot[bot]'`) is none.
fn gated(job: Option<&Job>, n: &Step) -> bool {
    [n.if_.as_ref(), job.and_then(|j| j.if_.as_ref())].into_iter().flatten().any(|c| {
        let (exprs, ok) = condition_exprs(Some(c));
        ok && exprs.iter().any(|e| user_holds(e, true))
    })
}

/// `userHolds`: the expression, when its value is `value`, is only possible for a user that the workflow trusts: the
/// association is a trusted one (see [`association_holds`]), the actor or the login of the user is a constant
/// (`github.actor == 'maintainer'`, `contains(fromJSON('["a","b"]'), github.actor)`), a maintainer set a label
/// (`contains(github.event.pull_request.labels.*.name, 'safe')`), or the pull request comes from the repository
/// itself (`head.repo.full_name == github.repository`, `!head.repo.fork`). It follows the polarity of the
/// expression: `!=`, a negation, and `a || b` with a side that does not hold let other people through.
fn user_holds(n: &ExprNode, value: bool) -> bool {
    match n {
        ExprNode::NotOp { operand, .. } => user_holds(operand, !value),
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (user_holds(left, value), user_holds(right, value));
            if (*kind == LogicalOpKind::And) == value { l || r } else { l && r }
        }
        ExprNode::CompareOp { kind, left, right } if kind.is_equality_op() => {
            let equal = *kind == CompareOpKind::Eq;
            for (a, b) in [(left, right), (right, left)] {
                if let ExprNode::Bool { value: bv, .. } = b.as_ref() {
                    return user_holds(a, value == (equal == *bv)); // `x == false` is `!x`
                }
                if is_association(a) {
                    return association_holds(n, value);
                }
                if identity_field(a) {
                    return value == equal && constant_operand(b);
                }
            }
            false
        }
        ExprNode::FuncCall { callee, args, .. } if go_equal_fold(callee, "contains") && args.len() == 2 => {
            if is_association(&args[1]) {
                return association_holds(n, value);
            }
            let (chain, _, ok) = chain_of(&args[0]);
            let labels = ok && chain.iter().any(|c| c == "labels");
            value && (identity_field(&args[1]) && constant_list(&args[0]) || labels && constant_operand(&args[1]))
        }
        _ => {
            // `!github.event.pull_request.head.repo.fork`
            let (chain, _, ok) = chain_of(n);
            !value && ok && chain.len() == 6 && chain[3..] == ["head", "repo", "fork"]
        }
    }
}

/// `identityField`: the expression is who the user is, the label a maintainer set, or the repository a pull request
/// comes from: what a comparison with a constant restricts to people the workflow trusts.
fn identity_field(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    if !ok || chain.first().is_none_or(|c| c != "github") {
        return false;
    }
    let c: Vec<&str> = chain.iter().map(String::as_str).collect();
    matches!(
        c.as_slice(),
        ["github", "actor" | "triggering_actor"]
            | ["github", "event", _, "user" | "sender" | "actor", "login"]
            | ["github", "event", "sender", "login"]
            | ["github", "event", "label", "name"]
            | ["github", "event", _, "head", "repo", "full_name" | "id"]
            | ["github", "event", _, "head", "repo", "owner", "login"]
    )
}

/// `constantOperand`: the other side of a comparison with who the user is: a literal, the repository or its owner,
/// or a variable of the repository. A value of the event is no constant: the user can choose it.
fn constant_operand(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    if ok {
        let c: Vec<&str> = chain.iter().map(String::as_str).collect();
        return matches!(c.as_slice(), ["github", "repository" | "repository_owner"] | ["vars" | "secrets", ..]);
    }
    let mut lits = 0;
    let mut other = false;
    visit_expr_node(n, |c, _, entering| {
        if !entering {
            return;
        }
        match c {
            ExprNode::String { value, .. } if !value.trim().is_empty() => lits += 1,
            ExprNode::String { .. } | ExprNode::FuncCall { .. } => {}
            _ => other = true,
        }
    });
    lits > 0 && !other
}

/// `constantList`: the list that `contains` searches for who the user is: a JSON array (`fromJSON('["a","b"]')`) or
/// a variable of the repository. A string is searched for a substring, so `contains('alice bob', github.actor)` lets
/// `ali` through.
fn constant_list(n: &ExprNode) -> bool {
    match n {
        ExprNode::FuncCall { callee, args, .. } if go_equal_fold(callee, "fromJSON") && args.len() == 1 => {
            matches!(&args[0], ExprNode::String { value, .. } if value.trim_start().starts_with('['))
        }
        _ => {
            let (chain, _, ok) = chain_of(n);
            ok && matches!(chain.first().map(String::as_str), Some("vars" | "secrets"))
        }
    }
}

/// `untrustedValues`: the values of a permission, an association or a flag that anybody can have.
fn untrusted_value(v: &str) -> bool {
    matches!(
        go_to_lower(v.trim()).as_str(),
        "" | "none"
            | "read"
            | "triage"
            | "false"
            | "null"
            | "contributor"
            | "first_timer"
            | "first_time_contributor"
            | "mannequin"
    )
}

/// `scriptGates`: the offsets in the script up to which a check stops it unless the user is trusted, each with the
/// offset where it ends (0 for the end of the script): a guard (`[[ "$P" == admin ]] || exit 1`, `if [[ $P != write
/// ]]; then exit 1; fi`, a `case` with `*) exit 1`) of a variable that holds the permission, the association or the
/// login of the user (`P=$(gh api "repos/$R/collaborators/$U/permission" --jq .permission)`, an `env:` value
/// `${{ github.event.comment.author_association }}`), which lets through only values that not anybody has. A script
/// that only prints the permission, or tests it without leaving, holds nobody back.
fn script_gates(ctx: &RunContext, n: &Step, s: &Script, errexit: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for g in &s.guards {
        if g.bare && !errexit_at(s, g.loc.offset, errexit) {
            continue;
        }
        let assigned = s.assignments.iter().rfind(|a| a.name == g.var && a.loc.offset < g.loc.offset);
        let reads_user = match assigned {
            Some(a) => a
                .value
                .as_ref()
                .is_some_and(|v| RE_USER_CHECK.is_match(&v.raw) || v.exprs.iter().any(|e| RE_USER_CHECK.is_match(e))),
            None => ctx.env_context_value(n, &g.var).is_some_and(|v| RE_USER_CHECK.is_match(&v.value)),
        };
        if !reads_user {
            continue;
        }
        let allowed = if g.regex.is_empty() {
            !g.literals.is_empty() && !g.literals.iter().any(|l| untrusted_value(l))
        } else {
            regex_values(&g.regex).is_some_and(|vs| !vs.iter().any(|v| untrusted_value(v)))
        };
        if allowed {
            out.push((g.loc.end, g.scope_end));
        }
    }
    out
}

/// `regexValues`: the words a pattern `^word$` or `^(a|b)$` matches; None for any other pattern.
fn regex_values(re: &str) -> Option<Vec<&str>> {
    let inner = re.strip_prefix('^')?.strip_suffix('$')?;
    let words: Vec<&str> = match inner.strip_prefix('(').and_then(|i| i.strip_suffix(')')) {
        Some(group) => group.split('|').collect(),
        None => vec![inner],
    };
    words
        .iter()
        .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        .then_some(words)
}

/// `writeStart`: the offset where a write starts: its first producer, or its redirect.
fn write_start(s: &Script, w: &Write<'_>) -> usize {
    w.producers.iter().map(|&i| s.commands[i].loc.offset).chain([w.redirect.loc.offset]).min().unwrap_or(0)
}

/// `chunksOf`: splits a write into its pieces in the order they are written: the commands that print, then the
/// lines of the here document that feeds them.
fn chunks_of<'s>(f: &mut Flow<'_>, s: &'s Script, w: &Write<'_>) -> Vec<OutputChunk<'s>> {
    let mut producers: Vec<&Command> = w.producers.iter().map(|&i| &s.commands[i]).collect();
    producers.sort_by_key(|p| p.loc.offset);
    f.in_loop = false;
    let mut out = Vec::new();
    let judge = |f: &mut Flow<'_>, dest: &'static str, run: &mut dyn FnMut(&mut Flow<'_>) -> Data| {
        f.dest = dest;
        let d = run(f);
        f.dest = DEST_OUTPUT;
        d
    };
    for p in producers {
        f.at = p.loc.offset;
        f.in_loop = p.loop_body || p.in_func;
        let reach_v = reaches_file(s, p, w.redirect, DEST_OUTPUT);
        let reach_l = reaches_file(s, p, w.redirect, DEST_OUTPUT_LINE);
        if !reach_v && !reach_l {
            continue;
        }
        let mut text = printed_text(p);
        if text.is_empty() {
            // `tee -a "$GITHUB_OUTPUT" <<< "body=$BODY"`: the here string is what is written
            for &r in &p.redirects {
                let r = &s.redirects[r];
                if r.op == "<<<"
                    && let Some(t) = &r.target
                {
                    text = t.value.clone();
                }
            }
        }
        let (name_lines, names) = untrusted_record_names(f, s, p).into_iter().unzip();
        let mut c = OutputChunk { text, d: Data::default(), d_line: Data::default(), cmd: Some(p), names, name_lines };
        if reach_v {
            c.d = judge(f, DEST_OUTPUT, &mut |f| f.judge_command(s, p));
        }
        if reach_l {
            c.d_line = judge(f, DEST_OUTPUT_LINE, &mut |f| f.judge_command(s, p));
        }
        out.push(c);
    }
    if let Some(h) = w.heredoc {
        f.at = w.redirect.loc.offset;
        let body = h.body.strip_suffix('\n').unwrap_or(&h.body);
        for line in body.split('\n') {
            let mut one = |f: &mut Flow<'_>| {
                if !h.quoted {
                    let hd = Heredoc {
                        quoted: h.quoted,
                        body: line.to_string(),
                        exprs: exprs_in(line),
                        ..Default::default()
                    };
                    return f.judge_heredoc(s, &hd);
                }
                f.judge_expr_list(&exprs_in(line), 0)
            };
            let d = judge(f, DEST_OUTPUT, &mut one);
            let d_line = judge(f, DEST_OUTPUT_LINE, &mut one);
            out.push(OutputChunk {
                text: line.to_string(),
                d,
                d_line,
                cmd: None,
                names: Vec::new(),
                name_lines: Vec::new(),
            });
        }
    }
    out
}

/// `recordsAfterCloser`: the command goes on with plain records after its line `at`, which closed a record: it
/// prints more lines and none of them starts a record with a delimiter.
fn records_after_closer(c: Option<&Command>, at: usize) -> bool {
    let Some(c) = c else { return false };
    let lines = printed_lines(c);
    if lines.len() < at + 2 {
        return false;
    }
    lines[at + 1..].iter().all(|l| !RE_RECORD_START.is_match(trim_space(l)))
}

/// The printed line, after the first, of the command that writes the opener of a record and closes it again
/// (`printf 'body<<%s\n%s\n%s\n' "$d" "$BODY" "$d"`): the first line after it that is the delimiter as the shell
/// expands it.
fn closer_line(c: Option<&Command>, delim: &str) -> Option<usize> {
    let c = c?;
    let lines = printed_lines(c);
    let mut before = lines.first()?.clone();
    for (i, l) in lines.iter().enumerate().skip(1) {
        let t = trim_space(l);
        before.push('\n');
        before.push_str(t);
        // the conversions of the lines before it take the first arguments
        if printf_delimiter(Some(c), &before, t) == delim {
            return Some(i);
        }
    }
    None
}

/// `isWholeLine`: the first line of a text has no constant record name in front of it (`name=` or `name<<`).
fn is_whole_line(text: &str) -> bool {
    let t = trim_space(text);
    !RE_RECORD_START.is_match(t) && !RE_RECORD_NAME.is_match(t)
}

/// `transparentCommands`: the commands that pass on the text that they read, perhaps changed.
const TRANSPARENT_COMMANDS: &[&str] = &[
    "cat", "tee", "sed", "tr", "cut", "sort", "uniq", "head", "tail", "grep", "egrep", "fgrep", "awk", "gawk", "fold",
    "nl", "rev", "tac", "column", "paste", "jq", "yq", "envsubst",
];

/// `reachesFile`: what the command prints goes into the file: it is not the test of an `if` or a loop, its output is
/// not redirected elsewhere, and every later stage of its pipeline passes the text on without cutting it down to
/// something that cannot add a record. A stage that cuts it down counts only when every stage after it keeps the
/// text cut down ([`keeps_sanitized`]): `tr -d '\n' | sed 's/X/\n/g'` writes newlines again.
fn reaches_file(s: &Script, c: &Command, file: &Redirect, dest: &str) -> bool {
    if c.tested || c.loop_cond {
        return false;
    }
    for &ri in &c.redirects {
        let r = &s.redirects[ri];
        if std::ptr::eq(r, file) || (!r.fd.is_empty() && r.fd != "1") {
            continue;
        }
        if matches!(r.op.as_str(), ">" | ">>" | ">|" | "&>" | "&>>" | ">&") {
            return false;
        }
    }
    let Some(p) = c.pipeline else { return true };
    let stages = &s.pipelines[p].stages[c.stage + 1..];
    for (i, st) in stages.iter().enumerate() {
        for &sc in &st.commands {
            let sc = &s.commands[sc];
            if !TRANSPARENT_COMMANDS.contains(&sc.name.as_str()) || discards_output(sc) {
                return false;
            }
            if command_sanitizes(sc, dest).satisfies(dest)
                && stages[i + 1..].iter().all(|st| st.commands.iter().all(|&k| keeps_sanitized(&s.commands[k], dest)))
            {
                return false;
            }
        }
    }
    true
}

/// `discardsOutput`: the command prints nothing: `grep -q`.
fn discards_output(c: &Command) -> bool {
    match c.name.as_str() {
        "grep" | "egrep" | "fgrep" => {
            c.has_flag(&["-q", "--quiet", "--silent", "-l", "-L", "--files-with-matches", "--files-without-match"])
        }
        _ => false,
    }
}

/// `printedText`: the text a printing command writes, as it is written in the script: the first argument of echo
/// (without its options) or the format of printf. It is "" for any other command.
fn printed_text(c: &Command) -> String {
    if c.name != "echo" && c.name != "printf" {
        return String::new();
    }
    let mut escapes = c.name == "printf";
    for a in &c.args {
        if c.name == "echo" && a.value.starts_with('-') && !a.dynamic() {
            escapes = escapes || a.value.contains('e'); // `echo -e` reads \n as a line break
            continue;
        }
        let mut v = a.value.clone();
        if escapes {
            v = v.replace(r"\n", "\n");
            if let Some(t) = v.strip_suffix('\n') {
                v = t.to_string();
            }
            if let Some(i) = v.find('\n') {
                v.truncate(i);
            }
        }
        return v;
    }
    String::new()
}

/// `printedLines`: [`printed_text`] for all the lines that the command prints.
fn printed_lines(c: &Command) -> Vec<String> {
    if c.name != "echo" && c.name != "printf" {
        return Vec::new();
    }
    let mut escapes = c.name == "printf";
    for a in &c.args {
        if c.name == "echo" && a.value.starts_with('-') && !a.dynamic() {
            escapes = escapes || a.value.contains('e');
            continue;
        }
        let mut v = a.value.clone();
        if escapes {
            v = v.replace(r"\n", "\n");
        }
        return v.trim_end_matches('\n').split('\n').map(str::to_string).collect();
    }
    Vec::new()
}

/// `untrustedRecordNames`: the names of the records, among the lines that an echo or a printf prints, whose value is
/// untrusted text that can hold a line break, or untrusted text at all when the line is a whole record.
fn untrusted_record_names(f: &mut Flow<'_>, s: &Script, p: &Command) -> Vec<(usize, String)> {
    if p.name != "echo" && p.name != "printf" {
        return Vec::new();
    }
    let words: Vec<_> =
        p.args.iter().filter(|a| !(p.name == "echo" && a.value.starts_with('-') && !a.dynamic())).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let (first, rest) = (words[0], &words[1..]);
    f.at = p.loc.offset;
    f.in_loop = p.loop_body || p.in_func;
    let mut conv = 0;
    let mut names = Vec::new();
    for (i, l) in printed_lines(p).into_iter().enumerate() {
        let mut tainted = false;
        let whole = is_whole_line(&l);
        // a whole line is a record even without a line break
        let hostile = |d: Data| d.is_untrusted() && (whole || d.may_have_newline());
        f.dest = if whole { DEST_OUTPUT_LINE } else { DEST_OUTPUT };
        for m in RE_VAR_REF.captures_iter(&l) {
            for v in &first.vars {
                if *v == m[1] && hostile(f.judge_var(s, v, 0)) {
                    tainted = true;
                }
            }
        }
        if !first.exprs.is_empty() && l.contains("${{") && hostile(f.judge_expr_list(&exprs_in(&l), 0)) {
            tainted = true;
        }
        if p.name == "printf" {
            for cv in RE_CONVERSION.find_iter(&l) {
                if cv.as_str() == "%%" {
                    continue;
                }
                if conv < rest.len() && hostile(f.judge_word(s, rest[conv], 0)) {
                    tainted = true;
                }
                conv += 1;
            }
        }
        if !tainted {
            continue;
        }
        let t = trim_space(&l);
        if let Some(m) = RE_RECORD_START.captures(t) {
            names.push((i, m[1].to_string()));
        } else if let Some(m) = RE_RECORD_NAME.captures(t) {
            names.push((i, m[1].to_string()));
        } else {
            names.push((i, String::new())); // a whole line: the attacker writes the name too
        }
    }
    f.dest = DEST_OUTPUT;
    names
}

/// `randomText`: the text, as the shell expands it at the offset, holds something that nobody can guess: a random
/// source, a variable of the script that was assigned one, or an environment value of the workflow that holds a
/// secret or the token.
fn random_text(f: &Flow<'_>, s: &Script, step: &Step, text: &str, at: usize, depth: usize) -> bool {
    if !text.contains(['$', '`']) {
        return false; // EOF, END_OF_OUTPUT, ghadelimiter: a constant
    }
    if RE_RANDOM_SOURCE.is_match(text) {
        return true;
    }
    if depth > 4 {
        return true; // too deep to follow: do not report
    }
    for m in RE_VAR_REF.captures_iter(text) {
        let name = &m[1];
        // the assignment in effect for the command: the last plain one before it
        let mut last = None;
        for a in &s.assignments {
            if a.name != name || a.value.is_none() || a.loc.offset >= at || a.cmd.is_some_and(|c| !s.commands[c].decl) {
                continue;
            }
            if last.is_none_or(|l: &jactionlint_shell::runscript::Assignment| a.loc.offset > l.loc.offset) {
                last = Some(a);
            }
        }
        if let Some(last) = last {
            if random_text(f, s, step, &last.value.as_ref().unwrap().raw, last.loc.offset, depth + 1) {
                return true;
            }
            continue;
        }
        if let Some(v) = f.ctx.env_value(step, name) {
            // what the workflow set is a constant, an expression that has a value somebody can read or choose, or a
            // secret or the token
            if exprs_unguessable(&v.value) {
                return true;
            }
            continue;
        }
        return true; // not known: do not report
    }
    false
}

/// `printfDelimiter`: resolves the conversions of the delimiter of a record that printf writes to the words they
/// take. It returns the text unchanged for any other command, and "$UNKNOWN_PRINTF_ARGUMENT" when an argument is
/// missing.
fn printf_delimiter(c: Option<&Command>, line: &str, delim: &str) -> String {
    let Some(c) = c else { return delim.to_string() };
    if c.name != "printf" || !delim.contains('%') || c.args.is_empty() {
        return delim.to_string();
    }
    let args = &c.args[1..];
    let mut idx = RE_CONVERSION.find_iter(line.strip_suffix(delim).unwrap_or(line)).count();
    RE_CONVERSION
        .replace_all(delim, |caps: &regex::Captures| {
            if &caps[0] == "%%" {
                return "%".to_string();
            }
            idx += 1;
            if idx - 1 < args.len() {
                return args[idx - 1].raw.trim_matches(['"', '\'']).to_string();
            }
            "$UNKNOWN_PRINTF_ARGUMENT".to_string()
        })
        .into_owned()
}

/// `exprsUnguessable`: a value of the workflow holds an expression that nobody can guess: a secret or the token.
fn exprs_unguessable(value: &str) -> bool {
    for e in exprs_in(value) {
        let Some(n) = parse_expr_text(&e) else { continue };
        let mut refs: Vec<ExprRef> = Vec::new();
        collect_expr_refs(&n, None, &mut refs);
        for r in &refs {
            if r.chain[0] == "secrets" || (r.chain.len() == 2 && r.chain[0] == "github" && r.chain[1] == "token") {
                return true;
            }
        }
    }
    false
}

/// `clobberable`: the job reads an output of the step other than the names: that is what an attacker can set.
fn clobberable(rs: &RefSet, id: &str, names: &[String]) -> bool {
    if rs.unknown {
        return false; // a reference may be in an expression that does not parse; the rule reports only what it knows
    }
    for r in &rs.refs {
        let c = &r.chain;
        if c.len() < 3 || c[0] != "steps" || !go_equal_fold(&c[1], id) || c[2] != "outputs" {
            continue;
        }
        if c.len() == 3 {
            return true; // the whole object: toJSON(steps.id.outputs)
        }
        if !names.iter().any(|n| c[3] == go_to_lower(n)) {
            return true;
        }
    }
    false
}

fn name_or_value(name: &str) -> &str {
    if name.is_empty() { "name" } else { name }
}

impl RuleOutputClobbering {
    /// `outputRefs`: the references of the job (or of the action) to outputs of the steps.
    fn output_refs(&mut self) -> &RefSet {
        if self.refs.is_none() {
            self.refs = Some(if let Some(r) = &self.action_refs {
                r.clone() // the outputs of the action
            } else if let Some(j) = self.cursor.job() {
                job_refs(j)
            } else {
                RefSet { unknown: true, ..RefSet::default() }
            });
        }
        self.refs.as_ref().unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        a: &AnalyzedRun<'_>,
        id: &str,
        w: &Write<'_>,
        c: &OutputChunk<'_>,
        name: &str,
        delim: &str,
        kind: &str,
    ) {
        // the record of the line that holds the value is the one that the attacker writes
        let names = if kind == "delimiter" || c.names.is_empty() { vec![name.to_string()] } else { c.names.clone() };
        if !clobberable(self.output_refs(), id, &names) {
            return;
        }
        let r = w.redirect;
        let src = format!("untrusted input {}", describe_untrusted(&c.d));
        let msg = if kind == "line" {
            format!(
                "{src} is written to $GITHUB_OUTPUT as a whole line, so an attacker who controls it writes the name of the record too (approved=true) and sets the other outputs of the step (steps.{id}.outputs.*) that later steps trust. write it after a constant name (name=$value), or cut it down to letters, digits, _ and - (tr -cd 'a-zA-Z0-9_-')"
            )
        } else if kind == "delimiter" {
            format!(
                "{src} is written to $GITHUB_OUTPUT between the delimiter {}, which is a constant, so the value can hold a line with the delimiter and then any other record: an attacker who controls it sets the other outputs of the step (steps.{id}.outputs.*) that later steps trust. a constant delimiter is not a fix. use a delimiter that nobody can guess (delimiter=$(uuidgen); echo \"{name}<<$delimiter\" ...; echo \"$delimiter\") or write a value without line breaks",
                quote(delim)
            )
        } else {
            let what = if name.is_empty() {
                "a record".to_string()
            } else {
                format!("the record {}", quote(&format!("{name}=...")))
            };
            format!(
                "{src} is written to $GITHUB_OUTPUT as {what} and can hold a line break: an attacker who controls it ends the record and adds others, so it sets the other outputs of the step (steps.{id}.outputs.*) that later steps trust. write a value without line breaks (validate it, or cut it down with tr -d '\\n'), or write it between a delimiter that nobody can guess (delimiter=$(uuidgen); echo \"{}<<$delimiter\" ...; echo \"$delimiter\")",
                name_or_value(name)
            )
        };
        let e = self.base.error_id_at("output-clobbering", a.pos(r.loc.offset), msg);
        let end = a.pos(r.loc.end);
        e.end_line = end.line;
        e.end_column = end.col;
    }
}

impl Pass for RuleOutputClobbering {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.action = n.action.is_some();
        self.action_refs = self.action.then(|| workflow_refs(n));
        self.refs = None;
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.cursor.enter_job(n);
        self.refs = None;
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.cursor.leave_job();
        self.refs = None;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.cursor.visit_step();
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(id) = n.id.as_ref().filter(|id| !id.value.is_empty() && !id.contains_expression()) else {
            return Ok(());
        };
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        let s = &a.script;
        let mut writes = s.writes_to(&["GITHUB_OUTPUT"]);
        if writes.is_empty() || gated(self.cursor.job(), n) {
            return Ok(());
        }
        let errexit = self.ctx.shell_errexit(run);
        let gates = script_gates(&self.ctx, n, s, errexit);
        writes.retain(|w| {
            let at = write_start(s, w);
            !gates.iter().any(|&(from, to)| from <= at && (to == 0 || at < to))
        });
        if writes.is_empty() {
            return Ok(());
        }
        let mut f = Flow::new(&self.ctx, &self.cursor, n, self.action, OPTIONS);
        f.errexit = errexit;
        f.dest = DEST_OUTPUT;
        let step = f.step;
        let mut open: Option<OutputDelimiter> = None;
        let mut reports = Vec::new();
        for w in &writes {
            for mut c in chunks_of(&mut f, s, w) {
                let t = trim_space(&c.text).to_string();
                // a text that is a whole line is judged strictly, except inside a multi-line record: one line of it
                // is a record already, so an input without line breaks (a title) can forge one
                let whole = open.is_none() && is_whole_line(&t) && !RE_RECORD_START.is_match(&t);
                if whole {
                    c.d = c.d_line.clone();
                }
                if let Some(o) = &open {
                    // the closer is compared as the shell expands it
                    if printf_delimiter(c.cmd, &t, &t) == o.text {
                        open = None;
                        // the same command can go on with records after the closer: judge the ones it names, but
                        // never open another record from it
                        if c.d.is_untrusted()
                            && expr_may_have_newline(&c.d.input)
                            && !c.names.is_empty()
                            && records_after_closer(c.cmd, 0)
                        {
                            let name = c.names[0].clone();
                            reports.push((w, c, name, String::new(), "record"));
                        }
                        continue;
                    }
                    if c.d.is_untrusted() && c.d.may_have_newline() && !o.random {
                        let (name, text) = (o.name.clone(), o.text.clone());
                        reports.push((w, c, name, text, "delimiter"));
                    }
                    continue;
                }
                if let Some(m) = RE_RECORD_START.captures(&t) {
                    let at = c.cmd.map_or(w.redirect.loc.offset, |cmd| cmd.loc.offset);
                    let delim = printf_delimiter(c.cmd, &t, &m[2]);
                    let random = random_text(&f, s, step, delim.trim_matches(['"', '\'']), at, 0);
                    let o = OutputDelimiter { name: m[1].to_string(), text: delim, random };
                    // the same command can print the value and the closer too: the record is closed after it, as
                    // after a later command that prints the closer
                    let closer = closer_line(c.cmd, &o.text);
                    // a printf or an echo that writes the delimiter and the value in one command
                    if c.d.is_untrusted() && c.d.may_have_newline() && !o.random {
                        let (name, text) = (o.name.clone(), o.text.clone());
                        reports.push((w, c, name, text, "delimiter"));
                    } else if let Some(at) = closer
                        && c.d.is_untrusted()
                        && expr_may_have_newline(&c.d.input)
                        && records_after_closer(c.cmd, at)
                        && c.name_lines.iter().any(|&l| l > at)
                    {
                        // judge the records it goes on with after the closer, not the value inside the record
                        (c.name_lines, c.names) = c
                            .name_lines
                            .iter()
                            .zip(&c.names)
                            .filter(|&(&l, _)| l > at)
                            .map(|(&l, n)| (l, n.clone()))
                            .unzip();
                        let name = c.names[0].clone();
                        reports.push((w, c, name, String::new(), "record"));
                    }
                    open = if closer.is_some() { None } else { Some(o) };
                    continue;
                }
                if c.d.is_untrusted() && (whole || c.d.may_have_newline()) {
                    let name = if let Some(n) = c.names.first() {
                        n.clone() // the record whose value is untrusted, not the first of the command
                    } else if let Some(m) = RE_RECORD_NAME.captures(&t) {
                        m[1].to_string()
                    } else {
                        String::new()
                    };
                    let kind = if c.d.may_have_newline() { "record" } else { "line" };
                    reports.push((w, c, name, String::new(), kind));
                }
            }
        }
        drop(f);
        for (w, c, name, delim, kind) in reports {
            self.report(&a, &id.value, w, &c, &name, &delim, kind);
        }
        Ok(())
    }
}

impl Rule for RuleOutputClobbering {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "output-clobbering",
    ids: &["output-clobbering"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "output-clobbering") {
            return vec![];
        }
        vec![Box::new(RuleOutputClobbering::new())]
    },
};

#[cfg(test)]
mod tests;
