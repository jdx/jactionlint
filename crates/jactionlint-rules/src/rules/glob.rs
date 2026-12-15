//! The port of rule_glob.go: the syntax of the glob patterns of branches, tags and paths.
//! <https://docs.github.com/en/actions/using-workflows/workflow-syntax-for-github-actions#filter-pattern-cheat-sheet>

use jactionlint_workflow::ast::{Event, Job, Pos, Str, WebhookEventFilter, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::glob_pattern::{InvalidGlobPattern, validate_path_glob, validate_ref_glob};

/// `RuleGlob`: checks the glob syntax of the filters of the events and of the versions of snapshots.
pub struct RuleGlob {
    base: RuleBase,
}

impl RuleGlob {
    pub fn new() -> RuleGlob {
        RuleGlob { base: RuleBase::new("glob", "Checks for glob syntax used in branch names, tags, and paths") }
    }

    fn check_ref_glob(&mut self, s: Option<&Str>) {
        // Empty value is already checked by parser. Avoid duplicate errors
        let Some(s) = s.filter(|s| !s.value.is_empty()) else { return };
        self.glob_errors(validate_ref_glob(&s.value), s.pos, s.quoted);
    }

    fn check_git_ref_globs(&mut self, filter: Option<&WebhookEventFilter>) {
        for v in filter.iter().flat_map(|f| &f.values) {
            self.check_ref_glob(Some(v));
        }
    }

    fn check_file_path_globs(&mut self, filter: Option<&WebhookEventFilter>) {
        for v in filter.iter().flat_map(|f| &f.values) {
            // Empty value is already checked by parser. Avoid duplicate errors
            if !v.value.is_empty() {
                self.glob_errors(validate_path_glob(&v.value), v.pos, v.quoted);
            }
        }
    }

    fn glob_errors(&mut self, errs: Vec<InvalidGlobPattern>, pos: Pos, quoted: bool) {
        for err in errs {
            let mut p = pos;
            if quoted {
                p.col += 1;
            }
            if err.column != 0 {
                p.col += err.column - 1;
            }
            self.base.report_id(
                "invalid-glob",
                p,
                format!(
                    "{}. note: filter pattern syntax is explained at https://docs.github.com/en/actions/using-workflows/workflow-syntax-for-github-actions#filter-pattern-cheat-sheet",
                    err.message
                ),
            );
        }
    }
}

impl Default for RuleGlob {
    fn default() -> RuleGlob {
        RuleGlob::new()
    }
}

impl Pass for RuleGlob {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        for e in n.on.iter().flatten() {
            match e {
                Event::Webhook(e) => {
                    self.check_git_ref_globs(e.branches.as_ref());
                    self.check_git_ref_globs(e.branches_ignore.as_ref());
                    self.check_git_ref_globs(e.tags.as_ref());
                    self.check_git_ref_globs(e.tags_ignore.as_ref());
                    self.check_file_path_globs(e.paths.as_ref());
                    self.check_file_path_globs(e.paths_ignore.as_ref());
                }
                Event::ImageVersion(e) => {
                    for v in e.versions.iter().flatten() {
                        self.check_ref_glob(Some(v));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(v) = n.snapshot.as_ref().and_then(|s| s.version.as_ref()) {
            self.check_ref_glob(Some(v));
        }
        Ok(())
    }
}

impl Rule for RuleGlob {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "glob",
    ids: &["invalid-glob"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleGlob::new())],
};
