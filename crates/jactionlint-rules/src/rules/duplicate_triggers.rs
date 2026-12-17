//! The port of rule_duplicate_triggers.go: `push` and `pull_request` both run the workflow for a commit.

use jactionlint_workflow::ast::{WebhookEvent, Workflow};

use super::triggers_util::{filter_is_empty, rule_enabled};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::refs_read;
use crate::support::refs::{
    ExprRef, Scenario, collect_expr_refs, condition_exprs, group_value_refs, ref_covers, webhook_events,
};

/// `RuleDuplicateTriggers`: reports workflows that run twice for a commit pushed to a branch with an open pull
/// request: they are triggered by `push` and by `pull_request` and `push` has no branch filter.
pub struct RuleDuplicateTriggers {
    base: RuleBase,
}

impl RuleDuplicateTriggers {
    pub fn new() -> RuleDuplicateTriggers {
        RuleDuplicateTriggers {
            base: RuleBase::new(
                "duplicate-triggers",
                "Checks that push and pull_request do not both run the workflow for the same commit",
            ),
        }
    }

    /// `deduplicated`: the workflow already avoids the second run: every job has a condition on the event or on the
    /// repository of the pull request, or a concurrency group that is the same for both runs and cancels one.
    fn deduplicated(&self, n: &Workflow) -> bool {
        let Some(jobs) = n.jobs.as_ref().filter(|j| !j.is_empty()) else { return false };
        if let Some(c) = &n.concurrency
            && let (Some(g), Some(cancel)) = (&c.group, &c.cancel_in_progress)
        {
            // Only references whose value can be in the group count: `${{ github.head_ref && 'pr' ||
            // github.ref_name }}` is `pr` for the pull request and the branch for the push.
            let refs = group_value_refs(g);
            if refs.iter().any(|r| ref_covers(r, &["github", "head_ref"]))
                && refs.iter().any(|r| ref_covers(r, &["github", "ref_name"]))
                && Scenario::default().is_true(Some(cancel))
            {
                return true;
            }
        }
        for j in jobs.values() {
            let Some(cond) = &j.if_ else { return false };
            let (exprs, ok) = condition_exprs(Some(cond));
            if !ok {
                return true; // cannot tell
            }
            let mut refs: Vec<ExprRef> = Vec::new();
            for e in &exprs {
                collect_expr_refs(e, None, &mut refs);
            }
            if !refs_read(&refs, &["github", "event_name"])
                && !refs_read(&refs, &["github", "event", "pull_request", "head", "repo"])
            {
                return false;
            }
        }
        true
    }
}

impl Default for RuleDuplicateTriggers {
    fn default() -> RuleDuplicateTriggers {
        RuleDuplicateTriggers::new()
    }
}

/// `pullRequestActivityTypes`: the types of pull_request that GitHub runs a workflow for when `types` is not set.
const PULL_REQUEST_ACTIVITY_TYPES: [&str; 3] = ["opened", "synchronize", "reopened"];

/// `pushRunsForBranches`: the push event starts the workflow for any branch.
fn push_runs_for_branches(e: &WebhookEvent) -> bool {
    if let Some(b) = e.branches.as_ref().filter(|b| !b.is_empty()) {
        // Only a filter that matches every branch keeps it a duplicate
        return b.values.iter().any(|v| v.value == "**");
    }
    if !filter_is_empty(e.tags.as_ref()) {
        return false; // only tags are given, so no branch starts the workflow
    }
    // branches-ignore and paths filters still let the commits of a pull request branch through
    true
}

impl Pass for RuleDuplicateTriggers {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, "duplicate-triggers") {
            return Ok(());
        }
        let (pushes, prs) = (webhook_events(n, &["push"]), webhook_events(n, &["pull_request"]));
        if pushes.is_empty() || prs.is_empty() {
            return Ok(());
        }
        let push = pushes[0];
        if !push_runs_for_branches(push) {
            return Ok(());
        }
        let runs_for_commits = prs.iter().any(|pr| {
            let types = pr.types.as_deref().unwrap_or_default();
            types.is_empty() || types.iter().any(|t| PULL_REQUEST_ACTIVITY_TYPES.contains(&t.value.as_str()))
        });
        if !runs_for_commits || self.deduplicated(n) {
            return Ok(());
        }
        let mut what = "has no branch filter";
        if !filter_is_empty(push.branches_ignore.as_ref()) {
            what = "ignores only some branches (\"branches-ignore\")";
        }
        if let Some(b) = push.branches.as_ref().filter(|b| !b.is_empty()) {
            what = "matches every branch (the filter \"**\")";
            if b.values.iter().any(|v| v.value.starts_with('!')) {
                what = "matches all branches but a few (the filter \"**\" with exceptions)";
            }
        }
        self.base.report_id(
            "duplicate-triggers",
            push.pos,
            format!(
                "\"push\" {what} and \"pull_request\" is used too, so a commit pushed to a branch of this repository that has a pull request runs the workflow twice. limit \"push\" to the branches that need it, for example the default branch"
            ),
        );
        Ok(())
    }
}

impl Rule for RuleDuplicateTriggers {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "duplicate-triggers",
    ids: &["duplicate-triggers"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleDuplicateTriggers::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{lines, lint, rule_config};

    fn found(src: &str) -> Vec<usize> {
        lines(&lint(&[&FACTORY], Some(rule_config(&["duplicate-triggers"])), src), "duplicate-triggers")
    }

    #[test]
    fn duplicate_runs() {
        let jobs = "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        for (on, want) in [
            ("on: [push, pull_request]\n", vec![1]),
            ("on:\n  push:\n    branches: ['**']\n  pull_request:\n", vec![2]),
            ("on:\n  push:\n    branches: [main]\n  pull_request:\n", vec![]),
            ("on:\n  push:\n    tags: ['v*']\n  pull_request:\n", vec![]),
            ("on:\n  push:\n  pull_request:\n    types: [labeled]\n", vec![]),
            ("on:\n  push:\n  pull_request:\n    types: [labeled, opened]\n", vec![2]),
            ("on: push\n", vec![]),
        ] {
            assert_eq!(found(&format!("{on}{jobs}")), want, "{on}");
        }
    }

    #[test]
    fn deduplicated_runs() {
        let on = "on: [push, pull_request]\n";
        let job_if = "jobs:\n  a:\n    if: github.event_name == 'push'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        assert!(found(&format!("{on}{job_if}")).is_empty());
        let group = "concurrency:\n  group: ${{ github.head_ref || github.ref_name }}\n  cancel-in-progress: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        assert!(found(&format!("{on}{group}")).is_empty());
        // head_ref is only tested: the group is `pr` for the pull request and the branch for the push
        let tested = group.replace("github.head_ref ||", "github.head_ref && 'pr' ||");
        assert_eq!(found(&format!("{on}{tested}")), vec![1]);
    }

    #[test]
    fn message() {
        let src = "on:\n  push:\n    branches: ['**', '!x']\n  pull_request:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let errs = lint(&[&FACTORY], Some(rule_config(&["duplicate-triggers"])), src);
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.starts_with("\"push\" matches all branches but a few"), "{}", errs[0].message);
    }
}
