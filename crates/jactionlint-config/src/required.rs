//! The "required-actions" and "required-checks" lists of the configuration: the parts of rule_required_actions.go and
//! required_checks.go which read them. The rules which check them come with the rules.

use jactionlint_core::gofmt::{go_quote, sorted_quotes};
use jactionlint_workflow::ast::contains_expression;
use jactionlint_yaml::{Kind, Node};

use crate::construct::Ctor;

pub(crate) const REQUIRED_ACTION_KEYS: &[&str] = &["action", "version"];
pub(crate) const REQUIRED_CHECK_KEYS: &[&str] = &["name", "events", "branches"];

/// An item of "required-actions" (`RequiredActionRule`): an action which every workflow must use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequiredActionRule {
    /// The name without the version, such as `actions/checkout`. It is compared without regard to case.
    pub action: String,
    /// The exact ref one use must have, or empty for any.
    pub version: String,
}

impl RequiredActionRule {
    pub(crate) fn decode(c: &mut Ctor, n: &Node) -> Option<RequiredActionRule> {
        let pairs = c.mapping(n, "jactionlint.RequiredActionRule")?;
        let mut r = RequiredActionRule::default();
        for (k, v) in pairs {
            let Some(key) = c.key(k) else { continue };
            match key.as_str() {
                "action" => r.action = c.string(v, "string").unwrap_or(r.action),
                "version" => r.version = c.string(v, "string").unwrap_or(r.version),
                _ => {}
            }
        }
        Some(r)
    }
}

/// `requiredCheckEvents`: the events a required check can be declared for.
pub const REQUIRED_CHECK_EVENTS: &[&str] = &["pull_request", "pull_request_target", "merge_group", "push"];

/// An item of "required-checks" (`RequiredCheck`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequiredCheck {
    /// The name of the check as GitHub shows it.
    pub name: String,
    /// The events the check is required for. Empty means pull_request.
    pub events: Vec<String>,
    /// The literal names of the protected base branches; empty when they are not known.
    pub branches: Vec<String>,
    /// The config file the item was read from.
    pub path: String,
    /// The position of the name in the config file, 1-based.
    pub line: usize,
    pub column: usize,
}

impl RequiredCheck {
    /// `UnmarshalYAML`.
    pub(crate) fn from_node(n: &Node) -> Result<RequiredCheck, String> {
        if n.kind != Kind::Mapping {
            return Err(format!(
                "an item of \"required-checks\" must be a mapping at line {}, column {}",
                n.line, n.column
            ));
        }
        let mut out = RequiredCheck { line: n.line, column: n.column, ..Default::default() };
        let strs = |k: &Node, v: &Node| -> Result<Vec<String>, String> {
            let bad = |at: &Node| {
                format!(
                    "{} in \"required-checks\" must be a non-empty list of strings at line {}, column {}",
                    go_quote(&k.value),
                    at.line,
                    at.column
                )
            };
            if v.kind != Kind::Sequence || v.content.is_empty() {
                return Err(bad(v));
            }
            let mut ret = Vec::new();
            for c in &v.content {
                if c.kind != Kind::Scalar || c.tag == "!!null" || c.value.is_empty() {
                    return Err(bad(c));
                }
                ret.push(c.value.clone());
            }
            Ok(ret)
        };
        for p in n.content.chunks(2).filter(|p| p.len() == 2) {
            let (k, v) = (&*p[0], &*p[1]);
            match k.value.as_str() {
                "name" => {
                    if v.kind != Kind::Scalar || v.tag == "!!null" || v.value.trim().is_empty() {
                        return Err(format!(
                            "\"name\" in \"required-checks\" must be a non-empty string at line {}, column {}",
                            v.line, v.column
                        ));
                    }
                    out.name = v.value.clone();
                    out.line = v.line;
                    out.column = v.column;
                }
                "events" => {
                    out.events = strs(k, v)?;
                    if let Some(e) = out.events.iter().find(|e| !REQUIRED_CHECK_EVENTS.contains(&e.as_str())) {
                        return Err(format!(
                            "unknown event {} in \"required-checks\" at line {}, column {}. available events are {}",
                            go_quote(e),
                            v.line,
                            v.column,
                            sorted_quotes(REQUIRED_CHECK_EVENTS)
                        ));
                    }
                }
                "branches" => {
                    out.branches = strs(k, v)?;
                    if let Some(b) = out
                        .branches
                        .iter()
                        .find(|b| b.contains(['*', '?', '[', ']', '+', '!']) || contains_expression(b))
                    {
                        return Err(format!(
                            "branch {} in \"required-checks\" must be a literal branch name, not a pattern, at line {}, column {}",
                            go_quote(b),
                            v.line,
                            v.column
                        ));
                    }
                }
                _ => {}
            }
        }
        if out.name.is_empty() {
            return Err(format!(
                "\"name\" is required in an item of \"required-checks\" at line {}, column {}",
                n.line, n.column
            ));
        }
        Ok(out)
    }

    /// The events the check is required for.
    pub fn events(&self) -> Vec<String> {
        if self.events.is_empty() { vec!["pull_request".to_string()] } else { self.events.clone() }
    }
}
