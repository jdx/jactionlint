//! The scenarios of the runs that publish and the gates of a cache (the rest of cache_gate.go). The evaluator of the
//! conditions is [`crate::support::gate`].

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{ExecAction, Job, Step, WebhookEventFilter, go_space};
use regex::Regex;

use super::{CacheGate, cache_gate_inputs, looks_at_trigger, value_switches_off};
use crate::support::gate::{
    GateValue, REF_PREFIX_KEY, Tri, TriggerScenario, eval_gate, parse_gate_expression, scenario,
};
use crate::support::posture::{action_input, is_false_literal};

/// `scenarioRelease`: the run of the release event. The runs of a push of a tag are [`tag_push_scenarios`]. Both have
/// a tag as the ref.
pub(crate) fn scenario_release() -> TriggerScenario {
    scenario(&[("event_name", "release"), ("ref", "refs/tags/v1.0.0"), ("ref_type", "tag"), ("ref_name", "v1.0.0")])
}

/// `plainTagPatternRe`: a tag pattern with "*" as its only wildcard.
static PLAIN_TAG_PATTERN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._/*-]+$").unwrap());

/// `tagPushScenarios`: the runs of a push of a tag that the `tags` filter lets through, one for each positive
/// pattern. The name of the tag is not known, and a condition on it ("startsWith(github.ref, 'refs/tags/preview-')")
/// has to be judged for tags that the filter accepts: a pattern with "*" as its only wildcard gives a name ("v*" gives
/// v1.0.0, "preview-*" gives preview-1.0.0). Any other pattern, and one that lets every tag through, gives v1.0.0.
/// The condition lets the run through when it does for one of them.
pub(crate) fn tag_push_scenarios(f: Option<&WebhookEventFilter>) -> Vec<TriggerScenario> {
    let mut names: Vec<String> = Vec::new();
    if let Some(f) = f {
        for v in &f.values {
            if v.value.trim_matches(go_space).starts_with('!') {
                continue;
            }
            let mut name = "v1.0.0".to_string();
            let pat = v.value.trim_matches(go_space);
            if PLAIN_TAG_PATTERN_RE.is_match(pat) && !pat.trim_matches('*').is_empty() {
                name = pat.replace("**", "*").replace('*', "1.0.0");
            }
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        names.push("v1.0.0".to_string());
    }
    names
        .iter()
        .map(|name| {
            let r = format!("refs/tags/{name}");
            scenario(&[("event_name", "push"), ("event.ref", &r), ("ref", &r), ("ref_type", "tag"), ("ref_name", name)])
        })
        .collect()
}

/// `scenarioBranchPush`: the push of a branch: the ref starts with refs/heads/, its type is branch and the name is
/// not known.
pub(crate) fn scenario_branch_push() -> TriggerScenario {
    scenario(&[("event_name", "push"), ("ref_type", "branch"), (REF_PREFIX_KEY, "refs/heads/")])
}

/// `mentionsTrigger`: the expression reads the event or the ref which started the run (github.event_name,
/// github.ref, github.ref_name, github.ref_type).
fn mentions_trigger(n: &ExprNode) -> bool {
    let mut found = false;
    visit_expr_node(n, |node, _, entering| {
        if let ExprNode::ObjectDeref { receiver, property } = node
            && entering
            && matches!(receiver.as_ref(), ExprNode::Variable { name, .. } if name == "github")
            && (property == "event_name" || property.starts_with("ref"))
        {
            found = true;
        }
    });
    found
}

/// `unknownMentionsTrigger`: a part of the condition which is not known in the scenario reads the trigger. A
/// condition that is not known as a whole is taken for one written to keep some triggers away, and the run is left
/// out then (see [`gate_allows_run`]). That is right when the part that is not known is about the trigger, and not
/// when the trigger part is known and what is not known is something else.
fn unknown_mentions_trigger(n: &ExprNode, sc: &TriggerScenario) -> bool {
    if eval_gate(n, sc).truth() != Tri::Unknown {
        return false;
    }
    match n {
        ExprNode::LogicalOp { left, right, .. } => {
            unknown_mentions_trigger(left, sc) || unknown_mentions_trigger(right, sc)
        }
        ExprNode::NotOp { operand, .. } => unknown_mentions_trigger(operand, sc),
        _ => mentions_trigger(n),
    }
}

/// `gateAllowsRun`: a condition (an if:, or the value of an input that switches a feature on) lets the run through
/// in at least one of the scenarios. A condition which cannot be evaluated lets it through, unless it mentions the
/// trigger: someone wrote it to keep the run away from some triggers, and guessing wrong would report the workflow
/// for something it does not do.
pub(crate) fn gate_allows_run(cond: &str, scenarios: &[TriggerScenario]) -> bool {
    gate_allows(cond, scenarios, false)
}

/// `gateAllows`: [`gate_allows_run`]; `off_when_true` is for an input which switches the feature off when it is
/// true.
pub(crate) fn gate_allows(cond: &str, scenarios: &[TriggerScenario], off_when_true: bool) -> bool {
    let e = parse_gate_expression(cond);
    for sc in scenarios {
        let Some(e) = &e else {
            if looks_at_trigger(cond) {
                continue;
            }
            return true;
        };
        let (on, off) = if off_when_true { (Tri::False, Tri::True) } else { (Tri::True, Tri::False) };
        let t = eval_gate(e, sc).truth();
        if t == on {
            return true;
        } else if t == off {
        } else if !looks_at_trigger(cond) || !unknown_mentions_trigger(e, sc) {
            return true;
        }
    }
    scenarios.is_empty()
}

/// `gateAllowsInput`: [`gate_allows`] for an input of a cache gate. An input which the action reads with a list of
/// values of its own (`off_value`) is judged by that list: a boolean is the text "true" or "false", and the text of a
/// string is what the action reads, in the case it has.
pub(crate) fn gate_allows_input(cond: &str, scenarios: &[TriggerScenario], g: &CacheGate) -> bool {
    if !g.off_when_true || g.off_value.is_none() {
        return gate_allows(cond, scenarios, g.off_when_true);
    }
    let e = parse_gate_expression(cond);
    for sc in scenarios {
        let Some(e) = &e else {
            if looks_at_trigger(cond) {
                continue;
            }
            return true;
        };
        let v = eval_gate(e, sc);
        if matches!(v, GateValue::Bool(_) | GateValue::String(_)) {
            if !value_switches_off(&v, g) {
                return true; // the action restores the cache for this value
            }
            continue;
        }
        if !looks_at_trigger(cond) || !unknown_mentions_trigger(e, sc) {
            return true;
        }
    }
    scenarios.is_empty()
}

/// `gateInputIsRedundant`: the input is one of two switches of an action which the other one keeps on: the action
/// turns the cache of maturin-action on for "cache: sccache" whatever "sccache" says, so a condition in "sccache"
/// alone does not keep it away. Another literal does not turn it on. An expression in "cache" does when it is not
/// known to be false in the runs that publish (without scenarios it always does: the finding stays).
pub(crate) fn gate_input_is_redundant(name: &str, a: &ExecAction, input: &str, scenarios: &[TriggerScenario]) -> bool {
    if name != "pyo3/maturin-action" || input != "sccache" {
        return false;
    }
    let Some(v) = action_input(a, "cache") else { return false };
    let v = v.trim_matches(go_space);
    if v.contains("${{") {
        return gate_allows(v, scenarios, false);
    }
    go_equal_fold(v, "sccache")
}

/// `cacheCanRunOnReleaseTrigger`: the cache of the step is used in a run that publishes. The run is one of the
/// scenarios (a release event, a push of a tag, or the events of a workflow that has a publishing job). The cache is
/// used when none of these keeps it away: the if: of the job, the if: of the step, and the inputs of the action that
/// switch its caching on ([`cache_gate_inputs`]), each evaluated the same way, where a value that is false or empty
/// switches it off. Everything else a step or an input contains (a key, a version, a path) is not looked at.
pub(crate) fn cache_can_run_on_release_trigger(
    job: Option<&Job>,
    s: &Step,
    a: &ExecAction,
    name: &str,
    scenarios: &[TriggerScenario],
) -> bool {
    if let Some(c) = job.and_then(|j| j.if_.as_ref())
        && !gate_allows_run(&c.value, scenarios)
    {
        return false;
    }
    if let Some(c) = &s.if_
        && !gate_allows_run(&c.value, scenarios)
    {
        return false;
    }
    for g in cache_gate_inputs(name) {
        if let Some(v) = action_input(a, g.input)
            && !gate_input_is_redundant(name, a, g.input, scenarios)
            && v.contains("${{")
            && !gate_allows_input(v, scenarios, g)
        {
            return false;
        }
    }
    // The automatic caching of setup-node v5 is switched off by "package-manager-cache"; an explicit "cache" is
    // not affected by it, so it decides only when there is no explicit "cache" or the cache is off ("cache: false"
    // or empty), where the automatic caching is what remains
    if name == "actions/setup-node" {
        let c = action_input(a, "cache");
        if c.is_none_or(|c| is_false_literal(c.trim_matches(go_space)) || c.trim_matches(go_space).is_empty())
            && let Some(v) = action_input(a, "package-manager-cache")
            && v.contains("${{")
            && !gate_allows(v, scenarios, false)
        {
            return false;
        }
    }
    true
}
