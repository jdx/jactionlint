//! The port of rule_insufficient_permissions.go: a step whose action (or command) needs a permission of the
//! GITHUB_TOKEN that the explicit `permissions:` of its job do not grant.
//!
//! It judges only what is certain. The permissions are those of the job, or of the workflow when the job sets none;
//! without `permissions:` at both levels the rule says nothing. The needs come from the table of
//! [`action_permissions`]. A step with another token than the GITHUB_TOKEN, `continue-on-error` or an `if: false` is
//! skipped. The commands `gh` and `git push` are judged under the same conditions.
//!
//! [`job_command_needs`] is for the fix of missing-permissions only.

pub mod action_permissions;

use std::sync::LazyLock;

use jactionlint_config::ignores::is_statically_false;
use jactionlint_core::gofmt::{go_quote, go_to_lower, go_to_upper};
use jactionlint_shell::runscript::{Command, Script};
use jactionlint_workflow::ast::{Exec, ExecRun, Job, Permissions, Pos, Step, Workflow};
use jactionlint_workflow::uses::UsesKind;
use regex::Regex;

use self::action_permissions::{
    ActionStep, PermNeed, PermNeeds, action_permission, env_is_dynamic, is_github_token_value, job_mentions, writes,
};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::permissions::{
    LEVEL_NONE, LEVEL_READ, LEVEL_WRITE, clamp_level_for_scope, permission_level, permission_level_name,
};
use crate::rules::unpinned_images::config_or_default;
use crate::support::helpers::git_command;
use crate::support::posture::{flatten_steps, is_true_literal, step_action};
use crate::support::run_context::RunContext;

const ID: &str = "insufficient-permissions";

/// What a step needs, for [`RuleInsufficientPermissions::report`] (the `emit` of v2).
struct Emitted {
    pos: Pos,
    what: String,
    needs: PermNeeds,
    end: Option<Pos>,
}

/// `RuleInsufficientPermissions`.
pub struct RuleInsufficientPermissions {
    base: RuleBase,
    ctx: RunContext,
    wf_permissions: Option<Permissions>,
    wf_action: bool,
}

impl Default for RuleInsufficientPermissions {
    fn default() -> Self {
        Self::new()
    }
}

/// `grantedPermissions`: the explicit permissions of a job.
struct Granted<'a> {
    p: &'a Permissions,
    /// The job sets none and the workflow does.
    inherited: bool,
}

impl Granted<'_> {
    /// `level`: the level the token has for the scope. `None` when it cannot be told: the value is an expression or
    /// not a permission.
    fn level(&self, scope: &str) -> Option<u8> {
        let p = self.p;
        if let Some(all) = &p.all {
            if all.contains_expression() {
                return None;
            }
            return match go_to_lower(&all.value).as_str() {
                "read-all" => Some(clamp_level_for_scope(scope, LEVEL_READ)),
                "write-all" => Some(clamp_level_for_scope(scope, LEVEL_WRITE)),
                _ => None,
            };
        }
        let scopes = p.scopes.as_ref()?;
        let Some(s) = scopes.get(scope) else {
            return Some(LEVEL_NONE); // a scope that is not listed is none once any scope is set
        };
        if s.value.contains_expression() {
            return None;
        }
        match go_to_lower(&s.value.value).as_str() {
            "read" | "write" | "none" => Some(permission_level(&s.value.value)),
            _ => None,
        }
    }

    /// `missing`: the needs which the permissions do not grant. `None` when one of the scopes cannot be told.
    fn missing(&self, n: &PermNeeds) -> Option<(Vec<PermNeed>, Vec<PermNeed>)> {
        let mut all = Vec::new();
        for need in &n.all {
            if self.level(need.scope)? < need.level {
                all.push(*need);
            }
        }
        let mut any = Vec::new();
        if !n.any.is_empty() {
            let mut granted = false;
            for need in &n.any {
                if self.level(need.scope)? >= need.level {
                    granted = true;
                }
            }
            if !granted {
                any = n.any.clone();
            }
        }
        Some((all, any))
    }
}

/// `checkoutTrail`: follows the checkouts of a job to tell whether a push of a later step uses the GITHUB_TOKEN of the
/// job: the checkouts before it persist the token (the default) in the git configuration of the one repository.
#[derive(Default)]
struct CheckoutTrail {
    seen: usize,
    /// A checkout that does not persist the GITHUB_TOKEN of the job.
    custom: bool,
}

impl CheckoutTrail {
    /// `observe`: records the step, which comes before the next one.
    fn observe(&mut self, s: &Step) {
        let Some((a, r)) = step_action(s) else { return };
        if !r.is_repo_action("actions/checkout") {
            return;
        }
        self.seen += 1;
        if a.inputs_unknown() {
            self.custom = true; // the inputs may give a token or an SSH key
            return;
        }
        let st = ActionStep { step: s, act: a, ctx: None, job: None };
        if !st.token_is_github_token("token") || st.set("ssh-key") || st.set("repository") || st.set("path") {
            self.custom = true;
            return;
        }
        if st.set("persist-credentials") && !st.literal("persist-credentials").is_some_and(is_true_literal) {
            self.custom = true;
        }
    }

    /// `persists`: the checkouts before the step leave the GITHUB_TOKEN of the job in the git configuration and nothing
    /// in the job changes the credentials or the remote of git.
    fn persists(&self, ctx: &RunContext, job: &Job) -> bool {
        if self.seen == 0 || self.custom {
            return false;
        }
        !job_mentions(ctx, Some(job), GIT_CREDENTIAL_WORDS)
    }
}

/// `gitPushingFromCheckout`: the actions which push with the credentials that actions/checkout leaves in the git
/// configuration, and have no credential input of their own.
const GIT_PUSHING_FROM_CHECKOUT: &[&str] = &["stefanzweifel/git-auto-commit-action"];

/// `gitCredentialWords`: words (lower case) which show that the job sets up the credentials or the remote of git by
/// itself, so that a push does not use the token the checkout persisted.
const GIT_CREDENTIAL_WORDS: &[&str] = &[
    "insteadof",
    "credential",
    "sshcommand",
    "extraheader",
    "remote set-url",
    "remote add",
    "remote rename",
    "remote remove",
    "ssh-agent",
    "ssh-key",
    "git_ssh",
    "x-access-token",
    "gh auth",
    "git_askpass",
    "deploy_key",
    "deploy-key",
];

/// `ghTokenAssignRe`: a script which sets the token of the gh CLI itself. Go's `\b` and `\s` are ASCII.
static GH_TOKEN_ASSIGN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)(?:GH|GITHUB)_TOKEN[\t\n\f\r ]*=").unwrap());

/// `ghNeeds`: what the gh commands need: `gh <command> <subcommand>`.
fn gh_needs(command: &str, sub: &str) -> Option<PermNeeds> {
    let scope = match (command, sub) {
        ("release", "create" | "upload" | "edit" | "delete" | "delete-asset") => "contents",
        ("pr", "create") => "pull-requests",
        ("issue", "create") => "issues",
        ("workflow", "run") | ("run", "cancel" | "rerun") => "actions",
        _ => return None,
    };
    Some(PermNeeds { all: writes(&[scope]), ..Default::default() })
}

/// `stepRuns`: the step can be judged: it is not skipped by a condition that is false and it does not ignore its own
/// failure.
fn step_runs(s: &Step) -> bool {
    if is_statically_false(s.if_.as_ref()) {
        return false;
    }
    !s.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value)
}

/// `assignsToken`: the command is given a token on its own line: `GH_TOKEN=$PAT gh ...`.
fn assigns_token(sc: &Script, c: &Command) -> bool {
    c.assigns.iter().any(|&i| {
        matches!(
            go_to_upper(&sc.assignments[i].name).as_str(),
            "GH_TOKEN" | "GITHUB_TOKEN" | "GH_ENTERPRISE_TOKEN" | "GH_HOST" | "GH_REPO"
        )
    })
}

/// `ghCommandNeeds`: the needs of a gh command. A command for another repository or host is not judged.
fn gh_command_needs(c: &Command) -> Option<PermNeeds> {
    if c.positional.len() < 2 || c.has_flag(&["-R", "--repo", "--hostname"]) || c.has_flag(&["-h", "--help"]) {
        return None;
    }
    gh_needs(&c.positional[0].value, &c.positional[1].value)
}

/// `positionalWords`: the first n positional words of a command.
fn positional_words(c: &Command, n: usize) -> Vec<&str> {
    c.positional.iter().take(n).map(|w| w.value.as_str()).collect()
}

/// `pushesOrigin`: the `git push` pushes to the remote of the checkout, by its name or by the default remote, and
/// really pushes. A URL, a variable as the remote and a dry run are not judged.
fn pushes_origin(c: &Command, args: &[&str]) -> bool {
    let mut positional = Vec::new();
    for &a in args {
        match a {
            "--dry-run" | "-n" | "--help" | "-h" => return false,
            _ if a.starts_with('-') => {}
            _ => positional.push(a),
        }
    }
    if c.words.iter().any(|w| w.value == "-C" || w.subst) {
        return false;
    }
    positional.first().is_none_or(|&p| p == "origin")
}

/// `scriptChangesDirectory`: the script moves to another directory, where another repository may be.
fn script_changes_directory(s: &Script) -> bool {
    s.commands.iter().any(|c| matches!(c.name.as_str(), "cd" | "pushd" | "popd"))
}

impl RuleInsufficientPermissions {
    pub fn new() -> RuleInsufficientPermissions {
        RuleInsufficientPermissions {
            base: RuleBase::new(
                ID,
                "Checks that the explicit permissions of a job grant what its actions and commands need from the GITHUB_TOKEN",
            ),
            ctx: RunContext::default(),
            wf_permissions: None,
            wf_action: false,
        }
    }

    /// `checkStep`: judges one step.
    fn check_step(&self, job: &Job, s: &Step, trusted: &CheckoutTrail, pedantic: bool, out: &mut Vec<Emitted>) {
        match &s.exec {
            Some(Exec::Action(_)) => {
                let Some((a, r)) = step_action(s) else { return };
                if r.kind != UsesKind::Action || a.inputs_unknown() {
                    return;
                }
                let name = r.canonical_name();
                let pos = a.uses.as_ref().map(|u| u.pos).unwrap_or_default();
                if let Some(entry) = action_permission(&name) {
                    let needs = (entry.needs)(&ActionStep { step: s, act: a, ctx: Some(&self.ctx), job: Some(job) });
                    if !needs.pedantic || pedantic {
                        out.push(Emitted { pos, what: name, needs, end: None });
                    }
                } else if GIT_PUSHING_FROM_CHECKOUT.contains(&name.as_str()) && trusted.persists(&self.ctx, job) {
                    out.push(Emitted {
                        pos,
                        what: name,
                        needs: PermNeeds { all: writes(&["contents"]), ..Default::default() },
                        end: None,
                    });
                }
            }
            Some(Exec::Run(e)) => self.check_script(job, s, e, trusted, out),
            _ => {}
        }
    }

    /// `checkScript`: judges the commands of a script.
    fn check_script(&self, job: &Job, step: &Step, run: &ExecRun, trail: &CheckoutTrail, out: &mut Vec<Emitted>) {
        let Some(sc) = self.ctx.script(Some(run)) else { return };
        let value = &sc.run.value;
        let push = run.working_directory.is_none() && !script_changes_directory(&sc.script);
        let gh = self.gh_token_is_github_token(step)
            && !GH_TOKEN_ASSIGN_RE.is_match(value)
            && !go_to_lower(value).contains("gh auth");
        for c in &sc.script.commands {
            if c.tested || assigns_token(&sc.script, c) {
                continue;
            }
            if c.tool == "gh" && gh {
                if let Some(needs) = gh_command_needs(c) {
                    let (start, end) = sc.command_range(c);
                    out.push(Emitted {
                        pos: start,
                        what: format!("gh {}", positional_words(c, 2).join(" ")),
                        needs,
                        end: Some(end),
                    });
                }
                continue;
            }
            if let Some((sub, args)) = git_command(c)
                && sub == "push"
                && push
                && trail.persists(&self.ctx, job)
                && pushes_origin(c, &args)
            {
                let (start, end) = sc.command_range(c);
                out.push(Emitted {
                    pos: start,
                    what: "git push".into(),
                    needs: PermNeeds { all: writes(&["contents"]), ..Default::default() },
                    end: Some(end),
                });
            }
        }
    }

    /// `ghTokenIsGitHubToken`: the gh CLI of the step authenticates with the GITHUB_TOKEN of the job: the variable
    /// GH_TOKEN (which comes first) or GITHUB_TOKEN is set to it.
    fn gh_token_is_github_token(&self, step: &Step) -> bool {
        if env_is_dynamic(&self.ctx, step) {
            return false;
        }
        if let Some(v) = self.ctx.env_value(step, "GH_TOKEN") {
            return is_github_token_value(&v.value);
        }
        if let Some(v) = self.ctx.env_value(step, "GITHUB_TOKEN") {
            return is_github_token_value(&v.value);
        }
        false
    }

    /// `report`: reports the needs of one step that the permissions do not grant.
    fn report(&mut self, g: &Granted<'_>, e: Emitted) {
        let Some((all, any)) = g.missing(&e.needs) else { return };
        if all.is_empty() && any.is_empty() {
            return;
        }
        let has_of = |n: &PermNeed| {
            let l = g.level(n.scope).unwrap_or(LEVEL_NONE);
            go_quote(&format!("{}: {}", n.scope, permission_level_name(l)))
        };
        let mut want: Vec<String> = all.iter().map(|n| go_quote(&n.to_string())).collect();
        let mut has: Vec<String> = all.iter().map(has_of).collect();
        if !any.is_empty() {
            let alt: Vec<String> = any.iter().map(|n| go_quote(&n.to_string())).collect();
            has.extend(any.iter().map(has_of));
            want.push(alt.join(" or "));
        }
        let mut where_ = "this job";
        let mut fix = format!("grant {} in the \"permissions:\" of the job", want.join(" and "));
        if g.inherited {
            where_ = "the workflow (this job sets none)";
            fix += ", which replace the ones of the workflow, so list every scope the job needs";
        }
        let msg = format!(
            "{} needs {}, but the permissions of {} give {}, so the step fails. {}",
            e.what,
            want.join(" and "),
            where_,
            has.join(" and "),
            fix
        );
        let err = self.base.error_id_at(ID, e.pos, msg);
        if let Some(end) = e.end {
            err.end_line = end.line;
            err.end_column = end.col;
        }
    }
}

/// `jobCommandNeeds`: the commands and actions of the job which need a scope of the GITHUB_TOKEN that the table of the
/// actions does not know: the gh commands, git push and the actions which push with the credentials of the checkout.
/// The fix of missing-permissions uses it to tell that it cannot say what such a job needs.
pub fn job_command_needs(w: &Workflow, j: &Job) -> Vec<String> {
    let mut rule = RuleInsufficientPermissions::new();
    rule.ctx.enter_workflow(w);
    rule.ctx.enter_job(j);
    let mut found = Vec::new();
    let mut out = Vec::new();
    let mut trusted = CheckoutTrail::default();
    for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        if step_runs(s) {
            match &s.exec {
                Some(Exec::Action(_)) => {
                    if let Some((a, r)) = step_action(s)
                        && r.kind == UsesKind::Action
                        && !a.inputs_unknown()
                    {
                        let name = r.canonical_name();
                        if GIT_PUSHING_FROM_CHECKOUT.contains(&name.as_str()) && trusted.persists(&rule.ctx, j) {
                            found.push(name);
                        }
                    }
                }
                Some(Exec::Run(e)) => {
                    rule.check_script(j, s, e, &trusted, &mut out);
                    found.extend(out.drain(..).map(|e| e.what));
                }
                _ => {}
            }
        }
        if !is_statically_false(s.if_.as_ref()) {
            trusted.observe(s);
        }
    }
    found
}

impl Pass for RuleInsufficientPermissions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.wf_permissions = n.permissions.clone();
        self.wf_action = n.action.is_some();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        if !config_or_default(self.base.config()).rule_enabled(ID)
            || self.wf_action
            || n.workflow_call.is_some()
            || is_statically_false(n.if_.as_ref())
        {
            return Ok(());
        }
        // `effectivePermissions`: the explicit permissions of the job, else the ones of the workflow
        let wf_permissions = self.wf_permissions.take();
        let g = match (&n.permissions, &wf_permissions) {
            (Some(p), _) => Granted { p, inherited: false },
            (None, Some(p)) => Granted { p, inherited: true },
            (None, None) => {
                self.wf_permissions = wf_permissions;
                return Ok(());
            }
        };
        let pedantic = self.base.pedantic(ID);
        let mut out = Vec::new();
        let mut trusted = CheckoutTrail::default();
        for s in flatten_steps(n.steps.as_deref().unwrap_or_default()) {
            if step_runs(s) {
                self.check_step(n, s, &trusted, pedantic, &mut out);
            }
            if !is_statically_false(s.if_.as_ref()) {
                trusted.observe(s);
            }
        }
        for e in out {
            self.report(&g, e);
        }
        self.wf_permissions = wf_permissions;
        Ok(())
    }

    fn visit_job_post(&mut self, _: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }
}

impl Rule for RuleInsufficientPermissions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_| vec![Box::new(RuleInsufficientPermissions::new())],
};

#[cfg(test)]
mod tests;
