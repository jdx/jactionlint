//! The port of rule_require_permissions.go: a job which runs with the default permissions of the repository because
//! neither it nor its workflow sets `permissions:`.
//!
//! A workflow which runs only on workflow_call is not checked: its callers decide what the token can do. The fix of
//! v2 (`fixMissingPermissionsWhy`, which writes the `permissions:` of the workflow) waits for step 11, so a finding
//! has neither the fix nor the reason v2 gives for not having one.

use jactionlint_workflow::ast::{Job, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;

const ID: &str = "missing-permissions";

/// `RuleRequirePermissions`.
pub struct RuleRequirePermissions {
    base: RuleBase,
    workflow_has_permissions: bool,
    /// workflow_call is the only event of the workflow.
    reusable_only: bool,
    /// The workflow has workflow_call and another event.
    also_reusable: bool,
}

impl Default for RuleRequirePermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleRequirePermissions {
    pub fn new() -> RuleRequirePermissions {
        RuleRequirePermissions {
            base: RuleBase::new(
                "require-permissions",
                "Checks that \"permissions:\" is explicitly set at workflow-level or job-level. This rule is opt-in and enabled by \"require-permissions\" in the config",
            ),
            workflow_has_permissions: false,
            reusable_only: false,
            also_reusable: false,
        }
    }

    fn enabled(&self) -> bool {
        config_or_default(self.base.config()).rule_enabled(ID)
    }
}

impl Pass for RuleRequirePermissions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.workflow_has_permissions = n.permissions.is_some();
        self.reusable_only = false;
        self.also_reusable = false;
        if n.find_workflow_call_event().is_some() {
            self.reusable_only = n.on.as_ref().is_some_and(|on| on.len() == 1);
            self.also_reusable = !self.reusable_only;
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.enabled() || self.reusable_only || self.workflow_has_permissions || n.permissions.is_some() {
            return Ok(());
        }
        let mut msg = "neither the workflow nor this job sets \"permissions:\" so the GITHUB_TOKEN gets the default permissions of the repository. set \"permissions:\" at workflow-level or job-level (use \"permissions: {}\" for no permissions) because the \"missing-permissions\" rule is enabled".to_string();
        if self.also_reusable {
            msg.push_str(". this workflow is also called as a reusable workflow (workflow_call), so the permissions you set must not be more than its callers grant. the fix is unsafe because the callers are not known here");
        }
        self.base.report_id(ID, n.pos, msg);
        Ok(())
    }
}

impl Rule for RuleRequirePermissions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "require-permissions",
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleRequirePermissions::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{config, lint};

    /// `TestRequirePermissionsOptIn`.
    #[test]
    fn opt_in() {
        const JOB: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let cases: Vec<(&str, String, usize)> = vec![
            ("none", format!("on: push\njobs:\n  a:\n{JOB}"), 1),
            ("workflow level", format!("on: push\npermissions:\n  contents: read\njobs:\n  a:\n{JOB}"), 0),
            ("workflow level all", format!("on: push\npermissions: read-all\njobs:\n  a:\n{JOB}"), 0),
            ("workflow level empty", format!("on: push\npermissions: {{}}\njobs:\n  a:\n{JOB}"), 0),
            ("job level", format!("on: push\njobs:\n  a:\n    permissions: {{}}\n{JOB}"), 0),
            ("one of two jobs", format!("on: push\njobs:\n  a:\n    permissions: {{}}\n{JOB}  b:\n{JOB}"), 1),
            ("two jobs none", format!("on: push\njobs:\n  a:\n{JOB}  b:\n{JOB}"), 2),
            ("workflow call", "on: push\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yml@v1\n".into(), 1),
            (
                "workflow call with permissions",
                "on: push\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yml@v1\n    permissions:\n      contents: read\n"
                    .into(),
                0,
            ),
            ("workflow_call only", format!("on:\n  workflow_call:\njobs:\n  a:\n{JOB}"), 0),
            ("workflow_call only string form", format!("on: workflow_call\njobs:\n  a:\n{JOB}"), 0),
            (
                "workflow_call only calling reusable",
                "on:\n  workflow_call:\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yml@v1\n".into(),
                0,
            ),
            ("workflow_call and push", format!("on:\n  workflow_call:\n  push:\njobs:\n  a:\n{JOB}"), 1),
            (
                "workflow_call and push with permissions",
                format!("on:\n  workflow_call:\n  push:\npermissions: {{}}\njobs:\n  a:\n{JOB}"),
                0,
            ),
            (
                "workflow call covered at workflow level",
                "on: push\npermissions: {}\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yml@v1\n".into(),
                0,
            ),
        ];
        for (what, src, want) in cases {
            for enabled in [false, true] {
                let level = if enabled { "error" } else { "off" };
                let cfg = config(&format!("rules:\n  missing-permissions: {level}\n"));
                let got = lint(&[&FACTORY], Some(cfg), &src).len();
                assert_eq!(got, if enabled { want } else { 0 }, "{what} (enabled={enabled})");
            }
        }
    }

    /// `TestRequirePermissionsReusableMessage`, without the fix (step 11).
    #[test]
    fn reusable_message() {
        const JOB: &str = "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let cfg = || Some(config("rules:\n  missing-permissions: error\n"));
        assert!(lint(&[&FACTORY], cfg(), &format!("on:\n  workflow_call:\n{JOB}")).is_empty());
        let errs = lint(&[&FACTORY], cfg(), &format!("on:\n  workflow_call:\n  push:\n{JOB}"));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("fix is unsafe") && errs[0].message.contains("workflow_call"));
        let errs = lint(&[&FACTORY], cfg(), &format!("on: push\n{JOB}"));
        assert_eq!(errs.len(), 1);
        assert!(!errs[0].message.contains("workflow_call"));
    }
}
