//! The port of rule_workflow_call.go: the calls of reusable workflows at `jobs.<job_id>.uses`. The inputs, secrets and
//! permissions of a call of a local workflow are checked against the workflow, a call of a workflow of another
//! repository against the pinning policy of unpinned-uses and, with --online, against the workflow read from GitHub.

use std::collections::BTreeMap;
use std::sync::Arc;

use jactionlint_core::gofmt::{go_quote, sorted_quotes};
use jactionlint_github::OnlineSession;
use jactionlint_workflow::ast::{Job, Permissions, Pos, Workflow, WorkflowCall};
use jactionlint_workflow::uses::{UsesRef, canon_local_uses_spec, self_repository_problem};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::permissions::{
    ALL_PERMISSION_SCOPES, LEVEL_NONE, LEVEL_READ, LEVEL_WRITE, clamp_level_for_scope, effective_level,
    permission_level, permission_level_name, scope_levels, silent_default_level,
};
use crate::support::online::{remote_workflow, remote_workflow_lookup};
use crate::support::reusable_workflow::{
    LocalReusableWorkflowCache, ReusableWorkflowMetadata, ReusableWorkflowPermissions, convert_ast_permissions,
};
use crate::support::unpinned_uses::unpinned_uses_message;

/// `RuleWorkflowCall`.
pub struct RuleWorkflowCall {
    base: RuleBase,
    workflow_call_event_pos: Option<Pos>,
    workflow_path: String,
    cache: Arc<LocalReusableWorkflowCache>,
    wf_permissions: Option<Permissions>,
    /// `online`: reads the workflows of other repositories; `None` when the online checks are off.
    online: Option<Arc<OnlineSession>>,
}

impl RuleWorkflowCall {
    /// `NewRuleWorkflowCall`. `workflow_path` is the path of the workflow, relative to the working directory or
    /// absolute.
    pub fn new(workflow_path: &str, cache: Arc<LocalReusableWorkflowCache>) -> RuleWorkflowCall {
        RuleWorkflowCall {
            base: RuleBase::new(
                "workflow-call",
                "Checks for reusable workflow calls. Inputs and outputs of called reusable workflow are checked",
            ),
            workflow_call_event_pos: None,
            workflow_path: workflow_path.to_string(),
            cache,
            wf_permissions: None,
            online: None,
        }
    }

    /// `checkWorkflowCallUsesRemote`: checks a call of a reusable workflow of another repository against the workflow
    /// file at the pinned ref, read from GitHub with --online. When the file cannot be read nothing is reported.
    fn check_workflow_call_uses_remote(
        &mut self,
        call: &WorkflowCall,
        u: &jactionlint_workflow::ast::Str,
        r: &UsesRef,
    ) {
        let Some(online) = self.online.clone() else { return };
        if !remote_workflow_lookup(r) {
            return;
        }
        let m = match remote_workflow(&online, &r.owner, &r.repo, &r.subpath, &r.reference) {
            Ok(Some(m)) => m,
            res => {
                if self.base.debug_enabled() {
                    let err = res.err().map_or_else(|| "<nil>".to_string(), |e| e.to_string());
                    self.base.debug(&format!("{}: no workflow metadata to check the call against: {err}", r.raw));
                }
                return;
            }
        };
        self.check_workflow_call_inputs_and_secrets(
            call,
            u,
            &m,
            &format!("{} reusable workflow (read from GitHub with --online)", go_quote(&r.raw)),
        );
        self.base.debug(&format!("Validated reusable workflow {} read from GitHub", go_quote(&r.raw)));
    }

    fn check_workflow_call_uses_local(&mut self, job: &Job, call: &WorkflowCall, u: &jactionlint_workflow::ast::Str) {
        let m = match self.cache.find_metadata(&u.value) {
            Ok(Some(m)) => m,
            Ok(None) => {
                self.base.debug(&format!("Skip workflow call {} since no metadata was found", go_quote(&u.value)));
                return;
            }
            Err(e) => {
                self.base.report_id("invalid-local-workflow", u.pos, e);
                return;
            }
        };
        self.check_workflow_call_inputs_and_secrets(call, u, &m, &format!("{} reusable workflow", go_quote(&u.value)));
        self.check_workflow_call_permissions(job, u, &m);
        self.base.debug(&format!("Validated reusable workflow {}", go_quote(&u.value)));
    }

    /// `checkWorkflowCallInputsAndSecrets`: compares the inputs and the secrets of a call with the ones the workflow
    /// declares. `what` names the workflow in the messages.
    fn check_workflow_call_inputs_and_secrets(
        &mut self,
        call: &WorkflowCall,
        u: &jactionlint_workflow::ast::Str,
        m: &ReusableWorkflowMetadata,
        what: &str,
    ) {
        let call_inputs = call.inputs.as_ref();
        for (n, i) in &m.inputs {
            if i.required && !call_inputs.is_some_and(|c| c.contains_key(n)) {
                self.base.report_id(
                    "missing-workflow-input",
                    u.pos,
                    format!("input {} is required by {what}", go_quote(&i.name)),
                );
            }
        }
        for (n, i) in call_inputs.into_iter().flatten() {
            if m.inputs.contains_key(n) {
                continue;
            }
            let note = match m.inputs.len() {
                0 => "no input is defined".to_string(),
                1 => format!("defined input is {}", go_quote(&m.inputs[0].name)),
                _ => {
                    let is: Vec<&str> = m.inputs.values().map(|i| i.name.as_str()).collect();
                    format!("defined inputs are {}", sorted_quotes(&is))
                }
            };
            self.base.report_id(
                "unknown-workflow-input",
                i.name.pos,
                format!("input {} is not defined in {what}. {note}", go_quote(&i.name.value)),
            );
        }

        if call.inherit_secrets {
            return;
        }
        let call_secrets = call.secrets.as_ref();
        for (n, s) in &m.secrets {
            if s.required && !call_secrets.is_some_and(|c| c.contains_key(n)) {
                self.base.report_id(
                    "missing-workflow-secret",
                    u.pos,
                    format!("secret {} is required by {what}", go_quote(&s.name)),
                );
            }
        }
        for (n, s) in call_secrets.into_iter().flatten() {
            if m.secrets.contains_key(n) {
                continue;
            }
            let note = match m.secrets.len() {
                0 => "no secret is defined".to_string(),
                1 => format!("defined secret is {}", go_quote(&m.secrets[0].name)),
                _ => {
                    let ss: Vec<&str> = m.secrets.values().map(|s| s.name.as_str()).collect();
                    format!("defined secrets are {}", sorted_quotes(&ss))
                }
            };
            self.base.report_id(
                "unknown-workflow-secret",
                s.name.pos,
                format!("secret {} is not defined in {what}. {note}", go_quote(&s.name.value)),
            );
        }
    }

    /// `checkWorkflowCallPermissions`: compares the `permissions:` which each job of the callee requires with what the
    /// calling job grants, one finding for each job. `if:` of the callee jobs is ignored: GitHub checks the
    /// permissions when it loads the workflow.
    fn check_workflow_call_permissions(
        &mut self,
        job: &Job,
        u: &jactionlint_workflow::ast::Str,
        m: &ReusableWorkflowMetadata,
    ) {
        if m.job_permissions.is_empty() {
            return;
        }

        // The token of a caller that sets no permissions has the default of the repository, which a workflow file does
        // not tell. Unless the configuration says which one to assume, the benefit of the doubt goes to the caller.
        let assumed = self.base.config().and_then(|c| c.assume_default_permissions.clone()).unwrap_or_default();
        let mode = if assumed.is_empty() { "permissive" } else { assumed.as_str() };

        // The job-level permissions win over the workflow-level ones. None when the caller sets none anywhere
        let caller_perm: Option<ReusableWorkflowPermissions> = if job.permissions.is_some() {
            convert_ast_permissions(job.permissions.as_ref())
        } else if self.wf_permissions.is_some() {
            convert_ast_permissions(self.wf_permissions.as_ref())
        } else if self.workflow_call_event_pos.is_some() {
            // A reusable workflow without `permissions:` gets the token of its own (unknown) caller
            self.base.debug("Skip permissions check since the caller is a reusable workflow without permissions");
            return;
        } else {
            None
        };
        let caller_level = |scope: &str| match &caller_perm {
            None => silent_default_level(mode, scope),
            Some(p) => effective_level(p, scope),
        };

        let mut ids: Vec<&String> = m.job_permissions.keys().collect();
        ids.sort();
        for id in ids {
            let Some(jp) = &m.job_permissions[id] else { continue };
            let required = required_scope_levels(jp);
            // All the insufficient scopes of a job are reported in one finding
            let (mut wants, mut haves) = (Vec::new(), Vec::new());
            for (scope, &want) in &required {
                let have = caller_level(scope);
                if have < want {
                    wants.push(go_quote(&format!("{scope}: {}", permission_level_name(want))));
                    haves.push(go_quote(&format!("{scope}: {}", permission_level_name(have))));
                }
            }
            if wants.is_empty() {
                continue;
            }
            let mut msg = format!(
                "nested job {} of {} requires {} but the calling job grants {}",
                go_quote(id),
                go_quote(&u.value),
                wants.join(", "),
                haves.join(", ")
            );
            if caller_perm.is_none() {
                if assumed.is_empty() {
                    msg += ". neither the calling job nor its workflow sets \"permissions:\", so the token has the default of the repository, and no default token has these permissions";
                } else {
                    msg += &format!(
                        ". neither the calling job nor its workflow sets \"permissions:\", so the token has the default of the repository, which is assumed to be {assumed} by \"assume-default-permissions\""
                    );
                }
            }
            self.base.report_id("workflow-call-permissions", u.pos, msg);
        }
    }
}

/// `requiredScopeLevels`: the scopes the callee requires (level above none), sorted, with the level the caller must
/// grant, clamped to the levels of each scope.
fn required_scope_levels(jp: &ReusableWorkflowPermissions) -> BTreeMap<&str, u8> {
    let mut required = BTreeMap::new();
    if !jp.all.is_empty() {
        let level = match jp.all.as_str() {
            "write-all" => LEVEL_WRITE,
            "read-all" => LEVEL_READ,
            _ => LEVEL_NONE,
        };
        if level > LEVEL_NONE {
            for (scope, _) in ALL_PERMISSION_SCOPES {
                let l = clamp_level_for_scope(scope, level);
                if l > LEVEL_NONE {
                    required.insert(*scope, l);
                }
            }
        }
        return required;
    }
    for (scope, val) in &jp.scopes {
        if scope_levels(scope).is_none() {
            continue;
        }
        let l = clamp_level_for_scope(scope, permission_level(val));
        if l > LEVEL_NONE {
            required.insert(scope.as_str(), l);
        }
    }
    required
}

impl Pass for RuleWorkflowCall {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.wf_permissions = n.permissions.clone();
        if let Some(e) = n.find_workflow_call_event() {
            self.workflow_call_event_pos = Some(e.pos);
            // Registers this reusable workflow so that its callers need not parse the file again
            self.cache.write_workflow_call_event_from_workflow(&self.workflow_path, e, Some(n));
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(call) = &n.workflow_call else { return Ok(()) };
        let Some(u) = &call.uses else { return Ok(()) };
        if u.value.is_empty() || u.contains_expression() {
            return Ok(());
        }
        let r = UsesRef::parse(&u.value);

        let msg = self_repository_problem(&u.value);
        if !msg.is_empty() {
            if let Some(s) = canon_local_uses_spec(&u.value) {
                // Do not report that the file cannot be read in addition
                self.cache.write_cache(&s, None);
            }
            self.base.report_id("invalid-workflow-call", u.pos, msg);
            return Ok(());
        }

        if r.is_local_workflow_call() {
            self.check_workflow_call_uses_local(n, call, u);
            return Ok(());
        }

        if r.is_repo_workflow_call() {
            if let Some(msg) = unpinned_uses_message(self.base.config(), &r, true) {
                self.base.report_id("unpinned-uses", u.pos, msg);
            }
            self.check_workflow_call_uses_remote(call, u, &r);
            return Ok(());
        }

        if let Some(s) = canon_local_uses_spec(&u.value) {
            // Remember that the invalid local call was reported, which prevents a redundant "could not read" error
            self.cache.write_cache(&s, None);
        }
        self.base.report_id(
            "invalid-workflow-call",
            u.pos,
            format!(
                "reusable workflow call {} at \"uses\" is not following the format \"owner/repo/path/to/workflow.yml@ref\" nor \"./path/to/workflow.yml\" nor \"$/path/to/workflow.yml\". see https://docs.github.com/en/actions/learn-github-actions/reusing-workflows for more details",
                go_quote(&u.value)
            ),
        );
        Ok(())
    }
}

impl Rule for RuleWorkflowCall {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "workflow-call",
    ids: &[
        "invalid-local-workflow",
        "invalid-workflow-call",
        "missing-workflow-input",
        "missing-workflow-secret",
        "unknown-workflow-input",
        "unknown-workflow-secret",
        "workflow-call-permissions",
    ],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        let mut r = RuleWorkflowCall::new(env.path, env.local_reusable_workflows.clone());
        r.online = env.online.clone();
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
