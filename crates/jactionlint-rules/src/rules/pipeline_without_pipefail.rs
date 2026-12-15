//! The port of rule_pipeline_without_pipefail.go and rule_pipeline_without_pipefail_status.go: pipelines of `run:`
//! scripts whose failures are hidden because the shell does not enable pipefail.
//!
//! The default shell of Linux and macOS runners is `bash -e {0}`, and `shell: sh` is `sh -e {0}`. Without pipefail
//! the exit status of `cmd1 | cmd2` is the one of `cmd2`, so when `cmd1` fails the step still succeeds. An explicit
//! `shell: bash` runs `bash --noprofile --norc -eo pipefail {0}`, which does not have the problem.
//!
//! A pipeline is reported when all of the following hold:
//!
//! - the shell has no pipefail: the default shell on a runner which is known not to be Windows (the default shell of
//!   Windows is pwsh), `shell: sh`, or a custom template for bash or sh without "pipefail" which turns errexit on (a
//!   template without errexit does not stop the step at the failure anyway). The shell is the one of the step, of
//!   "defaults.run.shell" of the job or of the workflow.
//! - the script does not turn pipefail on before the pipeline (`set -o pipefail`, `set -eo pipefail`, an assignment
//!   of SHELLOPTS with pipefail) or turns it off again with `set +o pipefail`.
//! - a stage in front of the last one is a command whose failure matters (see [`failure_matters`]).
//! - the script does not handle the status itself: the pipeline is not negated with `!`, not a condition, not an
//!   operand of `&&` or `||` other than the last one of a list, and the status is not read from PIPESTATUS.
//! - no later stage stops reading early (`head`, `grep -q`, ...), which would make the producer die with SIGPIPE.
//!
//! The fix inserts `set -o pipefail` as the first line of a literal block script. It is unsafe because failures which
//! were hidden now fail the step. There is no fix for `shell: sh` (dash has no pipefail), for custom shells other than
//! bash, for a shell given by an expression, or for a script with a pipeline which quits early.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_shell::runscript::{Command, Pipeline, Script};
use jactionlint_workflow::ast::{
    Defaults, Exec, Job, Matrix, RawYamlValue, Runner, Step, Str, Workflow, contains_expression, go_space,
};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::set_option;
use crate::support::run_context::{AnalyzedRun, analyze_script, template_errexit};
use crate::support::scan::line_starts;

mod status;

use status::status_handled;

/// `RulePipelineWithoutPipefail`.
pub struct RulePipelineWithoutPipefail {
    base: RuleBase,
    workflow_shell: Option<Str>,
    job_shell: Option<Str>,
    non_windows: bool,
    matrix: Option<Matrix>,
    /// The content of the file, which is needed to attach fixes. `None`, then findings have no fix.
    src: Option<Vec<u8>>,
    /// The starts of the lines of `src`, built once for all the scripts of the file.
    starts: Option<Vec<usize>>,
}

/// `pipefailShellKind`: what a shell does with pipelines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellKind {
    /// pipefail is on, or the shell is not analyzed
    Ok,
    /// the default shell: bash -e {0}
    Default,
    /// sh: sh -e {0}
    Sh,
    /// a custom template of bash without pipefail
    Template,
    /// a custom template of sh, which has no pipefail to turn on
    ShTemplate,
}

fn defaults_shell(d: Option<&Defaults>) -> Option<Str> {
    d?.run.as_ref()?.shell.clone()
}

impl RulePipelineWithoutPipefail {
    /// `NewRulePipelineWithoutPipefail`. src is the content of the file, which is needed to attach fixes. It can be
    /// `None`, then findings have no fix.
    pub fn new(src: Option<&[u8]>) -> RulePipelineWithoutPipefail {
        RulePipelineWithoutPipefail {
            base: RuleBase::new(
                "pipeline-without-pipefail",
                "Checks that failures of commands in pipelines in \"run:\" are not hidden by a shell without pipefail",
            ),
            workflow_shell: None,
            job_shell: None,
            non_windows: false,
            matrix: None,
            src: src.map(<[u8]>::to_vec),
            starts: None,
        }
    }

    /// `buildFix`: the fix inserting `set -o pipefail` as the first line of the script. `None` when the script is not
    /// a literal block of which the lines can be found in the source.
    fn build_fix(&mut self, run: &Str) -> Option<Fix> {
        let src = self.src.as_deref()?;
        if !run.literal || run.indent == 0 || run.pos.line == 0 {
            return None;
        }
        let lines: Vec<&str> = run.value.split('\n').collect();
        let first = lines.iter().position(|l| !l.trim_matches(go_space).is_empty())?;
        // The line of the position is the one of the "|" header, the content starts at the next line.
        let line_no = run.pos.line + 1 + first;
        let starts = self.starts.get_or_insert_with(|| line_starts(src));
        let start = *starts.get(line_no - 1).filter(|&&s| s < src.len())?;
        let (line, nl) = match src[start..].iter().position(|&b| b == b'\n') {
            None => (&src[start..], "\n"),
            Some(end) => match &src[start..start + end] {
                [line @ .., b'\r'] => (line, "\r\n"),
                line => (line, "\n"),
            },
        };
        let indent = " ".repeat(run.indent);
        let want = format!("{indent}{}", lines[first].strip_suffix('\r').unwrap_or(lines[first]));
        if line != want.as_bytes() {
            return None; // the source is not what the parser saw (tabs, comments after the header, ...)
        }
        Some(Fix {
            description: r#"Add "set -o pipefail" as the first line of the script"#.to_string(),
            unsafe_: true,
            edits: vec![TextEdit { start, end: start, new_text: format!("{indent}set -o pipefail{nl}") }],
        })
    }

    /// `runnerIsNotWindows`: the job is known to run on Linux or macOS: no label can be Windows and at least one label
    /// says Linux or macOS. Anything it cannot see through (an expression which is not a plain matrix reference, a
    /// runner group, a custom label) counts as unknown.
    fn runner_is_not_windows(&self, r: Option<&Runner>) -> bool {
        let Some(r) = r else { return false };
        let mut labels = Vec::new();
        let mut exprs = Vec::new();
        for l in r.labels.iter().flatten() {
            if l.contains_expression() {
                exprs.push(l);
            } else {
                labels.push(l.value.as_str());
            }
        }
        if let Some(e) = &r.labels_expr {
            exprs.push(e);
        }
        let mut positive = false;
        for l in labels {
            match classify_runner_label(l) {
                RunnerLabelKind::Windows => return false,
                RunnerLabelKind::Unix => positive = true,
                RunnerLabelKind::Unknown => {}
            }
        }
        for e in exprs {
            // unknown: a Linux label next to it still decides, as labels are combined with AND
            let Some(vals) = self.matrix_values(&e.value) else { continue };
            let mut all = !vals.is_empty();
            for v in &vals {
                match classify_runner_label(v) {
                    RunnerLabelKind::Windows => return false,
                    RunnerLabelKind::Unix => {}
                    RunnerLabelKind::Unknown => all = false,
                }
            }
            if all {
                positive = true;
            }
        }
        positive
    }

    /// `matrixValues`: all values the label `${{ matrix.key }}` can take, `None` if they are not all known.
    fn matrix_values(&self, label: &str) -> Option<Vec<String>> {
        static MATRIX_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^\$\{\{[\t\n\f\r ]*matrix\.([A-Za-z_][A-Za-z0-9_-]*)[\t\n\f\r ]*\}\}$").unwrap()
        });
        let m = MATRIX_REF_RE.captures(label.trim_matches(go_space))?;
        let matrix = self.matrix.as_ref()?;
        if matrix.expression.is_some() {
            return None;
        }
        let key = go_to_lower(&m[1]);
        let mut out = Vec::new();
        let add = |v: &RawYamlValue, out: &mut Vec<String>| match v {
            RawYamlValue::String { value, .. } => {
                out.push(value.clone());
                true
            }
            _ => false,
        };
        if let Some(row) = matrix.rows.as_ref().and_then(|r| r.get(&key)) {
            if row.expression.is_some() {
                return None;
            }
            for v in &row.values {
                if !add(v, &mut out) {
                    return None;
                }
            }
        }
        if let Some(inc) = &matrix.include {
            if inc.expression.is_some() {
                return None;
            }
            for c in &inc.combinations {
                if c.expression.is_some() {
                    return None;
                }
                for (k, a) in c.assigns.iter().flatten() {
                    if go_to_lower(k) == key && !add(&a.value, &mut out) {
                        return None;
                    }
                }
            }
        }
        if out.iter().any(|v| contains_expression(v)) {
            return None;
        }
        (!out.is_empty()).then_some(out)
    }
}

impl Pass for RulePipelineWithoutPipefail {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.workflow_shell = defaults_shell(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.job_shell = defaults_shell(n.defaults.as_ref());
        self.matrix = n.strategy.as_ref().and_then(|s| s.matrix.clone());
        self.non_windows = self.runner_is_not_windows(n.runs_on.as_ref());
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.job_shell = None;
        self.matrix = None;
        self.non_windows = false;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = run.run.as_ref().filter(|r| !r.value.is_empty()) else { return Ok(()) };
        let shell = run.shell.as_ref().or(self.job_shell.as_ref()).or(self.workflow_shell.as_ref());
        let (kind, value, tmpl_bash) = classify_shell(shell);
        if kind == ShellKind::Ok {
            return Ok(());
        }
        if kind == ShellKind::Default && !self.non_windows {
            return Ok(()); // the default shell of Windows is pwsh, and the runner is not known to be anything else
        }

        let Ok(script) = analyze_script(r, &value) else { return Ok(()) };
        if script.pipelines.is_empty() {
            return Ok(());
        }
        if matches!(kind, ShellKind::Template | ShellKind::ShTemplate)
            && !template_errexit(&value)
            && !script_sets(&script, "errexit", Some(b'e'))
        {
            return Ok(()); // a failing command does not stop the step, so there is nothing to hide
        }

        // The fix turns pipefail on for the whole script. A pipeline that ends in a consumer which quits early (head,
        // grep -q) is not reported because pipefail would make it die with SIGPIPE, so a script that has one is left
        // alone.
        let has_expr = shell.is_some_and(Str::contains_expression);
        let fixable = (kind == ShellKind::Default || (kind == ShellKind::Template && tmpl_bash))
            && !has_expr
            && !any_pipeline_quits_early(&script);
        let why = if fixable {
            None
        } else if matches!(kind, ShellKind::Sh | ShellKind::ShTemplate) || (!tmpl_bash && kind == ShellKind::Template) {
            Some(no_fix(
                NoFixCode::NeedsJudgment,
                r#"the shell of the step has no pipefail, so the step has to run with another shell ("shell: bash"), which is a change of the step that the fix does not make"#,
            ))
        } else if has_expr {
            Some(no_fix(
                NoFixCode::UnsupportedShape,
                "the shell is an expression, so jactionlint cannot tell what turns pipefail on. add it by hand",
            ))
        } else {
            Some(no_fix(
                NoFixCode::NeedsJudgment,
                "a pipeline of the script ends in a consumer that quits early (head, grep -q), which pipefail would make die with SIGPIPE. decide where to turn pipefail on by hand",
            ))
        };
        let mut fix: Option<Option<Fix>> = None;
        let ar = AnalyzedRun { script, run: r };
        let script = &ar.script;
        let events = pipefail_events(script);
        let discarded = discarded_substitutions(script);
        for (pi, p) in script.pipelines.iter().enumerate() {
            if p.negated || p.tested || pipefail_on_at(&events, p.loc.offset) || pipeline_is_discarded(p, &discarded) {
                continue;
            }
            let Some(c) = hidden_failure(script, pi) else { continue };
            if status_handled(script, p, stage_of(p, c)) {
                continue;
            }
            let pos = ar.pos(p.loc.offset);
            let msg = format!(
                "failure of {} is hidden in the pipeline {} because {}. {}",
                quote_command(script.command(c)),
                go_quote(&pipeline_snippet(&script.source, p)),
                shell_without_pipefail(kind, &value),
                pipefail_advice(kind),
            );
            let (f, why) = match &why {
                Some(why) => (None, Some(why.clone())),
                None => match fix.get_or_insert_with(|| self.build_fix(r)) {
                    Some(f) => (Some(f.clone()), None),
                    None => (
                        None,
                        Some(no_fix(
                            NoFixCode::UnsupportedShape,
                            r#"the script is not a literal block (|) whose lines the fix can find in the file, add "set -o pipefail" by hand"#,
                        )),
                    ),
                },
            };
            self.base.report_with_fix("pipeline-without-pipefail", pos, msg, f);
            if let Some(why) = why {
                self.base.no_fix_last(why);
            }
        }
        Ok(())
    }
}

impl Rule for RulePipelineWithoutPipefail {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "pipeline-without-pipefail",
    ids: &["pipeline-without-pipefail"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![Box::new(RulePipelineWithoutPipefail::new(Some(env.src)))],
};

/// `discardedSubstitutions`: the commands inside the substitutions in the arguments of commands and the process
/// substitutions in redirections (`done < <(cmd | jq)`). The status of such a substitution is not the status of
/// anything, so a failure in its pipeline cannot stop the step. The value of an assignment (`x=$(a | b)`) is
/// different: it is the status of the assignment.
fn discarded_substitutions(s: &Script) -> HashSet<usize> {
    let mut m = HashSet::new();
    for c in &s.commands {
        if c.name.is_empty() {
            continue; // assignments only
        }
        for w in &c.args {
            m.extend(w.subs.iter().copied());
        }
    }
    // `done < <(a | b)`, `mapfile < <(a | b)` and `> >(a | b)`: the shell never waits for the status of a process
    // substitution, so pipefail cannot make a failure observable.
    for r in &s.redirects {
        let Some(t) = &r.target else { continue };
        if !t.proc_subst {
            continue;
        }
        m.extend(t.subs.iter().copied());
    }
    m
}

/// `stageOf`: the index of the stage of the pipeline that the command is in, -1 if none.
fn stage_of(p: &Pipeline, c: usize) -> i64 {
    p.stages.iter().position(|st| st.commands.contains(&c)).map_or(-1, |i| i as i64)
}

/// `pipelineIsDiscarded`: the pipeline is one inside a substitution of [`discarded_substitutions`].
fn pipeline_is_discarded(p: &Pipeline, discarded: &HashSet<usize>) -> bool {
    p.stages.iter().any(|st| st.commands.iter().any(|c| discarded.contains(c)))
}

/// `classifyShell`: whether scripts of the step run in a shell without pipefail. The value is the shell to pass to
/// the analyzer, and the flag whether a custom template runs bash.
fn classify_shell(s: Option<&Str>) -> (ShellKind, String, bool) {
    let Some(s) = s.filter(|s| !s.value.trim_matches(go_space).is_empty()) else {
        return (ShellKind::Default, String::new(), true);
    };
    if s.contains_expression() {
        return (ShellKind::Ok, String::new(), false);
    }
    let f: Vec<&str> = s.value.split_whitespace().collect();
    let lower = go_to_lower(f[0]);
    let name = lower.rfind(['/', '\\']).map_or(lower.as_str(), |i| &lower[i + 1..]);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if name != "bash" && name != "sh" {
        return (ShellKind::Ok, String::new(), false);
    }
    if !s.value.contains("{0}") {
        // "bash" and "sh" are the names GitHub knows: bash runs with pipefail, sh does not.
        if f.len() == 1 {
            if name == "bash" {
                return (ShellKind::Ok, String::new(), false);
            }
            return (ShellKind::Sh, "sh".to_string(), false);
        }
        // Not a template and not a name: invalid, reported by invalid-shell-name
        return (ShellKind::Ok, String::new(), false);
    }
    if go_to_lower(&s.value).contains("pipefail") {
        return (ShellKind::Ok, String::new(), false);
    }
    if name == "sh" {
        return (ShellKind::ShTemplate, s.value.clone(), false);
    }
    (ShellKind::Template, s.value.clone(), true)
}

fn shell_without_pipefail(kind: ShellKind, value: &str) -> String {
    match kind {
        ShellKind::Sh => r#""shell: sh" runs "sh -e {0}" without pipefail"#.to_string(),
        ShellKind::Template | ShellKind::ShTemplate => {
            format!("the custom shell {} does not enable pipefail", go_quote(value))
        }
        _ => r#"the default shell runs "bash -e {0}" without pipefail"#.to_string(),
    }
}

fn pipefail_advice(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Sh | ShellKind::ShTemplate => r#"use "shell: bash", which runs with pipefail"#,
        ShellKind::Template => r#"add "-o pipefail" to the shell or "set -o pipefail" before the pipeline"#,
        _ => r#"add "set -o pipefail" before the pipeline or use "shell: bash", which runs with pipefail"#,
    }
}

fn quote_command(c: &Command) -> String {
    if !c.name.is_empty() {
        return go_quote(&c.name);
    }
    if let Some(w) = &c.name_word {
        return go_quote(&w.raw);
    }
    "a command".to_string()
}

/// `pipelineSnippet`: the first line of the pipeline, shortened.
fn pipeline_snippet(src: &str, p: &Pipeline) -> String {
    if p.loc.end > src.len() || p.loc.offset >= p.loc.end {
        return String::new();
    }
    let Some(s) = src.get(p.loc.offset..p.loc.end) else { return String::new() };
    let mut s = match s.find('\n') {
        Some(i) => format!("{} ...", &s[..i]),
        None => s.to_string(),
    };
    let t = s.trim_matches(go_space);
    s = t.strip_suffix('\\').unwrap_or(t).trim_matches(go_space).to_string();
    const MAX: usize = 60;
    if s.chars().count() > MAX {
        s = format!("{}...", s.chars().take(MAX).collect::<String>());
    }
    s
}

/// `pipefailEvent`: a command which turns pipefail on or off.
#[derive(Clone, Copy, Debug)]
struct PipefailEvent {
    offset: usize,
    on: bool,
}

/// `pipefailEvents`: the places where the script changes pipefail, in source order.
fn pipefail_events(s: &Script) -> Vec<PipefailEvent> {
    let mut ev = Vec::new();
    for c in &s.commands {
        if c.name != "set" {
            continue;
        }
        if let Some(on) = set_option(&c.args, "pipefail", None) {
            ev.push(PipefailEvent { offset: c.loc.offset, on });
        }
    }
    for a in &s.assignments {
        if a.name == "SHELLOPTS" && a.value.as_ref().is_some_and(|v| v.value.contains("pipefail")) {
            ev.push(PipefailEvent { offset: a.loc.offset, on: true });
        }
    }
    // commands and assignments are each in source order, merge them (the insertion sort of v2 is stable)
    ev.sort_by_key(|e| e.offset);
    ev
}

/// `pipefailOnAt`: whether pipefail is on at the offset, as set by the events before it.
fn pipefail_on_at(ev: &[PipefailEvent], offset: usize) -> bool {
    let mut on = false;
    for e in ev {
        if e.offset >= offset {
            break;
        }
        on = e.on;
    }
    on
}

/// `scriptSets`: the script turns the option on, given by its long name or its letter.
fn script_sets(s: &Script, long: &str, letter: Option<u8>) -> bool {
    s.commands.iter().any(|c| c.name == "set" && set_option(&c.args, long, letter) == Some(true))
}

/// `pipefailNoFail`: commands which cannot meaningfully fail, so a pipeline starting with them has nothing to hide.
/// yes only ever fails with SIGPIPE.
const PIPEFAIL_NO_FAIL: &[&str] = &[
    "echo", "printf", "true", "false", ":", "yes", "pwd", "date", "uname", "whoami", "hostname", "seq", "id",
    "printenv", "env", "[", "test",
];

/// `pipefailAnswers`: commands which use a non-zero status as an answer ("no match", "files differ"), not as a
/// failure. They are never blamed as the producer of a pipeline.
const PIPEFAIL_ANSWERS: &[&str] = &["grep", "egrep", "fgrep", "rg", "diff", "cmp"];

/// `pipefailFilters`: the commands which only transform their input. In the middle of a pipeline they are not
/// reported: a failure of the producer is reported at the producer.
const PIPEFAIL_FILTERS: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "sed", "awk", "gawk", "cut", "tr", "sort", "uniq", "wc", "head", "tail", "tee",
    "cat", "column", "fold", "rev", "nl", "paste",
];

/// `hiddenFailure`: the command whose failure the pipeline (an index of [`Script::pipelines`]) hides, `None` if there
/// is none to report.
fn hidden_failure(s: &Script, pi: usize) -> Option<usize> {
    let p = &s.pipelines[pi];
    let n = p.stages.len();
    if n == 0 {
        return None;
    }
    let mut found = None;
    let mut found_stage = 0; // c.stage is the stage in the innermost pipeline of the command, not in p
    for (i, st) in p.stages[..n - 1].iter().enumerate() {
        if found.is_some() {
            break;
        }
        for &ci in &st.commands {
            let c = s.command(ci);
            // Only assignments, or the script handles the failure itself (`cmd || true`). The left side of `&&` in a
            // group is not handled: the group fails with it and the next stage hides that.
            if (c.name.is_empty() && c.name_word.is_none()) || (c.tested && !c.and_only) {
                continue;
            }
            if failure_matters(s, c, i) {
                found = Some(ci);
                found_stage = i;
                break;
            }
        }
    }
    let found = found?;
    // A later stage which quits early makes everything in front of it die with SIGPIPE
    for st in &p.stages[found_stage + 1..] {
        for &ci in &st.commands {
            let c = s.command(ci);
            // A command in a loop or in a pipeline of its own reads something else, or only a part of the input
            if (c.loop_body && c.pipeline != Some(pi)) || (c.pipeline.is_some() && c.pipeline != Some(pi)) {
                continue;
            }
            if stops_reading_early(c) {
                return None;
            }
        }
    }
    Some(found)
}

/// `readsFile`: the command has its input redirected from a file (`cat < file`), which can fail.
fn reads_file(s: &Script, c: &Command) -> bool {
    c.redirects.iter().any(|&r| matches!(s.redirects[r].op.as_str(), "<" | "<>"))
}

/// `failureMatters`: a failure of the command in the stage of the pipeline is worth reporting.
fn failure_matters(s: &Script, c: &Command, stage: usize) -> bool {
    let name = c.name.as_str();
    if PIPEFAIL_NO_FAIL.contains(&name) || PIPEFAIL_ANSWERS.contains(&name) {
        return false;
    }
    if name == "cat" && c.positional.is_empty() && !reads_file(s, c) {
        return false; // copies a here document, a here string or the output of the previous stage
    }
    if stage > 0 && PIPEFAIL_FILTERS.contains(&name) {
        return false;
    }
    !(name == "read" || name == "cd")
}

static SED_QUIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[;{\t\n\f\r /])[0-9]*q[0-9]*[\t\n\f\r ]*(?:$|[;}])").unwrap());
static AWK_EXIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)exit(?-u:\b)").unwrap());

/// `stopsReadingEarly`: the command can exit before its input ends.
fn stops_reading_early(c: &Command) -> bool {
    match c.name.as_str() {
        "head" => true,
        // `cmd | read x`, `cmd | { read x; ...; }` and `if read x` take one line and leave. The condition of a
        // `while` loop reads to the end.
        "read" => !c.loop_cond,
        "grep" | "egrep" | "fgrep" | "rg" => c.args.iter().any(|a| {
            let v = a.value.as_str();
            if v.starts_with("--") {
                return v == "--quiet" || v == "--silent" || v.starts_with("--max-count");
            }
            v.len() > 1 && v.starts_with('-') && v[1..].contains(['q', 'm'])
        }),
        "sed" => c.positional.iter().any(|a| SED_QUIT_RE.is_match(&a.value)),
        "awk" | "gawk" => c.positional.iter().any(|a| AWK_EXIT_RE.is_match(&a.value)),
        _ => false,
    }
}

fn no_fix(code: NoFixCode, reason: &str) -> NoFix {
    NoFix { code, reason: reason.to_string(), option: String::new() }
}

/// `anyPipelineQuitsEarly`: a stage after the first of a pipeline of the script stops reading early.
fn any_pipeline_quits_early(s: &Script) -> bool {
    s.pipelines
        .iter()
        .any(|p| p.stages.iter().skip(1).any(|st| st.commands.iter().any(|&c| stops_reading_early(s.command(c)))))
}

/// `runnerLabelKind`: the OS which a runner label names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunnerLabelKind {
    Unknown,
    Windows,
    Unix,
}

/// `classifyRunnerLabel`: guesses the OS of a runner label, GitHub-hosted (`ubuntu-latest`) or custom
/// (`blacksmith-4vcpu-ubuntu-2404`, `jdx-win-ci`).
pub(crate) fn classify_runner_label(l: &str) -> RunnerLabelKind {
    static NON_ALNUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let lower = go_to_lower(l);
    let mut unix = false;
    for t in NON_ALNUM_RE.split(&lower) {
        if t.starts_with("win") {
            return RunnerLabelKind::Windows;
        }
        if t.starts_with("ubuntu")
            || t == "linux"
            || t.starts_with("macos")
            || matches!(t, "osx" | "darwin" | "mac" | "xcode" | "debian" | "alpine" | "fedora")
        {
            unix = true;
        }
    }
    if unix { RunnerLabelKind::Unix } else { RunnerLabelKind::Unknown }
}

#[cfg(test)]
mod tests;
