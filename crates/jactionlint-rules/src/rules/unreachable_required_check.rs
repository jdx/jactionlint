//! The port of rule_unreachable_required_check.go: the trigger filters of a workflow which keep GitHub from starting
//! the job that reports a check declared in "required-checks", so that the check stays pending (see
//! [`required_checks`](crate::rules::required_checks)). A declared name that no job reports is a problem of the
//! declaration: the linter reports it in the config file at the end of the run (`finishRequiredChecksRun`, in
//! `jactionlint::linter`).

use std::sync::Arc;

use jactionlint_config::gopath;
use jactionlint_config::required::RequiredCheck;
use jactionlint_workflow::ast::Workflow;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::required_checks::{CheckWorkflowFiles, analyze_required_check, with_linted};

/// The ID of the rule.
pub const ID: &str = "unreachable-required-check";

/// `RuleUnreachableRequiredCheck`.
pub struct RuleUnreachableRequiredCheck {
    base: RuleBase,
    checks: Vec<RequiredCheck>,
    workflows: Arc<CheckWorkflowFiles>,
    /// The linted workflow, relative to the root of the repository.
    rel: String,
    root: String,
}

impl Pass for RuleUnreachableRequiredCheck {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let ws = with_linted(&self.workflows, [(self.rel.clone(), n)]);
        for rc in &self.checks {
            for p in analyze_required_check(&ws, rc, &declared_at(&self.root, rc)).problems {
                if p.file == self.rel {
                    self.base.report_id(ID, p.pos, p.msg);
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleUnreachableRequiredCheck {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `declaredAt`: where the declaration is, relative to the root of the repository when it is inside.
pub fn declared_at(root: &str, rc: &RequiredCheck) -> String {
    let mut p = rc.path.clone();
    if p.is_empty() {
        return "\"required-checks\"".to_string(); // the config was not read from a file, so its lines mean nothing to the reader
    }
    if let Some(r) = gopath::rel_slash(root, &p)
        && !r.starts_with("..")
    {
        p = r;
    }
    format!("{p}:{}", rc.line)
}

/// `checkWorkflowRel`: the path of a workflow file relative to the root of the repository, or `None` when GitHub
/// does not run the file as a workflow (it is not directly in .github/workflows).
pub fn check_workflow_rel(root: &str, abs: &str) -> Option<String> {
    let rel = gopath::rel_slash(root, abs)?;
    let name = rel.strip_prefix(".github/workflows/")?;
    if name.contains('/') || !name.ends_with(".yml") && !name.ends_with(".yaml") {
        return None;
    }
    Some(rel)
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        let Some(cfg) = env.config.clone() else { return Vec::new() };
        if cfg.required_checks.is_empty() || !cfg.rule_enabled(ID) {
            return Vec::new();
        }
        let (Some(root), Some(workflows)) = (env.project_root, env.check_workflows.clone()) else {
            env.skip("the workflow does not belong to a project, so the other workflows are not known");
            return Vec::new();
        };
        if env.check_rel.is_empty() {
            return Vec::new(); // not a workflow GitHub runs
        }
        vec![Box::new(RuleUnreachableRequiredCheck {
            base: RuleBase::new(
                ID,
                "Checks that the checks listed in required-checks are reported for every change they are required for",
            ),
            checks: cfg.required_checks.clone(),
            workflows,
            rel: env.check_rel.clone(),
            root: root.to_string(),
        })]
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_rel() {
        assert_eq!(
            check_workflow_rel("/r", "/r/.github/workflows/ci.yaml").as_deref(),
            Some(".github/workflows/ci.yaml")
        );
        assert_eq!(
            check_workflow_rel("/r", "/r/.github/workflows/ci.yml").as_deref(),
            Some(".github/workflows/ci.yml")
        );
        assert_eq!(check_workflow_rel("/r", "/r/.github/workflows/ci.yaml.bak"), None);
        assert_eq!(check_workflow_rel("/r", "/r/.github/workflows/sub/ci.yaml"), None);
        assert_eq!(check_workflow_rel("/r", "/r/ci.yaml"), None);
        // on Windows Rel gives `\`, and the result is still the `/` path GitHub matches
        if cfg!(windows) {
            assert_eq!(
                check_workflow_rel(r"C:\r", r"C:\r\.github\workflows\ci.yaml").as_deref(),
                Some(".github/workflows/ci.yaml")
            );
            assert_eq!(check_workflow_rel(r"C:\r", r"C:\r\.github\workflows\sub\ci.yaml"), None);
            let rc = RequiredCheck { path: r"C:\r\.github\jactionlint.yaml".into(), line: 3, ..Default::default() };
            assert_eq!(declared_at(r"C:\r", &rc), ".github/jactionlint.yaml:3");
        }
    }

    #[test]
    fn declared_where() {
        let rc = RequiredCheck {
            name: "x".into(),
            path: "/r/.github/jactionlint.yaml".into(),
            line: 3,
            ..Default::default()
        };
        assert_eq!(declared_at("/r", &rc), ".github/jactionlint.yaml:3");
        assert_eq!(declared_at("/other", &rc), "/r/.github/jactionlint.yaml:3");
        let rc = RequiredCheck { name: "x".into(), ..Default::default() };
        assert_eq!(declared_at("/r", &rc), "\"required-checks\"");
    }
}
