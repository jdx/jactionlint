//! What the rules of the untrusted family (untrusted-checkout, untrusted-artifact, workflow-run) share
//! (untrusted_helpers.go, untrusted_workspace_actions.go): which triggers run with privileges while their input is
//! controlled by someone else, how to tell that the workflow that produced the input is trusted, which conditions are
//! guards and what "runs the code" means.

pub mod checks;
pub mod code;
pub mod conditions;
pub mod siblings;
pub mod workspace_actions;

use jactionlint_core::gofmt::go_to_lower;
use jactionlint_workflow::ast::{WebhookEvent, Workflow};

use crate::support::posture::PRIVILEGED_TRIGGERS;
use crate::support::refs::{has_event, webhook_events};
use siblings::{SiblingWorkflows, UPSTREAM_PR_ONLY, UPSTREAM_TRUSTED, UpstreamFacts};

/// `privilegedEvents`: which of the events the workflow handles run with privileges for input that someone else
/// controls. A `workflow_run` event is not one when the workflows it waits for can only be started by people with
/// write access.
pub fn privileged_events(w: &Workflow, sib: &SiblingWorkflows) -> Vec<String> {
    let mut ret = Vec::new();
    for event in PRIVILEGED_TRIGGERS {
        match event {
            // issue_comment carries no head to check out: a comment has to name the pull request
            "pull_request_target" | "issue_comment" => {
                if has_event(w, &[event]) {
                    ret.push(event.to_string());
                }
            }
            "workflow_run"
                if webhook_events(w, &[event]).into_iter().any(|we| !upstream_workflows_trusted(sib, we)) =>
            {
                ret.push(event.to_string());
            }
            _ => {}
        }
    }
    ret
}

/// `upstreamWorkflowsTrusted`: every workflow that the `workflow_run` event waits for is in the project and is
/// started only by events that people with write access cause. It is false when it cannot tell: no project, a
/// pattern or an expression as a name, or a workflow that is missing.
pub fn upstream_workflows_trusted(sib: &SiblingWorkflows, we: &WebhookEvent) -> bool {
    upstream_workflows_are(sib, we, UPSTREAM_TRUSTED)
}

/// `upstreamWorkflowsPROnly`: every workflow that the `workflow_run` event waits for is in the project and is started
/// only by pull request events, so the run that triggers this workflow is always one of a pull request.
pub fn upstream_workflows_pr_only(sib: &SiblingWorkflows, we: &WebhookEvent) -> bool {
    upstream_workflows_are(sib, we, UPSTREAM_PR_ONLY)
}

fn upstream_workflows_are(sib: &SiblingWorkflows, we: &WebhookEvent, want: UpstreamFacts) -> bool {
    let names = we.workflows.as_deref().unwrap_or_default();
    if sib.root().is_none() || names.is_empty() {
        return false;
    }
    let Some(by_name) = sib.parsed() else { return false };
    for n in names {
        if n.contains_expression() || n.value.contains(['*', '?', '[', ']', '!', '+']) {
            return false;
        }
        if by_name.get(&go_to_lower(&n.value)).copied().unwrap_or(0) & want == 0 {
            return false;
        }
    }
    true
}

/// `Config.RuleEnabled`, which v2 calls on a nil configuration too: without one the rule runs at its default level.
pub fn rule_enabled(cfg: Option<&jactionlint_config::Config>, id: &str) -> bool {
    match cfg {
        Some(c) => c.rule_enabled(id),
        None => jactionlint_config::Config::default().rule_enabled(id),
    }
}
