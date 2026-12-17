//! The engine of a run (engine.go): runs the jobs of a plan in the order of their needs, the cells of their matrices,
//! and keeps what later jobs see of them.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jactionlint_expr::eval::{self, Env, Value};
use jactionlint_workflow::ast::Workflow;

use crate::cache::{Service, Store};
use crate::containers::CtrEngine;
use crate::contexts::{Inputs, base_env};
use crate::ctx::Context;
use crate::matrix::{Expanded, Resolved, Resolver, env_resolver, expand_matrix};
use crate::netproxy::Proxy;
use crate::node::NodeProvider;
use crate::plan::{Cell, Plan, PlannedJob, if_source, job_matrix, new_cell};
use crate::printer::{Masker, Out, Printer};
use crate::rundir::RunDir;
use crate::sandbox::Net;
use crate::util::{join, join2, relpath};

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `Config`: what a run needs besides the plan.
#[derive(Clone)]
pub struct Config {
    /// The root of the repository.
    pub root: String,
    pub input: Inputs,
    pub secrets: BTreeMap<String, String>,
    /// The default env of the workflow (--env-file).
    pub env_file: BTreeMap<String, String>,
    /// False: --sandbox=off.
    pub sandbox: bool,
    pub net: Net,
    pub in_place: bool,
    pub pass_env: Vec<String>,
    pub allow_read: Vec<String>,
    pub allow_write: Vec<String>,
    /// docker or podman ("" finds one).
    pub container_engine: String,
    /// Refuses every container.
    pub no_containers: bool,
    /// --container: run Linux jobs in a container, with `container_image` for all of them when set, or `images` per
    /// label.
    pub container_mode: bool,
    pub container_image: String,
    pub images: BTreeMap<String, String>,
    pub platform: String,
    pub trust_images: bool,
    pub unsafe_container_options: bool,
    /// The proxy of --net=proxy, started by the caller.
    pub proxy: Option<Arc<Proxy>>,
    /// Run actions that are not pinned to a commit SHA.
    pub trust_actions: bool,
    /// actions/checkout etc. whose built-in replacement is turned off.
    pub no_shim: Vec<String>,
    /// "on", "read-only" or "off".
    pub cache: String,
    pub cache_dir: String,
    pub cache_size: i64,
    /// Opt-in shims, such as actions/cache.
    pub enable_shim: Vec<String>,
    /// How many cells run at once (1: one after the other).
    pub parallel: usize,
    /// Print what would run, run nothing.
    pub dry_run: bool,
    pub debug: bool,
    pub timings: bool,
    /// Keep .jactionlint/run/<id>.
    pub keep: bool,
    pub parent_env: Vec<String>,
    pub out: Out,
    /// Whether the results are colored.
    pub color: bool,
}

impl Config {
    /// `repoCacheDir`: the directory of the cache of this repository.
    pub fn repo_cache_dir(&self) -> Result<String, String> {
        let base = if self.cache_dir.is_empty() {
            join2(&crate::rundir::state_dir()?, "cache")
        } else {
            self.cache_dir.clone()
        };
        let id = format!("{}-{}", self.input.repo.owner, self.input.repo.name);
        Ok(join2(&base, &sanitize_name(&id)))
    }
}

/// `jobResult`: what later jobs see in `needs`.
#[derive(Debug, Clone)]
pub struct JobResult {
    /// success, failure, skipped, cancelled.
    pub result: String,
    pub outputs: BTreeMap<String, Value>,
}

impl JobResult {
    pub(crate) fn new(result: &str) -> JobResult {
        JobResult { result: result.to_string(), outputs: BTreeMap::new() }
    }

    fn bad(&self) -> bool {
        self.result == "failure" || self.result == "cancelled"
    }
}

struct SummaryLine {
    name: String,
    result: String,
    note: String,
}

/// The free slots of the cells that run at once (`slots`, a channel of ints in v2).
pub(crate) struct Slots {
    free: Mutex<VecDeque<usize>>,
    cv: Condvar,
}

impl Slots {
    fn new(n: usize) -> Slots {
        Slots { free: Mutex::new((0..n).collect()), cv: Condvar::new() }
    }

    pub(crate) fn take(&self) -> usize {
        let mut f = lock(&self.free);
        loop {
            if let Some(s) = f.pop_front() {
                return s;
            }
            f = self.cv.wait(f).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn give(&self, s: usize) {
        lock(&self.free).push_back(s);
        self.cv.notify_one();
    }
}

/// A counting semaphore, as a buffered channel of v2 is used for one.
pub(crate) struct Semaphore {
    n: Mutex<usize>,
    cv: Condvar,
}

impl Semaphore {
    pub(crate) fn new(n: usize) -> Semaphore {
        Semaphore { n: Mutex::new(n), cv: Condvar::new() }
    }

    pub(crate) fn acquire(&self) {
        let mut n = lock(&self.n);
        while *n == 0 {
            n = self.cv.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n -= 1;
    }

    pub(crate) fn release(&self) {
        *lock(&self.n) += 1;
        self.cv.notify_one();
    }
}

/// What a running cell holds: its permit of `max-parallel` and, with `--parallel`, its slot. Both go back when it is
/// dropped, so a cell that panics does not keep them from the cells that wait for them.
struct CellHold {
    local: Arc<Semaphore>,
    slot: Option<(Arc<Shared>, usize)>,
}

impl Drop for CellHold {
    fn drop(&mut self) {
        self.local.release();
        if let Some((shared, slot)) = &self.slot
            && let Some(s) = &shared.slots
        {
            s.give(*slot);
        }
    }
}

/// Runs a cell, with the text of a panic in it as the error. A panic in a cell is a failure of the cell: the other
/// cells and jobs go on and the run fails. v2 has no such case, as a panic in a goroutine ends the program.
fn catch_cell(run: impl FnOnce() -> JobResult) -> Result<JobResult, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).map_err(|p| panic_text(p.as_ref()))
}

/// The text of the payload of a panic.
pub(crate) fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a value that is not a string".to_string())
}

/// What the engine of a run and the engines of the reusable workflows it calls share: what `e.root()` gives in v2.
pub(crate) struct Shared {
    summary: Mutex<Vec<SummaryLine>>,
    warned: Mutex<HashSet<String>>,
    job_seq: Mutex<usize>,
    pub(crate) slots: Option<Slots>,
    pub(crate) ctr_eng: Mutex<Option<Arc<CtrEngine>>>,
    ctr_seq: Mutex<usize>,
    pub(crate) cache_port: Option<u16>,
    pub(crate) cache_env: BTreeMap<String, String>,
    pub(crate) cache_store: Option<Arc<Store>>,
    /// The scratch area of the run; `None` in a dry run.
    pub(crate) rd: Option<RunDir>,
    pub(crate) node: NodeProvider,
    /// What `e.mu` guards in the shims of v2 (the artifacts).
    pub(crate) artifacts: Mutex<()>,
}

/// `Engine`: runs a plan.
pub struct Engine {
    pub(crate) cfg: Arc<Config>,
    pub(crate) plan: Plan,
    pub(crate) wf: Arc<Workflow>,
    pub(crate) masker: Arc<Masker>,
    pub(crate) pr: Arc<Printer>,
    pub(crate) shared: Arc<Shared>,
    /// By lower-case job ID.
    results: Mutex<HashMap<String, JobResult>>,
    /// The engine of a reusable workflow shares the run directory, the printer and the summary with the engine of
    /// the caller, and its job names start with the name of the calling job.
    pub(crate) prefix: String,
    pub(crate) depth: usize,
    /// Where the workflow of this engine comes from when it is a reusable workflow of another repository: its `./`
    /// calls are files of that commit. None for a workflow of the checkout.
    pub(crate) source: Option<crate::workflowcall::WorkflowSource>,
}

impl Engine {
    /// `NewEngine`: prepares a run of the plan.
    pub fn new(cfg: Config, plan: Plan) -> Engine {
        let masker = Arc::new(Masker::default());
        for v in cfg.secrets.values() {
            masker.add(v);
        }
        let pr = Printer::new_masked(cfg.out.clone(), cfg.timings, cfg.color, masker.clone());
        let wf = plan.workflow.clone();
        Engine {
            cfg: Arc::new(cfg),
            plan,
            wf,
            masker,
            pr,
            shared: Arc::new(Shared {
                summary: Mutex::new(Vec::new()),
                warned: Mutex::new(HashSet::new()),
                job_seq: Mutex::new(0),
                slots: None,
                ctr_eng: Mutex::new(None),
                ctr_seq: Mutex::new(0),
                cache_port: None,
                cache_env: BTreeMap::new(),
                cache_store: None,
                rd: None,
                node: NodeProvider::new(),
                artifacts: Mutex::new(()),
            }),
            results: Mutex::new(HashMap::new()),
            prefix: String::new(),
            depth: 0,
            source: None,
        }
    }

    /// `newSub`: the engine of a reusable workflow that a job of this one calls.
    pub(crate) fn sub(
        &self,
        cfg: Config,
        plan: Plan,
        prefix: String,
        source: Option<crate::workflowcall::WorkflowSource>,
    ) -> Engine {
        let wf = plan.workflow.clone();
        Engine {
            cfg: Arc::new(cfg),
            plan,
            wf,
            masker: self.masker.clone(),
            pr: self.pr.clone(),
            shared: self.shared.clone(),
            results: Mutex::new(HashMap::new()),
            prefix,
            depth: self.depth + 1,
            source,
        }
    }

    /// `Run`: runs the selected jobs in order and returns whether every one of them succeeded or was legitimately
    /// skipped.
    pub fn run(mut self, ctx: &Context) -> Result<bool, String> {
        if self.cfg.dry_run {
            let e = Arc::new(self);
            let ok = e.run_jobs(ctx);
            e.write_summary();
            return Ok(ok);
        }
        let rd = RunDir::new(&self.cfg.root, self.cfg.in_place)?;
        let mut svc: Option<Service> = None;
        let shared = Arc::get_mut(&mut self.shared).expect("the engine is not shared before it runs");
        shared.rd = Some(rd.clone());
        match start_cache(&self.cfg, &self.pr) {
            Err(e) => self.pr.note(0, &format!("warning: the cache service did not start, so nothing is cached: {e}")),
            Ok(None) => {}
            Ok(Some((s, store))) => {
                shared.cache_env = s.env();
                shared.cache_port = Some(s.port());
                shared.cache_store = Some(store);
                svc = Some(s);
            }
        }
        if self.cfg.parallel > 1 {
            shared.slots = Some(Slots::new(self.cfg.parallel));
        }
        let keep = self.cfg.keep;
        let e = Arc::new(self);
        let ok = e.run_jobs(ctx);
        e.write_summary();
        e.keep_artifacts();
        if keep {
            e.pr.note(0, &format!("run directory kept: {}", rd.root));
            if let Some(j) = rd.jobs_outside() {
                e.pr.note(0, &format!("job directories kept: {j}"));
            }
        }
        if let Some(mut s) = svc {
            s.close();
        }
        if !keep {
            rd.remove();
        }
        Ok(ok)
    }

    pub(crate) fn rd(&self) -> &RunDir {
        self.shared.rd.as_ref().expect("the run directory exists outside a dry run")
    }

    /// `runJobs`: runs the selected jobs of the plan: in order, or with --parallel as soon as the jobs they need are
    /// done.
    pub(crate) fn run_jobs(self: &Arc<Engine>, ctx: &Context) -> bool {
        let jobs: Vec<Arc<PlannedJob>> = self.plan.jobs.iter().filter(|j| j.selected).cloned().collect();
        let record = |pj: &PlannedJob, res: JobResult| {
            lock(&self.results).insert(crate::util::lower(&pj.id), res);
        };
        if self.shared.slots.is_none() {
            let mut ok = true;
            for pj in &jobs {
                let res = self.run_job_caught(ctx, pj);
                if res.bad() {
                    ok = false;
                }
                record(pj, res);
            }
            return ok;
        }

        let (tx, rx) = std::sync::mpsc::channel::<(usize, JobResult)>();
        let mut started = vec![false; jobs.len()];
        let mut complete: HashSet<String> = HashSet::new();
        let mut running = 0;
        let mut ok = true;
        while complete.len() < jobs.len() {
            for (i, pj) in jobs.iter().enumerate() {
                if started[i] {
                    continue;
                }
                // a need that is not selected has no result; it never blocks
                let ready = pj.needs.iter().all(|n| {
                    !self.plan.job(n).is_some_and(|np| np.selected && !complete.contains(&crate::util::lower(n)))
                });
                if !ready {
                    continue;
                }
                started[i] = true;
                running += 1;
                let (e, ctx, pj, tx) = (self.clone(), ctx.clone(), pj.clone(), tx.clone());
                // A job reads YAML (local actions, called workflows) with the stack of the main thread of the command
                jactionlint_core::stack::spawn(move || {
                    let res = e.run_job_caught(&ctx, &pj);
                    let _ = tx.send((i, res));
                });
            }
            if running == 0 {
                break; // cannot happen: the plan has no cycles
            }
            let Ok((i, res)) = rx.recv() else { break };
            running -= 1;
            if res.bad() {
                ok = false;
            }
            complete.insert(crate::util::lower(&jobs[i].id));
            record(&jobs[i], res);
        }
        ok
    }

    fn write_summary(&self) {
        self.pr.note(0, "");
        self.pr.note(0, "Summary");
        for s in lock(&self.shared.summary).iter() {
            let note = if s.note.is_empty() { String::new() } else { format!("  ({})", s.note) };
            // %-9s pads the painted text, escapes included
            let painted = self.pr.paint(&s.result, &s.result);
            self.pr.note(1, &format!("{painted:<9} {}{note}", s.name));
        }
    }

    pub(crate) fn add_summary(&self, name: &str, result: &str, note: &str) {
        lock(&self.shared.summary).push(SummaryLine {
            name: name.to_string(),
            result: result.to_string(),
            note: note.to_string(),
        });
    }

    /// `warnOnce`.
    pub(crate) fn warn_once(&self, key: &str, msg: &str) {
        let seen = !lock(&self.shared.warned).insert(key.to_string());
        if !seen {
            self.pr.note(0, &format!("warning: {msg}"));
        }
    }

    /// `jobEnv`: the expression environment before any step of a job: the contexts that exist once the needs of the
    /// job are done.
    fn job_env(&self, pj: &PlannedJob) -> Env {
        let mut env = base_env(&self.cfg.input);
        env.hash_files = None;
        let mut secrets: BTreeMap<String, Value> =
            self.cfg.secrets.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        if self.cfg.debug {
            secrets.insert("ACTIONS_STEP_DEBUG".into(), "true".into());
        }
        env.contexts.insert("secrets".into(), Value::object(secrets));
        let mut needs: BTreeMap<String, Value> = BTreeMap::new();
        let results = lock(&self.results);
        for n in &pj.needs {
            let Some(r) = results.get(&crate::util::lower(n)) else { continue };
            needs.insert(n.clone(), need_value(r));
        }
        drop(results);
        env.contexts.insert("needs".into(), Value::object(needs));
        env
    }

    /// `needsStatus`: the state of the needs of a job for the status functions.
    pub(crate) fn needs_status(&self, pj: &PlannedJob) -> (bool, bool) {
        let (mut all_ok, mut any_failed) = (true, false);
        let results = lock(&self.results);
        for n in &pj.needs {
            let r = results.get(&crate::util::lower(n));
            if r.is_none_or(|r| r.result != "success") {
                all_ok = false;
            }
            if r.is_some_and(JobResult::bad) {
                any_failed = true;
            }
        }
        (all_ok, any_failed)
    }

    /// `runJob`, with a panic in it as a failure of the job, as [`catch_cell`] does for a cell. Under `--parallel`
    /// the loop of `runJobs` waits for the result of every job it started, so a job thread that ends by a panic
    /// without one would keep the run waiting forever.
    fn run_job_caught(self: &Arc<Engine>, ctx: &Context, pj: &Arc<PlannedJob>) -> JobResult {
        catch_cell(|| self.run_job(ctx, pj)).unwrap_or_else(|msg| {
            let name = format!("{}{}", self.prefix, pj.id);
            self.pr.note(0, &format!("error: job {name}: the runner panicked: {msg}"));
            self.add_summary(&name, "failure", "the runner panicked");
            JobResult::new("failure")
        })
    }

    fn run_job(self: &Arc<Engine>, ctx: &Context, pj: &Arc<PlannedJob>) -> JobResult {
        #[cfg(test)]
        if pj.id == tests::PANIC_JOB {
            panic!("boom in the job");
        }
        let mut env = self.job_env(pj);
        let (all_ok, any_failed) = self.needs_status(pj);
        env.status = Some(status_fn(all_ok, any_failed, ctx.clone()));

        let skip = |why: &str| {
            let name = format!("{}{}", self.prefix, pj.id);
            self.pr.job_skip(&name, why);
            self.add_summary(&name, "skipped", why);
            JobResult::new("skipped")
        };

        // A job that does not run because of its needs or its condition.
        if let Some(cond) = &pj.job.if_ {
            // matrix is not known yet: the condition is evaluated per cell when it reads it
            let cs = eval::string_contexts(&if_source(&cond.value)).unwrap_or_default();
            if !cs.iter().any(|c| c == "matrix") {
                match env.condition(&cond.value) {
                    Err(err) => {
                        self.pr.note(0, &format!("error: job {}: if: {err}", pj.id));
                        self.add_summary(&pj.id, "failure", "bad if");
                        return JobResult::new("failure");
                    }
                    Ok(false) => return skip(skip_reason(all_ok, ctx)),
                    Ok(true) => {}
                }
            }
        } else if !all_ok || ctx.is_done() {
            return skip(skip_reason(all_ok, ctx));
        }

        let mut cells = pj.cells.clone();
        if !pj.dynamic.is_empty() {
            match self.expand_cells(pj, &env) {
                Ok(c) => cells = c,
                Err(err) => {
                    self.pr.note(0, &format!("error: job {}: {err}", pj.id));
                    self.add_summary(&pj.id, "failure", &err);
                    return JobResult::new("failure");
                }
            }
        }
        if cells.is_empty() {
            return skip("the matrix has no combinations");
        }

        let (fail_fast, max_parallel) = match strategy_limits(pj.job.strategy.as_ref(), &env, cells.len()) {
            Ok(l) => l,
            Err(err) => {
                self.pr.note(0, &format!("error: job {}: {err}", pj.id));
                self.add_summary(&pj.id, "failure", &err);
                return JobResult::new("failure");
            }
        };

        // With --parallel the cells of a job run at once, up to max-parallel and to the free slots; a failed cell
        // cancels the ones that still run when fail-fast is on.
        let cell_ctx = ctx.child();
        let total = cells.len();
        let results: Arc<Mutex<Vec<Option<JobResult>>>> = Arc::new(Mutex::new(vec![None; total]));
        let local = Arc::new(Semaphore::new(max_parallel));
        // the jobs of a called workflow take the slots; the call itself must not hold one
        let use_slots = pj.job.workflow_call.is_none() && self.shared.slots.is_some();
        let concurrent = self.shared.slots.is_some();
        let env = Arc::new(env);
        let mut handles = Vec::new();
        for (i, c) in cells.iter().enumerate() {
            local.acquire();
            if cell_ctx.is_done() && !ctx.is_done() {
                local.release();
                let name = format!("{}{}", self.prefix, c.job_name());
                self.pr.job_skip(&name, "an earlier matrix cell failed (fail-fast)");
                self.add_summary(&name, "skipped", "fail-fast");
                continue;
            }
            let slot = if use_slots { self.shared.slots.as_ref().map_or(0, Slots::take) } else { 0 };
            let hold = CellHold { local: local.clone(), slot: use_slots.then(|| (self.shared.clone(), slot)) };
            let run = {
                let (e, pj, c, env, cell_ctx, results) =
                    (self.clone(), pj.clone(), c.clone(), env.clone(), cell_ctx.clone(), results.clone());
                move || {
                    // the permit and the slot go back when the cell ends, also by a panic
                    let _hold = hold;
                    let cr = match catch_cell(|| {
                        e.run_cell(&cell_ctx, &pj, &c, i, total, (fail_fast, max_parallel), &env, slot)
                    }) {
                        Ok(cr) => cr,
                        Err(msg) => {
                            let name = format!("{}{}", e.prefix, c.job_name());
                            e.pr.note(0, &format!("error: job {name}: the runner panicked: {msg}"));
                            e.add_summary(&name, "failure", "the runner panicked");
                            JobResult::new("failure")
                        }
                    };
                    if fail_fast && cr.bad() {
                        cell_ctx.cancel();
                    }
                    lock(&results)[i] = Some(cr);
                }
            };
            if concurrent {
                handles.push(jactionlint_core::stack::spawn(run));
            } else {
                run();
            }
        }
        for h in handles {
            let _ = h.join();
        }
        let mut res = JobResult::new("skipped");
        for cr in lock(&results).iter().flatten() {
            if cr.bad() {
                res.result = cr.result.clone();
            } else if cr.result == "success" && res.result == "skipped" {
                res.result = "success".to_string();
            }
            for (k, v) in &cr.outputs {
                let empty = matches!(v, Value::String(s) if s.is_empty());
                if !empty || !res.outputs.contains_key(k) {
                    res.outputs.insert(k.clone(), v.clone());
                }
            }
        }
        res
    }

    /// `expandCells`: the cells of a job whose matrix needs the contexts that exist only now.
    fn expand_cells(&self, pj: &PlannedJob, env: &Env) -> Result<Vec<Arc<Cell>>, String> {
        let m = job_matrix(&pj.job);
        let r = env_resolver(env);
        let res: Resolver = Some(&r as &dyn Fn(&jactionlint_workflow::ast::Str) -> Resolved);
        let combos = match expand_matrix(m.as_ref(), res) {
            Expanded::Combos(c) => c,
            Expanded::Err { err, .. } => return Err(err),
            Expanded::Dynamic(d) => {
                return Err(format!("the matrix {} reads data that does not exist", crate::util::trim_space(&d)));
            }
        };
        Ok(combos.iter().map(|c| Arc::new(new_cell(&pj.id, m.is_some(), c))).collect())
    }

    /// `keepArtifacts`: moves the artifacts of the run out of the run directory, which is removed, into
    /// .jactionlint/artifacts/<run>.
    fn keep_artifacts(&self) {
        let src = self.artifacts_dir();
        let has = std::fs::read_dir(&src).map(|mut d| d.next().is_some()).unwrap_or(false);
        if !has {
            return;
        }
        let id = crate::util::base(&self.rd().root);
        let dst = join(&[&self.cfg.root, ".jactionlint", "artifacts", &id]);
        if let Err(e) = move_artifacts(&self.cfg.root, &id, &src, &dst) {
            self.pr.note(
                0,
                &format!(
                    "warning: could not keep the artifacts: {}",
                    format_args!("rename {src} {dst}: {}", crate::util::os_text(&e))
                ),
            );
            return;
        }
        self.pr.note(0, &format!("artifacts kept in {}", relpath(&self.cfg.root, &dst)));
    }

    /// `artifactsDir`: where uploaded artifacts live during the run.
    pub(crate) fn artifacts_dir(&self) -> String {
        join2(&self.rd().root, "artifacts")
    }

    /// `containerEngine`: finds the engine once and checks that it answers.
    pub(crate) fn container_engine(&self, ctx: &Context) -> Result<Arc<CtrEngine>, String> {
        let mut g = lock(&self.shared.ctr_eng);
        if let Some(e) = g.as_ref() {
            return Ok(e.clone());
        }
        if self.cfg.no_containers {
            return Err("this needs a container, and --no-containers is set".to_string());
        }
        let eng = CtrEngine::detect(&self.cfg.container_engine)?;
        eng.available(ctx)?;
        let eng = Arc::new(eng);
        *g = Some(eng.clone());
        Ok(eng)
    }

    /// `nextContainerSeq`.
    pub(crate) fn next_container_seq(&self) -> usize {
        let mut s = lock(&self.shared.ctr_seq);
        *s += 1;
        *s
    }

    /// The next number of a job in the run directory.
    pub(crate) fn next_job_seq(&self) -> usize {
        let mut s = lock(&self.shared.job_seq);
        *s += 1;
        *s
    }

    /// The results of the jobs, by lower-case ID.
    pub(crate) fn results(&self) -> HashMap<String, JobResult> {
        lock(&self.results).clone()
    }
}

/// The value of a finished job in `needs`.
pub(crate) fn need_value(r: &JobResult) -> Value {
    let mut m: BTreeMap<String, Value> = BTreeMap::new();
    m.insert("result".into(), Value::String(r.result.clone()));
    m.insert("outputs".into(), Value::object(r.outputs.clone()));
    Value::object(m)
}

/// The status functions of a job from the state of its needs.
pub(crate) fn status_fn(all_ok: bool, any_failed: bool, ctx: Context) -> eval::StatusFn {
    Arc::new(move |name: &str| match name {
        "success" => all_ok && !ctx.is_done(),
        "failure" => any_failed,
        "cancelled" => ctx.is_done(),
        _ => true,
    })
}

/// Moves the artifacts of the run `id`, at `src` (`.jactionlint/run/<id>/artifacts` of the checkout `root`), to
/// `dst` (`.jactionlint/artifacts/<id>`). A step can write the checkout with `--in-place`, and the checkout itself can
/// hold links: on Unix the directories are opened one name at a time from the checkout without following a link, so
/// a `.jactionlint` or `artifacts` that is a link fails the move instead of moving the artifacts out of the checkout.
/// v2 follows them.
#[cfg(unix)]
fn move_artifacts(root: &str, id: &str, _src: &str, _dst: &str) -> std::io::Result<()> {
    let jd = crate::util::BeneathDir::open(root, ".jactionlint", false)?;
    let into = jd.open_beneath("artifacts", true)?;
    jd.open_dir("run")?.open_dir(id)?.rename_into("artifacts", &into, id)
}

/// [`move_artifacts`] by name.
#[cfg(not(unix))]
fn move_artifacts(_root: &str, _id: &str, src: &str, dst: &str) -> std::io::Result<()> {
    crate::util::create_dir_all(crate::util::dir(dst))?;
    std::fs::rename(src, dst)
}

fn skip_reason(all_ok: bool, ctx: &Context) -> &'static str {
    if ctx.is_done() {
        "the run was cancelled"
    } else if !all_ok {
        "a job it needs did not succeed"
    } else {
        "its if condition is false"
    }
}

/// The `fail-fast` and `max-parallel` of a job's strategy, with the expressions among them evaluated in the job's
/// environment: true and the number of cells when the job sets none. A value of the wrong type is an error, as on
/// GitHub, which fails the job.
fn strategy_limits(
    strategy: Option<&jactionlint_workflow::ast::Strategy>,
    env: &Env,
    cells: usize,
) -> Result<(bool, usize), String> {
    let fail_fast = match strategy.and_then(|s| s.fail_fast.as_ref()) {
        None => true,
        Some(f) => match &f.expression {
            None => f.value,
            Some(x) => match env.value_of(&x.value) {
                Ok(Value::Bool(b)) => b,
                Ok(v) => {
                    return Err(format!(
                        "fail-fast: {} is {}, not a boolean",
                        crate::util::trim_space(&x.value),
                        eval::to_string(&v)
                    ));
                }
                Err(err) => return Err(format!("fail-fast: {err}")),
            },
        },
    };
    let max_parallel = match strategy.and_then(|s| s.max_parallel.as_ref()) {
        None => cells,
        Some(m) => match &m.expression {
            None if m.value > 0 => m.value as usize,
            None => cells,
            Some(x) => match env.value_of(&x.value) {
                Ok(Value::Number(n)) if n >= 1.0 && n.fract() == 0.0 => n.min(usize::MAX as f64) as usize,
                Ok(v) => {
                    return Err(format!(
                        "max-parallel: {} is {}, not a number greater than zero",
                        crate::util::trim_space(&x.value),
                        eval::to_string(&v)
                    ));
                }
                Err(err) => return Err(format!("max-parallel: {err}")),
            },
        },
    };
    Ok((fail_fast, max_parallel))
}

/// `sanitizeName`.
pub fn sanitize_name(s: &str) -> String {
    crate::util::lower(s)
        .chars()
        .map(|r| if r.is_ascii_lowercase() || r.is_ascii_digit() || matches!(r, '-' | '_' | '.') { r } else { '_' })
        .collect()
}

/// `cacheScopes`: the scopes a restore reads: the current ref, then the default branch (GitHub's fallback), so that a
/// throwaway branch cannot poison the cache of main.
pub(crate) fn cache_scopes(cfg: &Config) -> Vec<String> {
    let gh = crate::contexts::github_context(&cfg.input);
    let r#ref = crate::value::get_str(&gh, "ref");
    let mut scopes = vec![r#ref.clone()];
    let def = &cfg.input.repo.default_branch;
    if !def.is_empty() && format!("refs/heads/{def}") != r#ref {
        scopes.push(format!("refs/heads/{def}"));
    }
    scopes
}

/// `startCache`: starts the local cache service that actions/cache and the actions built on it talk to.
fn start_cache(cfg: &Config, pr: &Arc<Printer>) -> Result<Option<(Service, Arc<Store>)>, String> {
    if cfg.cache == "off" {
        return Ok(None);
    }
    let dir = cfg.repo_cache_dir()?;
    let mut st = Store::open(&dir).map_err(|e| e.to_string())?;
    if cfg.cache_size > 0 {
        st.max_bytes = cfg.cache_size;
    }
    st.read_only = cfg.cache == "read-only";
    let st = Arc::new(st);
    let svc = Service::new(st.clone(), cache_scopes(cfg)).map_err(|e| e.to_string())?;
    if cfg.debug {
        let pr = pr.clone();
        svc.set_log(Some(Arc::new(move |s: &str| pr.note(0, &format!("debug: {s}")))));
    }
    Ok(Some((svc, st)))
}

/// `durationOf`: the time since the start, for the printer.
pub(crate) fn duration_of(start: Instant) -> Duration {
    start.elapsed()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The ID of a job whose `runJob` panics before it runs a cell.
    pub(crate) const PANIC_JOB: &str = "jactionlint-test-panic-in-job";

    /// A job that panics outside its cells is a failure of the job, and the other jobs run: under `--parallel` its
    /// thread ended without a result, and the loop that waits for the results of the jobs waited forever.
    #[test]
    fn a_panicking_job_fails_and_the_run_ends() {
        let wf = format!(
            "on: push\njobs:\n  {PANIC_JOB}:\n    runs-on: self-hosted\n    steps:\n      - run: echo never\n  other:\n    runs-on: self-hosted\n    steps:\n      - run: echo other-ran\n"
        );
        for args in [&[][..], &["--parallel", "2"][..]] {
            let (code, out) = crate::bg::tests::run_workflow(&wf, args).expect("the run panicked or did not end");
            assert_eq!(code, crate::cli::EXIT_FAILURE, "{args:?}\n{out}");
            assert!(
                out.contains(&format!("error: job {PANIC_JOB}: the runner panicked: boom in the job")),
                "{args:?}\n{out}"
            );
            assert!(out.contains("other-ran") && !out.contains("never"), "{args:?}\n{out}");
        }
    }

    /// `fail-fast` and `max-parallel` written as expressions are evaluated: `${{ false }}` lets the other cells run
    /// after one fails, and `${{ 1 }}` is one cell at a time. Before, both were ignored, as true and the number of
    /// cells. The steps run `sh`, so this needs a platform where steps run.
    #[cfg(unix)]
    #[test]
    fn strategy_limits_written_as_expressions_are_evaluated() {
        let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    strategy:\n      fail-fast: ${{ false }}\n      max-parallel: ${{ 1 }}\n      matrix:\n        x: [1, 2]\n    steps:\n      - run: echo \"cell=${{ matrix.x }} ff=${{ strategy.fail-fast }} mp=${{ strategy.max-parallel }}\"; test ${{ matrix.x }} = 2\n";
        for args in [&[][..], &["--parallel", "2"][..]] {
            let (code, out) = crate::bg::tests::run_workflow(wf, args).expect("the run panicked or did not end");
            assert_eq!(code, crate::cli::EXIT_FAILURE, "{args:?}\n{out}");
            assert!(out.contains("cell=1 ff=false mp=1"), "{args:?}\n{out}");
            assert!(out.contains("cell=2 ff=false mp=1"), "the second cell did not run: {args:?}\n{out}");
        }
    }

    /// A `fail-fast` or `max-parallel` expression whose value has the wrong type fails the job before any step runs,
    /// on every platform.
    #[test]
    fn strategy_limits_of_the_wrong_type_fail_the_job() {
        for (field, value, err) in [
            ("fail-fast", "${{ 'no' }}", "fail-fast: ${{ 'no' }} is no, not a boolean"),
            ("max-parallel", "${{ 0 }}", "max-parallel: ${{ 0 }} is 0, not a number greater than zero"),
        ] {
            let wf = format!(
                "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    strategy:\n      {field}: {value}\n      matrix:\n        x: [1]\n    steps:\n      - run: echo never\n"
            );
            let (code, out) = crate::bg::tests::run_workflow(&wf, &[]).expect("the run panicked or did not end");
            assert_eq!(code, crate::cli::EXIT_FAILURE, "{out}");
            assert!(out.contains(&format!("error: job j: {err}")) && !out.contains("never"), "{out}");
        }
    }

    /// The artifacts of a run are moved into `.jactionlint/artifacts` of the checkout, and not through a link there
    /// to a directory outside it. v2 follows the link.
    #[cfg(unix)]
    #[test]
    fn artifacts_are_not_moved_through_a_link() {
        let t = crate::fetch::tests::TempDir::new();
        let (repo, outside) = (t.0.join("repo"), t.0.join("outside"));
        let src = repo.join(".jactionlint/run/r1/artifacts");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let dst = repo.join(".jactionlint/artifacts/r1");
        std::os::unix::fs::symlink(&outside, repo.join(".jactionlint/artifacts")).unwrap();
        assert!(move_artifacts(&s(&repo), "r1", &s(&src), &s(&dst)).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "the artifacts were moved out of the checkout");
        assert!(src.join("a").is_dir());
        std::fs::remove_file(repo.join(".jactionlint/artifacts")).unwrap();
        move_artifacts(&s(&repo), "r1", &s(&src), &s(&dst)).unwrap();
        assert!(dst.join("a").is_dir() && !src.exists());
    }

    /// A cell that panics under `--parallel` gives back its permit of max-parallel and its slot, and is a failure:
    /// the cells that wait for them run, and the job does not end as skipped or successful.
    #[test]
    fn a_panicking_cell_gives_back_its_permit_and_slot() {
        let shared = Arc::new(Shared {
            summary: Mutex::new(Vec::new()),
            warned: Mutex::new(HashSet::new()),
            job_seq: Mutex::new(0),
            slots: Some(Slots::new(1)),
            ctr_eng: Mutex::new(None),
            ctr_seq: Mutex::new(0),
            cache_port: None,
            cache_env: BTreeMap::new(),
            cache_store: None,
            rd: None,
            node: NodeProvider::new(),
            artifacts: Mutex::new(()),
        });
        let local = Arc::new(Semaphore::new(1));
        local.acquire();
        let slot = shared.slots.as_ref().unwrap().take();
        let hold = CellHold { local: local.clone(), slot: Some((shared.clone(), slot)) };
        let res = std::thread::spawn(move || {
            let _hold = hold;
            catch_cell(|| panic!("boom in the cell"))
        })
        .join()
        .expect("the panic is caught");
        assert_eq!(res.err().as_deref(), Some("boom in the cell"));
        assert_eq!(*lock(&local.n), 1, "the permit of max-parallel was kept");
        assert_eq!(lock(&shared.slots.as_ref().unwrap().free).len(), 1, "the slot was kept");
        // a panic with a value that is not a string, and a cell that ends normally
        assert_eq!(catch_cell(|| std::panic::panic_any(7)).err().as_deref(), Some("a value that is not a string"));
        assert_eq!(catch_cell(|| JobResult::new("success")).map(|r| r.result).as_deref(), Ok("success"));
    }
}
