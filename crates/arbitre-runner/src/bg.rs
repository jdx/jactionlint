//! Steps that run in the background (bg.go): `background: true`, `wait`, `cancel` and `parallel`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use arbitre_expr::eval::Env;
use arbitre_workflow::ast::{Exec, ExecCancel, ExecParallel, ExecRun, ExecWait, Step};

use crate::ctx::Context;
use crate::engine::{lock, panic_text};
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
        arbitre_core::stack::spawn(move || {
            let lines = b2.lines.clone();
            let emit: Emit = Arc::new(move |l: &str| lock(&lines).push(l.to_string()));
            // A panic in the step is a failure of the step, as one in a step in the foreground is a failure of the
            // cell: the result must be recorded, or the job waits for it forever.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(test)]
                if ex.run.as_ref().is_some_and(|r| r.value == tests::PANIC_SCRIPT) {
                    panic!("boom in the background step");
                }
                jr.exec_run(&n, &step, &ex, &ev, emit.clone(), &ctx)
            }))
            .unwrap_or_else(|p| {
                emit(&format!("error: the runner panicked: {}", panic_text(p.as_ref())));
                (StepResult::of("failure", "the runner panicked"), Effects::default())
            });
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
                        &format!("error: no background step with the id {}", arbitre_core::gofmt::go_quote(&nm.value)),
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
                &format!("error: no background step with the id {}", arbitre_core::gofmt::go_quote(id)),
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

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A `run:` script that makes the thread of a background step panic before it runs anything.
    pub(crate) const PANIC_SCRIPT: &str = "arbitre-test-panic-in-background";

    /// Runs `arbitre run --no-lint --sandbox=off --no-cache` and `args` on the workflow, in this process, in a
    /// repository of its own. Returns the exit status and the standard output, or `None` when the run panicked or has
    /// not ended after a minute (its thread is left behind).
    pub(crate) fn run_workflow(workflow: &str, args: &[&str]) -> Option<(i32, String)> {
        let t = crate::fetch::tests::TempDir::new();
        std::fs::create_dir_all(t.0.join(".git")).unwrap();
        std::fs::create_dir_all(t.0.join(".github/workflows")).unwrap();
        std::fs::write(t.0.join(".github/workflows/w.yml"), workflow).unwrap();
        let mut all: Vec<String> = ["-C", &t.0.to_string_lossy(), "w", "--no-lint", "--sandbox=off", "--no-cache"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        all.extend(args.iter().map(|s| s.to_string()));
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let o = out.clone();
        std::thread::spawn(move || {
            let lint = |_: &str, _: &str, _: &mut dyn Write| true;
            let code = crate::cli::main(&all, o, Arc::new(Mutex::new(Vec::<u8>::new())), &lint);
            let _ = tx.send(code);
        });
        let code = rx.recv_timeout(Duration::from_secs(60)).ok()?;
        drop(t);
        Some((code, String::from_utf8_lossy(&out.lock().unwrap()).into_owned()))
    }

    /// The output without its color escapes, which the environment may force on.
    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                for c in it.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// A background step whose thread panics is a failed step: before, its result was never recorded, so the job
    /// waited for it forever and the run did not end.
    #[test]
    fn a_panicking_background_step_fails_the_job() {
        let wf = format!(
            "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - id: bg\n        run: {PANIC_SCRIPT}\n        background: true\n      - wait: [bg]\n"
        );
        for args in [&[][..], &["--parallel", "2"][..]] {
            let (code, out) = run_workflow(&wf, args).expect("the run panicked or did not end");
            let out = strip_ansi(&out);
            assert_eq!(code, crate::cli::EXIT_FAILURE, "{args:?}\n{out}");
            assert!(out.contains("error: the runner panicked: boom in the background step"), "{args:?}\n{out}");
            // the summary pads the painted word, so with color on the padding is narrower: compare the words only
            fn words(l: &str) -> Vec<&str> {
                l.split_whitespace().collect()
            }
            assert!(out.lines().any(|l| words(l) == ["failure", "j"]), "{args:?}\n{out}");
        }
    }
}
