//! The port of rule_missing_version_comment.go: an action or reusable workflow pinned to a commit SHA without a
//! comment which names its version (`uses: actions/checkout@<sha> # v4.2.2`). Dependabot and Renovate read the
//! comment to update the pin, and a reader cannot tell what a bare SHA is.
//!
//! The rule collects the `uses:` values like the online rules do (`onlineUsesRule` of rule_online.go). Offline, every
//! finding says why it has no fix, as in v2: the version of the commit needs the tags of the repository.
//!
//! TODO(step 11, step 12): the fix which adds the comment (`fixFor`, with `pickVersionTag` and `versionTags`) needs
//! the tags of the repository from GitHub, with --online.

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_core::{NoFix, NoFixCode};
use jactionlint_workflow::ast::{Exec, Job, Pos, Step, Str, Workflow};
use jactionlint_workflow::comments::{Comment, CommentIndex};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::github::{valid_git_ref_name, valid_github_owner, valid_github_repo};
use crate::support::popular::comment_version_at;

const ID: &str = "missing-version-comment";

/// `usesSite` (rule_online.go): one `uses:` value of the workflow which names a GitHub repository.
struct UsesSite {
    r: UsesRef,
    pos: Pos,
    /// The YAML comment at the end of the line of the value.
    comment: Option<Comment>,
}

impl UsesSite {
    /// `what`: the kind of the referenced thing for messages.
    fn what(&self) -> &'static str {
        if self.r.kind == UsesKind::ReusableWorkflow { "reusable workflow" } else { "action" }
    }
}

/// `RuleMissingVersionComment`.
pub struct RuleMissingVersionComment {
    base: RuleBase,
    comments: CommentIndex,
    sites: Vec<UsesSite>,
}

impl Default for RuleMissingVersionComment {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleMissingVersionComment {
    pub fn new() -> RuleMissingVersionComment {
        RuleMissingVersionComment {
            base: RuleBase::new(
                ID,
                "Checks that actions pinned to a commit SHA have a comment which names their version",
            ),
            comments: CommentIndex::default(),
            sites: Vec::new(),
        }
    }

    /// `onlineUsesRule.add`.
    fn add(&mut self, uses: &Str) {
        let r = UsesRef::parse(&uses.value);
        if r.dynamic || (r.kind != UsesKind::Action && r.kind != UsesKind::ReusableWorkflow) {
            return;
        }
        // Anything which is not a plain name is not looked up, so a value can never change the path of a request
        if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
            return;
        }
        let comment = self.comments.inline(uses.pos.line).cloned();
        self.sites.push(UsesSite { r, pos: uses.pos, comment });
    }
}

/// `trackedBranches`: the names a comment gives to a pin which follows a branch ("# main").
const TRACKED_BRANCHES: &[&str] =
    &["main", "master", "trunk", "develop", "development", "dev", "next", "latest", "stable", "nightly", "head"];

/// `versionWordRe`: a version in the text of a comment, not as a part of a word.
static VERSION_WORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^0-9A-Za-z.])(?:[vV]?[0-9]+(?:\.[0-9]+)+|[vV][0-9]+)(?:$|[^0-9A-Za-z.]|\.(?:$|[^0-9]))").unwrap()
});

/// `mentionsVersion`: the comment has a version anywhere, such as "pin@v7.0.1" or "Release v4.4.1".
pub fn mentions_version(text: &str) -> bool {
    VERSION_WORD_RE.is_match(text)
}

/// `namesBranch`: the comment starts with the name of a branch which is usually followed, such as "main".
pub fn names_branch(text: &str) -> bool {
    let mut w = text.trim();
    for p in ["branch=", "branch:"] {
        if w.len() >= p.len() && w.is_char_boundary(p.len()) && go_equal_fold(&w[..p.len()], p) {
            w = w[p.len()..].trim();
        }
    }
    if let Some(i) = w.find([' ', '\t']) {
        w = &w[..i];
    }
    let w = go_to_lower(w.trim_matches(['`', '\'', '"', '(', ')', ',', ';']));
    TRACKED_BRANCHES.contains(&w.as_str())
}

impl Pass for RuleMissingVersionComment {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = n.comments.clone();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if let Some(Exec::Action(a)) = &n.exec
            && let Some(u) = &a.uses
        {
            self.add(u);
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(u) = n.workflow_call.as_ref().and_then(|c| c.uses.as_ref()) {
            self.add(u);
        }
        Ok(())
    }

    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        for s in std::mem::take(&mut self.sites) {
            if s.r.ref_kind != RefKind::FullSha {
                continue;
            }
            if let Some(c) = &s.comment
                && (comment_version_at(&c.text, Some(&s.r)).is_some()
                    || mentions_version(&c.text)
                    || names_branch(&c.text))
            {
                continue;
            }
            let (msg, why) = match &s.comment {
                None => (
                    format!(
                        "{} {} is pinned to a commit but has no comment which names its version. add one like \"# v1.2.3\" after it: Dependabot and Renovate read it to update the pin, and it tells a reader what the commit is",
                        s.what(),
                        go_quote(&s.r.raw)
                    ),
                    NoFix {
                        code: NoFixCode::OnlineRequired,
                        reason: "adding the version needs GitHub to read the tags of the repository, run with --online to enable the fix".to_string(),
                        option: String::new(),
                    },
                ),
                Some(c) => (
                    format!(
                        "{} {} is pinned to a commit but its comment {} names no version. write the version at its start like \"# v1.2.3\": Dependabot and Renovate read it to update the pin, and it tells a reader what the commit is",
                        s.what(),
                        go_quote(&s.r.raw),
                        go_quote(&format!("# {}", c.text))
                    ),
                    NoFix {
                        code: NoFixCode::NeedsJudgment,
                        reason: "the comment has other text: write the version at its start".to_string(),
                        option: String::new(),
                    },
                ),
            };
            self.base.report_id(ID, s.pos, msg);
            // TODO(step 12): with the online checks, the fix of `fixFor` instead of this reason
            self.base.no_fix_last(why);
        }
        Ok(())
    }
}

impl Rule for RuleMissingVersionComment {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    if !config_or_default(env.config.as_deref()).rule_enabled(ID) {
        return Vec::new();
    }
    vec![Box::new(RuleMissingVersionComment::new())]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests;
