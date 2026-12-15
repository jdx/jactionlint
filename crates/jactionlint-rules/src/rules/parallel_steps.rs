//! The port of rule_parallel_steps.go: the references of `wait` and `cancel` steps to background steps, the steps
//! which a `parallel` group cannot contain, and the reads of background steps before a wait covers them.
//! <https://github.blog/changelog/2026-06-25-actions-steps-can-now-be-run-in-parallel/>

use std::collections::HashSet;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{Exec, Job, Step, Str};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::sites::{ExprOccurrence, scan_expressions};

/// `RuleParallelSteps`. A `wait` or `cancel` step must refer to the ID of a preceding background step, and a
/// `parallel` group may only contain `run` and `uses` steps (`background: true` is redundant there but accepted by
/// GitHub, so it is not reported).
pub struct RuleParallelSteps {
    base: RuleBase,
    /// The IDs (lower-cased) of the `background: true` steps seen so far in the job, nested steps included.
    background: HashSet<String>,
    /// The steps which are direct children of a `parallel` group, by address. Their references are not checked: the
    /// error that they are not allowed there stands on its own.
    in_parallel: HashSet<usize>,
    /// The IDs (lower-cased) of the literal `background: true` steps which no `wait` or `wait-all` step covered yet.
    pending: HashSet<String>,
}

impl RuleParallelSteps {
    pub fn new() -> RuleParallelSteps {
        RuleParallelSteps {
            base: RuleBase::new(
                "parallel-steps",
                "Checks \"wait\"/\"cancel\" references to background steps and steps forbidden inside a \"parallel\" group",
            ),
            background: HashSet::new(),
            in_parallel: HashSet::new(),
            pending: HashSet::new(),
        }
    }

    /// `checkPendingReads`: the expressions of the step which read the outputs, the outcome or the conclusion of a
    /// background step before a `wait` or `wait-all` step covers it. They evaluate to an empty string.
    fn check_pending_reads(&mut self, n: &Step) {
        if self.pending.is_empty() {
            return;
        }
        let pending = &self.pending;
        let base = &mut self.base;
        let mut check = |s: Option<&Str>, cond: bool| {
            let Some(s) = s else { return };
            scan_expressions(s, cond, &mut |o: &ExprOccurrence<'_>| {
                visit_expr_node(&o.root, |node, _, entering| {
                    if entering {
                        return;
                    }
                    let (recv, id) = match node {
                        ExprNode::ObjectDeref { receiver, property } => (receiver.as_ref(), property.clone()),
                        // steps['my-step'] is the only way to read a step ID with a hyphen
                        ExprNode::IndexAccess { operand, index } => match index.as_ref() {
                            ExprNode::String { value, .. } => (operand.as_ref(), go_to_lower(value)),
                            _ => return,
                        },
                        _ => return,
                    };
                    if !matches!(recv, ExprNode::Variable { name, .. } if name == "steps") {
                        return;
                    }
                    if pending.contains(&id) {
                        base.report_id(
                            "background-step-not-waited",
                            o.pos_of(node),
                            format!(
                                "outputs and results of the background step {} are not available until a \"wait\" or \"wait-all\" step covers it, so this evaluates to an empty string",
                                go_quote(&id)
                            ),
                        );
                    }
                });
            });
        };
        check(n.if_.as_ref(), true);
        check(n.name.as_ref(), false);
        if let Some(env) = &n.env {
            check(env.expression.as_ref(), false);
            for v in env.vars.iter().flat_map(|m| m.values()) {
                check(Some(&v.value), false);
            }
            for v in &env.inserts {
                check(Some(v), false);
            }
        }
        if let Some(c) = &n.continue_on_error {
            check(c.expression.as_ref(), false);
        }
        if let Some(t) = &n.timeout_minutes {
            check(t.expression.as_ref(), false);
        }
        if let Some(b) = &n.background {
            check(b.expression.as_ref(), false);
        }
        match &n.exec {
            Some(Exec::Run(e)) => {
                check(e.run.as_ref(), false);
                check(e.shell.as_ref(), false);
                check(e.working_directory.as_ref(), false);
            }
            Some(Exec::Action(e)) => {
                check(e.uses.as_ref(), false);
                check(e.entrypoint.as_ref(), false);
                check(e.args.as_ref(), false);
                check(e.inputs_expression.as_ref(), false);
                for v in &e.input_inserts {
                    check(Some(v), false);
                }
                for i in e.inputs.iter().flat_map(|m| m.values()) {
                    check(Some(&i.value), false);
                }
            }
            _ => {}
        }
    }

    /// `checkParallelChildren`: only `run` and `uses` steps are allowed in a `parallel` group.
    fn check_parallel_children(&mut self, steps: &[Step]) {
        for s in steps {
            self.in_parallel.insert(s as *const Step as usize);
            match &s.exec {
                Some(Exec::Wait(e)) => {
                    let kind = if e.all { "wait-all" } else { "wait" };
                    self.base.report_id(
                        "invalid-parallel-step",
                        s.pos,
                        format!("{} step is not allowed inside a \"parallel\" group", go_quote(kind)),
                    );
                }
                Some(Exec::Cancel(_)) => self.base.report_id(
                    "invalid-parallel-step",
                    s.pos,
                    "\"cancel\" step is not allowed inside a \"parallel\" group",
                ),
                Some(Exec::Parallel(_)) => self.base.report_id(
                    "invalid-parallel-step",
                    s.pos,
                    "\"parallel\" step cannot be nested in another \"parallel\" step",
                ),
                _ => {}
            }
        }
    }

    fn check_ref(&mut self, r: Option<&Str>) {
        let Some(r) = r else { return };
        if r.value.is_empty() || r.contains_expression() {
            // Empty values come from an error of the parser; the IDs of expressions are not known statically
            return;
        }
        if !self.background.contains(&go_to_lower(&r.value)) {
            self.base.report_id(
                "invalid-parallel-step",
                r.pos,
                format!(
                    "{} is not the ID of a preceding background step. \"wait\" and \"cancel\" steps can only refer to an earlier step that has \"background: true\"",
                    go_quote(&r.value)
                ),
            );
        }
    }
}

/// `isBackgroundStep`: the step runs, or may run, in the background. An expression may be true.
fn is_background_step(s: &Step) -> bool {
    s.background.as_ref().is_some_and(|b| b.expression.is_some() || b.value)
}

impl Default for RuleParallelSteps {
    fn default() -> RuleParallelSteps {
        RuleParallelSteps::new()
    }
}

impl Pass for RuleParallelSteps {
    fn visit_job_pre(&mut self, _n: &Job) -> VisitResult {
        self.background.clear();
        self.in_parallel.clear();
        self.pending.clear();
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.background.clear();
        self.in_parallel.clear();
        self.pending.clear();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let inside_parallel = self.in_parallel.contains(&(n as *const Step as usize));
        self.check_pending_reads(n);
        match &n.exec {
            Some(Exec::Wait(e)) => {
                if !inside_parallel {
                    for name in e.names.iter().flatten() {
                        self.check_ref(Some(name));
                    }
                }
                if e.all {
                    self.pending.clear();
                }
                for name in e.names.iter().flatten() {
                    self.pending.remove(&go_to_lower(&name.value));
                }
            }
            Some(Exec::Cancel(e)) => {
                if !inside_parallel {
                    self.check_ref(e.name.as_ref());
                }
            }
            Some(Exec::Parallel(e)) => self.check_parallel_children(e.steps.as_deref().unwrap_or_default()),
            _ => {}
        }

        if let Some(id) = &n.id
            && !id.contains_expression()
            && is_background_step(n)
        {
            self.background.insert(go_to_lower(&id.value));
            if n.background.as_ref().is_some_and(|b| b.expression.is_none()) {
                self.pending.insert(go_to_lower(&id.value));
            }
        }
        Ok(())
    }
}

impl Rule for RuleParallelSteps {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "parallel-steps",
    ids: &["invalid-parallel-step", "background-step-not-waited"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleParallelSteps::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::Visitor;

    fn lint(steps: &str) -> Vec<String> {
        let src = format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n{steps}");
        let (w, errs) = jactionlint_workflow::parse(&src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleParallelSteps::new();
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs().iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
    }

    #[test]
    fn references() {
        let errs = lint(
            "      - id: bg\n        run: sleep 1\n        background: true\n      - wait: [bg, nope]\n      - cancel: Bg\n",
        );
        assert_eq!(
            errs,
            [
                "9:20: \"nope\" is not the ID of a preceding background step. \"wait\" and \"cancel\" steps can only refer to an earlier step that has \"background: true\" [invalid-parallel-step]"
            ]
        );
    }

    #[test]
    fn steps_in_a_parallel_group() {
        let errs =
            lint("      - parallel:\n          - run: echo\n          - wait-all: true\n          - cancel: x\n");
        assert_eq!(
            errs,
            [
                "8:13: \"wait-all\" step is not allowed inside a \"parallel\" group [invalid-parallel-step]",
                "9:13: \"cancel\" step is not allowed inside a \"parallel\" group [invalid-parallel-step]",
            ]
        );
    }

    #[test]
    fn reads_before_a_wait() {
        let errs = lint(
            "      - id: bg\n        run: echo\n        background: true\n      - run: echo ${{ steps.bg.outputs.x }}\n      - wait: [bg]\n      - run: echo ${{ steps.bg.outputs.x }}\n",
        );
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].starts_with("9:23: outputs and results of the background step \"bg\""), "{errs:?}");
    }
}
