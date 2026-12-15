//! The port of rule_dangerous_triggers.go: the triggers which are difficult to use securely.

use std::collections::BTreeSet;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::visit_expr_node;
use jactionlint_workflow::ast::{Event, Exec, Workflow, walk_steps};
use jactionlint_workflow::uses::UsesRef;

use super::untrusted::conditions::{go_space, go_to_upper};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::sites::{is_context_variable, secret_name_of, workflow_exprs};

/// `dangerousTriggers`: the events which run with the privileges of the target repository (its token and secrets)
/// while a fork or any commenter controls part of the event. The first text is what the message says up to the
/// privileges ("with ..."), the second what follows them.
fn dangerous_trigger(hook: &str) -> Option<(&'static str, &'static str)> {
    match hook {
        "pull_request_target" => Some((
            "runs in the context of the base repository",
            ", even when the pull request comes from a fork. use \"pull_request\" unless write access is required, and never check out or run code of the pull request",
        )),
        "workflow_run" => Some((
            "runs in the context of the default branch",
            ", but processes artifacts and metadata produced by a run that a fork may control. consider a reusable workflow called with \"workflow_call\" instead, and never trust the artifacts or the event payload",
        )),
        "issue_comment" => Some((
            "runs in the context of the default branch",
            ", and it can be started by anyone who can comment. check the permission of the commenter and never run code of the pull request",
        )),
        _ => None,
    }
}

/// `RuleDangerousTriggers`: the workflow triggers which are difficult to use securely: "pull_request_target",
/// "workflow_run" and "issue_comment". The message says what the workflow can use (the scopes its token can write,
/// the secrets it reads), and a workflow that can neither write nor read a secret is a pedantic finding.
pub struct RuleDangerousTriggers {
    base: RuleBase,
}

impl RuleDangerousTriggers {
    pub fn new() -> RuleDangerousTriggers {
        RuleDangerousTriggers {
            base: RuleBase::new(
                "dangerous-triggers",
                "Checks for workflow triggers which are difficult to use securely",
            ),
        }
    }
}

impl Default for RuleDangerousTriggers {
    fn default() -> RuleDangerousTriggers {
        RuleDangerousTriggers::new()
    }
}

impl Pass for RuleDangerousTriggers {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let mut priv_: Option<TriggerPrivileges> = None;
        for e in n.on.iter().flatten() {
            let Event::Webhook(w) = e else { continue };
            if w.hook.value == "pull_request_target" && only_runs_labeler(n) {
                continue;
            }
            let Some((before, after)) = dangerous_trigger(&w.hook.value) else { continue };
            let p = priv_.get_or_insert_with(|| privileges_of(n));
            if !p.any() {
                if !self.base.pedantic("dangerous-triggers") {
                    continue;
                }
                self.base.report_id(
                    "dangerous-triggers",
                    w.hook.pos,
                    format!(
                        "trigger {} is dangerous: it {before} with {}{after}. with no write permission and no secret, what is at stake is the cache, the artifacts and the compute of the runs",
                        go_quote(&w.hook.value),
                        p.describe()
                    ),
                );
                continue;
            }
            self.base.report_id(
                "dangerous-triggers",
                w.hook.pos,
                format!("trigger {} is dangerous: it {before} with {}{after}", go_quote(&w.hook.value), p.describe()),
            );
        }
        Ok(())
    }
}

impl Rule for RuleDangerousTriggers {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `triggerPrivileges`: what the jobs of a workflow can do with the token and the secrets of the repository.
#[derive(Debug, Default)]
struct TriggerPrivileges {
    /// The scopes (sorted) that the token of a job can write, "every scope" for write-all.
    writes: Vec<String>,
    /// A job sets no permissions and neither does the workflow, so the default of the repository applies, which is
    /// a write token unless the repository restricts it.
    undeclared: bool,
    /// The permissions of a job are an expression, or a scope has a value that is one, so what the token can do is
    /// not known: it may write.
    expression: bool,
    /// The names (upper case, sorted) of the secrets which an expression reads, other than GITHUB_TOKEN.
    secrets: Vec<String>,
    /// The workflow can read secrets whose names it does not write: "secrets: inherit" of a call of a reusable
    /// workflow, toJSON(secrets) and secrets[expression].
    all_secrets: bool,
}

impl TriggerPrivileges {
    /// `any`: the workflow can write with its token or read a secret.
    fn any(&self) -> bool {
        !self.writes.is_empty() || self.undeclared || self.expression || !self.secrets.is_empty() || self.all_secrets
    }

    /// `describe`: what the workflow has, for the message.
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        // every kind of token that a job of the workflow has
        if self.writes.first().is_some_and(|w| w == "every scope") {
            parts.push("a token that can write every scope".to_string());
        } else if !self.writes.is_empty() {
            parts.push(format!("a write token ({})", self.writes.join(", ")));
        }
        if self.undeclared {
            parts.push(
                "the default token of the repository (it can write unless the settings of the repository restrict it)"
                    .to_string(),
            );
        }
        if self.expression {
            parts.push("a token whose permissions are an expression, so it may write".to_string());
        }
        parts.push(match (self.secrets.is_empty(), self.all_secrets) {
            (false, true) => format!("secrets ({} and others)", list_names(&self.secrets)),
            (false, false) => format!("secrets ({})", list_names(&self.secrets)),
            (true, true) => "secrets which it passes on without naming them".to_string(),
            (true, false) => "no secrets".to_string(),
        });
        if self.writes.is_empty() && !self.undeclared && !self.expression {
            return format!("a token that cannot write and {}", parts[0]);
        }
        // the tokens of the jobs, then the secrets
        parts.join(" and ")
    }
}

/// `listNames`: the first names of a list, with the number of the others.
fn list_names(names: &[String]) -> String {
    const MAX: usize = 3;
    if names.len() <= MAX {
        return names.join(", ");
    }
    format!("{} and {} more", names[..MAX].join(", "), names.len() - MAX)
}

/// `privilegesOf`: the permissions of the jobs and the secrets that the expressions of the workflow use.
fn privileges_of(w: &Workflow) -> TriggerPrivileges {
    let mut p = TriggerPrivileges::default();
    let mut writes = BTreeSet::new();
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        match j.permissions.as_ref().or(w.permissions.as_ref()) {
            None => p.undeclared = true,
            Some(perms) => {
                if let Some(all) = &perms.all {
                    match go_to_lower(all.value.trim_matches(go_space)).as_str() {
                        "write-all" => {
                            writes.insert("every scope".to_string());
                        }
                        "read-all" | "" => {}
                        _ => p.expression = true, // an expression: not known
                    }
                } else {
                    for (name, sc) in perms.scopes.iter().flatten() {
                        match go_to_lower(sc.value.value.trim_matches(go_space)).as_str() {
                            "write" => {
                                writes.insert(go_to_lower(name));
                            }
                            "read" | "none" => {}
                            _ => p.expression = true,
                        }
                    }
                }
            }
        }
        if j.workflow_call.as_ref().is_some_and(|c| c.inherit_secrets) {
            p.all_secrets = true;
        }
    }
    let mut secrets = BTreeSet::new();
    workflow_exprs(w, &mut |_, o| {
        visit_expr_node(&o.root, |node, parent, entering| {
            if !entering {
                return;
            }
            if let Some(name) = secret_name_of(node) {
                if !go_equal_fold(name, "github_token") {
                    secrets.insert(go_to_upper(name));
                }
                return;
            }
            if is_context_variable(node, "secrets") && !parent.is_some_and(|p| secret_name_of(p).is_some()) {
                p.all_secrets = true;
            }
        });
    });
    if writes.contains("every scope") {
        p.writes = vec!["every scope".to_string()];
    } else {
        // Go sorts the names with sort.Strings, which compares bytes as Rust does
        p.writes = writes.into_iter().collect();
    }
    p.secrets = secrets.into_iter().collect();
    p
}

/// `onlyRunsLabeler`: every step of the workflow is actions/labeler, which labels pull requests by the paths they
/// change and never runs code from the pull request. That is the one use of pull_request_target which is accepted as
/// safe.
fn only_runs_labeler(n: &Workflow) -> bool {
    let mut steps = 0;
    let mut only = true;
    for j in n.jobs.iter().flat_map(|m| m.values()) {
        if j.workflow_call.is_some() {
            return false;
        }
        walk_steps(j.steps.as_deref().unwrap_or_default(), &mut |s| {
            steps += 1;
            let labeler = match &s.exec {
                Some(Exec::Action(a)) => {
                    a.uses.as_ref().is_some_and(|u| UsesRef::parse(&u.value).canonical_name() == "actions/labeler")
                }
                _ => false,
            };
            if !labeler {
                only = false;
            }
        });
    }
    only && steps > 0
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "dangerous-triggers",
    ids: &["dangerous-triggers"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        if !super::untrusted::rule_enabled(env.config.as_deref(), "dangerous-triggers") {
            return Vec::new();
        }
        vec![Box::new(RuleDangerousTriggers::new())]
    },
};
