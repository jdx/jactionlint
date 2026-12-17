//! What the rules which analyze `run:` scripts need to know about the place of a step (rule_run_context.go), and the
//! analysis of the script of a `run:` (run_script.go, script_cache.go).
//!
//! Go's `runContext` keeps pointers to the workflow and the job. A [`Pass`](crate::Pass) gets each node for the
//! length of one call, so [`RunContext`] keeps copies of the few parts of them it reads instead: the rule calls
//! [`RunContext::enter_workflow`] from `visit_workflow_pre`, [`RunContext::enter_job`] from `visit_job_pre` and
//! [`RunContext::leave_job`] from `visit_job_post`, as in v2.

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_shell::runscript::{self, AnalyzeError, Command, Locate, Origin, Script};
use jactionlint_workflow::ast::{Defaults, Env, Event, ExecRun, Job, Permissions, Pos, Step, Str, Workflow};

/// `String.scriptOrigin`: where the string is in the YAML file, for mapping the positions of its analyzed script back
/// to the file. `locate` is `|off| s.value_at(off)`, which the caller keeps alive for the life of the origin (see
/// [`AnalyzedRun`], which does it).
pub fn script_origin<'a>(s: &Str, locate: Option<Locate<'a>>) -> Origin<'a> {
    Origin {
        line: s.pos.line,
        col: s.pos.col,
        literal: s.literal,
        indent: s.indent,
        quoted: s.quoted,
        locate: if s.src.is_some() { locate } else { None },
    }
}

/// `String.analyzeScript`: `runscript::analyze` of the value of the string, or the error
/// [`AnalyzeError::UnsupportedShell`] when the shell is not bash or sh. Go caches the result on the string; the port
/// analyzes again.
pub fn analyze_script(s: &Str, shell: &str) -> Result<Script, AnalyzeError> {
    if !runscript::supports_shell(shell) {
        return Err(AnalyzeError::UnsupportedShell);
    }
    runscript::analyze(&s.value, shell)
}

/// The analyzed script of a `run:` with its string, which maps the offsets of the script to the file (the script and
/// the origin which `analyzeRun` and `runContext.script` return in Go).
pub struct AnalyzedRun<'s> {
    pub script: Script,
    pub run: &'s Str,
}

impl AnalyzedRun<'_> {
    /// Calls `f` with the origin of the script ([`script_origin`]).
    pub fn with_origin<R>(&self, f: impl FnOnce(&Script, &Origin<'_>) -> R) -> R {
        let locate = |off: usize| self.run.value_at(off);
        let o = script_origin(self.run, Some(&locate));
        f(&self.script, &o)
    }

    /// `scriptPos`: the position in the workflow file of an offset of the script.
    pub fn pos(&self, offset: usize) -> Pos {
        self.with_origin(|s, o| {
            let p = s.position(o, offset);
            Pos::new(p.line, p.col)
        })
    }

    /// `commandRange`: the positions of the start and the end of a command of the script in the workflow file.
    pub fn command_range(&self, c: &Command) -> (Pos, Pos) {
        (self.pos(c.loc.offset), self.pos(c.loc.end))
    }
}

/// `analyzeRun`: the analyzed script of a `run:` step. `None` when there is nothing to report: the shell is not bash
/// or sh, or the script does not parse. A parse failure is never an error for users.
///
/// The default shell of Windows runners is pwsh. This function treats a missing `shell:` as bash; callers which know
/// that the job runs on Windows must not call it for steps without `shell:`.
pub fn analyze_run(e: Option<&ExecRun>) -> Option<AnalyzedRun<'_>> {
    let e = e?;
    let run = e.run.as_ref()?;
    let shell = e.shell.as_ref().map_or("", |s| s.value.as_str());
    let script = analyze_script(run, shell).ok()?;
    Some(AnalyzedRun { script, run })
}

/// The parts of the job which [`RunContext`] reads.
#[derive(Debug, Clone, Default)]
struct JobContext {
    env: Option<Env>,
    shell: Option<Str>,
    runs_on_windows: bool,
    permissions: Option<Permissions>,
}

/// `runContext`: what the rules which analyze `run:` scripts (github-env, adhoc-packages, unpinned-tools,
/// use-trusted-publishing, unlocked-install, ...) need to know about the place of a step: its workflow, its job, the
/// shell that runs it and the environment variables that reach it.
#[derive(Debug, Clone, Default)]
pub struct RunContext {
    in_workflow: bool,
    /// The names of the webhook events of `TriggerEvents`.
    hooks: Vec<String>,
    wf_env: Option<Env>,
    wf_shell: Option<Str>,
    wf_permissions: Option<Permissions>,
    wf_action: bool,
    /// The workflow has a `workflow_call` event and no other event.
    only_workflow_call: bool,
    job: Option<JobContext>,
}

fn defaults_shell(d: Option<&Defaults>) -> Option<Str> {
    d?.run.as_ref()?.shell.clone()
}

impl RunContext {
    pub fn enter_workflow(&mut self, w: &Workflow) {
        *self = RunContext {
            in_workflow: true,
            hooks: w
                .trigger_events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Webhook(h) => Some(h.hook.value.clone()),
                    _ => None,
                })
                .collect(),
            wf_env: w.env.clone(),
            wf_shell: defaults_shell(w.defaults.as_ref()),
            wf_permissions: w.permissions.clone(),
            wf_action: w.action.is_some(),
            only_workflow_call: w.find_workflow_call_event().is_some()
                && w.on.iter().flatten().all(|e| e.event_name() == "workflow_call"),
            job: None,
        };
    }

    pub fn enter_job(&mut self, j: &Job) {
        self.job = Some(JobContext {
            env: j.env.clone(),
            shell: defaults_shell(j.defaults.as_ref()),
            runs_on_windows: j
                .runs_on
                .as_ref()
                .and_then(|r| r.labels.as_ref())
                .is_some_and(|ls| ls.iter().any(|l| go_to_lower(&l.value).contains("windows"))),
            permissions: j.permissions.clone(),
        });
    }

    pub fn leave_job(&mut self) {
        self.job = None;
    }

    /// `hasTrigger`: the workflow is started by one of the events.
    pub fn has_trigger(&self, events: &[&str]) -> bool {
        self.hooks.iter().any(|h| events.contains(&h.as_str()))
    }

    /// `windowsRunner`: the job certainly runs on Windows: one of its `runs-on` labels is a Windows runner. A runner
    /// chosen with an expression is not known.
    pub fn windows_runner(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.runs_on_windows)
    }

    /// The `shell:` of the step, else the default of the job, else the default of the workflow.
    fn shell_of<'s>(&'s self, run: &'s ExecRun) -> Option<&'s Str> {
        run.shell.as_ref().or_else(|| self.job.as_ref().and_then(|j| j.shell.as_ref())).or(self.wf_shell.as_ref())
    }

    /// `shellName`: the lower case name of the shell that runs the script of the step: the `shell:` of the step, else
    /// the default of the job, else the default of the workflow, else the default of the runner. "" when the shell is
    /// chosen with an expression or is a custom command.
    pub fn shell_name(&self, run: &ExecRun) -> String {
        let Some(s) = self.shell_of(run) else {
            return if self.windows_runner() { "pwsh" } else { "bash" }.to_string();
        };
        if s.contains_expression() {
            return String::new();
        }
        let Some(name) = s.value.split_whitespace().next() else { return String::new() };
        let name = name.rfind(['/', '\\']).map_or(name, |i| &name[i + 1..]);
        let lower = go_to_lower(name);
        lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
    }

    /// `shellErrexit`: the shell that runs the step stops the script at a failing command: the default shell and the
    /// names `bash` and `sh` run with -e, a custom template does when it says so.
    pub fn shell_errexit(&self, run: &ExecRun) -> bool {
        let Some(s) = self.shell_of(run) else { return true };
        if s.contains_expression() {
            return false;
        }
        if s.value.split_whitespace().count() == 1 {
            return true;
        }
        template_errexit(&s.value)
    }

    /// `script`: the script of the step analyzed with the shell that runs it. `None` when the shell is not bash or sh
    /// or when the script does not parse; such a script yields no findings.
    pub fn script<'s>(&self, run: Option<&'s ExecRun>) -> Option<AnalyzedRun<'s>> {
        let run = run?;
        let r = run.run.as_ref()?;
        let shell = self.shell_name(run);
        if shell != "bash" && shell != "sh" {
            return None;
        }
        let script = analyze_script(r, &shell).ok()?;
        Some(AnalyzedRun { script, run: r })
    }

    /// `envValue`: the value of the environment variable as seen by the step: the step overrides the job and the job
    /// overrides the workflow. `None` when the variable is not set in the workflow file or when an `env:` is given as
    /// an expression.
    pub fn env_value<'s>(&'s self, step: &'s Step, name: &str) -> Option<&'s Str> {
        self.lookup_env(step, name, true)
    }

    /// `envContextValue`: like [`RunContext::env_value`] for a name read through the `env` context of an expression,
    /// whose property names are case-insensitive.
    pub fn env_context_value<'s>(&'s self, step: &'s Step, name: &str) -> Option<&'s Str> {
        self.lookup_env(step, name, false)
    }

    fn lookup_env<'s>(&'s self, step: &'s Step, name: &str, exact: bool) -> Option<&'s Str> {
        let key = go_to_lower(name);
        let job_env = self.job.as_ref().and_then(|j| j.env.as_ref());
        for env in [step.env.as_ref(), job_env, self.wf_env.as_ref()].into_iter().flatten() {
            let Some(vars) = &env.vars else { continue };
            // Names are case-sensitive except on Windows
            if let Some(v) = vars.get(&key)
                && (!exact || v.name.value == name || self.windows_runner())
            {
                return Some(&v.value);
            }
        }
        None
    }

    /// The `env:` of the job, `jobEnv`.
    pub fn job_env(&self) -> Option<&Env> {
        self.job.as_ref()?.env.as_ref()
    }

    /// The `env:` of the workflow, `workflowEnv`.
    pub fn workflow_env(&self) -> Option<&Env> {
        self.wf_env.as_ref()
    }

    /// `grantsIDToken`: the job can request an OIDC token: it (or, when it has no permissions, the workflow) grants
    /// `id-token: write`.
    pub fn grants_id_token(&self) -> bool {
        let p = match &self.job {
            Some(j) if j.permissions.is_some() => j.permissions.as_ref(),
            _ if self.in_workflow => self.wf_permissions.as_ref(),
            _ => None,
        };
        let Some(p) = p else { return false };
        if let Some(all) = &p.all {
            return go_equal_fold(&all.value, "write-all");
        }
        p.scopes.as_ref().and_then(|s| s.get("id-token")).is_some_and(|s| go_equal_fold(&s.value.value, "write"))
    }

    /// `permissionsComeFromCaller`: the permissions of the job are not decided by this file: a composite action has
    /// none, and a reusable workflow without `permissions:` runs with what its caller grants. That holds only when the
    /// caller is the only way to start it: with another event next to workflow_call (push, release), a run of that
    /// event uses the default token, which no caller can raise.
    pub fn permissions_come_from_caller(&self) -> bool {
        let Some(j) = &self.job else { return false };
        if !self.in_workflow || j.permissions.is_some() || self.wf_permissions.is_some() {
            return false;
        }
        // the steps of a composite action run with the token of the job that calls it
        self.wf_action || self.only_workflow_call
    }
}

/// `templateErrexit` (rule_pipeline_without_pipefail.go): the custom shell template (`bash -eo pipefail {0}`) turns
/// on errexit with an option before `{0}`.
pub fn template_errexit(tmpl: &str) -> bool {
    let f: Vec<&str> = tmpl.split_whitespace().collect();
    for i in 1..f.len() {
        let a = f[i];
        if a == "{0}" {
            break;
        }
        if a == "-o" && f.get(i + 1) == Some(&"errexit") {
            return true;
        }
        let b = a.as_bytes();
        if b.len() > 1 && b[0] == b'-' && b[1] != b'-' && a.contains('e') {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
