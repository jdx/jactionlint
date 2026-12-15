//! Dry runs (dryrun.go): what a cell would run, with the expressions replaced, and nothing run.

use std::collections::BTreeMap;
use std::time::Duration;

use jactionlint_workflow::ast::{Exec, Job, Step};

use crate::ctx::Context;
use crate::engine::JobResult;
use crate::job::JobRun;
use crate::shell::{on_path, resolve_shell};
use crate::value::str_map;

/// `oneLine`.
pub(crate) fn one_line(s: &str) -> String {
    crate::util::fields(s).join(" ")
}

impl JobRun {
    /// `dryRunCell`: prints what a cell would run, with the expressions replaced, and runs nothing. Outputs of steps
    /// and jobs that did not run are empty, so a command that uses one shows an empty string there.
    pub(crate) fn dry_run_cell(&mut self, ctx: &Context, j: &Job, where_: &str) -> JobResult {
        let e = self.e.clone();
        self.ctx = ctx.clone();
        self.work = e.cfg.root.clone();
        self.base_env = e.cfg.env_file.clone();
        let wf = e.wf.clone();
        for env in [wf.env.as_ref(), j.env.as_ref()] {
            let mut dst = std::mem::take(&mut self.base_env);
            let ev = self.env.clone();
            if let Err(err) = self.add_env(&mut dst, env, &ev) {
                self.pr.note(1, &format!("error: {err}"));
            }
            self.base_env = dst;
            self.env.contexts.insert("env".into(), str_map(&self.base_env));
        }
        self.apply_defaults([wf.defaults.as_ref(), j.defaults.as_ref()]);
        self.pr.job_start(&format!("{}  [dry run, {where_}]", self.name));
        for st in j.steps.iter().flatten() {
            self.dry_step(st);
        }
        self.pr.job_end(&self.name, "success", Duration::ZERO);
        e.add_summary(&self.name, "success", "dry run");
        JobResult::new("success")
    }

    /// `dryStep`.
    fn dry_step(&mut self, step: &Step) {
        let n = self.next_label();
        let ev = self.step_env();
        let pr = self.pr.clone();
        let masker = self.e.masker.clone();
        let m = |s: &str| masker.mask(s);
        pr.step_start(&n, &self.step_name(step, &ev));
        let ind = n.indent() + 1;
        if let Some(c) = &step.if_ {
            match ev.condition(&c.value) {
                Err(err) => pr.note(ind, &format!("if: {}  (cannot be evaluated: {err})", one_line(&c.value))),
                Ok(ok) => pr.note(
                    ind,
                    &format!(
                        "if: {}  => {ok} (as if every earlier step succeeded and no output existed)",
                        one_line(&c.value)
                    ),
                ),
            }
        }
        let mut envs: BTreeMap<String, String> = BTreeMap::new();
        if self.add_env(&mut envs, step.env.as_ref(), &ev).is_ok() {
            for (k, v) in &envs {
                pr.note(ind, &format!("env {k}={}", m(v)));
            }
        }
        match &step.exec {
            Some(Exec::Run(ex)) => {
                let script = match self.interp(&ev, ex.run.as_ref().map_or("", |r| r.value.as_str())) {
                    Ok(s) => s,
                    Err(err) => {
                        pr.note(ind, &format!("error: {err}"));
                        return;
                    }
                };
                let mut shell = self.default_shell.clone();
                if let Some(s) = &ex.shell {
                    shell = s.value.clone();
                }
                let dirs = crate::sandbox::path_dirs(&self.path_with(&self.parent_path()));
                if let Ok(spec) = resolve_shell(&shell, &|name: &str| on_path(&dirs, name)) {
                    pr.note(ind, &format!("shell: {}", spec.argv.join(" ")));
                }
                let mut wd = self.default_workdir.clone();
                if let Some(w) = &ex.working_directory {
                    wd = w.value.clone();
                }
                if let Ok(wd) = self.interp(&ev, &wd)
                    && !wd.is_empty()
                {
                    pr.note(ind, &format!("working-directory: {wd}"));
                }
                pr.note(ind, "run:");
                for l in m(&script).trim_end_matches('\n').split('\n') {
                    pr.note(ind + 1, l);
                }
            }
            Some(Exec::Action(ex)) => {
                pr.note(ind, &format!("uses: {}", ex.uses.as_ref().map_or("", |u| u.value.as_str())));
                let mut inputs: Vec<_> = ex.inputs.iter().flat_map(|m| m.iter()).collect();
                inputs.sort_by(|a, b| a.0.cmp(b.0));
                for (_, input) in inputs {
                    let v = self.interp(&ev, &input.value.value).unwrap_or_else(|err| format!("<{err}>"));
                    pr.note(ind, &format!("with {}={}", input.name.value, m(&v)));
                }
            }
            _ => pr.note(ind, "(not shown)"),
        }
    }
}
