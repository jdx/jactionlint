//! The port of rule_missing_version_comment.go: an action or reusable workflow pinned to a commit SHA without a
//! comment which names its version (`uses: actions/checkout@<sha> # v4.2.2`). Dependabot and Renovate read the
//! comment to update the pin, and a reader cannot tell what a bare SHA is.
//!
//! The rule collects the `uses:` values like the online rules do (`onlineUsesRule` of rule_online.go). With the online
//! checks a finding without a comment carries the fix which adds one (`fixFor`): the most specific version tag of the
//! commit. Offline, every finding says why it has no fix, as in v2: the version of the commit needs the tags of the
//! repository.

use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower, quotes};
use jactionlint_core::{Fix, NoFixCode, TextEdit};
use jactionlint_github::OnlineSession;
use jactionlint_github::session::short_sha;
use jactionlint_workflow::ast::{Exec, Job, Pos, Step, Str, Workflow};
use jactionlint_workflow::comments::{Comment, CommentIndex};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef, is_semver_tag};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::github::{valid_git_ref_name, valid_github_owner, valid_github_repo};
use crate::support::pin_fix::{PinFixError, judgment_err, no_fix_of, shape_err};
use crate::support::pin_version::pick_version_tag;
use crate::support::popular::comment_version_at;
use crate::support::scan::{line_starts, scan_uses_value};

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

    /// `repoSlug`.
    fn repo_slug(&self) -> String {
        format!("{}/{}", self.r.owner, self.r.repo)
    }
}

/// `RuleMissingVersionComment`.
pub struct RuleMissingVersionComment {
    base: RuleBase,
    comments: CommentIndex,
    sites: Vec<UsesSite>,
    /// The online session, `None` without the online checks: it finds the version for the fix.
    sess: Option<Arc<OnlineSession>>,
    /// The source, to attach the fix: `None` without it.
    src: Option<Vec<u8>>,
}

impl Default for RuleMissingVersionComment {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl RuleMissingVersionComment {
    /// `NewRuleMissingVersionComment`: `sess` (`None` without the online checks) finds the version for the fix, and
    /// `src` (which can be `None`) attaches it.
    pub fn new(sess: Option<Arc<OnlineSession>>, src: Option<Vec<u8>>) -> RuleMissingVersionComment {
        RuleMissingVersionComment {
            base: RuleBase::new(
                ID,
                "Checks that actions pinned to a commit SHA have a comment which names their version",
            ),
            comments: CommentIndex::default(),
            sites: Vec::new(),
            sess,
            src,
        }
    }

    /// `fixFor`: the edit which adds the comment with the version of the commit at the end of the line of the `uses:`
    /// value.
    fn fix_for(&self, s: &UsesSite, src: &[u8], starts: &[usize]) -> Result<Fix, PinFixError> {
        if s.comment.is_some() {
            return Err(judgment_err("the comment has other text: write the version at its start"));
        }
        let Some(sess) = &self.sess else {
            return Err(PinFixError::new(
                NoFixCode::OnlineRequired,
                "adding the version needs GitHub to read the tags of the repository, run with --online to enable the fix",
            ));
        };
        if s.pos.line < 1 || s.pos.line > starts.len() {
            return Err(shape_err("the position of the value is outside the file"));
        }
        let line_start = starts[s.pos.line - 1];
        let v = scan_uses_value(src, line_start, s.pos.col)?;
        if !String::from_utf8_lossy(&v.line[v.token_end..]).trim().is_empty() {
            return Err(shape_err("the line has other content after the value"));
        }
        if v.spec != s.r.raw {
            return Err(shape_err("the value in the file is not the one which was parsed"));
        }

        let idx = sess.tags(&s.r.owner, &s.r.repo).map_err(|err| {
            let msg = format!("adding the version needs the tags of {} and the lookup failed: {err}", s.repo_slug());
            PinFixError::with_err(NoFixCode::LookupFailed, msg, err)
        })?;
        let tagged = idx.tags_of(&go_to_lower(&s.r.reference));
        if idx.truncated {
            return Err(judgment_err(format!(
                "{} has more tags than were read, so the version of the commit cannot be told for sure: write it yourself",
                s.repo_slug()
            )));
        }
        if tagged.is_empty() {
            return Err(judgment_err(format!(
                "no tag of {} points to the commit, so it has no version to name: pin the commit of a release",
                s.repo_slug()
            )));
        }
        let Some(tag) = pick_version_tag(tagged, "", true) else {
            if version_tags(tagged).is_empty() {
                return Err(judgment_err(format!(
                    "the commit is tagged {}, and none is a version: name the version yourself",
                    quotes(tagged)
                )));
            }
            return Err(judgment_err(format!(
                "the commit has several versions of the same specificity ({}): choose the one to name",
                quotes(tagged)
            )));
        };
        Ok(Fix {
            description: format!(
                "Add the comment \"# {tag}\", the tag of the pinned commit {}",
                short_sha(&s.r.reference)
            ),
            unsafe_: false,
            edits: vec![TextEdit {
                start: line_start + v.token_end,
                end: line_start + v.line.len(),
                new_text: format!(" # {tag}"),
            }],
        })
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

/// `versionTags`: the names which are version tags.
fn version_tags(names: &[String]) -> Vec<&String> {
    names.iter().filter(|n| is_semver_tag(n) && !n.contains('+')).collect()
}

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
        let src = self.src.take();
        let mut starts: Option<Vec<usize>> = None;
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
            let msg = match &s.comment {
                None => format!(
                    "{} {} is pinned to a commit but has no comment which names its version. add one like \"# v1.2.3\" after it: Dependabot and Renovate read it to update the pin, and it tells a reader what the commit is",
                    s.what(),
                    go_quote(&s.r.raw)
                ),
                Some(c) => format!(
                    "{} {} is pinned to a commit but its comment {} names no version. write the version at its start like \"# v1.2.3\": Dependabot and Renovate read it to update the pin, and it tells a reader what the commit is",
                    s.what(),
                    go_quote(&s.r.raw),
                    go_quote(&format!("# {}", c.text))
                ),
            };
            let Some(src) = &src else {
                self.base.report_id(ID, s.pos, msg);
                continue;
            };
            let starts = starts.get_or_insert_with(|| line_starts(src));
            match self.fix_for(&s, src, starts) {
                Ok(fix) => self.base.report_with_fix(ID, s.pos, msg, Some(fix)),
                Err(err) => {
                    self.base.report_id(ID, s.pos, msg);
                    self.base.debug(&format!("No fix for {}: {err}", s.r.raw));
                    self.base.no_fix_last(no_fix_of(&err));
                }
            }
        }
        self.src = src;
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
    let src = (!env.src.is_empty()).then(|| env.src.to_vec());
    vec![Box::new(RuleMissingVersionComment::new(env.online.clone(), src))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests;
