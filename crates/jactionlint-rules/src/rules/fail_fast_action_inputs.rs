//! The port of rule_fail_fast_action_inputs.go, with the table of action_fail_fast.go: a step of an action which
//! does not fail by default when the thing it exists for did not happen (`actions/upload-artifact` only warns when its
//! `path` matches no file, a test report action passes when it found no test result).
//!
//! The fix adds the input to the `with:` of the step, creating it when there is none (the fix of artipacked, in
//! [`crate::rules::artipacked::fix`]). It is unsafe: a build that was green without the files fails with it, which is
//! the point, but it changes what the workflow does.

use std::sync::OnceLock;

use jactionlint_config::Config;
use jactionlint_config::ignores::is_statically_false;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_expr::{ExprNode, LogicalOpKind};
use jactionlint_workflow::ast::{Exec, ExecAction, Job, Step, Str, Workflow};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::artipacked::fix::InputFixer;
use crate::support::exprs::parse_whole_expr;
use crate::support::popular::comment_version;
use crate::support::posture::step_action;
use crate::support::refs::{CondTruth, tri_not};

// --- action_fail_fast.go ---

/// `failFastInput`: an input which makes an action fail instead of going on.
pub struct FailFastInput {
    /// The input.
    pub name: &'static str,
    /// The value that makes the action fail.
    pub value: &'static str,
    /// What the action does when the input is not given, as the documentation says it.
    pub default: &'static str,
    /// What goes unnoticed, for the message.
    pub problem: &'static str,
    /// Whether the input matters for the step: some inputs only act on another input. `None` when it always does.
    pub relevant: Option<fn(&ExecAction) -> bool>,
    /// The ref of the action does not have the input (the first major version, say), and the step is not reported.
    /// The comment is the one at the end of the line of `uses:`.
    pub no_input: Option<fn(&UsesRef, &str) -> bool>,
    /// The documentation of the input.
    pub source: &'static str,
}

/// `hasInput`: the step gives the input, with any value (even a deliberate "warn").
pub fn has_input(a: &ExecAction, name: &str) -> bool {
    a.inputs.as_ref().is_some_and(|m| m.contains_key(&go_to_lower(name)))
}

const ENRICO_MI_ENTRY: FailFastInput = FailFastInput {
    name: "action_fail_on_inconclusive",
    value: "true",
    default: "false",
    problem: "the step passes when no test result was found, so a test run which did not run stays green",
    relevant: None,
    no_input: None,
    source: "https://github.com/EnricoMi/publish-unit-test-result-action/blob/master/action.yml",
};

/// `failFastTable`: the canonical name of an action and the input to set. It lists only inputs whose default and
/// meaning are in the action.yml of the action.
static FAIL_FAST_TABLE: &[(&str, FailFastInput)] = &[
    // `if-no-files-found`, default `warn`: "Output a warning but do not fail the action". The first major version has
    // no such input.
    (
        "actions/upload-artifact",
        FailFastInput {
            name: "if-no-files-found",
            value: "error",
            default: "warn",
            problem: "the step only warns when \"path\" matches no file, so a build which produced nothing stays green and the artifact is missing",
            relevant: None,
            no_input: Some(major_one),
            source: "https://github.com/actions/upload-artifact/blob/main/action.yml",
        },
    ),
    // `fail_on_unmatched_files`, "Fails if any of the `files` globs match nothing. Defaults to false". It matters
    // only when `files` is given.
    (
        "softprops/action-gh-release",
        FailFastInput {
            name: "fail_on_unmatched_files",
            value: "true",
            default: "false",
            problem: "the release is created without the files when a \"files\" pattern matches nothing",
            relevant: Some(|a| has_input(a, "files")),
            no_input: None,
            source: "https://github.com/softprops/action-gh-release/blob/master/action.yml",
        },
    ),
    // `artifactErrorsFailBuild`, empty (false) by default. It matters only with `artifacts`.
    (
        "ncipollo/release-action",
        FailFastInput {
            name: "artifactErrorsFailBuild",
            value: "true",
            default: "false",
            problem: "the release is created without the artifacts when one of them cannot be read or uploaded",
            relevant: Some(|a| has_input(a, "artifacts")),
            no_input: None,
            source: "https://github.com/ncipollo/release-action/blob/main/action.yml",
        },
    ),
    // `action_fail_on_inconclusive`, false by default. The variants of the action share the input.
    ("enricomi/publish-unit-test-result-action", ENRICO_MI_ENTRY),
    ("enricomi/publish-unit-test-result-action/composite", ENRICO_MI_ENTRY),
    ("enricomi/publish-unit-test-result-action/linux", ENRICO_MI_ENTRY),
    ("enricomi/publish-unit-test-result-action/macos", ENRICO_MI_ENTRY),
    ("enricomi/publish-unit-test-result-action/windows", ENRICO_MI_ENTRY),
    ("enricomi/publish-unit-test-result-action/windows/bash", ENRICO_MI_ENTRY),
    // `require_tests`, "Fail if no test are found", false by default.
    (
        "mikepenz/action-junit-report",
        FailFastInput {
            name: "require_tests",
            value: "true",
            default: "false",
            problem: "the step passes when no test result was found, so a test run which did not run stays green",
            relevant: None,
            no_input: None,
            source: "https://github.com/mikepenz/action-junit-report/blob/main/action.yml",
        },
    ),
];

/// The entry of the table for the canonical name of an action.
pub fn fail_fast_input(name: &str) -> Option<&'static FailFastInput> {
    FAIL_FAST_TABLE.iter().find(|(n, _)| *n == name).map(|(_, e)| e)
}

/// `v1RefRe`: the refs of the first major version.
fn v1_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^v?1(\.[0-9]+)*$").unwrap())
}

/// `majorOne`: the step uses the first major version of the action: its ref is v1 or v1.x, or it is pinned to a
/// commit and the comment after it says so.
fn major_one(r: &UsesRef, comment: &str) -> bool {
    if v1_ref_re().is_match(&r.reference) {
        return true;
    }
    if r.ref_kind == RefKind::FullSha && !comment.is_empty() {
        return comment_version(comment).is_some_and(|v| v1_ref_re().is_match(&v));
    }
    false
}

// --- rule_fail_fast_action_inputs.go ---

/// `onlyAfterFailure`: the condition is certainly false while everything before it succeeded: it can be true only
/// after a failure or a cancellation (`if: failure()`, `if: cancelled()`). `always()` and `!cancelled()` are true after
/// a success too.
pub fn only_after_failure(c: Option<&Str>) -> bool {
    let Some(c) = c else { return false };
    parse_whole_expr(c).is_some_and(|(node, _, _)| eval_on_success(&node) == CondTruth::False)
}

/// `evalOnSuccess`: a condition for a run in which every earlier step succeeded and nothing was cancelled.
fn eval_on_success(n: &ExprNode) -> CondTruth {
    match n {
        ExprNode::FuncCall { callee, .. } => match go_to_lower(callee).as_str() {
            "success" | "always" => CondTruth::True,
            "failure" | "cancelled" => CondTruth::False,
            _ => CondTruth::Unknown,
        },
        ExprNode::Bool { value, .. } => CondTruth::of(*value),
        ExprNode::NotOp { operand, .. } => tri_not(eval_on_success(operand)),
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (eval_on_success(left), eval_on_success(right));
            match kind {
                LogicalOpKind::And if l == CondTruth::False || r == CondTruth::False => CondTruth::False,
                LogicalOpKind::And if l == CondTruth::True && r == CondTruth::True => CondTruth::True,
                LogicalOpKind::Or if l == CondTruth::True || r == CondTruth::True => CondTruth::True,
                LogicalOpKind::Or if l == CondTruth::False && r == CondTruth::False => CondTruth::False,
                _ => CondTruth::Unknown,
            }
        }
        _ => CondTruth::Unknown,
    }
}

/// `bestEffort`: a step (or a group of parallel steps) is not judged: it never runs, it only runs after a failure,
/// or it is allowed to fail.
fn best_effort(s: &Step) -> bool {
    if is_statically_false(s.if_.as_ref()) || only_after_failure(s.if_.as_ref()) {
        return true;
    }
    s.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value)
}

/// Whether the rule is enabled in the configuration, the default one without a configuration.
fn rule_enabled(cfg: Option<&Config>, id: &str) -> bool {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    cfg.unwrap_or_else(|| DEFAULT.get_or_init(Config::default)).rule_enabled(id)
}

/// `RuleFailFastActionInputs`.
pub struct RuleFailFastActionInputs {
    base: RuleBase,
    /// The comments of the workflow, for the version comment of `uses:`.
    comments: CommentIndex,
    fixer: InputFixer,
}

/// `failFastNoFix`: the reason for a step whose YAML the fix does not edit.
const NO_FIX_REASON: &str =
    "the step is not written in a way the fix can edit exactly, add the input under with: by hand";

impl RuleFailFastActionInputs {
    /// `NewRuleFailFastActionInputs`. The source of the file is needed to attach fixes. It can be `None`, in which
    /// case findings carry no fix.
    pub fn new(src: Option<&[u8]>) -> RuleFailFastActionInputs {
        RuleFailFastActionInputs {
            base: RuleBase::new(
                "fail-fast-action-inputs",
                "Checks that actions which pass by default when nothing was produced or found are told to fail",
            ),
            comments: CommentIndex::default(),
            fixer: InputFixer::new(src, NO_FIX_REASON),
        }
    }

    /// `checkSteps`: the steps of a job or of a group of parallel steps. The condition of a group applies to the
    /// steps in it.
    fn check_steps(&mut self, steps: &[Step]) {
        for s in steps {
            if best_effort(s) {
                continue;
            }
            if let Some(Exec::Parallel(p)) = &s.exec {
                self.check_steps(p.steps.as_deref().unwrap_or_default());
                continue;
            }
            let Some((a, r)) = step_action(s) else { continue };
            if r.kind != UsesKind::Action || a.inputs_unknown() {
                continue;
            }
            let name = r.canonical_name();
            let Some(entry) = fail_fast_input(&name) else { continue };
            if has_input(a, entry.name) || entry.relevant.is_some_and(|f| !f(a)) {
                continue;
            }
            if entry.no_input.is_some_and(|f| f(&r, self.comment(a))) {
                continue;
            }
            let Some(uses) = &a.uses else { continue };
            // Unsafe: a build which is green without the files is red with the input. That is the point of the
            // finding, but it changes what the workflow does.
            self.fixer.report(
                &mut self.base,
                "fail-fast-action-inputs",
                uses.pos,
                format!(
                    "{name} does not fail by default: {}. set {} (the default is {})",
                    entry.problem,
                    go_quote(&format!("{}: {}", entry.name, entry.value)),
                    go_quote(entry.default)
                ),
                a,
                (entry.name, entry.value),
                format!("Set {}: {}", entry.name, entry.value),
                true,
            );
        }
    }

    /// `comment`: the comment at the end of the line of `uses:`.
    fn comment(&self, a: &ExecAction) -> &str {
        a.uses.as_ref().and_then(|u| self.comments.inline(u.pos.line)).map_or("", |c| c.text.as_str())
    }
}

impl Pass for RuleFailFastActionInputs {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = n.comments.clone();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !rule_enabled(self.base.config(), "fail-fast-action-inputs")
            || is_statically_false(n.if_.as_ref())
            || only_after_failure(n.if_.as_ref())
        {
            return Ok(());
        }
        self.check_steps(n.steps.as_deref().unwrap_or_default());
        Ok(())
    }

    /// Verifies the fixes: the file must still be YAML with the input in the same step.
    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        self.fixer.verify(&mut self.base);
        Ok(())
    }
}

impl Rule for RuleFailFastActionInputs {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "fail-fast-action-inputs",
    ids: &["fail-fast-action-inputs"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![Box::new(RuleFailFastActionInputs::new(Some(env.src)))],
};

#[cfg(test)]
mod tests;
