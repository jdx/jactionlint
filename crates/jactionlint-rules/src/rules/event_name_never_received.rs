//! The port of rule_event_name_never_received.go: `github.event_name` compared with an event that the workflow never
//! receives.

use std::collections::{BTreeSet, HashSet};

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, Token, visit_expr_node};
use jactionlint_workflow::ast::{Event, Pos, Str, Workflow, go_space, walk_steps};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::{cond_expr, scan_exprs};
use crate::support::refs::chain_of;
use crate::support::source::{SourceIndex, value_position};
use crate::support::walk::walk_workflow_strings;

const ID: &str = "event-name-never-received";

/// `RuleEventNameNeverReceived`: a comparison of `github.event_name` with the name of an event that the workflow
/// never receives, which is always false. It also reports two different events that must both be equal to the event
/// of the run. Only a workflow whose events are all known is looked at.
pub struct RuleEventNameNeverReceived {
    base: RuleBase,
    src: Option<SourceIndex>,
}

impl RuleEventNameNeverReceived {
    /// `NewRuleEventNameNeverReceived`: the source of the file makes the positions exact in values that span several
    /// lines.
    pub fn new(src: Option<&[u8]>) -> RuleEventNameNeverReceived {
        RuleEventNameNeverReceived {
            base: RuleBase::new(
                ID,
                "Checks for \"github.event_name\" compared with an event that the workflow never receives",
            ),
            src: src.map(SourceIndex::new),
        }
    }
}

/// `eventNameCompare`: the event written in a comparison of `github.event_name` with a string.
fn event_name_compare(n: &ExprNode) -> Option<&str> {
    let ExprNode::CompareOp { kind: CompareOpKind::Eq, left, right } = n else { return None };
    let (mut l, mut r) = (left.as_ref(), right.as_ref());
    if is_event_name(r) {
        (l, r) = (r, l);
    }
    match r {
        ExprNode::String { value, .. } if is_event_name(l) => Some(value),
        _ => None,
    }
}

fn is_event_name(n: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(n);
    ok && chain.len() == 2 && chain[0] == "github" && chain[1] == "event_name"
}

fn flatten_and<'n>(n: &'n ExprNode, out: &mut Vec<&'n ExprNode>) {
    if let ExprNode::LogicalOp { kind: LogicalOpKind::And, left, right } = n {
        flatten_and(left, out);
        flatten_and(right, out);
        return;
    }
    out.push(n);
}

/// `quoteExprString`: writes a string as a literal of expressions.
fn quote_expr_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn is_and(n: Option<&ExprNode>) -> bool {
    matches!(n, Some(ExprNode::LogicalOp { kind: LogicalOpKind::And, .. }))
}

/// `checkExpr`.
fn check_expr(base: &mut RuleBase, root: &ExprNode, events: &HashSet<String>, list: &str, pos: &dyn Fn(&Token) -> Pos) {
    visit_expr_node(root, |n, parent, entering| {
        if !entering {
            return;
        }
        // a comparison with an event that never happens
        if let Some(ev) = event_name_compare(n)
            && !events.contains(&go_to_lower(ev))
        {
            base.report_id(
                ID,
                pos(n.token()),
                format!(
                    "\"github.event_name == {}\" is always false: this workflow is never run by the event {}, it runs on {list}",
                    quote_expr_string(ev),
                    go_quote(ev)
                ),
            );
            return;
        }
        // two different events at once: the operands of a chain of &&
        if is_and(Some(n)) {
            if is_and(parent) {
                return; // looked at from the start of the chain
            }
            let mut operands = Vec::new();
            flatten_and(n, &mut operands);
            let mut first: Option<&str> = None;
            for op in operands {
                let Some(ev) = event_name_compare(op) else { continue };
                if !events.contains(&go_to_lower(ev)) {
                    continue; // an event which never happens is reported above
                }
                let Some(f) = first else {
                    first = Some(ev);
                    continue;
                };
                if !go_equal_fold(ev, f) {
                    base.report_id(
                        ID,
                        pos(op.token()),
                        format!(
                            "\"github.event_name == {}\" is always false here: the same condition needs the event to be {} as well, and a run has one event",
                            quote_expr_string(ev),
                            go_quote(f)
                        ),
                    );
                    return;
                }
            }
        }
    });
}

impl Pass for RuleEventNameNeverReceived {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if n.action.is_some() {
            return Ok(());
        }
        let Some(on) = n.on.as_ref().filter(|on| !on.is_empty()) else { return Ok(()) };
        let mut events = HashSet::new();
        for e in on {
            if matches!(e, Event::WorkflowCall(_) | Event::ImageVersion(_)) {
                return Ok(()); // the event of the run is not known from this file
            }
            events.insert(go_to_lower(e.event_name()));
        }
        let list = events.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ");
        let (base, src) = (&mut self.base, self.src.as_ref());

        // every ${{ }} of every string. The parser can keep one string in two fields (a mapping that is one
        // expression), so a string is looked at once for each place and text.
        let mut seen: HashSet<(Pos, String)> = HashSet::new();
        walk_workflow_strings(n, &mut |s| {
            if !s.value.contains("${{") || !seen.insert((s.pos, s.value.clone())) {
                return;
            }
            for sp in scan_exprs(s) {
                check_expr(base, &sp.node, &events, &list, &|t| sp.tok_pos(src, s, t));
            }
        });
        // the conditions which are not wrapped
        let mut cond = |s: Option<&Str>| {
            // A condition may have spaces around it, or be a block scalar: the lexer skips them, and the offsets of
            // the tokens are the offsets of the value
            let Some(s) = s else { return };
            if s.value.contains("${{") || s.value.trim_matches(go_space).is_empty() {
                return;
            }
            if let Ok(e) = cond_expr(s) {
                check_expr(base, &e, &events, &list, &|t| {
                    let (line, col) = value_position(src, s, t.offset);
                    Pos::new(line, col)
                });
            }
        };
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            cond(j.if_.as_ref());
            if let Some(sn) = &j.snapshot {
                cond(sn.if_.as_ref());
            }
            walk_steps(j.steps.as_deref().unwrap_or_default(), &mut |s| cond(s.if_.as_ref()));
        }
        Ok(())
    }
}

impl Rule for RuleEventNameNeverReceived {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| vec![Box::new(RuleEventNameNeverReceived::new(Some(env.src)))],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{lines, lint, rule_config, with_id};

    fn found(src: &str) -> Vec<usize> {
        lines(&lint(&[&FACTORY], Some(rule_config(&[ID])), src), ID)
    }

    fn wf(on: &str, rest: &str) -> String {
        format!("on: {on}\njobs:\n  a:\n    runs-on: ubuntu-latest\n{rest}")
    }

    fn steps(cond: &str) -> String {
        format!("    steps:\n      - run: echo\n        if: {cond}\n")
    }

    #[test]
    fn event_name_never_received() {
        let tests: Vec<(&str, String, Vec<usize>)> = vec![
            // never true
            ("step condition", wf("push", &steps("github.event_name == 'pull_request'")), vec![7]),
            ("wrapped in an expression", wf("push", &steps("${{ github.event_name == 'pull_request' }}")), vec![7]),
            ("job condition", wf("push", "    if: github.event_name == 'release'\n    steps:\n      - run: echo\n"), vec![5]),
            ("the string on the left", wf("push", &steps("${{ 'schedule' == github.event_name }}")), vec![7]),
            ("another case", wf("push", &steps("github.event_name == 'Pull_Request'")), vec![7]),
            ("a list of events", wf("[push, workflow_dispatch]", &steps("github.event_name == 'schedule'")), vec![7]),
            (
                "a map of events",
                wf("\n  push:\n    branches: [main]\n  pull_request:", &steps("github.event_name == 'issues'")),
                vec![10],
            ),
            (
                "one branch of an or",
                wf("push", &steps("github.event_name == 'push' || github.event_name == 'pull_request'")),
                vec![7],
            ),
            ("in an and", wf("push", &steps("github.ref == 'x' && github.event_name == 'release'")), vec![7]),
            (
                "in an env value",
                wf("push", "    env:\n      PR: ${{ github.event_name == 'pull_request' }}\n    steps:\n      - run: echo\n"),
                vec![6],
            ),
            (
                "in a run script",
                wf("push", "    steps:\n      - run: echo ${{ github.event_name == 'pull_request' }}\n"),
                vec![6],
            ),
            ("bracket access", wf("push", &steps("github['event_name'] == 'release'")), vec![7]),
            (
                "two events at once",
                wf("[push, pull_request]", &steps("github.event_name == 'push' && github.event_name == 'pull_request'")),
                vec![7],
            ),
            (
                "two events at once in a longer and",
                wf(
                    "[push, pull_request]",
                    &steps("github.ref && github.event_name == 'push' && github.run_id && github.event_name == 'pull_request'"),
                ),
                vec![7],
            ),
            (
                "in a matrix include",
                wf(
                    "push",
                    "    strategy:\n      matrix:\n        x:\n          - ${{ github.event_name == 'release' }}\n    steps:\n      - run: echo\n",
                ),
                vec![8],
            ),
            // conditions with spaces around them, or in a block
            (
                "a condition in a literal block",
                wf("push", "    steps:\n      - run: echo\n        if: |\n          github.event_name == 'release'\n"),
                vec![8],
            ),
            (
                "a condition in a folded block",
                wf(
                    "push",
                    "    steps:\n      - run: echo\n        if: >-\n          github.ref == 'x' &&\n          github.event_name == 'release'\n",
                ),
                vec![9],
            ),
            (
                "a condition in quotes with spaces",
                wf("push", "    steps:\n      - run: echo\n        if: \"  github.event_name == 'release'  \"\n"),
                vec![7],
            ),
            (
                "a job condition in a block",
                wf("push", "    if: |\n      github.event_name == 'release'\n    steps:\n      - run: echo\n"),
                vec![6],
            ),
            // possible
            ("the event", wf("push", &steps("github.event_name == 'push'")), vec![]),
            ("one of the events", wf("[push, pull_request]", &steps("github.event_name == 'pull_request'")), vec![]),
            ("the case of the name", wf("push", &steps("github.event_name == 'PUSH'")), vec![]),
            (
                "or of events",
                wf("[push, pull_request]", &steps("github.event_name == 'push' || github.event_name == 'pull_request'")),
                vec![],
            ),
            (
                "the same event twice",
                wf("push", &steps("github.event_name == 'push' && github.event_name == 'push'")),
                vec![],
            ),
            ("not equal", wf("push", &steps("github.event_name != 'pull_request'")), vec![]),
            (
                "schedule",
                wf("\n  schedule:\n    - cron: '0 0 * * *'", &steps("github.event_name == 'schedule'")),
                vec![],
            ),
            ("workflow_dispatch", wf("workflow_dispatch", &steps("github.event_name == 'workflow_dispatch'")), vec![]),
            (
                "repository_dispatch",
                wf("repository_dispatch", &steps("github.event_name == 'repository_dispatch'")),
                vec![],
            ),
            ("not an event name", wf("push", &steps("github.ref == 'refs/heads/main'")), vec![]),
            ("a variable", wf("push", &steps("github.event_name == matrix.event")), vec![]),
            (
                "two events on or branches",
                wf(
                    "[push, pull_request]",
                    &steps("(github.event_name == 'push' && github.ref == 'x') || github.event_name == 'pull_request'"),
                ),
                vec![],
            ),
            // workflows which are not looked at
            ("workflow_call", wf("[push, workflow_call]", &steps("github.event_name == 'pull_request'")), vec![]),
            (
                "only workflow_call",
                "on:\n  workflow_call:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: github.event_name == 'pull_request'\n".to_string(),
                vec![],
            ),
        ];
        for (what, src, want) in tests {
            assert_eq!(found(&src), want, "{what}");
        }
    }

    #[test]
    fn message() {
        let src = "on: [push, workflow_dispatch]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: ${{ github.ref != 'é' && github.event_name == 'pull_request' }}\n";
        let errs = with_id(lint(&[&FACTORY], Some(rule_config(&[ID])), src), ID);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!((errs[0].line, errs[0].column), (7, 38));
        assert_eq!(
            errs[0].message,
            "\"github.event_name == 'pull_request'\" is always false: this workflow is never run by the event \"pull_request\", it runs on push, workflow_dispatch"
        );
    }

    #[test]
    fn no_duplicates() {
        let cond = "${{ github.event_name == 'release' && 'a' || 'b' }}";
        let src = format!(
            "on: push\nconcurrency: {cond}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container: {cond}\n    strategy: {cond}\n    steps:\n      - run: echo\n"
        );
        let (w, _) = jactionlint_workflow::parse(&src);
        let mut rule = RuleEventNameNeverReceived::new(Some(src.as_bytes()));
        rule.visit_workflow_pre(&w.unwrap()).unwrap();
        let mut seen: Vec<String> =
            rule.base.errs().iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
        let n = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(n, 3);
    }
}
