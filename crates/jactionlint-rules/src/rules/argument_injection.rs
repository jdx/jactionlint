//! The port of rule_argument_injection.go: free text that an outsider writes and that a script puts into the program
//! text or the options of a command that can run code or write files with them.
//!
//!   - `sed "s/PLACEHOLDER/$BODY/g"`: a value with a slash ends the command and the rest is a program of its own.
//!     GNU sed runs a command with the `e` command and the `e` flag of `s`, and `w` and `r` write and read files. The
//!     text of an `awk` program is the same (`system()`), and so is the command that `find -exec` runs, and an
//!     unquoted value that the shell splits into words can add `-exec` to a `find`.
//!   - `wget`, `curl` and `git clone` take a quoted value as one word, and a value that starts with a dash is an
//!     option. The value must be the whole word or start it, it must be a word that is not the value of an option,
//!     and nothing may end the options with `--` before it.
//!
//! Only free text counts: a body, a comment, a title, a commit message, a name an author chose. The value is judged
//! like in command-injection, with the strictest charset (letters, digits and a dash) as the only safe shape.

use std::sync::Arc;

use jactionlint_shell::runscript::{Command, Script, Word};
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

use super::github_env::rule_enabled;
use super::taint::flow::describe_untrusted;
use super::taint::{Data, Flow, FlowOptions, GoRe, StepCursor, go_regex};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::run_context::RunContext;

/// `RuleArgumentInjection`.
pub struct RuleArgumentInjection {
    base: RuleBase,
    ctx: RunContext,
    cursor: StepCursor,
    action: bool,
}

/// `RuleGitHubEnv{dest: "GITHUB_PATH", varsOnly: true, skipInputs: true, freeTextOnly: true}`.
const OPTIONS: FlowOptions =
    FlowOptions { vars_only: true, skip_inputs: true, multiline_only: false, free_text_only: true };

impl RuleArgumentInjection {
    pub fn new() -> RuleArgumentInjection {
        RuleArgumentInjection {
            base: RuleBase::new(
                "argument-injection",
                "Checks for free text of an outsider in the program text or the options of sed, awk, find, curl, wget and git clone",
            ),
            ctx: RunContext::default(),
            cursor: StepCursor::default(),
            action: false,
        }
    }
}

impl Default for RuleArgumentInjection {
    fn default() -> RuleArgumentInjection {
        RuleArgumentInjection::new()
    }
}

/// `judge`: judges a word of the command at its place. Only free text of an outsider counts.
fn judge(f: &mut Flow<'_>, s: &Script, c: &Command, w: &Word) -> Data {
    f.at = c.loc.offset;
    f.in_loop = c.loop_body || c.in_func;
    let d = f.judge_word(s, w, 0);
    if d.is_untrusted() { d } else { Data::default() }
}

/// `reFindOptimise`: the global option -O<n> of find, which sets the level of the optimiser.
static RE_FIND_OPTIMISE: GoRe = GoRe::new(|| go_regex(r"^-O\d*$"));

/// `findArgPredicates`: the predicates of find that take one word as their operand.
const FIND_ARG_PREDICATES: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-wholename",
    "-iwholename",
    "-regex",
    "-iregex",
    "-lname",
    "-ilname",
    "-type",
    "-xtype",
    "-perm",
    "-user",
    "-group",
    "-uid",
    "-gid",
    "-newer",
    "-anewer",
    "-cnewer",
    "-size",
    "-mtime",
    "-atime",
    "-ctime",
    "-mmin",
    "-amin",
    "-cmin",
    "-maxdepth",
    "-mindepth",
    "-samefile",
    "-fstype",
    "-links",
    "-inum",
    "-used",
    "-printf",
    "-fprint",
    "-fprint0",
    "-context",
];

type Sink = Option<(Arc<Word>, Data, &'static str)>;

/// `findSink`: the words of find that can run code or add a predicate: the command of -exec, a value that the shell
/// splits (outside double quotes), and a quoted value in the place of a predicate (after the first path). The global
/// options before the starting points, the first path, the operands of the predicates and the words of the command
/// of -exec are left alone.
fn find_sink(f: &mut Flow<'_>, s: &Script, c: &Command) -> Sink {
    let args = &c.args;
    let mut seen_predicate = false;
    let mut paths = 0;
    let mut i = 0;
    let split = |f: &mut Flow<'_>, w: &Arc<Word>| -> Sink {
        if is_unquoted_expansion(w) {
            let d = judge(f, s, c, w);
            if d.is_untrusted() {
                return Some((w.clone(), d, "find-split"));
            }
        }
        None
    };
    while i < args.len() {
        let w = &args[i];
        let v = w.value.as_str();
        let stat = !w.dynamic();
        if stat && matches!(v, "-exec" | "-execdir" | "-ok" | "-okdir") {
            seen_predicate = true;
            if i + 1 < args.len() {
                let d = judge(f, s, c, &args[i + 1]);
                if d.is_untrusted() {
                    return Some((args[i + 1].clone(), d, "find-exec"));
                }
            }
            i += 1;
            while i < args.len() && !matches!(args[i].value.as_str(), ";" | r"\;" | "+") {
                if let Some(k) = split(f, &args[i]) {
                    return Some(k);
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if stat && matches!(v, "-H" | "-L" | "-P") {
            i += 1;
            continue;
        }
        if stat && !seen_predicate && paths == 0 && (v == "-D" || RE_FIND_OPTIMISE.is_match(v)) {
            // the global options come before the starting points: -D takes the next word, -O<n> has its level
            // attached
            if v == "-D" && i + 1 < args.len() {
                i += 1;
                if let Some(k) = split(f, &args[i]) {
                    return Some(k);
                }
            }
            i += 1;
            continue;
        }
        if stat && (v.starts_with('-') && v.len() > 1 || matches!(v, "(" | r"\(" | "!" | r"\!")) {
            seen_predicate = true;
            let mut operands = if FIND_ARG_PREDICATES.contains(&v) || v.starts_with("-newer") {
                1
            } else if v == "-fprintf" {
                2
            } else {
                0
            };
            // the operand is a value, not a predicate; only the shell can make it more by splitting it
            while operands > 0 && i + 1 < args.len() {
                i += 1;
                if let Some(k) = split(f, &args[i]) {
                    return Some(k);
                }
                operands -= 1;
            }
            i += 1;
            continue;
        }
        if !seen_predicate {
            paths += 1;
        }
        // an expansion that the shell splits is dangerous wherever it is
        if is_unquoted_expansion(w) {
            let d = judge(f, s, c, w);
            if d.is_untrusted() {
                return Some((w.clone(), d, "find-split"));
            }
            i += 1;
            continue;
        }
        // a quoted value where a predicate can stand: after the first path
        if (seen_predicate || paths > 1) && starts_with_var(w) {
            let d = judge(f, s, c, w);
            if d.is_untrusted() {
                return Some((w.clone(), d, "find-predicate"));
            }
        }
        i += 1;
    }
    None
}

/// `gitGlobalValueFlags`: the options of git before the subcommand that take the next word as their value.
const GIT_GLOBAL_VALUE_FLAGS: &[&str] =
    &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"];

/// `gitCloneValueFlags`: the options of git clone that take the next word as their value.
const GIT_CLONE_VALUE_FLAGS: &[&str] = &[
    "-b",
    "--branch",
    "-o",
    "--origin",
    "-c",
    "--config",
    "--depth",
    "-j",
    "--jobs",
    "--reference",
    "--reference-if-able",
    "--separate-git-dir",
    "--template",
    "-u",
    "--upload-pack",
    "--server-option",
    "--filter",
    "--shallow-since",
    "--shallow-exclude",
    "--bundle-uri",
    "--ref-format",
    "--revision",
];

/// `optionOperands`: the words of the command that are neither an option nor the value of one and come before
/// `--`: the words where a value that starts with a dash is read as an option. Only curl, wget and `git clone` are
/// covered.
fn option_operands(c: &Command) -> Vec<Arc<Word>> {
    let words = match c.name.as_str() {
        "curl" | "wget" => c.positional.clone(),
        "git" => git_clone_operands(c),
        _ => Vec::new(),
    };
    let end = c.args.iter().find(|a| !a.dynamic() && a.value == "--").map(|a| a.loc.offset);
    words.into_iter().filter(|w| end.is_none_or(|e| w.loc.offset < e)).collect()
}

/// `gitCloneOperands`: the operands of `git clone`: the repository and the directory, after the options of git and
/// of clone with their values. Nothing for another subcommand.
fn git_clone_operands(c: &Command) -> Vec<Arc<Word>> {
    let args = &c.args;
    let mut i = 0;
    while i < args.len() {
        let v = args[i].value.as_str();
        if args[i].dynamic() {
            return Vec::new();
        }
        if GIT_GLOBAL_VALUE_FLAGS.contains(&v) {
            i += 2;
            continue;
        }
        if v.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    if i >= args.len() || args[i].value != "clone" {
        return Vec::new();
    }
    let mut out = Vec::new();
    i += 1;
    while i < args.len() {
        let w = &args[i];
        let v = w.value.as_str();
        if !w.dynamic() && v == "--" {
            out.extend(args[i + 1..].iter().cloned()); // the operands after -- are cut off by the caller
            return out;
        } else if !w.dynamic() && v.starts_with('-') {
            if GIT_CLONE_VALUE_FLAGS.contains(&v) {
                i += 1;
            }
        } else {
            out.push(w.clone());
        }
        i += 1;
    }
    out
}

/// `sinkOf`: the word of the command that holds free text of an outsider in a place that can run code, with the
/// kind of the place.
fn sink_of(f: &mut Flow<'_>, s: &Script, c: &Command) -> Sink {
    match c.name.as_str() {
        "sed" | "gsed" => {
            for w in sed_programs(c) {
                let d = judge(f, s, c, &w);
                if d.is_untrusted() {
                    return Some((w, d, "sed"));
                }
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            for w in awk_programs(c) {
                let d = judge(f, s, c, &w);
                if d.is_untrusted() {
                    return Some((w, d, "awk"));
                }
            }
        }
        "find" => {
            if let Some(k) = find_sink(f, s, c) {
                return Some(k);
            }
        }
        _ => {}
    }
    for w in option_operands(c) {
        if !starts_with_var(&w) || !is_env_value(f, s, c, &w) {
            continue;
        }
        let d = judge(f, s, c, &w);
        if d.is_untrusted() {
            return Some((w, d, "option"));
        }
    }
    None
}

static RE_LEADING_VAR: GoRe = GoRe::new(|| go_regex(r#"^["']*\$\{?([A-Za-z_][A-Za-z0-9_]*)"#));

/// `isEnvValue`: the first characters of the word are the value that the step's environment gave to a variable that
/// the script did not change.
fn is_env_value(f: &Flow<'_>, s: &Script, c: &Command, w: &Word) -> bool {
    let Some(m) = RE_LEADING_VAR.captures(&w.raw) else { return false };
    let name = &m[1];
    for a in &s.assignments {
        // `VAR=value cmd` only sets the environment of cmd: it does not change what a later command expands
        if a.name == name && a.loc.offset < c.loc.offset && a.cmd.is_none_or(|ci| s.commands[ci].decl) {
            return false;
        }
    }
    f.ctx.env_value(f.step, name).is_some()
}

/// `startsWithVar`: the word is a variable, or starts with one: the value is then the first characters of the word,
/// where an option has its dash.
fn starts_with_var(w: &Word) -> bool {
    let r = w.raw.trim_start_matches(['"', '\'']);
    r.starts_with('$') && !r.starts_with("$(") && !r.starts_with("$((")
}

/// `isUnquotedExpansion`: some expansion of the word is outside of double quotes, so that the shell splits its value
/// into words.
fn is_unquoted_expansion(w: &Word) -> bool {
    if w.vars.is_empty() && !w.subst {
        return false;
    }
    let raw = w.raw.as_bytes();
    let (mut dq, mut sq) = (false, false);
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i];
        if sq {
            sq = c != b'\'';
        } else if c == b'\\' {
            i += 1; // an escaped character is no expansion and no quote
        } else if dq {
            dq = c != b'"';
        } else if c == b'\'' {
            sq = true;
        } else if c == b'"' {
            dq = true;
        } else if c == b'$'
            && i + 1 < raw.len()
            && (matches!(raw[i + 1], b'{' | b'(' | b'_') || raw[i + 1].is_ascii_alphabetic())
        {
            return true;
        }
        i += 1;
    }
    false
}

/// `sedPrograms`: the words of the command that are a sed program: the values of -e and --expression, or the first
/// argument when there is none (and no script file).
fn sed_programs(c: &Command) -> Vec<Arc<Word>> {
    expanding(program_words(c, &["-e", "--expression"], &["-f", "--file"], &[]))
}

/// `awkPrograms`: like [`sed_programs`] for awk, where a program file is -f and gawk also has --source and -e.
fn awk_programs(c: &Command) -> Vec<Arc<Word>> {
    expanding(program_words(
        c,
        &["-e", "--source"],
        &["-f", "--file", "-E"],
        &["-v", "-F", "--assign", "--field-separator", "-i", "--include", "-l", "--load"],
    ))
}

/// `programWords`: reads the options of sed or awk and returns the program words: the values of the options in
/// prog, else the first word that is not an option. A script file (file) means there is no program on the command
/// line. skip are the options that take a value which is not a program.
fn program_words(c: &Command, prog: &[&str], file: &[&str], skip: &[&str]) -> Vec<Arc<Word>> {
    let mut out = Vec::new();
    let mut has_file = false;
    let args = &c.args;
    let mut i = 0;
    while i < args.len() {
        let w = &args[i];
        let v = w.value.as_str();
        if v == "--" {
            if out.is_empty() && !has_file && i + 1 < args.len() {
                out.push(args[i + 1].clone());
            }
            return out;
        } else if prog.contains(&v) {
            if i + 1 < args.len() {
                out.push(args[i + 1].clone());
                i += 1;
            }
        } else if file.contains(&v) {
            has_file = true;
            i += 1;
        } else if v.starts_with("--file=") || attached_file(v, file) {
            has_file = true;
        } else if v == "-i"
            && c.name.ends_with("sed")
            && i + 1 < args.len()
            && !args[i + 1].dynamic()
            && args[i + 1].value.is_empty()
        {
            i += 1; // BSD sed: the suffix of the backup is the next word, and it is empty
        } else if skip.contains(&v) {
            i += 1;
        } else if v.starts_with("--expression=")
            || v.starts_with("--source=")
            || (v.starts_with("-e") && v.len() > 2 && !v.starts_with("--") && prog.contains(&"-e"))
        {
            out.push(w.clone());
        } else if v.starts_with('-') && v.len() > 1 {
            // another option, `-n`, `-i.bak`, `-F:`, `-vx=1`
        } else {
            if out.is_empty() && !has_file {
                out.push(w.clone());
            }
            return out;
        }
        i += 1;
    }
    out
}

/// `attachedFile`: the word is a short option that names a script file with the name attached (`-fprog.awk`).
fn attached_file(v: &str, file: &[&str]) -> bool {
    file.iter().any(|f| {
        let b = f.as_bytes();
        b.len() == 2 && b[0] == b'-' && b[1] != b'-' && v.starts_with(f) && v.len() > 2 && !v.starts_with("--")
    })
}

/// `expanding`: keeps the words that expand a variable or a command substitution: a single quoted program holds
/// none.
fn expanding(ws: Vec<Arc<Word>>) -> Vec<Arc<Word>> {
    ws.into_iter().filter(|w| !w.vars.is_empty() || w.subst).collect()
}

/// `argumentMessage`.
fn argument_message(c: &Command, d: &Data, kind: &str) -> String {
    let name = if c.name == "git" { "git clone" } else { c.name.as_str() };
    let src = format!("free text of an outsider {}", describe_untrusted(d));
    match kind {
        "sed" => format!(
            "{src} is expanded into the program of sed: a value with a slash ends the command and the rest is a program of its own. GNU sed runs commands with `e` (`a/g;1e id;#`) and writes files with `w`. keep the value out of the program text: read it from the environment in awk (ENVIRON[\"BODY\"]) or perl ($ENV{{BODY}}), or cut it down to letters and digits first"
        ),
        "awk" => format!(
            "{src} is expanded into the program of {name}, where it can close a string and call system(). pass the value with -v name=\"$VALUE\" and read it in the program as name, or cut it down to letters and digits first"
        ),
        "find-exec" => {
            format!(
                "{src} is the command that find runs with -exec: an attacker who controls the value chooses what runs. use a fixed command"
            )
        }
        "find-predicate" => format!(
            "{src} is a word of find where a predicate can stand: a value that starts with a dash, such as -delete or -exec, is read as one. give the value as the operand of a predicate (-name \"$VALUE\") or put it before the paths"
        ),
        "find-split" => format!(
            "{src} is expanded without quotes in find: the shell splits it into words, so it can add an option such as -exec. quote it, and give it as the argument of an option such as -name"
        ),
        _ => format!(
            "{src} starts a word of {name}: a value that starts with a dash is an option, and options of this command can run code or write files (--output, -o, --upload-pack). put -- before the value, or give the value as the argument of an option"
        ),
    }
}

impl Pass for RuleArgumentInjection {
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
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        let s = &a.script;
        let mut f = Flow::new(&self.ctx, &self.cursor, n, self.action, OPTIONS);
        // GITHUB_PATH: only a value cut down to letters, digits, "_" and "-" is safe (a dot and a slash are not)
        f.dest = "GITHUB_PATH";
        f.errexit = self.ctx.shell_errexit(run);
        for c in &s.commands {
            if c.decl || c.name.is_empty() {
                continue;
            }
            let Some((w, d, kind)) = sink_of(&mut f, s, c) else { continue };
            let e = self.base.error_id_at("argument-injection", a.pos(c.loc.offset), argument_message(c, &d, kind));
            let end = a.pos(w.loc.end);
            e.end_line = end.line;
            e.end_column = end.col;
        }
        Ok(())
    }
}

impl Rule for RuleArgumentInjection {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "argument-injection",
    ids: &["argument-injection"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "argument-injection") {
            return vec![];
        }
        vec![Box::new(RuleArgumentInjection::new())]
    },
};

#[cfg(test)]
mod tests;
