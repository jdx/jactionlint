//! The port of rule_concurrency_cancels_prs.go: concurrency groups that are shared by all pull requests while
//! cancel-in-progress can cancel the running workflow, so that a new run for one pull request cancels the run of an
//! unrelated pull request.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Concurrency, Job, Workflow, go_space};

use super::concurrency_cancels_release::{condition_in, jobs_in_order};
use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::PULL_REQUEST_EVENTS;
use crate::support::refs::{CondTruth, Scenario, expr_refs, group_value_refs, ref_covers};

const ID: &str = "concurrency-cancels-prs";

/// `RuleConcurrencyCancelsPRs`.
pub struct RuleConcurrencyCancelsPrs {
    base: RuleBase,
    pr_events: Vec<String>,
}

impl RuleConcurrencyCancelsPrs {
    pub fn new() -> RuleConcurrencyCancelsPrs {
        RuleConcurrencyCancelsPrs {
            base: RuleBase::new(
                ID,
                "Checks that a concurrency group which cancels runs has a value that differs between pull requests",
            ),
            pr_events: Vec::new(),
        }
    }
}

impl Default for RuleConcurrencyCancelsPrs {
    fn default() -> RuleConcurrencyCancelsPrs {
        RuleConcurrencyCancelsPrs::new()
    }
}

/// `perPullRequestContexts`: the contexts that differ between pull requests (or between runs) for the event. They are
/// prefixes of context paths.
fn per_pull_request_contexts(event: &str) -> Vec<&'static [&'static str]> {
    let mut v: Vec<&'static [&'static str]> = vec![
        &["github", "run_id"],
        &["github", "run_number"],
        &["github", "event", "pull_request", "number"],
        &["github", "event", "pull_request", "id"],
        &["github", "event", "pull_request", "node_id"],
        &["github", "event", "pull_request", "url"],
        &["github", "event", "pull_request", "html_url"],
        &["github", "event", "pull_request", "head", "sha"],
        &["github", "event", "pull_request", "head", "ref"],
        &["github", "event", "pull_request", "head", "label"],
    ];
    // The payloads of pull_request and pull_request_target have a number of their own. The ones of the review events
    // have only pull_request.number.
    let number: &'static [&'static str] = &["github", "event", "number"];
    match event {
        "pull_request_target" => {
            // github.ref and github.sha are the ones of the base branch for this event
            v.extend([number, &["github", "head_ref"]]);
            return v;
        }
        "pull_request" => {
            v.extend([
                number,
                &["github", "head_ref"],
                &["github", "ref"],
                &["github", "ref_name"],
                &["github", "sha"],
                &["github", "workflow_ref"],
                &["github", "event", "pull_request", "merge_commit_sha"],
            ]);
            return v;
        }
        _ => {}
    }
    // pull_request_review and pull_request_review_comment run on refs/pull/<number>/merge but github.head_ref is
    // empty. Every review and every review comment has an id of its own.
    if event == "pull_request_review" {
        v.extend([
            &["github", "event", "review", "id"][..],
            &["github", "event", "review", "node_id"],
            &["github", "event", "review", "html_url"],
        ]);
    } else {
        v.extend([
            &["github", "event", "comment", "id"][..],
            &["github", "event", "comment", "node_id"],
            &["github", "event", "comment", "html_url"],
        ]);
    }
    v.extend([&["github", "ref"][..], &["github", "ref_name"], &["github", "sha"], &["github", "workflow_ref"]]);
    v
}

/// `unjudgeableContexts`: the contexts whose value the rule cannot know. A group built from them is not reported.
const UNJUDGEABLE_CONTEXTS: &[&str] = &["env", "vars", "inputs", "needs", "steps", "secrets"];

impl RuleConcurrencyCancelsPrs {
    /// `check`: reports the concurrency block when it cancels runs of unrelated pull requests. `jobs` are the jobs it
    /// covers: an event for which the "if:" of every one of them is false starts no run that the group could cancel.
    fn check(&mut self, c: Option<&Concurrency>, jobs: &[&Job]) {
        let Some(c) = c else { return };
        let (Some(group), Some(cancel)) = (&c.group, &c.cancel_in_progress) else { return };
        let (refs, ok) = expr_refs(group);
        if !ok {
            return;
        }
        if refs.iter().any(|r| UNJUDGEABLE_CONTEXTS.contains(&r.chain[0].as_str())) {
            return;
        }
        // Only a reference whose value can be in the group tells pull requests apart: `${{
        // github.event.pull_request.number && 'pr' }}` is `pr` for every one of them.
        let values = group_value_refs(group);
        for event in &self.pr_events {
            let mut sc = Scenario { event: event.clone(), ..Default::default() };
            if event != "pull_request_target" {
                sc.ref_prefix = "refs/pull/".to_string();
            }
            if !sc.is_true(Some(cancel)) || no_job_runs(jobs, &sc) {
                continue;
            }
            if group_differs_per_pull_request(&values, event) {
                continue;
            }
            let mut hint = "";
            if event == "pull_request_target"
                && values.iter().any(|r| {
                    ref_covers(r, &["github", "ref"])
                        || ref_covers(r, &["github", "ref_name"])
                        || ref_covers(r, &["github", "sha"])
                })
            {
                hint = ". note that github.ref is the base branch for \"pull_request_target\", so it is the same for every pull request";
            }
            self.base.report_id(
                ID,
                group.pos,
                format!(
                    "concurrency group {} is the same for every pull request (event {}) and \"cancel-in-progress\" is enabled for them, so a new run for one pull request cancels the run of an unrelated one. add \"github.head_ref\" or \"github.event.pull_request.number\" to the group{hint}",
                    go_quote(group.value.trim_matches(go_space)),
                    go_quote(event),
                ),
            );
            return;
        }
    }
}

/// `noJobRuns`: the "if:" of every job is false when the workflow runs in the scenario.
fn no_job_runs(jobs: &[&Job], sc: &Scenario) -> bool {
    !jobs.is_empty() && jobs.iter().all(|j| condition_in(sc, j.if_.as_ref()) == CondTruth::False)
}

/// `groupDiffersPerPullRequest`: a reference whose value is in the group (see [`group_value_refs`]) differs between
/// pull requests for the event.
fn group_differs_per_pull_request(refs: &[Vec<String>], event: &str) -> bool {
    // The reference must read the discriminator itself: `github` alone is every context and
    // `github.event.pull_request` is its number, but `github.event_name` is neither.
    let ds = per_pull_request_contexts(event);
    refs.iter().any(|r| ds.iter().any(|d| ref_covers(r, d)))
}

impl Pass for RuleConcurrencyCancelsPrs {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        self.pr_events.clear();
        for e in n.on.iter().flatten() {
            if PULL_REQUEST_EVENTS.contains(&e.event_name()) {
                self.pr_events.push(e.event_name().to_string());
            }
        }
        if self.pr_events.is_empty() {
            return Ok(());
        }
        self.check(n.concurrency.as_ref(), &jobs_in_order(n));
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.pr_events.is_empty() {
            self.check(n.concurrency.as_ref(), &[n]);
        }
        Ok(())
    }
}

impl Rule for RuleConcurrencyCancelsPrs {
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
    new: |_env| vec![Box::new(RuleConcurrencyCancelsPrs::new())],
};

#[cfg(test)]
mod tests;
