//! The port of rule_permissions.go: the scopes of `permissions:` and their values, with the levels of the permissions
//! which the other rules of the family compare (workflow-call, excessive-permissions, insufficient-permissions).

use jactionlint_core::gofmt::{go_quote, go_to_lower, quotes, sorted_quotes};
use jactionlint_workflow::ast::{Job, Permissions, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::reusable_workflow::ReusableWorkflowPermissions;

/// `permLevelNone`, `permLevelRead` and `permLevelWrite`: the levels of a permission. Higher means broader access.
pub(crate) const LEVEL_NONE: u8 = 0;
pub(crate) const LEVEL_READ: u8 = 1;
pub(crate) const LEVEL_WRITE: u8 = 2;

/// `allPermissionScopes`: the scopes of the GITHUB_TOKEN with the values each one takes, sorted by name.
pub(crate) const ALL_PERMISSION_SCOPES: &[(&str, &[&str])] = &[
    ("actions", &["read", "write", "none"]),
    ("artifact-metadata", &["read", "write", "none"]),
    ("attestations", &["read", "write", "none"]),
    ("checks", &["read", "write", "none"]),
    ("code-quality", &["read", "write", "none"]),
    ("contents", &["read", "write", "none"]),
    ("copilot-requests", &["write", "none"]),
    ("deployments", &["read", "write", "none"]),
    ("discussions", &["read", "write", "none"]),
    ("drives", &["read", "write", "none"]),
    ("id-token", &["write", "none"]),
    ("issues", &["read", "write", "none"]),
    ("models", &["read", "none"]),
    ("packages", &["read", "write", "none"]),
    ("pages", &["read", "write", "none"]),
    ("pull-requests", &["read", "write", "none"]),
    ("repository-projects", &["read", "write", "none"]),
    ("security-events", &["read", "write", "none"]),
    ("statuses", &["read", "write", "none"]),
    ("vulnerability-alerts", &["read", "none"]),
];

/// The values which the scope takes, `None` for an unknown scope.
pub(crate) fn scope_levels(scope: &str) -> Option<&'static [&'static str]> {
    ALL_PERMISSION_SCOPES.binary_search_by_key(&scope, |(s, _)| s).ok().map(|i| ALL_PERMISSION_SCOPES[i].1)
}

/// `permissionLevel`: the level of a value. Unknown values are none.
pub(crate) fn permission_level(value: &str) -> u8 {
    match go_to_lower(value).as_str() {
        "write" => LEVEL_WRITE,
        "read" => LEVEL_READ,
        _ => LEVEL_NONE,
    }
}

/// `permissionLevelName`.
pub(crate) fn permission_level_name(level: u8) -> &'static str {
    match level {
        LEVEL_WRITE => "write",
        LEVEL_READ => "read",
        _ => "none",
    }
}

/// `effectiveLevel`: the level which an explicit `permissions:` grants for the scope. `read-all` and `write-all` win
/// (clamped to the levels of the scope); otherwise a scope which is not listed is none.
pub(crate) fn effective_level(p: &ReusableWorkflowPermissions, scope: &str) -> u8 {
    match p.all.as_str() {
        "write-all" => return clamp_level_for_scope(scope, LEVEL_WRITE),
        "read-all" => return clamp_level_for_scope(scope, LEVEL_READ),
        _ => {}
    }
    match p.scopes.get(scope) {
        Some(v) => clamp_level_for_scope(scope, permission_level(v)),
        None => LEVEL_NONE,
    }
}

/// `silentDefaultLevel`: the level which GitHub grants for the scope to a caller without any `permissions:`, by the
/// assumed default of the repository: "permissive" writes every scope, "restricted" reads contents and packages only.
pub(crate) fn silent_default_level(mode: &str, scope: &str) -> u8 {
    if mode == "permissive" {
        return clamp_level_for_scope(scope, LEVEL_WRITE);
    }
    match scope {
        "contents" | "packages" => LEVEL_READ,
        _ => LEVEL_NONE,
    }
}

/// `clampLevelForScope`: the level lowered to the highest one the scope has (`id-token` has no read, `models` no
/// write).
pub(crate) fn clamp_level_for_scope(scope: &str, mut level: u8) -> u8 {
    let Some(allowed) = scope_levels(scope) else { return level };
    if level == LEVEL_WRITE && !allowed.contains(&"write") {
        level = LEVEL_READ;
    }
    if level == LEVEL_READ && !allowed.contains(&"read") {
        level = LEVEL_NONE;
    }
    level
}

/// `RulePermissions`: checks the names and the values of the scopes of `permissions:`.
pub struct RulePermissions {
    base: RuleBase,
}

impl Default for RulePermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl RulePermissions {
    pub fn new() -> RulePermissions {
        RulePermissions {
            base: RuleBase::new(
                "permissions",
                "Checks for permissions configuration in \"permissions:\". Permission names and permission scopes are checked",
            ),
        }
    }

    fn check_permissions(&mut self, p: Option<&Permissions>) {
        let Some(p) = p else { return };

        if let Some(all) = &p.all {
            match all.value.as_str() {
                "write-all" | "read-all" => {}
                v => self.base.report_id(
                    "invalid-permissions",
                    all.pos,
                    format!(
                        "{} is invalid for permission for all the scopes. available values are \"read-all\", \"write-all\" or {{}}",
                        go_quote(v)
                    ),
                ),
            }
            return;
        }

        for s in p.scopes.iter().flat_map(|m| m.values()) {
            let n = &s.name.value; // Permission names are case-sensitive
            let Some(levels) = scope_levels(n) else {
                let all: Vec<&str> = ALL_PERMISSION_SCOPES.iter().map(|(s, _)| *s).collect();
                self.base.report_id(
                    "invalid-permissions",
                    s.name.pos,
                    format!(
                        "unknown permission scope {}. all available permission scopes are {}",
                        go_quote(n),
                        sorted_quotes(&all)
                    ),
                );
                continue;
            };
            if !levels.contains(&s.value.value.as_str()) {
                self.base.report_id(
                    "invalid-permissions",
                    s.value.pos,
                    format!(
                        "{} is invalid as permission of scope {}. available values are {}",
                        go_quote(&s.value.value),
                        go_quote(n),
                        quotes(levels)
                    ),
                );
            }
        }
    }
}

impl Pass for RulePermissions {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_permissions(n.permissions.as_ref());
        Ok(())
    }

    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.check_permissions(n.permissions.as_ref());
        Ok(())
    }
}

impl Rule for RulePermissions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "permissions",
    ids: &["invalid-permissions"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RulePermissions::new())],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_sorted() {
        assert!(ALL_PERMISSION_SCOPES.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn levels() {
        assert_eq!(clamp_level_for_scope("id-token", LEVEL_READ), LEVEL_NONE);
        assert_eq!(clamp_level_for_scope("models", LEVEL_WRITE), LEVEL_READ);
        assert_eq!(clamp_level_for_scope("unknown", LEVEL_WRITE), LEVEL_WRITE);
        assert_eq!(silent_default_level("restricted", "packages"), LEVEL_READ);
        assert_eq!(silent_default_level("permissive", "id-token"), LEVEL_WRITE);
        assert_eq!(silent_default_level("permissive", "models"), LEVEL_READ);
        let p = ReusableWorkflowPermissions { all: "read-all".into(), ..Default::default() };
        assert_eq!(effective_level(&p, "id-token"), LEVEL_NONE);
        assert_eq!(effective_level(&p, "issues"), LEVEL_READ);
    }
}
