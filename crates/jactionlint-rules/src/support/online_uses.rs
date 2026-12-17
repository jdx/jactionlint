//! rule_online.go: what the rules which query GitHub (the "online" rules) have in common. They look at every `uses:`
//! of a repository action or reusable workflow, and ask GitHub about the repository and the ref of each. They exist
//! only when the online checks are on, which gives them the [`OnlineSession`] through `RuleEnv::online`.
//!
//! `onlineUsesRule` of v2 is a struct which each rule embeds; here it is [`OnlineUsesRule`], generic over the check
//! of the rule ([`OnlineCheck`]), which runs on the collected sites at the end of the workflow.

use std::fmt::Display;
use std::sync::Arc;

use jactionlint_github::OnlineSession;
use jactionlint_workflow::ast::{Exec, Job, Pos, Step, Str, Workflow};
use jactionlint_workflow::comments::Comment;
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use crate::pass::{Pass, VisitResult};
use crate::rule::{Rule, RuleBase};
use crate::support::github::{valid_git_ref_name, valid_github_owner, valid_github_repo};

/// `usesSite`: one `uses:` value of a workflow which names a GitHub repository.
pub struct UsesSite {
    pub r: UsesRef,
    pub pos: Pos,
    /// The YAML comment at the end of the line of the value.
    pub comment: Option<Comment>,
}

impl UsesSite {
    /// `what`: the kind of the referenced thing for messages.
    pub fn what(&self) -> &'static str {
        if self.r.kind == UsesKind::ReusableWorkflow { "reusable workflow" } else { "action" }
    }

    /// `repoSlug`: "owner/repo".
    pub fn repo_slug(&self) -> String {
        format!("{}/{}", self.r.owner, self.r.repo)
    }

    /// `skipped`: explains a lookup that did not work in the debug log. Nothing is reported to the user: the session
    /// already warned once if the API cannot be used, and a repository which does not exist or is not visible has
    /// nothing to say.
    pub fn skipped(&self, base: &RuleBase, what: &str, err: &impl Display) {
        if base.debug_enabled() {
            base.debug(&format!("{}: skipped {what}: {err}", self.r.raw));
        }
    }
}

/// The check of an online rule (the `VisitWorkflowPost` of a rule which embeds `onlineUsesRule`): it runs once per
/// workflow on the sites in the order of the file.
pub trait OnlineCheck: 'static {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]);
}

/// `onlineUsesRule`: collects the repository `uses:` values of a workflow for its check, so that the lookups of the
/// whole file are made together and the answers are shared with the other rules through the session.
pub struct OnlineUsesRule<C> {
    base: RuleBase,
    sess: Arc<OnlineSession>,
    /// The sites, whose comments are filled in at the end of the workflow.
    sites: Vec<UsesSite>,
    check: C,
}

impl<C: OnlineCheck> OnlineUsesRule<C> {
    /// `newOnlineUsesRule`.
    pub fn new(name: &'static str, desc: &'static str, sess: Arc<OnlineSession>, check: C) -> OnlineUsesRule<C> {
        OnlineUsesRule { base: RuleBase::new(name, desc), sess, sites: Vec::new(), check }
    }

    /// `add`.
    fn add(&mut self, uses: &Str) {
        let r = UsesRef::parse(&uses.value);
        if r.dynamic || (r.kind != UsesKind::Action && r.kind != UsesKind::ReusableWorkflow) {
            return;
        }
        // Anything which is not a plain name is not looked up, so a value can never change the path of the request
        if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
            return;
        }
        self.sites.push(UsesSite { r, pos: uses.pos, comment: None });
    }
}

impl<C: OnlineCheck> Pass for OnlineUsesRule<C> {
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

    fn visit_workflow_post(&mut self, n: &Workflow) -> VisitResult {
        let mut sites = std::mem::take(&mut self.sites);
        for s in &mut sites {
            s.comment = n.comments.inline(s.pos.line).cloned();
        }
        self.check.check(&mut self.base, &self.sess, &sites);
        Ok(())
    }
}

impl<C: OnlineCheck> Rule for OnlineUsesRule<C> {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}
