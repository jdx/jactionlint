//! The port of rule_continue_on_error.go: jobs (and, with the option "steps", steps) with `continue-on-error: true`,
//! which let the workflow pass when they fail.

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Bool, Job, Step};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

const ID: &str = "continue-on-error";

/// `RuleContinueOnError`.
pub struct RuleContinueOnError {
    base: RuleBase,
}

impl RuleContinueOnError {
    pub fn new() -> RuleContinueOnError {
        RuleContinueOnError { base: RuleBase::new(ID, "Checks for jobs whose failure does not fail the workflow") }
    }

    fn with_config<T>(&self, f: impl FnOnce(&Config) -> T) -> T {
        match self.base.config() {
            Some(c) => f(c),
            None => f(&Config::default()),
        }
    }

    /// Whether the value is the literal `true` and the rule is on. An expression is the usual way to allow the
    /// failures of some matrix entries, so only the literal is reported.
    fn reported(&self, c: Option<&Bool>) -> bool {
        c.is_some_and(|c| c.expression.is_none() && c.value) && self.with_config(|cfg| cfg.rule_enabled(ID))
    }
}

impl Default for RuleContinueOnError {
    fn default() -> RuleContinueOnError {
        RuleContinueOnError::new()
    }
}

impl Pass for RuleContinueOnError {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.reported(n.continue_on_error.as_ref()) {
            return Ok(());
        }
        let c = n.continue_on_error.as_ref().expect("checked above");
        self.base.report_id(
            ID,
            c.pos,
            format!(
                "\"continue-on-error: true\" makes the workflow pass even when job {} fails, which hides failures. remove it, or limit it to what is allowed to fail, for example with an expression on a matrix entry",
                go_quote(&n.id.value)
            ),
        );
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if !self.reported(n.continue_on_error.as_ref()) {
            return Ok(());
        }
        if !self.with_config(|cfg| cfg.rule_option_bool(ID, "steps").unwrap_or(false)) {
            return Ok(());
        }
        let c = n.continue_on_error.as_ref().expect("checked above");
        let what = match &n.name {
            Some(name) if !name.value.is_empty() => format!("step {}", go_quote(&name.value)),
            _ => "this step".to_string(),
        };
        self.base.report_id(
            ID,
            c.pos,
            format!(
                "\"continue-on-error: true\" makes the job pass even when {what} fails, which hides failures. remove it, or check the outcome of the step in a later step"
            ),
        );
        Ok(())
    }
}

impl Rule for RuleContinueOnError {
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
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleContinueOnError::new())],
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pass::Visitor;

    fn lint(cfg: &str, src: &str) -> Vec<jactionlint_core::Error> {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleContinueOnError::new();
        r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs()
    }

    const PEDANTIC: &str = "profile: pedantic\n";

    #[test]
    fn jobs() {
        for (what, coe, want) in [
            ("literal", "true", true),
            ("false", "false", false),
            ("matrix expression", "${{ matrix.experimental }}", false),
            ("none", "", false),
        ] {
            let mut src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-22.04\n    strategy:\n      matrix:\n        experimental: [true]\n".to_string();
            if !coe.is_empty() {
                src += &format!("    continue-on-error: {coe}\n");
            }
            src += "    steps:\n      - run: echo\n        continue-on-error: true\n";
            let errs = lint(PEDANTIC, &src);
            assert_eq!(errs.len(), usize::from(want), "{what}: {errs:?}");
        }
        // The rule is not in the default profile
        let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-22.04\n    continue-on-error: true\n    steps:\n      - run: echo\n";
        assert!(lint("", src).is_empty());
    }

    #[test]
    fn steps() {
        let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-24.04\n    steps:\n      - name: Lint\n        run: echo\n        continue-on-error: true\n      - run: echo\n        continue-on-error: ${{ matrix.x }}\n      - run: echo\n        continue-on-error: true\n";
        assert!(lint(PEDANTIC, src).is_empty(), "steps are not reported by default");
        let errs = lint(&format!("{PEDANTIC}rules:\n  continue-on-error:\n    steps: true\n"), src);
        let lines: Vec<usize> = errs.iter().map(|e| e.line).collect();
        assert_eq!(lines, [8, 12]);
        assert!(errs[0].message.contains("step \"Lint\""), "{}", errs[0].message);
        assert!(errs[1].message.contains("this step"), "{}", errs[1].message);
    }
}
