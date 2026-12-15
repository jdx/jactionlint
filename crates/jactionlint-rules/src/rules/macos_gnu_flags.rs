//! The port of rule_macos_gnu_flags.go: options of the commands in `run:` scripts that exist in the GNU version of
//! the command and not in the BSD one that macOS has, in a job that runs on macOS.
//!
//! The runners of GitHub (and the machines of developers) have the BSD sed, grep, date, stat, find, cp and tee. Only
//! forms are reported for which the sources of the commands that Apple publishes show that macOS fails: `tee
//! --append`, `sed -i` followed by the script, `sed --in-place`, `date -d`, `grep -P`, `stat -c`, `find -printf`,
//! `-regextype` and `-xtype`, and `cp --parents`.
//!
//! The job must run on macOS: a `runs-on` label with `macos`, or a matrix value of `runs-on: ${{ matrix.x }}` that
//! is. A job on a self-hosted runner is not looked at, and neither is a command whose failure the script handles. A
//! step is skipped when it may be meant for another system: its `if:` reads the runner or the matrix, or its script
//! mentions the system or GNU tools (see [`macos_script_aware`](super::macos_script_aware)).

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_shell::runscript::{Command, Word};
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Matrix, RawYamlValue, Step, Str, Workflow, contains_expression};
use regex::Regex;

use super::gh_without_token::is_github_hosted_label;
use super::macos_script_aware::{real_commands, script_is_for_more_systems, step_condition_reads_the_system};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::template_exprs;
use crate::support::matrix::surviving_row_values;
use crate::support::refs::chain_of;
use crate::support::run_context::RunContext;

/// `RuleMacosGnuFlags`.
pub struct RuleMacosGnuFlags {
    base: RuleBase,
    ctx: RunContext,
    /// The label that makes the job run on macOS, "" when the job does not.
    macos: String,
    /// The current job has a `container:`.
    job_container: bool,
}

impl RuleMacosGnuFlags {
    pub fn new() -> RuleMacosGnuFlags {
        RuleMacosGnuFlags {
            base: RuleBase::new(
                "macos-gnu-flags",
                "Checks for GNU-only options of commands at \"run:\" in jobs that run on macOS",
            ),
            ctx: RunContext::default(),
            macos: String::new(),
            job_container: false,
        }
    }

    /// `mayBeForAnotherSystem`: the step may not run on macOS, or may run with GNU tools.
    fn may_be_for_another_system(&self, n: &Step, run: &Str) -> bool {
        if step_condition_reads_the_system(n.if_.as_ref()) {
            return true;
        }
        if self.job_container {
            return true; // the steps run in a Linux container
        }
        script_is_for_more_systems(&run.value)
    }
}

impl Default for RuleMacosGnuFlags {
    fn default() -> RuleMacosGnuFlags {
        RuleMacosGnuFlags::new()
    }
}

/// `macosLabelOf`: the label of the runner that makes the job run on macOS: a `macos` label of `runs-on`, or a value
/// of the matrix that `runs-on: ${{ matrix.x }}` takes. "" for a job that is not known to run on macOS and for a job
/// of a self-hosted runner.
pub(crate) fn macos_label_of(j: &Job) -> String {
    let Some(runs_on) = &j.runs_on else { return String::new() };
    if j.container.is_some() {
        return String::new();
    }
    let m = j.strategy.as_ref().and_then(|s| s.matrix.as_ref());
    let mut labels: Vec<String> = Vec::new();
    for l in runs_on.labels.iter().flatten() {
        if go_equal_fold(&l.value, "self-hosted") {
            return String::new();
        }
        if !l.contains_expression() {
            labels.push(l.value.clone());
        } else if let Some(vs) = matrix_runner_values(l, m) {
            labels.extend(vs);
        } else {
            return String::new(); // a label that is not known: the runner is not
        }
    }
    if let Some(e) = &runs_on.labels_expr {
        match matrix_runner_values(e, m) {
            Some(vs) => labels.extend(vs),
            None => return String::new(),
        }
    }
    // A runs-on of one label that the matrix chooses makes one job for each value, so a value self-hosted is a job of
    // its own and the GitHub-hosted macOS value is another one. With several labels the values are labels of the same
    // job, and a self-hosted one makes the runner the one of its owner.
    if runs_on.labels.as_ref().map_or(0, Vec::len) + usize::from(runs_on.labels_expr.is_some()) > 1 {
        for l in &labels {
            // A label that GitHub does not give to its macOS runners selects a runner of the owner
            if go_equal_fold(l, "self-hosted") || !(is_macos_runner_label(l) || is_os_or_arch_label(l)) {
                return String::new();
            }
        }
    }
    labels.into_iter().find(|l| is_macos_runner_label(l)).unwrap_or_default()
}

/// `isOSOrArchLabel`: the label is one of the labels of the operating system and the architecture that go with the
/// label of a GitHub-hosted runner (macOS, ARM64, X64).
fn is_os_or_arch_label(l: &str) -> bool {
    matches!(go_to_lower(l).as_str(), "macos" | "arm64" | "x64")
}

/// `matrixKeyOfLabel`: the lower case key of `runs-on: ${{ matrix.key }}` (or `matrix['key']`).
fn matrix_key_of_label(label: &Str) -> Option<String> {
    if !label.is_expression_assigned() {
        return None;
    }
    let (exprs, ok) = template_exprs(label);
    if !ok || exprs.len() != 1 {
        return None;
    }
    let (chain, _, ok) = chain_of(&exprs[0]);
    if !ok || chain.len() != 2 || chain[0] != "matrix" {
        return None;
    }
    Some(go_to_lower(&chain[1]))
}

/// `matrixRunnerValues`: the values of `runs-on: ${{ matrix.key }}` that some job certainly gets: the values of the
/// row that survive `exclude` and the values that `include` adds, which are a job of their own. `None` when there is
/// none.
fn matrix_runner_values(label: &Str, m: Option<&Matrix>) -> Option<Vec<String>> {
    let m = m?;
    if m.expression.is_some() {
        return None;
    }
    let key = matrix_key_of_label(label)?;
    let mut out = Vec::new();
    if let Some(row) = m.rows.as_ref().and_then(|r| r.get(&key))
        && row.expression.is_none()
    {
        let survive = surviving_row_values(m, &key);
        for (i, v) in row.values.iter().enumerate() {
            if let RawYamlValue::String { value, .. } = v
                && survive.contains(&i)
            {
                out.push(value.clone());
            }
        }
    }
    if let Some(inc) = &m.include {
        for c in &inc.combinations {
            for (k, a) in c.assigns.iter().flatten() {
                if let RawYamlValue::String { value, .. } = &a.value
                    && go_to_lower(k) == key
                    && !contains_expression(value)
                {
                    out.push(value.clone());
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `isMacOSRunnerLabel`: the label is a GitHub-hosted macOS runner: macos-latest, macos-14, macos-15-intel,
/// macos-26-xlarge, xcode-27, ... A label such as macOS-ARM64 is the label of a self-hosted runner.
pub(crate) fn is_macos_runner_label(l: &str) -> bool {
    let l = go_to_lower(l);
    (l.starts_with("macos-") || l.starts_with("xcode-")) && is_github_hosted_label(&l)
}

/// `portableTools`: the names of the commands which the script also calls in a form that is the one of macOS, as in
/// `date -j -f ... "$x" || date -d "$x"`: the author handles both systems, so the GNU form is not a mistake.
fn portable_tools(cmds: &[Command]) -> HashSet<&'static str> {
    let mut out = HashSet::new();
    for c in cmds {
        for (i, w) in c.args.iter().enumerate() {
            if w.value == "--" && c.name != "find" {
                break; // the words after -- are not options
            }
            let v = w.value.as_str();
            let next = c.args.get(i + 1);
            match c.name.as_str() {
                "date" => {
                    // The options of BSD date: -j, -v (with its adjustment) and -z. -f is also an option of GNU date
                    if option_cluster_has_any(v, "jnRu", "frvzI", "jvz") {
                        out.insert("date");
                    }
                }
                "stat" => {
                    // The options of BSD stat that GNU stat has no letter for (-x, -s, -r, -F, -l, -n, -q), and -f
                    // with a format, which is the BSD form (GNU -f takes no argument, and a format has a %)
                    if option_cluster_has_any(v, "FlLnqrsx", "ft", "xsrFlnq")
                        || (option_cluster_has_any(v, "FlLnqrsx", "ft", "f")
                            && (v.contains('%') || next.is_some_and(|n| n.value.contains('%'))))
                    {
                        out.insert("stat");
                    }
                }
                "sed" => {
                    if SED_IN_PLACE_RE.is_match(v) && next.is_some_and(|n| !n.dynamic() && is_sed_suffix(&n.value)) {
                        out.insert("sed");
                    }
                }
                "tee" if v == "-a" => {
                    out.insert("tee");
                }
                _ => {}
            }
        }
    }
    out
}

/// `isSedSuffix`: the word is what BSD sed takes as the suffix of the backup of -i: the empty string, `.bak`, `~` or
/// a word of letters (`bak`, `orig`). A word like `1d` is a script.
fn is_sed_suffix(v: &str) -> bool {
    v.is_empty() || SED_SUFFIX_RE.is_match(v)
}

/// `macosGnuForm`: one GNU-only form in a command.
struct MacosGnuForm {
    word: Arc<Word>,
    message: String,
    hint: &'static str,
}

/// `sedInPlaceRe`: a word that is the in-place option of sed, alone or last of a cluster (-i, -Ei, -ni).
static SED_IN_PLACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-[A-Za-z]*i$").unwrap());
/// `sedSuffixRe`: a word that BSD sed takes as the suffix of the backup: ".bak", ".orig", "~", "bak".
static SED_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\.[A-Za-z0-9_~.-]*|~|[A-Za-z]{3,})$").unwrap());

/// `macosGnuForms`: the GNU-only forms of the command.
fn macos_gnu_forms(c: &Command) -> Vec<MacosGnuForm> {
    let mut out = Vec::new();
    let mut add = |w: &Arc<Word>, msg: String, hint: &'static str| {
        out.push(MacosGnuForm { word: w.clone(), message: msg, hint });
    };
    for (i, w) in c.args.iter().enumerate() {
        if w.value == "--" && c.name != "find" {
            // What follows is a pattern or a file name, not an option: grep -- -P file. For find it only ends the
            // leading options (the paths may follow) and the primaries are still read: find -- . -printf '%p'.
            break;
        }
        let v = w.value.as_str(); // without the quotes: sed "-i" is sed -i
        if c.name == "grep"
            && i > 0
            && cluster_takes_next_word(
                &c.args[i - 1].value,
                GREP_NO_VALUE_LETTERS,
                GREP_VALUE_LETTERS,
                GREP_VALUE_FLAGS,
            )
        {
            continue; // the value of an option: grep -e -P
        }
        match c.name.as_str() {
            "tee" => {
                if v == "--append" {
                    add(
                        w,
                        r#""tee --append" is rejected by the tee of macOS ("illegal option -- -"): it has only short options."#.to_string(),
                        r#"Use "tee -a"."#,
                    );
                }
            }
            "sed" => {
                if v.starts_with("--in-place") {
                    add(
                        w,
                        r#""sed --in-place" is rejected by the sed of macOS: it has no long options."#.to_string(),
                        r#"Use "sed -i.bak" (and remove the backup), which both seds understand."#,
                    );
                } else if SED_IN_PLACE_RE.is_match(v) && i + 1 < c.args.len() {
                    let next = &c.args[i + 1];
                    if next.dynamic()
                        || next.value.starts_with('-')
                        || next.value.is_empty()
                        || SED_SUFFIX_RE.is_match(&next.value)
                    {
                        // A suffix (-i '' or -i .bak), a word with an expansion (it may be one), or an option that
                        // makes it unclear what follows. Only a word that is statically a script is reported.
                        continue;
                    }
                    add(
                        w,
                        r#""sed -i" without a suffix takes the script as the suffix of the backup on macOS, so the file is read as the script ("invalid command code")."#.to_string(),
                        r#"Use "sed -i.bak" (and remove the backup), which both seds understand, or "sed -i ''" on macOS only."#,
                    );
                }
            }
            "date" => {
                if has_date_option(v) || v == "--date" || v.starts_with("--date=") {
                    add(
                        w,
                        r#""date -d" does not exist in the date of macOS ("illegal option -- d")."#.to_string(),
                        r#"Use "date -j -f FORMAT ..." or "date -v", or install coreutils and call "gdate"."#,
                    );
                }
            }
            "grep" => {
                if v == "--perl-regexp" || option_cluster_has_any(v, GREP_NO_VALUE_LETTERS, GREP_VALUE_LETTERS, "P") {
                    add(
                        w,
                        r#""grep -P" is rejected by the grep of macOS ("invalid option -- P"): it has no Perl regular expressions."#.to_string(),
                        r#"Use "grep -E" if the pattern allows it, or "perl -ne", which macOS has too."#,
                    );
                }
            }
            "stat" => {
                if has_stat_format_option(v)
                    || v == "--format"
                    || v.starts_with("--format=")
                    || v == "--printf"
                    || v.starts_with("--printf=")
                {
                    add(
                        w,
                        r#""stat -c" does not exist in the stat of macOS: its format option is -f."#.to_string(),
                        r#"Use "stat -f FORMAT" on macOS, or read the value in another way (wc -c < file for the size)."#,
                    );
                }
            }
            "find" => {
                if v == "-printf" || v == "-regextype" || v == "-xtype" {
                    add(
                        w,
                        format!(r#""find {v}" is not a primary of the find of macOS ("unknown primary or operator")."#),
                        r#"Use "-print" with other commands, or "-exec stat -f", or install findutils and call "gfind"."#,
                    );
                }
            }
            "cp" if v == "--parents" => {
                add(
                    w,
                    r#""cp --parents" is rejected by the cp of macOS: it has no long options."#.to_string(),
                    r#"Use "mkdir -p" for the directory and "cp" for the file."#,
                );
            }
            _ => {}
        }
    }
    out
}

/// The options of grep, for reading a cluster of letters like getopt: the letters without a value, the letters that
/// take a value (the rest of the word, or the next word when the letter ends the word), and the long options that take
/// the next word.
const GREP_NO_VALUE_LETTERS: &str = "EFGHILOPRSUVXZabchilnopqrsuvwxyz0123456789";
const GREP_VALUE_LETTERS: &str = "efmABCdD";
const GREP_VALUE_FLAGS: &[&str] = &[
    "--regexp",
    "--file",
    "--max-count",
    "--include",
    "--exclude",
    "--after-context",
    "--before-context",
    "--directories",
    "--devices",
];

/// `clusterTakesNextWord`: the word is an option which takes the next word as its value: a long option of the list,
/// or a cluster of single letters whose last letter takes a value (`-e`, `-ne`, `-rnf`). A letter that takes a value
/// and is followed by more letters has its value in the word (`-A3`, `-ePATTERN`), so the next word is free.
fn cluster_takes_next_word(word: &str, without_value: &str, with_value: &str, long: &[&str]) -> bool {
    if long.contains(&word) {
        return true;
    }
    let b = word.as_bytes();
    if b.len() < 2 || b[0] != b'-' || b[1] == b'-' {
        return false;
    }
    let rest = &word[1..];
    for (i, c) in rest.char_indices() {
        if with_value.contains(c) {
            return i == rest.len() - 1;
        }
        if !without_value.contains(c) {
            return false;
        }
    }
    false
}

/// `hasStatFormatOption`: the word is the -c option of GNU stat, read left to right like getopt: the options of BSD
/// stat without a value (F, l, L, n, q, r, s, x) may come before it, and f or t takes the rest of the word as its
/// value, so `-fc` is the BSD -f with the format `c`, and `-cf` is GNU -c with the format `f`.
fn has_stat_format_option(w: &str) -> bool {
    let b = w.as_bytes();
    if b.len() < 2 || b[0] != b'-' || b[1] == b'-' {
        return false;
    }
    for c in w[1..].chars() {
        match c {
            'F' | 'l' | 'L' | 'n' | 'q' | 'r' | 's' | 'x' => {}
            'c' => return true,
            _ => return false, // f and t take the rest of the word; another letter is not an option of stat
        }
    }
    false
}

/// `hasDateOption`: the word is the -d option of GNU date, read left to right like getopt: the options of BSD date
/// without a value (j, n, R, u) may come before it, and f, r, v, z and I take the rest of the word as value, so `-ud`
/// and `-d@1700000000` are GNU -d and `-rd` is the BSD -r with the file `d`.
fn has_date_option(w: &str) -> bool {
    let b = w.as_bytes();
    if b.len() < 2 || b[0] != b'-' || b[1] == b'-' {
        return false;
    }
    for c in w[1..].chars() {
        match c {
            'j' | 'n' | 'R' | 'u' => {}
            'd' => return true,
            _ => return false,
        }
    }
    false
}

/// `optionClusterHasAny`: the word is a cluster of single letter options that has one of the wanted letters, read
/// left to right like getopt: the letters of `without_value` may follow each other, a letter of `_with_value` takes
/// the rest of the word as its value (so it ends the cluster, after it is looked at), and another letter is not an
/// option.
fn option_cluster_has_any(word: &str, without_value: &str, _with_value: &str, wanted: &str) -> bool {
    let b = word.as_bytes();
    if b.len() < 2 || b[0] != b'-' || b[1] == b'-' {
        return false;
    }
    for c in word[1..].chars() {
        if wanted.contains(c) {
            return true;
        }
        if !without_value.contains(c) {
            return false; // a letter with a value ends the cluster, and the others are not options
        }
    }
    false
}

impl Pass for RuleMacosGnuFlags {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.job_container = n.container.is_some();
        self.macos = macos_label_of(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.job_container = false;
        self.macos.clear();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let run: &ExecRun = run;
        let Some(r) = &run.run else { return Ok(()) };
        if self.macos.is_empty() || self.may_be_for_another_system(n, r) {
            return Ok(());
        }
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        let cmds = real_commands(&a.script);
        let portable = portable_tools(&cmds);
        for c in &cmds {
            if (c.tested && !c.and_only) || portable.contains(c.name.as_str()) {
                // the script handles the failure (`if grep -P ...`, `date -d ... || date -v ...`: not the left side of
                // &&, whose failure is the status of the list) or has the form of macOS too
                continue;
            }
            for f in macos_gnu_forms(c) {
                let (start, end) = (a.pos(f.word.loc.offset), a.pos(f.word.loc.end));
                let msg = format!(
                    "{} The job runs on macOS ({}), whose {} is the BSD one. {}",
                    f.message, self.macos, c.name, f.hint
                );
                let e = self.base.error_id_at("macos-gnu-flags", start, msg);
                e.end_line = end.line;
                e.end_column = end.col;
            }
        }
        Ok(())
    }
}

impl Rule for RuleMacosGnuFlags {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "macos-gnu-flags",
    ids: &["macos-gnu-flags"],
    // the runner is the one of the calling job
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleMacosGnuFlags::new())],
};

#[cfg(test)]
mod tests;
