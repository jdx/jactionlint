//! The port of rule_unlocked_install.go (with rule_unlocked_install_cooldown.go in [`cooldown`] and
//! rule_unlocked_install_scripts.go in [`scripts`]): installations in `run:` scripts that do not use a lock file.
//! Without one, the dependencies are resolved anew on every run, so a new (or compromised) release of any transitive
//! dependency reaches the workflow.
//!
//! It reports, with the one ID "unlocked-install":
//!
//! - `cargo install` without --locked. The flag is the documented way to use the Cargo.lock that the crate was
//!   published with. This is the one finding that has a fix (step 11).
//! - installs from a manifest that are not bound to the lock file of the repository: `npm install` instead of `npm
//!   ci`, `yarn install` without --immutable, `pnpm install --no-frozen-lockfile` and the same flag of `aube install`.
//!   They are reported when the repository has the lock file (the project root, or the working-directory of the
//!   step), because only then the lock file is being ignored.
//! - with the option "pedantic", the same installs without a lock file in the repository, `bun install` without a
//!   frozen lock file, `pip install -r` without hashes or constraints, npm, Yarn and bun installs that run the
//!   lifecycle scripts of the dependencies (for aube only the installs that allow every build), and installs of
//!   packages without a release-age cooldown.

mod cooldown;
mod scripts;
#[cfg(test)]
mod tests;

use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_shell::runscript::{Command, Install, Script, Word};
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Step, Str, Workflow, go_space};
use jactionlint_workflow::uses::UsesRef;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::repo_files::{RepoFiles, command_dirs, go_is_abs, go_is_local, go_join};
use crate::support::helpers::quote;
use crate::support::helpers::rule_enabled;
use crate::support::run_context::{AnalyzedRun, RunContext};
use crate::support::source::SourceIndex;

const ID: &str = "unlocked-install";

/// What the rule reads of a step of the job before the step it checks (`rule.job.Steps` in Go).
#[derive(Debug, Clone)]
struct JobStep {
    /// The identity of the step: its address in the syntax tree, which the visitor does not move (Go compares the
    /// pointers). Not its position, which an alias shares with its anchor.
    id: *const Step,
    /// The script of a `run:` step.
    run: Option<String>,
    /// The `version` input of a `pnpm/action-setup` step.
    pnpm_setup_version: Option<String>,
}

/// The parts of the job which the rule reads.
#[derive(Debug, Clone, Default)]
struct JobInfo {
    steps: Vec<JobStep>,
    /// `defaults.run.working-directory` of the job.
    working_directory: Option<Str>,
}

/// `RuleUnlockedInstall`.
pub struct RuleUnlockedInstall {
    base: RuleBase,
    ctx: RunContext,
    /// The source of the file, which the fix needs. `None`, then no fix is attached.
    src: Option<SourceIndex>,
    /// The root directory of the project, empty when the file is not in one.
    root: String,
    files: RepoFiles,
    /// `defaults.run.working-directory` of the workflow.
    wf_working_directory: Option<Str>,
    job: Option<JobInfo>,
}

impl RuleUnlockedInstall {
    /// `NewRuleUnlockedInstall`: the source is the content of the file; it is needed to build the fix and can be
    /// `None`, in which case no fix is attached. The root is the root directory of the project, where the lock files
    /// are looked up; it can be empty.
    pub fn new(src: Option<&[u8]>, root: &str) -> RuleUnlockedInstall {
        RuleUnlockedInstall {
            base: RuleBase::new(ID, "Checks for installations that are not bound to a lock file at \"run:\""),
            ctx: RunContext::default(),
            src: src.map(SourceIndex::new),
            root: root.to_string(),
            files: RepoFiles::default(),
            wf_working_directory: None,
            job: None,
        }
    }

    fn pedantic(&self) -> bool {
        self.base.pedantic(ID)
    }

    fn report(&mut self, a: &AnalyzedRun<'_>, c: &Command, msg: String) -> &mut jactionlint_core::Error {
        let (start, end) = a.command_range(c);
        let e = self.base.error_id_at(ID, start, msg);
        e.end_line = end.line;
        e.end_column = end.col;
        e
    }

    /// The working directory of the step for [`command_dirs`]: its own, else that of the job, else that of the
    /// workflow.
    fn working_directory<'s>(&'s self, step: &'s Step) -> Option<&'s Str> {
        let mut wd = self.wf_working_directory.as_ref();
        if let Some(j) = &self.job
            && let Some(w) = &j.working_directory
        {
            wd = Some(w);
        }
        if let Some(Exec::Run(run)) = &step.exec
            && let Some(w) = &run.working_directory
        {
            wd = Some(w);
        }
        wd
    }

    fn command_dirs(&self, step: &Step, s: &Script, c: &Command) -> Option<Vec<String>> {
        command_dirs(&self.root, self.working_directory(step), s, c)
    }

    /// The scripts of the steps of the job before the step, and whether the step is one of them (Go's loop that
    /// stops at `st == step`).
    fn steps_before(&self, step: &Step) -> (&[JobStep], bool) {
        let Some(j) = &self.job else { return (&[], false) };
        match j.steps.iter().position(|s| std::ptr::eq(s.id, step)) {
            Some(i) => (&j.steps[..i], true),
            None => (&j.steps, false),
        }
    }

    fn check_cargo(&mut self, a: &AnalyzedRun<'_>, c: &Command, inst: &Install) {
        if inst.ecosystem != "crates" || inst.verb != "install" || inst.locked || inst.packages.is_empty() {
            return;
        }
        let edit = c.positional.first().and_then(|w| self.insert_after(a, w, "install", " --locked"));
        let e = self.report(
            a,
            c,
            "\"cargo install\" without --locked builds with the newest dependencies that match the crate instead of the ones in its Cargo.lock, so a new release of any dependency reaches the workflow. add --locked".to_string(),
        );
        match edit {
            // The build can fail where it succeeded before, when the lock file of the crate is out of date, so the fix
            // is not applied unless it is asked for.
            Some(edit) => e.fix = Some(Fix { description: "Add --locked".to_string(), unsafe_: true, edits: vec![edit] }),
            // Only this finding has a fix: the others (npm, yarn, pnpm, bun, pip, aube) are advice
            None => {
                e.no_fix = Some(NoFix {
                    code: NoFixCode::UnsupportedShape,
                    reason: "the command is not written in a way the fix can edit exactly (quoted, or in a position the file does not show), add --locked by hand".to_string(),
                    option: String::new(),
                })
            }
        }
    }

    /// `insertAfter`: the edit which inserts text right after the word in the file. The word must be a plain, unquoted
    /// word with the given value, and the text of the file at the computed position must be that word: positions
    /// inside scalars that are not literal blocks can be off, and a wrong edit is worse than none.
    fn insert_after(&self, a: &AnalyzedRun<'_>, w: &Word, value: &str, text: &str) -> Option<TextEdit> {
        let src = self.src.as_ref()?;
        if w.raw != value || w.value != value {
            return None;
        }
        let p = a.with_origin(|s, o| s.position(o, w.loc.end));
        let off = src.offset(p.line, p.col)?;
        if off < value.len() || &src.src[off - value.len()..off] != value.as_bytes() {
            return None;
        }
        Some(TextEdit { start: off, end: off, new_text: text.to_string() })
    }

    /// `reportsInstall`: an install of a package manager that is not bound to the lock file is a finding: when the
    /// repository has one of the lock files, or when the pedantic findings are on.
    fn reports_install(&self, step: &Step, lock_files: &[&str]) -> bool {
        if self.pedantic() {
            return true;
        }
        if self.root.is_empty() {
            return false;
        }
        let mut dirs = vec![self.root.clone()];
        if let Some(Exec::Run(run)) = &step.exec
            && let Some(wd) = &run.working_directory
            && !wd.contains_expression()
        {
            let wd = wd.value.trim_matches(go_space);
            if !wd.is_empty() && !go_is_abs(wd) && go_is_local(wd) {
                dirs.push(go_join(&self.root, wd));
            }
        }
        dirs.iter().any(|d| lock_files.iter().any(|f| std::fs::metadata(go_join(d, f)).is_ok_and(|st| !st.is_dir())))
    }

    fn check_manifest(&mut self, step: &Step, a: &AnalyzedRun<'_>, c: &Command, inst: &Install) {
        match inst.ecosystem {
            "npm" => {
                if inst.run || inst.global || !inst.packages.is_empty() || !inst.requirements.is_empty() {
                    return;
                }
                if c.has_flag(&["--package-lock-only", "--lockfile-only"]) {
                    return;
                }
                let name = if inst.verb.is_empty() || (c.tool == "yarn" && c.sub(0).is_empty()) {
                    c.name.clone()
                } else {
                    format!("{} {}", c.name, inst.verb)
                };
                if c.tool == "pnpm" {
                    // pnpm freezes the lock file by default in CI, so only an explicit opt-out is reported
                    let f = c.flag(&["--frozen-lockfile"]);
                    if (c.has_flag(&["--no-frozen-lockfile"])
                        || f.and_then(|f| f.value.as_ref()).is_some_and(|v| v.value == "false"))
                        && self.reports_install(step, &["pnpm-lock.yaml"])
                    {
                        self.report(a, c, "\"pnpm install\" is told not to freeze the lock file, so it may update pnpm-lock.yaml instead of failing when it is out of date. pass --frozen-lockfile".to_string());
                    }
                    return;
                }
                if c.tool == "aube" {
                    // aube freezes the lock file by default when CI is set, which GitHub does on every runner, so
                    // only an explicit opt-out is reported. `aube ci` is always frozen.
                    if inst.verb != "install" {
                        return;
                    }
                    if let Some(opt) = aube_unfreeze(c)
                        && self.reports_install(step, AUBE_LOCK_FILES)
                    {
                        self.report(a, c, format!("{} is told not to freeze the lock file ({opt}), so it may update the lock file instead of failing when it is out of date. pass --frozen-lockfile or use `aube ci`", quote(&name)));
                    }
                    return;
                }
                if inst.locked {
                    return;
                }
                match c.tool.as_str() {
                    "npm" => {
                        if self.reports_install(step, &["package-lock.json", "npm-shrinkwrap.json"]) {
                            self.report(a, c, format!("{} resolves the dependencies again and may update the package-lock.json instead of failing when it is out of date. use `npm ci`", quote(&name)));
                        }
                    }
                    "yarn" => {
                        if self.reports_install(step, &["yarn.lock"]) {
                            self.report(a, c, format!("{} does not require the yarn.lock to be up to date in Yarn 1, and relies on the CI detection of Yarn 2+. pass `--immutable` (`--frozen-lockfile` for Yarn 1)", quote(&name)));
                        }
                    }
                    "bun" if self.pedantic() => {
                        self.report(a, c, format!("{} may update bun.lock instead of failing when it is out of date. use `bun ci` or pass `--frozen-lockfile`", quote(&name)));
                    }
                    _ => {}
                }
            }
            "pypi" => {
                if inst.run || inst.locked || inst.requirements.is_empty() || !inst.packages.is_empty() {
                    return;
                }
                if c.has_flag(&["-c", "--constraint"]) {
                    return;
                }
                if inst.verb != "install" {
                    return;
                }
                let cmd = if c.tool == "uv" {
                    "uv pip"
                } else if !c.name.starts_with("pip") {
                    "python -m pip"
                } else {
                    c.name.as_str()
                };
                let req: Vec<&str> = inst.requirements.iter().map(|r| r.value.as_str()).collect();
                if self.pedantic() {
                    let text = format!("{cmd} install -r {}", req.join(" -r "));
                    self.report(a, c, format!("{} installs a requirements file without hashes or constraints, so the transitive dependencies are resolved anew on every run. use a lock file with hashes (`pip-compile --generate-hashes`) and pass --require-hashes, or pin them with -c", quote(text.trim_matches(go_space))));
                }
            }
            _ => {}
        }
    }
}

/// `aubeLockFiles`: the lock files aube reads and writes (https://aube.sh/package-manager/lockfiles). It keeps the
/// format of the one the project has, so the repository is bound to a lock file when it has any of them.
const AUBE_LOCK_FILES: &[&str] =
    &["aube-lock.yaml", "pnpm-lock.yaml", "bun.lock", "yarn.lock", "npm-shrinkwrap.json", "package-lock.json"];

/// `aubeUnfreeze`: the flag that makes `aube install` resolve again and update the lock file although CI is set.
fn aube_unfreeze(c: &Command) -> Option<&'static str> {
    ["--no-frozen-lockfile", "--prefer-frozen-lockfile", "--fix-lockfile"].into_iter().find(|n| c.has_flag(&[n]))
}

impl Pass for RuleUnlockedInstall {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.wf_working_directory =
            n.defaults.as_ref().and_then(|d| d.run.as_ref()).and_then(|r| r.working_directory.clone());
        self.job = None;
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        let steps = n
            .steps
            .iter()
            .flatten()
            .map(|s| JobStep {
                id: s,
                run: match &s.exec {
                    Some(Exec::Run(ExecRun { run: Some(r), .. })) => Some(r.value.clone()),
                    _ => None,
                },
                pnpm_setup_version: match &s.exec {
                    Some(Exec::Action(e)) => e
                        .uses
                        .as_ref()
                        .filter(|u| UsesRef::parse(&u.value).canonical_name() == "pnpm/action-setup")
                        .and_then(|_| e.inputs.as_ref()?.get("version"))
                        .map(|i| i.value.value.clone()),
                    _ => None,
                },
            })
            .collect();
        self.job = Some(JobInfo {
            steps,
            working_directory: n
                .defaults
                .as_ref()
                .and_then(|d| d.run.as_ref())
                .and_then(|r| r.working_directory.clone()),
        });
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.job = None;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        for c in &a.script.commands {
            let Some(inst) = c.installs() else { continue };
            self.check_cargo(&a, c, inst);
            self.check_manifest(n, &a, c, inst);
            self.check_lifecycle_scripts(n, &a, c, inst);
            self.check_release_age(n, &a, c, inst);
        }
        Ok(())
    }
}

impl Rule for RuleUnlockedInstall {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), ID) {
            return Vec::new();
        }
        vec![Box::new(RuleUnlockedInstall::new(Some(env.src), env.project_root.unwrap_or_default()))]
    },
};
