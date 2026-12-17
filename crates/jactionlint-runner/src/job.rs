//! One cell of a job while its steps run (job.go).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jactionlint_expr::eval::{self, Env, Value};
use jactionlint_workflow::ast::{Defaults, Env as EnvSection, Exec, Job, Step};

use crate::action::{ActionScope, PostStep};
use crate::bg::BgStep;
use crate::containers::JobContainer;
use crate::ctx::Context;
use crate::engine::{Engine, JobResult, duration_of, lock, need_value, status_fn};
use crate::explain::explain_ref;
use crate::plan::{Cell, PlannedJob, cell_env, if_source};
use crate::platform::{Platform, host_platform};
use crate::printer::{Label, Printer};
use crate::rundir::{RunDir, copy_workspace};
use crate::sandbox::{self, Policy};
use crate::shell::{host_name, host_os, target_os};
use crate::step::{Effects, FileSet};
use crate::util::{dir, join2};
use crate::value::str_map;

/// `jobShared`: the state that the steps of a job, and the steps of the composite actions inside it, share.
#[derive(Default)]
pub(crate) struct JobShared {
    /// Set by GITHUB_ENV.
    pub(crate) gh_env: BTreeMap<String, String>,
    /// Set by GITHUB_PATH, newest first.
    pub(crate) path_add: Vec<String>,
    pub(crate) summary: Vec<String>,
    pub(crate) failed: bool,
    /// The post steps of actions, in the order their main steps ran.
    pub(crate) posts: Vec<PostStep>,
}

/// What `steps.<id>` holds.
#[derive(Debug, Clone, Default)]
pub(crate) struct StepRec {
    pub(crate) outputs: BTreeMap<String, String>,
    pub(crate) outcome: String,
    pub(crate) conclusion: String,
}

/// `stepResult`.
#[derive(Debug, Clone, Default)]
pub(crate) struct StepResult {
    /// success, failure, skipped, cancelled.
    pub(crate) outcome: String,
    pub(crate) conclusion: String,
    pub(crate) note: String,
}

impl StepResult {
    pub(crate) fn of(outcome: &str, note: impl Into<String>) -> StepResult {
        StepResult { outcome: outcome.to_string(), note: note.into(), ..StepResult::default() }
    }
}

/// `cancelGrace`: how long steps may run after the run was cancelled (GitHub's cancel-timeout-minutes default).
pub(crate) const CANCEL_GRACE: Duration = Duration::from_secs(5 * 60);

/// `jobRun`: the state of one cell of a job while its steps run. A clone shares the state of [`JobShared`]; the steps
/// of a composite action run in a clone of their own.
#[derive(Clone)]
pub(crate) struct JobRun {
    pub(crate) shared: Arc<Mutex<JobShared>>,
    pub(crate) e: Arc<Engine>,
    /// Where this job writes; a buffer when jobs run in parallel.
    pub(crate) pr: Arc<Printer>,
    pub(crate) ctr: Option<Arc<JobContainer>>,
    pub(crate) pj: Arc<PlannedJob>,
    #[allow(dead_code)] // for the containers, which are not ported yet
    pub(crate) cell: Arc<Cell>,
    pub(crate) name: String,
    /// The per-job scratch area.
    pub(crate) rd: RunDir,
    /// GITHUB_WORKSPACE.
    pub(crate) work: String,
    /// Where the steps run when they run in a container; `None` on this machine.
    pub(crate) plat: Option<Platform>,
    pub(crate) ctx: Context,
    pub(crate) env: Env,
    /// workflow env < job env, evaluated.
    pub(crate) base_env: BTreeMap<String, String>,
    pub(crate) steps: BTreeMap<String, StepRec>,
    pub(crate) bg: HashMap<String, Arc<BgStep>>,
    pub(crate) bg_order: Vec<Arc<BgStep>>,
    pub(crate) step_no: usize,
    /// "" for the steps of the job, "step 3" inside the composite action of step 3.
    pub(crate) prefix: String,
    /// The nesting of composite actions.
    pub(crate) depth: usize,
    pub(crate) action: Option<ActionScope>,
    pub(crate) default_shell: String,
    pub(crate) default_workdir: String,
}

impl Engine {
    /// `runCell`. `(fail_fast, max_parallel)` are the settings the cells of the job run with, which the strategy
    /// context holds; v2 gives it `true` and the number of cells, whatever the job says.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_cell(
        self: &Arc<Engine>,
        ctx: &Context,
        pj: &Arc<PlannedJob>,
        cell: &Arc<Cell>,
        idx: usize,
        total: usize,
        (fail_fast, max_parallel): (bool, usize),
        base: &Env,
        slot: usize,
    ) -> JobResult {
        let j = pj.job.clone();
        let pr = if self.shared.slots.is_some() { self.pr.buffered() } else { self.pr.clone() };
        let mut env = cell_env(base, cell);
        env.status = None;
        env.contexts.insert(
            "strategy".into(),
            Value::object_from([
                ("fail-fast", Value::Bool(fail_fast)),
                ("job-index", Value::Number(idx as f64)),
                ("job-total", Value::Number(total as f64)),
                ("max-parallel", Value::Number(max_parallel as f64)),
            ]),
        );
        env.contexts.insert("job".into(), Value::object_from([("status", "success")]));
        env.contexts.insert("steps".into(), Value::object(BTreeMap::new()));
        env.hash_files = None;
        let mut jr = JobRun {
            shared: Arc::new(Mutex::new(JobShared::default())),
            e: self.clone(),
            pr: pr.clone(),
            ctr: None,
            pj: pj.clone(),
            cell: cell.clone(),
            name: cell.name.clone(),
            rd: RunDir::default(),
            work: String::new(),
            plat: None,
            ctx: ctx.clone(),
            env,
            base_env: BTreeMap::new(),
            steps: BTreeMap::new(),
            bg: HashMap::new(),
            bg_order: Vec::new(),
            step_no: 0,
            prefix: String::new(),
            depth: 0,
            action: None,
            default_shell: String::new(),
            default_workdir: String::new(),
        };
        let res = jr.run_cell(ctx, &j, slot);
        pr.flush();
        res
    }
}

impl JobRun {
    fn run_cell(&mut self, ctx: &Context, j: &Job, slot: usize) -> JobResult {
        let e = self.e.clone();
        if let Some(n) = &j.name
            && let Ok(s) = self.env.interpolate(&n.value)
            && !s.is_empty()
        {
            self.name = s;
        }
        self.name = format!("{}{}", e.prefix, self.name);
        let skip = |jr: &JobRun, why: &str| {
            jr.pr.job_skip(&jr.name, why);
            e.add_summary(&jr.name, "skipped", why);
            JobResult::new("skipped")
        };

        if let Some(cond) = &j.if_ {
            let cs = eval::string_contexts(&if_source(&cond.value)).unwrap_or_default();
            if cs.iter().any(|c| c == "matrix") {
                let (all_ok, any_failed) = e.needs_status(&self.pj);
                self.env.status = Some(status_fn(all_ok, any_failed, ctx.clone()));
                let r = self.env.condition(&cond.value);
                self.env.status = None;
                if !matches!(r, Ok(true)) {
                    return skip(self, "its if condition is false");
                }
            }
        }

        // Where the job would run: in a container when it asks for one (container:, services:) or under --container,
        // on this machine when the labels fit its operating system, otherwise nowhere.
        let mut labels: Vec<String> = Vec::new();
        if let Some(ro) = &j.runs_on {
            if let Some(le) = &ro.labels_expr
                && let Ok(v) = self.env.value_of(&le.value)
            {
                match &v {
                    Value::Array(l) => labels.extend(l.iter().map(eval::to_string)),
                    v => labels.push(eval::to_string(v)),
                }
            }
            for l in ro.labels.iter().flatten() {
                if let Ok(s) = self.env.interpolate(&l.value) {
                    labels.push(s);
                }
            }
        }
        let mut wants_container = j.container.is_some()
            || j.services
                .as_ref()
                .is_some_and(|s| s.value.as_ref().is_some_and(|v| !v.is_empty()) || s.expression.is_some());
        let target = target_os(&labels);
        let mut root_mode = false;
        let mut ctr_image = String::new();
        let cfg = e.cfg.clone();
        if j.workflow_call.is_some() || wants_container {
        } else if cfg.container_mode
            && (target == "linux" || (target.is_empty() && !labels.is_empty() && !cfg.container_image.is_empty()))
        {
            match crate::containers::image_for_labels(&labels, &cfg.container_image, &cfg.images) {
                Err(err) => return skip(self, &err),
                Ok(img) => {
                    (ctr_image, root_mode, wants_container) = (img, true, true);
                }
            }
        } else if !target.is_empty() && target != host_os() {
            let mut why = format!(
                "runs-on {} needs {}, this machine is {}",
                labels.join(", "),
                host_name(target),
                host_name(&host_os())
            );
            if target == "linux" {
                why.push_str("; --container runs it in a Linux container");
            }
            return skip(self, &(why + &explain_ref("runs-on-other-os")));
        }
        if cfg.dry_run && j.workflow_call.is_none() {
            let where_ = if wants_container {
                if ctr_image.is_empty() { "in a container".to_string() } else { format!("in {ctr_image}") }
            } else {
                "on this machine".to_string()
            };
            return self.dry_run_cell(ctx, j, &where_);
        }
        if wants_container && j.workflow_call.is_none() {
            if cfg.no_containers {
                return skip(
                    self,
                    &format!("it needs a container and --no-containers is set{}", explain_ref("no-container-engine")),
                );
            }
            if let Err(err) = e.container_engine(ctx) {
                return skip(self, &format!("{err}{}", explain_ref("no-container-engine")));
            }
            if ctr_image.is_empty()
                && let Some(c) = &j.container
            {
                if let Some(x) = &c.expression {
                    match self.env.value_of(&x.value) {
                        Err(err) => return skip(self, &format!("container: {err}")),
                        Ok(v) => match &v {
                            Value::Object(m) => {
                                if let Some(Value::String(img)) = m.get("image") {
                                    ctr_image = img.clone();
                                }
                            }
                            v => ctr_image = eval::to_string(v),
                        },
                    }
                } else if let Some(img) = &c.image {
                    let env = self.env.clone();
                    match self.interp(&env, &img.value) {
                        Err(err) => return skip(self, &format!("container: {err}")),
                        Ok(s) => ctr_image = s,
                    }
                }
                if ctr_image.is_empty() {
                    return skip(self, "container: has no image");
                }
            }
        }

        if j.workflow_call.is_some() {
            return e.run_reusable(ctx, self);
        }

        self.pr.job_start(&self.name);
        let start = Instant::now();

        // The timeout of the job, six hours by default as on GitHub. One written as an expression is evaluated with
        // the contexts GitHub gives it, and a bad one fails the job before it starts.
        let timeout = match j.timeout_minutes.as_ref() {
            None => 360.0,
            Some(t) => match &t.expression {
                None => t.value,
                Some(x) => match crate::step::eval_timeout_minutes(x, &self.job_timeout_env()) {
                    Ok(m) => m,
                    Err(err) => return self.fail_job(start, &err),
                },
            },
        };

        let seq = e.next_job_seq();
        let (rd, _lock) = match e.rd().job(seq, slot) {
            Ok(x) => x,
            Err(err) => return self.fail_job(start, &format!("cannot create the run directory: {err}")),
        };
        self.rd = rd;
        self.work = self.rd.work.clone();
        self.set_runner_context();
        if cfg.in_place {
            self.work = cfg.root.clone();
        } else if let Err(err) = copy_workspace(&cfg.root, &self.rd.work) {
            return self.fail_job(start, &format!("cannot copy the workspace: {err}"));
        }
        self.set_github_workspace();

        let mut _ctr_guard: Option<crate::containers::StopGuard> = None;
        if wants_container {
            self.pr.note(1, &format!("starting the {}", container_what(&ctr_image, j)));
            match self.start_container(ctx, &ctr_image, j.container.as_ref(), root_mode) {
                Err(err) => return self.fail_job(start, &err),
                Ok(jc) => {
                    let jc = Arc::new(jc);
                    _ctr_guard = Some(crate::containers::StopGuard(jc.clone()));
                    self.env.contexts.insert("job".into(), jc.job_context("success"));
                    self.ctr = Some(jc);
                }
            }
        }

        let jctx = ctx.with_timeout(crate::step::minutes(timeout));
        self.ctx = jctx.clone();

        // env: workflow < job, evaluated now
        self.base_env = cfg.env_file.clone();
        let wf = e.wf.clone();
        for env in [wf.env.as_ref(), j.env.as_ref()] {
            let mut dst = std::mem::take(&mut self.base_env);
            let ev = self.env.clone();
            let r = self.add_env(&mut dst, env, &ev);
            self.base_env = dst;
            if let Err(err) = r {
                return self.fail_job(start, &err);
            }
            self.env.contexts.insert("env".into(), str_map(&self.base_env));
        }
        self.apply_defaults([wf.defaults.as_ref(), j.defaults.as_ref()]);

        for st in j.steps.iter().flatten() {
            self.run_step_entry(st);
        }
        self.join_all();
        self.run_posts();
        if jctx.err() == Some(crate::ctx::CtxError::DeadlineExceeded) && !ctx.is_done() {
            lock(&self.shared).failed = true;
            self.pr.note(1, &format!("the job timed out after {} minutes", eval::format_number(timeout)));
        }

        let result = if ctx.is_done() {
            "cancelled"
        } else if lock(&self.shared).failed {
            "failure"
        } else {
            "success"
        };
        let job_ctx = match &self.ctr {
            Some(c) => c.job_context(result),
            None => Value::object_from([("status", result)]),
        };
        self.env.contexts.insert("job".into(), job_ctx);

        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        for o in j.outputs.iter().flat_map(|m| m.values()) {
            let key = o.name.value.clone();
            let env = self.env.clone();
            match self.interp(&env, &o.value.value) {
                Err(err) => self.pr.note(1, &format!("warning: output {key}: {err}")),
                Ok(v) => {
                    out.insert(key, Value::String(v));
                }
            }
        }
        let summary = lock(&self.shared).summary.clone();
        if !summary.is_empty() {
            self.pr.note(1, "step summary:");
            for l in &summary {
                self.pr.note(2, l);
            }
        }
        self.pr.job_end(&self.name, result, duration_of(start));
        e.add_summary(&self.name, result, "");
        drop(_ctr_guard);
        JobResult { result: result.to_string(), outputs: out }
    }

    /// The shell and working directory of `defaults.run` of the workflow and the job.
    pub(crate) fn apply_defaults(&mut self, ds: [Option<&Defaults>; 2]) {
        for d in ds.into_iter().flatten() {
            if let Some(r) = &d.run {
                if let Some(s) = &r.shell {
                    self.default_shell = s.value.clone();
                }
                if let Some(w) = &r.working_directory {
                    self.default_workdir = w.value.clone();
                }
            }
        }
    }

    /// `failJob`.
    pub(crate) fn fail_job(&self, start: Instant, msg: &str) -> JobResult {
        self.pr.note(1, &format!("error: {msg}"));
        self.pr.job_end(&self.name, "failure", duration_of(start));
        self.e.add_summary(&self.name, "failure", msg);
        JobResult::new("failure")
    }

    /// `addEnv`: evaluates the variables of an env section into dst.
    pub(crate) fn add_env(
        &self,
        dst: &mut BTreeMap<String, String>,
        env: Option<&EnvSection>,
        ev: &Env,
    ) -> Result<(), String> {
        let Some(env) = env else { return Ok(()) };
        for s in env.expression.iter().chain(env.inserts.iter()) {
            let v = ev.value_of(&s.value).map_err(|e| e.to_string())?;
            if let Value::Object(m) = &v {
                for (k, x) in m.iter() {
                    dst.insert(k.clone(), eval::to_string(x));
                }
            }
        }
        for v in env.vars.iter().flat_map(|m| m.values()) {
            let s = self.interp(ev, &v.value.value)?;
            dst.insert(v.name.value.clone(), s);
        }
        Ok(())
    }

    /// `interp`: interpolates the ${{ }} of a string and warns about secrets that were not supplied.
    pub(crate) fn interp(&self, ev: &Env, s: &str) -> Result<String, String> {
        if !eval::has_expr(s) {
            return Ok(s.to_string());
        }
        if let Some(Value::Object(sec)) = ev.contexts.get("secrets") {
            for name in eval::refs(s, "secrets") {
                if !sec.keys().any(|k| crate::util::equal_fold(k, &name)) {
                    let up = crate::util::upper(&name);
                    self.e.warn_once(
                        &format!("secret:{name}"),
                        &format!(
                            "secret {up} is not set, so ${{{{ secrets.{up} }}}} is empty (pass --secret {up}=VALUE){}",
                            explain_ref("secret-unset")
                        ),
                    );
                }
            }
        }
        ev.interpolate(s).map_err(|e| e.to_string())
    }

    /// `status`: answers success(), failure(), cancelled() and always() for the steps of the job.
    pub(crate) fn status(&self, name: &str) -> bool {
        match name {
            "success" => !lock(&self.shared).failed && !self.ctx.is_done(),
            "failure" => lock(&self.shared).failed,
            "cancelled" => self.ctx.is_done(),
            _ => true,
        }
    }

    fn status_closure(&self) -> eval::StatusFn {
        let (shared, ctx) = (self.shared.clone(), self.ctx.clone());
        Arc::new(move |name: &str| match name {
            "success" => !lock(&shared).failed && !ctx.is_done(),
            "failure" => lock(&shared).failed,
            "cancelled" => ctx.is_done(),
            _ => true,
        })
    }

    /// `stepEnv`.
    pub(crate) fn step_env(&self) -> Env {
        let mut ev = Env { contexts: self.env.contexts.clone(), status: Some(self.status_closure()), hash_files: None };
        let mut merged = self.base_env.clone();
        for (k, v) in &lock(&self.shared).gh_env {
            merged.insert(k.clone(), v.clone());
        }
        ev.contexts.insert("env".into(), str_map(&merged));
        ev.contexts.insert("steps".into(), self.steps_value());
        let work = self.work.clone();
        ev.hash_files = Some(Arc::new(move |p: &[String]| crate::hashfiles::hash_files(&work, p)));
        ev
    }

    /// The contexts of a job's `timeout-minutes`: github, needs, strategy, matrix, vars and inputs.
    fn job_timeout_env(&self) -> Env {
        const NAMES: [&str; 6] = ["github", "needs", "strategy", "matrix", "vars", "inputs"];
        let contexts =
            self.env.contexts.iter().filter(|(k, _)| NAMES.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone()));
        Env { contexts: contexts.collect(), status: None, hash_files: None }
    }

    /// The `steps` context.
    pub(crate) fn steps_value(&self) -> Value {
        Value::object(
            self.steps
                .iter()
                .map(|(id, r)| {
                    let mut m: BTreeMap<String, Value> = BTreeMap::new();
                    m.insert("outputs".into(), str_map(&r.outputs));
                    m.insert("outcome".into(), Value::String(r.outcome.clone()));
                    m.insert("conclusion".into(), Value::String(r.conclusion.clone()));
                    (id.clone(), Value::object(m))
                })
                .collect(),
        )
    }

    /// `runStepEntry`: handles one step of the job, including its condition.
    pub(crate) fn run_step_entry(&mut self, step: &Step) {
        let n = self.next_label();
        let ev = self.step_env();
        let name = self.step_name(step, &ev);

        let cond = match &step.if_ {
            Some(c) => match ev.condition(&c.value) {
                Err(err) => {
                    self.pr.step_start(&n, &name);
                    self.pr.note(n.indent() + 1, &format!("error: if: {err}"));
                    self.record_step(
                        step,
                        &StepResult { outcome: "failure".into(), conclusion: "failure".into(), ..Default::default() },
                    );
                    lock(&self.shared).failed = true;
                    self.pr.step_end(&n, "failure", "bad if", Duration::ZERO);
                    return;
                }
                Ok(ok) => ok,
            },
            None => self.status("success"),
        };
        if !cond {
            let why = if step.if_.is_some() {
                "if is false"
            } else if self.ctx.is_done() {
                "the run was cancelled"
            } else {
                "an earlier step failed"
            };
            self.pr.step_skip(&n, &name, why);
            self.record_step(
                step,
                &StepResult { outcome: "skipped".into(), conclusion: "skipped".into(), ..Default::default() },
            );
            return;
        }

        // A timeout-minutes written as an expression is evaluated before the step starts, and a bad one fails it.
        let step = match &step.exec {
            Some(Exec::Run(_) | Exec::Action(_)) => match crate::step::with_timeout_evaluated(step, &ev) {
                Ok(s) => s,
                Err(err) => {
                    self.pr.step_start(&n, &name);
                    self.pr.note(n.indent() + 1, &format!("error: {err}"));
                    self.finish_step(&n, step, StepResult::of("failure", "bad timeout-minutes"), None, Instant::now());
                    return;
                }
            },
            _ => std::borrow::Cow::Borrowed(step),
        };
        let step: &Step = &step;

        match &step.exec {
            Some(Exec::Run(ex)) => {
                let background = step.background.as_ref().is_some_and(|b| b.value && b.expression.is_none());
                if background {
                    self.start_background(n, name, step, ex, ev);
                    return;
                }
                self.pr.step_start(&n, &name);
                let start = Instant::now();
                // A step that still runs after a cancel (if: always()) gets a fresh context and the grace period of
                // GitHub.
                let run_ctx = if self.ctx.is_done() {
                    Context::background().with_timeout(CANCEL_GRACE)
                } else {
                    self.ctx.clone()
                };
                let (pr, nn) = (self.pr.clone(), n.clone());
                let emit: crate::step::Emit = Arc::new(move |l: &str| pr.step_output(&nn, l));
                let (res, eff) = self.exec_run(&n, step, ex, &ev, emit, &run_ctx);
                self.finish_step(&n, step, res, Some(eff), start);
            }
            Some(Exec::Action(ex)) => self.run_action(n, &name, step, ex, &ev),
            Some(Exec::Wait(ex)) => self.wait(&n, &name, ex),
            Some(Exec::Cancel(ex)) => self.cancel_bg(&n, &name, ex),
            Some(Exec::Parallel(ex)) => self.parallel(&n, &name, ex),
            None => self.pr.step_skip(&n, &name, "this kind of step is not supported yet"),
        }
    }

    /// `nextLabel`: numbers the next step of this scope.
    pub(crate) fn next_label(&mut self) -> Label {
        self.step_no += 1;
        if self.prefix.is_empty() {
            Label(format!("step {}", self.step_no))
        } else {
            Label(format!("{}.{}", self.prefix, self.step_no))
        }
    }

    /// `stepName`.
    pub(crate) fn step_name(&self, step: &Step, ev: &Env) -> String {
        if let Some(n) = &step.name {
            return match ev.interpolate(&n.value) {
                Ok(s) if !s.is_empty() => s,
                _ => n.value.clone(),
            };
        }
        match &step.exec {
            Some(Exec::Run(ex)) => {
                let run = ex.run.as_ref().map_or("", |r| r.value.as_str());
                let t = crate::util::trim_space(run);
                let first = crate::util::trim_space(t.split('\n').next().unwrap_or(""));
                let first =
                    if first.len() > 80 { format!("{}...", truncate_bytes(first, 77)) } else { first.to_string() };
                format!("Run {first}")
            }
            Some(Exec::Action(ex)) => format!("Run {}", ex.uses.as_ref().map_or("", |u| u.value.as_str())),
            Some(Exec::Wait(_)) => "wait".to_string(),
            Some(Exec::Cancel(_)) => "cancel".to_string(),
            Some(Exec::Parallel(_)) => "parallel".to_string(),
            None => "step".to_string(),
        }
    }

    /// `finishStep`: records the outcome of a step and applies what it wrote through file commands.
    pub(crate) fn finish_step(
        &mut self,
        n: &Label,
        step: &Step,
        mut res: StepResult,
        eff: Option<Effects>,
        start: Instant,
    ) {
        let coe = match &step.continue_on_error {
            Some(c) => match &c.expression {
                Some(x) => self.step_env().condition(&format!("${{{{ {} }}}}", trim_expr(&x.value))).unwrap_or(false),
                None => c.value,
            },
            None => false,
        };
        res.conclusion = res.outcome.clone();
        if res.outcome == "failure" && coe {
            res.conclusion = "success".to_string();
            if !res.note.is_empty() {
                res.note.push_str(", ");
            }
            res.note.push_str("continue-on-error");
        }
        if let Some(eff) = &eff {
            self.apply(eff);
            eff.report(&self.e.pr, n.indent() + 1);
        }
        if res.conclusion == "failure" {
            lock(&self.shared).failed = true;
        }
        self.record_step(step, &res);
        if let Some(eff) = &eff {
            self.set_outputs(step, &eff.outputs);
        }
        self.pr.step_end(n, &res.outcome, &res.note, duration_of(start));
        if res.outcome == "failure"
            && let Some(eff) = &eff
            && !eff.hint.is_empty()
        {
            self.pr.note(n.indent() + 1, &format!("hint: {}", eff.hint));
        }
    }

    /// `recordStep`.
    pub(crate) fn record_step(&mut self, step: &Step, res: &StepResult) {
        let Some(id) = step.id.as_ref().filter(|i| !i.value.is_empty()) else { return };
        let prev = self.steps.remove(&id.value).unwrap_or_default();
        self.steps.insert(
            id.value.clone(),
            StepRec { outputs: prev.outputs, outcome: res.outcome.clone(), conclusion: res.conclusion.clone() },
        );
        self.env.contexts.insert("steps".into(), self.steps_value());
    }

    /// `setOutputs`.
    pub(crate) fn set_outputs(&mut self, step: &Step, out: &BTreeMap<String, String>) {
        let Some(id) = step.id.as_ref().filter(|i| !i.value.is_empty()) else { return };
        if out.is_empty() {
            return;
        }
        let Some(m) = self.steps.get_mut(&id.value) else { return };
        for (k, v) in out {
            m.outputs.insert(k.clone(), v.clone());
        }
        self.env.contexts.insert("steps".into(), self.steps_value());
    }

    /// `apply`: merges the effects of a finished step into the job: the env and PATH that later steps see.
    pub(crate) fn apply(&self, eff: &Effects) {
        let mut sh = lock(&self.shared);
        for k in &eff.env_keys {
            if let Some(v) = eff.env.get(k) {
                sh.gh_env.insert(k.clone(), v.clone());
            }
        }
        for p in &eff.path {
            sh.path_add.insert(0, p.clone());
        }
        if !eff.summary.is_empty() {
            let s = eff.summary.trim_end_matches('\n');
            sh.summary.extend(s.split('\n').map(str::to_string));
        }
    }

    /// `pathWith`: the PATH of the steps: the additions of GITHUB_PATH in front of the PATH of the caller.
    pub(crate) fn path_with(&self, base: &str) -> String {
        let mut parts = lock(&self.shared).path_add.clone();
        if !base.is_empty() {
            parts.push(base.to_string());
        }
        parts.join(if cfg!(windows) { ";" } else { ":" })
    }

    /// `policyFor`: the sandbox policy of a step. Of the directories on the PATH of the step, only those that are on
    /// the caller's PATH too are opened, see [`granted_path_dirs`].
    pub(crate) fn policy_for(&self, files: &FileSet, workdir: &str, final_path: &str) -> Policy {
        let cfg = &self.e.cfg;
        let caller_path = cfg.parent_env.iter().find_map(|kv| kv.strip_prefix("PATH=")).unwrap_or_default();
        let mut opts = sandbox::Options {
            workspace: self.work.clone(),
            home: self.rd.home.clone(),
            temp: self.rd.temp.clone(),
            tool_cache: self.rd.tool_cache.clone(),
            path_dirs: granted_path_dirs(final_path, caller_path),
            real_home: crate::util::user_home(),
            net: cfg.net,
            extra_read: cfg.allow_read.clone(),
            extra_write: cfg.allow_write.clone(),
            connect_ports: Vec::new(),
        };
        if cfg.net == sandbox::Net::Proxy {
            // the proxy and the cache service are the only places a step may connect to
            if let Some(p) = &cfg.proxy {
                opts.connect_ports.push(p.port());
            }
            if let Some(port) = self.e.shared.cache_port {
                opts.connect_ports.push(port);
            }
        }
        let mut pol = sandbox::default_policy(&opts);
        // The files a step talks to the runner through are writable one by one: it cannot replace them.
        pol.write.extend(files.writable());
        pol.read.push(files.event.clone());
        let probes = probe_files(&[&self.work, workdir, &self.rd.root], &pol.write);
        pol.read.extend(probes);
        pol
    }

    /// The directories a step can write to, for [`probe_files`].
    pub(crate) fn step_writable(&self) -> Vec<String> {
        self.policy_for(&FileSet::default(), &self.work, "").write
    }

    /// `inCtr`: whether the steps run inside the job container.
    pub(crate) fn in_ctr(&self) -> bool {
        self.ctr.as_ref().is_some_and(|c| c.in_container)
    }

    /// `platform`: the platform the steps of the job run on: this machine's, or that of the job container.
    pub(crate) fn platform(&self) -> Platform {
        self.plat.clone().unwrap_or_else(host_platform)
    }

    /// `nodeTarget`.
    pub(crate) fn node_target(&self) -> crate::node::NodeTarget {
        crate::node::NodeTarget {
            tools: self.rd.tool_cache.clone().into(),
            plat: self.platform(),
            host: !self.in_ctr(),
        }
    }

    /// `usePlatform`: makes the job a job of the platform of its container: the containers' tool cache of that
    /// platform, and runner.os, runner.arch and runner.tool_cache of that platform, as on GitHub.
    pub(crate) fn use_platform(&mut self, p: Platform) -> Result<(), String> {
        let tc = join2(&dir(&self.rd.tool_cache), &format!("container-{p}"));
        crate::util::mkdir_all(&tc)?;
        self.plat = Some(p);
        self.rd.tool_cache = tc;
        self.set_runner_context();
        Ok(())
    }

    /// `setRunnerContext`: fills the runner context of the job: the platform the steps run on and the directories of
    /// the job.
    pub(crate) fn set_runner_context(&mut self) {
        let p = self.platform();
        let mut r = match self.env.contexts.get("runner") {
            Some(Value::Object(m)) => (**m).clone(),
            _ => BTreeMap::new(),
        };
        r.insert("os".into(), Value::String(p.runner_os()));
        r.insert("arch".into(), Value::String(p.runner_arch()));
        r.insert("temp".into(), Value::String(self.rd.temp.clone()));
        r.insert("tool_cache".into(), Value::String(self.rd.tool_cache.clone()));
        self.env.contexts.insert("runner".into(), Value::object(r));
    }

    /// Points `github.workspace` at the workspace of the job, the directory that GITHUB_WORKSPACE names, so that
    /// `${{ github.workspace }}/file` sees what earlier steps wrote. v2 leaves it at the original checkout.
    pub(crate) fn set_github_workspace(&mut self) {
        let mut g = match self.env.contexts.get("github") {
            Some(Value::Object(m)) => (**m).clone(),
            _ => BTreeMap::new(),
        };
        g.insert("workspace".into(), Value::String(self.work.clone()));
        self.env.contexts.insert("github".into(), Value::object(g));
    }

    /// `parentEnv`: the environment a step inherits from: the caller's, or the image's inside a container.
    pub(crate) fn parent_env(&self) -> Vec<String> {
        match &self.ctr {
            Some(c) if c.in_container => c.image_env.clone(),
            _ => self.e.cfg.parent_env.clone(),
        }
    }

    /// `nodeSearchPath`: where a JavaScript action may look for a node binary: the PATH of the step on this machine,
    /// but inside a container only the tool cache, which is mounted there.
    pub(crate) fn node_search_path(&self, final_path: &str) -> Vec<String> {
        if self.in_ctr() {
            return Vec::new();
        }
        crate::action::sandbox_path_dirs(final_path)
    }

    /// `parentPath`.
    pub(crate) fn parent_path(&self) -> String {
        self.parent_env().iter().find_map(|kv| kv.strip_prefix("PATH=").map(str::to_string)).unwrap_or_default()
    }

    /// The `needs` context of a job's results, for the outputs of a reusable workflow.
    #[allow(dead_code)]
    pub(crate) fn needs_value(results: &HashMap<String, JobResult>) -> Value {
        Value::object(results.iter().map(|(k, r)| (k.clone(), need_value(r))).collect())
    }
}

/// The directories of `step_path`, the PATH of a step, that the sandbox lets the step read and run from: those that
/// are on `caller_path`, the PATH of the user who started the run, too. The PATH of a step is the workflow's to set
/// (`env: PATH: /:/usr/bin`), so it only says where commands are looked for; a directory of GITHUB_PATH, which must
/// already be one the step may run programs from, needs nothing more. v2 opens every directory of the step's PATH,
/// so a workflow could read the whole file system, the user's home included.
pub(crate) fn granted_path_dirs(step_path: &str, caller_path: &str) -> Vec<String> {
    let caller: std::collections::HashSet<String> =
        sandbox::path_dirs(caller_path).iter().map(|d| crate::util::clean(d)).collect();
    sandbox::path_dirs(step_path).into_iter().filter(|d| caller.contains(&crate::util::clean(d))).collect()
}

/// `trimExpr`.
pub(crate) fn trim_expr(s: &str) -> String {
    let s = crate::util::trim_space(s);
    let s = s.strip_prefix("${{").unwrap_or(s);
    let s = s.strip_suffix("}}").unwrap_or(s);
    crate::util::trim_space(s).to_string()
}

/// `first[:77]` of a Go string: the bytes, cut where Go would cut, without splitting a character in two.
fn truncate_bytes(s: &str, n: usize) -> String {
    let b = &s.as_bytes()[..n.min(s.len())];
    String::from_utf8_lossy(b).into_owned()
}

/// `probeFiles`: the package.json files in the parent directories of the given paths. Node looks for one in every
/// parent of the script it runs and fails on a file it is denied, while a file that does not exist is fine, so these
/// files (and only these) are made readable.
///
/// The sandbox grants a path where its links lead, so a file is left out when it, or a directory on its path, is a
/// link that sits in one of the `writable` directories of the step: a step could have put it there to point to any
/// file of this machine. v2 follows such links.
pub(crate) fn probe_files(dirs: &[&str], writable: &[String]) -> Vec<String> {
    let writable: Vec<std::path::PathBuf> = writable
        .iter()
        .filter(|w| !w.is_empty())
        .flat_map(|w| [std::path::PathBuf::from(w), std::fs::canonicalize(w).unwrap_or_default()])
        .filter(|w| !w.as_os_str().is_empty())
        .collect();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in dirs {
        let mut p = d.to_string();
        loop {
            let f = join2(&p, "package.json");
            if seen.insert(f.clone())
                && let Ok(st) = std::fs::metadata(&f)
                && st.is_file()
                && !has_planted_link(std::path::Path::new(&f), &writable)
            {
                out.push(f);
            }
            let parent = dir(&p);
            if parent == p {
                break;
            }
            p = parent;
        }
    }
    out
}

/// Whether `p` or one of its parents is a link that lies, where its own parents really are, inside one of the
/// `writable` directories.
fn has_planted_link(p: &std::path::Path, writable: &[std::path::PathBuf]) -> bool {
    p.ancestors().any(|q| {
        if !std::fs::symlink_metadata(q).is_ok_and(|m| m.file_type().is_symlink()) {
            return false;
        }
        let real = match (q.parent().map(std::fs::canonicalize), q.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => q.to_path_buf(),
        };
        // the directory itself is not the step's to replace, only what is in it
        writable.iter().any(|w| (q != w && q.starts_with(w)) || (real != *w && real.starts_with(w)))
    })
}

/// `containerWhat`.
fn container_what(image: &str, j: &Job) -> String {
    if image.is_empty() {
        return "services of the job".to_string();
    }
    if j.container.is_none() {
        return format!("container {image} (--container)");
    }
    format!("job container {image}")
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::{granted_path_dirs, probe_files};

    /// A workflow that puts `/` or a directory of the user's home on the PATH of a step does not get to read it: only
    /// the directories that are on the caller's PATH as well are opened, however they are written.
    #[test]
    fn only_the_callers_path_dirs_are_granted() {
        let step = "/:/home/u/.ssh:/usr/bin/:relative:/home/u/bin:/usr/local/bin";
        let caller = "/usr/bin:/home/u/bin/:/bin:rel";
        assert_eq!(granted_path_dirs(step, caller), ["/usr/bin/", "/home/u/bin"]);
        assert!(granted_path_dirs(step, "").is_empty());
        assert!(granted_path_dirs("", caller).is_empty());
    }

    /// A package.json that a step replaced by a link, or put behind a link to a directory, is not made readable:
    /// the sandbox would grant the file the link leads to. A link outside the directories of the step is followed.
    #[test]
    fn probe_files_skips_links_a_step_planted() {
        let root = std::env::temp_dir().join(format!("jactionlint-probe-{}", crate::fetch::random_suffix()));
        let (outside, work) = (root.join("outside"), root.join("run/work"));
        let secret = outside.join("secret");
        for d in [&secret, &work.join("real"), &root.join("user")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(secret.join("package.json"), "{}").unwrap();
        std::fs::write(work.join("real/package.json"), "{}").unwrap();
        symlink(secret.join("package.json"), work.join("package.json")).unwrap();
        symlink(&secret, work.join("linked")).unwrap();
        // a link that the user made, above the workspace
        symlink(secret.join("package.json"), root.join("run/package.json")).unwrap();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let writable = [s(&work)];

        let got = probe_files(&[&s(&work.join("real")), &s(&work.join("linked"))], &writable);
        assert!(got.contains(&s(&work.join("real/package.json"))), "{got:?}");
        assert!(!got.contains(&s(&work.join("package.json"))), "a link in place of the file: {got:?}");
        assert!(!got.contains(&s(&work.join("linked/package.json"))), "a link to a directory: {got:?}");
        assert!(got.contains(&s(&root.join("run/package.json"))), "a link of the user: {got:?}");
        // v2's behaviour without a writable directory
        let all = probe_files(&[&s(&work.join("linked"))], &[]);
        assert!(all.contains(&s(&work.join("linked/package.json"))), "{all:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
