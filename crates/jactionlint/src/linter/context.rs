//! The port of finding_context.go: the context of a finding for the structured formats (`--finding-context`), the
//! events which trigger the workflow and the permissions of the token of the job the finding is in.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jactionlint_config::ignores::ScopeIndex;
use jactionlint_core::Error;
use jactionlint_workflow::ast::{Permissions, Workflow};

/// `findingContext`: what the findings of one workflow share.
pub(crate) struct FindingContext {
    events: Vec<String>,
    /// The permissions of the workflow, `None` when it declares none.
    workflow: Option<BTreeMap<String, String>>,
    /// By lower case job ID: the permissions of the jobs which declare their own.
    jobs: HashMap<String, Option<BTreeMap<String, String>>>,
}

impl FindingContext {
    /// `newFindingContext`: the events and the permissions of the workflow. `None` for a file which is not a workflow.
    pub(crate) fn new(w: Option<&Workflow>) -> Option<FindingContext> {
        let w = w?;
        if w.action.is_some() {
            return None;
        }
        let events: BTreeSet<String> =
            w.on.iter().flatten().map(|e| e.event_name().to_string()).filter(|n| !n.is_empty()).collect();
        let mut jobs = HashMap::new();
        for (id, j) in w.jobs.iter().flatten() {
            if j.permissions.is_some() {
                jobs.insert(id.to_lowercase(), permission_map(j.permissions.as_ref()));
            }
        }
        Some(FindingContext {
            events: events.into_iter().collect(),
            workflow: permission_map(w.permissions.as_ref()),
            jobs,
        })
    }

    /// `apply`: the events and the permissions of the token on the finding: the ones of its job, or else the ones of
    /// the workflow. None for a token which the file does not configure, since then they are a setting of the
    /// repository.
    pub(crate) fn apply(&self, e: &mut Error, scopes: Option<&ScopeIndex>) {
        e.events = self.events.clone();
        let mut perms = self.workflow.as_ref();
        if let Some(sc) = scopes {
            let job = sc.scope_at(e.line).job;
            if !job.is_empty()
                && let Some(p) = self.jobs.get(&job.to_lowercase())
            {
                perms = p.as_ref();
            }
        }
        if let Some(p) = perms {
            e.permissions = p.clone();
        }
    }
}

/// `permissionMap`: the permissions as the map of scope to level. read-all and write-all are the scope "*", and
/// `permissions: {}` is "*" at none. What an expression decides is "unknown".
pub(crate) fn permission_map(p: Option<&Permissions>) -> Option<BTreeMap<String, String>> {
    let p = p?;
    let mut m = BTreeMap::new();
    if let Some(all) = &p.all {
        let v = if all.contains_expression() {
            "unknown"
        } else if all.value == "read-all" {
            "read"
        } else if all.value == "write-all" {
            "write"
        } else {
            "unknown" // a value which GitHub does not know
        };
        m.insert("*".to_string(), v.to_string());
    }
    for (name, s) in p.scopes.iter().flatten() {
        let v = if s.value.contains_expression() { "unknown".to_string() } else { s.value.value.clone() };
        m.insert(name.clone(), v);
    }
    if m.is_empty() {
        m.insert("*".to_string(), "none".to_string());
    }
    Some(m)
}
