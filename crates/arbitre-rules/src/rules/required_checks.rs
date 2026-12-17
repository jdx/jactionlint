//! The port of required_checks.go: whether the checks that "required-checks" declares are reported for every change
//! they are required for. The declarations themselves are read by `arbitre_config::required`; the rule which
//! reports the problems in the workflows is `unreachable_required_check`, and the linter reports the problems of the
//! declarations at the end of the run.
//!
//! Go shares the `*Workflow` of the parsed files; the port borrows them: [`CheckWorkflows`] maps the paths of the
//! workflows to references, made with [`with_linted`] from the files read once per run ([`CheckWorkflowFiles`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use arbitre_config::goregex::{GoRegexp, quote_meta};
use arbitre_config::ignores::eval_literal_bool;
use arbitre_config::required::RequiredCheck;
use arbitre_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use arbitre_workflow::ast::{
    Event, Job, Matrix, Pos, RawYamlValue, Str, WebhookEvent, WebhookEventFilter, Workflow, contains_expression,
};
use arbitre_workflow::graph::{NodeKind, local_target};

use crate::rules::glob_pattern::{validate_path_glob, validate_ref_glob};
use crate::rules::paths_filter::filter_glob_regexp;
use crate::rules::runner_label_concat::is_stable_matrix_string;
use crate::support::exprs::{parse_whole_expr, placeholders};
use crate::support::refs::{calls_status_function, condition_exprs, job_ids_in_order};

/// The workflows of a repository as they are on the disk, by their path relative to the root with slashes, read once
/// per run (`lazyCheckWorkflows`).
pub type CheckWorkflowFiles = BTreeMap<String, Arc<Workflow>>;

/// The workflows of a repository by their path relative to the root, with slashes (`checkWorkflows`). The map is
/// sorted, which is `sortedPaths`.
pub type CheckWorkflows<'a> = BTreeMap<String, &'a Workflow>;

/// `checkWorkflows.with`: the workflows with the ones in `linted` replaced: the files as they were linted, whose
/// content may differ from the disk.
pub fn with_linted<'a>(
    files: &'a CheckWorkflowFiles,
    linted: impl IntoIterator<Item = (String, &'a Workflow)>,
) -> CheckWorkflows<'a> {
    let mut ws: CheckWorkflows<'a> = files.iter().map(|(k, v)| (k.clone(), v.as_ref())).collect();
    ws.extend(linted);
    ws
}

/// `RequiredCheck.events`: the events the check is required for.
fn events_of(rc: &RequiredCheck) -> Vec<String> {
    if rc.events.is_empty() {
        return vec!["pull_request".to_string()];
    }
    rc.events.clone()
}

// --- three-state answers ---------------------------------------------------------------

/// `reach`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    No,
    Unknown,
    Yes,
}

// --- names of checks -----------------------------------------------------------------------

/// `checkJob`: a job on the way from a workflow that an event starts to the job that reports a check.
#[derive(Clone)]
struct CheckJob<'a> {
    file: &'a str,
    w: &'a Workflow,
    job: &'a Job,
    /// Whether the check exists only when the job runs: a matrix job adds its values to the name, a caller of a
    /// reusable workflow adds the names of the called jobs. Skipped, it reports its bare name.
    expands: bool,
}

type Matcher<'a> = Rc<dyn Fn(&str) -> Reach + 'a>;

/// `nameCandidate`: a set of check names that one path of jobs can report.
struct NameCandidate<'a> {
    chain: Vec<CheckJob<'a>>,
    /// Whether the candidate reports the name.
    matcher: Matcher<'a>,
    /// Why the match can be unknown.
    why: String,
}

fn exact_name<'a>(n: String) -> Matcher<'a> {
    Rc::new(move |s: &str| if s == n { Reach::Yes } else { Reach::No })
}

fn unknown_matcher<'a>() -> Matcher<'a> {
    Rc::new(|_: &str| Reach::Unknown)
}

fn job_label(file: &str, job: &Job) -> String {
    format!("job {} of {file}", go_quote(&job.id.value))
}

/// `reMatrixRef`: a name made of text and `${{ matrix.KEY }}` only.
fn re_matrix_ref() -> &'static GoRegexp {
    static RE: OnceLock<GoRegexp> = OnceLock::new();
    RE.get_or_init(|| {
        GoRegexp::compile(r"\$\{\{\s*matrix\.([A-Za-z_][A-Za-z0-9_-]*)\s*\}\}").expect("the expression is valid")
    })
}

/// `literalMatrix`: the combinations of a matrix whose rows are lists of scalars, with the keys in lower case, or
/// `None` when the matrix is not literal (an expression, `include` or `exclude`, an object value) or too large.
fn literal_matrix(m: Option<&Matrix>) -> Option<Vec<HashMap<String, String>>> {
    let m = m?;
    if m.expression.is_some() || m.include.is_some() || m.exclude.is_some() {
        return None;
    }
    let mut combos: Vec<HashMap<String, String>> = vec![HashMap::new()];
    let mut keys: Vec<&String> = m.rows.iter().flat_map(|r| r.keys()).collect();
    keys.sort();
    for k in keys {
        let row = &m.rows.as_ref().expect("the key is of a row")[k];
        if row.expression.is_some() || row.values.is_empty() {
            return None;
        }
        // Too large: checked before the combinations are made, which would take seconds for a long row
        if combos.len().saturating_mul(row.values.len()) > 256 {
            return None;
        }
        let mut next = Vec::with_capacity(combos.len() * row.values.len());
        for c in &combos {
            for v in &row.values {
                // GitHub prints a value from what it means: an unquoted 1.10 is the number 1.1. A value whose text is not
                // what GitHub prints is not literal.
                let RawYamlValue::String { value, string_tag, .. } = v else { return None };
                if !is_stable_matrix_string(value, *string_tag) || value.contains(", ") || value.contains(['(', ')']) {
                    return None;
                }
                let mut n = c.clone();
                n.insert(k.clone(), value.clone());
                next.push(n);
            }
        }
        combos = next;
    }
    Some(combos)
}

fn value_set_key(vs: &[&str]) -> String {
    let mut vs = vs.to_vec();
    vs.sort();
    vs.join("\x00")
}

/// `templateRegexp`: matches the strings that a name with `${{ }}` can evaluate to: its literal text, anything in
/// place of an expression, and an optional matrix suffix when the job has a matrix.
fn template_regexp(name: &str, matrix: bool) -> GoRegexp {
    let mut b = String::from("^");
    // The expression lexer finds where each expression ends, also when a string in it has "}}"
    let c = placeholders(&Str { value: name.to_string(), ..Default::default() });
    let mut pos = 0;
    for p in &c.list {
        let start = p.after - "${{".len();
        b.push_str(&quote_meta(&name[pos..start]));
        b.push_str("(?s:.*)");
        pos = p.after + p.n;
    }
    if c.failed {
        b.push_str("(?s:.*)"); // an expression that does not parse: anything from it on
    } else {
        b.push_str(&quote_meta(&name[pos..]));
    }
    if matrix {
        b.push_str(r"(?: \(.*\))?");
    }
    b.push('$');
    GoRegexp::compile(&b).expect("the template of a name is a valid expression")
}

/// `jobBaseName`: the name of the check of a job before a matrix or a reusable workflow expands it: its name, or its
/// ID.
fn job_base_name(job: &Job) -> &str {
    match &job.name {
        Some(n) => &n.value,
        None => &job.id.value,
    }
}

/// `hasMatrix`: whether GitHub expands the job into one job per combination of a matrix.
fn has_matrix(job: &Job) -> bool {
    job.strategy.as_ref().is_some_and(|s| s.expression.is_some() || s.matrix.is_some())
}

/// `maySkip`: whether GitHub can skip the job: it has a condition, or it needs other jobs.
fn may_skip(job: &Job) -> bool {
    job.if_.as_ref().is_some_and(|c| !is_statically_true(c)) || job.needs.as_ref().is_some_and(|n| !n.is_empty())
}

/// `isStaticallyTrue`: the condition is the literal true.
fn is_statically_true(s: &Str) -> bool {
    parse_whole_expr(s).is_some_and(|(node, _, _)| eval_literal_bool(&node) == Some(true))
}

/// `isStaticallyFalse` (unreachable.go): the condition is the literal false.
fn is_statically_false(s: Option<&Str>) -> bool {
    s.and_then(parse_whole_expr).is_some_and(|(node, _, _)| eval_literal_bool(&node) == Some(false))
}

/// `bareNames`: the candidate of the name that a matrix job or a reusable workflow call reports when GitHub skips it:
/// the name before the expansion. A job that never runs reports it for sure, a job that may be skipped reports it
/// only sometimes, and a job that always runs never reports it.
fn bare_names<'a>(file: &'a str, w: &'a Workflow, job: &'a Job) -> NameCandidate<'a> {
    let cj = CheckJob { file, w, job, expands: false };
    let name = job_base_name(job).to_string();
    let re = contains_expression(&name).then(|| template_regexp(&name, false));
    NameCandidate {
        chain: vec![cj],
        why: format!("{} reports its unexpanded name only when GitHub skips it", job_label(file, job)),
        matcher: Rc::new(move |s: &str| {
            let never = never_runs(w, job, &mut HashSet::new()).is_some();
            if !never && !may_skip(job) {
                return Reach::No; // the job always runs, so it is always expanded
            }
            if let Some(re) = &re {
                // what GitHub shows for the name of a skipped job is not documented
                return if re.is_match(s) { Reach::Unknown } else { Reach::No };
            }
            if s != name {
                Reach::No
            } else if never {
                Reach::Yes
            } else {
                Reach::Unknown
            }
        }),
    }
}

/// `ownNames`: the candidate of the names that the job itself reports, before a reusable workflow it calls adds the
/// names of its jobs.
fn own_names<'a>(file: &'a str, w: &'a Workflow, job: &'a Job) -> NameCandidate<'a> {
    let mut cj = CheckJob { file, w, job, expands: false };
    let name = job_base_name(job).to_string();
    let strategy = job.strategy.as_ref();
    let m = strategy.and_then(|s| s.matrix.as_ref());
    if !has_matrix(job) {
        if contains_expression(&name) {
            let re = template_regexp(&name, false);
            return NameCandidate {
                chain: vec![cj],
                why: format!("{} has a name computed at runtime", job_label(file, job)),
                matcher: Rc::new(move |s: &str| if re.is_match(s) { Reach::Unknown } else { Reach::No }),
            };
        }
        return NameCandidate { chain: vec![cj], why: String::new(), matcher: exact_name(name) };
    }
    cj.expands = true;
    let mut combos = literal_matrix(m);
    if strategy.is_some_and(|s| s.expression.is_some()) {
        combos = None;
    }
    if contains_expression(&name) {
        // A name that is text and matrix values only is computed for each combination; any other expression is not
        let re = re_matrix_ref().regex();
        if let Some(combos) = &combos
            && !contains_expression(&re.replace_all(&name, ""))
        {
            let mut names = HashSet::new();
            let mut resolved = true; // every reference names a key of the matrix
            for c in combos {
                let n = re.replace_all(&name, |caps: &regex::Captures<'_>| match c.get(&go_to_lower(&caps[1])) {
                    Some(v) => v.clone(),
                    None => {
                        resolved = false;
                        String::new()
                    }
                });
                names.insert(n.into_owned()); // combinations may share a name
            }
            if resolved {
                return NameCandidate {
                    chain: vec![cj],
                    why: String::new(),
                    matcher: Rc::new(move |s: &str| if names.contains(s) { Reach::Yes } else { Reach::No }),
                };
            }
        }
        let re = template_regexp(&name, true);
        return NameCandidate {
            chain: vec![cj],
            why: format!("{} has a name computed at runtime", job_label(file, job)),
            matcher: Rc::new(move |s: &str| if re.is_match(s) { Reach::Unknown } else { Reach::No }),
        };
    }
    let prefix = format!("{name} (");
    let Some(combos) = combos else {
        return NameCandidate {
            chain: vec![cj],
            why: format!("{} has a matrix that is not a literal list of values", job_label(file, job)),
            matcher: Rc::new(
                move |s: &str| {
                    if s.starts_with(&prefix) && s.ends_with(')') { Reach::Unknown } else { Reach::No }
                },
            ),
        };
    };
    let mut sets = HashSet::new();
    for c in &combos {
        let vs: Vec<&str> = c.values().map(String::as_str).collect();
        sets.insert(value_set_key(&vs));
    }
    NameCandidate {
        chain: vec![cj],
        why: String::new(),
        matcher: Rc::new(move |s: &str| {
            if !s.starts_with(&prefix) || !s.ends_with(')') || s.len() < prefix.len() + 1 {
                return Reach::No;
            }
            let vs: Vec<&str> = s[prefix.len()..s.len() - 1].split(", ").collect();
            if sets.contains(&value_set_key(&vs)) { Reach::Yes } else { Reach::No }
        }),
    }
}

/// `callNames`: combines the names of a caller with the names of the jobs of the workflow it calls: "caller / callee".
fn call_names<'a>(caller: &NameCandidate<'a>, callee: NameCandidate<'a>) -> NameCandidate<'a> {
    let mut chain = caller.chain.clone();
    let last = chain.len() - 1;
    chain[last].expands = true;
    chain.extend(callee.chain);
    let why = if callee.why.is_empty() { caller.why.clone() } else { callee.why };
    let (l, r) = (caller.matcher.clone(), callee.matcher);
    NameCandidate {
        chain,
        why,
        matcher: Rc::new(move |s: &str| {
            let mut best = Reach::No;
            // Every " / ", also the ones which overlap (`a / / b`)
            for i in (0..s.len().saturating_sub(2)).filter(|&i| &s.as_bytes()[i..i + 3] == b" / ") {
                let (a, b) = (l(&s[..i]), r(&s[i + 3..]));
                if a == Reach::No || b == Reach::No {
                    continue;
                }
                if a == Reach::Yes && b == Reach::Yes {
                    return Reach::Yes;
                }
                best = Reach::Unknown;
            }
            best
        }),
    }
}

/// `maxReusableNesting`: how deep reusable workflows can be nested on GitHub.
const MAX_REUSABLE_NESTING: usize = 10;

/// `maxNameCandidates`: bounds the names that the reusable workflows of one job expand to. A workflow that calls
/// others many times multiplies them; beyond the bound the names of the job are unknown.
const MAX_NAME_CANDIDATES: usize = 2000;

/// `candidateWalk`: the state of the expansion of the names of the jobs of one workflow.
struct CandidateWalk<'a> {
    ws: &'a CheckWorkflows<'a>,
    /// The workflows on the path of calls being expanded: a workflow that calls itself is a cycle, which GitHub
    /// rejects.
    active: HashSet<String>,
    /// The candidates made so far.
    n: usize,
}

/// `jobCandidates`: the names that the job reports, following the local reusable workflows it calls.
fn job_candidates<'a>(
    ws: &'a CheckWorkflows<'a>,
    file: &'a str,
    w: &'a Workflow,
    job: &'a Job,
) -> Vec<NameCandidate<'a>> {
    let mut cw = CandidateWalk { ws, active: HashSet::from([file.to_string()]), n: 0 };
    let cs = cw.job(file, w, job, 0);
    if cw.n > MAX_NAME_CANDIDATES {
        return vec![NameCandidate {
            chain: vec![CheckJob { file, w, job, expands: false }],
            why: format!("{} calls reusable workflows that expand to too many jobs", job_label(file, job)),
            matcher: unknown_matcher(),
        }];
    }
    cs
}

impl<'a> CandidateWalk<'a> {
    fn job(&mut self, file: &'a str, w: &'a Workflow, job: &'a Job, depth: usize) -> Vec<NameCandidate<'a>> {
        let ws = self.ws;
        if self.n > MAX_NAME_CANDIDATES {
            return Vec::new();
        }
        self.n += 1;
        let own = own_names(file, w, job);
        let uses = job.workflow_call.as_ref().and_then(|c| c.uses.as_ref());
        let mut bare = Vec::new();
        if has_matrix(job) || uses.is_some() {
            bare.push(bare_names(file, w, job));
        }
        let Some(uses) = uses else {
            let mut ret = vec![own];
            ret.extend(bare);
            return ret;
        };
        let uses = uses.value.as_str();
        let unknown_callee = |why: String, bare: Vec<NameCandidate<'a>>| {
            let mut ret = vec![call_names(&own, NameCandidate { chain: Vec::new(), why, matcher: unknown_matcher() })];
            ret.extend(bare);
            ret
        };
        if depth >= MAX_REUSABLE_NESTING || contains_expression(uses) {
            return unknown_callee(
                format!("{} calls a reusable workflow that is not known", job_label(file, job)),
                bare,
            );
        }
        let target = match local_target(uses) {
            Some(t) if t.kind == NodeKind::Workflow => t,
            _ => {
                return unknown_callee(
                    format!(
                        "{} calls the reusable workflow {} of another repository",
                        job_label(file, job),
                        go_quote(uses)
                    ),
                    bare,
                );
            }
        };
        let Some((path, callee)) = ws.get_key_value(&target.path) else {
            return unknown_callee(
                format!("{} calls {}, which is not a workflow of the repository", job_label(file, job), go_quote(uses)),
                bare,
            );
        };
        if self.active.contains(path) {
            return unknown_callee(
                format!(
                    "{} calls {}, which is already on the path of calls (a cycle)",
                    job_label(file, job),
                    go_quote(uses)
                ),
                bare,
            );
        }
        self.active.insert(path.clone());
        let mut ret = bare;
        let callee: &'a Workflow = callee;
        if let Some(jobs) = &callee.jobs {
            for id in job_ids_in_order(callee) {
                for c in self.job(path, callee, &jobs[&id], depth + 1) {
                    ret.push(call_names(&own, c));
                }
            }
        }
        self.active.remove(path);
        ret
    }
}

/// `onlyCalled`: the workflow runs only when another workflow calls it: its jobs report no check under their own
/// names.
fn only_called(w: &Workflow) -> bool {
    let on = w.on.as_deref().unwrap_or_default();
    !on.is_empty() && on.iter().all(|e| matches!(e, Event::WorkflowCall(_)))
}

/// `checkSource`: a path from a workflow that an event starts to a job which reports the check.
struct CheckSource<'a> {
    root: &'a str,
    w: &'a Workflow,
    chain: Vec<CheckJob<'a>>,
}

/// `maybeSource`: a path from a workflow to a job that may report the check.
struct MaybeSource<'a> {
    root: &'a str,
    w: &'a Workflow,
    why: String,
}

/// `checkResolution`: what the workflows say about a check name.
#[derive(Default)]
struct CheckResolution<'a> {
    /// They report the name for sure when their workflow runs.
    sources: Vec<CheckSource<'a>>,
    /// The jobs that may report it, with the reason it is not known.
    maybe: Vec<MaybeSource<'a>>,
}

impl CheckResolution<'_> {
    /// `firstMaybe`: why the first job that may report the check does, or "".
    fn first_maybe(&self) -> &str {
        self.maybe.first().map_or("", |m| m.why.as_str())
    }
}

fn resolve_check<'a>(ws: &'a CheckWorkflows<'a>, name: &str) -> CheckResolution<'a> {
    let mut res = CheckResolution::default();
    for (p, &w) in ws {
        if only_called(w) {
            continue; // its jobs report checks under the names of their callers
        }
        let Some(jobs) = &w.jobs else { continue };
        for id in job_ids_in_order(w) {
            for c in job_candidates(ws, p, w, &jobs[&id]) {
                match (c.matcher)(name) {
                    Reach::Yes => res.sources.push(CheckSource { root: p, w, chain: c.chain }),
                    Reach::Unknown => res.maybe.push(MaybeSource { root: p, w, why: c.why }),
                    Reach::No => {}
                }
            }
        }
    }
    res
}

/// `suggestChecks`: the names that the workflows report and that look like the declared one: the same text in
/// another case, or the name of a job of a reusable workflow without its caller.
fn suggest_checks(ws: &CheckWorkflows<'_>, name: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ret = Vec::new();
    let mut add = |n: String| {
        if n != name && seen.insert(n.clone()) {
            ret.push(n);
        }
    };
    for &w in ws.values() {
        if only_called(w) {
            continue;
        }
        let Some(jobs) = &w.jobs else { continue };
        for id in job_ids_in_order(w) {
            let j = &jobs[&id];
            let own = j.name.as_ref().map_or(id.as_str(), |n| n.value.as_str());
            if contains_expression(own) {
                continue;
            }
            if go_equal_fold(own, name) || go_equal_fold(&id, name) {
                add(own.to_string());
                if own == name
                    && let Some(ex) = expanded_example(j)
                {
                    add(ex); // a matrix job reports its bare name only when it is skipped
                }
            }
            let Some(uses) = j.workflow_call.as_ref().and_then(|c| c.uses.as_ref()) else { continue };
            if let Some(t) = local_target(&uses.value)
                && t.kind == NodeKind::Workflow
                && let Some(callee) = ws.get(&t.path)
                && let Some(cjobs) = &callee.jobs
            {
                for cid in job_ids_in_order(callee) {
                    let cn = cjobs[&cid].name.as_ref().map_or(cid.as_str(), |n| n.value.as_str());
                    if go_equal_fold(cn, name) || go_equal_fold(&cid, name) {
                        add(format!("{own} / {cn}"));
                    }
                }
            }
        }
    }
    ret
}

/// `expandedExample`: the name of the check of the first combination of a literal matrix, with the values in the
/// order of the keys in the file.
fn expanded_example(job: &Job) -> Option<String> {
    let s = job.strategy.as_ref()?;
    if !has_matrix(job) || s.expression.is_some() {
        return None;
    }
    let m = s.matrix.as_ref();
    literal_matrix(m)?;
    let mut rows: Vec<_> = m?.rows.iter().flat_map(|r| r.values()).collect();
    rows.sort_by_key(|r| r.name.as_ref().map(|n| (n.pos.line, n.pos.col)));
    let mut vs = Vec::with_capacity(rows.len());
    for r in rows {
        let RawYamlValue::String { value, .. } = &r.values[0] else { return None };
        vs.push(value.as_str());
    }
    Some(format!("{} ({})", job_base_name(job), vs.join(", ")))
}

// --- jobs which never run ------------------------------------------------------------------

/// `neverRuns`: whether the job can never run: its `if:` is the literal false, or it needs a job which never runs and
/// has no status check function that would run it anyway (the analysis of gate-job-skipped-on-failure). It returns
/// the job whose condition is the cause.
fn never_runs<'a>(w: &'a Workflow, job: &'a Job, seen: &mut HashSet<*const Job>) -> Option<&'a Job> {
    if !seen.insert(job as *const Job) {
        return None;
    }
    if is_statically_false(job.if_.as_ref()) {
        return Some(job);
    }
    // Any status check function, success() included, replaces the implicit success(): such a job may run after a job
    // it needs was skipped (`!success()`), so only a condition without one is known to skip it
    let (cond, ok) = condition_exprs(job.if_.as_ref());
    if !ok || calls_status_function(&cond, true) {
        return None;
    }
    for n in job.needs.as_deref().unwrap_or_default() {
        if let Some(dep) = w.jobs.as_ref().and_then(|j| j.get(&go_to_lower(&n.value)))
            && let Some(cause) = never_runs(w, dep, seen)
        {
            return Some(cause);
        }
    }
    None
}

impl<'a> CheckSource<'a> {
    /// `deadJob`: the first job of the source that expands the name and never runs, so the name is never reported.
    fn dead_job(&self) -> Option<(&CheckJob<'a>, &'a Job)> {
        for cj in &self.chain {
            if !cj.expands {
                continue;
            }
            if let Some(cause) = never_runs(cj.w, cj.job, &mut HashSet::new()) {
                return Some((cj, cause));
            }
        }
        None
    }
}

// --- trigger filters -----------------------------------------------------------------------

/// `checkScenario`: a change that a required check is required for.
#[derive(Clone, Default)]
struct CheckScenario {
    event: String,
    /// "opened" or "synchronize" for a pull request, else empty.
    activity: &'static str,
    /// The base branch, empty when it is not declared.
    branch: String,
    /// The only changed file, empty to leave the path filters out.
    path: String,
}

/// `blame`: why a workflow does not start for a scenario.
#[derive(Clone)]
struct Blame {
    file: String,
    pos: Pos,
    /// "event", "types", "branches", "branches-ignore", "tags", "paths", "paths-ignore", "job".
    kind: &'static str,
    what: String,
    fix: String,
}

/// `filterMatch`: matches a value against a pattern of a trigger filter. It is yes or no only when the pattern is
/// understood and the answer does not depend on the case of the letters (GitHub does not document it).
fn filter_match(pat: &str, value: &str, is_path: bool) -> Reach {
    if pat.is_empty()
        || pat.starts_with('!')
        || contains_expression(pat)
        || pat.ends_with('/')
        || pat.starts_with('/')
        || pat.starts_with("./")
        || (!is_path && pat.starts_with("refs/"))
    {
        return Reach::Unknown;
    }
    if is_path && !validate_path_glob(pat).is_empty() || !is_path && !validate_ref_glob(pat).is_empty() {
        return Reach::Unknown;
    }
    let Some((src, _, _)) = filter_glob_regexp(pat) else { return Reach::Unknown };
    let (Ok(exact), Ok(folded)) = (GoRegexp::compile(&src), GoRegexp::compile(&format!("(?i){src}"))) else {
        return Reach::Unknown;
    };
    match (exact.is_match(value), folded.is_match(value)) {
        (true, true) => Reach::Yes,
        (false, false) => Reach::No,
        _ => Reach::Unknown,
    }
}

/// `filterIncludes`: whether a list of patterns without negations includes the value, with the entry that matches
/// it.
fn filter_includes<'a>(f: &'a WebhookEventFilter, value: &str, is_path: bool) -> (Reach, Option<&'a Str>) {
    if f.values.iter().any(|v| v.value.starts_with('!')) {
        return (Reach::Unknown, None); // the result depends on the order of the entries
    }
    let mut ans = Reach::No;
    for v in &f.values {
        match filter_match(&v.value, value, is_path) {
            Reach::Yes => return (Reach::Yes, Some(v)),
            Reach::Unknown => ans = Reach::Unknown,
            Reach::No => {}
        }
    }
    (ans, None)
}

fn event_hook<'a>(w: &'a Workflow, event: &str) -> Option<&'a WebhookEvent> {
    w.on.iter().flatten().find_map(|e| match e {
        Event::Webhook(h) if h.hook.value == event => Some(h.as_ref()),
        _ => None,
    })
}

/// `onPos`: the position of the first event of the workflow, where "on:" is.
fn on_pos(w: &Workflow) -> Pos {
    let mut pos: Option<Pos> = None;
    for e in w.on.iter().flatten() {
        let p = e.pos();
        if pos.is_none_or(|q| p.is_before(&q)) {
            pos = Some(p);
        }
    }
    pos.unwrap_or(Pos { line: 1, col: 1 })
}

fn filter_pos(f: &WebhookEventFilter, h: &WebhookEvent) -> Pos {
    if f.name.pos.line > 0 { f.name.pos } else { h.pos }
}

/// The filter, when the event has it with at least one entry (`!f.IsEmpty()`).
fn non_empty(f: &Option<WebhookEventFilter>) -> Option<&WebhookEventFilter> {
    f.as_ref().filter(|f| !f.is_empty())
}

/// `starts`: whether the trigger filters of the workflow start it for the scenario, with why not, or why it cannot
/// tell.
fn starts(file: &str, w: &Workflow, sc: &CheckScenario) -> (Reach, Option<Blame>, String) {
    let ev = sc.event.as_str();
    let Some(h) = event_hook(w, ev) else {
        return (
            Reach::No,
            Some(Blame {
                file: file.to_string(),
                pos: on_pos(w),
                kind: "event",
                what: format!("the workflow does not run on {}", go_quote(ev)),
                fix: format!("add {} to \"on:\", or remove it from the \"events\" of the declaration", go_quote(ev)),
            }),
            String::new(),
        );
    };
    if !sc.activity.is_empty()
        && let Some(types) = h.types.as_ref().filter(|t| !t.is_empty())
    {
        let mut found = false;
        for t in types {
            if contains_expression(&t.value) {
                return (
                    Reach::Unknown,
                    None,
                    format!("the \"types\" of {} in {file} have an expression", go_quote(ev)),
                );
            }
            found = found || t.value == sc.activity;
        }
        if !found {
            return (
                Reach::No,
                Some(Blame {
                    file: file.to_string(),
                    pos: types[0].pos,
                    kind: "types",
                    what: format!("the \"types\" of {} do not include {}", go_quote(ev), go_quote(sc.activity)),
                    fix: format!("add {} to \"types\"", go_quote(sc.activity)),
                }),
                String::new(),
            );
        }
    }
    let mut unknown = String::new();
    match ev {
        "pull_request" | "pull_request_target" | "merge_group" => {
            if let Some(f) = non_empty(&h.branches) {
                if sc.branch.is_empty() {
                    unknown =
                        format!("{file} filters {} by branch and the declaration names no \"branches\"", go_quote(ev));
                } else {
                    match filter_includes(f, &sc.branch, false).0 {
                        Reach::No => {
                            return (
                                Reach::No,
                                Some(Blame {
                                    file: file.to_string(),
                                    pos: filter_pos(f, h),
                                    kind: "branches",
                                    what: format!(
                                        "no entry of \"branches\" of {} matches the branch {}",
                                        go_quote(ev),
                                        go_quote(&sc.branch)
                                    ),
                                    fix: format!("add {} to \"branches\"", go_quote(&sc.branch)),
                                }),
                                String::new(),
                            );
                        }
                        Reach::Unknown => {
                            unknown = format!("arbitre cannot evaluate the \"branches\" of {} in {file}", go_quote(ev));
                        }
                        Reach::Yes => {}
                    }
                }
            }
            if let Some(f) = non_empty(&h.branches_ignore) {
                if sc.branch.is_empty() {
                    unknown =
                        format!("{file} filters {} by branch and the declaration names no \"branches\"", go_quote(ev));
                } else {
                    match filter_includes(f, &sc.branch, false) {
                        (Reach::Yes, Some(v)) => {
                            return (
                                Reach::No,
                                Some(Blame {
                                    file: file.to_string(),
                                    pos: v.pos,
                                    kind: "branches-ignore",
                                    what: format!(
                                        "the entry {} of \"branches-ignore\" of {} matches the branch {}",
                                        go_quote(&v.value),
                                        go_quote(ev),
                                        go_quote(&sc.branch)
                                    ),
                                    fix: "remove the entry".to_string(),
                                }),
                                String::new(),
                            );
                        }
                        (Reach::Unknown, _) => {
                            unknown = format!(
                                "arbitre cannot evaluate the \"branches-ignore\" of {} in {file}",
                                go_quote(ev)
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        "push" => {
            let branches = non_empty(&h.branches).is_some() || non_empty(&h.branches_ignore).is_some();
            if !branches && let Some(f) = non_empty(&h.tags).or(non_empty(&h.tags_ignore)) {
                return (
                    Reach::No,
                    Some(Blame {
                        file: file.to_string(),
                        pos: filter_pos(f, h),
                        kind: "tags",
                        what: "\"push\" has only tag filters, so it runs for tags and never for a pushed branch"
                            .to_string(),
                        fix: "add \"branches\" to \"push\"".to_string(),
                    }),
                    String::new(),
                );
            }
            if branches {
                unknown = format!("{file} filters \"push\" by the pushed branch, which the declaration does not name");
            }
        }
        _ => {}
    }
    if matches!(ev, "pull_request" | "pull_request_target" | "push") && !sc.path.is_empty() {
        if let Some(f) = non_empty(&h.paths) {
            match filter_includes(f, &sc.path, true).0 {
                Reach::No => {
                    return (
                        Reach::No,
                        Some(Blame {
                            file: file.to_string(),
                            pos: filter_pos(f, h),
                            kind: "paths",
                            what: format!(
                                "no entry of \"paths\" of {} matches {}",
                                go_quote(ev),
                                go_quote(&sc.path)
                            ),
                            fix: "remove the \"paths\" filter and skip the work inside the job instead (a skipped job reports success), or add a workflow with the same job name and the opposite filter".to_string(),
                        }),
                        String::new(),
                    );
                }
                Reach::Unknown => {
                    unknown = format!(
                        "arbitre cannot evaluate the \"paths\" of {} in {file} for {}",
                        go_quote(ev),
                        go_quote(&sc.path)
                    );
                }
                Reach::Yes => {}
            }
        }
        if let Some(f) = non_empty(&h.paths_ignore) {
            match filter_includes(f, &sc.path, true) {
                (Reach::Yes, Some(v)) => {
                    return (
                        Reach::No,
                        Some(Blame {
                            file: file.to_string(),
                            pos: v.pos,
                            kind: "paths-ignore",
                            what: format!(
                                "the entry {} of \"paths-ignore\" of {} matches {}",
                                go_quote(&v.value),
                                go_quote(ev),
                                go_quote(&sc.path)
                            ),
                            fix: "remove the \"paths-ignore\" filter and skip the work inside the job instead (a skipped job reports success), or add a workflow with the same job name and the opposite filter".to_string(),
                        }),
                        String::new(),
                    );
                }
                (Reach::Unknown, _) => {
                    unknown = format!(
                        "arbitre cannot evaluate the \"paths-ignore\" of {} in {file} for {}",
                        go_quote(ev),
                        go_quote(&sc.path)
                    );
                }
                _ => {}
            }
        }
    }
    if !unknown.is_empty() {
        return (Reach::Unknown, None, unknown);
    }
    (Reach::Yes, None, String::new())
}

/// `witnessPath`: a path that the pattern matches, or "".
fn witness_path(pat: &str) -> String {
    if pat.starts_with('!') {
        return String::new();
    }
    let mut b = String::new();
    let rs: Vec<char> = pat.chars().collect();
    let mut i = 0;
    while i < rs.len() {
        match rs[i] {
            '*' => {
                if i + 1 < rs.len() && rs[i + 1] == '*' {
                    i += 1;
                    if i + 1 < rs.len() && rs[i + 1] == '/' {
                        i += 2; // `**/` can match nothing
                        continue;
                    }
                }
                b.push('x');
            }
            '?' | '+' => {}
            '[' => {
                let end = rs[i..].iter().position(|&c| c == ']');
                match end {
                    Some(end) if end >= 2 => {
                        b.push(rs[i + 1]);
                        i += end;
                    }
                    _ => return String::new(),
                }
            }
            '\\' => {
                if i + 1 < rs.len() {
                    i += 1;
                    b.push(rs[i]);
                }
            }
            c => b.push(c),
        }
        i += 1;
    }
    if b.is_empty() || b.ends_with('/') || filter_match(pat, &b, true) != Reach::Yes {
        return String::new();
    }
    b
}

/// `genericChangedPaths`: the files a scenario may change besides the ones that the filters name and the workflow
/// files.
const GENERIC_CHANGED_PATHS: &[&str] = &["README.md", "docs/index.md", "src/main.go", "package.json"];

/// `scenarios`: the changes to try for the declaration: each event, activity and branch, and each changed file that
/// the path filters of the workflows that report the check make interesting.
fn scenarios(rc: &RequiredCheck, sources: &[&CheckSource<'_>]) -> Vec<CheckScenario> {
    let mut ret = Vec::new();
    for ev in events_of(rc) {
        let mut paths: Vec<String> = GENERIC_CHANGED_PATHS.iter().map(|s| s.to_string()).collect();
        for s in sources {
            if !paths.iter().any(|p| p == s.root) {
                paths.push(s.root.to_string()); // a change of the workflow itself
            }
        }
        for s in sources {
            let Some(h) = event_hook(s.w, &ev) else { continue };
            for f in [&h.paths, &h.paths_ignore].into_iter().flatten() {
                for v in &f.values {
                    let p = witness_path(&v.value);
                    if !p.is_empty() && !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
        }
        let activities: &[&'static str] =
            if ev == "pull_request" || ev == "pull_request_target" { &["opened", "synchronize"] } else { &[""] };
        let branches: Vec<String> = if rc.branches.is_empty() { vec![String::new()] } else { rc.branches.clone() };
        for a in activities {
            for b in &branches {
                for p in &paths {
                    ret.push(CheckScenario { event: ev.clone(), activity: a, branch: b.clone(), path: p.clone() });
                }
            }
        }
    }
    ret
}

impl CheckScenario {
    /// `describe`: the change of the scenario in words, with the parts which the blame is about.
    fn describe(&self, kind: &str) -> String {
        let mut s = match self.event.as_str() {
            "pull_request" | "pull_request_target" => {
                let mut s = if kind == "types" && self.activity == "synchronize" {
                    "a commit pushed to a pull request".to_string()
                } else if kind == "types" {
                    format!("a pull request that is {}", self.activity)
                } else {
                    "a pull request".to_string()
                };
                if self.event == "pull_request_target" {
                    s.push_str(" (pull_request_target)");
                }
                s
            }
            "merge_group" => "a merge queue group".to_string(),
            _ => "a push".to_string(),
        };
        if !self.branch.is_empty() && (kind == "branches" || kind == "branches-ignore") {
            s.push_str(&format!(" into {}", go_quote(&self.branch)));
        }
        if kind == "paths" || kind == "paths-ignore" {
            s.push_str(&format!(" which changes only {}", go_quote(&self.path)));
        }
        s
    }
}

// --- the verdict ---------------------------------------------------------------------------

/// `checkProblem`: a proven way for a required check to stay pending, located in a workflow file.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckProblem {
    pub file: String,
    pub pos: Pos,
    pub msg: String,
}

/// `checkVerdict`: what the analysis concludes about one declaration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckVerdict {
    /// No job can report the name.
    pub unresolved: bool,
    /// Names that the workflows report and look like the declared one.
    pub suggestions: Vec<String>,
    /// The proven ways for the check to stay pending.
    pub problems: Vec<CheckProblem>,
    /// Why the analysis cannot tell whether the check always reports, or empty.
    pub unknown: String,
}

/// `analyzeRequiredCheck`: the verdict on one declaration, which is shown as `declared` in the messages.
pub fn analyze_required_check(ws: &CheckWorkflows<'_>, rc: &RequiredCheck, declared: &str) -> CheckVerdict {
    let mut v = CheckVerdict::default();
    let res = resolve_check(ws, &rc.name);
    if res.sources.is_empty() {
        if !res.maybe.is_empty() {
            v.unknown = format!("no job reports it for sure, and {}", res.first_maybe());
            return v;
        }
        v.unresolved = true;
        v.suggestions = suggest_checks(ws, &rc.name);
        return v;
    }
    let mut seen = HashSet::new();
    let mut add = |v: &mut CheckVerdict, b: &Blame, example: &str| {
        if !seen.insert(format!("{}:{}:{}:{}", b.file, b.pos.line, b.pos.col, b.kind)) {
            return;
        }
        let msg = if b.kind == "job" {
            format!(
                "required check {} is never reported, because {}. {} (declared at {declared})",
                go_quote(&rc.name),
                b.what,
                b.fix
            )
        } else {
            format!(
                "required check {} never reports for {example}, because {}, so GitHub waits for it forever and the change cannot merge. {} (declared at {declared})",
                go_quote(&rc.name),
                b.what,
                b.fix
            )
        };
        v.problems.push(CheckProblem { file: b.file.clone(), pos: b.pos, msg });
    };
    // A source whose job never runs reports the name in no scenario
    let mut live: Vec<&CheckSource<'_>> = Vec::new();
    let mut dead: Vec<Blame> = Vec::new();
    for s in &res.sources {
        let Some((cj, cause)) = s.dead_job() else {
            live.push(s);
            continue;
        };
        let mut pos = cause.if_.as_ref().map_or(cause.pos, |c| c.pos);
        let mut what = format!(
            "job {} never runs (its \"if:\" is always false), and GitHub reports a skipped matrix job or reusable workflow call under its bare name",
            go_quote(&cj.job.id.value)
        );
        if !std::ptr::eq(cause, cj.job) {
            what = format!(
                "job {} needs job {}, which never runs (its \"if:\" is always false), so it is skipped and GitHub reports it under its bare name",
                go_quote(&cj.job.id.value),
                go_quote(&cause.id.value)
            );
            pos = cj.job.pos;
        }
        dead.push(Blame {
            file: cj.file.to_string(),
            pos,
            kind: "job",
            what,
            fix: "remove the condition, or require another check".to_string(),
        });
    }
    if live.is_empty() {
        if !res.maybe.is_empty() {
            v.unknown = format!("the jobs that report it never run, and {}", res.first_maybe());
            return v;
        }
        for b in &dead {
            add(&mut v, b, "");
        }
        return v;
    }
    type Group = (String, &'static str, String);
    let mut groups: Vec<Group> = Vec::new();
    let mut decided: HashSet<Group> = HashSet::new(); // a change of the group is reported, or cannot be decided
    for sc in scenarios(rc, &live) {
        let g: Group = (sc.event.clone(), sc.activity, sc.branch.clone());
        if !groups.contains(&g) {
            groups.push(g.clone());
        }
        let mut blames: Vec<Blame> = Vec::new();
        let mut unknown = String::new();
        let mut reported = false;
        for s in &live {
            let (t, b, why) = starts(s.root, s.w, &sc);
            match t {
                Reach::Yes => reported = true,
                Reach::Unknown => {
                    if unknown.is_empty() {
                        unknown = why;
                    }
                }
                Reach::No => blames.extend(b),
            }
            if reported {
                break;
            }
        }
        if reported {
            continue;
        }
        // A job whose name is not known may report the check, but only when its workflow may start for the change
        for m in &res.maybe {
            if !unknown.is_empty() {
                break;
            }
            if starts(m.root, m.w, &sc).0 != Reach::No {
                unknown = m.why.clone();
            }
        }
        decided.insert(g);
        if !unknown.is_empty() {
            if v.unknown.is_empty() {
                v.unknown = unknown;
            }
            continue;
        }
        // When a workflow that reports the check runs on the event, its filters are the cause: adding the event to
        // another workflow with a job of the same name is not the fix
        let subscribed = live.iter().any(|s| event_hook(s.w, &sc.event).is_some());
        for b in &blames {
            if subscribed && b.kind == "event" {
                continue;
            }
            add(&mut v, b, &sc.describe(b.kind));
        }
    }
    // The changed files tried are examples. When none of them is skipped by every workflow, the path filters may still
    // leave a file uncovered: say so unless the filters prove that every file starts a workflow.
    for g in &groups {
        if decided.contains(g) || !v.unknown.is_empty() {
            continue;
        }
        let sc = CheckScenario { event: g.0.clone(), activity: g.1, branch: g.2.clone(), path: String::new() };
        let why = path_gap(&live, &sc);
        if !why.is_empty() {
            v.unknown = why;
        }
    }
    v
}

// --- job conditions ------------------------------------------------------------------------

/// The value of a job condition for a workflow run that an event starts: `Yes` or `No` only when the condition has
/// that value whatever else it reads. It understands the booleans, `!`, `&&`, `||` and the comparison of
/// `github.event_name` with a string (GitHub compares strings without regard to case).
fn eval_for_event(n: &arbitre_expr::ExprNode, event: &str) -> Reach {
    use arbitre_expr::{CompareOpKind, ExprNode, LogicalOpKind};
    let tri = |b: bool| if b { Reach::Yes } else { Reach::No };
    let is_event_name = |n: &ExprNode| {
        matches!(n, ExprNode::ObjectDeref { receiver, property }
            if property == "event_name" && matches!(receiver.as_ref(), ExprNode::Variable { name, .. } if name == "github"))
    };
    match n {
        ExprNode::Bool { value, .. } => tri(*value),
        ExprNode::NotOp { operand, .. } => match eval_for_event(operand, event) {
            Reach::Yes => Reach::No,
            Reach::No => Reach::Yes,
            Reach::Unknown => Reach::Unknown,
        },
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (eval_for_event(left, event), eval_for_event(right, event));
            match kind {
                LogicalOpKind::And if l == Reach::No || r == Reach::No => Reach::No,
                LogicalOpKind::And if l == Reach::Yes && r == Reach::Yes => Reach::Yes,
                LogicalOpKind::Or if l == Reach::Yes || r == Reach::Yes => Reach::Yes,
                LogicalOpKind::Or if l == Reach::No && r == Reach::No => Reach::No,
                _ => Reach::Unknown,
            }
        }
        ExprNode::CompareOp { kind, left, right } if kind.is_equality_op() => {
            let lit = match (left.as_ref(), right.as_ref()) {
                (l, ExprNode::String { value, .. }) if is_event_name(l) => value,
                (ExprNode::String { value, .. }, r) if is_event_name(r) => value,
                _ => return Reach::Unknown,
            };
            tri(go_equal_fold(lit, event) == (*kind == CompareOpKind::Eq))
        }
        _ => Reach::Unknown,
    }
}

/// The jobs of the paths that report the check for sure which GitHub skips for an event by their `if:`, so that the
/// check does not run its steps although it is required for the event. A skipped job counts as passing for branch
/// protection. Only an event the workflow is subscribed to counts (the other is `unreachable-required-check`), and
/// only when no other path reports the check.
pub fn skipped_required_check(ws: &CheckWorkflows<'_>, rc: &RequiredCheck, declared: &str) -> Vec<CheckProblem> {
    let res = resolve_check(ws, &rc.name);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let branches: Vec<String> = if rc.branches.is_empty() { vec![String::new()] } else { rc.branches.clone() };
    for event in events_of(rc) {
        let activities: &[&'static str] = if event == "pull_request" || event == "pull_request_target" {
            &["opened", "synchronize", "reopened"]
        } else {
            &[""]
        };
        // The jobs of the workflows subscribed to the event, with the position of the `if:` that skips them, if any
        let mut subscribed: Vec<(&CheckSource<'_>, Option<(&CheckJob<'_>, Pos)>)> = Vec::new();
        for s in &res.sources {
            if event_hook(s.w, &event).is_none() {
                continue;
            }
            // An expanding caller that never runs for the event means the expanded name is not reported by this source
            let caller_skipped = s.chain.iter().filter(|cj| cj.expands).any(|cj| {
                cj.job
                    .if_
                    .as_ref()
                    .and_then(parse_whole_expr)
                    .is_some_and(|(node, _, _)| eval_for_event(&node, &event) == Reach::No)
            });
            if caller_skipped {
                continue;
            }
            let skip = s.chain.iter().filter(|cj| !cj.expands).find_map(|cj| {
                let c = cj.job.if_.as_ref()?;
                let (node, _, _) = parse_whole_expr(c)?;
                (eval_for_event(&node, &event) == Reach::No).then_some((cj, c.pos))
            });
            subscribed.push((s, skip));
        }
        for branch in &branches {
            // Each activity that GitHub sends is a change of its own: a job that runs for another one is no coverage
            for &activity in activities {
                let sc = CheckScenario { event: event.clone(), activity, branch: branch.clone(), path: String::new() };
                let start_of = |root: &str, w: &Workflow| starts(root, w, &sc).0;
                // A job that runs reports the check for the change when its workflow starts for it; a job that may
                // report the name counts as one that runs
                let runs = subscribed.iter().any(|(s, skip)| skip.is_none() && start_of(s.root, s.w) != Reach::No)
                    || res.maybe.iter().any(|m| start_of(m.root, m.w) != Reach::No);
                if runs {
                    continue;
                }
                for (s, skip) in &subscribed {
                    let Some((cj, pos)) = skip else { continue };
                    // Blame a job only for a change its workflow starts for: removing its condition fixes nothing else
                    if start_of(s.root, s.w) == Reach::No {
                        continue;
                    }
                    if seen.insert((cj.file.to_string(), pos.line, pos.col, event.clone())) {
                        out.push(CheckProblem {
                            file: cj.file.to_string(),
                            pos: *pos,
                            msg: format!(
                                "required check {} is skipped on {} by its job condition; a skipped job can satisfy branch protection without running validation (declared at {declared})",
                                go_quote(&rc.name),
                                go_quote(&event)
                            ),
                        });
                    }
                }
            }
        }
    }
    out
}

/// `matchesEveryPath`: an entry of `paths` matches every file.
fn matches_every_path(pat: &str) -> bool {
    pat == "**" || pat == "**/*" || pat == "**/**"
}

/// `pathGap`: whether the path filters of the workflows that start for the scenario (all but the path filters) may
/// leave a changed file that starts none of them, when no example change found one. It returns why it cannot tell,
/// or "" when every file starts one of them.
fn path_gap(live: &[&CheckSource<'_>], sc: &CheckScenario) -> String {
    let mut includes: Vec<&str> = Vec::new();
    let mut ignore_only: Vec<&WebhookEventFilter> = Vec::new();
    let mut started = false;
    let mut undecided = String::new(); // why a workflow's filters cannot be evaluated; it matters only if no workflow covers every file
    for s in live {
        if starts(s.root, s.w, sc).0 != Reach::Yes {
            continue;
        }
        started = true;
        let h = event_hook(s.w, &sc.event).expect("the workflow starts on the event");
        let (paths, paths_ignore) = (non_empty(&h.paths), non_empty(&h.paths_ignore));
        if sc.event == "merge_group" || paths.is_none() && paths_ignore.is_none() {
            return String::new(); // the workflow starts whatever the change
        }
        let evaluable = [&h.paths, &h.paths_ignore]
            .into_iter()
            .flatten()
            .flat_map(|f| &f.values)
            .all(|v| !v.value.starts_with('!') && !contains_expression(&v.value)); // a negation is applied in order, and an expression is not known
        if !evaluable {
            if undecided.is_empty() {
                undecided =
                    format!("arbitre cannot evaluate the path filters of {} in {}", go_quote(&sc.event), s.root);
            }
            continue;
        }
        let Some(paths) = paths else {
            ignore_only.extend(paths_ignore);
            continue;
        };
        for v in &paths.values {
            if matches_every_path(&v.value) {
                return String::new();
            }
            includes.push(&v.value);
        }
    }
    if !started {
        return String::new();
    }
    // A workflow with only `paths-ignore` starts for every file but the ignored ones. When each of its entries is an
    // entry of `paths` of another workflow (GitHub's workaround of two workflows with opposite filters), the two
    // together start for every file.
    for ig in ignore_only {
        if ig.values.iter().all(|v| includes.contains(&v.value.as_str())) {
            return String::new();
        }
    }
    if !undecided.is_empty() {
        return undecided;
    }
    "no example change arbitre tried is skipped by the path filters of every workflow that reports it, but they may still skip a change of another file".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn witness_paths() {
        for (pat, want) in [
            ("src/**", "src/x"),
            ("**.md", "x.md"),
            ("docs/**/*.md", "docs/x.md"),
            ("!src/**", ""),
            ("[abc]x", "ax"),
            ("dir/", ""),
            ("a\\*b", "a*b"),
        ] {
            assert_eq!(witness_path(pat), want, "{pat}");
        }
    }

    #[test]
    fn filter_matches() {
        assert_eq!(filter_match("main", "main", false), Reach::Yes);
        assert_eq!(filter_match("main", "Main", false), Reach::Unknown);
        assert_eq!(filter_match("release/*", "main", false), Reach::No);
        assert_eq!(filter_match("refs/heads/main", "main", false), Reach::Unknown);
        assert_eq!(filter_match("src/**", "src/a/b.go", true), Reach::Yes);
        assert_eq!(filter_match("!src/**", "src/a/b.go", true), Reach::Unknown);
    }

    #[test]
    fn template_regexps() {
        let re = template_regexp("test-${{ github.base_ref }}", false);
        assert!(re.is_match("test-main") && !re.is_match("lint-main"));
        let re = template_regexp("e2e on ${{ matrix.os }}", true);
        assert!(re.is_match("e2e on ubuntu-latest (20)"));
        // the "}}" in the string does not end the expression
        let re = template_regexp("${{ a && '}}' || 'ci' }} build", false);
        assert!(re.is_match("ci build") && !re.is_match("ci' }} build x"));
    }

    /// A job whose matrix has the rows, each a list of `n` values.
    fn matrix_job(rows: &[(&str, usize)]) -> arbitre_workflow::ast::Workflow {
        let mut src = String::from("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n");
        for (k, n) in rows {
            let vs: Vec<String> = (0..*n).map(|i| format!("v{i}")).collect();
            src.push_str(&format!("        {k}: [{}]\n", vs.join(", ")));
        }
        src.push_str("    steps:\n      - run: echo\n");
        let (w, errs) = arbitre_workflow::parse(&src);
        assert!(errs.is_empty(), "{errs:?}");
        w.unwrap()
    }

    fn matrix_of(w: &arbitre_workflow::ast::Workflow) -> Option<&Matrix> {
        w.jobs.as_ref().unwrap().values().next().unwrap().strategy.as_ref().unwrap().matrix.as_ref()
    }

    #[test]
    fn literal_matrix_limit() {
        // Exactly 256 combinations are a literal matrix, one more is not
        let w = matrix_job(&[("a", 16), ("b", 16)]);
        assert_eq!(literal_matrix(matrix_of(&w)).map(|c| c.len()), Some(256));
        let w = matrix_job(&[("a", 256), ("b", 2)]);
        assert!(literal_matrix(matrix_of(&w)).is_none());
        // The combinations past the limit are not made: 256 values by 100,000 took seconds and gigabytes
        let w = matrix_job(&[("a", 256), ("b", 100_000)]);
        let start = std::time::Instant::now();
        assert!(literal_matrix(matrix_of(&w)).is_none());
        assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
    }
}
