//! How long the jobs of the workflows of a repository really took (`--suggest-timeouts`, timeout_history.go), to help
//! a person choose a timeout-minutes, or the default-minutes of the rule missing-timeout: the durations of the jobs of
//! the recent successful runs, and a number computed from the longest one.
//!
//! It is a report and nothing else. No file is written and no rule or fix uses a number from it. The report says what
//! it cannot know instead of hiding it: how many runs and which dates it read, how many samples a job has, that a
//! matrix is one job with several legs, which jobs it could not match to the file, and that a longest run on record
//! is not a bound on the next one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::go_quote;
use jactionlint_github::client::GitHubRunJobs;
use jactionlint_github::session::{MAX_WORKFLOW_RUNS, OnlineSession, valid_workflow_file};
use jactionlint_github::{Capability, Sentinel};
use jactionlint_workflow::ast::Job;
use regex::Regex;

use super::{LintError, Linter};
use crate::format::json::{Encoding, Json, Object, encode};
use crate::format::summary::count_noun;
use crate::project::{Project, abs_path};

/// `TimeoutReportVersion`: the version of the document of --suggest-timeouts with --format json.
pub const TIMEOUT_REPORT_VERSION: i64 = 1;
/// `DefaultTimeoutHistoryRuns`: how many of the latest successful runs of each workflow are read.
pub const DEFAULT_TIMEOUT_HISTORY_RUNS: usize = 20;
/// `DefaultTimeoutBuffer`: the factor by which the longest duration on record is multiplied.
pub const DEFAULT_TIMEOUT_BUFFER: f64 = 2.0;
/// `minTimeoutSamples`: how many durations a job needs for the report to suggest a number.
const MIN_TIMEOUT_SAMPLES: usize = 3;

/// `TimeoutOptions`: the options of [`Linter::suggest_timeouts`]. 0 means the default.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimeoutOptions {
    pub runs: usize,
    pub buffer: f64,
}

/// `TimeoutReport`: the document of --suggest-timeouts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeoutReport {
    pub version: i64,
    pub repository: String,
    pub runs: usize,
    pub buffer: f64,
    pub min_samples: usize,
    pub complete: bool,
    pub skipped_lookups: usize,
    pub largest_suggested_minutes: i64,
    pub workflows: Vec<TimeoutWorkflow>,
}

/// `TimeoutWorkflow`: a workflow file of the report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeoutWorkflow {
    pub path: String,
    pub runs: usize,
    pub oldest: String,
    pub newest: String,
    pub error: String,
    pub truncated_runs: usize,
    pub unmatched: Vec<TimeoutUnmatched>,
    pub jobs: Vec<TimeoutJob>,
}

/// `TimeoutUnmatched`: a job of the runs that matches no job of the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeoutUnmatched {
    pub name: String,
    pub samples: usize,
}

/// `TimeoutJob`: a job of a workflow file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeoutJob {
    pub id: String,
    pub line: usize,
    /// "job", "matrix" or "reusable-workflow".
    pub kind: &'static str,
    pub declared_minutes: Option<f64>,
    pub declared_dynamic: bool,
    pub legs: usize,
    pub samples: usize,
    pub min_minutes: Option<f64>,
    pub median_minutes: Option<f64>,
    pub max_minutes: Option<f64>,
    pub suggested_minutes: i64,
    pub note: String,
}

/// `timeoutJobSpec`: a job of the file as the matching sees it.
pub(crate) struct TimeoutJobSpec {
    job: TimeoutJob,
    id: String,
    /// The literal name, or "".
    name: String,
    /// The name with expressions, and the same followed by the values of a matrix in parentheses.
    pattern: Option<(Regex, Regex)>,
    matrix: bool,
    reusable: bool,
    /// The name of the job is only an expression, so no run can be matched to the job by name.
    opaque: bool,
    durations: Vec<f64>,
    legs: BTreeSet<String>,
}

impl TimeoutJobSpec {
    /// `newTimeoutJobSpec`.
    pub(crate) fn new(id: &str, j: &Job) -> TimeoutJobSpec {
        let mut sp = TimeoutJobSpec {
            job: TimeoutJob { id: id.to_string(), kind: "job", ..Default::default() },
            id: id.to_string(),
            name: String::new(),
            pattern: None,
            matrix: j.strategy.as_ref().is_some_and(|s| s.matrix.is_some() || s.expression.is_some()),
            reusable: j.workflow_call.is_some(),
            opaque: false,
            durations: Vec::new(),
            legs: BTreeSet::new(),
        };
        if let Some(name) = j.name.as_ref().filter(|n| !n.value.is_empty()) {
            if name.contains_expression() {
                let re = Regex::new(r"\$\{\{.*?\}\}").unwrap();
                let parts: Vec<&str> = re.split(&name.value).collect();
                let literal = parts.iter().any(|p| !p.trim().is_empty());
                if !literal {
                    // A name that is only an expression fits any name of a run, so it fits none by its name:
                    // ${{ matrix.os }} would take the durations of every other job
                    sp.opaque = true;
                } else {
                    let expr = parts.iter().map(|p| regex::escape(p)).collect::<Vec<_>>().join(".+");
                    // Go's \s is ASCII
                    sp.pattern = Some((
                        Regex::new(&format!("^{expr}$")).unwrap(),
                        Regex::new(&format!(r"^{expr}[\t\n\f\r ]\(.+\)$")).unwrap(),
                    ));
                }
            } else {
                sp.name = name.value.clone();
            }
        }
        sp
    }

    /// `matches`: whether the name of a job of a run is this job of the file.
    pub(crate) fn matches(&self, name: &str) -> bool {
        if self.opaque {
            return false;
        }
        if self.reusable {
            let base = if self.name.is_empty() { &self.id } else { &self.name };
            return name == self.id
                || name == base
                || name.starts_with(&format!("{} / ", self.id))
                || name.starts_with(&format!("{base} / "));
        }
        if let Some((p, pm)) = &self.pattern {
            return p.is_match(name) || (self.matrix && pm.is_match(name));
        }
        let base = if self.name.is_empty() { &self.id } else { &self.name };
        name == base || (self.matrix && name.starts_with(&format!("{base} (")) && name.ends_with(')'))
    }

    /// `finish`: the numbers of the job from its durations.
    fn finish(&mut self, opts: TimeoutOptions) {
        let j = &mut self.job;
        j.legs = self.legs.len();
        j.samples = self.durations.len();
        if self.opaque {
            j.note = "the name of the job is only an expression, so its runs cannot be told from the other jobs by name and are listed as not matched".to_string();
            (j.samples, j.legs) = (0, 0);
            return;
        }
        if self.reusable {
            j.note = "a call of a reusable workflow: the timeouts belong to the jobs of the called workflow, which this report does not follow".to_string();
            (j.samples, j.legs) = (0, 0);
            return;
        }
        if j.samples == 0 {
            j.note = "no successful execution of this job on record".to_string();
            return;
        }
        let mut d = self.durations.clone();
        d.sort_by(f64::total_cmp);
        let n = d.len();
        j.min_minutes = Some(tenths(d[0]));
        j.max_minutes = Some(tenths(d[n - 1]));
        let mid = if n.is_multiple_of(2) { (d[n / 2 - 1] + d[n / 2]) / 2.0 } else { d[n / 2] };
        j.median_minutes = Some(tenths(mid));
        if j.samples < MIN_TIMEOUT_SAMPLES {
            j.note = format!("only {} sample(s): too few for a suggestion", j.samples);
            return;
        }
        j.suggested_minutes = ((d[n - 1] / 60.0 * opts.buffer).ceil() as i64).max(1);
    }
}

/// Minutes to a tenth.
fn tenths(seconds: f64) -> f64 {
    (seconds / 6.0).round() / 10.0
}

/// `trimFloat`.
fn trim_float(f: f64) -> String {
    format!("{f:.1}").trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The date (UTC) of a time, Go's zero time for none.
fn date_of(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => {
            let (y, m, d, ..) = jactionlint_github::time::utc_fields(t);
            format!("{y:04}-{m:02}-{d:02}")
        }
        None => "0001-01-01".to_string(),
    }
}

impl Linter {
    /// `SuggestTimeouts`: reads the durations of the jobs of the recent successful runs of the workflows and returns
    /// the report. The files are workflow files, or the workflows of the repository when there are none. It needs the
    /// online checks; it writes nothing.
    pub fn suggest_timeouts(
        &self,
        files: &[String],
        project: Option<Arc<Project>>,
        mut opts: TimeoutOptions,
    ) -> Result<TimeoutReport, LintError> {
        if opts.runs == 0 {
            opts.runs = DEFAULT_TIMEOUT_HISTORY_RUNS;
        }
        if opts.buffer == 0.0 {
            opts.buffer = DEFAULT_TIMEOUT_BUFFER;
        }
        if opts.runs < 1 || opts.runs > MAX_WORKFLOW_RUNS {
            return Err(LintError::usage(format!("--timeout-history-runs must be between 1 and {MAX_WORKFLOW_RUNS}")));
        }
        if opts.buffer < 1.0 || opts.buffer.is_nan() || opts.buffer.is_infinite() {
            return Err(LintError::usage("--timeout-buffer must be a number of at least 1"));
        }
        let (files, mut project) = if files.is_empty() {
            let (f, p) = self.repository_files(self.cwd())?;
            (f, Some(p))
        } else {
            (files.to_vec(), project)
        };
        if project.is_none()
            && let Some(first) = files.first()
        {
            project = self.project_at(first)?;
        }
        let Some(project) = project else {
            return Err(LintError::new(
                "--suggest-timeouts needs a repository to tell which one GitHub is asked about".to_string(),
            ));
        };
        let repo = jactionlint_rules::support::github::repository_of(Some(project.root_dir()));
        if repo.is_empty() {
            return Err(LintError::new("--suggest-timeouts could not tell the GitHub repository: set GITHUB_REPOSITORY, or give the clone a remote \"origin\" on github.com".to_string()));
        }
        let (owner, name) = repo.split_once('/').unwrap_or((&repo, ""));
        let sess = self.online_session(&self.config_for(Some(&project))).map_err(LintError::new)?;
        let Some(sess) = sess else {
            return Err(LintError::usage("--suggest-timeouts needs the online checks, which are turned off"));
        };
        if !sess.client().supports(Capability::Runs) {
            return Err(LintError::new(jactionlint_github::GhError::sentinel(Sentinel::NoRunsLookup).to_string()));
        }

        let mut rep = TimeoutReport {
            version: TIMEOUT_REPORT_VERSION,
            repository: repo.clone(),
            runs: opts.runs,
            buffer: opts.buffer,
            min_samples: MIN_TIMEOUT_SAMPLES,
            ..Default::default()
        };
        let root = abs_path(project.root_dir());
        for f in &files {
            if self.is_dependabot_file(f) || self.is_actions_lock_file(f) || self.is_action_file(f) {
                continue;
            }
            let abs = self.abs_file_path(f);
            let src = gopath::read_file(&abs).map_err(|(_, msg)| LintError::new(msg))?;
            let rel = match gopath::rel(&root, &abs) {
                Some(r) if !r.starts_with("..") => r,
                _ => f.clone(),
            };
            let base = abs.rsplit(std::path::MAIN_SEPARATOR).next().unwrap_or(&abs).to_string();
            rep.workflows.push(timeout_workflow(&sess, owner, name, &rel.replace('\\', "/"), &base, &src, opts));
        }
        rep.workflows.sort_by(|a, b| a.path.cmp(&b.path));
        rep.skipped_lookups = sess.skipped_lookups();
        rep.complete = rep.skipped_lookups == 0;
        rep.largest_suggested_minutes =
            rep.workflows.iter().flat_map(|w| w.jobs.iter()).map(|j| j.suggested_minutes).max().unwrap_or(0).max(0);
        Ok(rep)
    }
}

/// `timeoutWorkflow`.
fn timeout_workflow(
    sess: &OnlineSession,
    owner: &str,
    repo: &str,
    path: &str,
    file: &str,
    src: &[u8],
    opts: TimeoutOptions,
) -> TimeoutWorkflow {
    let mut wf = TimeoutWorkflow { path: path.to_string(), ..Default::default() };
    let (w, _) = jactionlint_workflow::parse::parse(&String::from_utf8_lossy(src));
    let Some(w) = w else {
        wf.error = "the file is not valid YAML".to_string();
        return wf;
    };
    let mut specs = Vec::new();
    for (id, j) in w.jobs.iter().flatten() {
        let mut sp = TimeoutJobSpec::new(id, j);
        sp.job.line = j.pos.line;
        if sp.reusable {
            sp.job.kind = "reusable-workflow";
        } else if sp.matrix {
            sp.job.kind = "matrix";
        }
        if let Some(t) = &j.timeout_minutes {
            if t.expression.is_some() {
                sp.job.declared_dynamic = true;
            } else {
                sp.job.declared_minutes = Some(t.value);
            }
        }
        specs.push(sp);
    }
    specs.sort_by(|a, b| a.job.line.cmp(&b.job.line).then_with(|| a.job.id.cmp(&b.job.id)));

    let jobs_of = |wf: &mut TimeoutWorkflow, specs: &[TimeoutJobSpec]| {
        wf.jobs = specs.iter().map(|s| s.job.clone()).collect();
    };
    if !valid_workflow_file(file) {
        wf.error = "the file name cannot be put in the request to GitHub".to_string();
        jobs_of(&mut wf, &specs);
        return wf;
    }
    let runs = match sess.workflow_runs(owner, repo, file, opts.runs) {
        Ok(r) => r,
        Err(e) => {
            wf.error = if e.is(Sentinel::NotFound) {
                "GitHub has no runs for this file: it was never pushed, or the token cannot read the runs of the repository"
                    .to_string()
            } else {
                format!("the runs could not be read: {e}")
            };
            jobs_of(&mut wf, &specs);
            return wf;
        }
    };
    wf.runs = runs.len();
    if runs.is_empty() {
        wf.error = "no successful run on record".to_string();
    }
    for (i, r) in runs.iter().enumerate() {
        let d = date_of(r.created_at);
        if i == 0 || d > wf.newest {
            wf.newest = d.clone();
        }
        if i == 0 || d < wf.oldest {
            wf.oldest = d;
        }
    }

    // The jobs of each run, a few requests at a time
    let jobs: Mutex<Vec<Option<Arc<GitHubRunJobs>>>> = Mutex::new(vec![None; runs.len()]);
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..6.min(runs.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(r) = runs.get(i) else { break };
                    if let Ok(j) = sess.run_jobs(owner, repo, r.id) {
                        jobs.lock().unwrap()[i] = Some(j);
                    }
                }
            });
        }
    });

    let mut unmatched: BTreeMap<String, usize> = BTreeMap::new();
    for rj in jobs.into_inner().unwrap().into_iter().flatten() {
        if rj.truncated {
            wf.truncated_runs += 1;
        }
        for j in &rj.jobs {
            let (Some(start), Some(end)) = (j.started_at, j.completed_at) else { continue };
            if j.conclusion != "success" || end < start {
                continue;
            }
            let hits: Vec<usize> = (0..specs.len()).filter(|&k| specs[k].matches(&j.name)).collect();
            if hits.len() != 1 {
                *unmatched.entry(j.name.clone()).or_default() += 1; // no job, or several that the name fits
                continue;
            }
            let hit = &mut specs[hits[0]];
            hit.legs.insert(j.name.clone());
            hit.durations.push(end.duration_since(start).unwrap_or_default().as_secs_f64());
        }
    }
    for sp in &mut specs {
        sp.finish(opts);
    }
    jobs_of(&mut wf, &specs);
    wf.unmatched = unmatched.into_iter().map(|(name, samples)| TimeoutUnmatched { name, samples }).collect();
    wf.unmatched.sort_by(|a, b| b.samples.cmp(&a.samples).then_with(|| a.name.cmp(&b.name)));
    wf
}

impl TimeoutReport {
    /// The report as the JSON of v2, in the order of the fields of its structs.
    fn to_json(&self) -> Json {
        let workflows = self.workflows.iter().map(|w| {
            let unmatched: Vec<Json> = w
                .unmatched
                .iter()
                .map(|u| Object::new().field("name", u.name.as_str()).field("samples", u.samples as i64).build())
                .collect();
            let jobs: Vec<Json> = w
                .jobs
                .iter()
                .map(|j| {
                    Object::new()
                        .field("id", j.id.as_str())
                        .field_unless(j.line == 0, "line", j.line as i64)
                        .field("kind", j.kind)
                        .field_opt("declared_minutes", j.declared_minutes.map(Json::Float))
                        .field_unless(!j.declared_dynamic, "declared_dynamic", true)
                        .field("legs", j.legs as i64)
                        .field("samples", j.samples as i64)
                        .field_opt("min_minutes", j.min_minutes.map(Json::Float))
                        .field_opt("median_minutes", j.median_minutes.map(Json::Float))
                        .field_opt("max_minutes", j.max_minutes.map(Json::Float))
                        .field_unless(j.suggested_minutes == 0, "suggested_minutes", j.suggested_minutes)
                        .field_unless(j.note.is_empty(), "note", j.note.as_str())
                        .build()
                })
                .collect();
            Object::new()
                .field("path", w.path.as_str())
                .field("runs", w.runs as i64)
                .field_unless(w.oldest.is_empty(), "oldest", w.oldest.as_str())
                .field_unless(w.newest.is_empty(), "newest", w.newest.as_str())
                .field_unless(w.error.is_empty(), "error", w.error.as_str())
                .field_unless(w.truncated_runs == 0, "truncated_runs", w.truncated_runs as i64)
                .field_unless(unmatched.is_empty(), "unmatched", Json::Array(unmatched))
                .field("jobs", Json::Array(jobs))
                .build()
        });
        Object::new()
            .field("version", self.version)
            .field("repository", self.repository.as_str())
            .field("runs_per_workflow", self.runs as i64)
            .field("buffer", Json::Float(self.buffer))
            .field("min_samples", self.min_samples as i64)
            .field("complete", self.complete)
            .field("skipped_lookups", self.skipped_lookups as i64)
            .field_unless(
                self.largest_suggested_minutes == 0,
                "largest_suggested_minutes",
                self.largest_suggested_minutes,
            )
            .field("workflows", Json::Array(workflows.collect()))
            .build()
    }

    /// `JSON`: the report as indented JSON with a final newline.
    pub fn json(&self) -> String {
        encode(&self.to_json(), Encoding { escape_html: true, indent: true })
    }

    /// `WriteText`: the report for a person.
    pub fn text(&self) -> String {
        let mut w = String::new();
        w.push_str(&format!("Durations of the jobs of {}: the latest {} successful runs of each workflow, from the start of a job on a runner to its end.\n", self.repository, self.runs));
        w.push_str(&format!(
            "A suggestion is the longest duration on record times {}, rounded up to whole minutes, and needs at least {} samples.\n",
            trim_float(self.buffer),
            self.min_samples
        ));
        for wf in &self.workflows {
            w.push_str(&format!("\n{}", wf.path));
            if wf.runs > 0 {
                w.push_str(&format!(" ({}, {} to {})", count_noun(wf.runs, "run"), wf.oldest, wf.newest));
            }
            w.push('\n');
            if !wf.error.is_empty() {
                w.push_str(&format!("  {}\n", wf.error));
            }
            let mut tw = String::new();
            for j in &wf.jobs {
                let declared = if j.declared_dynamic {
                    "timeout-minutes from an expression".to_string()
                } else if let Some(m) = j.declared_minutes {
                    format!("timeout-minutes: {}", trim_float(m))
                } else {
                    "timeout-minutes not set".to_string()
                };
                let mut kind = j.id.clone();
                if j.kind == "matrix" && j.legs > 0 {
                    kind.push_str(&format!(" (matrix, {})", count_noun(j.legs, "leg")));
                } else if j.kind == "reusable-workflow" {
                    kind.push_str(" (calls a workflow)");
                }
                let stats = match (j.min_minutes, j.median_minutes, j.max_minutes) {
                    (Some(lo), Some(mid), Some(hi)) => format!(
                        "samples {}\tmin {}\tmedian {}\tmax {}",
                        j.samples,
                        trim_float(lo),
                        trim_float(mid),
                        trim_float(hi)
                    ),
                    _ => "samples 0\t\t\t".to_string(),
                };
                let sug =
                    if j.suggested_minutes > 0 { format!("suggested {}", j.suggested_minutes) } else { j.note.clone() };
                tw.push_str(&format!("  {kind}\t{declared}\t{stats}\t{sug}\n"));
            }
            w.push_str(&tabwrite(&tw, 2));
            if wf.truncated_runs > 0 {
                w.push_str(&format!(
                    "  {} run(s) have more than 100 jobs: the first 100 were read\n",
                    wf.truncated_runs
                ));
            }
            for (i, u) in wf.unmatched.iter().enumerate() {
                if i == 5 {
                    w.push_str(&format!(
                        "  and {} more names of jobs that match no job of the file\n",
                        wf.unmatched.len() - 5
                    ));
                    break;
                }
                w.push_str(&format!("  not matched to a job of the file: {} ({} samples; a job that was renamed since, or a name the report cannot parse)\n", go_quote(&u.name), u.samples));
            }
        }
        w.push('\n');
        if self.largest_suggested_minutes > 0 {
            w.push_str(&format!("The largest suggestion is {} minutes: a single default-minutes of the rule missing-timeout has to be at least this long not to cancel the slowest job on record.\n", self.largest_suggested_minutes));
        }
        if !self.complete {
            w.push_str(&format!("Incomplete: {} lookup(s) failed (a rate limit, a token that cannot read the runs, or a timeout), so the numbers are from what could be read.\n", self.skipped_lookups));
        }
        w.push_str("Read this before using a number: it is what happened in the runs on record, not a bound on the next one. A job can be slower on a busy runner, with a cold cache, or after a change that\n");
        w.push_str("the runs on record predate. Runs that failed or were cancelled are left out, a matrix is one job whose legs share the timeout, and a job is matched to the file by its name, so a job that\n");
        w.push_str("was renamed is not. jactionlint writes none of these numbers: set timeout-minutes by hand, or default-minutes of missing-timeout, after you have looked at them.\n");
        w
    }
}

/// Go's text/tabwriter with a minimum width and a tab width of 0, the padding and ' ' as the pad character, and no
/// flags: a cell ends with a tab, and the cells of a column of consecutive lines are padded to the widest of them.
/// The text after the last tab of a line is not part of a column.
pub(crate) fn tabwrite(text: &str, padding: usize) -> String {
    let mut lines: Vec<Vec<&str>> = text.split('\n').map(|l| l.split('\t').collect()).collect();
    // Go buffers the empty line after the last newline and writes it without a newline: nothing
    if lines.last().is_some_and(|l| l.len() == 1 && l[0].is_empty()) {
        lines.pop();
    }
    let width = |s: &str| s.chars().count();
    let mut out = String::new();
    let mut widths = Vec::new();
    format_block(&lines, 0, lines.len(), &mut widths, padding, &width, &mut out);
    if !text.is_empty() && !text.ends_with('\n') {
        // The last line has no newline
        out.pop();
    }
    out
}

fn format_block(
    lines: &[Vec<&str>],
    mut line0: usize,
    line1: usize,
    widths: &mut Vec<usize>,
    padding: usize,
    width: &dyn Fn(&str) -> usize,
    out: &mut String,
) {
    let column = widths.len();
    let mut this = line0;
    while this < line1 {
        if column + 1 >= lines[this].len() {
            this += 1;
            continue;
        }
        // The cell exists in this column: the lines before the block are written
        write_lines(lines, line0, this, widths, width, out);
        line0 = this;
        let mut w = 0;
        while this < line1 && column + 1 < lines[this].len() {
            w = w.max(width(lines[this][column]) + padding);
            this += 1;
        }
        widths.push(w);
        format_block(lines, line0, this, widths, padding, width, out);
        widths.pop();
        line0 = this;
    }
    write_lines(lines, line0, line1, widths, width, out);
}

fn write_lines(
    lines: &[Vec<&str>],
    line0: usize,
    line1: usize,
    widths: &[usize],
    width: &dyn Fn(&str) -> usize,
    out: &mut String,
) {
    for line in &lines[line0..line1] {
        for (j, c) in line.iter().enumerate() {
            out.push_str(c);
            if j < widths.len() && j + 1 < line.len() {
                out.push_str(&" ".repeat(widths[j].saturating_sub(width(c))));
            }
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabwriter_pads_the_columns_of_a_block() {
        let got = tabwrite("  a\tbb\tc\n  long\tb\tc\n", 2);
        assert_eq!(got, "  a     bb  c\n  long  b   c\n");
        // A row with empty cells
        let got = tabwrite("  a\tx\tsamples 0\t\t\t\tnote\n  b\ty\tsamples 1\tmin 1\tmedian 1\tmax 1\tsug\n", 2);
        assert_eq!(
            got,
            "  a  x  samples 0                          note\n  b  y  samples 1  min 1  median 1  max 1  sug\n"
        );
    }

    #[test]
    fn job_specs_match_the_names_of_the_runs() {
        let src = "on: push\njobs:\n  a:\n    runs-on: x\n    steps: [{run: x}]\n  m:\n    runs-on: x\n    strategy: {matrix: {os: [a]}}\n    steps: [{run: x}]\n  named:\n    name: Build it\n    runs-on: x\n    steps: [{run: x}]\n  dyn:\n    name: Build ${{ matrix.os }} (${{ matrix.v }})\n    runs-on: x\n    strategy: {matrix: {os: [a], v: [1]}}\n    steps: [{run: x}]\n  nm:\n    name: Run\n    runs-on: x\n    strategy: {matrix: {os: [a]}}\n    steps: [{run: x}]\n  call:\n    uses: ./.github/workflows/c.yaml\n";
        let (w, _) = jactionlint_workflow::parse::parse(src);
        let w = w.unwrap();
        let specs: BTreeMap<String, TimeoutJobSpec> =
            w.jobs.iter().flatten().map(|(id, j)| (id.clone(), TimeoutJobSpec::new(id, j))).collect();
        for (job, name, want) in [
            ("a", "a", true),
            ("a", "a (x)", false),
            ("m", "m", true),
            ("m", "m (a, 1)", true),
            ("m", "m2 (a)", false),
            ("named", "Build it", true),
            ("named", "named", false),
            ("named", "Build it (x)", false),
            ("nm", "Run (ubuntu-latest)", true),
            ("nm", "Run", true),
            ("nm", "Running (a)", false),
            ("dyn", "Build linux (3.11) (x)", true),
            ("dyn", "Build linux (3.11)", true),
            ("dyn", "Build ", false),
            ("call", "call / inner job", true),
            ("call", "call", true),
            ("call", "caller / x", false),
        ] {
            assert_eq!(specs[job].matches(name), want, "job {job} matches {name:?}");
        }
    }

    #[test]
    fn a_name_that_is_only_an_expression_matches_nothing() {
        let src = "on: push\njobs:\n  os:\n    name: ${{ matrix.os }}\n    runs-on: x\n    strategy: {matrix: {os: [a]}}\n    steps: [{run: x}]\n  both:\n    name: \"${{ matrix.a }}${{ matrix.b }}\"\n    runs-on: x\n    steps: [{run: x}]\n";
        let (w, _) = jactionlint_workflow::parse::parse(src);
        for (id, j) in w.unwrap().jobs.iter().flatten() {
            let sp = TimeoutJobSpec::new(id, j);
            for name in ["ubuntu-latest", "build", id.as_str(), "os (a)"] {
                assert!(!sp.matches(name), "job {id} matches {name:?} by an expression alone");
            }
        }
    }

    #[test]
    fn floats_as_v2_writes_them() {
        assert_eq!(trim_float(2.0), "2");
        assert_eq!(trim_float(1.5), "1.5");
        assert_eq!(trim_float(3.33), "3.3");
        assert_eq!(tenths(200.0), 3.3);
    }
}
