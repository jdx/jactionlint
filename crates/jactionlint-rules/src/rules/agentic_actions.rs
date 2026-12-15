//! The port of rule_agentic_actions.go: AI agent actions that outsiders can steer or that run with their safeguards
//! off. An agent reads text that an attacker writes (an issue, a comment, the code of a pull request) as
//! instructions, and then uses its tools with the secrets and the token of the job. It is a risk that
//! template-injection cannot describe: there is no escaping that makes text safe to read for an agent.
//!
//! v2 keeps the workflow in the rule between the callbacks. The port judges every job in `visit_workflow_pre`, where
//! it holds the workflow.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Env, Exec, ExecAction, Job, Step, Str, Workflow};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::template_injection::agent_actions::{AgentAction, agent_of};
use crate::rules::template_injection::{CtxRef, TiContext, expr_context_refs};
use crate::rules::triggers_util::config_or_default;
use crate::support::environment_gate::{EnvironmentGates, no_gate};
use crate::support::exprs::scan_exprs;
use crate::support::posture::{action_input, flatten_steps, step_action};

const ID: &str = "agentic-actions";

/// `agentUntrustedTriggers`: the events that people without write access can cause, and whose payload they write: an
/// issue, a comment, a review, a discussion, or the metadata of a pull request from a fork which a privileged
/// workflow processes. pull_request is not among them: a workflow it starts from a fork has a read-only token and no
/// secrets, so an agent in it has nothing to steal or write.
///
/// workflow_run is not among them either: it is as safe as the workflow it follows, which this rule cannot see. Its
/// documented use for pull requests of contributors is an open gate, see `gate_trigger`.
const AGENT_UNTRUSTED_TRIGGERS: &[&str] = &[
    "issues",
    "issue_comment",
    "pull_request_target",
    "discussion",
    "discussion_comment",
    "pull_request_review",
    "pull_request_review_comment",
];

/// `agentCheckoutTriggers`: the events whose workflows run in the base repository while a pull request from a fork
/// is there to be checked out.
const AGENT_CHECKOUT_TRIGGERS: &[&str] =
    &["pull_request_target", "issue_comment", "workflow_run", "pull_request_review", "pull_request_review_comment"];

/// `agentGuardMarkers`: the texts of a condition that restrict a job to people the workflow trusts.
const AGENT_GUARD_MARKERS: &[&str] =
    &["author_association", "github.actor", "triggering_actor", "sender.login", "user.login", "event.label.name"];

/// `agentPRHeadMarkers`: the texts of a checkout input that select code of a pull request.
const AGENT_PR_HEAD_MARKERS: &[&str] =
    &["pull_request.head", "head_ref", "workflow_run.head", "refs/pull/", "pull_request.merge_commit_sha"];

static SHELL_VAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)").unwrap());

/// `RuleAgenticActions`.
pub struct RuleAgenticActions {
    base: RuleBase,
    /// The first event of the workflow that outsiders can cause, or empty.
    trigger: String,
    /// The first event of the workflow for which an open gate matters: `trigger`, or workflow_run.
    gate_trigger: String,
    /// The first event of the workflow that runs with a fork's pull request at hand.
    checkout_trigger: String,
    any_trigger: bool,
    /// Whether the environment of a job holds it back, with the online checks.
    gates: Option<EnvironmentGates>,
}

impl RuleAgenticActions {
    /// `NewRuleAgenticActions`: with `any_trigger` the unsafe settings of an agent are also reported in a workflow
    /// that outsiders cannot trigger.
    pub fn new(any_trigger: bool) -> RuleAgenticActions {
        RuleAgenticActions {
            base: RuleBase::new(
                ID,
                "Checks for AI agent actions which outsiders can steer or whose safeguards are off",
            ),
            trigger: String::new(),
            gate_trigger: String::new(),
            checkout_trigger: String::new(),
            any_trigger,
            gates: None,
        }
    }

    /// `VisitJobPre`.
    fn visit_job(&mut self, wf: &Workflow, n: &Job) {
        let steps = flatten_steps(n.steps.as_deref().unwrap_or_default());
        for (i, s) in steps.iter().enumerate() {
            let Some(Exec::Action(a)) = &s.exec else { continue };
            if a.inputs_unknown() {
                continue; // the inputs (the tools, the prompt) are not known when "with:" is an expression
            }
            if let Some(agent) = agent_of(a) {
                self.check_agent(wf, n, &steps[..i], s, a, agent);
            }
        }
    }

    fn check_agent(
        &mut self,
        wf: &Workflow,
        job: &Job,
        prev: &[&Step],
        step: &Step,
        a: &ExecAction,
        agent: &AgentAction,
    ) {
        let ctx = TiContext { wf: Some(wf), job: Some(job), step: Some(step), ..Default::default() };
        let token = token_permissions_note(wf, job);
        let mut exposed = false;

        // A job whose token can only write issues, pull requests or discussions is the setup that the actions
        // document for triage and labeling, and so is an agent that is limited to a few tools or to a read-only
        // sandbox: a steered agent can do little. It still holds its API key.
        let limited = token_is_limited(wf, job) || agent.restricted.is_some_and(|r| r(a));

        // A gated action runs for users with write access only, unless an input opens the gate. exposed is whether
        // outsiders can steer the agent, limited or not: a limited agent still holds its secrets and can print them,
        // so the secrets of its environment are checked for it as well.
        if agent.gated && !self.gate_trigger.is_empty() {
            for g in agent.open_gate {
                if action_input(a, g.input) == Some(g.wildcard) {
                    exposed = true;
                    if limited {
                        continue;
                    }
                    let who = if self.gate_trigger == "workflow_run" {
                        "follows a workflow that outsiders can start"
                    } else {
                        "anyone can cause on a public repository"
                    };
                    let pos = a.inputs.as_ref().and_then(|i| i.get(g.input)).map(|i| i.value.pos).unwrap_or_default();
                    self.base.report_id(
                        ID,
                        pos,
                        format!(
                            "{} is {}, so {} can start {}, although the action checks for write access otherwise. this workflow runs on {}, which {who}, and the text they write steers the agent{token}. list the users you trust instead of the wildcard",
                            go_quote(g.input),
                            go_quote(g.wildcard),
                            g.who,
                            agent.title,
                            go_quote(&self.gate_trigger),
                        ),
                    );
                }
            }
        }
        if !agent.gated && !self.trigger.is_empty() {
            let (guarded, gate) = job_checks_who_started(wf, self.gates.as_ref(), job, prev, Some(step));
            if !guarded {
                exposed = true;
                if !limited {
                    let pos = a.uses.as_ref().map(|u| u.pos).unwrap_or_default();
                    self.base.report_id(
                        ID,
                        pos,
                        format!(
                            "{} does not check who started it, and this workflow runs on {}, which anyone can cause on a public repository. the text they write steers the agent, which has the secrets of the job{token}{gate}. restrict the job with an if: on github.event.comment.author_association (OWNER, MEMBER or COLLABORATOR) or on a label that only maintainers add, run it in an environment with required reviewers, or limit the agent to the few tools it needs",
                            agent.title,
                            go_quote(&self.trigger),
                        ),
                    );
                }
            }
        }

        if let Some(unsafe_) = agent.unsafe_
            && (!self.trigger.is_empty() || self.any_trigger)
        {
            for is in unsafe_(a, runs_on_windows(job)) {
                let when = if self.trigger.is_empty() {
                    "an agent can be steered by any text it reads".to_string()
                } else {
                    format!(
                        "this workflow runs on {}, so outsiders steer the agent with the text they write",
                        go_quote(&self.trigger)
                    )
                };
                self.base.report_id(
                    ID,
                    is.pos,
                    format!(
                        "{}: {}. {when}. allow only the exact commands that the task needs, and keep the token and the secrets of the job to the minimum",
                        agent.title, is.msg
                    ),
                );
            }
        }

        // Data of an attacker that reaches the prompt by an environment variable is as dangerous as data pasted in
        // it; template-injection reports the ${{ env.X }} spelling and this the one the agent reads itself. Triage
        // has to show the text to the agent, so an agent that can do little (limited) is accepted.
        for name in agent.prompts {
            let Some(input) = a.inputs.as_ref().and_then(|i| i.get(*name)) else { continue };
            if limited {
                continue;
            }
            let mut seen = HashSet::new();
            for m in SHELL_VAR_RE.captures_iter(&input.value.value) {
                let var = m.get(1).unwrap().as_str();
                if !seen.insert(var) {
                    continue;
                }
                if let Some(src) = ctx.env_taint(var, 0) {
                    self.base.report_id(
                        ID,
                        input.value.pos,
                        format!(
                            "the {} input of {} tells the agent to read the environment variable {}, which holds the potentially untrusted input {}. the agent follows instructions in it as it would in the prompt. do not give the agent text of outsiders as instructions: let it read the data with a read-only tool, and keep the permissions and secrets of the job to the minimum",
                            go_quote(name),
                            agent.title,
                            go_quote(var),
                            go_quote(&src),
                        ),
                    );
                }
            }
        }

        if exposed {
            let trigger = if self.trigger.is_empty() { self.gate_trigger.clone() } else { self.trigger.clone() };
            self.check_secrets_in_env(wf, job, step, a, agent, &trigger);
        }

        if !self.checkout_trigger.is_empty() {
            self.check_pull_request_checkout(prev, a, agent);
        }
    }

    /// `checkSecretsInEnv`: a secret other than GITHUB_TOKEN in the environment of an agent that outsiders can steer:
    /// its shell tool can print the environment.
    fn check_secrets_in_env(
        &mut self,
        wf: &Workflow,
        job: &Job,
        step: &Step,
        a: &ExecAction,
        agent: &AgentAction,
        trigger: &str,
    ) {
        let msg = |r: &CtxRef<'_>, src: &str| {
            format!(
                "the secret {} is in the environment of {}, which outsiders can steer through the text of this workflow's {} trigger. its shell can print the environment. pass the secret only to the steps that need it, never to the agent, and use the GITHUB_TOKEN of the job with minimal permissions for GitHub",
                go_quote(&r.display(src)),
                agent.title,
                go_quote(trigger)
            )
        };
        let envs: [Option<&Env>; 3] = [step.env.as_ref(), job.env.as_ref(), wf.env.as_ref()];
        for env in envs.into_iter().flatten() {
            for x in env.expression.iter().chain(env.inserts.iter()) {
                if let Some(m) = secret_ref_of(x, &msg) {
                    self.base.report_id(ID, x.pos, m);
                }
            }
            let Some(vars) = &env.vars else { continue };
            let mut names: Vec<&String> = vars.keys().collect();
            names.sort();
            for n in names {
                let v = &vars[n].value;
                if let Some(m) = secret_ref_of(v, &msg) {
                    self.base.report_id(ID, v.pos, m);
                }
            }
        }
        // Some actions take the environment of the agent as an input
        for name in agent.env_inputs {
            let Some(input) = a.inputs.as_ref().and_then(|i| i.get(*name)) else { continue };
            let v = &input.value;
            let m = secret_ref_of(v, &|r: &CtxRef<'_>, src: &str| {
                format!(
                    "the secret {} is in the environment of {} (the {} input), which outsiders can steer through the text of this workflow's {} trigger. its shell can print the environment. pass the secret only to the steps that need it, never to the agent, and use the GITHUB_TOKEN of the job with minimal permissions for GitHub",
                    go_quote(&r.display(src)),
                    agent.title,
                    go_quote(name),
                    go_quote(trigger)
                )
            });
            if let Some(m) = m {
                self.base.report_id(ID, v.pos, m);
            }
        }
    }

    /// `checkPullRequestCheckout`: an agent that runs in a workspace holding the code of a pull request.
    fn check_pull_request_checkout(&mut self, prev: &[&Step], a: &ExecAction, agent: &AgentAction) {
        if let Some(p) = prev.iter().find(|p| checks_out_pull_request(p)) {
            let pos = a.uses.as_ref().map(|u| u.pos).unwrap_or_default();
            self.base.report_id(
                ID,
                pos,
                format!(
                    "{} runs in a workspace that holds the code of a pull request (checked out in the step {}), and this workflow runs on {}, with the secrets of the base repository. the agent reads its instructions and configuration from the workspace (files such as CLAUDE.md, AGENTS.md, GEMINI.md, .claude/settings.json, .mcp.json and .gemini/settings.json), so the pull request can add instructions, hooks and tool servers. check out the base branch in the workspace and put the pull request in a subdirectory with \"path:\"",
                    agent.title,
                    step_label(p),
                    go_quote(&self.checkout_trigger),
                ),
            );
        }
    }
}

/// `secretRefOf`: the first secret other than GITHUB_TOKEN which the value expands, given to `f` with the text of its
/// expression.
pub fn secret_ref_of(v: &Str, f: &dyn Fn(&CtxRef<'_>, &str) -> String) -> Option<String> {
    for sp in scan_exprs(v) {
        for r in expr_context_refs(&sp.node) {
            if r.path[0] == "secrets" && (r.path.len() < 2 || r.path[1] != "github_token") {
                return Some(f(&r, &sp.src));
            }
        }
    }
    None
}

/// `stepLabel`.
fn step_label(s: &Step) -> String {
    if let Some(n) = &s.name
        && !n.value.is_empty()
    {
        return go_quote(&n.value);
    }
    // v2 has "before it" for a step without a position, which the parser never makes
    format!("at line {}", s.pos.line)
}

/// `checksOutPullRequest`: the step puts code of a pull request in the workspace root.
fn checks_out_pull_request(s: &Step) -> bool {
    match &s.exec {
        Some(Exec::Action(e)) => {
            let Some((_, u)) = step_action(s) else { return false };
            if !u.is_repo_action("actions/checkout") {
                return false;
            }
            if let Some(p) = action_input(e, "path")
                && !p.is_empty()
                && p != "."
                && p != "./"
            {
                return false; // a subdirectory is the pattern the actions recommend
            }
            for name in ["ref", "repository"] {
                if let Some(v) = action_input(e, name) {
                    let lower = go_to_lower(v);
                    if AGENT_PR_HEAD_MARKERS.iter().any(|m| lower.contains(m)) {
                        return true;
                    }
                }
            }
            false
        }
        Some(Exec::Run(e)) => e.run.as_ref().is_some_and(|r| {
            let lower = go_to_lower(&r.value);
            lower.contains("gh pr checkout") || lower.contains("refs/pull/")
        }),
        _ => false,
    }
}

/// `jobChecksWhoStarted`: the check of the user that agentic-actions and comment-trigger-authorization share. The
/// step is the one that is judged (`None` when the job as a whole is), `prev` are the steps of the job before it, and
/// `gates` (`None` without the online checks) tells whether the environment of a job holds it back. The text is the
/// note about an environment which is no gate, as ". text", for the message.
pub fn job_checks_who_started(
    wf: &Workflow,
    gates: Option<&EnvironmentGates>,
    job: &Job,
    prev: &[&Step],
    step: Option<&Step>,
) -> (bool, String) {
    // What needs no lookup comes first: a condition or a step that guards the job decides without asking GitHub
    if guard_in_cond(job.if_.as_ref()) || step.is_some_and(|s| guard_in_cond(s.if_.as_ref())) || steps_guard(prev) {
        return (true, String::new());
    }
    let mut needed = Vec::new();
    for id in job.needs.iter().flatten() {
        if let Some(j) = wf.jobs.as_ref().and_then(|m| m.get(&go_to_lower(&id.value))) {
            if guard_in_cond(j.if_.as_ref()) || steps_guard(&flatten_steps(j.steps.as_deref().unwrap_or_default())) {
                return (true, String::new());
            }
            needed.push(j);
        }
    }
    // The reviewers of an environment guard the job, unless the online checks find that it has none. The first
    // environment which is no gate is told in the message.
    let mut gate = String::new();
    for j in std::iter::once(job).chain(needed) {
        if j.environment.is_none() {
            continue;
        }
        let Some(note) = no_gate(gates, j) else { return (true, String::new()) };
        if gate.is_empty() {
            gate = format!(". {note}");
        }
    }
    (false, gate)
}

/// `guardInCond`.
fn guard_in_cond(c: Option<&Str>) -> bool {
    let Some(c) = c else { return false };
    let lower = go_to_lower(&c.value);
    AGENT_GUARD_MARKERS.iter().any(|m| lower.contains(m))
}

/// `commandActionsCheckingUser`: the actions that read a command from a comment and check the permission of the
/// commenter, each with an input of its own for the level (from the action.yml of each; the default is write, or
/// "write,admin" for the two that take a list).
const COMMAND_ACTIONS_CHECKING_USER: &[(&str, &str)] = &[
    ("peter-evans/slash-command-dispatch", "permission"),
    ("xt0rted/slash-command-action", "permission-level"),
    ("github/command", "permissions"),
    ("github/branch-deploy", "permissions"),
];

/// `admitsEveryone`: the level (or list of levels) of a command action lets every commenter in: `none`, or `read`,
/// which everybody who can comment on a public repository has. A value that is an expression is not known and
/// counts as a check.
fn admits_everyone(v: &str) -> bool {
    if v.contains("${{") {
        return false;
    }
    go_to_lower(v).split([',', ' ', '|']).any(|p| p == "none" || p == "read")
}

/// `usesAction`: the lower case `uses:` value names the action: the name is followed by `@` (the ref), `/` (a path
/// in the repository) or the end, so `github/command` is not `github/commands@v1`.
pub fn uses_action(uses: &str, name: &str) -> bool {
    match uses.strip_prefix(name) {
        Some(rest) => rest.is_empty() || rest.starts_with('@') || rest.starts_with('/'),
        None => false,
    }
}

/// `stepsGuard`.
fn steps_guard(steps: &[&Step]) -> bool {
    for s in steps {
        if guard_in_cond(s.if_.as_ref()) {
            return true;
        }
        match &s.exec {
            Some(Exec::Run(e)) => {
                if let Some(r) = &e.run {
                    let lower = go_to_lower(&r.value);
                    if [
                        "collaborators/",
                        "/permission",
                        "author_association",
                        "github_actor",
                        "github.actor",
                        "user.login",
                        "sender.login",
                    ]
                    .iter()
                    .any(|m| lower.contains(m))
                    {
                        return true;
                    }
                }
            }
            Some(Exec::Action(e)) => {
                let Some(uses) = &e.uses else { continue };
                let lower = go_to_lower(&uses.value);
                if lower.contains("permission") || lower.contains("membership") {
                    return true;
                }
                // the command actions that look up the permission of the commenter themselves (unless told not to)
                for (name, input) in COMMAND_ACTIONS_CHECKING_USER {
                    if uses_action(&lower, name) {
                        if action_input(e, input).is_some_and(admits_everyone) {
                            break;
                        }
                        return true;
                    }
                }
                // a script that asks the API who the user is: actions/github-script
                if let Some(input) = e.inputs.as_ref().and_then(|i| i.get("script"))
                    && uses_action(&lower, "actions/github-script")
                {
                    let script = go_to_lower(&input.value.value);
                    if [
                        "collaborator",
                        "membership",
                        "permission",
                        "author_association",
                        "user.login",
                        "sender.login",
                        "context.actor",
                    ]
                    .iter()
                    .any(|m| script.contains(m))
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// `runsOnWindows`.
fn runs_on_windows(job: &Job) -> bool {
    job.runs_on
        .as_ref()
        .and_then(|r| r.labels.as_ref())
        .is_some_and(|ls| ls.iter().any(|l| go_to_lower(&l.value).contains("windows")))
}

/// `tokenIsLimited`: the permissions of the job are set and grant no write access other than to issues, pull requests
/// and discussions.
fn token_is_limited(w: &Workflow, j: &Job) -> bool {
    let Some(p) = j.permissions.as_ref().or(w.permissions.as_ref()) else {
        return false; // the default token of the repository may be able to write everything
    };
    if let Some(all) = &p.all {
        return all.value != "write-all";
    }
    p.scopes.iter().flatten().all(|(name, s)| {
        s.value.value != "write" || matches!(go_to_lower(name).as_str(), "issues" | "pull-requests" | "discussions")
    })
}

/// `tokenPermissionsNote`: which scopes the token of the job can write, as a suffix for a message. It is empty when
/// the job sets no permissions or only reads.
fn token_permissions_note(w: &Workflow, j: &Job) -> String {
    let Some(p) = j.permissions.as_ref().or(w.permissions.as_ref()) else { return String::new() };
    if let Some(all) = &p.all {
        if all.value == "write-all" {
            return ", and its token can write every scope".to_string();
        }
        return String::new();
    }
    let mut scopes: Vec<&str> =
        p.scopes.iter().flatten().filter(|(_, s)| s.value.value == "write").map(|(n, _)| n.as_str()).collect();
    if scopes.is_empty() {
        return String::new();
    }
    scopes.sort();
    format!(", and its token can write {}", scopes.join(", "))
}

impl Pass for RuleAgenticActions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.trigger.clear();
        self.gate_trigger.clear();
        self.checkout_trigger.clear();
        for e in n.trigger_events() {
            let name = e.event_name();
            let untrusted = AGENT_UNTRUSTED_TRIGGERS.contains(&name);
            if untrusted && self.trigger.is_empty() {
                self.trigger = name.to_string();
            }
            if (untrusted || name == "workflow_run") && self.gate_trigger.is_empty() {
                self.gate_trigger = name.to_string();
            }
            if AGENT_CHECKOUT_TRIGGERS.contains(&name) && self.checkout_trigger.is_empty() {
                self.checkout_trigger = name.to_string();
            }
        }
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            self.visit_job(n, j);
        }
        Ok(())
    }
}

impl Rule for RuleAgenticActions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn new(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let cfg = config_or_default(env.config.as_deref());
    if !cfg.rule_enabled(ID) {
        return Vec::new();
    }
    let any_trigger = cfg.rule_option_bool(ID, "any-trigger").unwrap_or(false);
    let mut r = RuleAgenticActions::new(any_trigger);
    r.gates = EnvironmentGates::new(env, env.rule_debug());
    vec![Box::new(r)]
}

/// The factory of v2 (`registerRuleFactory("agentic-actions", ...)`).
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::CallerDependent, action_except: &[], new };

#[cfg(test)]
mod tests {
    //! The tests of the rule in agent_actions_test.go. The goldens testdata/err/agentic_actions*.yaml cover the
    //! messages.

    use jactionlint_config::Config;

    use super::FACTORY;
    use crate::rules::triggers_test::{config, lint, rule_config};

    /// `lintAgentTest`: the messages of the findings of agentic-actions.
    fn agent_msgs(src: &str) -> Vec<String> {
        msgs(Some(rule_config(&["agentic-actions"])), src)
    }

    fn msgs(cfg: Option<Config>, src: &str) -> Vec<String> {
        lint(&[&FACTORY], cfg, src).into_iter().filter(|e| e.id == "agentic-actions").map(|e| e.message).collect()
    }

    fn table(head: &str, tests: &[(&str, &str, usize)]) {
        for (name, body, want) in tests {
            let got = agent_msgs(&format!("{head}{body}"));
            assert_eq!(got.len(), *want, "{name}: {got:?}");
        }
    }

    #[test]
    fn guards() {
        table(
            "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n",
            &[
                ("unguarded", "    steps:\n      - uses: actions/ai-inference@v3\n", 1),
                (
                    "job if on the association",
                    "    if: github.event.issue.author_association == 'OWNER'\n    steps:\n      - uses: actions/ai-inference@v3\n",
                    0,
                ),
                (
                    "step if on the actor",
                    "    steps:\n      - uses: actions/ai-inference@v3\n        if: github.actor == 'octocat'\n",
                    0,
                ),
                (
                    "label",
                    "    if: github.event.label.name == 'ai'\n    steps:\n      - uses: actions/ai-inference@v3\n",
                    0,
                ),
                ("environment", "    environment: ai\n    steps:\n      - uses: actions/ai-inference@v3\n", 0),
                (
                    "permission step",
                    "    steps:\n      - uses: actions-cool/check-user-permission@v2\n      - uses: actions/ai-inference@v3\n",
                    0,
                ),
                (
                    "collaborator check",
                    "    steps:\n      - run: gh api repos/$R/collaborators/$U/permission\n      - uses: actions/ai-inference@v3\n",
                    0,
                ),
                (
                    "a condition that merely mentions the word later is not a guard",
                    "    steps:\n      - uses: actions/ai-inference@v3\n      - run: echo permission\n",
                    1,
                ),
                (
                    "unrelated if",
                    "    if: github.event.issue.title != ''\n    steps:\n      - uses: actions/ai-inference@v3\n",
                    1,
                ),
                ("expression uses is skipped", "    steps:\n      - uses: ${{ github.event.issue.title }}\n", 0),
            ],
        );
    }

    #[test]
    fn needs_job_guard() {
        let src = "on: issue_comment\njobs:\n  check:\n    runs-on: ubuntu-latest\n    if: github.event.comment.author_association == 'MEMBER'\n    steps:\n      - run: echo ok\n  agent:\n    needs: [Check]\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/ai-inference@v3\n";
        assert_eq!(agent_msgs(src), Vec::<String>::new(), "the job it needs restricts the user");
    }

    #[test]
    fn pull_request_checkout() {
        let head = "on: pull_request_target\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: x\n    steps:\n";
        let agent = "      - uses: anthropics/claude-code-action@v1\n";
        for (name, steps, want) in [
            (
                "head sha",
                "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha }}\n",
                1,
            ),
            (
                "fork repository",
                "      - uses: actions/checkout@v4\n        with:\n          repository: ${{ github.event.pull_request.head.repo.full_name }}\n",
                1,
            ),
            (
                "head ref",
                "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.head_ref }}\n",
                1,
            ),
            ("gh pr checkout", "      - run: gh pr checkout ${{ github.event.number }}\n", 1),
            (
                "subdirectory",
                "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha }}\n          path: pr\n",
                0,
            ),
            ("base branch", "      - uses: actions/checkout@v4\n", 0),
        ] {
            let got = agent_msgs(&format!("{head}{steps}{agent}"));
            assert_eq!(got.len(), want, "{name}: {got:?}");
        }
        let src = format!(
            "{head}{agent}      - uses: actions/checkout@v4\n        with:\n          ref: ${{{{ github.event.pull_request.head.sha }}}}\n"
        );
        assert_eq!(agent_msgs(&src), Vec::<String>::new(), "checkout after the agent");
    }

    #[test]
    fn codex_on_windows() {
        let src = "on: issues\njobs:\n  a:\n    runs-on: [self-hosted, Windows]\n    environment: x\n    steps:\n      - uses: openai/codex-action@v1\n        with:\n          safety-strategy: unsafe\n";
        assert_eq!(agent_msgs(src), Vec::<String>::new(), "Windows runners need it");
        assert_eq!(agent_msgs(&src.replace("[self-hosted, Windows]", "ubuntu-latest")).len(), 1);
    }

    #[test]
    fn off() {
        let src =
            "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/ai-inference@v3\n";
        assert_eq!(msgs(Some(config("rules:\n  agentic-actions: off\n")), src), Vec::<String>::new());
    }

    #[test]
    fn limited_token() {
        let head = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
        let step = "    steps:\n      - uses: openai/codex-action@v1\n        with:\n          allow-users: '*'\n";
        for (name, perms, want) in [
            ("not set", "", 1),
            ("empty", "    permissions: {}\n", 0),
            ("read-all", "    permissions: read-all\n", 0),
            ("write-all", "    permissions: write-all\n", 1),
            ("issues", "    permissions:\n      issues: write\n      pull-requests: write\n      contents: read\n", 0),
            ("contents", "    permissions:\n      contents: write\n", 1),
            ("id-token", "    permissions:\n      id-token: write\n", 1),
        ] {
            let got = agent_msgs(&format!("{head}{perms}{step}"));
            assert_eq!(got.len(), want, "{name}: {got:?}");
        }
        // The workflow level counts when the job sets nothing
        let src = format!("on: issues\npermissions:\n  issues: write\njobs:\n  a:\n    runs-on: ubuntu-latest\n{step}");
        assert_eq!(agent_msgs(&src), Vec::<String>::new());
    }

    #[test]
    fn workflow_run() {
        // the workflow it follows decides who can reach it, which the rule cannot see
        table(
            "on:\n  workflow_run:\n    workflows: [CI]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n",
            &[
                ("ungated agent", "      - uses: actions/ai-inference@v3\n", 0),
                (
                    "unsafe settings",
                    "      - uses: anthropics/claude-code-action@v1\n        with:\n          claude_args: --dangerously-skip-permissions\n",
                    0,
                ),
                (
                    "open gate",
                    "      - uses: anthropics/claude-code-action@v1\n        with:\n          allowed_non_write_users: '*'\n",
                    1,
                ),
                (
                    "head checkout",
                    "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.workflow_run.head_sha }}\n      - uses: actions/ai-inference@v3\n",
                    1,
                ),
            ],
        );
    }

    #[test]
    fn restricted() {
        let head = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n      - uses: google-github-actions/run-gemini-cli@v0\n        with:\n";
        for (name, settings, want) in [
            ("none", "prompt: hi", 1),
            ("core tools", r#"settings: '{"tools":{"core":["run_shell_command(gh issue edit)"]}}'"#, 0),
            ("legacy core tools", r#"settings: '{"coreTools":["run_shell_command(gh issue edit)"]}'"#, 0),
            ("core tools with a shell", r#"settings: '{"tools":{"core":["run_shell_command"]}}'"#, 1),
            ("empty list", r#"settings: '{"tools":{"core":[]}}'"#, 1),
            ("not json", "settings: not-json", 1),
        ] {
            let got = agent_msgs(&format!("{head}          {settings}\n"));
            assert_eq!(got.len(), want, "{name}: {got:?}");
        }
    }

    /// Settings with a key more than once are decoded as `json.Unmarshal` decodes them into the struct of v2: every
    /// member decodes in order into its field, matched ignoring case, so a later object adds to an earlier one, a
    /// null keeps what is there, and a value of the wrong type in any of them makes the settings unreadable.
    #[test]
    fn settings_with_duplicate_keys() {
        let on = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n";
        let claude = format!("{on}      - uses: anthropics/claude-code-action@v1\n        with:\n");
        let gemini = format!("{on}      - uses: google-github-actions/run-gemini-cli@v0\n        with:\n");
        let bypass = "\"permissions.defaultMode: bypassPermissions\" turns off every permission check of Claude Code";
        let bash = "the allowed tools of Claude Code: \"Bash\" lets the agent run any shell command";
        let shell = "skips the confirmation of a tool: \"run_shell_command\"";
        let gate = "run-gemini-cli does not check who started it";
        let open = "\"allowed_non_write_users\" is \"*\"";
        for (name, head, settings, want) in [
            (
                "an earlier value of the wrong type",
                &claude,
                r#"{"permissions": {"defaultMode": 1}, "permissions": {"defaultMode": "bypassPermissions"}}"#,
                None,
            ),
            (
                "an earlier object of the wrong type",
                &claude,
                r#"{"permissions": 1, "permissions": {"defaultMode": "bypassPermissions"}}"#,
                None,
            ),
            (
                "an earlier nested object",
                &claude,
                r#"{"permissions": {"allow": ["Bash"]}, "permissions": {"defaultMode": "default"}}"#,
                Some(bash),
            ),
            (
                "a later null",
                &claude,
                r#"{"Permissions": {"defaultMode": "bypassPermissions"}, "permissions": null}"#,
                Some(bypass),
            ),
            (
                "a later null mode",
                &claude,
                r#"{"permissions": {"defaultMode": "bypassPermissions", "DEFAULTMODE": null}}"#,
                Some(bypass),
            ),
            (
                "a null element keeps the earlier one",
                &claude,
                r#"{"permissions": {"allow": ["Bash"]}, "PERMISSIONS": {"allow": [null]}}"#,
                Some(bash),
            ),
            (
                "a null element beyond a shorter list",
                &claude,
                r#"{"permissions": {"allow": ["Read", "Bash"]}, "permissions": {"allow": ["Edit"]}, "permissions": {"allow": [null, null]}}"#,
                Some(bash),
            ),
            (
                "an empty list in between",
                &claude,
                r#"{"permissions": {"allow": ["Read", "Bash"]}, "permissions": {"allow": []}, "permissions": {"allow": [null, null]}}"#,
                None,
            ),
            (
                "Gemini: a later empty object",
                &gemini,
                r#"{"tools": {"allowed": ["run_shell_command"]}, "Tools": {}}"#,
                Some(shell),
            ),
            (
                "Gemini: a shell in an earlier tools.core",
                &gemini,
                r#"{"coreTools": ["read_file"], "tools": {"core": ["run_shell_command"]}, "tools": {}}"#,
                Some(gate),
            ),
            (
                "Gemini: an earlier coreTools of the wrong type",
                &gemini,
                r#"{"coreTools": 1, "coreTools": ["read_file"]}"#,
                Some(gate),
            ),
            (
                "Gemini: limited",
                &gemini,
                r#"{"coreTools": ["read_file"], "tools": {"core": ["glob"]}, "tools": {}}"#,
                None,
            ),
            (
                "Claude: an earlier allow of the wrong type",
                &format!("{claude}          allowed_non_write_users: '*'\n"),
                r#"{"permissions": {"allow": [1]}, "permissions": {"allow": ["Read"]}}"#,
                Some(open),
            ),
        ] {
            let got = agent_msgs(&format!("{head}          settings: '{settings}'\n"));
            match want {
                None => assert_eq!(got, Vec::<String>::new(), "{name}"),
                Some(want) => assert!(got.iter().any(|m| m.contains(want)), "{name}: want {want:?}, got {got:?}"),
            }
        }
    }

    #[test]
    fn settings_with_expressions() {
        // an expression in a detail of the settings does not hide the list of tools
        let src = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n      - uses: google-github-actions/run-gemini-cli@v0\n        with:\n          settings: |-\n            {\"telemetry\": {\"enabled\": ${{ vars.X != '' }}}, \"tools\": {\"core\": [\"run_shell_command(echo)\"]}}\n";
        assert_eq!(agent_msgs(src), Vec::<String>::new());
        // an expression is never taken for a risky value
        let src = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: openai/codex-action@v1\n        with:\n          safety-strategy: ${{ vars.S }}\n";
        assert_eq!(agent_msgs(src), Vec::<String>::new());
    }

    /// A limited agent still holds its secrets, and a steered agent can print them: the open gate is accepted for a
    /// token that can only write issues, the secret in the environment is not.
    #[test]
    fn secrets_of_a_limited_agent() {
        let src = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    permissions:\n      issues: write\n    steps:\n      - uses: anthropics/claude-code-action@v1\n        env:\n          DEPLOY_KEY: ${{ secrets.DEPLOY_KEY }}\n        with:\n          allowed_non_write_users: '*'\n";
        let got = agent_msgs(src);
        assert!(got.len() == 1 && got[0].contains("DEPLOY_KEY"), "want only the secret, got {got:?}");
    }

    #[test]
    fn secrets_message_names_the_trigger() {
        let src = "on:\n  workflow_run:\n    workflows: [CI]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: anthropics/claude-code-action@v1\n        env:\n          DEPLOY_KEY: ${{ secrets.DEPLOY_KEY }}\n        with:\n          allowed_non_write_users: '*'\n";
        let got = agent_msgs(src);
        let secret = got.iter().rfind(|m| m.contains("DEPLOY_KEY")).cloned().unwrap_or_default();
        assert!(secret.contains(r#""workflow_run" trigger"#), "the message must name the trigger: {secret:?}");
    }

    #[test]
    fn secrets_in_the_env_input() {
        let src = "on: issue_comment\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: anthropics/claude-code-action@v1\n        with:\n          allowed_non_write_users: '*'\n          claude_env: |\n            API_TOKEN: ${{ secrets.API_TOKEN }}\n";
        let got = agent_msgs(src);
        assert!(got.iter().any(|m| m.contains("API_TOKEN") && m.contains("claude_env")), "{got:?}");
    }

    #[test]
    fn restricted_by_expression() {
        let head = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n      - uses: anthropics/claude-code-action@v1\n        with:\n          allowed_non_write_users: '*'\n";
        for (name, with, want) in [
            ("exact rules", "          claude_args: --allowedTools Edit,Read\n", 0),
            ("rules from an expression", "          claude_args: --allowedTools ${{ vars.TOOLS }}\n", 1),
            ("expression among rules", "          claude_args: --allowedTools Edit,${{ vars.TOOLS }}\n", 1),
            ("wildcard with a flag", "          claude_args: --allowedTools 'Bash(python -c:*)'\n", 1),
        ] {
            let got = agent_msgs(&format!("{head}{with}"));
            assert!(got.len() >= want && (want != 0 || got.is_empty()), "{name}: {got:?}");
        }
    }

    #[test]
    fn secrets_expression_env() {
        let head = "on: issues\njobs:\n  a:\n    runs-on: ubuntu-latest\n";
        let step = "    steps:\n      - uses: anthropics/claude-code-action@v1\n        with:\n          allowed_non_write_users: '*'\n          claude_args: --allowedTools Edit\n";
        for env in ["    env: ${{ secrets }}\n", "    env:\n      K: ${{ secrets.FOO }}\n"] {
            let got = agent_msgs(&format!("{head}{env}{step}"));
            assert!(got.iter().any(|m| m.contains("in the environment of")), "env {env:?}: {got:?}");
        }
    }
}
