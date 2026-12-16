//! update.go and update_relock.go: `jactionlint update`. It reads the `uses:` values of the workflows and composite
//! actions, finds the latest release of each external action or reusable workflow that the update policy allows, and
//! reports, previews or writes the new references. It never changes anything unless [`UpdateMode::Apply`] is asked
//! for. The tag patterns of the policy (update_glob.go) are `jactionlint_config::update::TagPattern`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jactionlint_config::gopath;
use jactionlint_config::goregex::GoRegexp;
use jactionlint_config::update::{MAX_COOLDOWN_DAYS, TagPattern, UpdateConfig};
use jactionlint_core::gofmt::{go_atoi, go_equal_fold, go_quote};
use jactionlint_core::{Error, Severity, TextEdit};
use jactionlint_github::names::{valid_git_ref_name, valid_github_owner, valid_github_repo};
use jactionlint_github::session::{TagIndex, short_sha};
use jactionlint_github::version::{AdvisoryVersion, parse_advisory_version};
use jactionlint_github::{GhError, OnlineSession, Sentinel};
use jactionlint_rules::support::pin_version::{has_v_prefix, specific_version_tag};
use jactionlint_rules::support::popular::comment_version_at;
use jactionlint_rules::support::scan::{UsesValueOnLine, line_starts, scan_uses_value};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef, is_semver_tag};
use jactionlint_yaml::{Kind, Node, NodeRef, Style};

use super::pin::pin_comment_version;
use super::{LintError, Linter, workflow_dir_error};
use crate::format::FileResult;
use crate::format::summary::count_noun;
use crate::project::Project;

/// `actionsLockPath`.
const ACTIONS_LOCK_PATH: &str = ".github/workflows/actions.lock";

/// `UpdateMode`: what `jactionlint update` does with the updates it finds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateMode {
    /// `UpdateReport`: lists the updates and changes nothing.
    #[default]
    Report,
    /// `UpdateCheck`: lists them like `Report`. The command exits with status 1 when a reference violates the policy.
    Check,
    /// `UpdateDiff`: prints the changes as a unified diff and writes nothing.
    Diff,
    /// `UpdateApply`: writes the changes.
    Apply,
}

/// `UpdateAvailableID`: a reference that has a newer eligible release, or that the policy wants pinned.
pub const UPDATE_AVAILABLE_ID: &str = "update-available";
/// `UpdateUnverifiedID`: a reference whose version could not be verified or whose update could not be looked up.
pub const UPDATE_UNVERIFIED_ID: &str = "update-unverified";
/// `UpdatePolicyID`: a reference that violates the update policy and for which no eligible replacement exists.
pub const UPDATE_POLICY_ID: &str = "update-policy";
/// `UpdateHeldID`: a newer release that exists but that the policy does not allow yet. It is informational.
pub const UPDATE_HELD_ID: &str = "update-held";

/// What runs `gh actions-lock --relock` in a repository root (the hook of the tests).
pub type RelockFn = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// `UpdateOptions`: the options of [`Linter::update`]. A `None` or empty field leaves the setting of the "update"
/// mapping of the config file, which is what the command line options override.
#[derive(Default)]
pub struct UpdateOptions {
    pub mode: UpdateMode,
    /// Overrides "cooldown-days": the age in days a release must have. 0 turns the cooldown off.
    pub min_age: Option<i64>,
    /// Overrides "freeze".
    pub freeze: Option<bool>,
    /// Pins the referenced release to its commit without upgrading it. It implies `freeze`.
    pub pin_only: bool,
    /// Regular expressions: a reference whose ref (a branch name) matches one is converted to the latest eligible
    /// release.
    pub branch_to_tag: Vec<String>,
    /// Override "include-tags" and "exclude-tags" when `Some`.
    pub include_tags: Option<Vec<String>>,
    pub exclude_tags: Option<Vec<String>>,
    /// Regular expressions matched against "owner/repo[/subpath]". An action is updated only when it matches one of
    /// the includes (if any) and none of the excludes.
    pub include_actions: Vec<String>,
    pub exclude_actions: Vec<String>,
    /// "REGEX=ignore" or "REGEX=cooldown:DAYS". The first rule whose regular expression matches the value of `uses:`
    /// followed by its comment ("actions/checkout@v4 # v4.1.0") applies.
    pub action_rules: Vec<String>,
    /// The clock, for tests.
    pub now: Option<SystemTime>,
    /// Runs `gh actions-lock --relock` in a repository root, for tests. `None` runs gh.
    pub relock: Option<RelockFn>,
}

/// `UpdateResult`: what [`Linter::update`] did.
#[derive(Clone, Debug, Default)]
pub struct UpdateResult {
    /// The number of references that have an update (or a pin) to apply.
    pub updates: usize,
    /// The number of references that violate the policy, or whose version could not be verified.
    pub violations: usize,
    /// The files that were changed (or would be changed).
    pub files: Vec<String>,
    /// The changes as a unified diff.
    pub diff: String,
    /// The findings, which were printed.
    pub errors: Vec<Error>,
}

/// `updateAction`.
#[derive(Clone, Debug)]
enum ActionRule {
    Ignore(GoRegexp),
    Cooldown(GoRegexp, i64),
}

/// `updatePolicy`: the effective update settings for one file.
#[derive(Debug, Default)]
struct UpdatePolicy {
    cooldown_days: i64,
    freeze: bool,
    pin_only: bool,
    include: Vec<TagPattern>,
    exclude: Vec<TagPattern>,
    exclude_pre: bool,
    require_immut: bool,
    branch_to_tag: Vec<GoRegexp>,
    include_actions: Vec<GoRegexp>,
    exclude_actions: Vec<GoRegexp>,
    rules: Vec<ActionRule>,
}

/// `compileRegexps`.
fn compile_regexps(what: &str, input: &[String]) -> Result<Vec<GoRegexp>, LintError> {
    input
        .iter()
        .map(|s| {
            GoRegexp::compile(s)
                .map_err(|e| LintError::usage(format!("invalid regular expression {} for {what}: {e}", go_quote(s))))
        })
        .collect()
}

/// `compileTagPatterns`.
fn compile_tag_patterns(what: &str, input: &[String]) -> Result<Vec<TagPattern>, LintError> {
    input
        .iter()
        .map(|s| {
            TagPattern::compile(s)
                .map_err(|e| LintError::usage(format!("invalid pattern {} for {what}: {e}", go_quote(s))))
        })
        .collect()
}

/// `cutLast`.
fn cut_last<'a>(s: &'a str, sep: &str) -> Option<(&'a str, &'a str)> {
    s.rfind(sep).map(|i| (&s[..i], &s[i + sep.len()..]))
}

fn any_match(res: &[GoRegexp], s: &str) -> bool {
    res.iter().any(|r| r.is_match(s))
}

impl UpdatePolicy {
    /// `newUpdatePolicy`: merges the config file and the options, the options winning.
    fn new(cfg: &UpdateConfig, o: &UpdateOptions) -> Result<UpdatePolicy, LintError> {
        let mut p = UpdatePolicy::default();
        if let Some(d) = cfg.cooldown_days {
            p.cooldown_days = d;
        }
        if let Some(d) = o.min_age {
            p.cooldown_days = d;
        }
        if let Some(f) = cfg.freeze {
            p.freeze = f;
        }
        if let Some(f) = o.freeze {
            p.freeze = f;
        }
        if o.pin_only {
            p.freeze = true;
            p.pin_only = true;
        }
        if let Some(b) = cfg.exclude_prereleases {
            p.exclude_pre = b;
        }
        if let Some(b) = cfg.require_immutable_releases {
            p.require_immut = b;
        }
        for r in &o.action_rules {
            if let Some((_, a)) = cut_last(r, "=")
                && let Some(n) = a.strip_prefix("cooldown:")
                && let Ok(n) = go_atoi(n)
                && n > MAX_COOLDOWN_DAYS
            {
                return Err(LintError::usage(format!(
                    "invalid --action-rule {}: the cooldown is at most {MAX_COOLDOWN_DAYS} days",
                    go_quote(r)
                )));
            }
        }
        if p.cooldown_days > MAX_COOLDOWN_DAYS {
            return Err(LintError::usage(format!(
                "the cooldown of {} days is more than the {MAX_COOLDOWN_DAYS} days that can be compared",
                p.cooldown_days
            )));
        }
        let inc = o.include_tags.clone().or_else(|| cfg.include_tags.clone()).unwrap_or_default();
        let exc = o.exclude_tags.clone().or_else(|| cfg.exclude_tags.clone()).unwrap_or_default();
        p.include = compile_tag_patterns("--include-tag", &inc)?;
        p.exclude = compile_tag_patterns("--exclude-tag", &exc)?;
        p.branch_to_tag = compile_regexps("--branch-to-tag", &o.branch_to_tag)?;
        p.include_actions = compile_regexps("--include-action", &o.include_actions)?;
        p.exclude_actions = compile_regexps("--exclude-action", &o.exclude_actions)?;
        for r in &o.action_rules {
            let Some((pat, act)) = cut_last(r, "=") else {
                return Err(LintError::usage(format!(
                    "invalid --action-rule {}: write REGEX=ignore or REGEX=cooldown:DAYS",
                    go_quote(r)
                )));
            };
            let re = GoRegexp::compile(pat).map_err(|e| {
                LintError::usage(format!("invalid regular expression in --action-rule {}: {e}", go_quote(r)))
            })?;
            let rule = if act == "ignore" {
                ActionRule::Ignore(re)
            } else if let Some(n) = act.strip_prefix("cooldown:") {
                match go_atoi(n) {
                    Ok(n) if n >= 0 => ActionRule::Cooldown(re, n),
                    _ => {
                        return Err(LintError::usage(format!(
                            "invalid --action-rule {}: the cooldown is a number of days, 0 or more",
                            go_quote(r)
                        )));
                    }
                }
            } else {
                return Err(LintError::usage(format!(
                    "invalid --action-rule {}: the action is ignore or cooldown:DAYS",
                    go_quote(r)
                )));
            };
            p.rules.push(rule);
        }
        Ok(p)
    }

    /// `tagAllowed`.
    fn tag_allowed(&self, tag: &str) -> bool {
        if self.exclude.iter().any(|e| e.matches(tag)) {
            return false;
        }
        self.include.is_empty() || self.include.iter().any(|i| i.matches(tag))
    }
}

/// `updateSite`: a `uses:` value in a file.
struct UpdateSite<'a> {
    line: usize,
    col: usize,
    line_start: usize,
    /// The value on its line; `None` for a reference that cannot be edited in place (`unscanned`: a block scalar, a
    /// value over several lines or with escapes).
    v: Option<UsesValueOnLine<'a>>,
    /// The value.
    spec: String,
    r: UsesRef,
    /// The text after the "#" that follows the value, and the byte offset of that text in the file.
    comment: String,
    comment_at: usize,
    /// The value is an alias of a value which is not a `uses:` (see [`find_update_sites`]).
    alias: bool,
}

/// `updateOutcome`.
struct Outcome {
    id: &'static str,
    level: Severity,
    msg: String,
    edit: Option<Vec<TextEdit>>,
}

impl Outcome {
    fn unverified(msg: String) -> Outcome {
        Outcome { id: UPDATE_UNVERIFIED_ID, level: Severity::Warn, msg, edit: None }
    }
}

/// `maxUpdateCandidates`: how many releases of one action are looked at for one reference. Each costs requests.
const MAX_UPDATE_CANDIDATES: usize = 30;

/// Why an update cannot be decided: a reason worded for the user (`updateReasonError`), or a failed lookup.
enum PlanError {
    Reason(String),
    Gh(GhError),
}

impl From<GhError> for PlanError {
    fn from(e: GhError) -> PlanError {
        PlanError::Gh(e)
    }
}

/// `updateReason`.
fn update_reason(err: &PlanError) -> String {
    match err {
        PlanError::Reason(m) => m.clone(),
        PlanError::Gh(e) => format!("could not be looked up on GitHub: {}", e.text()),
    }
}

/// `selection`: the release the update chose.
#[derive(Clone)]
struct Selection {
    tag: String,
    sha: String,
    ver: AdvisoryVersion,
}

/// `updater`: what the analysis of the references of one file needs.
struct Updater<'a> {
    sess: &'a OnlineSession,
    pol: &'a UpdatePolicy,
    now: SystemTime,
    locked: bool,
}

impl Linter {
    /// `Update`: checks the external actions and reusable workflows of the files (the repository when there are none),
    /// reports the updates and, with [`UpdateMode::Apply`], writes them. The online checks must be on: the releases
    /// come from GitHub.
    pub fn update(&self, paths: &[String], uo: UpdateOptions) -> Result<UpdateResult, LintError> {
        let now = uo.now.unwrap_or_else(SystemTime::now);
        let mut proj: Option<Arc<Project>> = None;
        let mut files = paths.to_vec();
        if files.is_empty() {
            let (f, p) = self.update_repository_files(&self.cwd)?;
            files = f;
            proj = Some(p);
        }
        let files = dedupe_files(&files);

        struct FileWork {
            src: Vec<u8>,
            /// The edits of the findings, by their line and column (one finding per `uses:`).
            edits: HashMap<(usize, usize), Vec<TextEdit>>,
        }
        let mut results: Vec<FileResult> = Vec::new();
        let mut work: Vec<FileWork> = Vec::new();
        let mut roots: Vec<String> = Vec::new();
        if let Some(p) = &proj {
            roots.push(p.root_dir().to_string());
        }
        for file in &files {
            let src = gopath::read_file(file)
                .map_err(|(_, msg)| LintError::new(format!("could not read {}: {msg}", go_quote(file))))?;
            let p = match &proj {
                Some(p) => Some(p.clone()),
                None => self.project_at(file)?,
            };
            if let Some(p) = &p {
                roots.push(p.root_dir().to_string());
            }
            let cfg = self.config_for(p.as_ref());
            let ucfg = cfg.as_ref().map(|c| c.update.clone()).unwrap_or_default();
            let pol = UpdatePolicy::new(&ucfg, &uo)?;
            let Some(sess) = self.online_session(&cfg).map_err(LintError::new)? else {
                return Err(LintError::usage(
                    "update reads the releases from GitHub, so the online checks must be on (do not pass --no-online)",
                ));
            };
            let locked = p.as_ref().is_some_and(|p| self.lock_lists_workflow(Some(p), file));
            let u = Updater { sess: &sess, pol: &pol, now, locked };
            let sites = find_update_sites(&src).map_err(|e| LintError::new(format!("{file}: {e}")))?;
            let mut errs = Vec::new();
            let mut edits = HashMap::new();
            for s in &sites {
                let Some(out) = u.analyze(s) else { continue };
                let e = Error {
                    message: out.msg,
                    filepath: file.clone(),
                    line: s.line,
                    column: s.col,
                    end_line: s.line,
                    end_column: s.col + s.spec.chars().count(),
                    kind: out.id.to_string(),
                    id: out.id.to_string(),
                    severity: out.level,
                    ..Default::default()
                };
                if let Some(ed) = out.edit {
                    edits.insert((s.line, s.col), ed);
                }
                errs.push(e);
            }
            results.push(FileResult {
                file: file.clone(),
                path: file.clone(),
                src: src.clone(),
                errs,
                ..Default::default()
            });
            work.push(FileWork { src, edits });
        }

        let results = self.filter_changed(results);
        // an unusable --changed-since must not widen what is updated
        self.changed_error()?;

        let mut res = UpdateResult::default();
        let mut diff = String::new();
        for (r, fw) in results.iter().zip(&work) {
            let mut edits = Vec::new();
            for e in &r.errs {
                match e.id.as_str() {
                    UPDATE_AVAILABLE_ID => res.updates += 1,
                    UPDATE_UNVERIFIED_ID | UPDATE_POLICY_ID => res.violations += 1,
                    _ => {}
                }
                if let Some(ed) = fw.edits.get(&(e.line, e.column)) {
                    edits.extend(ed.iter().cloned());
                }
            }
            if edits.is_empty() {
                continue;
            }
            let next = apply_update_edits(&fw.src, &edits).map_err(|e| LintError::new(format!("{}: {e}", r.file)))?;
            if let Err(e) = jactionlint_fix::verify::parse_yaml_first(&next) {
                return Err(LintError::new(format!(
                    "{}: the update would produce invalid YAML, nothing was written: {}",
                    r.file,
                    jactionlint_fix::verify::yaml_error_text(&e)
                )));
            }
            let name = r.path.replace(std::path::MAIN_SEPARATOR, "/");
            diff.push_str(&jactionlint_fix::unified_diff(&format!("a/{name}"), &format!("b/{name}"), &fw.src, &next));
            res.files.push(r.file.clone());
            if uo.mode == UpdateMode::Apply {
                jactionlint_fix::write::write_file_unchanged(&r.file, &fw.src, &next).map_err(LintError::new)?;
            }
        }
        res.diff = diff;
        for r in &results {
            res.errors.extend(r.errs.iter().cloned());
        }

        let mut out = self.out.clone();
        if uo.mode == UpdateMode::Diff {
            self.out.write_str(&res.diff);
            out = self.log_out.clone(); // stdout has the diff
        }
        // --min-severity hides findings from the output only: the edits and the counts above include them
        let shown: Vec<FileResult> = results
            .iter()
            .map(|r| FileResult {
                errs: r.errs.iter().filter(|e| e.severity >= self.min_severity).cloned().collect(),
                ..r.clone()
            })
            .collect();
        self.printer.print(&mut out, &shown, &self.run_info()).map_err(|e| LintError::new(e.0))?;
        self.report_changed_note();
        self.print_update_summary(&res, uo.mode);
        if uo.mode == UpdateMode::Apply {
            self.relock(&roots, &uo)?;
        }
        Ok(res)
    }

    /// `printUpdateSummary`.
    fn print_update_summary(&self, res: &UpdateResult, mode: UpdateMode) {
        let w = &self.log_out;
        if res.updates == 0 && res.violations == 0 {
            w.write_str("All references are up to date\n");
        } else if mode == UpdateMode::Apply {
            w.write_str(&format!(
                "Updated {} in {}\n",
                count_noun(res.updates, "reference"),
                count_noun(res.files.len(), "file")
            ));
        } else if mode == UpdateMode::Diff {
            w.write_str(&format!(
                "Would update {} in {}\n",
                count_noun(res.updates, "reference"),
                count_noun(res.files.len(), "file")
            ));
        } else if res.updates > 0 {
            w.write_str(&format!(
                "{} can be updated; run jactionlint update --diff to preview and --apply to write\n",
                count_noun(res.updates, "reference")
            ));
        }
        if res.violations > 0 {
            w.write_str(&format!(
                "{} violate the update policy or could not be verified\n",
                count_noun(res.violations, "reference")
            ));
        }
    }

    /// `updateRepositoryFiles`: the workflows and composite actions of the project.
    fn update_repository_files(&self, dir: &str) -> Result<(Vec<String>, Arc<Project>), LintError> {
        let Some(p) = self.project_at(dir)? else {
            return Err(LintError::new(format!(
                "no project was found in any parent directories of {}. check workflows directory is put correctly in your Git repository",
                go_quote(dir)
            )));
        };
        self.log(&format!("Detected project: {}", p.root_dir()));
        let mut files = match jactionlint_workflow::graph::project_workflow_files(&p.workflows_dir()) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(LintError::new(workflow_dir_error(&p.workflows_dir(), &e))),
        };
        let graph = self.call_graph_of(&p);
        files.extend(graph.get().map(|g| g.action_paths()).unwrap_or_default());
        if files.is_empty() {
            return Err(LintError::new(format!("no workflow or action file was found in {}", go_quote(p.root_dir()))));
        }
        Ok((files, p))
    }

    /// `relock`: runs the relock in every root that has a lock file. It runs even when no reference changed.
    fn relock(&self, roots: &[String], uo: &UpdateOptions) -> Result<(), LintError> {
        let locked = relock_roots(roots).map_err(LintError::new)?;
        let mut errs = Vec::new();
        for r in &locked {
            self.log_out.write_str(&format!("Running gh actions-lock --relock in {r}\n"));
            let res = match &uo.relock {
                Some(f) => f(r),
                None => run_gh_actions_lock_relock(r),
            };
            if let Err(e) = res {
                errs.push(format!("{r}: {e}"));
            }
        }
        if errs.is_empty() { Ok(()) } else { Err(LintError::new(errs.join("\n"))) }
    }
}

/// `applyUpdateEdits`.
fn apply_update_edits(src: &[u8], edits: &[TextEdit]) -> Result<Vec<u8>, String> {
    let mut sorted = edits.to_vec();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut out = src.to_vec();
    let mut prev = src.len() + 1;
    for e in &sorted {
        if e.end > prev || e.start > e.end || e.end > out.len() {
            return Err("the edits overlap".to_string());
        }
        out.splice(e.start..e.end, e.new_text.bytes());
        prev = e.start;
    }
    Ok(out)
}

/// The anchored node of each alias of a tree which keeps the aliases as nodes: the node of the last anchor of its name
/// before it, as yaml.v4 links the `Alias` of an alias node.
fn alias_targets(root: &NodeRef) -> HashMap<*const Node, NodeRef> {
    fn walk(n: &NodeRef, anchors: &mut HashMap<String, NodeRef>, out: &mut HashMap<*const Node, NodeRef>) {
        if n.kind == Kind::Alias {
            if let Some(t) = anchors.get(&n.alias) {
                out.insert(Rc::as_ptr(n), t.clone());
            }
            return;
        }
        if !n.anchor.is_empty() {
            anchors.insert(n.anchor.clone(), n.clone());
        }
        for c in &n.content {
            walk(c, anchors, out);
        }
    }
    let mut out = HashMap::new();
    walk(root, &mut HashMap::new(), &mut out);
    out
}

/// Reads the tree of `findUpdateSites` with its aliases resolved: a step, a list of steps or a `uses:` value may be an
/// alias of a node written elsewhere in the file. v2 reads only the nodes as written.
struct Resolver {
    targets: HashMap<*const Node, NodeRef>,
}

impl Resolver {
    /// The node, or the anchored node of an alias.
    fn resolve<'n>(&'n self, n: &'n NodeRef) -> &'n NodeRef {
        if n.kind == Kind::Alias { self.targets.get(&Rc::as_ptr(n)).unwrap_or(n) } else { n }
    }

    /// The value of the key of a mapping (`value` of `findUpdateSites`), as written (an alias stays an alias).
    fn map_value<'n>(&'n self, n: Option<&'n NodeRef>, key: &str) -> Option<&'n NodeRef> {
        let n = self.resolve(n?);
        if n.kind != Kind::Mapping {
            return None;
        }
        n.content.chunks(2).find(|kv| kv.len() == 2 && kv[0].value == key).map(|kv| &kv[1])
    }
}

/// `findUpdateSites`: the `uses:` of the jobs (reusable workflows) and of the steps of jobs and composite actions. A
/// `uses` key anywhere else, such as an input in `with:`, is data and is not touched.
///
/// A value reached twice through aliases (a step shared with `*step`, or `uses: *ref` of the value of another
/// `uses:`) is one site, edited where it is written. A `uses:` whose value is an alias of a value which is not itself
/// a `uses:` (such as an entry of `env:`) cannot be edited without changing the other users of the anchor, so it is a
/// site which is reported as not checked. v2 skips both kinds of aliases.
fn find_update_sites(src: &[u8]) -> Result<Vec<UpdateSite<'_>>, String> {
    let doc = jactionlint_fix::verify::parse_yaml_first(src)
        .map_err(|e| format!("could not parse the YAML: {}", jactionlint_fix::verify::yaml_error_text(&e)))?;
    let rv = Resolver { targets: alias_targets(&doc.root) };
    let mut n: Option<&NodeRef> = Some(&doc.root);
    if doc.root.kind == Kind::Document {
        n = doc.root.content.first();
    }

    // The `uses:` values in the order of the file, each with the alias it was written as
    let mut found: Vec<(NodeRef, Option<NodeRef>)> = Vec::new();
    let mut seen_seqs = HashSet::new();
    let mut add = |v: Option<&NodeRef>| {
        if let Some(v) = v {
            let r = rv.resolve(v);
            found.push((r.clone(), (v.kind == Kind::Alias && r.kind != Kind::Alias).then(|| v.clone())));
        }
    };
    if let Some(jobs) = rv.map_value(n, "jobs").map(|j| rv.resolve(j))
        && jobs.kind == Kind::Mapping
    {
        for job in jobs.content.iter().skip(1).step_by(2) {
            add(rv.map_value(Some(job), "uses"));
            for_steps(&rv, rv.map_value(Some(job), "steps"), &mut seen_seqs, &mut add);
        }
    }
    for_steps(&rv, rv.map_value(rv.map_value(n, "runs"), "steps"), &mut seen_seqs, &mut add);

    let direct: HashSet<*const Node> = found.iter().filter(|(_, a)| a.is_none()).map(|(v, _)| Rc::as_ptr(v)).collect();
    let starts = line_starts(src);
    let mut done = HashSet::new();
    let mut sites = Vec::new();
    for (v, alias) in found {
        if v.kind != Kind::Scalar {
            continue;
        }
        if let Some(a) = alias {
            if direct.contains(&Rc::as_ptr(&v)) || !done.insert((a.line, a.column)) {
                continue; // Edited where the anchor is written
            }
            sites.push(UpdateSite {
                line: a.line,
                col: a.column,
                line_start: 0,
                v: None,
                spec: v.value.clone(),
                r: UsesRef::parse(v.value.trim()),
                comment: String::new(),
                comment_at: 0,
                alias: true,
            });
            continue;
        }
        if v.line < 1 || v.line > starts.len() || !done.insert((v.line, v.column)) {
            continue;
        }
        if let Some(s) = new_update_site(src, starts[v.line - 1], v.line, v.column)
            && s.spec == v.value
            && !matches!(v.style, Style::Literal | Style::Folded)
        {
            sites.push(s);
            continue;
        }
        // Written over several lines, as a block scalar, or with an escape: the reference is real but the line cannot
        // be edited
        sites.push(UpdateSite {
            line: v.line,
            col: v.column,
            line_start: 0,
            v: None,
            spec: v.value.clone(),
            r: UsesRef::parse(v.value.trim()),
            comment: String::new(),
            comment_at: 0,
            alias: false,
        });
    }
    Ok(sites)
}

/// The `uses:` of each step of a sequence, and of the steps of its `parallel:` groups, which v2 does not read. A
/// sequence reached again through an alias is read once.
fn for_steps<'n>(
    rv: &'n Resolver,
    seq: Option<&'n NodeRef>,
    seen: &mut HashSet<*const Node>,
    add: &mut dyn FnMut(Option<&'n NodeRef>),
) {
    let Some(seq) = seq.map(|s| rv.resolve(s)) else { return };
    if seq.kind != Kind::Sequence || !seen.insert(Rc::as_ptr(seq)) {
        return;
    }
    for step in &seq.content {
        add(rv.map_value(Some(step), "uses"));
        for_steps(rv, rv.map_value(Some(step), "parallel"), seen, add);
    }
}

/// `newUpdateSite`.
fn new_update_site(src: &[u8], line_start: usize, line: usize, col: usize) -> Option<UpdateSite<'_>> {
    let v = scan_uses_value(src, line_start, col).ok()?;
    let rest = &v.line[v.token_end..];
    let lead = rest.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
    let trimmed = &rest[lead..];
    let (comment, comment_at) = match trimmed.strip_prefix(b"#") {
        Some(c) => (String::from_utf8_lossy(c).into_owned(), line_start + v.token_end + lead + 1),
        None => (String::new(), 0),
    };
    Some(UpdateSite {
        line,
        col,
        line_start,
        spec: v.spec.clone(),
        r: UsesRef::parse(&v.spec),
        v: Some(v),
        comment,
        comment_at,
        alias: false,
    })
}

/// `tagIn`.
fn tag_in(names: &[String], v: &str) -> bool {
    names.iter().any(|n| n == v)
}

/// `sameLeadingNumbers`: whether `v` starts with the numbers of `prefix`.
fn same_leading_numbers(v: &AdvisoryVersion, prefix: &AdvisoryVersion) -> bool {
    prefix.nums.iter().enumerate().all(|(i, n)| v.nums.get(i) == Some(n))
}

/// `partialIn`: whether the comment names a less specific version ("v4") of one of the tags of the commit ("v4.2.2").
fn partial_in(names: &[String], v: &str) -> bool {
    let Some(cv) = parse_advisory_version(v) else { return false };
    names
        .iter()
        .any(|n| parse_advisory_version(n).is_some_and(|nv| nv.pre.is_empty() && same_leading_numbers(&nv, &cv)))
}

/// `bestStableTag`: the most specific stable version tag of the commit that agrees with the version in the comment.
fn best_stable_tag(names: &[String], comment_ver: &str) -> Option<String> {
    let stable: Vec<&String> = names
        .iter()
        .filter(|n| parse_advisory_version(n).is_some_and(|v| v.pre.is_empty()) && is_semver_tag(n))
        .collect();
    if stable.is_empty() {
        return None;
    }
    let owned: Vec<String> = stable.iter().map(|s| s.to_string()).collect();
    if let Some(t) = specific_version_tag(&owned, comment_ver) {
        return Some(t);
    }
    // Two versions of the same specificity, or a comment that is no version: the highest
    let mut best = stable[0];
    let mut bv = parse_advisory_version(best).unwrap_or_default();
    for &n in &stable[1..] {
        let v = parse_advisory_version(n).unwrap_or_default();
        if v.nums.len() > bv.nums.len() || (v.nums.len() == bv.nums.len() && v.compare(&bv) > 0) {
            best = n;
            bv = v;
        }
    }
    Some(best.clone())
}

/// `isMovingAlias`: whether the version is a less specific tag (v4) of a more specific one (v4.2.2) at the same commit,
/// which is how a moving tag looks. Fixed releases at different commits (v1.2 and v1.2.1) are not aliases.
fn is_moving_alias(idx: &TagIndex, sha: &str, v: Option<&AdvisoryVersion>) -> bool {
    let Some(v) = v else { return false };
    idx.tags_of(sha).iter().any(|o| {
        parse_advisory_version(o)
            .is_some_and(|ov| ov.pre.is_empty() && ov.nums.len() > v.nums.len() && same_leading_numbers(&ov, v))
    })
}

/// `commentStillTrue`: whether the version in the comment (v4) is a less specific spelling of the new version (v4.3.0),
/// which is then kept: the comment stays true after the update.
fn comment_still_true(comment: &str, new_ver: &str) -> bool {
    let (Some(cv), Some(nv)) = (parse_advisory_version(comment), parse_advisory_version(new_ver)) else {
        return false;
    };
    if !cv.pre.is_empty() || !nv.pre.is_empty() {
        return false;
    }
    cv.nums.len() <= nv.nums.len() && same_leading_numbers(&nv, &cv) && has_v_prefix(comment) == has_v_prefix(new_ver)
}

/// The nanoseconds from `b` to `a`, saturated like `time.Time.Sub`.
fn sub_nanos(a: SystemTime, b: SystemTime) -> i64 {
    let n = |t: SystemTime| -> i128 {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        }
    };
    (n(a) - n(b)).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

const HOUR_NANOS: i64 = 3_600_000_000_000;
const DAY_NANOS: i64 = 24 * HOUR_NANOS;

/// `Duration.Hours`.
fn duration_hours(d: i64) -> f64 {
    (d / HOUR_NANOS) as f64 + (d % HOUR_NANOS) as f64 / (60.0 * 60.0 * 1e9)
}

/// `ageWords`.
fn age_words(d: i64) -> String {
    let days = (duration_hours(d) / 24.0) as i64;
    if days >= 1 {
        return unit_count(days, "day");
    }
    unit_count(duration_hours(d) as i64, "hour")
}

/// `unitCount`.
fn unit_count(n: i64, unit: &str) -> String {
    if n == 1 { format!("1 {unit}") } else { format!("{n} {unit}s") }
}

impl Updater<'_> {
    /// `analyze`: what the update has to say about the reference, or `None` for a value it does not handle or that is
    /// up to date.
    fn analyze(&self, s: &UpdateSite) -> Option<Outcome> {
        let r = &s.r;
        if r.dynamic || (r.kind != UsesKind::Action && r.kind != UsesKind::ReusableWorkflow) || !r.has_ref {
            return None;
        }
        if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
            return None;
        }
        let mut name = format!("{}/{}", r.owner, r.repo);
        let sub = r.subpath.trim_matches('/');
        if !sub.is_empty() {
            name.push('/');
            name.push_str(sub);
        }
        if !self.pol.include_actions.is_empty() && !any_match(&self.pol.include_actions, &name) {
            return None;
        }
        if any_match(&self.pol.exclude_actions, &name) {
            return None;
        }
        let mut cooldown = self.pol.cooldown_days;
        let mut subject = s.spec.clone();
        let c = s.comment.trim();
        if !c.is_empty() {
            subject.push_str(" # ");
            subject.push_str(c);
        }
        for rule in &self.pol.rules {
            match rule {
                ActionRule::Ignore(re) if re.is_match(&subject) => return None,
                ActionRule::Cooldown(re, days) if re.is_match(&subject) => {
                    cooldown = *days;
                    break;
                }
                _ => {}
            }
        }
        if s.alias {
            return Some(Outcome::unverified(format!(
                "{name}: the value is an alias of a value which is not a uses:, so it cannot be edited and was not checked: check it by hand"
            )));
        }
        let Some(v) = &s.v else {
            return Some(Outcome::unverified(format!(
                "{name}: the value is not a plain or quoted scalar on one line, so it was not checked: check it by hand"
            )));
        };
        match self.plan(s, v, &name, cooldown) {
            Ok(o) => o,
            Err(PlanError::Gh(e)) if e.is(Sentinel::Excluded) => None,
            Err(e) => Some(Outcome::unverified(format!("{name}: {}", update_reason(&e)))),
        }
    }

    /// `plan`: decides the update of one reference. The error is why it cannot be decided; it is reported as
    /// unverified.
    fn plan(
        &self,
        s: &UpdateSite,
        v: &UsesValueOnLine,
        name: &str,
        cooldown: i64,
    ) -> Result<Option<Outcome>, PlanError> {
        let r = &s.r;
        let (owner, repo) = (r.owner.as_str(), r.repo.as_str());
        let idx = self.sess.tags(owner, repo)?;

        // the version the reference is at, None when it is a branch to convert
        let mut cur: Option<AdvisoryVersion> = None;
        let mut cur_tag = String::new(); // the tag of that version
        let mut cur_sha = String::new(); // the commit it is at
        let mut pinned = false; // the ref is a commit SHA
        let mut cur_gran = 0; // number of components the reference is written with
        let mut want_v = true;
        let comment_ver = comment_version_at(&s.comment, Some(r));
        let has_comment_ver = comment_ver.is_some();
        let comment_ver = comment_ver.map(|(v, _, _)| v).unwrap_or_default();

        if r.ref_kind == RefKind::FullSha && r.reference.len() == 40 {
            pinned = true;
            cur_sha = r.reference.to_lowercase();
            let mut names: Vec<String> = idx.tags_of(&cur_sha).to_vec();
            if has_comment_ver {
                let mut verified = false;
                if tag_in(&names, &comment_ver) || partial_in(&names, &comment_ver) {
                    verified = true;
                } else if idx.truncated
                    && let Ok((sha, true)) = self.sess.tag_commit(owner, repo, &comment_ver)
                    && go_equal_fold(&sha, &cur_sha)
                {
                    verified = true;
                    names.push(comment_ver.clone()); // the list is cut short and lacks the tag that was just resolved
                }
                if !verified {
                    return Ok(Some(Outcome::unverified(format!(
                        "{name}: the commit {} is not the commit of the version in its comment ({comment_ver}), so it was not updated",
                        short_sha(&cur_sha)
                    ))));
                }
            }
            let Some(best) = best_stable_tag(&names, &comment_ver) else {
                return Ok(Some(Outcome::unverified(format!(
                    "{name}: no release tag points at the commit {}, so its version is unknown and it was not updated",
                    short_sha(&cur_sha)
                ))));
            };
            let bv = parse_advisory_version(&best).unwrap_or_default();
            cur_gran = bv.nums.len();
            want_v = has_v_prefix(&best);
            cur = Some(bv);
            cur_tag = best;
        } else if r.ref_kind == RefKind::SemverTag {
            let Some(rv) = parse_advisory_version(&r.reference).filter(|_| is_semver_tag(&r.reference)) else {
                return Ok(None); // v1.2.3-rc.1 and other tags that are not stable versions are left alone
            };
            if !rv.pre.is_empty() && !self.pol.exclude_pre {
                // a prerelease is left alone unless the policy excludes prereleases: then it is updated like any
                // version
                return Ok(None);
            }
            let mut sha = idx.by_name.get(&r.reference).cloned();
            if sha.is_none() && idx.truncated {
                let (s2, is_tag) = self.sess.tag_commit(owner, repo, &r.reference)?;
                if is_tag {
                    sha = Some(s2);
                }
            }
            let Some(sha) = sha else {
                return Ok(Some(Outcome::unverified(format!(
                    "{name}: {} is not a tag of the repository, so it was not updated",
                    r.reference
                ))));
            };
            cur_gran = rv.nums.len();
            cur = Some(rv);
            cur_tag = r.reference.clone();
            cur_sha = sha.to_lowercase();
            want_v = has_v_prefix(&r.reference);
        } else if !any_match(&self.pol.branch_to_tag, &r.reference) || r.ref_kind == RefKind::ShortSha {
            // A branch, or another name that is not a version
            return Ok(None);
        }

        let mut sel: Option<Selection> = None;
        let mut held: Vec<String> = Vec::new();
        if !self.pol.pin_only {
            let alias = is_moving_alias(&idx, &cur_sha, cur.as_ref());
            (sel, held) = self.latest_eligible(&idx, owner, repo, cur.as_ref(), alias, cooldown)?;
        }

        if sel.is_none() && cur.is_none() {
            let mut msg = format!("{name}: no eligible release to replace the branch {}", r.reference);
            if !held.is_empty() {
                msg.push_str(&format!(" ({})", held.join("; ")));
            }
            return Ok(Some(Outcome::unverified(msg)));
        }

        let pin = self.pol.freeze || pinned;
        let target = match &sel {
            Some(s) => s.clone(),
            None => Selection { tag: cur_tag.clone(), sha: cur_sha.clone(), ver: cur.clone().unwrap_or_default() },
        };

        let held_note = || {
            (sel.is_none() && !held.is_empty()).then(|| Outcome {
                id: UPDATE_HELD_ID,
                level: Severity::Info,
                msg: format!("{name}: a newer release exists but is not eligible yet ({})", held.join("; ")),
                edit: None,
            })
        };

        if sel.is_none() {
            // Nothing newer. The reference stays unless it is to be pinned, or is in violation.
            if cur.is_some() {
                let mut pol_tag = cur_tag.clone();
                if let Some(best) = best_stable_tag(idx.tags_of(&cur_sha), "")
                    && is_moving_alias(&idx, &cur_sha, cur.as_ref())
                {
                    // a moving tag (v1) has no release of its own: the policy applies to the release it points at
                    pol_tag = best;
                }
                let why = self.violations(owner, repo, &pol_tag, &cur_sha, cooldown)?;
                if !why.is_empty() {
                    return Ok(Some(Outcome {
                        id: UPDATE_POLICY_ID,
                        level: Severity::Warn,
                        msg: format!("{name}: {cur_tag} {why}"),
                        edit: None,
                    }));
                }
            }
            if !self.pol.freeze || (pinned && has_comment_ver) {
                return Ok(held_note());
            }
        }

        // The reference text to write
        let (new_ref, new_ver) = if pin {
            let mut nv = target.tag.clone();
            if sel.is_none() && !pinned {
                // Pin the release that is referenced: name its most specific version, as the pin fix does
                nv = pin_comment_version(self.sess, r, &target.sha, false);
            }
            (target.sha.clone(), nv)
        } else {
            let s = self.ref_spelling(&idx, &target, cur_gran, want_v);
            (s.clone(), s)
        };
        if go_equal_fold(&new_ref, &r.reference) && !(pin && !has_comment_ver) {
            return Ok(held_note());
        }
        if let (Some(c), Some(_)) = (&cur, &sel)
            && target.ver.compare(c) < 0
        {
            return Ok(held_note()); // never a downgrade
        }

        if self.locked && r.kind == UsesKind::Action {
            return Ok(Some(Outcome::unverified(format!(
                "{name}: {} can be updated, but the workflow is listed in {ACTIONS_LOCK_PATH}, which pins the version: add the entry with `gh actions-lock` instead",
                r.reference
            ))));
        }

        let edit = match build_update_edit(s, v, &new_ref, &new_ver, pin, cur.is_some()) {
            Ok(e) => e,
            Err(e) => return Ok(Some(Outcome::unverified(format!("{name}: {e}")))),
        };
        let from = if pinned { cur_tag.clone() } else { r.reference.clone() };
        let msg = if sel.is_some() {
            let mut m = format!("{name} can be updated from {from} to {}", target.tag);
            if pin {
                m.push_str(&format!(" ({})", short_sha(&target.sha)));
            }
            m
        } else if pinned {
            format!("{name}@{} has no version comment: add # {new_ver}", short_sha(&target.sha))
        } else if pin {
            format!("{name}@{from} can be pinned to {}", short_sha(&target.sha))
        } else {
            String::new()
        };
        Ok(Some(Outcome { id: UPDATE_AVAILABLE_ID, level: Severity::Warn, msg, edit: Some(edit) }))
    }

    /// `refSpelling`: the ref to write for an unpinned reference: the alias with the granularity of the current ref
    /// (v5 for v4) when that tag exists and points at the chosen commit, else the full tag.
    fn ref_spelling(&self, idx: &TagIndex, t: &Selection, gran: usize, want_v: bool) -> String {
        if gran > 0 && gran < t.ver.nums.len() {
            let parts: Vec<String> = t.ver.nums[..gran].iter().map(|n| n.to_string()).collect();
            let mut alias = parts.join(".");
            if want_v {
                alias = format!("v{alias}");
            }
            // A moving tag has no immutable release of its own, and it must pass the tag filters like the release
            // does
            if let Some(sha) = idx.by_name.get(&alias)
                && go_equal_fold(sha, &t.sha)
                && !self.pol.require_immut
                && self.pol.tag_allowed(&alias)
            {
                return alias;
            }
        }
        t.tag.clone()
    }

    /// `latestEligible`: the highest stable release newer than `cur` that the policy allows, and why newer releases
    /// were not eligible. `cur` is `None` for a branch, then every release is newer.
    fn latest_eligible(
        &self,
        idx: &TagIndex,
        owner: &str,
        repo: &str,
        cur: Option<&AdvisoryVersion>,
        cur_alias: bool,
        cooldown: i64,
    ) -> Result<(Option<Selection>, Vec<String>), PlanError> {
        let mut cands: Vec<Selection> = Vec::new();
        for (name, sha) in &idx.by_name {
            let Some(v) = parse_advisory_version(name) else { continue };
            if !v.pre.is_empty() || !is_semver_tag(name) || name.contains('+') || !self.pol.tag_allowed(name) {
                continue;
            }
            cands.push(Selection { tag: name.clone(), sha: sha.clone(), ver: v });
        }
        // A moving tag (v4) points at the commit of a more specific tag (v4.2.2) and is not a release of its own
        let alias = |c: &Selection| {
            idx.tags_of(&c.sha).iter().any(|o| {
                parse_advisory_version(o).is_some_and(|ov| {
                    ov.pre.is_empty() && ov.nums.len() > c.ver.nums.len() && same_leading_numbers(&ov, &c.ver)
                })
            })
        };
        let mut real: Vec<Selection> = cands.into_iter().filter(|c| !alias(c)).collect();
        real.sort_by(|a, b| b.ver.compare(&a.ver).cmp(&0).then_with(|| a.tag.cmp(&b.tag)));

        let newer = |c: &Selection| match cur {
            None => true,
            Some(cur) if cur_alias && cur.nums.len() < c.ver.nums.len() => {
                // The current ref is a moving tag (v4): a release is newer when a leading number is higher
                let trunc = AdvisoryVersion { nums: c.ver.nums[..cur.nums.len()].to_vec(), pre: String::new() };
                trunc.compare(cur) > 0
            }
            Some(cur) => c.ver.compare(cur) > 0,
        };

        let mut held = Vec::new();
        for (examined, c) in real.into_iter().enumerate() {
            if !newer(&c) {
                break;
            }
            if examined >= MAX_UPDATE_CANDIDATES {
                return Err(PlanError::Reason(format!(
                    "none of the {MAX_UPDATE_CANDIDATES} newest releases is eligible and the rest were not looked at, so whether an update exists is unknown"
                )));
            }
            let why = self.eligible(owner, repo, &c.tag, &c.sha, cooldown)?;
            if !why.is_empty() {
                if held.len() < 3 {
                    held.push(format!("{} {why}", c.tag));
                }
                continue;
            }
            let sha = c.sha.to_lowercase();
            return Ok((Some(Selection { sha, ..c }), Vec::new()));
        }
        Ok((None, held))
    }

    /// The reasons of the release metadata (`Release`) of the tag that break the policy.
    fn release_problems(&self, owner: &str, repo: &str, tag: &str) -> Result<Vec<&'static str>, PlanError> {
        let mut why = Vec::new();
        if !(self.pol.exclude_pre || self.pol.require_immut) {
            return Ok(why);
        }
        match self.sess.release(owner, repo, tag) {
            Ok(rel) => {
                if self.pol.exclude_pre && rel.prerelease {
                    why.push("is a prerelease");
                }
                if self.pol.require_immut && !rel.immutable {
                    why.push("is not an immutable release");
                }
            }
            Err(e) if e.is(Sentinel::NotFound) => {
                if self.pol.require_immut {
                    why.push("has no GitHub release");
                }
            }
            Err(e) if e.is(Sentinel::NoReleaseLookup) => {
                return Err(PlanError::Reason(format!(
                    "the GitHub client cannot look up releases, so {tag} cannot be checked against the release policy"
                )));
            }
            Err(e) => return Err(e.into()),
        }
        Ok(why)
    }

    /// The reason of the cooldown, or `None`.
    fn cooldown_problem(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        sha: &str,
        cooldown: i64,
    ) -> Result<Option<String>, PlanError> {
        if cooldown <= 0 {
            return Ok(None);
        }
        let age = self.age(owner, repo, tag, sha)?;
        if age < cooldown * DAY_NANOS {
            return Ok(Some(format!("was released {} ago (cooldown {cooldown} days)", age_words(age))));
        }
        Ok(None)
    }

    /// `eligible`: checks the release metadata and the cooldown of a tag. It returns why the release is not eligible,
    /// or "". The error says the policy could not be checked.
    fn eligible(&self, owner: &str, repo: &str, tag: &str, sha: &str, cooldown: i64) -> Result<String, PlanError> {
        if let Some(w) = self.release_problems(owner, repo, tag)?.first() {
            return Ok(w.to_string()); // the first problem, as v2 returns at once
        }
        Ok(self.cooldown_problem(owner, repo, tag, sha, cooldown)?.unwrap_or_default())
    }

    /// `age`: how old the release of the tag is, in nanoseconds.
    fn age(&self, owner: &str, repo: &str, tag: &str, sha: &str) -> Result<i64, PlanError> {
        let d = self.sess.release_date(owner, repo, tag, sha)?;
        let Some((t, _)) = d.time() else {
            return Err(PlanError::Reason(format!("the date of {tag} is not known, so its age cannot be checked")));
        };
        Ok(sub_nanos(self.now, t))
    }

    /// `violations`: how the release the reference is at breaks the policy, or "". It checks only what is known from
    /// GitHub.
    fn violations(&self, owner: &str, repo: &str, tag: &str, sha: &str, cooldown: i64) -> Result<String, PlanError> {
        let mut why: Vec<String> = self.release_problems(owner, repo, tag)?.into_iter().map(str::to_string).collect();
        if let Some(c) = self.cooldown_problem(owner, repo, tag, sha, cooldown)? {
            why.push(c);
        }
        if why.is_empty() {
            return Ok(String::new());
        }
        Ok(format!("{}, and no eligible release replaces it", why.join(" and ")))
    }
}

/// `buildUpdateEdit`: the edit of the ref and its version comment.
fn build_update_edit(
    s: &UpdateSite,
    v: &UsesValueOnLine,
    new_ref: &str,
    new_ver: &str,
    pin: bool,
    had_version: bool,
) -> Result<Vec<TextEdit>, &'static str> {
    let at = v.spec.find('@').map_or(0, |i| i + 1);
    let ref_start = s.line_start + v.value_start + at;
    let ref_end = s.line_start + v.value_end;
    let rest_trim = String::from_utf8_lossy(&v.line[v.token_end..]);
    let rest_trim = rest_trim.trim();
    let ref_edit = |end: usize, text: String| TextEdit { start: ref_start, end, new_text: text };

    if !pin {
        // An unpinned ref: the comment is only changed when it names the old ref
        if rest_trim.starts_with('#')
            && let Some((cv, cs, ce)) = comment_version_at(&s.comment, Some(&s.r))
            && !comment_still_true(&cv, new_ver)
        {
            return Ok(vec![
                ref_edit(ref_end, new_ref.to_string()),
                TextEdit { start: s.comment_at + cs, end: s.comment_at + ce, new_text: new_ver.to_string() },
            ]);
        }
        return Ok(vec![ref_edit(ref_end, new_ref.to_string())]);
    }

    if rest_trim.is_empty() {
        // No comment: name the version in one, after the closing quote, and drop the white space at the end of the line
        let mut text = new_ref.to_string();
        if v.quote != 0 {
            text.push(v.quote as char);
        }
        text.push_str(" # ");
        text.push_str(new_ver);
        return Ok(vec![ref_edit(s.line_start + v.line.len(), text)]);
    }
    if rest_trim.starts_with('#') {
        let Some((cv, cs, ce)) = comment_version_at(&s.comment, Some(&s.r)) else {
            if had_version {
                return Err(
                    "the comment on the line does not name a version, so the update was not written: change the line by hand",
                );
            }
            return Err(
                "the comment on the line does not name a version, so the branch was not converted: change the line by hand",
            );
        };
        let mut edits = vec![ref_edit(ref_end, new_ref.to_string())];
        if !comment_still_true(&cv, new_ver) {
            edits.push(TextEdit { start: s.comment_at + cs, end: s.comment_at + ce, new_text: new_ver.to_string() });
        }
        return Ok(edits);
    }
    Err("the line has content after the value that is not a comment, so the update was not written")
}

/// `dedupeFiles`: drops the files that are named twice, however they are spelled, so that each is planned and written
/// once.
fn dedupe_files(files: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let mut key = gopath::abs(f);
        if let Ok(real) = std::fs::canonicalize(&key) {
            key = real.to_string_lossy().into_owned();
        }
        if seen.insert(key) {
            out.push(f.clone());
        }
    }
    out
}

/// `relockTimeout`: bounds `gh actions-lock --relock`, which resolves every action of the lock file on GitHub.
const RELOCK_TIMEOUT: Duration = Duration::from_secs(600);

/// `relockInstallHint`: added to the error when the extension is not installed.
const RELOCK_INSTALL_HINT: &str = "install it with `gh extension install github/gh-actions-lock`";

/// `runGHActionsLockRelock`: runs `gh actions-lock --relock` in `dir`, the root of a repository. gh does the work and
/// writes the lock file; jactionlint does not touch it. The command gets no stdin and cannot prompt.
pub fn run_gh_actions_lock_relock(dir: &str) -> Result<(), String> {
    let Ok(path) = jactionlint_rules::external::look_path("gh") else {
        return Err(format!(
            "the GitHub CLI (gh) was not found, so {ACTIONS_LOCK_PATH} was not relocked: install it and the gh-actions-lock extension ({RELOCK_INSTALL_HINT})"
        ));
    };
    let child = std::process::Command::new(&path)
        .args(["actions-lock", "--relock"])
        .current_dir(dir)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let (status, stdout, stderr) = match child {
        Ok(child) => wait_with_timeout(child, RELOCK_TIMEOUT),
        Err(e) => (Err(format!("fork/exec {path}: {}", gopath::errno_text(&e))), Vec::new(), Vec::new()),
    };
    let Err(run_err) = status else { return Ok(()) };
    let mut msg = String::from_utf8_lossy(&stderr).trim().to_string();
    if msg.is_empty() {
        msg = String::from_utf8_lossy(&stdout).trim().to_string();
    }
    if msg.contains("unknown command") {
        return Err(format!(
            "`gh actions-lock --relock` failed, so {ACTIONS_LOCK_PATH} was not relocked: the gh-actions-lock extension is not installed ({RELOCK_INSTALL_HINT}): {msg}"
        ));
    }
    if msg.is_empty() {
        msg = run_err;
    }
    Err(format!("`gh actions-lock --relock` failed, so {ACTIONS_LOCK_PATH} was not relocked: {msg}"))
}

/// Waits for the child, killing it after the timeout like `exec.CommandContext`. The status is the text of Go's
/// `*exec.ExitError` when the command failed.
fn wait_with_timeout(mut child: std::process::Child, timeout: Duration) -> (Result<(), String>, Vec<u8>, Vec<u8>) {
    use std::io::Read;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let err_t = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                break child.wait();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e),
        }
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    let res = match status {
        Ok(st) if st.success() => Ok(()),
        Ok(st) => Err(exit_status_text(&st)),
        Err(e) => Err(gopath::errno_text(&e)),
    };
    (res, stdout, stderr)
}

/// The text of Go's `*exec.ExitError`: "exit status N" or "signal: killed".
fn exit_status_text(st: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = st.signal() {
            return format!("signal: {}", signal_name(sig));
        }
    }
    format!("exit status {}", st.code().unwrap_or(-1))
}

#[cfg(unix)]
fn signal_name(sig: i32) -> String {
    match sig {
        9 => "killed".to_string(),
        15 => "terminated".to_string(),
        2 => "interrupt".to_string(),
        11 => "segmentation fault".to_string(),
        6 => "aborted".to_string(),
        _ => format!("signal {sig}"),
    }
}

/// `relockRoots`: the repository roots, once each, whose Actions lock file exists. Roots that are the same directory
/// through a symlink count once. A lock file that cannot be inspected (other than being absent) is an error.
pub fn relock_roots(roots: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for r in roots {
        if r.is_empty() {
            continue;
        }
        let key = std::fs::canonicalize(r).map_or_else(|_| r.clone(), |p| p.to_string_lossy().into_owned());
        if !seen.insert(key) {
            continue;
        }
        let p = gopath::join(&[r, ACTIONS_LOCK_PATH]);
        match std::fs::metadata(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "could not inspect {ACTIONS_LOCK_PATH} in {r}: {}",
                    gopath::path_error("stat", &p, &e)
                ));
            }
            Ok(m) if m.is_file() => out.push(r.clone()),
            Ok(_) => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_words_like_v2() {
        assert_eq!(age_words(10 * DAY_NANOS + 3 * HOUR_NANOS), "10 days");
        assert_eq!(age_words(DAY_NANOS), "1 day");
        assert_eq!(age_words(HOUR_NANOS), "1 hour");
        assert_eq!(age_words(5 * HOUR_NANOS), "5 hours");
        assert_eq!(age_words(-5 * HOUR_NANOS), "-5 hours");
    }

    #[test]
    fn edits_apply_from_the_end() {
        let src = b"abcdef";
        let e = |s, e, t: &str| TextEdit { start: s, end: e, new_text: t.to_string() };
        assert_eq!(apply_update_edits(src, &[e(0, 1, "X"), e(4, 6, "YZW")]).unwrap(), b"XbcdYZW");
        assert_eq!(apply_update_edits(src, &[e(0, 3, "X"), e(2, 4, "Y")]).unwrap_err(), "the edits overlap");
    }

    #[test]
    fn comments_that_stay_true() {
        assert!(comment_still_true("v4", "v4.3.0"));
        assert!(!comment_still_true("v4", "v5.0.0"));
        assert!(!comment_still_true("4", "v4.3.0"));
        assert!(!comment_still_true("v4.3.0", "v4"));
    }

    #[test]
    fn sites_are_the_uses_of_jobs_and_steps() {
        let src = b"on: push\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yaml@v1\n  b:\n    runs-on: x\n    steps:\n      - uses: o/r@v1 # v1.2.3\n        with:\n          uses: o/r@v2\n      - uses: >-\n          o/r@v1\n";
        let sites = find_update_sites(src).unwrap();
        let got: Vec<(usize, usize, &str, bool)> =
            sites.iter().map(|s| (s.line, s.col, s.spec.as_str(), s.v.is_some())).collect();
        assert_eq!(
            got,
            vec![(4, 11, "o/r/.github/workflows/w.yaml@v1", true), (8, 15, "o/r@v1", true), (11, 15, "o/r@v1", false)]
        );
        assert_eq!(sites[1].comment, " v1.2.3");
        assert_eq!(&src[sites[1].comment_at..sites[1].comment_at + 7], b" v1.2.3");
        let action = b"runs:\n  using: composite\n  steps:\n    - uses: o/r@v1\n";
        assert_eq!(find_update_sites(action).unwrap().len(), 1);
    }

    /// Aliases are resolved: a site reached twice is listed once, at the node as written, and an alias of a value
    /// which is not a `uses:` is a site of its own which cannot be edited. A recursive alias ends.
    #[test]
    fn sites_through_aliases() {
        let src = b"on: push\nenv:\n  R: &r o/e@v1\njobs:\n  a:\n    runs-on: x\n    steps: &s\n      - &step\n        uses: &u o/a@v1\n      - uses: *u\n      - uses: *r\n      - *step\n      - parallel: *s\n  b:\n    uses: *r\n";
        let got: Vec<(usize, usize, String, bool, bool)> = find_update_sites(src)
            .unwrap()
            .iter()
            .map(|s| (s.line, s.col, s.spec.clone(), s.v.is_some(), s.alias))
            .collect();
        assert_eq!(
            got,
            vec![
                // A value with an anchor starts at the anchor, so it is not edited in place, as in v2
                (9, 15, "o/a@v1".to_string(), false, false),
                (11, 15, "o/e@v1".to_string(), false, true),
                (15, 11, "o/e@v1".to_string(), false, true),
            ]
        );
    }

    /// The actions of the steps of `parallel:` groups, nested too, are update sites, where v2 skips them.
    #[test]
    fn sites_in_parallel_groups() {
        let src = b"on: push\njobs:\n  b:\n    runs-on: x\n    steps:\n      - uses: o/a@v1\n      - parallel:\n          - uses: o/b@v1\n          - parallel:\n              - uses: o/c@v1\n          - run: echo\n";
        let got: Vec<(usize, usize, String)> =
            find_update_sites(src).unwrap().iter().map(|s| (s.line, s.col, s.spec.clone())).collect();
        assert_eq!(
            got,
            vec![(6, 15, "o/a@v1".to_string()), (8, 19, "o/b@v1".to_string()), (10, 23, "o/c@v1".to_string())]
        );
    }
}
