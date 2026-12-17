//! The port of rule_excessive_permissions.go: write access of the GITHUB_TOKEN without a narrow need: `write-all`,
//! `read-all`, and write scopes at the workflow level, which every job inherits. With the option
//! "require-workflow-permissions" (on under the pedantic profile when unset) a workflow without a top-level
//! `permissions:` too.

use jactionlint_config::Config;
use jactionlint_config::registry::Profile;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Job, Permissions, Pos, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::permissions::scope_levels;
use crate::rules::unpinned_images::config_or_default;
use crate::support::helpers::first_key_line;
use crate::support::posture::PRIVILEGED_TRIGGERS;

const ID: &str = "excessive-permissions";

/// `scopeWriteImpact`: what `write` on a scope lets the GITHUB_TOKEN do.
fn scope_write_impact(scope: &str) -> &'static str {
    match scope {
        "actions" => "cancel and re-run workflow runs and manage caches and artifacts",
        "artifact-metadata" => "write artifact metadata records",
        "attestations" => "create artifact attestations",
        "checks" => "create and modify check runs",
        "code-quality" => "write code quality results",
        "contents" => "push commits and tags and create or delete releases",
        "copilot-requests" => "make Copilot requests",
        "deployments" => "create and modify deployments",
        "discussions" => "create and modify discussions",
        "drives" => "commit changes to the persistent workspace storage of GitHub Drives",
        "id-token" => "request OIDC tokens to authenticate to cloud providers and package registries",
        "issues" => "create and modify issues and comments",
        "packages" => "publish and delete packages",
        "pages" => "deploy GitHub Pages",
        "pull-requests" => "create and modify pull requests, comments and reviews",
        "repository-projects" => "modify projects",
        "security-events" => "upload and dismiss code scanning alerts",
        "statuses" => "set commit statuses",
        "vulnerability-alerts" => "modify Dependabot alerts",
        _ => "",
    }
}

/// `RuleExcessivePermissions`.
pub struct RuleExcessivePermissions {
    base: RuleBase,
    /// The privileged trigger of the workflow, or "".
    trigger: String,
    /// The workflow has exactly one job.
    single_job: bool,
}

impl Default for RuleExcessivePermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleExcessivePermissions {
    pub fn new() -> RuleExcessivePermissions {
        RuleExcessivePermissions {
            base: RuleBase::new(
                ID,
                "Checks for write permissions of the GITHUB_TOKEN which are broader than needed: \"write-all\" and write scopes at the workflow level",
            ),
            trigger: String::new(),
            single_job: false,
        }
    }

    fn cfg(&self) -> &Config {
        config_or_default(self.base.config())
    }

    /// `requireWorkflowPermissions`: an explicit option decides; unset, the pedantic profile turns it on.
    fn require_workflow_permissions(&self) -> bool {
        let Some(c) = self.base.config() else { return false };
        if let Some(on) = c.rule_option_bool(ID, "require-workflow-permissions") {
            return on;
        }
        c.profile == Some(Profile::Pedantic)
    }

    fn check(&mut self, p: Option<&Permissions>, job: bool) {
        let Some(p) = p else { return };

        if let Some(all) = &p.all {
            let place = if job { "job" } else { "workflow" };
            match all.value.as_str() {
                "write-all" => self.base.report_id(
                    ID,
                    all.pos,
                    format!(
                        "\"write-all\" gives the GITHUB_TOKEN write access to every scope for the whole {place}. list only the scopes which are needed and set the others to \"read\" or \"none\""
                    ),
                ),
                "read-all" => self.base.report_id(
                    ID,
                    all.pos,
                    format!(
                        "\"read-all\" gives the GITHUB_TOKEN read access to every scope for the whole {place}, including ones it never uses. list only the scopes which are needed"
                    ),
                ),
                _ => {}
            }
            return;
        }

        let Some(scopes) = &p.scopes else { return };
        let mut names: Vec<&String> = scopes.keys().collect();
        names.sort();

        for name in names {
            let s = &scopes[name];
            if s.value.value != "write" {
                continue;
            }
            if !scope_levels(name).is_some_and(|l| l.contains(&"write")) {
                continue; // an unknown scope, or a level the scope does not have (models: write): reported by the permissions rule
            }
            let impact = scope_write_impact(name);
            if job {
                continue;
            }
            let grant = go_quote(&format!("{name}: write"));
            if self.single_job {
                // There is only one job, so granting the scope to the job instead changes nothing today. It is still
                // reported, with a message that says why: the scope is set where a job added later inherits it
                // silently. On a privileged trigger the message also says who can start the workflow.
                if !self.trigger.is_empty() {
                    let msg = format!(
                        "{grant} lets the job {impact}, and the workflow runs on {} which people without write access can trigger. check that the job needs it and cannot run untrusted code",
                        go_quote(&self.trigger)
                    );
                    self.base.report_id(ID, s.name.pos, msg);
                    continue;
                }
                let msg = format!(
                    "{grant} is set at the workflow level: it lets the job {impact}, and a job added later inherits it silently. set \"permissions: {{}}\" at the workflow level and grant {grant} on the job"
                );
                self.base.report_id(ID, s.name.pos, msg);
                continue;
            }
            let note = if self.trigger.is_empty() {
                String::new()
            } else {
                format!(
                    ", and the workflow runs on {} which people without write access can trigger",
                    go_quote(&self.trigger)
                )
            };
            let msg = format!(
                "{grant} is granted to every job of the workflow, which lets any of them {impact}{note}. set \"permissions: {{}}\" at the workflow level and grant {grant} only to the job which needs it"
            );
            self.base.report_id(ID, s.name.pos, msg);
        }
    }
}

impl Pass for RuleExcessivePermissions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.trigger.clear();
        self.single_job = n.jobs.as_ref().is_some_and(|j| j.len() == 1);
        if let Some(e) = n.on.iter().flatten().find(|e| PRIVILEGED_TRIGGERS.contains(&e.event_name())) {
            self.trigger = e.event_name().to_string();
        }
        if !self.cfg().rule_enabled(ID) {
            return Ok(());
        }
        let Some(p) = &n.permissions else {
            // A workflow without events or jobs is a syntax error (workflow-syntax) and has no token to restrict
            if n.action.is_none()
                && n.on.as_ref().is_some_and(|o| !o.is_empty())
                && n.jobs.as_ref().is_some_and(|j| !j.is_empty())
                && self.require_workflow_permissions()
            {
                let line = first_key_line(n.source.as_bytes()).unwrap_or(1);
                self.base.report_id(
                    ID,
                    Pos::new(line, 1),
                    "the workflow has no top-level \"permissions:\", so every job without its own gets the default permissions of the repository. set \"permissions: {}\" at the workflow level and grant the scopes to the jobs which need them",
                );
            }
            return Ok(());
        };
        self.check(Some(p), false);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.cfg().rule_enabled(ID) {
            return Ok(());
        }
        self.check(n.permissions.as_ref(), true);
        Ok(())
    }
}

impl Rule for RuleExcessivePermissions {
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
    new: |_env| vec![Box::new(RuleExcessivePermissions::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{config, lines, lint};

    const LICENSE_HEADER: &str = "# Copyright 2026 Example\n#\n# Licensed under the Apache License.\n\n";

    /// `TestExcessivePermissionsWorkflowLevelByProfile`.
    #[test]
    fn workflow_level_by_profile() {
        let src = format!(
            "{LICENSE_HEADER}name: ci\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: read # checkout\n    steps:\n      - run: echo hello\n"
        );
        for (name, cfg, want) in [
            // the line of the first key, not line 1
            ("pedantic profile", "profile: pedantic\n", vec![5]),
            ("default profile", "profile: default\n", vec![]),
            (
                "pedantic profile, option off",
                "profile: pedantic\nrules:\n  excessive-permissions:\n    level: error\n    require-workflow-permissions: false\n",
                vec![],
            ),
            (
                "default profile, option on",
                "profile: default\nrules:\n  excessive-permissions:\n    level: error\n    require-workflow-permissions: true\n",
                vec![5],
            ),
        ] {
            assert_eq!(lines(&lint(&[&FACTORY], Some(config(cfg)), &src), ID), want, "{name}");
        }

        // A workflow without "on:" or without jobs is a syntax error of its own; there is no token to restrict
        for bad in
            ["jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hello\n", "name: x\non: push\n"]
        {
            assert!(lines(&lint(&[&FACTORY], Some(config("profile: pedantic\n")), bad), ID).is_empty(), "{bad}");
        }
        let ok = format!(
            "{LICENSE_HEADER}on: push\npermissions: {{}}\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hello\n"
        );
        assert!(lines(&lint(&[&FACTORY], Some(config("profile: pedantic\n")), &ok), ID).is_empty());
    }

    #[test]
    fn messages() {
        let cfg = || Some(config("rules:\n  excessive-permissions: error\n"));
        let two = "jobs:\n  a:\n    runs-on: x\n    permissions: write-all\n    steps: [{run: echo}]\n  b:\n    runs-on: x\n    steps: [{run: echo}]\n";
        let errs = lint(
            &[&FACTORY],
            cfg(),
            &format!(
                "on: pull_request_target\npermissions:\n  issues: write\n  models: write\n  x: write\n  contents: read\n{two}"
            ),
        );
        let msgs: Vec<&str> = errs.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            msgs,
            [
                "\"issues: write\" is granted to every job of the workflow, which lets any of them create and modify issues and comments, and the workflow runs on \"pull_request_target\" which people without write access can trigger. set \"permissions: {}\" at the workflow level and grant \"issues: write\" only to the job which needs it",
                "\"write-all\" gives the GITHUB_TOKEN write access to every scope for the whole job. list only the scopes which are needed and set the others to \"read\" or \"none\"",
            ]
        );
        let one = "jobs:\n  a:\n    runs-on: x\n    steps: [{run: echo}]\n";
        let errs = lint(&[&FACTORY], cfg(), &format!("on: push\npermissions:\n  pages: write\n{one}"));
        assert_eq!(
            errs[0].message,
            "\"pages: write\" is set at the workflow level: it lets the job deploy GitHub Pages, and a job added later inherits it silently. set \"permissions: {}\" at the workflow level and grant \"pages: write\" on the job"
        );
        let errs = lint(&[&FACTORY], cfg(), &format!("on: workflow_run\npermissions: read-all\n{one}"));
        assert_eq!(
            errs[0].message,
            "\"read-all\" gives the GITHUB_TOKEN read access to every scope for the whole workflow, including ones it never uses. list only the scopes which are needed"
        );
    }
}
