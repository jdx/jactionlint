//! What the expressions of a string read (walk.go).

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};

use super::{EvalError, parse, template::split};
use crate::ast::{ExprNode, visit_expr_node};

/// `hasStatusCall`: whether the expression calls a status function.
pub(super) fn has_status_call(n: &ExprNode) -> bool {
    let mut found = false;
    visit_expr_node(n, |n, _, entering| {
        if entering
            && let ExprNode::FuncCall { callee, .. } = n
            && matches!(go_to_lower(callee).as_str(), "success" | "failure" | "always" | "cancelled")
        {
            found = true;
        }
    });
    found
}

/// Adds the name to the list unless it is there.
fn add(out: &mut Vec<String>, name: String) {
    if !out.contains(&name) {
        out.push(name);
    }
}

/// `Contexts`: the names of the contexts (lower case) that the expression reads, in the order they appear.
pub fn contexts(expr: &str) -> Result<Vec<String>, EvalError> {
    let n = parse(expr)?;
    let mut out = Vec::new();
    visit_expr_node(&n, |n, _, entering| {
        if entering && let ExprNode::Variable { name, .. } = n {
            add(&mut out, go_to_lower(name));
        }
    });
    Ok(out)
}

/// `StringContexts`: the contexts read by every `${{ }}` of the string.
pub fn string_contexts(s: &str) -> Result<Vec<String>, EvalError> {
    let mut out = Vec::new();
    for sg in split(s)? {
        if sg.expr {
            for c in contexts(sg.text)? {
                add(&mut out, c);
            }
        }
    }
    Ok(out)
}

/// `Refs`: the names that the expressions of the string read directly from a context, such as the NAME of
/// `secrets.NAME` or `vars['NAME']`, in lower case.
pub fn refs(s: &str, context: &str) -> Vec<String> {
    let Ok(segs) = split(s) else { return Vec::new() };
    let mut out = Vec::new();
    let is_ctx = |r: &ExprNode| matches!(r, ExprNode::Variable { name, .. } if go_equal_fold(name, context));
    for sg in segs {
        if !sg.expr {
            continue;
        }
        let Ok(n) = parse(sg.text) else { continue };
        visit_expr_node(&n, |n, _, entering| {
            if !entering {
                return;
            }
            match n {
                ExprNode::ObjectDeref { receiver, property } if is_ctx(receiver) => {
                    add(&mut out, go_to_lower(property));
                }
                ExprNode::IndexAccess { operand, index } if is_ctx(operand) => {
                    if let ExprNode::String { value, .. } = index.as_ref() {
                        add(&mut out, go_to_lower(value));
                    }
                }
                _ => {}
            }
        });
    }
    out
}
