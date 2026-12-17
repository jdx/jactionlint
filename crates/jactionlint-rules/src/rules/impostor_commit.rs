//! The port of rule_impostor_commit.go: an action pinned to a commit which is not part of the history of the
//! repository itself. GitHub shares the commits of a repository and all its forks, so a commit which exists only in a
//! fork can be addressed with the slug of the parent repository, and looks like any other hash-pinned action. The
//! search for the commit (`commitOrigin`) is [`OnlineSession::commit_origin`].

use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_github::OnlineSession;
use jactionlint_github::session::{CommitOrigin, DEFAULT_IMPOSTOR_MAX_BRANCHES, short_sha};
use jactionlint_workflow::uses::RefKind;

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "impostor-commit";

/// `RuleImpostorCommit`.
pub struct ImpostorCommit;

impl OnlineCheck for ImpostorCommit {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        let limit = match base.config().and_then(|c| c.rule_option_number(ID, "max-branches")) {
            Some(v) => v as i64,
            None => DEFAULT_IMPOSTOR_MAX_BRANCHES as i64,
        };
        let limit = usize::try_from(limit).unwrap_or(0);
        for s in sites {
            if s.r.ref_kind != RefKind::FullSha {
                continue;
            }
            let sha = s.r.reference.to_lowercase();
            let origin = match sess.commit_origin(&s.r.owner, &s.r.repo, &sha, limit) {
                Ok(o) => o,
                Err(e) => {
                    s.skipped(base, "the commit", &e);
                    continue;
                }
            };
            if origin == CommitOrigin::Impostor {
                let slug = s.repo_slug();
                base.report_id(
                    ID,
                    s.pos,
                    format!(
                        "{} {} is pinned to commit {}, which is on no branch or tag of {slug}. it can come from a fork of the repository, where anyone can create a commit that looks like part of it (an impostor commit). pin a commit from the history of {slug} instead",
                        s.what(),
                        go_quote(&s.r.raw),
                        short_sha(&sha),
                    ),
                );
            }
        }
    }
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let Some(sess) = &env.online else { return Vec::new() };
    if !rule_enabled(env.config.as_deref(), ID) {
        return Vec::new();
    }
    vec![Box::new(OnlineUsesRule::new(
        ID,
        "Checks that actions pinned to a commit SHA use a commit of the action repository itself",
        Arc::clone(sess),
        ImpostorCommit,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
