//! The port of rule_if_cond.go: `if:` conditions which are always true or constant, and (with
//! "require-expression-wrapping") conditions which are not wrapped in `${{ }}`.

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_quote;
use jactionlint_expr::{ExprLexer, ExprNode, ExprParser, ExprSemanticsChecker, visit_expr_node};
use jactionlint_workflow::ast::{Job, Pos, Step, Str, Workflow, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::{cond_expr, placeholders};

/// `RuleIfCond`.
pub struct RuleIfCond {
    base: RuleBase,
    /// The steps are the ones of a composite action.
    composite: bool,
}

fn trim_space(s: &str) -> &str {
    s.trim_matches(go_space)
}

/// Parses the text as an expression; `}}` is appended since the lexer reads it as the end of the tokens.
fn parse(text: &str) -> Option<ExprNode> {
    let src = format!("{text}}}}}");
    ExprParser::new().parse(&mut ExprLexer::new(&src)).ok()
}

impl RuleIfCond {
    pub fn new() -> RuleIfCond {
        RuleIfCond {
            base: RuleBase::new("if-cond", "Checks for if: conditions which are always true/false"),
            composite: false,
        }
    }

    fn rule_enabled(&self, id: &str) -> bool {
        match self.base.config() {
            Some(c) => c.rule_enabled(id),
            None => Config::default().rule_enabled(id),
        }
    }

    fn check_if_cond(&mut self, n: Option<&Str>) {
        let Some(n) = n else { return };
        match (n.value.find("${{"), n.value.find("}}")) {
            (Some(s), Some(e)) => self.check_placeholder(n, s, e),
            _ => {
                if self.rule_enabled("require-expression-wrapping")
                    && !trim_space(&n.value).is_empty()
                    && !self.needs_bare_if(n)
                {
                    self.base.report_id(
                        "require-expression-wrapping",
                        n.pos,
                        format!(
                            "if: condition {} must be wrapped in ${{{{ }}}} because \"require-expression-wrapping\" is enabled",
                            go_quote(&n.value)
                        ),
                    );
                }
                self.check_bare(n);
            }
        }
    }

    fn check_placeholder(&mut self, n: &Str, start: usize, end: usize) {
        // Conditions like `${{ false }} || ${{ true }}` are always true. Newlines at the end are not extra
        // characters: a block scalar (`if: |`) ends with one and GitHub trims it (changelog 2026-01-29)
        if start > 0 || end + 2 < n.value.trim_end_matches(['\r', '\n']).len() || n.value.matches("${{").count() > 1 {
            self.base.report_id(
                "if-always-true",
                n.pos,
                format!(
                    "if: condition {} is always evaluated to true because extra characters are around ${{{{ }}}}",
                    go_quote(&n.value)
                ),
            );
            return;
        }
        // The text is checked with the parsed expression of the string when it ends at the first "}}"; a "}}"
        // inside a string literal ends the text here earlier
        let c = placeholders(n);
        if !c.failed && c.list.len() == 1 && c.list[0].after == start + 3 && c.list[0].after + c.list[0].n == end + 2 {
            let text = trim_space(&n.value[start + 3..end]).to_string();
            self.check_constant(n.pos, &text, &c.list[0].node);
            return;
        }
        self.check_expression(n.pos, &n.value[start + 3..end]);
    }

    /// `needsBareIf`: the condition is one of a step of a composite action which reads the needs or the vars
    /// context. The runner passes those only to a condition without `${{ }}`, so wrapping it would stop the action
    /// from loading (#373).
    fn needs_bare_if(&self, n: &Str) -> bool {
        if !self.composite {
            return false;
        }
        let Some(e) = parse(trim_space(&n.value)) else { return false };
        let mut found = false;
        visit_expr_node(&e, |node, _, entering| {
            if let ExprNode::Variable { name, .. } = node
                && entering
                && (name == "needs" || name == "vars")
            {
                found = true;
            }
        });
        found
    }

    /// `checkBare`: an `if:` condition without `${{ }}`.
    fn check_bare(&mut self, n: &Str) {
        if trim_space(&n.value) == n.value {
            // Nothing is trimmed, so the parsed expression of the string is the one of the text
            if let Ok(e) = cond_expr(n) {
                let text = trim_space(&n.value).to_string();
                self.check_constant(n.pos, &text, &e);
            }
            return;
        }
        self.check_expression(n.pos, &n.value);
    }

    fn check_expression(&mut self, pos: Pos, input: &str) {
        let i = trim_space(input);
        if let Some(e) = parse(i) {
            self.check_constant(pos, i, &e);
        }
    }

    fn check_constant(&mut self, pos: Pos, text: &str, e: &ExprNode) {
        if ExprSemanticsChecker::new(false, None, None).is_constant(e) {
            self.base.report_id(
                "constant-condition",
                pos,
                format!("constant expression {} in condition. remove the if: section", go_quote(text)),
            );
        }
    }
}

impl Default for RuleIfCond {
    fn default() -> RuleIfCond {
        RuleIfCond::new()
    }
}

impl Pass for RuleIfCond {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.composite = n.is_composite();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_if_cond(n.if_.as_ref());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_if_cond(n.if_.as_ref());
        if let Some(s) = &n.snapshot {
            self.check_if_cond(s.if_.as_ref());
        }
        Ok(())
    }
}

impl Rule for RuleIfCond {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "if-cond",
    ids: &["constant-condition", "if-always-true", "require-expression-wrapping"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleIfCond::new())],
};

#[cfg(test)]
mod tests {
    use super::*;

    const TESTS: &[(&str, bool)] = &[
        ("", true),
        ("true", false),
        ("false", false),
        ("true || false", false),
        ("github.ref_name == 'foo'", true),
        ("${{ true }}", false),
        ("${{ contains('foo', 'f') }}", false),
        ("${{ github.ref_name == 'foo' }}", true),
        ("${{ foo }}", true),
        // The newlines at the end of a block scalar are trimmed by GitHub, so they are not extra characters
        ("${{ foo }}\n", true),
        ("${{ foo }}\r\n", true),
        ("${{ foo }}\n\n", true),
        ("${{ true }}\n", false), // a constant, which is another rule
        ("${{ foo }}\n ", false),
        ("${{ foo }} \n", false),
        ("${{ foo }}\nbar", false),
        ("\n${{ foo }}\n", false),
        ("${{ foo }} ", false),
        (" ${{ foo }}", false),
        ("${{ true }} && ${{ true }}", false),
        // White space which the lexer does not skip is trimmed before the expression is parsed
        ("true\u{a0}", false),
        ("\u{a0}false", false),
        ("\u{2003}true\u{2003}", false),
        ("github.ref_name == 'foo'\u{a0}", true),
        ("${{ true }}\u{a0}", false),
        ("\u{a0}${{ true }}", false),
        ("${{ true }} && x", false),
    ];

    fn cond(s: &str) -> Option<Str> {
        (!s.is_empty()).then(|| Str { value: s.to_string(), ..Default::default() })
    }

    #[test]
    fn rule_if_cond_at_step() {
        for &(c, valid) in TESTS {
            let mut s = Step::default();
            s.if_ = cond(c);
            let mut r = RuleIfCond::new();
            r.visit_step(&s).unwrap();
            let n = r.base.errs().len();
            assert_eq!(n, if valid { 0 } else { 1 }, "{c:?}: {:?}", r.base.errs());
        }
    }

    #[test]
    fn rule_if_cond_at_job() {
        for &(c, valid) in TESTS {
            let mut j = Job { if_: cond(c), ..Default::default() };
            if !c.is_empty() {
                j.snapshot = Some(jactionlint_workflow::ast::Snapshot {
                    image_name: cond("test"),
                    if_: cond(c),
                    ..Default::default()
                });
            }
            let mut r = RuleIfCond::new();
            r.visit_job_pre(&j).unwrap();
            let n = r.base.errs().len();
            assert_eq!(n, if valid { 0 } else { 2 }, "{c:?}: {:?}", r.base.errs());
        }
    }
}
