//! The port of rule_unused_needs.go: entries of `needs` that do nothing: the job never reads the outputs or the
//! result of the needed job and another needed job already depends on it, so the entry changes neither the order nor
//! whether the job runs.
//!
//! An entry that is only there for the order is not reported, because the rule cannot tell it from an entry that was
//! forgotten.

use std::collections::{HashMap, HashSet};

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Job, Workflow};

use super::triggers_util::rule_enabled;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::refs::{calls_status_function, condition_exprs, job_refs};

const ID: &str = "unused-needs";

/// What the rule keeps of a job of the workflow: its needs (lower case) and whether it runs only after its needs
/// succeeded (its condition parses and calls no status check function).
struct JobInfo {
    needs: Vec<String>,
    needs_success: bool,
}

/// `RuleUnusedNeeds`.
pub struct RuleUnusedNeeds {
    base: RuleBase,
    jobs: HashMap<String, JobInfo>,
}

impl RuleUnusedNeeds {
    pub fn new() -> RuleUnusedNeeds {
        RuleUnusedNeeds {
            base: RuleBase::new(ID, "Checks for needs entries that are neither read nor needed for the order of jobs"),
            jobs: HashMap::new(),
        }
    }

    /// `impliesSuccess`: the job `b` only runs after the job `a` succeeded: `a` is a need of `b`, directly or through
    /// jobs that run only after their needs succeeded.
    fn implies_success(&self, b: &str, a: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(b.to_string()) {
            return false;
        }
        let Some(j) = self.jobs.get(b) else { return false };
        if !j.needs_success {
            return false; // the job runs even if its needs failed
        }
        j.needs.iter().any(|id| id == a || self.implies_success(id, a, seen))
    }
}

impl Default for RuleUnusedNeeds {
    fn default() -> RuleUnusedNeeds {
        RuleUnusedNeeds::new()
    }
}

impl Pass for RuleUnusedNeeds {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.jobs = n
            .jobs
            .iter()
            .flat_map(|m| m.iter())
            .map(|(id, j)| {
                let (cond, ok) = condition_exprs(j.if_.as_ref());
                let info = JobInfo {
                    needs: j.needs.iter().flatten().map(|n| go_to_lower(&n.value)).collect(),
                    needs_success: ok && !calls_status_function(&cond, false),
                };
                (id.clone(), info)
            })
            .collect();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let needs = n.needs.as_deref().unwrap_or_default();
        if needs.len() < 2 || !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        let rs = job_refs(n);
        if rs.unknown {
            return Ok(());
        }
        for need in needs {
            let a = go_to_lower(&need.value);
            if a.is_empty() || rs.reads(&["needs", &a]) {
                continue;
            }
            for other in needs {
                let b = go_to_lower(&other.value);
                if b == a || b.is_empty() {
                    continue;
                }
                if self.implies_success(&b, &a, &mut HashSet::new()) {
                    self.base.report_id(
                        ID,
                        need.pos,
                        format!(
                            "job {} needs {} but never reads its outputs or result, and it already needs {} which waits for {}. this entry changes nothing and can be removed",
                            go_quote(&n.id.value),
                            go_quote(&need.value),
                            go_quote(&other.value),
                            go_quote(&need.value),
                        ),
                    );
                    break;
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleUnusedNeeds {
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
    new: |_env| vec![Box::new(RuleUnusedNeeds::new())],
};

#[cfg(test)]
mod tests;
