//! The port of external_tools.go: whether the external linters (shellcheck, pyflakes and node) were found, and how many
//! scripts they checked or could not check. Without it a missing shellcheck is silent: the run succeeds and the
//! scripts are not checked at all (actionlint#189).

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::process::resolve_external_command;

/// `ExternalToolRan`: the tool was found and used for the scripts of the run.
pub const EXTERNAL_TOOL_RAN: &str = "ran";
/// `ExternalToolNotFound`: the tool was not found, so its scripts were not checked.
pub const EXTERNAL_TOOL_NOT_FOUND: &str = "not found";
/// `ExternalToolDisabled`: the tool was turned off with an empty command.
pub const EXTERNAL_TOOL_DISABLED: &str = "disabled";

/// `ExternalToolStatus`: what happened to one external linter during a run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolStatus {
    /// "ran", "not found" or "disabled".
    pub status: String,
    /// The command the run was configured with.
    pub command: String,
    /// The number of scripts the tool checked.
    pub scripts: usize,
    /// The number of scripts the tool would have checked if it had run.
    pub skipped_scripts: usize,
}

/// `externalTool`: the state of one external linter in a run. The rules of every file update it concurrently.
#[derive(Debug, Default)]
pub struct ExternalTool {
    /// "shellcheck", "pyflakes" or "node".
    pub name: &'static str,
    pub command: String,
    /// The command was asked for explicitly: the linter already failed when it cannot be found.
    pub required: bool,
    /// What the tool checks, for the note: "shell script".
    pub kind: &'static str,
    /// The name of the tool in the note when the bare name is not enough ("node 20 or later").
    pub what: &'static str,
    /// How to skip the tool on purpose when there is no command line option for it.
    pub off: &'static str,
    /// Empty until a factory looked for the command.
    status: Mutex<&'static str>,
    scripts: AtomicUsize,
    skipped: AtomicUsize,
}

impl ExternalTool {
    fn new(name: &'static str, command: &str, required: bool, kind: &'static str) -> ExternalTool {
        ExternalTool { name, command: command.to_string(), required, kind, ..Default::default() }
    }

    fn set_status(&self, s: &'static str) {
        *self.status.lock().unwrap() = s;
    }

    /// `found`.
    pub fn found(&self) {
        self.set_status(EXTERNAL_TOOL_RAN);
    }

    /// `missing`.
    pub fn missing(&self) {
        self.set_status(EXTERNAL_TOOL_NOT_FOUND);
    }

    /// `disabled`.
    pub fn disabled(&self) {
        self.set_status(EXTERNAL_TOOL_DISABLED);
    }

    /// `checked`: counts a script which the tool is run for.
    pub fn checked(&self) {
        self.scripts.fetch_add(1, Ordering::Relaxed);
    }

    /// `skip`: counts a script which the tool would have checked, if it were available.
    pub fn skip(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// `snapshot`: the status, or `None` when no rule looked for the tool.
    pub fn snapshot(&self) -> Option<ToolStatus> {
        let s = *self.status.lock().unwrap();
        if s.is_empty() {
            return None;
        }
        Some(ToolStatus {
            status: s.to_string(),
            command: self.command.clone(),
            scripts: self.scripts.load(Ordering::Relaxed),
            skipped_scripts: self.skipped.load(Ordering::Relaxed),
        })
    }

    /// `note`: the line of the log when the tool was not found and so some scripts were not checked. A tool that was
    /// disabled or asked for explicitly says nothing: the user decided, or the run has failed.
    pub fn note(&self) -> Option<String> {
        let s = self.snapshot()?;
        if s.status != EXTERNAL_TOOL_NOT_FOUND || s.skipped_scripts == 0 || self.required {
            return None;
        }
        let what = if self.what.is_empty() { self.name.to_string() } else { self.what.to_string() };
        let off = if self.off.is_empty() {
            format!("pass --{}= to skip it on purpose", self.name)
        } else {
            self.off.to_string()
        };
        Some(format!(
            "{what} was not found, so it did not check {}. install it, or {off}",
            count_noun(s.skipped_scripts, self.kind)
        ))
    }

    /// A tool with the same settings and counters of its own.
    fn fresh(&self) -> ExternalTool {
        ExternalTool {
            name: self.name,
            command: self.command.clone(),
            required: self.required,
            kind: self.kind,
            what: self.what,
            off: self.off,
            ..Default::default()
        }
    }
}

/// `countNoun` of format_summary.go.
fn count_noun(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("{n} {noun}")
    } else if let Some(stem) = noun.strip_suffix('y') {
        format!("{n} {stem}ies")
    } else {
        format!("{n} {noun}s")
    }
}

/// `externalTools`: the external linters of a run.
#[derive(Debug)]
pub struct ExternalTools {
    pub shellcheck: Arc<ExternalTool>,
    pub pyflakes: Arc<ExternalTool>,
    /// Runs the check of github-script-syntax; it has no command line option.
    pub node: Arc<ExternalTool>,
    /// The files which the totals already have: a file counts once per run.
    seen: Mutex<HashSet<String>>,
}

impl Default for ExternalTools {
    /// The tools of a run without commands.
    fn default() -> ExternalTools {
        ExternalTools::new("", false, "", false, "")
    }
}

impl ExternalTools {
    /// `newExternalTools`: the commands of shellcheck and pyflakes, whether each was asked for explicitly, and ruff,
    /// which checks the Python scripts instead of pyflakes when it is given.
    pub fn new(
        shellcheck: &str,
        shellcheck_required: bool,
        pyflakes: &str,
        pyflakes_required: bool,
        ruff: &str,
    ) -> ExternalTools {
        let py = if ruff.is_empty() { pyflakes } else { ruff };
        let mut node = ExternalTool::new("node", "node", false, "JavaScript script");
        node.what = "node 20 or later";
        node.off = "turn the check off with \"rules: {github-script-syntax: off}\" in the configuration";
        ExternalTools {
            shellcheck: Arc::new(ExternalTool::new("shellcheck", shellcheck, shellcheck_required, "shell script")),
            pyflakes: Arc::new(ExternalTool::new(
                "pyflakes",
                py,
                pyflakes_required && ruff.is_empty(),
                "Python script",
            )),
            node: Arc::new(node),
            seen: Mutex::new(HashSet::new()),
        }
    }

    fn all(&self) -> [&Arc<ExternalTool>; 3] {
        [&self.shellcheck, &self.pyflakes, &self.node]
    }

    /// `forCheck`: the tracking for the check of one file, with counters of its own, which [`ExternalTools::record`]
    /// puts into the totals when the check is over.
    pub fn for_check(&self) -> ExternalTools {
        ExternalTools {
            shellcheck: Arc::new(self.shellcheck.fresh()),
            pyflakes: Arc::new(self.pyflakes.fresh()),
            node: Arc::new(self.node.fresh()),
            seen: Mutex::new(HashSet::new()),
        }
    }

    /// `record`: adds what the check of the file saw to the totals, unless an earlier check of the same file did.
    pub fn record(&self, path: &str, check: &ExternalTools) {
        if !self.seen.lock().unwrap().insert(path.to_string()) {
            return;
        }
        for (total, one) in self.all().into_iter().zip(check.all()) {
            if let Some(s) = one.snapshot() {
                *total.status.lock().unwrap() = *one.status.lock().unwrap();
                total.scripts.fetch_add(s.scripts, Ordering::Relaxed);
                total.skipped.fetch_add(s.skipped_scripts, Ordering::Relaxed);
            }
        }
    }

    /// `tool`: the tracking of the external linter.
    pub fn tool(&self, name: &str) -> Option<Arc<ExternalTool>> {
        match name {
            "shellcheck" => Some(self.shellcheck.clone()),
            "pyflakes" => Some(self.pyflakes.clone()),
            "node" => Some(self.node.clone()),
            _ => None,
        }
    }

    /// `statuses`: the status of the tools which some script needed. A tool with nothing to check, or turned off on
    /// purpose, is left out.
    pub fn statuses(&self) -> BTreeMap<String, ToolStatus> {
        let mut ret = BTreeMap::new();
        for t in self.all() {
            if let Some(s) = t.snapshot()
                && s.status != EXTERNAL_TOOL_DISABLED
                && s.scripts + s.skipped_scripts > 0
            {
                ret.insert(t.name.to_string(), s);
            }
        }
        ret
    }

    /// `notes`: the notes about the tools that were not found.
    pub fn notes(&self) -> Vec<String> {
        self.all().into_iter().filter_map(|t| t.note()).collect()
    }

    /// `checkRequired`: fails when a command that was asked for explicitly cannot be run, so that a typo in the path
    /// of --shellcheck does not turn the integration off without a word.
    pub fn check_required(&self) -> Result<(), String> {
        for t in [&self.shellcheck, &self.pyflakes] {
            if !t.required || t.command.is_empty() {
                continue;
            }
            if let Err(e) = resolve_external_command(&t.command) {
                return Err(format!(
                    "--{}={}: the command was not found or is not executable ({e}). Fix the path, or pass --{}= to turn the {} integration off",
                    t.name, t.command, t.name, t.name
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_and_statuses() {
        let ts = ExternalTools::new("shellcheck", false, "pyflakes", false, "");
        assert!(ts.statuses().is_empty());
        let one = ts.for_check();
        one.shellcheck.missing();
        one.shellcheck.skip();
        one.shellcheck.skip();
        one.pyflakes.disabled();
        one.pyflakes.skip();
        one.node.missing();
        one.node.skip();
        ts.record("a.yaml", &one);
        ts.record("a.yaml", &one); // counted once per file
        let s = ts.statuses();
        assert_eq!(s.keys().collect::<Vec<_>>(), ["node", "shellcheck"]);
        assert_eq!(
            s["shellcheck"],
            ToolStatus {
                status: "not found".to_string(),
                command: "shellcheck".to_string(),
                scripts: 0,
                skipped_scripts: 2
            }
        );
        assert_eq!(
            ts.notes(),
            [
                "shellcheck was not found, so it did not check 2 shell scripts. install it, or pass --shellcheck= to skip it on purpose",
                "node 20 or later was not found, so it did not check 1 JavaScript script. install it, or turn the check off with \"rules: {github-script-syntax: off}\" in the configuration",
            ]
        );
    }

    #[test]
    fn ruff_is_the_command_of_the_python_scripts() {
        let ts = ExternalTools::new("", false, "pyflakes", true, "ruff");
        assert_eq!(ts.pyflakes.command, "ruff");
        assert!(!ts.pyflakes.required, "pyflakes is not needed when ruff replaces it");
        assert_eq!(ts.check_required(), Ok(()));
    }

    #[cfg(unix)]
    #[test]
    fn a_required_command_must_exist() {
        let ts = ExternalTools::new("/nonexistent/dir/shellcheck", true, "", false, "");
        let e = ts.check_required().unwrap_err();
        assert_eq!(
            e,
            "--shellcheck=/nonexistent/dir/shellcheck: the command was not found or is not executable (exec: \"/nonexistent/dir/shellcheck\": stat /nonexistent/dir/shellcheck: no such file or directory). Fix the path, or pass --shellcheck= to turn the shellcheck integration off"
        );
        // An empty command is off
        assert_eq!(ExternalTools::new("", true, "", true, "").check_required(), Ok(()));
    }
}
