//! The port of rule_undocumented_permissions.go: a permission scope above `read` without a comment which explains
//! why it is granted, at the end of its line or in the block of comment lines above it. With the option
//! "include-read" (on under the pedantic profile when unset) the read scopes too, but `contents: read`.

use arbitre_config::Config;
use arbitre_config::registry::Profile;
use arbitre_core::gofmt::{go_quote, go_to_lower};
use arbitre_workflow::ast::{Job, Permissions, Workflow, go_space};
use arbitre_workflow::comments::CommentIndex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;

const ID: &str = "undocumented-permissions";

/// `RuleUndocumentedPermissions`.
pub struct RuleUndocumentedPermissions {
    base: RuleBase,
    comments: CommentIndex,
}

impl Default for RuleUndocumentedPermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleUndocumentedPermissions {
    pub fn new() -> RuleUndocumentedPermissions {
        RuleUndocumentedPermissions {
            base: RuleBase::new(
                ID,
                "Checks that a permission scope above \"read\" has a comment explaining why it is needed",
            ),
            comments: CommentIndex::default(),
        }
    }

    fn cfg(&self) -> &Config {
        config_or_default(self.base.config())
    }

    fn check(&mut self, p: Option<&Permissions>) {
        let Some(p) = p else { return };
        if p.all.is_some() {
            return;
        }
        let include_read = match self.base.config() {
            Some(c) => c.rule_option_bool(ID, "include-read").unwrap_or(c.profile == Some(Profile::Pedantic)),
            None => false,
        };

        let Some(scopes) = &p.scopes else { return };
        let mut names: Vec<&String> = scopes.keys().collect();
        names.sort();

        for name in names {
            let s = &scopes[name];
            match s.value.value.as_str() {
                "write" => {}
                "read" => {
                    if !include_read || name == "contents" {
                        continue;
                    }
                }
                _ => continue, // "none" grants nothing and anything else is reported by the permissions rule
            }
            if self.documented(s.name.pos.line) {
                continue;
            }
            let msg = format!(
                "permission {} has no comment explaining why it is needed. add a comment at the end of the line or above it",
                go_quote(&format!("{name}: {}", s.value.value))
            );
            self.base.report_id(ID, s.name.pos, msg);
        }
    }

    /// `documented`: a comment explains what is written at the line.
    fn documented(&self, line: usize) -> bool {
        if self.comments.inline(line).is_some_and(|c| is_explanatory_comment(&c.text)) {
            return true;
        }
        self.comments.before(line).iter().any(|c| is_explanatory_comment(&c.text))
    }
}

/// `isExplanatoryComment`: the text of a comment can explain something. Comments which only drive a tool, such as
/// "arbitre ignore=..." and "zizmor: ignore[...]", cannot.
fn is_explanatory_comment(text: &str) -> bool {
    let t = go_to_lower(text.trim_matches(go_space));
    if t.is_empty() {
        return false;
    }
    !["arbitre", "jactionlint", "zizmor", "actionlint", "yamllint", "prettier-ignore"]
        .iter()
        .any(|tool| t.starts_with(tool))
}

impl Pass for RuleUndocumentedPermissions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = n.comments.clone();
        if self.cfg().rule_enabled(ID) {
            self.check(n.permissions.as_ref());
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if self.cfg().rule_enabled(ID) {
            self.check(n.permissions.as_ref());
        }
        Ok(())
    }
}

impl Rule for RuleUndocumentedPermissions {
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
    new: |_env| vec![Box::new(RuleUndocumentedPermissions::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{config, lines, lint};

    /// `TestUndocumentedPermissionsReadScopesByProfile`.
    #[test]
    fn read_scopes_by_profile() {
        let src = "on: push\npermissions:\n  contents: read\n  issues: read\n  pull-requests: read # review comments\n  packages: write # publish\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hello\n";
        for (name, cfg, want) in [
            // contents: read is exempt, as in zizmor
            ("pedantic profile", "profile: pedantic\n", vec![4]),
            (
                "rule enabled in the default profile",
                "profile: default\nrules:\n  undocumented-permissions: error\n",
                vec![],
            ),
            (
                "pedantic profile, include-read off",
                "profile: pedantic\nrules:\n  undocumented-permissions:\n    level: error\n    include-read: false\n",
                vec![],
            ),
            (
                "include-read on",
                "profile: default\nrules:\n  undocumented-permissions:\n    level: error\n    include-read: true\n",
                vec![4],
            ),
        ] {
            assert_eq!(lines(&lint(&[&FACTORY], Some(config(cfg)), src), ID), want, "{name}");
        }
        let pedantic = || Some(config("profile: pedantic\n"));
        // "none" grants nothing and is never reported
        let none = "on: push\npermissions:\n  contents: none\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hello\n";
        assert!(lint(&[&FACTORY], pedantic(), none).is_empty());
        // A comment above the scope documents it
        let above = src.replacen("  issues: read\n", "  # triage\n  issues: read\n", 1);
        assert!(lint(&[&FACTORY], pedantic(), &above).is_empty());
    }

    #[test]
    fn tool_comments_explain_nothing() {
        let cfg = || Some(config("rules:\n  undocumented-permissions: error\n"));
        let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    permissions:\n      # zizmor: ignore[excessive-permissions]\n      issues: write\n      checks: write # arbitre ignore=x\n      pages: write #\n    steps:\n      - run: echo hello\n";
        let errs = lint(&[&FACTORY], cfg(), src);
        assert_eq!(lines(&errs, ID), [7, 8, 9]);
        assert_eq!(
            errs[0].message,
            "permission \"issues: write\" has no comment explaining why it is needed. add a comment at the end of the line or above it"
        );
    }
}
