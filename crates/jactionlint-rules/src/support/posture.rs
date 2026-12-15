//! The helpers which the permission, pinning and checkout rules (excessive-permissions, unpinned-images, artipacked,
//! cache-poisoning, ...) share (rule_posture_helpers.go). `isRepoAction` is
//! [`UsesRef::is_repo_action`](jactionlint_workflow::uses::UsesRef::is_repo_action).

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_workflow::ast::{Exec, ExecAction, Step, go_space};
use jactionlint_workflow::uses::UsesRef;

/// `flattenSteps`: the steps in the order they appear, including the steps of `parallel:` groups (the group step
/// itself is not returned).
pub fn flatten_steps(steps: &[Step]) -> Vec<&Step> {
    let mut ret = Vec::with_capacity(steps.len());
    for s in steps {
        if let Some(Exec::Parallel(p)) = &s.exec {
            ret.extend(flatten_steps(p.steps.as_deref().unwrap_or_default()));
            continue;
        }
        ret.push(s);
    }
    ret
}

/// `stepAction`: the action which the step runs and its parsed `uses:` value. `None` for a step which does not run
/// an action, has no usable `uses:` or whose `uses:` is an expression.
pub fn step_action(s: &Step) -> Option<(&ExecAction, UsesRef)> {
    let Some(Exec::Action(a)) = &s.exec else { return None };
    let u = a.uses.as_ref()?;
    if u.value.is_empty() || u.contains_expression() {
        return None;
    }
    Some((a, UsesRef::parse(&u.value)))
}

/// `ExecAction.input`: the value of the input of the action, trimmed. Names are case-insensitive. `None` for an
/// input which is not set.
pub fn action_input<'a>(e: &'a ExecAction, name: &str) -> Option<&'a str> {
    let i = e.inputs.as_ref()?.get(&go_to_lower(name))?;
    Some(i.value.value.trim_matches(go_space))
}

/// `isFalseLiteral`: the value is the YAML/Actions spelling of false. An expression is never a literal false.
pub fn is_false_literal(v: &str) -> bool {
    go_equal_fold(v, "false")
}

/// `isTrueLiteral`: the value is the YAML/Actions spelling of true.
pub fn is_true_literal(v: &str) -> bool {
    go_equal_fold(v, "true")
}

/// `privilegedTriggers`: the events which run in the context of the base repository while their input is controlled
/// by whoever opened a pull request, issue or comment.
pub const PRIVILEGED_TRIGGERS: [&str; 3] = ["pull_request_target", "workflow_run", "issue_comment"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_and_actions() {
        let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Actions/Checkout@v4\n        with:\n          Persist-Credentials: ' false '\n      - parallel:\n          - run: a\n          - uses: ${{ env.A }}\n      - run: b\n";
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let w = w.unwrap();
        let steps = w.jobs.as_ref().unwrap()["j"].steps.as_deref().unwrap();
        let flat = flatten_steps(steps);
        assert_eq!(flat.len(), 4);
        let (a, u) = step_action(flat[0]).unwrap();
        assert!(u.is_repo_action("actions/checkout"));
        assert_eq!(action_input(a, "persist-credentials"), Some("false"));
        assert!(is_false_literal(action_input(a, "PERSIST-CREDENTIALS").unwrap()));
        assert_eq!(action_input(a, "ref"), None);
        assert!(step_action(flat[1]).is_none());
        assert!(step_action(flat[2]).is_none());
        assert!(is_true_literal("True") && !is_true_literal("yes"));
    }
}
