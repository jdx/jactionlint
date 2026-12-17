//! The linter side of rule_unreachable_required_check.go: the workflows of a repository read once per run for the
//! rule, the configurations which declare "required-checks" in a run, and the findings of the declarations which no
//! job can report, at the end of the run (`finishRequiredChecksRun`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use arbitre_config::baseline::split_baselined;
use arbitre_config::registry::lookup_rule;
use arbitre_config::{Config, PathConfig, gopath};
use arbitre_core::gofmt::go_quote;
use arbitre_core::{Error, Severity, error};
use arbitre_rules::rules::required_checks::{CheckWorkflowFiles, analyze_required_check, with_linted};
use arbitre_rules::rules::unreachable_required_check::{ID, declared_at};
use arbitre_workflow::ast::Workflow;
use arbitre_workflow::graph::project_workflow_files;

use super::Linter;
use super::ignores::append_file_errors;
use crate::diagnostic::{fill_region, source_lines};
use crate::format::FileResult;
use crate::project::Project;

/// `requiredChecksRun`: the configurations which declare required checks in a run, by the address of the
/// configuration and the root of the repository: one configuration (--config-file) can apply to several
/// repositories, whose workflows are separate (`requiredChecksKey`).
#[derive(Default)]
pub(crate) struct RequiredChecksRun {
    cfgs: HashMap<(usize, String), RequiredChecksConfig>,
}

/// `requiredChecksConfig`.
struct RequiredChecksConfig {
    cfg: Arc<Config>,
    project: Arc<Project>,
    /// The workflows as they were linted, which may differ from the files on the disk (`Linter::lint`).
    linted: BTreeMap<String, Arc<Workflow>>,
}

/// `declarationErrors`: the findings located in one config file, for one repository.
struct DeclarationErrors {
    path: String,
    cfg: Arc<Config>,
    project: Arc<Project>,
    errs: Vec<Error>,
}

/// `readCheckWorkflows`: the workflow files of the repository at the root which parse.
fn read_check_workflows(root: &str) -> CheckWorkflowFiles {
    let mut ws = CheckWorkflowFiles::new();
    // no directory, no workflows
    let files = project_workflow_files(&gopath::join(&[root, ".github", "workflows"])).unwrap_or_default();
    for f in files {
        let Some(rel) = gopath::rel_slash(root, &f) else { continue };
        let Ok(src) = std::fs::read(&f) else { continue };
        let Ok(text) = arbitre_yaml::decode_first_document(&src) else { continue };
        if let (Some(w), _) = arbitre_workflow::parse(&text) {
            ws.insert(rel, Arc::new(w));
        }
    }
    ws
}

impl Linter {
    /// `checkWorkflowsOf`: the workflows of the project, read once per run.
    pub(crate) fn check_workflows_of(&self, p: &Project) -> Arc<CheckWorkflowFiles> {
        let cell: Arc<OnceLock<Arc<CheckWorkflowFiles>>> =
            self.check_workflows.lock().unwrap().entry(p.root_dir().to_string()).or_default().clone();
        cell.get_or_init(|| Arc::new(read_check_workflows(p.root_dir()))).clone()
    }

    /// `trackRequiredChecks`: the file is linted with a configuration which declares required checks. `rel` and `w`
    /// are the workflow as it was linted, or empty and `None` when the file is not a workflow GitHub runs.
    pub(crate) fn track_required_checks(
        &self,
        cfg: &Arc<Config>,
        project: &Arc<Project>,
        rel: &str,
        w: Option<&Workflow>,
        declarations: bool,
    ) {
        if !declarations {
            return; // only skipped-required-check runs: the declarations are not analysed, and no baseline entry is replaced
        }
        let mut run = self.required_checks.lock().unwrap();
        let rc = run.cfgs.entry((Arc::as_ptr(cfg) as usize, project.root_dir().to_string())).or_insert_with(|| {
            RequiredChecksConfig { cfg: cfg.clone(), project: project.clone(), linted: BTreeMap::new() }
        });
        if let Some(w) = w
            && !rel.is_empty()
        {
            rc.linted.insert(rel.to_string(), Arc::new(w.clone()));
        }
    }

    /// `finishRequiredChecksRun`: the declarations of "required-checks" which no job can report, at the declaration
    /// in the config file, and the ones the analysis cannot decide, at level info. The problems located in a workflow
    /// are reported when that workflow is linted. The run state is reset.
    pub(crate) fn finish_required_checks_run(&self, mut results: Vec<FileResult>) -> Vec<FileResult> {
        let cfgs = std::mem::take(&mut self.required_checks.lock().unwrap().cfgs);
        if cfgs.is_empty() {
            return results;
        }
        // Every config file that was judged goes through the baseline, also without findings: an entry of the
        // baseline for a declaration that is fixed now is unused. The map is sorted by the path and the root.
        let mut by_key: BTreeMap<(String, String), DeclarationErrors> = BTreeMap::new();
        for run in cfgs.values() {
            let cfg = &run.cfg;
            let root = run.project.root_dir();
            let level = cfg.rule_level(ID);
            // The declarations are judged against the content that was linted, so that both passes see the same
            // workflows
            let files = self.check_workflows_of(&run.project);
            let ws = with_linted(&files, run.linted.iter().map(|(k, v)| (k.clone(), v.as_ref())));
            for rc in &cfg.required_checks {
                if rc.path.is_empty() {
                    continue; // the config was not read from a file: there is no place to report at
                }
                let d = by_key.entry((rc.path.clone(), root.to_string())).or_insert_with(|| DeclarationErrors {
                    path: rc.path.clone(),
                    cfg: cfg.clone(),
                    project: run.project.clone(),
                    errs: Vec::new(),
                });
                let v = analyze_required_check(&ws, rc, &declared_at(root, rc));
                let mut sev = level;
                let msg = if v.unresolved {
                    let mut msg = format!(
                        "no job of the workflows in .github/workflows reports the required check {}, so GitHub waits for it forever. a check is named by the \"name:\" of its job (or its ID), with the values of a matrix job in parentheses, or \"caller / callee\" for a job of a reusable workflow",
                        go_quote(&rc.name)
                    );
                    if !v.suggestions.is_empty() {
                        let qs: Vec<String> = v.suggestions.iter().map(|s| go_quote(s)).collect();
                        msg.push_str(&format!(". did you mean {}?", qs.join(" or ")));
                    }
                    msg
                } else if !v.unknown.is_empty() && v.problems.is_empty() {
                    sev = level.min(Severity::Info);
                    format!(
                        "cannot determine whether the required check {} is reported for every change in its scope: {}",
                        go_quote(&rc.name),
                        v.unknown
                    )
                } else {
                    continue;
                };
                let mut e = Error::new(ID, ID, rc.line.max(1), rc.column.max(1), msg);
                e.filepath = rc.path.clone();
                e.severity = sev;
                if let Some(info) = lookup_rule(ID) {
                    e.doc_url = info.doc_url();
                }
                d.errs.push(e);
            }
        }
        let writing = self.baseline.writing.load(std::sync::atomic::Ordering::SeqCst);
        for d in by_key.into_values() {
            let p = &d.path;
            let src = std::fs::read(p).unwrap_or_default();
            let mut display = p.clone();
            if !self.cwd.is_empty()
                && let Some(r) = gopath::rel(&self.cwd, &self.abs_file_path(p))
            {
                display = r;
            }
            let lines = source_lines(&src);
            let mut errs = d.errs;
            for e in errs.iter_mut() {
                e.filepath = display.clone();
                fill_region(e, &lines);
            }
            // The ignores apply to these findings like to the findings of a workflow: --ignore, "paths" and
            // "ignores" of the config, unless --no-ignores
            let mut path_configs: Vec<PathConfig> = Vec::new();
            let cfg = Some(d.cfg.clone());
            if !self.no_ignores {
                self.track_ignore_config(&cfg, Some(&d.project), p, &BTreeSet::new());
                let hit = self.match_config_ignores(&errs, &cfg, Some(&d.project), &display, None);
                if !hit.is_empty() {
                    errs = errs.into_iter().zip(hit).filter(|(_, h)| !h).map(|(e, _)| e).collect();
                }
                // The keys of "paths" are relative to the root of the repository, not to the working directory
                if let Some(rel) = gopath::rel(d.project.root_dir(), &self.abs_file_path(p)) {
                    path_configs = d.cfg.path_configs(&rel).into_iter().cloned().collect();
                }
            }
            let mut errs = self.filter_errors(errs, &path_configs);
            errs.sort_by(error::compare);
            // The baseline sees them like the findings of a workflow: before the minimum severity
            let bl = match self.baseline_for(Some(&d.project), &cfg) {
                Ok(bl) => bl,
                Err(e) => {
                    self.debug(&format!("The baseline is not applied to {display}: {e}"));
                    None
                }
            };
            self.baseline_stage(&display, &src, Some(&d.project), bl.as_ref(), &mut errs);
            errs.retain(|e| e.severity >= self.min_severity);
            let (visible, baselined) = split_baselined(errs);
            // A config file without findings is still a result while the baseline is written: a partial write
            // replaces the entries of the files that it judged, and keeps the others
            if visible.is_empty() && baselined.is_empty() && !writing {
                continue;
            }
            append_file_errors(
                &mut results,
                FileResult { file: p.clone(), path: display, src, errs: visible, baselined, ..Default::default() },
            );
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_workflows_are_keyed_by_slash_paths() {
        // The keys are matched with `uses: ./.github/workflows/x.yml`, so they use `/` also on Windows
        let root = std::env::temp_dir().join(format!("arbitre-check-workflows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let wf = root.join(".github").join("workflows");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(wf.join("ci.yml"), "on: push\njobs:\n  a:\n    uses: ./.github/workflows/r.yml\n").unwrap();
        std::fs::write(
            wf.join("r.yml"),
            "on: workflow_call\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: x\n",
        )
        .unwrap();
        let ws = read_check_workflows(&root.to_string_lossy());
        assert_eq!(ws.keys().collect::<Vec<_>>(), [".github/workflows/ci.yml", ".github/workflows/r.yml"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
