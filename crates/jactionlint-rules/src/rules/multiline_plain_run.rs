//! The port of rule_multiline_plain_run.go: a `run:` which is written as a plain or quoted scalar over several lines
//! of the file without a block indicator, and whose lines look like separate commands:
//!
//! ```yaml
//! - run: echo "start"
//!   npm ci
//!   npm test
//! ```
//!
//! YAML folds the line breaks of such a scalar into spaces, so the shell runs one command, `echo "start" npm ci npm
//! test`, and the steps after the first never happen. The block indicator `|` keeps the lines.
//!
//! Wrapping a long single command over several lines is legitimate and common, so the rule reports only when a line
//! starts with the name of a command which is not an argument of the command before it: the previous line does not
//! end with an operator (`&&`, `|`, `\`, ...) and does not leave a quote or a bracket open, the command before it is
//! not one that takes a command as an argument (`docker`, `ssh`, `sudo`, `xargs`, ...), and the line starts with a
//! command of the list below, or with an assignment after a command that takes no assignments (`echo a` then `x=1`).
//! A blank line of the scalar is a real line break in the value, so lines that are separated by one are not looked
//! at.
//!
//! The fix writes the scalar as a literal block (`run: |`) with one line of the scalar on each line. It is offered
//! only when that is exact: the scalar is the plain value of a `run:` key written on the line of the key, there is no
//! blank line, no comment and no escape in it, and nothing follows it on its last line.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::{Error, Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_workflow::ast::{Exec, Job, Pos, Step, Str, Workflow, go_space};
use jactionlint_workflow::scalar_map::{byte_col_of, trim_cr};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::word_set;
use crate::support::run_context::RunContext;
use crate::support::source::SourceIndex;

const ID: &str = "multiline-plain-run";

/// `RuleMultilinePlainRun`.
pub struct RuleMultilinePlainRun {
    base: RuleBase,
    ctx: RunContext,
    src: Option<SourceIndex>,
}

impl RuleMultilinePlainRun {
    /// The source of the file gives the column of the finding and lets the rule attach fixes to its findings. It can
    /// be empty.
    pub fn new(src: &[u8]) -> RuleMultilinePlainRun {
        RuleMultilinePlainRun {
            base: RuleBase::new(
                ID,
                "Checks for \"run:\" written over several lines without \"|\", which YAML folds into one line",
            ),
            ctx: RunContext::default(),
            src: (!src.is_empty()).then(|| SourceIndex::new(src)),
        }
    }
}

/// `foldedMessage`: what the shell gets. The text is given only when it is known exactly: YAML folds the lines of the
/// scalar into spaces and keeps a blank line as a line break, `''` of a single quoted scalar is one quote, and the
/// escapes of a double quoted scalar are not decoded here.
fn folded_message(f: &FoldedScalar, lines: usize) -> String {
    let head = format!("this \"run:\" is not a block scalar, so YAML folds its {lines} lines into one line");
    let blank = f.texts.iter().any(String::is_empty);
    let escape = f.style == b'"' && f.texts.iter().any(|l| l.contains('\\'));
    if blank {
        // YAML joins the lines between two blank lines only
        return "this \"run:\" is not a block scalar, so YAML joins the lines of each group between blank lines into one line (a blank line stays a line break), and the shell runs each group as a single command. write `run: |` to keep the lines".to_string();
    }
    if escape {
        return format!(
            "{head} and the shell runs them as a single command (the text is not shown because the double quoted scalar has escapes). write `run: |` to keep the lines"
        );
    }
    let mut text = f.texts.join(" ");
    if f.style == b'\'' {
        text = text.replace("''", "'");
    }
    if text.chars().count() > 80 {
        text = text.chars().take(77).collect::<String>() + "...";
    }
    format!("{head} and the shell runs the single command `{text}`. write `run: |` to keep the lines")
}

/// `foldedScalar`: the source text of a plain or quoted scalar that spans several lines of the file. YAML folds its
/// line breaks into spaces, so the lines are one line of text.
#[derive(Debug, Default)]
struct FoldedScalar {
    /// 0 for a plain scalar, `"` or `'` for a quoted one.
    style: u8,
    /// The text of each line of the scalar in the file, without the indentation and the trailing spaces. The first
    /// line starts at the first character of the value and the last one ends at its last character: quotes are not
    /// part of them. A blank line of the scalar is an empty string.
    lines: Vec<String>,
    /// The lines without the first and the last line of a quoted scalar when they only hold the quote: YAML folds that
    /// line break into a space, so it is not a blank line. A blank line of the scalar is still an empty string.
    texts: Vec<String>,
    /// For each text, the index of its line in `lines`.
    text_line: Vec<usize>,
    /// The lines of the file of the first and the last line of the scalar.
    start_line: usize,
    end_line: usize,
    /// The byte offset in the first line where the scalar starts (at the quote of a quoted one), and the byte offset
    /// in the last line right after its last character (before the closing quote of a quoted one).
    start_col: usize,
    end_col: usize,
}

/// `foldedScalarOf`: the lines of the string when it is a plain or quoted scalar of the file written over several
/// lines. `None` for a block scalar, a scalar on one line and a string that was not read from a file.
fn folded_scalar_of(s: &Str) -> Option<FoldedScalar> {
    let src = s.src.as_ref()?;
    if s.literal {
        return None;
    }
    let lines = src.lines();
    if s.pos.line < 1 || s.pos.line > lines.len() {
        return None;
    }
    let first = trim_cr(&lines[s.pos.line - 1]);
    let start = byte_col_of(first, s.pos.col)?;
    if start >= first.len() {
        return None;
    }
    let mut f = FoldedScalar { start_line: s.pos.line, start_col: start, ..Default::default() };
    match first.as_bytes()[start] {
        b'|' | b'>' => return None,
        c @ (b'"' | b'\'') => f.style = c,
        _ => {}
    }
    let (end_line, end_col) = s.value_byte_at(s.value.len())?;
    if end_line <= s.pos.line || end_line > lines.len() {
        return None;
    }
    f.end_line = end_line;
    for l in s.pos.line..=end_line {
        let text = trim_cr(&lines[l - 1]);
        let mut from = 0;
        let mut to = text.len();
        if l == s.pos.line {
            from = start;
            if f.style != 0 {
                from += 1;
            }
        }
        if l == end_line {
            if end_col > text.len() {
                return None;
            }
            to = end_col;
        }
        if from > to {
            return None;
        }
        let part = String::from_utf8_lossy(&text.as_bytes()[from..to]);
        f.lines.push(part.trim_matches(go_space).to_string());
    }
    f.end_col = end_col;
    let n = f.lines.len();
    for (i, l) in f.lines.iter().enumerate() {
        if l.is_empty() && f.style != 0 && (i == 0 || i == n - 1) {
            continue; // only the quote
        }
        f.texts.push(l.clone());
        f.text_line.push(i);
    }
    Some(f)
}

/// `lineStartCommands`: the commands which, at the start of a line of a folded script, make the line a command of its
/// own.
static LINE_START_COMMANDS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    word_set(
        "echo cd export mkdir rm cp mv cat ls chmod chown touch ln tar unzip zip curl wget npm npx yarn pnpm bun pip pip3 pipx uv poetry make cmake cargo rustup go git gh apt apt-get dpkg brew choco dotnet mvn gradle ./gradlew docker kubectl helm terraform aws gcloud az source set unset exit sleep printf pwd python python3 node bash sh pytest tox nox flake8 black ruff mypy rsync scp mkdocs sphinx-build",
    )
});

/// `launcherWords`: the commands which take another command as an argument, so a command of the next line may be it.
static LAUNCHER_WORDS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    word_set(
        "docker kubectl helm ssh sudo doas env time nice nohup xargs exec timeout watch parallel find bash sh python python3 node xvfb-run command builtin xcrun",
    )
});

/// `assignmentFree`: the commands after which `x=1` on the next line is a separate statement and not an argument.
static ASSIGNMENT_FREE: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    word_set(
        "echo cd mkdir rm cp mv cat ls chmod chown touch ln tar unzip zip curl wget npm npx yarn pnpm bun pip pip3 pipx cargo go git gh apt apt-get brew sleep printf",
    )
});

/// `assignmentRe`.
static ASSIGNMENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=").unwrap());

/// `continuationEnd`: the endings of a line which continue the command on the next one.
const CONTINUATION_END: &[&str] =
    &["&&", "||", "|", ";", "&", "\\", "(", "{", "!", "=", ",", "--", "|&", ">", ">>", "<"];

/// `continuationWords`: the shell keywords which, as the last word of a line, continue the command on the next one.
static CONTINUATION_WORDS: LazyLock<HashSet<&str>> = LazyLock::new(|| word_set("then do else elif in"));

/// `wrapperWords`: the commands which run the command that follows them with a changed environment, and do not change
/// which command it is.
static WRAPPER_WORDS: LazyLock<HashSet<&str>> = LazyLock::new(|| word_set("env command exec time nohup nice"));

/// `commandBoundary`: the index of the first line of the lines which starts a command of its own after a line of
/// another command, or `None` when the lines may be one wrapped command.
fn command_boundary(lines: &[String]) -> Option<usize> {
    let mut group = 0; // the first line of the group of lines that are not separated by a blank line
    for i in 0..=lines.len() {
        if i < lines.len() && !lines[i].is_empty() {
            continue;
        }
        if let Some(idx) = boundary_in(&lines[group..i]) {
            return Some(group + idx);
        }
        group = i + 1;
    }
    None
}

/// `boundaryIn`.
fn boundary_in(lines: &[String]) -> Option<usize> {
    if lines.len() < 2 {
        return None;
    }
    let cmd = effective_word(&lines[0]); // the command the lines so far belong to
    let mut text = lines[0].clone(); // the text of the lines so far
    for (i, l) in lines.iter().enumerate().skip(1) {
        if is_new_command(cmd, &text, first_word(l)) {
            return Some(i);
        }
        text.push(' ');
        text.push_str(l);
    }
    None
}

/// `firstWord`.
fn first_word(line: &str) -> &str {
    line.split_whitespace().next().unwrap_or("")
}

/// `effectiveWord`: the command which a line runs: the first word that is not an assignment (`DEBIAN_FRONTEND=x`), a
/// wrapper (`env`, `time`, `nohup`, ...) or an option of a wrapper. "" when the line has nothing else: the assignments
/// then belong to the command of the next line.
fn effective_word(line: &str) -> &str {
    for w in line.split_whitespace() {
        if ASSIGNMENT_RE.is_match(w) || WRAPPER_WORDS.contains(w) || (w.starts_with('-') && w.len() > 1) {
            continue;
        }
        return w;
    }
    ""
}

/// `isNewCommand`: the line which starts with the word is a command of its own after the text, which is the command
/// `cmd` and the lines folded into it.
fn is_new_command(cmd: &str, text: &str, w: &str) -> bool {
    if !LINE_START_COMMANDS.contains(cmd) {
        return false; // what the text is is not known: a script of the repository, a variable, an assignment, ...
    }
    if LAUNCHER_WORDS.contains(cmd) {
        return false;
    }
    if CONTINUATION_END.iter().any(|end| text.ends_with(end)) {
        return false;
    }
    if text.split_whitespace().last().is_some_and(|l| CONTINUATION_WORDS.contains(l)) {
        return false;
    }
    if opens_more(text) {
        return false;
    }
    if LINE_START_COMMANDS.contains(w) {
        return true;
    }
    ASSIGNMENT_RE.is_match(w) && ASSIGNMENT_FREE.contains(cmd)
}

/// `opensMore`: the text leaves a quote, a bracket or an expression open, so that the next line is part of it.
fn opens_more(text: &str) -> bool {
    if text.matches("${{").count() > text.matches("}}").count() {
        return true;
    }
    let (mut single, mut double, mut backtick) = (false, false, false);
    let mut depth = 0i64;
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\\' if !single => i += 1,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'`' if !single => backtick = !backtick,
            b'(' | b'{' | b'[' if !single && !double => depth += 1,
            b')' | b'}' | b']' if !single && !double => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    single || double || backtick || depth > 0
}

/// `keyPrefix`: the text in front of the value of a `run:` key written on one line: the indentation, an optional `- `
/// of a sequence item and the key.
static KEY_PREFIX: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| regex::bytes::Regex::new(r"^( *)(- +)?run:( +)$").unwrap());

/// `fix` of `RuleMultilinePlainRun`: attaches the fix which writes the scalar as a literal block, or the reason why
/// there is none.
fn attach_fix(x: &SourceIndex, e: &mut Error, f: &FoldedScalar) {
    let mut no = |why: &str| {
        e.no_fix = Some(NoFix { code: NoFixCode::UnsupportedShape, reason: why.to_string(), option: String::new() })
    };
    if !x.valid {
        return;
    }
    if f.end_line > x.line_starts.len() {
        no(
            "the position of the script in the file is unknown, add `|` after `run:` and put each command on its own line by hand",
        );
        return;
    }
    let first = &x.src[x.line_starts[f.start_line - 1]..x.line_end(f.start_line)];
    if f.start_col > first.len() {
        return;
    }
    let Some(m) = KEY_PREFIX.captures(&first[..f.start_col]) else {
        no(
            "the script does not start on the line of the `run:` key, add `|` after `run:` and put each command on its own line by hand",
        );
        return;
    };
    let last = &x.src[x.line_starts[f.end_line - 1]..x.line_end(f.end_line)];
    let mut end = f.end_col;
    if f.style != 0 {
        if end >= last.len() || last[end] != f.style {
            no("the end of the quoted script is not where the fix expects it, add `|` by hand");
            return;
        }
        end += 1;
    }
    if !String::from_utf8_lossy(&last[end..]).trim_matches(go_space).is_empty() {
        no(
            "a comment follows the script, so the fix would move it into the script. add `|` after `run:` and put each command on its own line by hand",
        );
        return;
    }
    if f.texts.iter().any(String::is_empty) {
        no("the script has a blank line, which YAML keeps as a line break, so the fix is not exact. add `|` by hand");
        return;
    }
    if !fixable_lines(&f.texts) {
        no(
            "the fix is offered only when every line is a complete command that starts with a well-known command (no assignment, operator, open quote or bracket, heredoc or backslash), and this script is not like that. add `|` after `run:` and put each command on its own line by hand",
        );
        return;
    }
    let mut body = Vec::with_capacity(f.texts.len());
    for l in &f.texts {
        if l.is_empty() {
            no(
                "the script has a blank line, which YAML keeps as a line break, so the fix is not exact. add `|` by hand",
            );
            return;
        }
        if f.style == b'"' && l.contains('\\') {
            no(
                "the quoted script has an escape, so the fix is not exact. add `|` after `run:` and put each command on its own line by hand",
            );
            return;
        }
        if l.contains(" #") || l.starts_with('#') {
            no(
                "the script has a `#`, which is a comment in the shell but could be one in YAML too, so the fix is not exact. add `|` by hand",
            );
            return;
        }
        body.push(if f.style == b'\'' { l.replace("''", "'") } else { l.clone() });
    }
    let nl = x.newline();
    let width = m.get(1).map_or(0, |g| g.len()) + m.get(2).map_or(0, |g| g.len()) + 2;
    let indent = " ".repeat(width);
    let mut text = String::from("|");
    for l in &body {
        text.push_str(nl);
        text.push_str(&indent);
        text.push_str(l);
    }
    let start = x.line_starts[f.start_line - 1] + f.start_col;
    let stop = x.line_starts[f.end_line - 1] + end;
    e.fix = Some(Fix {
        description: "Write the script as a block scalar".to_string(),
        unsafe_: false,
        edits: vec![TextEdit { start, end: stop, new_text: text }],
    });
}

/// `fixWords`: the closed list of commands that a line must start with for the fix to rewrite the lines: well-known
/// commands which are not assignments, keywords, wrappers, launchers or shells, so each line is a plain command of its
/// own.
static FIX_WORDS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    word_set(
        "echo cd mkdir rm cp mv cat ls chmod chown touch ln tar unzip zip curl wget npm npx yarn pnpm bun pip pip3 pipx uv poetry make cmake cargo rustup go git gh apt apt-get dpkg brew choco dotnet mvn gradle ./gradlew pytest tox nox flake8 black ruff mypy rsync scp sleep printf pwd mkdocs sphinx-build",
    )
});

/// `fixableLines`: the lines are in the narrow shape the fix rewrites: every line starts with a command of
/// [`FIX_WORDS`], ends complete (no backslash, operator or keyword at its end, no quote, bracket, backtick or `$(` left
/// open), has no heredoc, and each one is a command of its own. When in doubt it is false.
fn fixable_lines(lines: &[String]) -> bool {
    if !every_line_starts_a_command(lines) {
        return false;
    }
    lines.iter().all(|l| {
        let w = first_word(l);
        FIX_WORDS.contains(w)
            && !ASSIGNMENT_RE.is_match(w)
            && !l.contains("<<")
            && !opens_more(l)
            && !CONTINUATION_END.iter().any(|end| l.ends_with(end))
            && !l.split_whitespace().last().is_some_and(|w| CONTINUATION_WORDS.contains(w))
    })
}

/// `everyLineStartsACommand`: each line after the first one is a command of its own, so that writing the lines one
/// below the other keeps what each line does. A script where some lines continue the command before them (`make test`
/// then `CC=gcc`) and others do not cannot be rewritten without a guess.
fn every_line_starts_a_command(lines: &[String]) -> bool {
    if lines.len() < 2 {
        return false;
    }
    let mut cmd = effective_word(&lines[0]);
    let mut text = lines[0].as_str();
    for l in &lines[1..] {
        if !is_new_command(cmd, text, first_word(l)) {
            return false;
        }
        cmd = effective_word(l);
        text = l;
    }
    true
}

impl Default for RuleMultilinePlainRun {
    fn default() -> RuleMultilinePlainRun {
        RuleMultilinePlainRun::new(&[])
    }
}

impl Pass for RuleMultilinePlainRun {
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
        let Some(script) = &run.run else { return Ok(()) };
        let sh = self.ctx.shell_name(run);
        if sh == "python" || sh.is_empty() {
            return Ok(()); // not a shell of commands, or not known
        }
        let Some(f) = folded_scalar_of(script) else { return Ok(()) };
        let Some(idx) = command_boundary(&f.texts) else { return Ok(()) };
        let idx = f.text_line[idx];
        let line = f.start_line + idx;
        let mut col = 1;
        if let Some(x) = &self.src
            && line <= x.line_starts.len()
        {
            let text = &x.src[x.line_starts[line - 1]..x.line_end(line)];
            // the indentation is spaces and tabs, a character each
            col = text.iter().take_while(|&&b| b == b' ' || b == b'\t').count() + 1;
        }
        let shown = f.texts.iter().filter(|l| !l.is_empty()).count();
        let end = Pos::new(line, col + f.lines[idx].chars().count());
        let e = self.base.error_id_at(ID, Pos::new(line, col), folded_message(&f, shown));
        e.end_line = end.line;
        e.end_column = end.col;
        if let Some(x) = &self.src {
            attach_fix(x, e, &f);
        }
        Ok(())
    }
}

impl Rule for RuleMultilinePlainRun {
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
    new: |env| vec![Box::new(RuleMultilinePlainRun::new(env.src))],
};

#[cfg(test)]
mod tests;
