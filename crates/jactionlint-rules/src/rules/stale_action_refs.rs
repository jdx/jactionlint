//! The port of rule_stale_action_refs.go: an action pinned to a commit SHA that no tag of its repository points to.
//! Such a commit is between releases: it may carry fixes or bugs which no changelog explains.

use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_github::OnlineSession;
use jactionlint_github::session::short_sha;
use jactionlint_workflow::uses::RefKind;

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "stale-action-refs";

/// `RuleStaleActionRefs`.
pub struct StaleActionRefs;

impl OnlineCheck for StaleActionRefs {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            if s.r.ref_kind != RefKind::FullSha {
                continue;
            }
            let sha = s.r.reference.to_lowercase();
            let idx = match sess.tags(&s.r.owner, &s.r.repo) {
                Ok(i) => i,
                Err(e) => {
                    s.skipped(base, "the tags", &e);
                    continue;
                }
            };
            if !idx.tags_of(&sha).is_empty() {
                continue;
            }
            if idx.truncated {
                base.debug(&format!(
                    "{}: {} has more tags than were read, so the commit may be tagged",
                    s.r.raw,
                    s.repo_slug()
                ));
                continue;
            }
            base.report_id(
                ID,
                s.pos,
                format!(
                    "{} {} is pinned to commit {}, which no tag of {} points to. the commit may contain changes that no release documents. pin the commit of a tagged release instead",
                    s.what(),
                    go_quote(&s.r.raw),
                    short_sha(&sha),
                    s.repo_slug(),
                ),
            );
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
        "Checks that actions pinned to a commit SHA use a commit which a tag points to",
        Arc::clone(sess),
        StaleActionRefs,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
