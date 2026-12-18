//! The passes of `--fix` and `--diff` (fix.go): each file is fixed in memory, linted again, and fixed again until no
//! fix is left, then written once. The choice of the fixes of a pass, their application and the check of the result
//! are in `arbitre_fix`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use arbitre_core::{Error, error};
use arbitre_fix::engine::{FixMode, MAX_FIX_PASSES, apply_verified, plan_fixes, rule_ids_of};
use sha2::{Digest, Sha256};

use super::{LintError, Linter, new_file_result};
use crate::format::FileResult;
use crate::project::Project;

/// `FixOptions`: the options of fixing files.
#[derive(Debug, Clone)]
pub struct FixOptions {
    pub mode: FixMode,
    /// Only the fixes of the findings with these rule IDs. When empty, the "fix.rules" of the config file, and when
    /// that is empty too, the fixes of all rules.
    pub rules: Vec<String>,
    /// Computes the fixes but does not write the files. [`FixResult::diff`] has the changes.
    pub dry_run: bool,
    /// The number of passes after which fixing gives up. Zero means the default (10).
    pub max_passes: usize,
}

impl FixOptions {
    pub fn new(mode: FixMode) -> FixOptions {
        FixOptions { mode, rules: Vec::new(), dry_run: false, max_passes: 0 }
    }
}

/// `FixResult`: the result of fixing files.
#[derive(Debug, Clone, Default)]
pub struct FixResult {
    /// The paths of the files which were rewritten (or would be with `dry_run`), as they were given to the linter.
    pub fixed: Vec<String>,
    /// The number of the fixes which were applied.
    pub applied: usize,
    /// The number of the applied fixes for each rule ID.
    pub by_rule: BTreeMap<String, usize>,
    /// The findings which remain after fixing, which were printed.
    pub errors: Vec<Error>,
    /// The files a fix was refused for.
    pub failures: Vec<FixFailure>,
    /// The changes of all the fixed files as a unified diff, with `dry_run` only.
    pub diff: String,
}

/// `FixFailure`: a fix which was not applied because it would have damaged the file, or fixing which did not
/// converge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixFailure {
    /// The path of the file as it was given to the linter.
    pub file: String,
    /// The IDs of the rules whose fixes are to blame, sorted.
    pub rules: Vec<String>,
    pub reason: String,
}

impl fmt::Display for FixFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} (rules: {})", self.file, self.reason, self.rules.join(", "))
    }
}

/// `fixOutcome`: the result of fixing one file.
struct FixOutcome {
    /// The lint result of the final text.
    result: FileResult,
    n: usize,
    by_rule: BTreeMap<String, usize>,
    failures: Vec<(Vec<String>, String)>,
}

/// `withBaselined`: the findings of the result with the ones the baseline accepts, in the order of the file.
fn with_baselined(r: &FileResult) -> Vec<Error> {
    if r.baselined.is_empty() {
        return r.errs.clone();
    }
    let mut all: Vec<Error> = r.errs.iter().chain(&r.baselined).cloned().collect();
    all.sort_by(error::compare);
    all
}

impl Linter {
    /// `FixRepositoryWithOptions`: fixes the files of the nearest project which `lint_repository` lints. An empty
    /// directory is the working directory.
    pub fn fix_repository(&self, dir: &str, opts: &FixOptions) -> Result<FixResult, LintError> {
        let dir = if dir.is_empty() { self.cwd.clone() } else { dir.to_string() };
        let (files, p) = self.repository_files(&dir)?;
        self.fix_files(&files, Some(p), opts)
    }

    /// `FixFilesWithOptions`: applies the automatic fixes of the findings of the files and writes the files which
    /// changed. Without a project, each file's is found from its path.
    ///
    /// Each pass lints the text, chooses the fixes which do not conflict, applies them, checks the result and lints
    /// it again; it stops when no fix is left. The file is written once at the end, and not at all with `dry_run`. The
    /// findings which remain are printed (to the log with `dry_run`, as the output has the diff) and returned.
    pub fn fix_files(
        &self,
        paths: &[String],
        project: Option<Arc<Project>>,
        opts: &FixOptions,
    ) -> Result<FixResult, LintError> {
        let mut res = FixResult::default();
        if paths.is_empty() {
            self.reset_strict_exit_by_config();
            return Ok(res);
        }
        let max_passes = if opts.max_passes == 0 { MAX_FIX_PASSES } else { opts.max_passes };

        let mut results = self.lint_files_quietly(paths, project.clone())?;

        let mut diff = String::new();
        for r in results.iter_mut() {
            let proj = match &project {
                Some(p) => Some(p.clone()),
                None => self.project_at(&r.file)?,
            };
            let mut restrict = opts.rules.clone();
            if restrict.is_empty()
                && let Some(cfg) = self.config_for(proj.as_ref())
            {
                restrict = cfg.fix.rules.clone().unwrap_or_default();
            }
            let only: HashSet<String> = restrict.into_iter().collect();

            let fr = self.fix_one(r, proj.as_ref(), opts.mode, &only, max_passes)?;
            for (rules, reason) in fr.failures {
                res.failures.push(FixFailure { file: r.file.clone(), rules, reason });
            }
            let old = std::mem::replace(r, fr.result);
            if r.src == old.src {
                continue;
            }
            if !opts.dry_run {
                arbitre_fix::write::write_file_unchanged(&r.file, &old.src, &r.src).map_err(LintError::new)?;
            }
            let name = r.path.replace(std::path::MAIN_SEPARATOR, "/");
            diff.push_str(&arbitre_fix::unified_diff(&format!("a/{name}"), &format!("b/{name}"), &old.src, &r.src));
            self.log(&format!("Applied {} fix(es) to {}", fr.n, r.path));
            res.applied += fr.n;
            for (id, n) in fr.by_rule {
                *res.by_rule.entry(id).or_insert(0) += n;
            }
            res.fixed.push(r.file.clone());
        }
        if opts.dry_run {
            res.diff = diff;
            self.out.write_str(&res.diff);
        }

        // After the fixes: a config file is no file to fix
        let results = self.with_baseline_results(self.finish_ignore_run(self.finish_required_checks_run(results)));
        for r in &results {
            res.errors.extend(r.errs.iter().cloned());
        }
        let mut out = if opts.dry_run { self.log_out.clone() } else { self.out.clone() };
        self.printer.print(&mut out, &results, &self.run_info()).map_err(LintError::from)?;
        self.print_fix_summary(&res, opts.dry_run);
        self.report_baseline_note(&results);
        self.report_tool_notes();
        Ok(res)
    }

    /// `printFixSummary`.
    fn print_fix_summary(&self, res: &FixResult, dry_run: bool) {
        if res.applied > 0 {
            let verb = if dry_run { "Would fix" } else { "Fixed" };
            let mut s = format!("{verb} {} problem(s) in {} file(s)\n", res.applied, res.fixed.len());
            let mut ids: Vec<(&String, &usize)> = res.by_rule.iter().collect();
            ids.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            for (id, n) in ids {
                s.push_str(&format!("  {id}: {n}\n"));
            }
            self.log_out.write_str(&s);
        }
        for f in &res.failures {
            self.log_out.write_str(&format!("error: {f}\n"));
        }
    }

    /// `fixOne`: fixes the text of one file in memory.
    fn fix_one(
        &self,
        r: &FileResult,
        project: Option<&Arc<Project>>,
        mode: FixMode,
        only: &HashSet<String>,
        max_passes: usize,
    ) -> Result<FixOutcome, LintError> {
        struct Pass {
            by_rule: BTreeMap<String, usize>,
            n: usize,
        }
        let mut out = FixOutcome { result: r.clone(), n: 0, by_rule: BTreeMap::new(), failures: Vec::new() };
        // states[k] is the text after k passes
        let mut states: Vec<Vec<u8>> = vec![r.src.clone()];
        let mut hashes: HashMap<[u8; 32], usize> = HashMap::from([(Sha256::digest(&r.src).into(), 0)]);
        let mut passes: Vec<Pass> = Vec::new();
        let mut banned: HashSet<String> = HashSet::new();
        // Fixing pays the baseline down: baselined findings are fixed too
        let mut cur = r.src.clone();
        let mut errs = with_baselined(r);

        let mut settled = false;
        let mut n: usize = 0;
        loop {
            let (chosen, dropped) = plan_fixes(&cur, &errs, mode, only, &banned);
            for d in &dropped {
                self.debug(&format!(
                    "fix of {} at line {} is dropped in this pass because it conflicts with a fix of a rule of higher priority",
                    d.id, d.line
                ));
            }
            if chosen.is_empty() {
                settled = true;
                break;
            }
            if n >= max_passes {
                let ids = rule_ids_of(&chosen);
                out.failures.push((ids, format!("fixing did not converge after {max_passes} passes, so the file was left as it was before the fixes (the last pass still had fixes)")));
                states.truncate(1);
                passes.clear();
                break;
            }
            let (next, accepted, refused) = apply_verified(&cur, chosen);
            // v2 ranges over a map of the refused rules: the order of their failures is random there
            for (id, why) in &refused {
                banned.insert(id.clone());
                out.failures.push((vec![id.clone()], why.clone()));
            }
            if accepted.is_empty() {
                if !refused.is_empty() {
                    // The fixes of the rules left out for overlapping a refused one are no longer blocked: plan
                    // again. Every refusal bans a rule, so this ends, and it does not use up a pass.
                    continue;
                }
                settled = true;
                break;
            }
            let mut p = Pass { by_rule: BTreeMap::new(), n: accepted.len() };
            for a in &accepted {
                *p.by_rule.entry(a.id.clone()).or_insert(0) += 1;
            }
            drop(accepted);
            passes.push(p);
            let h: [u8; 32] = Sha256::digest(&next).into();
            if let Some(&first) = hashes.get(&h) {
                // The text came back: the fixes of passes first..n undo each other
                let mut ids: Vec<String> = passes[first..]
                    .iter()
                    .flat_map(|q| q.by_rule.keys().cloned())
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                ids.sort();
                out.failures.push((
                    ids,
                    format!(
                        "the fixes undo each other: the text of pass {first} came back after pass {}, so the file was left as it was before them",
                        n + 1
                    ),
                ));
                states.truncate(first + 1);
                passes.truncate(first);
                break;
            }
            hashes.insert(h, states.len());
            states.push(next.clone());
            cur = next;
            let res = self.lint_source(&r.file, &cur, project)?;
            errs = with_baselined(&res);
            n += 1;
        }

        let final_src = states.last().expect("the text before the fixes").clone();
        if !settled || final_src != cur {
            // Rolled back to an earlier text
            out.result = self.lint_source(&r.file, &final_src, project)?;
        } else if states.len() > 1 {
            out.result = new_file_result(&r.file, &r.path, cur.clone(), errs.clone());
        }
        for p in passes {
            out.n += p.n;
            for (id, c) in p.by_rule {
                *out.by_rule.entry(id).or_insert(0) += c;
            }
        }
        Ok(out)
    }

    /// `lintSource`: lints the text of a file which is not necessarily the text on the disk.
    fn lint_source(&self, file: &str, src: &[u8], project: Option<&Arc<Project>>) -> Result<FileResult, LintError> {
        let path = self.rel_to_cwd(file);
        let caches = self.local_caches(project);
        let errs = self.check(&path, src, project, &caches);
        caches.proc.wait();
        let errs = errs.map_err(|e| LintError::new(format!("fatal error while checking {path}: {e}")))?;
        Ok(new_file_result(file, &path, src.to_vec(), errs))
    }
}
