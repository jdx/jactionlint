//! The port of rule_id.go: the naming convention of job and step IDs, and duplicate step IDs.

use std::collections::HashMap;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Job, Pos, Step, Str};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `jobIDPattern`: `^[a-zA-Z_][a-zA-Z0-9_-]*$`.
fn is_valid_id(s: &str) -> bool {
    let mut b = s.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// `RuleID`: checks the IDs of jobs and steps.
pub struct RuleId {
    base: RuleBase,
    /// The step IDs of the current job in lower case, with where they are.
    seen: HashMap<String, Pos>,
}

impl RuleId {
    pub fn new() -> RuleId {
        RuleId {
            base: RuleBase::new("id", "Checks for duplication and naming convention of job/step IDs"),
            seen: HashMap::new(),
        }
    }

    fn validate_convention(&mut self, id: &Str, what: &str) {
        if id.value.is_empty() || id.contains_expression() || is_valid_id(&id.value) {
            return;
        }
        self.base.report_id(
            "invalid-id",
            id.pos,
            format!(
                "invalid {what} ID {}. {what} ID must start with a letter or _ and contain only alphanumeric characters, -, or _",
                go_quote(&id.value)
            ),
        );
    }
}

impl Default for RuleId {
    fn default() -> RuleId {
        RuleId::new()
    }
}

impl Pass for RuleId {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.seen.clear();
        self.validate_convention(&n.id, "job");
        for j in n.needs.iter().flatten() {
            self.validate_convention(j, "job");
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.seen.clear();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(sid) = &n.id else { return Ok(()) };
        self.validate_convention(sid, "step");

        let id = go_to_lower(&sid.value);
        if let Some(prev) = self.seen.get(&id) {
            let msg = format!(
                "step ID {} duplicates. previously defined at {prev}. step ID must be unique within a job. note that step ID is case insensitive",
                go_quote(&sid.value)
            );
            self.base.report_id("duplicate-step-id", sid.pos, msg);
            return Ok(());
        }
        self.seen.insert(id, sid.pos);
        Ok(())
    }
}

impl Rule for RuleId {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "id",
    ids: &["duplicate-step-id", "invalid-id"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleId::new())],
};

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &str) -> Step {
        let mut s = Step::default();
        s.id = Some(str(id));
        s
    }

    fn str(v: &str) -> Str {
        Str { value: v.to_string(), ..Default::default() }
    }

    fn run(job: &Job) -> Vec<String> {
        let mut r = RuleId::new();
        r.visit_job_pre(job).unwrap();
        for s in job.steps.iter().flatten() {
            r.visit_step(s).unwrap();
        }
        r.base.take_errs().into_iter().map(|e| e.message).collect()
    }

    #[test]
    fn check_invalid_job_names() {
        for input in ["-foo", "v1.2.3", "hello!", "じょぶ", "12345"] {
            let cases = [
                (Job { id: str(input), ..Default::default() }, "invalid job ID"),
                (Job { id: str("test"), needs: Some(vec![str(input)]), ..Default::default() }, "invalid job ID"),
                (Job { steps: Some(vec![step(input)]), ..Default::default() }, "invalid step ID"),
            ];
            for (job, expected) in cases {
                let errs = run(&job);
                assert_eq!(errs.len(), 1, "{input:?}: {errs:?}");
                assert!(errs[0].contains(expected), "{:?} should contain {expected:?}", errs[0]);
            }
        }
    }

    #[test]
    fn check_valid_job_names() {
        for input in [
            "foo-bar",
            "foo_bar",
            "foo--bar",
            "foo__bar",
            "_FOO123-",
            "abcdefhijklmnopqrstuvwxyzABCDEFHIJKLMNOPQRSTUVWXYZ",
            "_____",
            "_-_-_",
        ] {
            let job = Job {
                id: str(input),
                needs: Some(vec![str(input)]),
                steps: Some(vec![step(input)]),
                ..Default::default()
            };
            assert_eq!(run(&job), Vec::<String>::new(), "{input:?}");
        }
    }
}
