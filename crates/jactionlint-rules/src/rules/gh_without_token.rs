//! The port of rule_gh_without_token.go: a `run:` script that runs the GitHub CLI when no token reaches the step.
//!
//! In a workflow, gh refuses to run commands that talk to GitHub unless one of GH_TOKEN, GITHUB_TOKEN,
//! GH_ENTERPRISE_TOKEN or GITHUB_ENTERPRISE_TOKEN is in its environment, and prints "set the GH_TOKEN environment
//! variable". The runner image has gh, but does not set the token: `env: GH_TOKEN: ${{ github.token }}` does.
//!
//! The rule is silent whenever it cannot be sure: a token variable named anywhere in the script, in the `env:` of the
//! step, the job (and its container) or the workflow, or written to $GITHUB_ENV by an earlier step; an `env:` that is
//! an expression; `gh auth ...`; a runner that is not shown to be GitHub-hosted (a self-hosted runner can be logged in
//! already); a script that is not bash or sh.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_data::runner_labels::default_runner_os_compat;
use jactionlint_shell::runscript::{Command, Script};
use jactionlint_workflow::ast::{
    Defaults, Env, Exec, ExecRun, Job, Matrix, RawYamlValue, Step, Str, Workflow, contains_expression,
};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::template_exprs;
use crate::support::helpers::{larger_runner_compat, quote};
use crate::support::refs::chain_of;
use crate::support::run_context::RunContext;

/// `ghTokenNames`: the variables gh reads its token from.
const GH_TOKEN_NAMES: [&str; 4] = ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// `ghTokenMention`: a token variable, or a way to log gh in, anywhere in a script or a script of an action.
static GH_TOKEN_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"GH_TOKEN|GITHUB_TOKEN|GH_ENTERPRISE_TOKEN|GITHUB_ENTERPRISE_TOKEN|github\.token|hosts\.yml|gh auth login",
    )
    .unwrap()
});

/// `ghTopLevelCommands`: the commands of gh which need an authenticated user, so that gh stops when there is no
/// token. The rest is either help, configuration and extensions, which gh runs without one, or a command of an
/// extension, which gh passes on.
const GH_TOP_LEVEL_COMMANDS: &[&str] = &[
    "api",
    "attestation",
    "cache",
    "codespace",
    "gist",
    "gpg-key",
    "issue",
    "label",
    "org",
    "pr",
    "project",
    "release",
    "repo",
    "ruleset",
    "run",
    "search",
    "secret",
    "ssh-key",
    "status",
    "variable",
    "workflow",
];

/// `RuleGhWithoutToken`.
pub struct RuleGhWithoutToken {
    base: RuleBase,
    ctx: RunContext,
    /// The steps of the current job which come after a step that may have put a token in the environment of the job
    /// (a script that writes it to $GITHUB_ENV, a github-script that exports it). The steps are identified by their
    /// address in the syntax tree, which the visitor does not move.
    exported: HashSet<*const Step>,
    /// Whether the runner of the current job is shown to be GitHub-hosted.
    hosted: bool,
    /// Whether the env of the workflow, of the job or of its container holds a token, or may do (an env that is an
    /// expression).
    token_in_job: bool,
    /// Whether the job may run on Windows, whose default shell is not bash.
    windows_maybe: bool,
    /// Whether the workflow and the job set a default shell (`shellIsSet` reads them).
    wf_shell_set: bool,
    job_shell_set: bool,
}

fn defaults_shell_set(d: Option<&Defaults>) -> bool {
    d.and_then(|d| d.run.as_ref()).is_some_and(|r| r.shell.is_some())
}

impl RuleGhWithoutToken {
    pub fn new() -> RuleGhWithoutToken {
        RuleGhWithoutToken {
            base: RuleBase::new(
                "gh-without-token",
                "Checks for the gh command at \"run:\" without GH_TOKEN or GITHUB_TOKEN",
            ),
            ctx: RunContext::default(),
            exported: HashSet::new(),
            hosted: false,
            token_in_job: false,
            windows_maybe: false,
            wf_shell_set: false,
            job_shell_set: false,
        }
    }

    /// `shellIsSet`: the shell of the step is given by the step, the job or the workflow.
    fn shell_is_set(&self, run: &ExecRun) -> bool {
        run.shell.is_some() || self.job_shell_set || self.wf_shell_set
    }
}

impl Default for RuleGhWithoutToken {
    fn default() -> RuleGhWithoutToken {
        RuleGhWithoutToken::new()
    }
}

/// `envHoldsGhToken`: whether the env sets one of the variables of the token, and whether the env is an expression,
/// which can set anything.
fn env_holds_gh_token(env: Option<&Env>) -> (bool, bool) {
    let Some(env) = env else { return (false, false) };
    if env.expression.is_some() {
        return (false, true);
    }
    let (mut set, mut unknown) = (false, false);
    for v in env.vars.iter().flat_map(|m| m.values()) {
        if contains_expression(&v.name.value) {
            unknown = true;
            continue;
        }
        if GH_TOKEN_NAMES.iter().any(|n| go_equal_fold(&v.name.value, n)) {
            set = true;
        }
    }
    (set, unknown)
}

/// `stepMayExportGhToken`: the step may put a token in the environment of the following steps.
fn step_may_export_gh_token(s: &Step) -> bool {
    match &s.exec {
        Some(Exec::Run(e)) => {
            let Some(run) = &e.run else { return false };
            // the script mentions the token and the file of the environment, or logs gh in
            run.value.contains("gh auth login")
                || (run.value.contains("GITHUB_ENV") && GH_TOKEN_MENTION.is_match(&run.value))
        }
        Some(Exec::Action(e)) => {
            let Some(uses) = &e.uses else { return false };
            if uses.value.starts_with("./") {
                return true; // the metadata of a local action is not read here: it can export anything
            }
            if let Some(i) = e.inputs.as_ref().and_then(|m| m.get("script")) {
                return i.value.value.contains("exportVariable") || i.value.value.contains("GITHUB_ENV");
            }
            false
        }
        _ => false,
    }
}

/// `ghCommandText`: `gh pr list` for the command: gh, its command and, if static, the subcommand.
fn gh_command_text(c: &Command) -> String {
    let mut text = format!("gh {}", c.verb());
    let sub = c.sub(1);
    if !sub.is_empty() && !sub.starts_with('-') && c.verb() != "api" {
        text.push(' ');
        text.push_str(sub);
    }
    text
}

/// `ghNeedsToken`: the command is a gh command which stops when gh has no token.
fn gh_needs_token(c: &Command) -> bool {
    if c.tool != "gh" || c.name != "gh" {
        return false;
    }
    if c.has_flag(&["--help", "-h", "--version"]) {
        return false;
    }
    GH_TOP_LEVEL_COMMANDS.contains(&c.verb())
}

/// `envAssignsGhToken`: the command is run with a token in its environment: `GH_TOKEN=x gh ...` or
/// `env GH_TOKEN=x gh ...`.
fn env_assigns_gh_token(s: &Script, c: &Command) -> bool {
    if c.assigns.iter().any(|&a| GH_TOKEN_NAMES.contains(&s.assignments[a].name.as_str())) {
        return true;
    }
    c.words.iter().any(|w| GH_TOKEN_NAMES.iter().any(|n| w.value.starts_with(&format!("{n}="))))
}

/// `jobRunsOnGitHubHosted`: whether every runner the job can run on is shown to be GitHub-hosted, and whether one of
/// them is a Windows runner. A self-hosted runner can be authenticated already, a runner group or a label of a larger
/// runner is chosen by its owner, and a value that cannot be resolved is not known.
fn job_runs_on_github_hosted(j: &Job) -> (bool, bool) {
    let Some(runs_on) = &j.runs_on else { return (false, false) };
    if runs_on.group.is_some() {
        return (false, false);
    }
    let m = j.strategy.as_ref().and_then(|s| s.matrix.as_ref());
    let mut labels: Vec<String> = Vec::new();
    let mut add = |l: &Str| -> bool {
        if !l.contains_expression() {
            labels.push(l.value.clone());
            return true;
        }
        let (vs, ok) = matrix_label_values(l, m);
        labels.extend(vs);
        ok
    };
    if let Some(l) = &runs_on.labels_expr
        && !add(l)
    {
        return (false, false);
    }
    for l in runs_on.labels.iter().flatten() {
        if !add(l) {
            return (false, false);
        }
    }
    if labels.is_empty() {
        return (false, false);
    }
    let mut windows = false;
    for l in &labels {
        let lower = go_to_lower(l);
        if !is_github_hosted_label(&lower) {
            return (false, false);
        }
        if lower.starts_with("windows") {
            windows = true;
        }
    }
    (true, windows)
}

/// `isGitHubHostedLabel`: the lower case label is a label of a GitHub-hosted runner, or the default label of a larger
/// runner (a hosted label with a size suffix).
pub(crate) fn is_github_hosted_label(lower: &str) -> bool {
    if lower == "linux" || lower == "macos" || lower == "windows" {
        return false; // the labels of a self-hosted runner
    }
    if default_runner_os_compat(lower).is_some() {
        return true;
    }
    larger_runner_compat(lower).is_some()
}

/// `matrixLabelValues`: every value which `${{ matrix.name }}` can have as a runner label, and false when one of them
/// is not known (an expression, a value that is not a string, a matrix computed by an expression).
pub(crate) fn matrix_label_values(label: &Str, m: Option<&Matrix>) -> (Vec<String>, bool) {
    let Some(m) = m else { return (Vec::new(), false) };
    if m.expression.is_some() || !label.is_expression_assigned() {
        return (Vec::new(), false);
    }
    let (exprs, ok) = template_exprs(label);
    if !ok || exprs.len() != 1 {
        return (Vec::new(), false);
    }
    let (chain, _, ok) = chain_of(&exprs[0]);
    if !ok || chain.len() != 2 || chain[0] != "matrix" {
        return (Vec::new(), false);
    }
    let prop = &chain[1];
    let mut out = Vec::new();
    let mut one = |v: &RawYamlValue| -> bool {
        match v {
            RawYamlValue::String { value, .. } if !contains_expression(value) => {
                out.push(value.clone());
                true
            }
            _ => false,
        }
    };
    for (name, row) in m.rows.iter().flatten() {
        if !go_equal_fold(name, prop) {
            continue;
        }
        if row.expression.is_some() {
            return (Vec::new(), false);
        }
        for v in &row.values {
            if !one(v) {
                return (Vec::new(), false);
            }
        }
    }
    if let Some(inc) = &m.include {
        if inc.expression.is_some() {
            return (Vec::new(), false);
        }
        for c in &inc.combinations {
            if c.expression.is_some() {
                return (Vec::new(), false);
            }
            for (key, a) in c.assigns.iter().flatten() {
                if go_equal_fold(key, prop) && !one(&a.value) {
                    return (Vec::new(), false);
                }
            }
        }
    }
    let ok = !out.is_empty();
    (out, ok)
}

impl Pass for RuleGhWithoutToken {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.wf_shell_set = defaults_shell_set(n.defaults.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.job_shell_set = defaults_shell_set(n.defaults.as_ref());
        self.exported.clear();
        (self.hosted, self.windows_maybe) = job_runs_on_github_hosted(n);
        self.token_in_job = false;

        // An env that is an expression may contain anything
        let mut unknown = false;
        let container_env = n.container.as_ref().and_then(|c| c.env.as_ref());
        for env in [self.ctx.workflow_env(), n.env.as_ref(), container_env] {
            let (set, u) = env_holds_gh_token(env);
            self.token_in_job = self.token_in_job || set;
            unknown = unknown || u;
        }
        if unknown {
            self.token_in_job = true;
        }
        if !self.hosted || self.token_in_job {
            return Ok(());
        }
        let mut seen = false;
        for s in n.steps.iter().flatten() {
            if seen {
                self.exported.insert(s as *const Step);
            }
            if step_may_export_gh_token(s) {
                seen = true;
            }
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        self.job_shell_set = false;
        self.exported.clear();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = &run.run else { return Ok(()) };
        if !self.hosted || self.token_in_job || self.exported.contains(&(n as *const Step)) {
            return Ok(());
        }
        if self.windows_maybe && !self.shell_is_set(run) {
            return Ok(()); // the default shell of that runner is not bash
        }
        if !r.value.contains("gh") || GH_TOKEN_MENTION.is_match(&r.value) {
            return Ok(());
        }
        let (set, unknown) = env_holds_gh_token(n.env.as_ref());
        if set || unknown {
            return Ok(());
        }
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        for c in &a.script.commands {
            if !gh_needs_token(c) || env_assigns_gh_token(&a.script, c) {
                continue;
            }
            let (start, end) = a.command_range(c);
            let e = self.base.error_id_at(
                "gh-without-token",
                start,
                format!(
                    "command {} stops with \"set the GH_TOKEN environment variable\" because neither GH_TOKEN nor GITHUB_TOKEN is set for this step, its job or the workflow. set `GH_TOKEN: ${{{{ github.token }}}}` in the `env:` of the step",
                    quote(&gh_command_text(c))
                ),
            );
            e.end_line = end.line;
            e.end_column = end.col;
            return Ok(()); // one finding for each step
        }
        Ok(())
    }
}

impl Rule for RuleGhWithoutToken {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "gh-without-token",
    ids: &["gh-without-token"],
    // the token comes from the env of the calling job, which a composite action cannot see
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleGhWithoutToken::new())],
};

#[cfg(test)]
mod tests;
