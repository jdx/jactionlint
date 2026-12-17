//! The processes of the steps (step.go, envgh.go): their environment, their sandbox, the workflow commands they print
//! and the files they write to talk to the runner.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jactionlint_expr::eval::{self, Env};
use jactionlint_workflow::ast::{ExecRun, Float, Step, Str};

use crate::ctx::{Context, CtxError};
use crate::engine::lock;
use crate::explain::explain_ref;
use crate::job::{JobRun, StepResult};
use crate::printer::{Label, Printer};
use crate::sandbox::{self, Io, Policy, RunError};
use crate::shell::{on_path, resolve_shell};
use crate::util::{in_dir, is_abs, join2, user_home};
use crate::value::get_str;
use crate::wfcmd::{Annotation, LineSink, parse_command, parse_key_values, read_file_command};

/// What receives the lines of a step.
pub(crate) type Emit = Arc<dyn Fn(&str) + Send + Sync>;

/// `fileSet`: the set of files a step writes to talk to the runner.
#[derive(Debug, Clone, Default)]
pub(crate) struct FileSet {
    pub(crate) dir: String,
    pub(crate) env: String,
    pub(crate) path: String,
    pub(crate) output: String,
    pub(crate) state: String,
    pub(crate) summary: String,
    pub(crate) event: String,
}

impl FileSet {
    pub(crate) fn writable(&self) -> Vec<String> {
        vec![self.env.clone(), self.path.clone(), self.output.clone(), self.state.clone(), self.summary.clone()]
    }
}

/// `effects`: what a step changes in the job, collected while it runs and applied when it is joined.
#[derive(Debug, Clone, Default)]
pub(crate) struct Effects {
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) env_keys: Vec<String>,
    pub(crate) path: Vec<String>,
    pub(crate) outputs: BTreeMap<String, String>,
    pub(crate) state: BTreeMap<String, String>,
    pub(crate) summary: String,
    pub(crate) warnings: Vec<String>,
    pub(crate) hint: String,
    pub(crate) errors: usize,
    pub(crate) notices: usize,
}

impl Effects {
    pub(crate) fn warn(&mut self, s: String) {
        self.warnings.push(s);
    }

    pub(crate) fn report(&self, pr: &Printer, indent: usize) {
        for w in &self.warnings {
            pr.note(indent, &format!("warning: {w}"));
        }
    }
}

/// `cmdState`: the state of the workflow-command parser of a step.
#[derive(Debug, Default)]
pub(crate) struct CmdState {
    /// Between ::stop-commands::TOKEN and ::TOKEN::.
    stop: String,
    /// The output mentions a permission error.
    denied: bool,
    not_found: bool,
}

/// `prepared`: what a process of a step needs besides its command line.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    pub(crate) files: FileSet,
    pub(crate) env: Vec<String>,
    pub(crate) final_path: String,
}

/// Writes the event file of the job unless it is already there as a regular file, which the steps of the job share.
/// A step in a job container can write to its directory, and the event file is made readable to the next step and
/// mounted into Docker actions, so a link or anything else that is not a regular file is replaced: through a link the
/// sandbox and the mount would expose the file it leads to. v2 keeps whatever is at that path.
fn ensure_event_file(p: &str, body: impl FnOnce() -> String) -> Result<(), String> {
    if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
        return Ok(());
    }
    // A `background: true` step and the next step can both get here: each writes a file of its own and renames it to
    // the path, which replaces a link or the file of the other (with the same content) in one step, so neither sees
    // the path missing half way
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = format!("{p}.tmp-{}-{n}", std::process::id());
    crate::util::write_new_file(&tmp, body().as_bytes(), 0o644)?;
    std::fs::rename(&tmp, p).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        crate::util::path_error("rename", p, &e)
    })
}

/// The names of the files of [`FileSet::writable`] in the directory of a step, in that order.
const STEP_FILES: [&str; 5] = ["env", "path", "output", "state", "summary.md"];

/// Makes the directory `name` of a step under `files` (the step files of the job) and the empty [`STEP_FILES`] in it.
/// A step in a job container can write to `files`, which is mounted into the container, and a `background: true`
/// step can do it while this runs, so on Unix it is all done through directory handles, without following a link:
/// a link or a file that a step left at `name` is removed, then the directory is opened (and made) by name once, and
/// the files are removed and created exclusively in that handle. A link put in the place of the directory after that
/// changes nothing: the files are made in the directory that was opened, never where the link leads, and a link put
/// back at `name` before the open makes it fail. Checking the path and then writing `files/name/env` by path
/// followed such a link, so the runner removed and wrote files of this machine. `between` runs once the directory is
/// open, before the files are made (a test swaps the directory there). Elsewhere steps do not run, and the files are
/// made by path.
fn make_step_files(files: &str, name: &str, between: impl FnOnce()) -> Result<(), String> {
    use crate::util::path_error;
    let dir = join2(files, name);
    #[cfg(unix)]
    {
        use crate::util::BeneathDir;
        let root = BeneathDir::open(files, "", false).map_err(|e| path_error("open", files, &e))?;
        let d = match root.open_beneath(name, true) {
            Ok(d) => d,
            // not a directory: a link (removed, not followed) or a file, and the directory is made anew
            Err(e) => match root.unlink(name) {
                Ok(()) => root.open_beneath(name, true).map_err(|e| path_error("mkdir", &dir, &e))?,
                Err(_) => return Err(path_error("mkdir", &dir, &e)),
            },
        };
        between();
        for f in STEP_FILES {
            // whatever a step left at the name is removed; a directory is not, and the create then fails
            let _ = d.unlink(f);
            d.create_file(f, 0o600, true).map_err(|e| path_error("open", &join2(&dir, f), &e))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
            std::fs::remove_file(&dir).map_err(|e| path_error("remove", &dir, &e))?;
        }
        crate::util::mkdir_all(&dir)?;
        between();
        for f in STEP_FILES {
            crate::util::write_new_file(&join2(&dir, f), b"", 0o600)?;
        }
        Ok(())
    }
}

fn path_list_sep() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

impl JobRun {
    /// `newFileSet`.
    pub(crate) fn new_file_set(&self, n: &Label) -> Result<FileSet, String> {
        let name = n.0.replace(' ', "-");
        let dir = join2(&self.rd.files, &name);
        make_step_files(&self.rd.files, &name, || {})?;
        let [env, path, output, state, summary] = STEP_FILES.map(|f| join2(&dir, f));
        let f = FileSet { event: join2(&self.rd.files, "event.json"), env, path, output, state, summary, dir };
        ensure_event_file(&f.event, || {
            let ev = match self.env.contexts.get("github") {
                Some(eval::Value::Object(m)) => m.get("event").cloned().unwrap_or(eval::Value::Null),
                _ => eval::Value::Null,
            };
            crate::value::go_json(&ev).unwrap_or_default()
        })?;
        Ok(f)
    }

    /// `githubEnv`: the GITHUB_* and RUNNER_* variables of a step.
    pub(crate) fn github_env(&self, files: &FileSet) -> BTreeMap<String, String> {
        let gh = self.env.contexts.get("github").cloned().unwrap_or(eval::Value::Null);
        let r = self.env.contexts.get("runner").cloned().unwrap_or(eval::Value::Null);
        let s = |k: &str| match &gh {
            eval::Value::Object(m) => m.get(k).map_or(String::new(), eval::to_string),
            _ => String::new(),
        };
        let rs = |k: &str| match &r {
            eval::Value::Object(m) => m.get(k).map_or(String::new(), eval::to_string),
            _ => String::new(),
        };
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in [
            ("GITHUB_ACTION", String::new()),
            ("GITHUB_ACTIONS", "true".to_string()),
            ("GITHUB_ACTOR", s("actor")),
            ("GITHUB_ACTOR_ID", s("actor_id")),
            ("GITHUB_API_URL", s("api_url")),
            ("GITHUB_BASE_REF", s("base_ref")),
            ("GITHUB_ENV", files.env.clone()),
            ("GITHUB_EVENT_NAME", s("event_name")),
            ("GITHUB_EVENT_PATH", files.event.clone()),
            ("GITHUB_GRAPHQL_URL", s("graphql_url")),
            ("GITHUB_HEAD_REF", s("head_ref")),
            ("GITHUB_JOB", self.pj.id.clone()),
            ("GITHUB_OUTPUT", files.output.clone()),
            ("GITHUB_PATH", files.path.clone()),
            ("GITHUB_REF", s("ref")),
            ("GITHUB_REF_NAME", s("ref_name")),
            ("GITHUB_REF_PROTECTED", "false".to_string()),
            ("GITHUB_REF_TYPE", s("ref_type")),
            ("GITHUB_REPOSITORY", s("repository")),
            ("GITHUB_REPOSITORY_ID", s("repository_id")),
            ("GITHUB_REPOSITORY_OWNER", s("repository_owner")),
            ("GITHUB_RETENTION_DAYS", s("retention_days")),
            ("GITHUB_RUN_ATTEMPT", s("run_attempt")),
            ("GITHUB_RUN_ID", s("run_id")),
            ("GITHUB_RUN_NUMBER", s("run_number")),
            ("GITHUB_SERVER_URL", s("server_url")),
            ("GITHUB_SHA", s("sha")),
            ("GITHUB_STATE", files.state.clone()),
            ("GITHUB_STEP_SUMMARY", files.summary.clone()),
            ("GITHUB_TRIGGERING_ACTOR", s("triggering_actor")),
            ("GITHUB_WORKFLOW", s("workflow")),
            ("GITHUB_WORKFLOW_REF", s("workflow_ref")),
            ("GITHUB_WORKFLOW_SHA", s("workflow_sha")),
            ("GITHUB_WORKSPACE", self.work.clone()),
            ("RUNNER_ARCH", rs("arch")),
            ("RUNNER_ENVIRONMENT", rs("environment")),
            ("RUNNER_NAME", rs("name")),
            ("RUNNER_OS", rs("os")),
            ("RUNNER_TEMP", self.rd.temp.clone()),
            ("RUNNER_TOOL_CACHE", self.rd.tool_cache.clone()),
            ("GITHUB_SECRET_SOURCE", "None".to_string()),
        ] {
            if k.starts_with("GITHUB_") && v.is_empty() && k != "GITHUB_ACTION" {
                continue;
            }
            env.insert(k.to_string(), v);
        }
        env
    }

    /// `prepareEnv`: the environment of a process of a step: the defaults of the run directory, the GITHUB_* and
    /// RUNNER_* variables, then (workflow < job < GITHUB_ENV < step) env, and extra last: the INPUT_* and STATE_* of
    /// an action.
    pub(crate) fn prepare_env(
        &self,
        n: &Label,
        step: &Step,
        ev: &Env,
        extra: &BTreeMap<String, String>,
    ) -> Result<Prepared, String> {
        let cfg = self.e.cfg.clone();
        let files = self.new_file_set(n).map_err(|e| format!("cannot prepare the step files: {e}"))?;
        let mut merged = self.base_env.clone();
        for (k, v) in &lock(&self.shared).gh_env {
            merged.insert(k.clone(), v.clone());
        }
        let mut step_env = BTreeMap::new();
        self.add_env(&mut step_env, step.env.as_ref(), ev)?;
        merged.extend(step_env);
        let mut all = self.rd.base_env();
        all.extend(self.github_env(&files));
        if cfg.debug {
            all.insert("RUNNER_DEBUG".into(), "1".into());
        }
        all.extend(merged);
        all.extend(self.e.shared.cache_env.clone());
        if let Some(p) = &cfg.proxy {
            all.extend(p.env());
        }
        all.extend(extra.clone());
        let parent = self.parent_env();
        let mut parent_path = String::new();
        for kv in &parent {
            if let Some(v) = kv.strip_prefix("PATH=") {
                parent_path = v.to_string();
            }
        }
        if let Some(v) = all.get("PATH") {
            parent_path = v.clone();
        }
        let final_path = self.path_with(&parent_path);
        all.insert("PATH".into(), final_path.clone());
        let mut pass: Vec<&str> = sandbox::DEFAULT_PASS_ENV.to_vec();
        pass.extend(cfg.pass_env.iter().map(String::as_str));
        let env = sandbox::scrub_env(&parent, &pass, &all);
        Ok(Prepared { files, env, final_path })
    }

    /// `execRun`: runs a `run:` step.
    pub(crate) fn exec_run(
        &self,
        n: &Label,
        step: &Step,
        ex: &ExecRun,
        ev: &Env,
        emit: Emit,
        ctx: &Context,
    ) -> (StepResult, Effects) {
        let fail = |note: String| {
            emit(&format!("error: {note}"));
            (StepResult::of("failure", note), Effects::default())
        };
        let run = ex.run.as_ref().map_or("", |r| r.value.as_str());
        let script = match self.interp(ev, run) {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let pr = match self.prepare_env(n, step, ev, &self.action_env()) {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        let mut shell_name = self.default_shell.clone();
        if let Some(s) = &ex.shell {
            shell_name = s.value.clone();
        }
        let shell_name = match self.interp(ev, &shell_name) {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let dirs = sandbox::path_dirs(&pr.final_path);
        let spec = match resolve_shell(&shell_name, &|name: &str| on_path(&dirs, name)) {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let mut wd = self.default_workdir.clone();
        if let Some(w) = &ex.working_directory {
            wd = w.value.clone();
        }
        let wd = match self.interp(ev, &wd) {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        let mut dir = self.work.clone();
        if !wd.is_empty() {
            dir = if is_abs(&wd) { wd.clone() } else { join2(&self.work, &wd) };
        }
        if !std::fs::metadata(&dir).is_ok_and(|m| m.is_dir()) {
            return fail(format!("the working directory {wd} does not exist"));
        }
        let script_path = join2(&self.rd.temp, &format!("{}{}", n.0.replace(' ', "-"), spec.ext));
        let body = format!("{}{script}{}", spec.prelude, spec.postlude);
        // RUNNER_TEMP is writable by the steps, so an earlier step may have left a link at this path
        if let Err(e) = crate::util::write_new_file(&script_path, body.as_bytes(), 0o600) {
            return fail(format!("cannot write the script: {e}"));
        }
        self.launch(n, Some(step), &pr, spec.command(&script_path), &dir, &[], emit, ctx)
    }

    /// What `node --version` prints for the node at `bin`, run as a step would run it: in the sandbox of the step (or
    /// as the step runs without one) and with its environment. A step can put any program named node on the PATH
    /// with GITHUB_PATH, so the probe must not run it with the rights and the variables of the runner. v2 runs it
    /// directly.
    pub(crate) fn node_version(&self, pr: &Prepared, bin: &std::path::Path, ctx: &Context) -> Result<String, String> {
        let mut pol = self.policy_for(&pr.files, &self.work, &pr.final_path);
        pol.argv = vec![bin.to_string_lossy().into_owned(), "--version".to_string()];
        pol.env = pr.env.clone();
        pol.dir = self.work.clone();
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let io = Io { stdin: None, stdout: Some(out.clone() as sandbox::Output), stderr: None };
        let r = if self.e.cfg.sandbox { sandbox::run(ctx, &pol, io) } else { sandbox::run_unrestricted(ctx, &pol, io) };
        match r {
            Ok(0) => Ok(String::from_utf8_lossy(&lock(&out)).trim().to_string()),
            Ok(code) => Err(format!("exit status {code}")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// `launch`: starts a process of a step in the sandbox and collects its output, its exit status and the files it
    /// wrote.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch(
        &self,
        n: &Label,
        step: Option<&Step>,
        pr: &Prepared,
        argv: Vec<String>,
        dir: &str,
        extra_read: &[String],
        emit: Emit,
        ctx: &Context,
    ) -> (StepResult, Effects) {
        self.launch_policy(n, step, pr, argv, dir, extra_read, None, emit, ctx)
    }

    /// `launchPolicy`: launch, optionally with a policy that is run as it is (a Docker action: the engine command
    /// line).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_policy(
        &self,
        _n: &Label,
        step: Option<&Step>,
        pr: &Prepared,
        argv: Vec<String>,
        dir: &str,
        extra_read: &[String],
        direct: Option<&Policy>,
        emit: Emit,
        ctx: &Context,
    ) -> (StepResult, Effects) {
        let e = self.e.clone();
        let cfg = e.cfg.clone();
        let eff = Arc::new(Mutex::new(Effects::default()));

        let mut pol = self.policy_for(&pr.files, dir, &pr.final_path);
        pol.read.extend(extra_read.iter().cloned());
        pol.exec.extend(self.action_dirs());
        pol.argv = argv;
        pol.env = pr.env.clone();
        pol.dir = dir.to_string();

        let timeout = step.map_or(Duration::ZERO, step_timeout);
        let sctx = if timeout > Duration::ZERO { ctx.with_timeout(timeout) } else { ctx.clone() };

        let cs = Arc::new(Mutex::new(CmdState::default()));
        let masked: Emit = {
            let (emit, masker) = (emit.clone(), e.masker.clone());
            Arc::new(move |l: &str| emit(&masker.mask(l)))
        };
        let stdout = {
            let (cs, masked, eff, e) = (cs.clone(), masked.clone(), eff.clone(), e.clone());
            Arc::new(Mutex::new(LineSink::new(move |l: &str| {
                on_stdout(&e, &mut lock(&cs), l, &masked, &mut lock(&eff));
            })))
        };
        let stderr = {
            let (cs, masked) = (cs.clone(), masked.clone());
            Arc::new(Mutex::new(LineSink::new(move |l: &str| {
                note_denied(&mut lock(&cs), l);
                masked(l);
            })))
        };
        let io = || Io {
            stdin: None,
            stdout: Some(stdout.clone() as sandbox::Output),
            stderr: Some(stderr.clone() as sandbox::Output),
        };

        let r: Result<i32, RunError> = if let Some(d) = direct {
            sandbox::run_unrestricted(&sctx, d, io())
        } else if self.in_ctr() {
            let ctr = self.ctr.as_ref().expect("in a container");
            let r = match ctr.exec_policy(&pol, dir) {
                Ok(epol) => sandbox::run_unrestricted(&sctx, &epol, io()),
                Err(err) => Err(RunError::Io(std::io::Error::other(err))),
            };
            if sctx.is_done() {
                // the command may still run inside the container: stop what is left before the next step. The
                // `kill` is the image's: a fresh deadline keeps one that hangs from holding up the step, and the
                // removal of the containers after the job
                let kctx = Context::background().with_timeout(crate::containers::exec_kill_timeout());
                let _ = ctr.eng.output(&kctx, &["exec", &ctr.name, "kill", "-KILL", "-1"]);
                kctx.cancel();
            }
            r
        } else if cfg.sandbox {
            sandbox::run(&sctx, &pol, io())
        } else {
            sandbox::run_unrestricted(&sctx, &pol, io())
        };
        lock(&stdout).close();
        lock(&stderr).close();

        let mut eff = std::mem::take(&mut *lock(&eff));
        let cs = std::mem::take(&mut *lock(&cs));
        let mut res = StepResult::of("success", "");
        match r {
            Err(RunError::Setup(reason)) => {
                let msg = RunError::Setup(reason).to_string();
                emit(&format!("error: {msg}"));
                res = StepResult::of("failure", msg);
                if cfg.sandbox {
                    eff.hint = format!(
                        "the step did not start because the sandbox could not be applied. Run jactionlint run --check-sandbox, or use --sandbox=off to run without it{}",
                        explain_ref("sandbox-unavailable")
                    );
                }
            }
            Err(err) => res = StepResult::of("failure", err.to_string()),
            Ok(_) if sctx.err() == Some(CtxError::DeadlineExceeded) && !ctx.is_done() && timeout > Duration::ZERO => {
                res = StepResult::of(
                    "failure",
                    format!("timed out after {} minutes", eval::format_number(timeout.as_secs_f64() / 60.0)),
                );
            }
            Ok(_) if ctx.is_done() => res = StepResult::of("cancelled", ""),
            Ok(code) if code != 0 => res = StepResult::of("failure", format!("exit status {code}")),
            Ok(_) => {}
        }
        if res.outcome == "failure" && eff.hint.is_empty() {
            if cs.denied && cfg.sandbox {
                eff.hint = format!(
                    "the sandbox only lets a step write to its workspace copy, home, temp directories and /tmp, and read the system directories and PATH. Add a directory with --allow-read DIR or --allow-write DIR, or use --sandbox=off{}",
                    explain_ref("sandbox-denied")
                );
            } else if cs.not_found {
                eff.hint = "a program was not found. Steps see only PATH from your shell plus the tools that the steps install; run the setup step, or check that the tool is on PATH (--check-sandbox lists what a step may use)".to_string();
            }
        }
        self.collect(&pr.files, &mut eff);
        (res, eff)
    }

    /// `collect`: reads the files a finished step wrote.
    pub(crate) fn collect(&self, files: &FileSet, eff: &mut Effects) {
        let read = |eff: &mut Effects, path: &str| match read_file_command(path) {
            Ok(s) => s,
            Err(e) => {
                eff.warn(e);
                String::new()
            }
        };
        let text = read(eff, &files.env);
        if !text.is_empty() {
            let (keys, vals, err) = parse_key_values(&text);
            if let Some(err) = err {
                eff.warn(format!("GITHUB_ENV: {err}"));
            }
            for k in keys {
                if sandbox::is_dangerous_env(&k) {
                    eff.warn(format!(
                        "GITHUB_ENV: {k} is not allowed to be set for later steps (it changes what code a program loads){}",
                        explain_ref("github-env-refused")
                    ));
                    continue;
                }
                if !eff.env.contains_key(&k) {
                    eff.env_keys.push(k.clone());
                }
                let v = vals.get(&k).cloned().unwrap_or_default();
                eff.env.insert(k, v);
            }
        }
        let text = read(eff, &files.path);
        if !text.is_empty() {
            for p in text.replace("\r\n", "\n").split('\n') {
                let mut p = crate::util::trim_space(p).to_string();
                if p.is_empty() {
                    continue;
                }
                if !is_abs(&p) {
                    p = join2(&self.work, &p);
                }
                if !self.path_allowed(&p) {
                    eff.warn(format!(
                        "GITHUB_PATH: {p} is outside the directories a step may run programs from, so it was not added{}",
                        explain_ref("github-env-refused")
                    ));
                    continue;
                }
                eff.path.push(crate::util::clean(&p));
            }
        }
        let text = read(eff, &files.output);
        if !text.is_empty() {
            let (keys, vals, err) = parse_key_values(&text);
            if let Some(err) = err {
                eff.warn(format!("GITHUB_OUTPUT: {err}"));
            }
            for k in keys {
                let v = vals.get(&k).cloned().unwrap_or_default();
                eff.outputs.insert(k, v);
            }
        }
        let text = read(eff, &files.state);
        if !text.is_empty() {
            let (keys, vals, _) = parse_key_values(&text);
            for k in keys {
                let v = vals.get(&k).cloned().unwrap_or_default();
                eff.state.insert(k, v);
            }
        }
        eff.summary = read(eff, &files.summary);
        if !eff.summary.is_empty() {
            eff.summary = self.e.masker.mask(&eff.summary);
        }
    }

    /// `pathAllowed`: whether a step could run programs from the directory: it is under the workspace, the home, the
    /// temp or tool cache directories, or a directory the default policy lets it execute from.
    pub(crate) fn path_allowed(&self, p: &str) -> bool {
        let pol = sandbox::default_policy(&sandbox::Options {
            workspace: self.work.clone(),
            home: self.rd.home.clone(),
            temp: self.rd.temp.clone(),
            tool_cache: self.rd.tool_cache.clone(),
            path_dirs: sandbox::path_dirs(&std::env::var("PATH").unwrap_or_default()),
            real_home: user_home(),
            extra_read: self.e.cfg.allow_read.clone(),
            extra_write: self.e.cfg.allow_write.clone(),
            ..Default::default()
        });
        let p = crate::util::eval_symlinks(p).unwrap_or_else(|| p.to_string());
        for list in [&pol.exec, &pol.write] {
            for d in list {
                let d = crate::util::eval_symlinks(d).unwrap_or_else(|| d.clone());
                if in_dir(&d, &p) {
                    return true;
                }
            }
        }
        false
    }
}

/// `noteDenied`.
fn note_denied(cs: &mut CmdState, line: &str) {
    let l = crate::util::lower(line);
    if l.contains("permission denied") || l.contains("operation not permitted") || l.contains("read-only file system") {
        cs.denied = true;
    }
    if l.contains("command not found") {
        cs.not_found = true;
    }
}

/// `onStdout`: interprets a line of the standard output of a step: a workflow command, or text to show.
fn on_stdout(e: &crate::engine::Engine, cs: &mut CmdState, line: &str, emit: &Emit, eff: &mut Effects) {
    note_denied(cs, line);
    if !cs.stop.is_empty() {
        if line == format!("::{}::", cs.stop) {
            cs.stop.clear();
            return;
        }
        emit(line);
        return;
    }
    let Some(c) = parse_command(line) else {
        emit(line);
        return;
    };
    let prop = |k: &str| c.props.get(k).cloned().unwrap_or_default();
    match c.name.as_str() {
        "debug" => {
            if e.cfg.debug {
                emit(&format!("debug: {}", c.message));
            }
        }
        "error" | "warning" | "notice" => {
            let a = Annotation {
                level: c.name.clone(),
                title: prop("title"),
                file: prop("file"),
                line: prop("line"),
                col: prop("col"),
                msg: c.message.clone(),
            };
            emit(&a.to_string());
            if c.name == "error" {
                eff.errors += 1;
            } else {
                eff.notices += 1;
            }
        }
        "group" => emit(&format!("▼ {}", c.message)),
        "endgroup" => {}
        "add-mask" => e.masker.add(&c.message),
        "stop-commands" => cs.stop = c.message.clone(),
        "set-output" => {
            emit("warning: the set-output command is deprecated, write name=value to the file $GITHUB_OUTPUT instead");
            eff.outputs.insert(prop("name"), c.message.clone());
        }
        "save-state" => {
            eff.state.insert(prop("name"), c.message.clone());
        }
        "set-env" | "add-path" => emit(&format!(
            "error: the {} command is disabled, write to the file $GITHUB_ENV or $GITHUB_PATH instead{}",
            c.name,
            explain_ref("set-env-disabled")
        )),
        "echo" | "add-matcher" | "remove-matcher" => {}
        _ => emit(line),
    }
}

/// The value of a key of the github context, for the shims.
pub(crate) fn github_str(ev: &Env, key: &str) -> String {
    ev.contexts.get("github").map_or(String::new(), |g| get_str(g, key))
}

/// The separator of PATH.
#[allow(dead_code)]
pub(crate) fn path_sep() -> char {
    path_list_sep()
}

/// The `timeout-minutes` of a step, zero when it has none. One written as an expression must have been evaluated
/// with [`with_timeout_evaluated`] first; until then it counts as none.
pub(crate) fn step_timeout(step: &Step) -> Duration {
    match step.timeout_minutes.as_ref() {
        Some(t) if t.expression.is_none() && t.value > 0.0 => minutes(t.value),
        _ => Duration::ZERO,
    }
}

/// `step` with a `timeout-minutes` written as an expression replaced by its value, evaluated in `ev` (the step's
/// contexts), so that [`step_timeout`] gives it wherever the step runs: its script, its action, its post step. The
/// error of a value that is not a number greater than zero fails the step, as on GitHub.
pub(crate) fn with_timeout_evaluated<'a>(step: &'a Step, ev: &Env) -> Result<Cow<'a, Step>, String> {
    let Some(t) = step.timeout_minutes.as_ref() else { return Ok(Cow::Borrowed(step)) };
    let Some(x) = &t.expression else { return Ok(Cow::Borrowed(step)) };
    let value = eval_timeout_minutes(x, ev)?;
    let mut s = step.clone();
    s.timeout_minutes = Some(Float { value, expression: None, pos: t.pos });
    Ok(Cow::Owned(s))
}

/// A `timeout-minutes` written as an expression, evaluated in `ev`: a number greater than zero, as a literal one
/// must be (a fraction of a minute too). Another value is an error, which shows it as JSON: a string such as `"5"`
/// (`${{ env.LIMIT }}`) is not a number, as on GitHub, where `fromJSON` makes one of it.
pub(crate) fn eval_timeout_minutes(x: &Str, ev: &Env) -> Result<f64, String> {
    match ev.value_of(&x.value) {
        Ok(eval::Value::Number(n)) if n > 0.0 => Ok(n),
        Ok(v) => Err(format!(
            "timeout-minutes: {} is {}, not a number greater than zero",
            crate::util::trim_space(&x.value),
            eval::to_json(&v)
        )),
        Err(err) => Err(format!("timeout-minutes: {err}")),
    }
}

/// A `timeout-minutes` as a duration: zero for a negative value or NaN, and the longest duration for one too large
/// to hold (`1e300`), which `Duration::from_secs_f64` panics on. v2 converts with `time.Duration(...)`, whose
/// result for such a value depends on the CPU: on amd64 it is negative, so the job timed out at once.
pub(crate) fn minutes(m: f64) -> Duration {
    Duration::try_from_secs_f64((m * 60.0).max(0.0)).unwrap_or(Duration::MAX)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{STEP_FILES, ensure_event_file, make_step_files};

    /// The files of a step are made in the directory that was opened, even when a step in a job container swaps that
    /// directory for a link to a directory of this machine before they are made: the files there are neither removed
    /// nor written. A link left at the path beforehand is removed and the directory made in its place.
    #[test]
    fn step_files_are_not_made_through_a_link() {
        let d = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let (files, victim) = (d.0.join("files"), d.0.join("victim"));
        std::fs::create_dir(&files).unwrap();
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("env"), "private").unwrap();

        // the directory swapped for a link once the runner has made it
        let step = files.join("step-1");
        make_step_files(&s(&files), "step-1", || {
            std::fs::rename(&step, files.join("moved")).unwrap();
            std::os::unix::fs::symlink(&victim, &step).unwrap();
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(victim.join("env")).unwrap(), "private");
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1, "files were made in the victim");
        for f in STEP_FILES {
            assert_eq!(std::fs::read(files.join("moved").join(f)).unwrap(), b"", "{f}");
        }

        // a link left at the path of a later step
        std::os::unix::fs::symlink(&victim, files.join("step-2")).unwrap();
        make_step_files(&s(&files), "step-2", || {}).unwrap();
        assert!(std::fs::symlink_metadata(files.join("step-2")).unwrap().is_dir());
        assert_eq!(std::fs::read_to_string(victim.join("env")).unwrap(), "private");
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1);
    }

    /// The event file is written once for the job and kept, but a link that a step in a job container left in its
    /// place is replaced by the file, not followed.
    #[test]
    fn event_file_replaces_a_link() {
        let root = std::env::temp_dir().join(format!("jactionlint-event-{}", crate::fetch::random_suffix()));
        std::fs::create_dir_all(&root).unwrap();
        let (secret, event) = (root.join("secret"), root.join("event.json"));
        let ev = event.to_str().unwrap();
        std::fs::write(&secret, "private").unwrap();

        ensure_event_file(ev, || "{}".to_string()).unwrap();
        assert_eq!(std::fs::read_to_string(&event).unwrap(), "{}");
        ensure_event_file(ev, || unreachable!("an existing event file is kept")).unwrap();

        std::fs::remove_file(&event).unwrap();
        std::os::unix::fs::symlink(&secret, &event).unwrap();
        ensure_event_file(ev, || r#"{"a":1}"#.to_string()).unwrap();
        assert!(std::fs::symlink_metadata(&event).unwrap().is_file(), "the link was kept");
        assert_eq!(std::fs::read_to_string(&event).unwrap(), r#"{"a":1}"#);
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "private");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod timeout_tests {
    use std::time::Duration;

    use super::minutes;

    /// A `timeout-minutes` too large for a duration, which `--no-lint` lets through, is the longest one rather than a
    /// panic; a negative one or NaN is zero.
    #[test]
    fn minutes_never_panic() {
        assert_eq!(minutes(1.5), Duration::from_secs(90));
        assert_eq!(minutes(1e300), Duration::MAX);
        assert_eq!(minutes(f64::INFINITY), Duration::MAX);
        assert_eq!(minutes(-1.0), Duration::ZERO);
        assert_eq!(minutes(f64::NEG_INFINITY), Duration::ZERO);
        assert_eq!(minutes(f64::NAN), Duration::ZERO);
    }

    /// A `timeout-minutes` written as an expression whose value is not a number greater than zero fails the job, or
    /// the step, before it runs, as on GitHub. Before, the value was dropped: the job had six hours and the step no
    /// deadline. The one of a job sees only its contexts, which `runner` is not among.
    #[test]
    fn bad_timeout_expressions_fail_before_anything_runs() {
        let job = |t: &str| {
            format!(
                "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    timeout-minutes: {t}\n    steps:\n      - run: echo never\n"
            )
        };
        for (wf, err) in [
            (job("${{ 'soon' }}"), "error: timeout-minutes: ${{ 'soon' }} is \"soon\", not a number greater than zero"),
            (
                job("${{ runner.os }}"),
                "error: timeout-minutes: ${{ runner.os }} is null, not a number greater than zero",
            ),
            (
                job("${{ fromJSON('0') }}"),
                "error: timeout-minutes: ${{ fromJSON('0') }} is 0, not a number greater than zero",
            ),
        ] {
            let (code, out) = crate::bg::tests::run_workflow(&wf, &[]).expect("the run panicked or did not end");
            assert_eq!(code, crate::cli::EXIT_FAILURE, "{out}");
            assert!(out.contains(err) && !out.contains("never"), "{out}");
        }

        // a shell step and an action step: neither the script nor the lookup of the action happens
        let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    env:\n      LIMIT: '5'\n    steps:\n      - id: s\n        run: echo ran-$((1+1))\n        timeout-minutes: ${{ env.LIMIT }}\n      - id: a\n        if: always()\n        uses: ./missing\n        timeout-minutes: ${{ fromJSON('-1') }}\n";
        let (code, out) = crate::bg::tests::run_workflow(wf, &[]).expect("the run panicked or did not end");
        assert_eq!(code, crate::cli::EXIT_FAILURE, "{out}");
        assert!(
            out.contains("error: timeout-minutes: ${{ env.LIMIT }} is \"5\", not a number greater than zero"),
            "{out}"
        );
        assert!(out.contains("error: timeout-minutes: ${{ fromJSON('-1') }} is -1, not a number"), "{out}");
        assert!(!out.contains("ran-2") && out.matches("error:").count() == 2, "{out}");
    }

    /// A `timeout-minutes` written as an expression bounds the job, or the step, as a literal one does.
    #[cfg(unix)]
    #[test]
    fn timeout_expressions_set_deadlines() {
        let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    env:\n      LIMIT: '0.01'\n    steps:\n      - id: s\n        run: sleep 30\n        timeout-minutes: ${{ fromJSON(env.LIMIT) }}\n      - if: always()\n        run: echo \"outcome=${{ steps.s.outcome }}\"\n";
        let start = std::time::Instant::now();
        let (code, out) = crate::bg::tests::run_workflow(wf, &[]).expect("the run panicked or did not end");
        assert_eq!(code, crate::cli::EXIT_FAILURE, "{out}");
        assert!(out.contains("timed out after 0.01 minutes") && out.contains("outcome=failure"), "{out}");
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}\n{out}", start.elapsed());

        let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    strategy:\n      matrix:\n        limit: [0.01]\n    timeout-minutes: ${{ matrix.limit }}\n    steps:\n      - run: sleep 30\n      - run: echo never\n";
        let start = std::time::Instant::now();
        let (code, out) = crate::bg::tests::run_workflow(wf, &[]).expect("the run panicked or did not end");
        assert_eq!(code, crate::cli::EXIT_FAILURE, "{out}");
        assert!(out.contains("the job timed out after 0.01 minutes"), "{out}");
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}\n{out}", start.elapsed());
    }
}

#[cfg(test)]
mod event_file_tests {
    #[test]
    fn steps_that_write_the_event_file_at_once_all_succeed() {
        let d = crate::fetch::tests::TempDir::new();
        for round in 0..50 {
            let p = d.0.join(format!("event-{round}.json")).to_string_lossy().into_owned();
            let barrier = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        barrier.wait();
                        super::ensure_event_file(&p, || "{}".to_owned()).unwrap();
                    });
                }
            });
            assert_eq!(std::fs::read_to_string(&p).unwrap(), "{}");
        }
    }
}
