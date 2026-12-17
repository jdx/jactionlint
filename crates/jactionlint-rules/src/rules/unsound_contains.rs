//! The port of rule_unsound_contains.go: `contains()` with a string literal as the haystack in a condition.

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::Workflow;

use super::triggers_util::config_rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::sites::{scan_expressions, workflow_expr_sites};

/// `RuleUnsoundContains`: conditions which use contains() with a string literal as the haystack.
/// `contains('refs/heads/main refs/heads/develop', github.ref)` is also true for substrings such as a branch named
/// "mai", so it cannot be used to check membership in a list.
pub struct RuleUnsoundContains {
    base: RuleBase,
}

impl RuleUnsoundContains {
    pub fn new() -> RuleUnsoundContains {
        RuleUnsoundContains {
            base: RuleBase::new(
                "unsound-contains",
                "Checks conditions which use contains() on a string literal to test membership in a list",
            ),
        }
    }
}

impl Default for RuleUnsoundContains {
    fn default() -> RuleUnsoundContains {
        RuleUnsoundContains::new()
    }
}

impl Pass for RuleUnsoundContains {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let base = &mut self.base;
        workflow_expr_sites(n, &mut |site| {
            if !site.cond {
                return;
            }
            scan_expressions(&site.str, true, &mut |o| {
                visit_expr_node(&o.root, |node, _, entering| {
                    if !entering {
                        return;
                    }
                    let ExprNode::FuncCall { callee, args, .. } = node else { return };
                    if !go_equal_fold(callee, "contains") || args.len() != 2 {
                        return;
                    }
                    let ExprNode::String { value: lit, .. } = &args[0] else { return };
                    if matches!(args[1], ExprNode::String { .. }) {
                        return; // Both are constant
                    }
                    base.report_id(
                        "unsound-contains",
                        o.pos_of(node),
                        format!(
                            "contains() with the string literal {} as its first argument is true for any substring of it, not only for its words. to check membership in a list pass an array instead, e.g. contains(fromJSON('[\"a\", \"b\"]'), value), or compare each value with ==",
                            go_quote(lit)
                        ),
                    );
                });
            });
        });
        Ok(())
    }
}

impl Rule for RuleUnsoundContains {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unsound-contains",
    ids: &["unsound-contains"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !config_rule_enabled(env.config.as_deref(), "unsound-contains") {
            return Vec::new();
        }
        vec![Box::new(RuleUnsoundContains::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{lint, rule_config, with_id};

    fn errs(src: &str) -> Vec<jactionlint_core::Error> {
        with_id(lint(&[&FACTORY], Some(rule_config(&["unsound-contains"])), src), "unsound-contains")
    }

    #[test]
    fn unsound_contains() {
        for (cond, want) in [
            ("contains('refs/heads/main refs/heads/develop', github.ref)", 1),
            ("${{ contains('a b', github.ref_name) }}", 1),
            ("${{ github.event_name == 'push' && contains('a b', github.ref_name) }}", 1),
            ("contains('a b', github.ref) || contains('c d', github.ref)", 2),
            ("contains(fromJSON('[\"a\", \"b\"]'), github.ref)", 0),
            ("contains(github.ref, 'main')", 0),
            ("contains('a', 'b')", 0),
            ("CONTAINS('a b', github.ref)", 1),
        ] {
            for quoted in ["", "'"] {
                if !quoted.is_empty() && cond.contains('\'') {
                    continue;
                }
                let src = format!(
                    "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: {quoted}{cond}{quoted}\n    steps:\n      - run: echo\n"
                );
                assert_eq!(errs(&src).len(), want, "{src}");
            }
        }

        // Only conditions are checked
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ contains('a b', github.ref) }}\n";
        assert!(errs(src).is_empty());

        // The position is the call, also in a multi-line condition
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: |\n      github.event_name == 'push' &&\n      contains('a b', github.ref)\n    steps:\n      - run: echo\n";
        let e = errs(src);
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].line, e[0].column), (7, 7));
    }
}
