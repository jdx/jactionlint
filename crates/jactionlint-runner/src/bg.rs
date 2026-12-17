//! Steps that run in the background (bg.go): `background: true`, `wait`, `cancel` and `parallel`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use jactionlint_expr::eval::Env;
use jactionlint_workflow::ast::{Exec, ExecCancel, ExecParallel, ExecRun, ExecWait, Step};

use crate::ctx::Context;
use crate::engine::lock;
use crate::job::{JobRun, StepResult};
use crate::printer::Label;
use crate::step::{Effects, Emit};

/// `bgStep`: a step that runs in the background (background: true, or a member of parallel:). Its output is held and
/// shown when the job waits for it, so that the output of concurrent steps does not interleave.
pub(crate) struct BgStep {
    n: Label,
    name: String,
    step: Step,
    ctx: Context,
    done: (Mutex<Option<(StepResult, Effects)>>, Condvar),
    lines: Arc<Mutex<Vec<String>>>,
    start: Instant,
    joined: AtomicBool,
}

impl BgStep {
    fn wait_done(&self) -> (StepResult, Effects) {
        let mut g = lock(&self.done.0);
        loop {
            if let Some(r) = g.as_ref() {
                return r.clone();
            }
            g = self.done.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl JobRun {
    /// `startBackground`.
    pub(crate) fn start_background(
        &mut self,
        n: Label,
        name: String,
        step: &Step,
        ex: &ExecRun,
        ev: Env,
    ) -> Arc<BgStep> {
        let ctx = self.ctx.child();
        let b = Arc::new(BgStep {
            n: n.clone(),
            name: name.clone(),
            step: step.clone(),
            ctx: ctx.clone(),
            done: (Mutex::new(None), Condvar::new()),
            lines: Arc::new(Mutex::new(Vec::new())),
            start: Instant::now(),
            joined: AtomicBool::new(false),
        });
        self.pr.note(n.indent(), &format!("[{n}] {name} (running in the background)"));
        self.bg_order.push(b.clone());
        if let Some(id) = step.id.as_ref().filter(|i| !i.value.is_empty()) {
            self.bg.insert(id.value.clone(), b.clone());
        }
        let jr = self.clone();
        let (b2, step, ex) = (b.clone(), step.clone(), ex.clone());
        jactionlint_core::stack::spawn(move || {
            let lines = b2.lines.clone();
            let emit: Emit = Arc::new(move |l: &str| lock(&lines).push(l.to_string()));
            let r = jr.exec_run(&n, &step, &ex, &ev, emit, &ctx);
            ctx.cancel();
            *lock(&b2.done.0) = Some(r);
            b2.done.1.notify_all();
        });
        b
    }

    /// `join`: waits for the step and records its result in the job.
    pub(crate) fn join(&mut self, b: &Arc<BgStep>) {
        let (res, eff) = b.wait_done();
        if b.joined.swap(true, Ordering::SeqCst) {
            return;
        }
        self.pr.step_start(&b.n, &b.name);
        for l in lock(&b.lines).iter() {
            self.pr.step_output(&b.n, l);
        }
        self.finish_step(&b.n, &b.step, res, Some(eff), b.start);
    }

    /// `joinAll`.
    pub(crate) fn join_all(&mut self) {
        for b in self.bg_order.clone() {
            if !b.joined.load(Ordering::SeqCst) {
                b.ctx.cancel();
                self.join(&b);
            }
        }
    }

    /// `wait`.
    pub(crate) fn wait(&mut self, n: &Label, name: &str, ex: &ExecWait) {
        self.pr.step_start(n, name);
        let mut targets = Vec::new();
        if ex.all {
            targets.extend(self.bg_order.iter().filter(|b| !b.joined.load(Ordering::SeqCst)).cloned());
        } else {
            for nm in ex.names.iter().flatten() {
                let Some(b) = self.bg.get(&nm.value) else {
                    self.pr.note(
                        n.indent() + 1,
                        &format!(
                            "error: no background step with the id {}",
                            jactionlint_core::gofmt::go_quote(&nm.value)
                        ),
                    );
                    lock(&self.shared).failed = true;
                    self.pr.step_end(n, "failure", "unknown step", Duration::ZERO);
                    return;
                };
                targets.push(b.clone());
            }
        }
        for b in targets {
            self.join(&b);
        }
        self.pr.step_end(n, "success", "", Duration::ZERO);
    }

    /// `cancelBG`.
    pub(crate) fn cancel_bg(&mut self, n: &Label, name: &str, ex: &ExecCancel) {
        self.pr.step_start(n, name);
        let id = ex.name.as_ref().map_or("", |s| s.value.as_str());
        let Some(b) = self.bg.get(id).cloned() else {
            self.pr.note(
                n.indent() + 1,
                &format!("error: no background step with the id {}", jactionlint_core::gofmt::go_quote(id)),
            );
            lock(&self.shared).failed = true;
            self.pr.step_end(n, "failure", "unknown step", Duration::ZERO);
            return;
        };
        b.ctx.cancel();
        b.wait_done();
        self.pr.step_end(n, "success", &format!("cancelled {id}"), Duration::ZERO);
    }

    /// `parallel`.
    pub(crate) fn parallel(&mut self, n: &Label, name: &str, ex: &ExecParallel) {
        let steps = ex.steps.as_deref().unwrap_or_default();
        self.pr.step_start(n, &format!("{name} ({} steps)", steps.len()));
        let mut started = Vec::new();
        for sub in steps {
            let Some(Exec::Run(run)) = &sub.exec else {
                self.pr.note(n.indent() + 1, "skipped: only run steps can be part of parallel: yet");
                continue;
            };
            let sn = self.next_label();
            let ev = self.step_env();
            let sname = self.step_name(sub, &ev);
            started.push(self.start_background(sn, sname, sub, run, ev));
        }
        for b in started {
            self.join(&b);
        }
        self.pr.step_end(n, "success", "", Duration::ZERO);
    }
}
