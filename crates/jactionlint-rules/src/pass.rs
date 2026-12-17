//! The traversal of the syntax tree of a workflow (pass.go): the callbacks of a [`Pass`] and the [`Visitor`] which
//! calls them in depth-first order.

use jactionlint_core::time::Instant;
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

/// What a callback returns: `Err` is an internal error which stops the check of the file (not a finding).
pub type VisitResult = Result<(), String>;

/// The callbacks of a traversal of the syntax tree (`Pass`). Every method does nothing by default, so that a rule
/// implements only the ones it needs.
pub trait Pass {
    /// Called for each step, after `visit_job_pre` of its job. The steps of a `parallel` step follow the step.
    fn visit_step(&mut self, _node: &Step) -> VisitResult {
        Ok(())
    }
    /// Called for each job before its steps.
    fn visit_job_pre(&mut self, _node: &Job) -> VisitResult {
        Ok(())
    }
    /// Called for each job after its steps.
    fn visit_job_post(&mut self, _node: &Job) -> VisitResult {
        Ok(())
    }
    /// Called first, before the jobs.
    fn visit_workflow_pre(&mut self, _node: &Workflow) -> VisitResult {
        Ok(())
    }
    /// Called last, after the jobs.
    fn visit_workflow_post(&mut self, _node: &Workflow) -> VisitResult {
        Ok(())
    }
}

/// Where the visitor and the rules write their debug log (`--debug`).
pub type DebugLog = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Visits a syntax tree from its root in depth-first order and calls every pass at each node (`Visitor`).
#[derive(Default)]
pub struct Visitor<'p> {
    passes: Vec<&'p mut dyn Pass>,
    dbg: Option<DebugLog>,
}

impl<'p> Visitor<'p> {
    pub fn new() -> Visitor<'p> {
        Visitor { passes: Vec::new(), dbg: None }
    }

    /// `AddPass`: the pass is called after the ones added before it.
    pub fn add_pass(&mut self, p: &'p mut dyn Pass) {
        self.passes.push(p);
    }

    /// `EnableDebug`: the time each stage takes is written to the log.
    pub fn enable_debug(&mut self, log: DebugLog) {
        self.dbg = Some(log);
    }

    fn report_elapsed_time(&self, what: &str, start: Instant) {
        if let Some(d) = &self.dbg {
            d(&format!("[Visitor] {what} took {}ms\n", start.elapsed().as_millis()));
        }
    }

    /// `Visit`: the workflow, its jobs in the order of the source and the steps of each job.
    pub fn visit(&mut self, n: &Workflow) -> VisitResult {
        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_workflow_pre(n)?;
        }
        self.report_elapsed_time("VisitWorkflowPre", t);

        let t = Instant::now();
        // v2 visits the jobs in the random order of a Go map; the findings are sorted afterwards, so the order of the
        // source is as good and makes the debug log reproducible
        let jobs = n.jobs.as_ref();
        for j in jobs.into_iter().flat_map(|m| m.values()) {
            self.visit_job(j)?;
        }
        self.report_elapsed_time(&format!("Visiting {} jobs", jobs.map_or(0, |m| m.len())), t);

        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_workflow_post(n)?;
        }
        self.report_elapsed_time("VisitWorkflowPost", t);
        Ok(())
    }

    fn visit_job(&mut self, n: &Job) -> VisitResult {
        let id = jactionlint_core::gofmt::go_quote(&n.id.value);
        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_job_pre(n)?;
        }
        self.report_elapsed_time(&format!("VisitWorkflowJobPre at job {id}"), t);

        let t = Instant::now();
        let steps = n.steps.as_deref().unwrap_or_default();
        for s in steps {
            self.visit_step(s)?;
        }
        self.report_elapsed_time(&format!("Visiting {} steps at job {id}", steps.len()), t);

        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_job_post(n)?;
        }
        self.report_elapsed_time(&format!("VisitWorkflowJobPost at job {id}"), t);
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_step(n)?;
        }
        // The steps of a 'parallel' step are visited as well so that the rules apply to them
        // https://github.blog/changelog/2026-06-25-actions-steps-can-now-be-run-in-parallel/
        if let Some(Exec::Parallel(e)) = &n.exec {
            for s in e.steps.as_deref().unwrap_or_default() {
                self.visit_step(s)?;
            }
        }
        self.report_elapsed_time(&format!("VisitStep at {}", n.pos), t);
        Ok(())
    }
}
