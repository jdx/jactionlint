//! The port of linter_baseline.go: the baselines of a run, which accept the findings they list.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use arbitre_config::baseline::{
    Baseline, BaselineEntry, BaselineFlags, BaselineInfo, BaselineState, DEFAULT_BASELINE_FILE, baseline_configured,
    baseline_entry_for, baseline_file_key, compute_baseline_info, load_baseline, read_baseline_file,
    resolve_baseline_setting, unused_baseline_entry_error,
};
use arbitre_config::{gopath, ignore_patterns_match};
use arbitre_core::Error;
use arbitre_core::gofmt::go_quote;

use super::{Cfg, LintError, Linter, or_default};
use crate::format::FileResult;
use crate::project::Project;

/// A baseline which the files of a repository share, with the configuration it was found by.
pub(crate) struct SharedBaseline {
    state: Mutex<BaselineState>,
    cfg: Cfg,
}

/// `linterBaseline`: the baseline settings and state of a linter.
#[derive(Default)]
pub(crate) struct LinterBaseline {
    pub(crate) flags: BaselineFlags,
    /// Leave the accepted findings out of the SARIF log instead of marking them suppressed.
    pub(crate) hide_in_sarif: bool,
    /// Set while [`Linter::write_baseline`] lints: nothing is applied then, so that every finding is seen.
    pub(crate) writing: std::sync::atomic::AtomicBool,
    /// The identity of the findings while the baseline is written, by file, position and message: no two findings
    /// of a file have the same ones.
    infos: Mutex<HashMap<(String, usize, usize, String), BaselineInfo>>,
    /// The baselines read, by root and path. `None` for an "auto" baseline without a file.
    states: Mutex<HashMap<String, Option<Arc<SharedBaseline>>>>,
}

/// `WriteBaselineResult`: a baseline file which [`Linter::write_baseline`] wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteBaselineResult {
    pub path: String,
    /// The number of findings in the file.
    pub entries: usize,
    /// The number of files which have findings in the file.
    pub files: usize,
    /// False when the file already had this content.
    pub changed: bool,
    /// The configuration already applies the baseline, so a plain run uses it.
    pub applied: bool,
    /// The configuration file, relative to the repository, in which "baseline: auto" applies the baseline.
    pub config_file: String,
    /// The value of "baseline" in `config_file` which applies this baseline.
    pub config_value: String,
}

fn finding_key(e: &Error) -> (String, usize, usize, String) {
    (e.filepath.clone(), e.line, e.column, e.message.clone())
}

impl Linter {
    fn baseline_root(&self, project: Option<&Arc<Project>>) -> String {
        project.map_or_else(|| self.cwd.clone(), |p| p.root_dir().to_string())
    }

    /// `baselineFor`: the baseline to apply to the files of the project, read once.
    pub(crate) fn baseline_for(
        &self,
        project: Option<&Arc<Project>>,
        cfg: &Cfg,
    ) -> Result<Option<Arc<SharedBaseline>>, String> {
        let root = self.baseline_root(project);
        let mut flags = self.baseline.flags.clone();
        flags.writing = self.baseline.writing.load(Ordering::SeqCst);
        let Some((path, required)) = resolve_baseline_setting(&flags, &root, cfg.as_deref()) else {
            return Ok(None);
        };
        let mut states = self.baseline.states.lock().unwrap();
        let key = format!("{root}\x00{path}");
        if let Some(s) = states.get(&key) {
            return Ok(s.clone());
        }
        let Some(s) = load_baseline(&path, required, &root)? else {
            states.insert(key, None);
            return Ok(None);
        };
        self.debug(&format!("Loaded baseline {} with {} entries", go_quote(&path), s.baseline.entries.len()));
        let s = Arc::new(SharedBaseline { state: Mutex::new(s), cfg: cfg.clone() });
        states.insert(key, Some(s.clone()));
        Ok(Some(s))
    }

    /// `baselineStage`: the identity of the findings of one file (sorted by position), and the findings the baseline
    /// accepts marked. Nothing without a baseline, unless the baseline is being written.
    pub(crate) fn baseline_stage(
        &self,
        path: &str,
        content: &[u8],
        project: Option<&Arc<Project>>,
        bl: Option<&Arc<SharedBaseline>>,
        errs: &mut [Error],
    ) {
        let writing = self.baseline.writing.load(Ordering::SeqCst);
        if bl.is_none() && !writing {
            return;
        }
        let root = self.baseline_root(project);
        let key = baseline_file_key(&root, &self.cwd, path);
        // The bytes as they were read, as v2 hashes them: not UTF-8 in a UTF-16 file
        let infos = compute_baseline_info(&key, &root, content, errs);
        if writing {
            let mut m = self.baseline.infos.lock().unwrap();
            for (e, info) in errs.iter().zip(&infos) {
                m.insert(finding_key(e), info.clone());
            }
        }
        if let Some(bl) = bl {
            self.hint_baseline.store(true, Ordering::Relaxed);
            let mut s = bl.state.lock().unwrap();
            s.match_file(&key, errs, &infos);
            s.mark_linted(&key);
        }
    }

    /// `ruleRanAsIs`: the findings of the rule can be compared with a baseline in this run: the rule is on, the port
    /// has it, and what it needs is available.
    fn rule_ran_as_is(&self, id: &str, cfg: &Cfg) -> bool {
        if self.unported.contains(id) {
            return false;
        }
        if !or_default(cfg).rule_runs(id, self.online_on(cfg)) {
            return false;
        }
        match id {
            "shellcheck" => !tool_unavailable(&self.shellcheck),
            "pyflakes" => !tool_unavailable(&self.pyflakes),
            _ => true,
        }
    }

    /// `withBaselineResults`: one more result per baseline file, which lists its unused entries. They are findings only
    /// with --baseline-check; the summary counts them either way.
    pub(crate) fn with_baseline_results(&self, mut results: Vec<FileResult>) -> Vec<FileResult> {
        let mut states: Vec<Arc<SharedBaseline>> =
            self.baseline.states.lock().unwrap().values().flatten().cloned().collect();
        states.sort_by(|a, b| a.state.lock().unwrap().path.cmp(&b.state.lock().unwrap().path));
        for sb in states {
            let s = sb.state.lock().unwrap();
            let unused: Vec<BaselineEntry> =
                s.unused_entries(|id| self.rule_ran_as_is(id, &sb.cfg)).into_iter().cloned().collect();
            let path = match gopath::rel(&self.cwd, &s.path) {
                Some(r) if !r.starts_with("..") => r,
                _ => s.path.clone(),
            };
            let stale: Vec<Error> = unused.iter().map(|e| unused_baseline_entry_error(e, &path)).collect();
            let stale = self.annotate_errors(stale, &s.raw, &sb.cfg);
            let kept: Vec<Error> = stale
                .into_iter()
                .filter(|e| !ignore_patterns_match(&self.ignore_pats, e) && e.severity >= self.min_severity)
                .collect();
            let mut res = FileResult {
                file: s.path.clone(),
                path,
                src: s.raw.clone(),
                baseline_file: true,
                baseline_entries: s.baseline.entries.len(),
                stale: kept.clone(),
                ..Default::default()
            };
            if self.baseline.flags.check {
                res.errs = kept;
            }
            results.push(res);
        }
        results
    }

    /// `reportBaselineNote`: tells on the log that a baseline hid findings. Only the text formats print it.
    pub(crate) fn report_baseline_note(&self, results: &[FileResult]) {
        if !self.printer.is_text() {
            return;
        }
        let hidden: usize = results.iter().map(|r| r.baselined.len()).sum();
        let unused: usize = results.iter().map(|r| r.stale.len()).sum();
        if hidden == 0 && unused == 0 {
            return;
        }
        let mut msg = format!("{hidden} finding(s) are hidden by the baseline");
        if unused > 0 && !self.baseline.flags.check {
            msg += &format!("; {unused} baseline entr(ies) match nothing any more (--baseline-check lists them)");
        }
        self.log_out.write_str(&format!("note: {msg}\n"));
    }

    /// `WriteBaseline`: records the findings as the baseline. Without files it lints the whole repository and replaces
    /// the baseline; with files only the entries of those files are replaced, and the entries of the other files that
    /// still exist are kept. The file is `path`, or `.github/arbitre-baseline.json` of the repository.
    pub fn write_baseline(&self, files: &[String], path: &str) -> Result<WriteBaselineResult, LintError> {
        struct Reset<'a>(&'a LinterBaseline);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.writing.store(false, Ordering::SeqCst);
                self.0.infos.lock().unwrap().clear();
            }
        }
        self.baseline.writing.store(true, Ordering::SeqCst);
        let _reset = Reset(&self.baseline);

        let partial = !files.is_empty();
        let (files, project) = if partial {
            (files.to_vec(), self.project_at(&files[0])?)
        } else {
            let (f, p) = self.repository_files(&self.cwd)?;
            (f, Some(p))
        };
        let root = self.baseline_root(project.as_ref());
        let path = if path.is_empty() {
            gopath::join(&[&root, DEFAULT_BASELINE_FILE])
        } else if !gopath::is_abs(path) {
            gopath::join(&[&self.cwd, path])
        } else {
            path.to_string()
        };

        let results = self.lint_files_quietly(&files, project.clone())?;
        let results = self.finish_required_checks_run(results);

        let mut bl = Baseline { version: arbitre_config::baseline::BASELINE_VERSION, entries: Vec::new() };
        {
            let infos = self.baseline.infos.lock().unwrap();
            for r in &results {
                for e in &r.errs {
                    if e.id == arbitre_config::baseline::UNUSED_BASELINE_ENTRY_ID {
                        continue;
                    }
                    if let Some(info) = infos.get(&finding_key(e)) {
                        bl.entries.push(baseline_entry_for(e, info));
                    }
                }
            }
        }
        let keys: BTreeSet<String> = results.iter().map(|r| baseline_file_key(&root, &self.cwd, &r.path)).collect();

        // The entries of a rule which the port does not run yet are kept in both modes: this run cannot tell whether
        // they still match, and dropping them would bring their findings back in a run of v2 with this baseline
        let old = match read_baseline_file(&path) {
            Ok(old) => old.entries,
            Err(_) if std::fs::metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => Vec::new(),
            Err(e) if partial => return Err(LintError::new(e)),
            // v2 replaces a baseline which it cannot read when it writes the whole repository
            Err(_) => Vec::new(),
        };
        for mut e in old {
            if !self.unported.contains(&e.rule) && (!partial || keys.contains(&e.file)) {
                continue; // refreshed by this run
            }
            if std::fs::metadata(gopath::join(&[&root, &e.file])).is_err() {
                continue; // the file is gone
            }
            e.line = 0;
            bl.entries.push(e);
        }
        bl.entries.sort_by(|a, b| a.file.cmp(&b.file));

        let out = bl.marshal();
        let mut res = WriteBaselineResult {
            path: path.clone(),
            entries: bl.entries.len(),
            config_file: ".github/arbitre.yaml".to_string(),
            config_value: "auto".to_string(),
            ..Default::default()
        };
        if path != gopath::join(&[&root, DEFAULT_BASELINE_FILE]) {
            res.config_value = gopath::rel_slash(&root, &path).unwrap_or_else(|| gopath::to_slash(&path));
        }
        if let Some(cfg) = self.config_for(project.as_ref()) {
            res.applied = baseline_configured(Some(&cfg), &root, &path);
            if !cfg.path.is_empty() {
                res.config_file = gopath::to_slash(&cfg.path);
                if let Some(p) = &project
                    && let Some(rel) = gopath::rel_slash(p.root_dir(), &cfg.path)
                    && !rel.starts_with("..")
                {
                    res.config_file = rel;
                }
            }
        }
        res.files = bl.entries.iter().map(|e| e.file.as_str()).collect::<BTreeSet<_>>().len();
        if std::fs::read(&path).is_ok_and(|old| old == out.as_bytes()) {
            return Ok(res);
        }
        std::fs::create_dir_all(gopath::dir(&path)).map_err(|e| {
            LintError::new(format!(
                "could not create the directory of baseline file {}: {}",
                go_quote(&path),
                gopath::path_error("mkdir", &gopath::dir(&path), &e)
            ))
        })?;
        write_file_keeping_mode(&path, out.as_bytes())?;
        res.changed = true;
        Ok(res)
    }
}

/// `os.CreateTemp`: a new file named `.arbitre-fix-*` in the directory, which only its owner can read and write
/// (0600 on Unix) until its permissions are set, so that nobody else reads the content written to it. The error has the
/// name of the last file tried.
fn create_temp(dir: &str) -> Result<(String, std::fs::File), (String, std::io::Error)> {
    let mut n = 0u32;
    loop {
        let name = gopath::join(&[dir, &format!(".arbitre-fix-{}{n}", std::process::id())]);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        match o.open(&name) {
            Ok(f) => return Ok((name, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10000 => n += 1,
            Err(e) => return Err((name, e)),
        }
    }
}

/// `writeFileKeepingMode`: replaces the file through a temporary file in its directory, keeping its permissions, so
/// that a failure in the middle leaves the file as it was.
pub(crate) fn write_file_keeping_mode(path: &str, b: &[u8]) -> Result<(), LintError> {
    use std::io::Write;
    let path = std::fs::canonicalize(path).map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned());
    let mode = std::fs::metadata(&path).ok().map(|m| m.permissions());
    let dir = gopath::dir(&path);
    let wrap =
        |e: std::io::Error| LintError::new(format!("could not write {}: {}", go_quote(&path), gopath::errno_text(&e)));
    let (tmp, mut f) = create_temp(&dir).map_err(|(name, e)| {
        LintError::new(format!(
            "could not write {}: no temporary file can be made in its directory, so the file was left as it was: {}",
            go_quote(&path),
            gopath::path_error("open", &name, &e)
        ))
    })?;
    let r = (|| {
        f.write_all(b).map_err(wrap)?;
        f.sync_all().map_err(wrap)?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // `Mode().Perm()`: the bits of the permissions, without setuid, setgid and sticky
            let perm = mode.map_or(0o644, |m| m.mode() & 0o777);
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(perm)).map_err(wrap)?;
        }
        #[cfg(not(unix))]
        if let Some(perm) = mode {
            std::fs::set_permissions(&tmp, perm).map_err(wrap)?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| {
            LintError::new(format!(
                "could not write {}, which was left as it was: {}",
                go_quote(&path),
                gopath::errno_text(&e)
            ))
        })
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(all(test, unix))]
mod mode_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn mode(p: &str) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn the_temporary_file_is_private_and_the_mode_is_kept() {
        let d = std::env::temp_dir().join(format!("arbitre-baseline-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let dir = d.to_string_lossy().into_owned();

        // The new content is never readable by others, whatever the umask: os.CreateTemp makes the file 0600
        let (tmp, _f) = create_temp(&dir).unwrap();
        assert_eq!(mode(&tmp), 0o600);
        std::fs::remove_file(&tmp).unwrap();

        // The file keeps the bits of its permissions (Mode().Perm()), without setuid
        let file = gopath::join(&[&dir, "baseline.json"]);
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_file_keeping_mode(&file, b"new").unwrap();
        assert_eq!((std::fs::read_to_string(&file).unwrap().as_str(), mode(&file)), ("new", 0o640));
        // Setuid needs privileges in some sandboxes (EPERM), where only the plain bits are checked
        match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o4700)) {
            Ok(()) => {
                write_file_keeping_mode(&file, b"newer").unwrap();
                assert_eq!(mode(&file), 0o700);
            }
            // EPERM (1), not EACCES, which `PermissionDenied` also covers
            Err(e) if e.raw_os_error() == Some(1) => {}
            Err(e) => panic!("{e}"),
        }

        // A new file is 0644, as in v2
        let new = gopath::join(&[&dir, "new.json"]);
        write_file_keeping_mode(&new, b"x").unwrap();
        assert_eq!(mode(&new), 0o644);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn writing_keeps_the_entries_of_the_rules_which_did_not_run() {
        let d = std::env::temp_dir().join(format!("arbitre-baseline-unported-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
        let root = d.to_string_lossy().into_owned();
        std::fs::write(
            d.join(".github/workflows/ci.yml"),
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        )
        .unwrap();
        std::fs::write(d.join(".github/workflows/actions.lock"), "").unwrap();
        let path = gopath::join(&[&root, DEFAULT_BASELINE_FILE]);
        let entry = |file: &str, rule: &str| BaselineEntry {
            file: file.to_string(),
            rule: rule.to_string(),
            fingerprint: format!("{rule}-fp"),
            context: format!("{rule}-ctx"),
            message: "m".to_string(),
            ..Default::default()
        };
        let old = Baseline {
            version: arbitre_config::baseline::BASELINE_VERSION,
            entries: vec![
                entry(".github/workflows/actions.lock", "actions-lock"),
                entry(".github/workflows/ci.yml", "actions-lock"),
                entry(".github/workflows/ci.yml", "workflow-syntax"),
                entry(".github/workflows/gone.yml", "actions-lock"),
            ],
        };
        let rules = |files: &[String]| {
            std::fs::write(&path, old.marshal()).unwrap();
            let opts = super::super::LinterOptions { working_dir: root.clone(), ..Default::default() };
            let mut l = Linter::new(crate::output::Output::discard(), crate::output::Output::discard(), opts).unwrap();
            // A rule which the port does not have, whatever the step of the port
            l.unported = BTreeSet::from(["actions-lock".to_string()]);
            l.write_baseline(files, "").unwrap();
            let bl = read_baseline_file(&path).unwrap();
            // The entries of the old baseline only: the rules the port has may find something in ci.yml
            bl.entries
                .iter()
                .filter(|e| e.fingerprint.ends_with("-fp"))
                .map(|e| format!("{} {}", e.file, e.rule))
                .collect::<Vec<_>>()
        };
        // The entries of the rule which did not run are kept, in the files which still exist; the others are
        // refreshed
        let kept = [".github/workflows/actions.lock actions-lock", ".github/workflows/ci.yml actions-lock"];
        assert_eq!(rules(&[]), kept);
        let files = [".github/workflows/ci.yml", ".github/workflows/actions.lock"].map(|f| gopath::join(&[&root, f]));
        assert_eq!(rules(&files), kept);
        // A file which this run does not lint keeps all its entries, as in v2
        let files = [gopath::join(&[&root, ".github/workflows/actions.lock"])];
        assert_eq!(
            rules(&files),
            [
                ".github/workflows/actions.lock actions-lock",
                ".github/workflows/ci.yml actions-lock",
                ".github/workflows/ci.yml workflow-syntax"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `toolUnavailable`: the external command of the rule cannot run, so the rule checked no script in this run.
fn tool_unavailable(cmd: &str) -> bool {
    cmd.is_empty() || arbitre_rules::external::look_path(cmd).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linter::LinterOptions;
    use crate::output::Output;

    #[test]
    fn external_rules_without_their_tool_did_not_run_as_is() {
        let linter = |shellcheck: &str, pyflakes: &str| {
            let opts = LinterOptions {
                shellcheck: shellcheck.to_string(),
                pyflakes: pyflakes.to_string(),
                ..Default::default()
            };
            Linter::new(Output::discard(), Output::discard(), opts).unwrap()
        };
        // an empty command turns the tool off; a missing one cannot run: their baseline entries are not unused
        let off = linter("", "");
        assert!(!off.rule_ran_as_is("shellcheck", &None));
        assert!(!off.rule_ran_as_is("pyflakes", &None));
        assert!(off.rule_ran_as_is("missing-action-input", &None));
        let missing = linter("/nonexistent/dir/shellcheck", "/nonexistent/dir/pyflakes");
        assert!(!missing.rule_ran_as_is("shellcheck", &None));
        assert!(!missing.rule_ran_as_is("pyflakes", &None));
        // a command that runs: the rule ran
        if let Ok(sh) = arbitre_rules::external::look_path("sh") {
            assert!(linter(&sh, "").rule_ran_as_is("shellcheck", &None));
        }
    }
}
