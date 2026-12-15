//! The port of rule_required_actions.go: the actions (and reusable workflows) which the "required-actions" list of the
//! configuration requires every workflow to use, with an optional version. The rule does nothing without the list.

use jactionlint_config::required::RequiredActionRule;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Exec, Pos, Step, Str, Workflow, contains_expression};
use jactionlint_workflow::uses::canon_local_uses_spec;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::action::repo_of_url_uses;

const ID: &str = "required-actions";

/// `dynamicVersion`: a use whose ref contains an expression (`actions/checkout@${{ inputs.ref }}`). It is unknown until
/// run time, so it satisfies any required version.
const DYNAMIC_VERSION: &str = "\x00dynamic";

/// `RuleRequiredActions`.
pub struct RuleRequiredActions {
    base: RuleBase,
    required: Vec<RequiredActionRule>,
    /// Reads `uses: https://host/owner/repo@ref` as owner/repo@ref (the platform is Forgejo or Gitea).
    url_uses: bool,
}

impl RuleRequiredActions {
    /// `NewRuleRequiredActions`: the rule for the list, or `None` when it is empty.
    pub fn new(required: Vec<RequiredActionRule>) -> Option<RuleRequiredActions> {
        if required.is_empty() {
            return None;
        }
        Some(RuleRequiredActions {
            base: RuleBase::new(ID, "Checks that required GitHub Actions are used in workflows"),
            required,
            url_uses: false,
        })
    }
}

/// `quoteJoin`: the values quoted, without duplicates and the dynamic version, sorted and joined with ", ".
pub fn quote_join(vs: &[String]) -> String {
    let mut qs: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for v in vs {
        if v == DYNAMIC_VERSION || seen.contains(&v.as_str()) {
            continue;
        }
        seen.push(v);
        qs.push(go_quote(v));
    }
    qs.sort();
    qs.join(", ")
}

/// `visitSteps`: calls `add` for the `uses:` of every action step, including the steps of `parallel:` groups.
fn visit_steps<'a>(steps: &'a [Step], add: &mut impl FnMut(Option<&'a Str>)) {
    for step in steps {
        match &step.exec {
            Some(Exec::Action(e)) => add(e.uses.as_ref()),
            Some(Exec::Parallel(e)) => visit_steps(e.steps.as_deref().unwrap_or_default(), add),
            _ => {}
        }
    }
}

/// `parseActionRef`: the name and the version of an action reference (`actions/checkout@v3` is `actions/checkout` and
/// `v3`), or `None` for a local action, a Docker image or a malformed value.
pub fn parse_action_ref(uses: &str) -> Option<(&str, &str)> {
    if canon_local_uses_spec(uses).is_some() || uses.starts_with("docker://") {
        return None;
    }
    let (name, version) = uses.split_once('@')?;
    if name.is_empty() || version.is_empty() || !name.contains('/') || name.starts_with('/') {
        return None;
    }
    Some((name, version))
}

impl Pass for RuleRequiredActions {
    fn visit_workflow_pre(&mut self, workflow: &Workflow) -> VisitResult {
        // The versions used for each (lower-cased) action name, in the order they are found
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        let mut add_version = |k: String, v: String| match found.iter_mut().find(|(n, _)| *n == k) {
            Some(e) => e.1.push(v),
            None => found.push((k, vec![v])),
        };
        let url_uses = self.url_uses;
        let mut add = |uses: Option<&Str>| {
            let Some(uses) = uses else { return };
            let value = if url_uses { repo_of_url_uses(&uses.value) } else { uses.value.as_str() };
            if contains_expression(value) {
                // The ref is only known at run time, so the action counts as used with an unknown version. When the
                // name itself is dynamic nothing can be said about it.
                let name = value.split_once('@').map_or(value, |(n, _)| n);
                if contains_expression(name) {
                    return;
                }
                if let Some((name, _)) = parse_action_ref(&format!("{name}@x")) {
                    add_version(go_to_lower(name), DYNAMIC_VERSION.to_string());
                }
                return;
            }
            if let Some((name, ver)) = parse_action_ref(value) {
                add_version(go_to_lower(name), ver.to_string());
            }
        };
        // The position is the earliest job, so that it does not depend on the order of the jobs
        let mut pos: Option<Pos> = None;
        for job in workflow.jobs.iter().flat_map(|m| m.values()) {
            if pos.is_none_or(|p| job.pos.is_before(&p)) {
                pos = Some(job.pos);
            }
            if let Some(c) = &job.workflow_call {
                add(c.uses.as_ref());
            }
            visit_steps(job.steps.as_deref().unwrap_or_default(), &mut add);
        }
        let pos = pos.unwrap_or(Pos { line: 1, col: 1 });

        for req in &self.required {
            let Some((_, vers)) = found.iter().find(|(n, _)| *n == go_to_lower(&req.action)) else {
                let msg = if req.version.is_empty() {
                    format!("required action {} is not used in this workflow", go_quote(&req.action))
                } else {
                    format!(
                        "required action {} (version {}) is not used in this workflow",
                        go_quote(&req.action),
                        go_quote(&req.version)
                    )
                };
                self.base.report_id(ID, pos, msg);
                continue;
            };
            if req.version.is_empty() || vers.contains(&req.version) || vers.iter().any(|v| v == DYNAMIC_VERSION) {
                continue;
            }
            let msg = format!(
                "action {} must use version {} but found {}",
                go_quote(&req.action),
                go_quote(&req.version),
                quote_join(vers)
            );
            self.base.report_id(ID, pos, msg);
        }
        Ok(())
    }
}

impl Rule for RuleRequiredActions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "required-actions",
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        // Only when the configuration has required actions
        let Some(cfg) = env.config.as_deref() else { return Vec::new() };
        let Some(mut r) = RuleRequiredActions::new(cfg.required_actions.clone()) else { return Vec::new() };
        r.url_uses = cfg.allows_url_uses();
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
