//! Containers (containers.go, jobcontainer.go, dockeraction.go): the container engine, the job container and its
//! services, and Docker actions.
//!
//! Not ported yet: every function says so.

use std::collections::BTreeMap;
use std::sync::Arc;

use jactionlint_expr::eval::{Env, Value};
use jactionlint_workflow::ast::{Container, Step};

use crate::action::{ActionMeta, ResolvedAction};
use crate::ctx::Context;
use crate::job::{JobRun, StepResult};
use crate::printer::Label;
use crate::sandbox::Policy;
use crate::step::{Effects, Emit};

const NOT_PORTED: &str = "containers are not ported to the Rust version yet";

/// `ctrEngine`: docker or podman.
#[derive(Debug, Clone)]
pub struct CtrEngine {
    pub name: String,
    pub path: String,
}

impl CtrEngine {
    /// `detectEngine`.
    pub fn detect(_pref: &str) -> Result<CtrEngine, String> {
        Err(NOT_PORTED.to_string())
    }

    /// `available`.
    pub fn available(&self, _ctx: &Context) -> Result<(), String> {
        Err(NOT_PORTED.to_string())
    }

    /// `output`.
    pub fn output(&self, _ctx: &Context, _args: &[&str]) -> Result<String, String> {
        Err(NOT_PORTED.to_string())
    }
}

/// `jobContainer`: the container a job runs its steps in, with the services next to it.
#[derive(Debug)]
pub struct JobContainer {
    pub eng: Arc<CtrEngine>,
    pub name: String,
    pub image_env: Vec<String>,
    /// False for a job that runs on this machine and only has services next to it.
    pub in_container: bool,
}

impl JobContainer {
    /// `jobContext`.
    pub fn job_context(&self, status: &str) -> Value {
        Value::object_from([("status", status)])
    }

    /// `execPolicy`.
    pub fn exec_policy(&self, _pol: &Policy, _dir: &str) -> Result<Policy, String> {
        Err(NOT_PORTED.to_string())
    }

    /// `stop`.
    pub fn stop(&self, _ctx: &Context) {}
}

/// Stops the job container when it is dropped (`defer jc.stop(...)`).
pub(crate) struct StopGuard(pub(crate) Arc<JobContainer>, pub(crate) Context);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.stop(&Context::background());
        let _ = &self.1;
    }
}

/// `imageForLabels`.
pub fn image_for_labels(
    _labels: &[String],
    _override: &str,
    _images: &BTreeMap<String, String>,
) -> Result<String, String> {
    Err(NOT_PORTED.to_string())
}

impl JobRun {
    /// `startContainer`: creates the network, the services and the job container.
    pub(crate) fn start_container(
        &mut self,
        _ctx: &Context,
        _image: &str,
        _spec: Option<&Container>,
        _root_mode: bool,
    ) -> Result<JobContainer, String> {
        Err(NOT_PORTED.to_string())
    }

    /// `runDockerAction`: runs `runs.using: docker` and `uses: docker://image`. The skip reason is set (and nothing
    /// ran) when the engine is not available.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_docker_action(
        &mut self,
        _n: &Label,
        _step: &Step,
        _ra: &ResolvedAction,
        _meta: &ActionMeta,
        _inputs: &BTreeMap<String, String>,
        _id: &str,
        _ev: &Env,
        _emit: &Emit,
        _say: &dyn Fn(&str),
        _ctx: &Context,
    ) -> (StepResult, Option<Effects>, String) {
        if self.e.cfg.no_containers {
            return (StepResult::default(), None, "it is a Docker action and --no-containers is set".to_string());
        }
        (StepResult::default(), None, format!("it is a Docker action: {NOT_PORTED}"))
    }
}
