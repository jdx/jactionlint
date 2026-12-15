//! The port of rule_comment_trigger_authorization.go: the jobs of the comment-triggered workflows that are started by
//! the text of the comment and check nothing about who wrote it (zizmor#459).
//!
//! A workflow with the trigger `issue_comment` runs on the comment of anyone who can comment, on a public repository
//! that is every user of GitHub, and it runs in the base repository, with the default token and the secrets. The
//! usual shape is a command bot:
//!
//! ```yaml
//! if: github.event.issue.pull_request && contains(github.event.comment.body, '/deploy')
//! ```
//!
//! which looks like a restriction but only reads what the commenter chose to write. The job is reported when its
//! condition (or the condition of one of its steps) reads the comment body, and nothing checks the commenter: the
//! same check of the user that agentic-actions makes ([`job_checks_who_started`]). It is a heuristic: it cannot tell a
//! condition that is right from one that only mentions the actor.

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Exec, Job, Step, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::agentic_actions::{job_checks_who_started, uses_action};
use crate::rules::template_injection::agent_actions::agent_of;
use crate::rules::triggers_util::config_rule_enabled;
use crate::support::posture::{action_input, flatten_steps};
use crate::support::refs::{ExprRef, collect_expr_refs, condition_exprs, ref_covers};

const ID: &str = "comment-trigger-authorization";

/// `commentTriggers`: the events whose payload is a comment that anyone who can comment writes.
const COMMENT_TRIGGERS: &[&str] = &["issue_comment", "pull_request_review_comment", "discussion_comment"];

/// `RuleCommentTriggerAuthorization`.
pub struct RuleCommentTriggerAuthorization {
    base: RuleBase,
    trigger: String,
}

impl RuleCommentTriggerAuthorization {
    /// `NewRuleCommentTriggerAuthorization`.
    pub fn new() -> RuleCommentTriggerAuthorization {
        RuleCommentTriggerAuthorization {
            base: RuleBase::new(ID, "Checks for jobs started by the text of a comment that do not check who wrote it"),
            trigger: String::new(),
        }
    }

    /// `VisitJobPre`.
    fn visit_job(&mut self, wf: &Workflow, n: &Job) {
        let raw_steps = n.steps.as_deref().unwrap_or_default();
        if self.trigger.is_empty() || n.workflow_call.is_some() || (n.if_.is_none() && raw_steps.is_empty()) {
            // the job that calls a reusable workflow is not looked into: the callee may check the user
            return;
        }
        let steps = flatten_steps(raw_steps);
        // The condition of the job reads the text: the job is started by it, and every step is judged, the first
        // that anybody can start is reported. Otherwise each step whose condition reads the text is judged on its
        // own. For both the same rule of order holds: a guard protects the steps after it (and a step that is a
        // guard, itself), never the steps before it; the condition or the environment of the job protects all of
        // them.
        if let Some(cond) = n.if_.as_ref().filter(|c| reads_comment_body(Some(c))) {
            if steps.is_empty() {
                if !guarded_by_context(wf, n, Some(cond), &[], &[], None) {
                    self.report(cond);
                }
                return;
            }
            for (i, s) in steps.iter().enumerate() {
                // a checkout runs no code: a check after it is in time
                if let Some(Exec::Action(a)) = &s.exec
                    && i < steps.len() - 1
                    && uses_action(&go_to_lower(a.uses.as_ref().map_or("", |u| u.value.as_str())), "actions/checkout")
                {
                    continue;
                }
                if !guarded_by_context(wf, n, Some(cond), &steps[..i + 1], &steps[..i], Some(s)) {
                    self.report(cond); // once for the job
                    break;
                }
            }
            return;
        }
        for (i, s) in steps.iter().enumerate() {
            if reads_comment_body(s.if_.as_ref())
                && !guarded_by_context(wf, n, s.if_.as_ref(), &steps[..i + 1], &steps[..i], Some(s))
            {
                // once for the job: the first step that anybody can start
                if let Some(c) = &s.if_ {
                    self.report(c);
                }
                break;
            }
        }
    }

    fn report(&mut self, site: &Str) {
        self.base.report_id(
            ID,
            site.pos,
            format!(
                "this condition starts the job from the text of a comment (the event is {}), and nothing checks who wrote it, so anyone who can comment can run the job with the token and the secrets of the repository. check github.event.comment.author_association (OWNER, MEMBER or COLLABORATOR), ask for the permission of github.actor in an earlier step or job, or run the job in an environment with required reviewers",
                go_quote(&self.trigger)
            ),
        );
    }
}

impl Default for RuleCommentTriggerAuthorization {
    fn default() -> Self {
        Self::new()
    }
}

fn condition_refs(cond: Option<&Str>) -> (Vec<ExprRef>, bool) {
    let (exprs, ok) = condition_exprs(cond);
    let mut refs = Vec::new();
    for e in &exprs {
        collect_expr_refs(e, None, &mut refs);
    }
    (refs, ok)
}

/// `readsCommentBody`: the condition reads the text of the comment.
fn reads_comment_body(cond: Option<&Str>) -> bool {
    let (refs, ok) = condition_refs(cond);
    ok && refs.iter().any(|r| r.chain.len() >= 4 && ref_covers(&r.chain, &["github", "event", "comment", "body"]))
}

/// `readsEarlierDecision`: the condition reads the outputs of an earlier job (`needs`) or step (`steps`): something
/// that came before has decided, which is how a job that checks the commenter in a separate job or step passes the
/// verdict on. The check itself is not judged. A condition on the labels of the issue or the pull request counts
/// too: only people with triage access can set them, so the comment alone does not start the job.
fn reads_earlier_decision(cond: Option<&Str>) -> bool {
    let (refs, ok) = condition_refs(cond);
    if !ok {
        return true;
    }
    const TARGETS: &[&[&str]] = &[
        &["needs"],
        &["steps"],
        &["github", "event", "issue", "labels"],
        &["github", "event", "pull_request", "labels"],
        &["github", "event", "label"],
    ];
    // the reference has to reach the path: `github.event.issue` or `toJSON(github.event)` read the labels too, but
    // they say nothing about them
    refs.iter().any(|r| TARGETS.iter().any(|t| r.chain.len() >= t.len() && ref_covers(&r.chain, t)))
}

/// `runsGatedAgent`: a step runs an AI agent action that checks that the user has write access before it does
/// anything (and is not told to let everybody in).
fn runs_gated_agent(steps: &[&Step]) -> bool {
    for s in steps {
        let Some(Exec::Action(a)) = &s.exec else { continue };
        let Some(agent) = agent_of(a).filter(|a| a.gated) else { continue };
        // an input that only lets bots in does not open the gate to a person: the commenter is still checked
        let open = agent.open_gate.iter().any(|g| !g.bots && action_input(a, g.input) == Some(g.wildcard));
        if !open {
            return true;
        }
    }
    false
}

/// `agentsForComment`: the steps that can run for the comment that the condition `site` reads: a step that is started
/// by another comment (`@claude` for a `/deploy` job) does not run for this one, so its agent guards nothing here. A
/// step whose condition does not read the text runs for every comment; one that reads it counts when it is the step
/// that is judged, or has the very condition of the site (the job, or the step, that is judged).
fn agents_for_comment<'s>(steps: &[&'s Step], site: Option<&Str>, step: Option<&Step>) -> Vec<&'s Step> {
    steps
        .iter()
        .copied()
        .filter(|s| {
            step.is_some_and(|st| std::ptr::eq(*s, st))
                || !reads_comment_body(s.if_.as_ref())
                || matches!((site, &s.if_), (Some(site), Some(c)) if c.value == site.value)
        })
        .collect()
}

/// `guardedByContext`: something decides who can reach the condition: an earlier job or step, the labels, an AI agent
/// action that checks the write access of the user itself, or the check of the user of agentic-actions. `agents` are
/// the steps that count for the agent, `prev` the steps before the one that is judged (no step: the job as a whole).
fn guarded_by_context(
    wf: &Workflow,
    n: &Job,
    site: Option<&Str>,
    agents: &[&Step],
    prev: &[&Step],
    step: Option<&Step>,
) -> bool {
    if reads_earlier_decision(site) || runs_gated_agent(&agents_for_comment(agents, site, step)) {
        return true;
    }
    // A step that is itself started by the text is a command, not a guard of the steps after it, even if its own
    // condition mentions the user.
    let mut guards: Vec<&Step> = prev.iter().copied().filter(|p| !reads_comment_body(p.if_.as_ref())).collect();
    // The action of the step itself may be the check (a command or permission action with the condition on its own
    // step), with the same rules as for the steps before it.
    if let Some(s) = step {
        guards.push(s);
    }
    // without the online checks an environment counts as a guard
    job_checks_who_started(wf, None, n, &guards, step).0
}

impl Pass for RuleCommentTriggerAuthorization {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.trigger.clear();
        for e in n.trigger_events() {
            for t in COMMENT_TRIGGERS {
                if e.event_name() == *t && self.trigger.is_empty() {
                    self.trigger = t.to_string();
                }
            }
        }
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            self.visit_job(n, j);
        }
        Ok(())
    }
}

impl Rule for RuleCommentTriggerAuthorization {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn new(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    if !config_rule_enabled(env.config.as_deref(), ID) {
        return Vec::new();
    }
    vec![Box::new(RuleCommentTriggerAuthorization::new())]
}

/// The factory of v2 (`registerRuleFactory("comment-trigger-authorization", ...)`).
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::NotApplicable, action_except: &[], new };
