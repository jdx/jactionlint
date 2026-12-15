//! The evaluator of the conditions of jobs and steps in a scenario of the run (the first part of cache_gate.go),
//! which the cache-poisoning rules and untrusted-checkout share. The scenarios themselves (the release, the push of a
//! tag or a branch) stay with cache-poisoning.

use std::collections::HashMap;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprLexer, ExprNode, ExprParser, LogicalOpKind};
use jactionlint_workflow::ast::go_space;

/// A run of the workflow (`triggerScenario`): the values of the github context that are known for it, by their
/// property (`event_name`, `ref`, `event.ref`, `needs.<job>.result`, `status.<function>`, [`REF_PREFIX_KEY`]). A key
/// which is missing is unknown.
pub type TriggerScenario = HashMap<String, String>;

/// `refPrefixKey`: names the scenario value which says what the ref of the run starts with when the ref itself is not
/// known: a pushed branch has a ref of "refs/heads/" and a name which is not known.
pub const REF_PREFIX_KEY: &str = "ref_prefix";

/// Builds a scenario from its pairs.
pub fn scenario(pairs: &[(&str, &str)]) -> TriggerScenario {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// `refPrefix`: the known start of the ref which `n` reads (`github.ref` or `github.event.ref`) in the scenario, when
/// the ref itself is not known.
pub fn ref_prefix<'s>(n: &ExprNode, sc: &'s TriggerScenario) -> Option<&'s str> {
    let p = sc.get(REF_PREFIX_KEY)?;
    let ExprNode::ObjectDeref { receiver, property } = n else { return None };
    if property != "ref" {
        return None;
    }
    let ok = match receiver.as_ref() {
        ExprNode::Variable { name, .. } => name == "github",
        ExprNode::ObjectDeref { receiver, property } => {
            matches!(receiver.as_ref(), ExprNode::Variable { name, .. } if name == "github") && property == "event"
        }
        _ => false,
    };
    ok.then_some(p.as_str())
}

/// `prefixGate`: evaluates a comparison with a literal of a ref which is known by its start only. `exact` is true for
/// ==, false for startsWith. It is unknown when the literal is longer than the known start and agrees with it.
pub fn prefix_gate(prefix: &str, lit: &str, exact: bool) -> GateValue {
    let (prefix, lit) = (go_to_lower(prefix), go_to_lower(lit));
    if lit.starts_with(&prefix) {
        if exact || lit != prefix {
            return GateValue::Unknown;
        }
        return GateValue::Bool(true);
    }
    if prefix.starts_with(&lit) {
        return GateValue::Bool(!exact);
    }
    GateValue::Bool(false)
}

/// A truth value of three states (`tri`), because the condition of a job often depends on things which are not known
/// while linting (the result of another job, an input, the matrix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tri {
    #[default]
    Unknown,
    False,
    True,
}

/// The result of evaluating a part of a condition (`gateValue`): nothing is known, a boolean or a string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GateValue {
    #[default]
    Unknown,
    Bool(bool),
    String(String),
}

impl GateValue {
    /// `truth`.
    pub fn truth(&self) -> Tri {
        match self {
            GateValue::Bool(true) => Tri::True,
            GateValue::Bool(false) => Tri::False,
            GateValue::String(s) if !s.is_empty() => Tri::True,
            GateValue::String(_) => Tri::False,
            GateValue::Unknown => Tri::Unknown,
        }
    }
}

/// `parseGateExpression`: parses the value of an `if:` or of an input, with or without `${{ }}` around it. `None`
/// when the text is not one expression or does not parse.
pub fn parse_gate_expression(s: &str) -> Option<ExprNode> {
    let mut s = s.trim_matches(go_space);
    if s.starts_with("${{") && s.ends_with("}}") && s.matches("${{").count() == 1 {
        s = &s[3..s.len() - 2];
    } else if s.contains("${{") {
        return None; // text around an expression: not a condition
    }
    let src = format!("{}}}}}", s.trim_matches(go_space));
    ExprParser::new().parse(&mut ExprLexer::new(&src)).ok()
}

fn is_var(n: &ExprNode, want: &str) -> bool {
    matches!(n, ExprNode::Variable { name, .. } if name == want)
}

/// `evalGate`: evaluates the expression for a scenario as far as the values are known.
pub fn eval_gate(n: &ExprNode, sc: &TriggerScenario) -> GateValue {
    let known = |k: &str| sc.get(k).map(|s| GateValue::String(s.clone()));
    match n {
        ExprNode::Bool { value, .. } => return GateValue::Bool(*value),
        ExprNode::String { value, .. } => return GateValue::String(value.clone()),
        ExprNode::ObjectDeref { receiver, property } => {
            // needs.<job>.result of a job that is known to be skipped
            if let ExprNode::ObjectDeref { receiver: r, property: job } = receiver.as_ref()
                && property == "result"
                && is_var(r, "needs")
                && let Some(v) = known(&format!("needs.{}.result", go_to_lower(job)))
            {
                return v;
            }
            if is_var(receiver, "github")
                && let Some(v) = known(property)
            {
                return v;
            }
            // github.event.ref: the payload of a push has the ref, other payloads do not
            if let ExprNode::ObjectDeref { receiver: r, property: p } = receiver.as_ref()
                && property == "ref"
                && p == "event"
                && is_var(r, "github")
                && let Some(v) = known("event.ref")
            {
                return v;
            }
        }
        ExprNode::NotOp { operand, .. } => match eval_gate(operand, sc).truth() {
            Tri::True => return GateValue::Bool(false),
            Tri::False => return GateValue::Bool(true),
            Tri::Unknown => {}
        },
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (eval_gate(left, sc), eval_gate(right, sc));
            let (lt, rt) = (l.truth(), r.truth());
            if *kind == LogicalOpKind::And {
                match (lt, rt) {
                    (Tri::False, _) => return l,
                    (Tri::True, _) => return r,
                    (_, Tri::False) => return GateValue::Bool(false), // either the left one is returned (false) or the right one
                    _ => {}
                }
            } else {
                match (lt, rt) {
                    (Tri::True, _) => return l,
                    (Tri::False, _) => return r,
                    (_, Tri::True) => return GateValue::Bool(true),
                    _ => {}
                }
            }
        }
        ExprNode::CompareOp { kind, left, right } if kind.is_equality_op() => {
            for (a, b) in [(left, right), (right, left)] {
                if let Some(p) = ref_prefix(a, sc)
                    && let GateValue::String(lit) = eval_gate(b, sc)
                {
                    let g = prefix_gate(p, &lit, true);
                    if let GateValue::Bool(v) = g
                        && *kind != CompareOpKind::Eq
                    {
                        return GateValue::Bool(!v);
                    }
                    return g;
                }
            }
            let eq = *kind == CompareOpKind::Eq;
            match (eval_gate(left, sc), eval_gate(right, sc)) {
                (GateValue::String(l), GateValue::String(r)) => return GateValue::Bool(go_equal_fold(&l, &r) == eq),
                (GateValue::Bool(l), GateValue::Bool(r)) => return GateValue::Bool((l == r) == eq),
                _ => {}
            }
        }
        ExprNode::FuncCall { callee, args, .. } => {
            let callee = go_to_lower(callee);
            match callee.as_str() {
                "always" => return GateValue::Bool(true),
                "success" | "failure" | "cancelled" => {
                    // the status of the run: success() unless the scenario says what it is after a skipped job
                    if let Some(v) = sc.get(&format!("status.{callee}")) {
                        if v == "?" {
                            return GateValue::Unknown; // not known
                        }
                        return GateValue::Bool(v == "true");
                    }
                    if callee == "success" {
                        return GateValue::Bool(true);
                    }
                }
                "startswith" | "endswith" | "contains" if args.len() == 2 => {
                    if callee == "startswith"
                        && let Some(p) = ref_prefix(&args[0], sc)
                        && let GateValue::String(lit) = eval_gate(&args[1], sc)
                    {
                        return prefix_gate(p, &lit, false);
                    }
                    if let (GateValue::String(a), GateValue::String(b)) =
                        (eval_gate(&args[0], sc), eval_gate(&args[1], sc))
                    {
                        let (x, y) = (go_to_lower(&a), go_to_lower(&b));
                        return GateValue::Bool(match callee.as_str() {
                            "startswith" => x.starts_with(&y),
                            "endswith" => x.ends_with(&y),
                            _ => x.contains(&y),
                        });
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
    GateValue::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(cond: &str, sc: &TriggerScenario) -> GateValue {
        eval_gate(&parse_gate_expression(cond).unwrap_or_else(|| panic!("{cond}")), sc)
    }

    #[test]
    fn release_and_pushes() {
        let release = scenario(&[
            ("event_name", "release"),
            ("ref", "refs/tags/v1.0.0"),
            ("ref_type", "tag"),
            ("ref_name", "v1.0.0"),
        ]);
        let branch = scenario(&[("event_name", "push"), ("ref_type", "branch"), (REF_PREFIX_KEY, "refs/heads/")]);
        for (cond, sc, want) in [
            ("${{ github.event_name == 'release' }}", &release, Tri::True),
            ("github.event_name != 'Release'", &release, Tri::False),
            ("startsWith(github.ref, 'refs/tags/v')", &release, Tri::True),
            ("endsWith(github.ref_name, '.0') && contains(github.ref, 'TAGS')", &release, Tri::True),
            ("github.ref == 'refs/heads/main'", &branch, Tri::Unknown),
            ("github.event.ref == 'refs/tags/x'", &branch, Tri::False),
            ("github.ref != 'refs/tags/x'", &branch, Tri::True),
            ("startsWith(github.ref, 'refs/')", &branch, Tri::True),
            ("startsWith(github.ref, 'refs/heads/')", &branch, Tri::True),
            ("startsWith(github.ref, 'refs/heads/rel')", &branch, Tri::Unknown),
            ("inputs.x || always()", &branch, Tri::True),
            ("inputs.x && !always()", &branch, Tri::False),
            ("inputs.x", &branch, Tri::Unknown),
            ("success()", &branch, Tri::True),
            ("failure()", &branch, Tri::Unknown),
            ("true == false", &branch, Tri::False),
        ] {
            assert_eq!(eval(cond, sc).truth(), want, "{cond}");
        }
        let skipped =
            scenario(&[("needs.build.result", "skipped"), ("status.success", "false"), ("status.failure", "?")]);
        assert_eq!(eval("needs.Build.result == 'skipped'", &skipped).truth(), Tri::True);
        assert_eq!(eval("success()", &skipped).truth(), Tri::False);
        assert_eq!(eval("failure()", &skipped).truth(), Tri::Unknown);
    }

    #[test]
    fn gate_expressions() {
        assert!(parse_gate_expression(" ${{ a }} ").is_some());
        assert!(parse_gate_expression("a && b").is_some());
        assert!(parse_gate_expression("x ${{ a }}").is_none());
        assert!(parse_gate_expression("${{ a }} ${{ b }}").is_none());
        assert!(parse_gate_expression("a ==").is_none());
        assert_eq!(GateValue::String(String::new()).truth(), Tri::False);
    }
}
