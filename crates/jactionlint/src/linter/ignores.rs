//! The linter side of config_ignores.go: which entries of "ignores" suppressed something in a run, and the findings
//! about the entries which expired or suppressed nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use jactionlint_config::ignores::{Date, ScopeIndex, judge_unused};
use jactionlint_config::{Config, gopath};
use jactionlint_core::{Error, Severity, error};

use super::{Cfg, Linter, project_rel};
use crate::diagnostic::{fill_region, source_lines};
use crate::format::FileResult;
use crate::project::{Project, abs_path};

/// `ignoreRun`: for one run, which entries of "ignores" suppressed something and which files were linted with each
/// configuration, by the address of the configuration.
#[derive(Default)]
pub(crate) struct IgnoreRun {
    cfgs: HashMap<usize, IgnoreRunConfig>,
}

/// `ignoreRunConfig`.
struct IgnoreRunConfig {
    cfg: Arc<Config>,
    /// The repositories whose files were linted with the configuration, once each. An explicit or user-global
    /// configuration can apply to several; v2 keeps the last one.
    projects: Vec<Arc<Project>>,
    /// The absolute paths linted with the configuration.
    files: BTreeSet<String>,
    /// The indexes of the entries which suppressed a finding.
    used: BTreeSet<usize>,
    /// The rules which could not be created for a file, or which the port does not have.
    skipped: BTreeSet<String>,
}

impl IgnoreRun {
    fn config(&mut self, cfg: &Arc<Config>) -> &mut IgnoreRunConfig {
        self.cfgs.entry(Arc::as_ptr(cfg) as usize).or_insert_with(|| IgnoreRunConfig {
            cfg: cfg.clone(),
            projects: Vec::new(),
            files: BTreeSet::new(),
            used: BTreeSet::new(),
            skipped: BTreeSet::new(),
        })
    }
}

impl Linter {
    /// Starts a run: what an earlier run left, because it failed before `finish_ignore_run` or does not report the
    /// ignores (`--baseline-write`), is dropped so that it does not add findings to this one. v2 keeps it.
    pub(crate) fn begin_ignore_run(&self) {
        self.ignore_run.lock().unwrap().cfgs.clear();
    }

    /// `configIgnoreNow`: the day for the expiry of the ignores.
    fn ignore_today(&self) -> Date {
        let now = self.now.unwrap_or_else(SystemTime::now);
        let secs = match now.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64) - 1,
        };
        Date::from_unix(secs)
    }

    /// `trackIgnoreConfig`: the file is linted with the configuration, so that its ignores are judged at the end.
    pub(crate) fn track_ignore_config(
        &self,
        cfg: &Cfg,
        project: Option<&Arc<Project>>,
        path: &str,
        skipped: &BTreeSet<String>,
    ) {
        let Some(cfg) = cfg else { return };
        if cfg.ignores.is_empty() {
            return;
        }
        let mut run = self.ignore_run.lock().unwrap();
        let rc = run.config(cfg);
        if let Some(p) = project
            && !rc.projects.iter().any(|q| q.root_dir() == p.root_dir())
        {
            rc.projects.push(p.clone());
        }
        if !path.is_empty() && path != "<stdin>" {
            rc.files.insert(self.abs_file_path(path));
        }
        rc.skipped.extend(skipped.iter().cloned());
    }

    /// `matchConfigIgnores`: for each finding, whether the "ignores" of the configuration suppress it. The entries
    /// which do are marked used. Nothing is removed, so that the inline ignores see every finding.
    pub(crate) fn match_config_ignores(
        &self,
        errs: &[Error],
        cfg: &Cfg,
        project: Option<&Arc<Project>>,
        path: &str,
        scopes: Option<&ScopeIndex>,
    ) -> Vec<bool> {
        let Some(cfg) = cfg else { return Vec::new() };
        if cfg.ignores.is_empty() {
            return Vec::new();
        }
        let today = self.ignore_today();
        let rel = project.and_then(|p| project_rel(p, &self.abs_file_path(path))).unwrap_or_default();
        let mut hit = vec![false; errs.len()];
        for (k, err) in errs.iter().enumerate() {
            let sc = scopes.map(|s| s.scope_at(err.line)).unwrap_or_default();
            for (i, ig) in cfg.ignores.iter().enumerate() {
                if ig.expired(today) || !ig.matches(&err.id, &sc, path, &rel) {
                    continue;
                }
                hit[k] = true;
                self.ignore_run.lock().unwrap().config(cfg).used.insert(i);
                self.debug(&format!(
                    "Error {} is ignored due to the \"ignores\" entry at {}:{}",
                    jactionlint_core::gofmt::go_quote(&err.message),
                    ig.path,
                    ig.line
                ));
            }
        }
        hit
    }

    /// `coveredFiles`: the absolute paths which a complete run would lint in the project. Unlike v2, the Actions lock
    /// file is one of them, as in [`Linter::repository_files`].
    fn covered_files(&self, p: &Arc<Project>) -> Option<BTreeSet<String>> {
        let files = match jactionlint_workflow::graph::project_workflow_files(&p.workflows_dir()) {
            Ok(v) => v,
            // a repository with only actions has no workflows directory
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return None,
        };
        let mut all = BTreeSet::new();
        for f in files.into_iter().chain(p.dependabot_files()).chain(p.actions_lock_files()) {
            all.insert(gopath::clean(&abs_path(&f)));
        }
        let graph = self.call_graph_of(p);
        if graph.get().is_some_and(|g| !g.not_utf8_action_paths().is_empty()) {
            return None; // a run of the repository is an error, as for a workflow file whose name is not UTF-8
        }
        for f in graph.get().map(|g| g.action_paths()).unwrap_or_default() {
            all.insert(gopath::clean(&abs_path(&f)));
        }
        Some(all)
    }

    /// `finishIgnoreRun`: the findings about the entries of "ignores" of the run which expired, are about to, or
    /// matched nothing, as more results in the config files. The state of the run is reset.
    pub(crate) fn finish_ignore_run(&self, mut results: Vec<FileResult>) -> Vec<FileResult> {
        let cfgs = std::mem::take(&mut self.ignore_run.lock().unwrap().cfgs);
        if cfgs.is_empty() {
            return results;
        }
        let today = self.ignore_today();
        let mut by_path: BTreeMap<String, Vec<Error>> = BTreeMap::new();
        for rc in cfgs.values() {
            let cfg = &rc.cfg;
            // Every repository which shares the configuration is complete: an entry is judged unused only when it
            // is in each of them (`judgeUnused` of v2 with its last project)
            let projects: Vec<(Option<BTreeSet<String>>, String)> =
                rc.projects.iter().map(|p| (self.covered_files(p), p.root_dir().to_string())).collect();
            let judge = |ig| {
                if projects.is_empty() {
                    return judge_unused(ig, None, &rc.files, "");
                }
                projects.iter().all(|(covered, root)| judge_unused(ig, covered.as_ref(), &rc.files, root))
            };
            let ccfg: Cfg = Some(cfg.clone());
            let online = self.online_on(&ccfg);
            let mut skipped = rc.skipped.clone();
            skipped.extend(self.unported.iter().cloned());
            for (i, ig) in cfg.ignores.iter().enumerate() {
                let mut fs: Vec<(Error, bool)> = Vec::new();
                let expired = ig.expired(today);
                if let Some(f) = ig.expiry_finding(today) {
                    fs.push(f);
                }
                // An entry which is about to expire can be unused as well: the warning must not hide it. An expired
                // one suppresses nothing by definition, so only the expiry is reported
                if !expired
                    && !ig.allow_unused
                    && !rc.used.contains(&i)
                    && ig.some_rule_runs(cfg, online, &skipped)
                    && judge(ig)
                {
                    fs.push((ig.unused_finding(), false));
                }
                for (mut e, upcoming) in fs {
                    let level = cfg.rule_level(&e.id);
                    if level == Severity::Off {
                        continue;
                    }
                    e.severity = if upcoming { level.min(Severity::Info) } else { level };
                    by_path.entry(ig.path.clone()).or_default().push(e);
                }
            }
        }
        for (p, mut errs) in by_path {
            errs.sort_by(error::compare);
            let mut src = Vec::new();
            let mut display = p.clone();
            if !p.is_empty() {
                src = std::fs::read(&p).unwrap_or_default();
                if !self.cwd.is_empty()
                    && let Some(r) = gopath::rel(&self.cwd, &self.abs_file_path(&p))
                {
                    display = r;
                }
            }
            let lines = source_lines(&src);
            for e in errs.iter_mut() {
                e.filepath = display.clone();
                fill_region(e, &lines);
            }
            // --ignore applies to these findings like to any other
            let mut errs = self.filter_errors(errs, &[]);
            if self.min_severity > Severity::Info {
                errs.retain(|e| e.severity >= self.min_severity);
            }
            if !errs.is_empty() {
                append_file_errors(
                    &mut results,
                    FileResult { file: p.clone(), path: display, src, errs, ..Default::default() },
                );
            }
        }
        results
    }
}

/// `appendFileErrors`: the findings of a file which the run reports (a config file), added to the result of the file
/// when the run has one already.
pub(super) fn append_file_errors(results: &mut Vec<FileResult>, r: FileResult) {
    for x in results.iter_mut() {
        if x.path == r.path {
            x.errs.extend(r.errs);
            x.baselined.extend(r.baselined);
            x.errs.sort_by(error::compare);
            return;
        }
    }
    results.push(r);
}
