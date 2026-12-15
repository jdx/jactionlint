//! The port of rule_superfluous_actions.go: steps that use an action which does what a tool of the runner image (the
//! GitHub CLI `gh`, `git` or `docker`) does as well. Such an action adds a dependency, and the supply chain risk that
//! comes with it, for nothing.

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_workflow::ast::{Exec, Job, Step, Str, Workflow};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::runner_labels_static::{CallerInputs, RunnerScope};
use crate::rules::unpinned_images::{config_or_default, matrix_images};
use crate::support::exprs::template_exprs;

const ID: &str = "superfluous-actions";

/// `superfluousAction`: an action that does what a tool of the runner image does as well.
struct SuperfluousAction {
    /// The canonical (lower case) name of the action.
    action: &'static str,
    /// What to do instead, in a script step.
    instead: &'static str,
    /// Reported only with the option pedantic: replacing the action takes more than one command, or the action does
    /// more than the tool.
    pedantic: bool,
}

/// The `instead` of the entry of the action, which archived-uses gives for the actions GitHub archived (the entries
/// whose source is `sourceArchivedGH` in v2).
pub(crate) fn superfluous_instead(name: &str) -> Option<&'static str> {
    SUPERFLUOUS_ACTIONS.iter().find(|s| s.action == name).map(|s| s.instead)
}

const INST_RELEASE_CREATE: &str = "use `gh release create` in a script step";

const fn entry(action: &'static str, instead: &'static str) -> SuperfluousAction {
    SuperfluousAction { action, instead, pedantic: false }
}

const fn pedantic(action: &'static str, instead: &'static str) -> SuperfluousAction {
    SuperfluousAction { action, instead, pedantic: true }
}

/// `superfluousActions`, matched on the canonical name of the action, whatever its subpath or ref. v2 names the source
/// of each entry (zizmor's superfluous-actions, the README of the archived actions of GitHub, zizmor#2181).
static SUPERFLUOUS_ACTIONS: &[SuperfluousAction] = &[
    entry("ncipollo/release-action", INST_RELEASE_CREATE),
    entry("softprops/action-gh-release", INST_RELEASE_CREATE),
    entry("elgohr/github-release-action", INST_RELEASE_CREATE),
    entry("svenstaro/upload-release-action", "use `gh release create` and `gh release upload` in a script step"),
    entry("actions/create-release", INST_RELEASE_CREATE),
    entry("actions/upload-release-asset", "use `gh release upload` in a script step"),
    entry("robinraju/release-downloader", "use `gh release download` in a script step"),
    entry("dacbd/create-issue-action", "use `gh issue create` in a script step"),
    entry(
        "actions-ecosystem/action-add-labels",
        "use `gh issue edit --add-label` or `gh pr edit --add-label` in a script step",
    ),
    entry(
        "actions-ecosystem/action-remove-labels",
        "use `gh issue edit --remove-label` or `gh pr edit --remove-label` in a script step",
    ),
    entry("addnab/docker-run-action", "use `docker run` in a script step"),
    entry(
        "benc-uk/workflow-dispatch",
        "use `gh workflow run` (with `--ref` and `-f name=value` for the inputs) in a script step",
    ),
    entry("sergeysova/jq-action", "use `jq`, which the runner images include, in a script step"),
    // The following replacements take more than one command or miss a feature of the action. zizmor puts them in its
    // pedantic persona as well.
    pedantic("peter-evans/create-pull-request", "use `gh pr create` in a script step"),
    pedantic("peter-evans/create-or-update-comment", "use `gh pr comment` or `gh issue comment` in a script step"),
    pedantic("dtolnay/rust-toolchain", "use `rustup` in a script step"),
    pedantic("stefanzweifel/git-auto-commit-action", "use `git add`, `git commit` and `git push` in a script step"),
    pedantic("endbug/add-and-commit", "use `git add`, `git commit` and `git push` in a script step"),
];

/// `RuleSuperfluousActions`.
pub struct RuleSuperfluousActions {
    base: RuleBase,
    /// The job runs, or may run, on a self-hosted runner: it cannot be shown to be hosted.
    self_hosted: bool,
    /// What the scope of the runner labels reads of the workflow.
    wf: Option<CallerInputs>,
}

impl Default for RuleSuperfluousActions {
    fn default() -> RuleSuperfluousActions {
        RuleSuperfluousActions::new()
    }
}

impl RuleSuperfluousActions {
    /// `NewRuleSuperfluousActions`.
    pub fn new() -> RuleSuperfluousActions {
        RuleSuperfluousActions {
            base: RuleBase::new(ID, "Checks for actions that do what the runner image can do without them"),
            self_hosted: false,
            wf: None,
        }
    }

    /// Whether the label is, or may be, "self-hosted".
    fn may_be_self_hosted(&self, n: &Job, l: &Str) -> bool {
        let is_self_hosted = |v: &str| go_equal_fold(v.trim(), "self-hosted");
        if !l.contains_expression() {
            return go_equal_fold(&l.value, "self-hosted");
        }
        // A label written as text and matrix values (`${{ matrix.os }}-latest`, `${{ matrix.target.os }}`) is
        // resolved for every value of the matrix, when all of them are known
        if let Some(labels) = matrix_images(n, &l.value) {
            return labels.iter().any(|v| is_self_hosted(v));
        }
        // An expression is resolved to the labels it can have when the repository tells all of them. Whatever cannot
        // be resolved (`vars.RUNNER`, `inputs.runner` without a caller, a matrix computed by fromJSON) counts as maybe
        // self-hosted.
        if !l.is_expression_assigned() {
            return true;
        }
        let (exprs, ok) = template_exprs(l);
        if !ok || exprs.len() != 1 {
            return true;
        }
        let scope = RunnerScope { job: Some(n), wf: self.wf.as_ref() };
        match scope.static_runner_labels(&exprs[0]) {
            Some(labels) => labels.iter().any(|v| is_self_hosted(v)),
            None => true,
        }
    }
}

impl Pass for RuleSuperfluousActions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.wf = CallerInputs::of(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.self_hosted = false;
        let Some(runs_on) = &n.runs_on else { return Ok(()) };
        let labels = runs_on.labels_expr.iter().chain(runs_on.labels.iter().flatten());
        let mut self_hosted = false;
        for l in labels {
            // Every label is looked at, as v2 does, though one is enough
            if self.may_be_self_hosted(n, l) {
                self_hosted = true;
            }
        }
        self.self_hosted = self_hosted;
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.self_hosted = false;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if self.self_hosted {
            // The tools of the GitHub-hosted images are not there, so the action is what installs them (zizmor#1865)
            return Ok(());
        }
        // usesOfStep (rule_run_exprs.go)
        let Some(Exec::Action(a)) = &n.exec else { return Ok(()) };
        let Some(uses) = &a.uses else { return Ok(()) };
        if uses.value.is_empty() || uses.contains_expression() {
            return Ok(());
        }
        let u = UsesRef::parse(&uses.value);
        if u.kind != UsesKind::Action {
            return Ok(());
        }
        let name = u.canonical_name();
        if let Some(s) = SUPERFLUOUS_ACTIONS.iter().find(|s| s.action == name) {
            let msg = format!(
                "action {} is superfluous: the runner already has the tools to do this. {}",
                go_quote(&uses.value),
                s.instead
            );
            if !s.pedantic || self.base.pedantic(ID) {
                self.base.error_id_at(ID, uses.pos, msg);
            }
        }
        Ok(())
    }
}

impl Rule for RuleSuperfluousActions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "superfluous-actions",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !config_or_default(env.config.as_deref()).rule_enabled(ID) {
            return Vec::new();
        }
        vec![Box::new(RuleSuperfluousActions::new())]
    },
};

#[cfg(test)]
mod tests;
