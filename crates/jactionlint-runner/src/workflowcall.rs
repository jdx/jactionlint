//! Jobs that call reusable workflows (workflowcall.go).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use jactionlint_expr::eval::{self, Value};
use jactionlint_workflow::ast::{Workflow, WorkflowCallEventInput, WorkflowCallEventInputType};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use crate::contexts::base_env;
use crate::ctx::Context;
use crate::engine::{Engine, JobResult, duration_of};
use crate::job::JobRun;
use crate::plan::build_plan;
use crate::util::{equal_fold, in_dir, join2, lower};

/// `maxWorkflowDepth`: how deep reusable workflows may call reusable workflows (GitHub allows 10 levels).
const MAX_WORKFLOW_DEPTH: usize = 10;

impl Engine {
    /// `runReusable`: runs a job that calls a reusable workflow (`uses:` on the job): the jobs of the called workflow
    /// run with the inputs and secrets the caller passes, and its outputs become the outputs of the calling job.
    pub(crate) fn run_reusable(self: &Arc<Engine>, ctx: &Context, jr: &mut JobRun) -> JobResult {
        let j = jr.pj.job.clone();
        let wc = j.workflow_call.as_ref().expect("a job that calls a workflow");
        let uses = wc.uses.as_ref().map_or("", |u| u.value.as_str());
        let start = Instant::now();
        jr.pr.job_start(&format!("{} (reusable workflow {uses})", jr.name));
        let fail = |msg: &str| {
            jr.pr.note(1, &format!("error: {msg}"));
            jr.pr.job_end(&jr.name, "failure", duration_of(start));
            self.add_summary(&jr.name, "failure", msg);
            JobResult::new("failure")
        };
        if self.depth + 1 > MAX_WORKFLOW_DEPTH {
            return fail("reusable workflows are nested too deeply");
        }

        let (callee, path, source) = match self.load_called_workflow(ctx, uses) {
            Ok((w, p, src)) => (Arc::new(w), p, src),
            Err(err) => return fail(&err),
        };

        // inputs: what the caller passes in with:, then the defaults of the called workflow
        let env = &jr.env;
        let mut passed: BTreeMap<String, Value> = BTreeMap::new();
        let mut passed_order: Vec<String> = Vec::new();
        for input in wc.inputs.iter().flat_map(|m| m.values()) {
            match env.value_of(&input.value.value) {
                Ok(v) => {
                    let k = lower(&input.name.value);
                    if !passed.contains_key(&k) {
                        passed_order.push(k.clone());
                    }
                    passed.insert(k, v);
                }
                Err(err) => return fail(&err.to_string()),
            }
        }
        let Some(declared) = callee.find_workflow_call_event() else {
            return fail(&format!("{path} does not have the workflow_call trigger, so it cannot be called"));
        };
        let mut inputs: BTreeMap<String, Value> = BTreeMap::new();
        let decl_inputs = declared.inputs.as_deref().unwrap_or_default();
        for d in decl_inputs {
            let key = lower(&d.name.value);
            let mut v = passed.get(&key).cloned();
            if v.is_none() && d.default.is_some() {
                v = Some(typed_default(d));
            }
            let v = match v {
                Some(v) => v,
                None => {
                    if d.required.as_ref().is_some_and(|r| r.value) {
                        return fail(&format!("the input {} of {path} is required", d.name.value));
                    }
                    match d.ty {
                        WorkflowCallEventInputType::Boolean => Value::Bool(false),
                        WorkflowCallEventInputType::Number => Value::Number(0.0),
                        _ => Value::String(String::new()),
                    }
                }
            };
            inputs.insert(d.name.value.clone(), coerce_input(d.ty, &v));
        }
        for k in &passed_order {
            if !decl_inputs.iter().any(|d| equal_fold(&d.name.value, k)) {
                return fail(&format!("{path} does not declare the input {k}"));
            }
        }

        // secrets
        let mut secrets: BTreeMap<String, String> = BTreeMap::new();
        if wc.inherit_secrets {
            secrets.extend(self.cfg.secrets.clone());
        }
        for s in wc.secrets.iter().flat_map(|m| m.values()) {
            match env.interpolate(&s.value.value) {
                Ok(v) => {
                    self.masker.add(&v);
                    secrets.insert(s.name.value.clone(), v);
                }
                Err(err) => return fail(&err.to_string()),
            }
        }

        let mut cfg = (*self.cfg).clone();
        cfg.secrets = secrets;
        let mut input = self.cfg.input.clone();
        input.inputs = Some(inputs.clone());
        input.env = None;
        cfg.input = input.clone();
        let benv = base_env(&input);
        let plan = match build_plan(callee.clone(), &path, &[], Some(&benv)) {
            Ok(p) => p,
            Err(err) => return fail(&format!("{path}: {err}")),
        };
        let sub = Arc::new(self.sub(cfg, plan, format!("{} / ", jr.name), source));
        let ok = sub.run_jobs(ctx);

        // outputs of the called workflow are expressions over `jobs`
        let mut jobs: BTreeMap<String, Value> = BTreeMap::new();
        let mut result = "skipped";
        for (id, r) in sub.results() {
            jobs.insert(id, crate::engine::need_value(&r));
            if r.result == "failure" || r.result == "cancelled" {
                result = "failure";
            } else if r.result == "success" && result == "skipped" {
                result = "success";
            }
        }
        if !ok {
            result = "failure";
        }
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        let mut oenv = base_env(&input);
        oenv.contexts.insert("jobs".into(), Value::object(jobs));
        oenv.contexts.insert("inputs".into(), Value::object(inputs));
        for (name, o) in declared.outputs.iter().flat_map(|m| m.iter()) {
            let Some(v) = &o.value else { continue };
            match oenv.interpolate(&v.value) {
                Err(err) => jr.pr.note(1, &format!("warning: output {name}: {err}")),
                Ok(s) => {
                    out.insert(name.clone(), Value::String(s));
                }
            }
        }
        jr.pr.job_end(&jr.name, result, duration_of(start));
        self.add_summary(&jr.name, result, "reusable workflow");
        JobResult { result: result.to_string(), outputs: out }
    }

    /// `loadCalledWorkflow`: reads the workflow that a job calls: a file of this repository or one of another
    /// repository at a commit (downloaded like an action, and under the same pinning rule), and where it comes from.
    /// A `./` call of a workflow of another repository is a file of the same commit of that repository, as on GitHub.
    fn load_called_workflow(
        &self,
        ctx: &Context,
        uses: &str,
    ) -> Result<(Workflow, String, Option<WorkflowSource>), String> {
        let r = UsesRef::parse(uses);
        // the root that a local call is read under, without following a link out of it
        let mut beneath = None;
        let (file, display, source) = match r.kind {
            UsesKind::Local => {
                let rel = r.path.strip_prefix("./").unwrap_or(&r.path).to_string();
                let root = self.source.as_ref().map_or(self.cfg.root.as_str(), |s| s.dir.as_str());
                let file = join2(root, &rel);
                if !in_dir(root, &file) {
                    return Err(format!("{uses} points outside the repository"));
                }
                beneath = crate::util::rel(root, &file).map(|r| (root.to_string(), r));
                match &self.source {
                    None => (file, rel, None),
                    Some(s) => (file, s.display(&rel), Some(s.clone())),
                }
            }
            UsesKind::ReusableWorkflow => {
                let mut sha = r.reference.clone();
                if !crate::fetch::is_sha(&sha) {
                    if !self.cfg.trust_actions {
                        return Err(format!(
                            "{uses} is not pinned to a commit SHA. jactionlint run only runs pinned workflows by default; pin it, or pass --trust-actions to run the commit that {} points to now",
                            jactionlint_core::gofmt::go_quote(&r.reference)
                        ));
                    }
                    sha = crate::fetch::resolve_ref(ctx, &r.owner, &r.repo, &r.reference)?;
                }
                let state = crate::rundir::state_dir()?;
                let (d, _) = crate::fetch::fetch_repo(ctx, std::path::Path::new(&state), &r.owner, &r.repo, &sha)?;
                let d = d.to_string_lossy().into_owned();
                let file = join2(&d, &r.subpath);
                if !in_dir(&d, &file) {
                    return Err(format!("{uses} points outside the repository"));
                }
                let source = WorkflowSource { dir: d, owner: r.owner.clone(), repo: r.repo.clone(), sha };
                (file, source.display(&r.subpath), Some(source))
            }
            _ => return Err(format!("{} is not a reusable workflow", jactionlint_core::gofmt::go_quote(uses))),
        };
        // a regular file only: with --in-place a step of an earlier job can write the checkout, and a named pipe there
        // would block the runner for ever. A file of this repository is read from its root one name at a time, and a
        // link on the way that leads out of it (to a file of this machine) is refused; v2 follows it.
        let b = match &beneath {
            Some((root, rel)) => crate::util::read_file_beneath(root, rel),
            None => crate::util::read_regular_file(&file),
        };
        let b = b.map_err(|e| {
            format!("cannot read the reusable workflow {display}: {}", crate::util::path_error("open", &file, &e))
        })?;
        let (w, errs) = crate::cli::parse_workflow_bytes(&b);
        match w {
            Some(w) if errs.is_empty() => Ok((w, display, source)),
            _ => {
                let msg = errs.first().map_or_else(|| "invalid workflow".to_string(), ToString::to_string);
                Err(format!("{display}: {msg}"))
            }
        }
    }
}

/// A reusable workflow of another repository: the directory of the commit fetched, and the repository and commit.
#[derive(Clone, Debug)]
pub(crate) struct WorkflowSource {
    pub(crate) dir: String,
    owner: String,
    repo: String,
    sha: String,
}

impl WorkflowSource {
    /// How messages name a file of the commit: `owner/repo/path@sha`.
    fn display(&self, path: &str) -> String {
        format!("{}/{}/{}@{}", self.owner, self.repo, path, short_sha(&self.sha))
    }
}

/// `shortSHA`.
pub(crate) fn short_sha(s: &str) -> &str {
    if s.len() > 12 { &s[..12] } else { s }
}

/// `typedDefault`.
fn typed_default(d: &WorkflowCallEventInput) -> Value {
    let v = d.default.as_ref().map_or("", |s| s.value.as_str());
    match d.ty {
        WorkflowCallEventInputType::Boolean => Value::Bool(equal_fold(crate::util::trim_space(v), "true")),
        WorkflowCallEventInputType::Number => Value::Number(eval::to_number(&Value::String(v.to_string()))),
        _ => Value::String(v.to_string()),
    }
}

/// `coerceInput`.
fn coerce_input(t: WorkflowCallEventInputType, v: &Value) -> Value {
    match t {
        WorkflowCallEventInputType::Boolean => match v {
            Value::String(s) => Value::Bool(equal_fold(crate::util::trim_space(s), "true")),
            v => Value::Bool(eval::truthy(v)),
        },
        WorkflowCallEventInputType::Number => Value::Number(eval::to_number(v)),
        _ => match v {
            Value::String(s) => Value::String(s.clone()),
            Value::Null => Value::String(String::new()),
            v => Value::String(eval::to_string(v)),
        },
    }
}
