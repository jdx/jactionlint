//! The port of rule_ref_confusion.go: an action pinned to a name which is both a branch and a tag of the repository.
//! GitHub resolves such a name by its own rules, and whoever can create the second ref can change what runs in every
//! workflow which uses the first.

use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_github::OnlineSession;
use jactionlint_workflow::uses::RefKind;

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "ref-confusion";

/// `RuleRefConfusion`.
pub struct RefConfusion;

impl OnlineCheck for RefConfusion {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            let short = s.r.ref_kind == RefKind::ShortSha;
            if s.r.ref_kind != RefKind::SemverTag && s.r.ref_kind != RefKind::Other && !short {
                continue; // A full commit SHA is read as the commit
            }
            let is_tag = match sess.tag_commit(&s.r.owner, &s.r.repo, &s.r.reference) {
                Ok((_, found)) => found,
                Err(e) => {
                    s.skipped(base, "the tag", &e);
                    continue;
                }
            };
            if !is_tag && !short {
                continue;
            }
            let is_branch = match sess.branch_commit(&s.r.owner, &s.r.repo, &s.r.reference) {
                Ok((_, found)) => found,
                Err(e) => {
                    s.skipped(base, "the branch", &e);
                    continue;
                }
            };
            if short && (is_branch || is_tag) {
                // An abbreviated hash is a name like any other to GitHub, which prefers a branch or a tag of that name
                // to the commit. Whoever creates one decides what runs (zizmor#2321)
                let kind = if is_branch { "branch" } else { "tag" };
                base.report_id(
                    ID,
                    s.pos,
                    format!(
                        "ref {} of {} {} looks like an abbreviated commit SHA but is also a {kind} of {}, and GitHub resolves the name before the commit. pin the action to a full-length commit SHA",
                        go_quote(&s.r.reference),
                        s.what(),
                        go_quote(&s.r.raw),
                        s.repo_slug(),
                    ),
                );
            } else if is_tag && is_branch {
                base.report_id(
                    ID,
                    s.pos,
                    format!(
                        "ref {} of {} {} is both a branch and a tag of {}, so it is ambiguous what runs and whoever controls the other ref can change it. pin the action to a full-length commit SHA",
                        go_quote(&s.r.reference),
                        s.what(),
                        go_quote(&s.r.raw),
                        s.repo_slug(),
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
        "Checks that the ref of an action is not both a branch and a tag",
        Arc::clone(sess),
        RefConfusion,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
