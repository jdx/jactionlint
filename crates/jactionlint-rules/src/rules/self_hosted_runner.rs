//! The port of rule_self_hosted_runner.go: the jobs which run on self-hosted runners.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_workflow::ast::{Event, Job, Pos, Str, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::runner_label::{config_or_default, path_match, try_to_get_labels_in_matrix};
use crate::support::refs::is_pull_request_event;

/// `RuleSelfHostedRunner`: points out jobs which run on self-hosted runners: jobs with the "self-hosted" label, with
/// a label that "self-hosted-runner.labels" of the configuration lists (a runner of an ARC runner set has no
/// "self-hosted" label) and jobs in a runner group. Such runners are hard to secure and GitHub does not recommend them
/// for public repositories. The rule is informational: it cannot tell how a runner is configured, and a custom label
/// alone (for example one of a hosted runner provider) is not reported.
/// https://docs.github.com/en/actions/hosting-your-own-runners/managing-self-hosted-runners/about-self-hosted-runners#self-hosted-runner-security
pub struct RuleSelfHostedRunner {
    base: RuleBase,
    /// The pull request events which start the workflow, in the order of the workflow.
    pull_requests: Vec<String>,
    /// A reusable workflow which may be called by workflows that are not known (nothing in the repository calls it,
    /// or a caller cannot be followed): a pull request event may reach it, which is not known.
    callers_unknown: bool,
}

impl Default for RuleSelfHostedRunner {
    fn default() -> RuleSelfHostedRunner {
        RuleSelfHostedRunner::new()
    }
}

impl RuleSelfHostedRunner {
    pub fn new() -> RuleSelfHostedRunner {
        RuleSelfHostedRunner {
            base: RuleBase::new("self-hosted-runner", "Points out jobs which run on self-hosted runners"),
            pull_requests: Vec::new(),
            callers_unknown: false,
        }
    }
}

/// `matchesLabel`: whether the label (names of runners are case-insensitive) matches one of the glob patterns.
fn matches_label(patterns: &[String], label: &str) -> bool {
    if label.contains("${{") {
        return false; // an expression which is not resolved can be any label, a glob cannot say that it is allowed
    }
    let label = go_to_lower(label);
    patterns.iter().any(|p| path_match(&go_to_lower(p), &label) == Ok(true))
}

impl Pass for RuleSelfHostedRunner {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.pull_requests.clear();
        // The events of the workflow itself and, for a reusable workflow, those of the workflows that call it
        self.callers_unknown = false;
        let mut events: Vec<&Event> = Vec::new();
        let mut called = false;
        for e in n.on.iter().flatten() {
            if matches!(e, Event::WorkflowCall(_)) {
                called = true;
            } else {
                events.push(e);
            }
        }
        if called {
            match &n.caller_events {
                Some(c) if c.known => events.extend(c.events.iter()),
                _ => self.callers_unknown = true,
            }
        }
        if n.action.is_some() {
            events = n.actor_events().0;
        }
        for e in events {
            if let Event::Webhook(w) = e
                && is_pull_request_event(&w.hook.value)
                && !self.pull_requests.contains(&w.hook.value)
            {
                self.pull_requests.push(w.hook.value.clone());
            }
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(r) = &n.runs_on else { return Ok(()) };
        let cfg = config_or_default(self.base.config());
        let allow = cfg.rule_option_strings("self-hosted-runner", "allow").unwrap_or_default();
        let configured = self.base.config().and_then(|c| c.self_hosted_runner.labels.clone()).unwrap_or_default();
        let m = n.strategy.as_ref().and_then(|s| s.matrix.as_ref());

        // The labels written in the file are all labels of the runner. The values which a matrix gives to an
        // expression are alternatives: each is a run of its own, so an allowed one leaves the others to be judged.
        let mut labels: Vec<Str> = Vec::new();
        let mut fixed_allowed = false;
        let mut collect = |l: &Str| {
            if l.contains_expression() {
                for alt in try_to_get_labels_in_matrix(l, m) {
                    if !matches_label(&allow, &alt.value) {
                        labels.push(alt);
                    }
                }
                return;
            }
            if matches_label(&allow, &l.value) {
                fixed_allowed = true;
            }
            labels.push(l.clone());
        };
        if let Some(e) = &r.labels_expr {
            collect(e);
        }
        for l in r.labels.iter().flatten() {
            collect(l);
        }

        // A runner which the configuration calls ephemeral or trusted is not reported
        if fixed_allowed || r.group.as_ref().is_some_and(|g| matches_label(&allow, &g.value)) {
            return Ok(());
        }

        let mut found: Option<(String, Pos)> = labels
            .iter()
            .find(|l| go_equal_fold(&l.value, "self-hosted"))
            .map(|l| (format!("label {}", go_quote(&l.value)), l.pos));
        if found.is_none() {
            found = labels.iter().find(|l| matches_label(&configured, &l.value)).map(|l| {
                (
                    format!(
                        "label {}, which \"self-hosted-runner.labels\" of the configuration lists",
                        go_quote(&l.value)
                    ),
                    l.pos,
                )
            });
        }
        if found.is_none()
            && let Some(g) = &r.group
            && !g.contains_expression()
        {
            found = Some((
                format!(
                    "runner group {}, which holds self-hosted runners or larger runners of the organization",
                    go_quote(&g.value)
                ),
                g.pos,
            ));
        }
        let Some((why, pos)) = found else { return Ok(()) };
        if cfg.rule_option_bool("self-hosted-runner", "pull-request-only").unwrap_or(false)
            && self.pull_requests.is_empty()
            && !self.callers_unknown
        {
            return Ok(());
        }
        let mut msg = format!(
            "job runs on a self-hosted runner ({why}). self-hosted runners are hard to secure and should not run workflows of untrusted pull requests of a public repository"
        );
        if !self.pull_requests.is_empty() {
            msg += &format!(
                ". this workflow is started by {}, so code of a pull request of a fork can run on the runner. use an ephemeral runner, or require approval for outside contributors",
                self.pull_requests.join(" and ")
            );
        }
        self.base.report_id("self-hosted-runner", pos, msg);
        Ok(())
    }
}

impl Rule for RuleSelfHostedRunner {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "self-hosted-runner",
    ids: &["self-hosted-runner"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        if !config_or_default(env.config.as_deref()).rule_enabled("self-hosted-runner") {
            return Vec::new();
        }
        vec![Box::new(RuleSelfHostedRunner::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::runner_label::{lint_with, test_config};

    #[test]
    fn self_hosted_runner() {
        let cfg = "rules:\n  self-hosted-runner: error\n  missing-timeout: off\n";
        let cases: &[(&str, &str, &str, &[usize])] = &[
            ("label", "[self-hosted, linux]", "", &[4]),
            ("case", "SELF-HOSTED", "", &[4]),
            ("hosted", "ubuntu-latest", "", &[]),
            ("provider label is not reported", "namespace-profile-default", "", &[]),
            (
                "matrix value",
                "${{ matrix.os }}",
                "    strategy:\n      matrix:\n        os: [ubuntu-latest, self-hosted]\n",
                &[7],
            ),
            ("unresolvable expression", "${{ inputs.runner }}", "", &[]),
        ];
        for (what, runs, extra, lines) in cases {
            let src = format!("on: push\njobs:\n  a:\n    runs-on: {runs}\n{extra}    steps:\n      - run: echo\n");
            let have: Vec<usize> = lint_with(&[&FACTORY], test_config(cfg), None, &src)
                .into_iter()
                .filter(|e| e.id == "self-hosted-runner")
                .map(|e| e.line)
                .collect();
            assert_eq!(have, *lines, "{what}");
        }
    }
}
