//! The port of rule_repojacking.go: actions and reusable workflows of an owner whose name anyone can register. The
//! owner does not exist (so the repository cannot either), or the repository has moved to another owner and the old
//! name is free, so that GitHub only redirects until somebody registers the name and creates the repository again.
//! The workflow then runs what that person published, with its token and secrets.

use std::sync::Arc;

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_github::{GhError, OnlineSession, Sentinel};

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "repojacking";

/// `RuleRepojacking`.
pub struct Repojacking;

/// `ownerIsFree`: whether GitHub has no user or organization named like the owner of the site.
fn owner_is_free(base: &RuleBase, sess: &OnlineSession, s: &UsesSite) -> Result<bool, GhError> {
    match sess.owner(&s.r.owner) {
        Ok(_) => Ok(false),
        Err(e) if e.is(Sentinel::NotFound) => Ok(true),
        Err(e) => {
            s.skipped(base, "the owner", &e);
            Err(e)
        }
    }
}

impl OnlineCheck for Repojacking {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            match sess.repository(&s.r.owner, &s.r.repo) {
                Ok(repo) => {
                    // GitHub redirected a renamed or transferred repository: the name is of the new owner, spelled as
                    // it is now
                    let new_owner = repo.full_name.split_once('/').map_or(repo.full_name.as_str(), |(o, _)| o);
                    if repo.full_name.is_empty() || go_equal_fold(new_owner, &s.r.owner) {
                        continue;
                    }
                    if !matches!(owner_is_free(base, sess, s), Ok(true)) {
                        continue; // the old owner is still there: only it can create the repository again
                    }
                    base.report_id(
                        ID,
                        s.pos,
                        format!(
                            "{} {} has moved to {} and the owner {} no longer exists on GitHub, so anyone can register that name and create the repository {}, which GitHub then serves instead of the redirect, and this workflow runs their code. use the owner {} instead",
                            s.what(),
                            go_quote(&s.r.raw),
                            repo.full_name,
                            go_quote(&s.r.owner),
                            s.repo_slug(),
                            go_quote(new_owner),
                        ),
                    );
                }
                Err(e) if e.is(Sentinel::NotFound) => {
                    // Not visible is what a private repository answers too: only an owner that does not exist is a
                    // finding
                    if !matches!(owner_is_free(base, sess, s), Ok(true)) {
                        continue;
                    }
                    base.report_id(
                        ID,
                        s.pos,
                        format!(
                            "{} {} has the owner {}, which does not exist on GitHub, so anyone can register that name and publish {} under it, and this workflow runs their code. replace it with one of an owner you trust",
                            s.what(),
                            go_quote(&s.r.raw),
                            go_quote(&s.r.owner),
                            s.repo_slug(),
                        ),
                    );
                }
                Err(e) => s.skipped(base, "the repository", &e),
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
        "Checks that the owners of actions and reusable workflows exist and have not given up the name",
        Arc::clone(sess),
        Repojacking,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
