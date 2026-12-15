//! The port of rule_action_input_dependencies.go, with the table of action_input_dependencies.go: inputs of
//! well-known actions which only work together.
//!
//! An input that the action ignores without another one (`run-id` of actions/download-artifact needs
//! `github-token`) and a group of which exactly one input is needed (`timeout_minutes` or `timeout_seconds` of
//! nick-fields/retry) are reported as `missing-action-input`, inputs which exclude each other as
//! `conflicting-action-inputs`. The table has its own versions. A step whose `with:` is an expression or has an
//! `${{ insert }}` key is not judged, and two inputs of a conflict are reported only when both are written out: an
//! expression may be empty at run time, which is how a workflow chooses between two inputs.

use jactionlint_core::gofmt::{go_atoi, go_quote, go_to_lower};
use jactionlint_data::popular_actions::{PopularAction, popular_action};
use jactionlint_workflow::ast::{ExecAction, Input, Step, Workflow, go_space};
use jactionlint_workflow::comments::CommentIndex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::popular::resolve_popular_spec;
use crate::support::posture::step_action;

/// `inputDependencyKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// When `inputs[0]` is given, one of the other inputs must be given too, or the action ignores it.
    Requires,
    /// Exactly one of the inputs must be given. None reports a missing input, two a conflict.
    ExactlyOne,
    /// At most one of the inputs may be given. Two report a conflict.
    Exclusive,
}

/// `inputDependency`: one rule of an action.
struct InputDependency {
    kind: Kind,
    inputs: &'static [&'static str],
    /// What happens when the rule is broken, for the message.
    effect: &'static str,
    /// The step is not judged: the value of the input is the default, for example.
    skip: Option<fn(&ExecAction) -> bool>,
}

/// `actionInputDependencies`: the rules of the majors of an action, from `min_major` on.
struct ActionInputDependencies {
    min_major: i64,
    rules: &'static [InputDependency],
    /// Where the rules come from. Only the test of the table reads it.
    #[cfg_attr(not(test), allow(dead_code))]
    source: &'static str,
}

/// `isDefaultExpression`: the value of the input is the expression which is its default.
fn is_default_expression(a: &ExecAction, input: &str, expr: &str) -> bool {
    let Some(i) = a.inputs.as_ref().and_then(|m| m.get(input)) else { return false };
    let v: String = go_to_lower(&i.value.value.split(go_space).collect::<String>());
    v == format!("${{{{{expr}}}}}")
}

/// `inputDependencyTable`: the rules by the canonical name of the action. Each entry comes from the action.yml, the
/// README or the source of the action, cited in `source`.
static INPUT_DEPENDENCY_TABLE: &[(&str, ActionInputDependencies)] = &[
    // `name` and `artifact-ids` "cannot be used together"; `run-id` and `repository` are used only with a token
    (
        "actions/dependency-review-action",
        ActionInputDependencies {
            min_major: 4,
            source: "https://github.com/actions/dependency-review-action#configuration-options",
            rules: &[InputDependency {
                kind: Kind::Exclusive,
                inputs: &["allow-licenses", "deny-licenses"],
                effect: "the action raises an error",
                skip: None,
            }],
        },
    ),
    (
        "actions/download-artifact",
        ActionInputDependencies {
            min_major: 4,
            source: "https://github.com/actions/download-artifact/blob/main/action.yml",
            rules: &[
                InputDependency {
                    kind: Kind::Requires,
                    inputs: &["run-id", "github-token"],
                    effect: "the action ignores it and downloads from the current run",
                    skip: Some(|a| is_default_expression(a, "run-id", "github.run_id")),
                },
                InputDependency {
                    kind: Kind::Requires,
                    inputs: &["repository", "github-token"],
                    effect: "the action ignores it and downloads from the current repository",
                    skip: Some(|a| is_default_expression(a, "repository", "github.repository")),
                },
                InputDependency {
                    kind: Kind::Exclusive,
                    inputs: &["name", "artifact-ids"],
                    effect: "the action stops with an error",
                    skip: None,
                },
            ],
        },
    ),
    (
        "google-github-actions/auth",
        ActionInputDependencies {
            min_major: 1,
            source: "https://github.com/google-github-actions/auth/blob/main/src/main.ts",
            rules: &[InputDependency {
                kind: Kind::ExactlyOne,
                inputs: &["workload_identity_provider", "credentials_json"],
                effect: "the action fails with \"must specify exactly one of\"",
                skip: None,
            }],
        },
    ),
    (
        "nick-fields/retry",
        ActionInputDependencies {
            min_major: 2,
            source: "https://github.com/nick-fields/retry/blob/master/src/inputs.ts",
            rules: &[InputDependency {
                kind: Kind::ExactlyOne,
                inputs: &["timeout_minutes", "timeout_seconds"],
                effect: "the action fails with \"Must specify either timeout_minutes or timeout_seconds inputs\"",
                skip: None,
            }],
        },
    ),
];

fn table_entry(name: &str) -> Option<&'static ActionInputDependencies> {
    INPUT_DEPENDENCY_TABLE.iter().find(|(n, _)| *n == name).map(|(_, e)| e)
}

/// `knownInputDependencies`: the table judges the key "owner/repo@vN" (the form `resolvePopularSpec` derives from
/// a tag or a version comment).
fn known_input_dependencies(key: &str) -> bool {
    let Some((name, r)) = key.split_once('@') else { return false };
    let Some(major) = r.strip_prefix('v') else { return false };
    let Ok(major) = go_atoi(major) else { return false };
    table_entry(&go_to_lower(name)).is_some_and(|e| major >= e.min_major)
}

/// `metaHasInputs`: the action defines all the inputs.
fn meta_has_inputs(meta: &PopularAction, inputs: &[&str]) -> bool {
    inputs.iter().all(|i| meta.input(i).is_some())
}

fn input<'a>(a: &'a ExecAction, name: &str) -> Option<&'a Input> {
    a.inputs.as_ref().and_then(|m| m.get(name))
}

/// `inputGiven`: the input of the step, whether it is given a value, and whether the value is written out (not an
/// expression, not empty).
fn input_given<'a>(a: &'a ExecAction, name: &str) -> (Option<&'a Input>, bool, bool) {
    let Some(i) = input(a, name) else { return (None, false, false) };
    let v = i.value.value.trim_matches(go_space);
    (Some(i), !v.is_empty(), !v.is_empty() && !i.value.contains_expression())
}

fn quote_join(names: &[&str], sep: &str) -> String {
    names.iter().map(|n| go_quote(n)).collect::<Vec<_>>().join(sep)
}

/// `RuleActionInputDependencies`.
pub struct RuleActionInputDependencies {
    base: RuleBase,
    comments: Option<CommentIndex>,
}

impl Default for RuleActionInputDependencies {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleActionInputDependencies {
    pub fn new() -> RuleActionInputDependencies {
        RuleActionInputDependencies {
            base: RuleBase::new(
                "action-input-dependencies",
                "Checks inputs of well-known actions which only work together",
            ),
            comments: None,
        }
    }

    fn check(&mut self, a: &ExecAction, what: &str, r: &InputDependency) {
        match r.kind {
            Kind::Requires => {
                let (i, given, _) = input_given(a, r.inputs[0]);
                let Some(i) = i.filter(|_| given) else { return };
                if r.inputs[1..].iter().any(|need| input(a, need).is_some()) {
                    return;
                }
                let need = quote_join(&r.inputs[1..], " or ");
                let msg = format!(
                    "input {} of action {what} needs {need}, without it {}. add {need}",
                    go_quote(&i.name.value),
                    r.effect
                );
                self.base.error_id_at("missing-action-input", i.name.pos, msg);
            }
            Kind::ExactlyOne | Kind::Exclusive => {
                let mut first: Option<&Input> = None;
                let mut conflict: Option<&Input> = None;
                let mut any_given = false;
                for name in r.inputs {
                    let (i, given, written) = input_given(a, name);
                    if input(a, name).is_some() {
                        any_given = true;
                    }
                    if !given || !written {
                        continue;
                    }
                    if first.is_none() {
                        first = i;
                    } else if conflict.is_none() {
                        conflict = i;
                    }
                }
                if let (Some(first), Some(conflict)) = (first, conflict) {
                    let msg = format!(
                        "inputs {} and {} of action {what} exclude each other, {}. give only one of {}",
                        go_quote(&first.name.value),
                        go_quote(&conflict.name.value),
                        r.effect,
                        quote_join(r.inputs, " and ")
                    );
                    self.base.error_id_at("conflicting-action-inputs", conflict.name.pos, msg);
                    return;
                }
                if r.kind == Kind::ExactlyOne
                    && !any_given
                    && let Some(uses) = &a.uses
                {
                    let msg = format!(
                        "missing input: action {what} needs {}, {}. give one of them",
                        quote_join(r.inputs, " or "),
                        r.effect
                    );
                    self.base.error_id_at("missing-action-input", uses.pos, msg);
                }
            }
        }
    }
}

impl Pass for RuleActionInputDependencies {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = Some(n.comments.clone());
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some((a, r)) = step_action(n) else { return Ok(()) };
        if r.kind != jactionlint_workflow::uses::UsesKind::Action || a.inputs_unknown() {
            return Ok(());
        }
        let Some(ps) = resolve_popular_spec(&r, a.uses.as_ref(), self.comments.as_ref(), known_input_dependencies)
        else {
            return Ok(());
        };
        let Some(entry) = table_entry(&r.canonical_name()) else { return Ok(()) };
        // None when the data set does not have the action
        let meta = popular_action(&ps.key);
        let what = ps.describe(a.uses.as_ref().map(|u| u.value.as_str()).unwrap_or_default());
        for rule in entry.rules {
            if rule.skip.is_some_and(|s| s(a)) {
                continue;
            }
            if meta.is_some_and(|m| !meta_has_inputs(m, rule.inputs)) {
                continue; // the version of the data set does not have the inputs
            }
            self.check(a, &what, rule);
        }
        Ok(())
    }
}

impl Rule for RuleActionInputDependencies {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists. `missing-action-input` is an ID of the rule `action`, which
/// this rule reports too.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "action-input-dependencies",
    ids: &["conflicting-action-inputs"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleActionInputDependencies::new())],
};

#[cfg(test)]
mod tests;
