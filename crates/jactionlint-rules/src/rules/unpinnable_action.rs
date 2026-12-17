//! The port of rule_unpinnable_action.go: an action which a workflow pins to a commit SHA but whose own steps use an
//! action by a tag or a branch, or a Docker image by a tag: the pin does not freeze what runs, because the action
//! pulls in something which can change. It is the "unpinnable action" check of poutine. What an action pulls in is
//! `PinProblems` of online_pins.go, [`pin_problems`].

use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_github::OnlineSession;
use jactionlint_github::session::short_sha;
use jactionlint_workflow::uses::{RefKind, UsesKind};

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::online::remote_action_lookup;
use crate::support::online_pins::pin_problems;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "unpinnable-action";

/// `maxReportedPinProblems`: how many dependencies a finding lists; the others are counted.
pub const MAX_REPORTED_PIN_PROBLEMS: usize = 3;

/// `RuleUnpinnableAction`.
pub struct UnpinnableAction;

impl OnlineCheck for UnpinnableAction {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            // A workflow call is not followed: its steps are not in the metadata which is read
            if s.r.kind != UsesKind::Action || s.r.ref_kind != RefKind::FullSha || !remote_action_lookup(&s.r) {
                continue;
            }
            let problems = match pin_problems(sess, &s.r.owner, &s.r.repo, &s.r.subpath, &s.r.reference) {
                Ok(p) => p,
                Err(e) => {
                    s.skipped(base, "the action metadata", &e);
                    continue;
                }
            };
            if problems.is_empty() {
                continue;
            }
            let shown: Vec<String> = problems.iter().take(MAX_REPORTED_PIN_PROBLEMS).map(|p| p.to_string()).collect();
            let n = problems.len() - shown.len();
            let more = if n > 0 { format!(" (and {n} more)") } else { String::new() };
            base.report_id(
                ID,
                s.pos,
                format!(
                    "action {} is pinned to commit {}, but the pin does not hold: {}{more}. so what runs can change without a change to this workflow. use an action which pins its dependencies, or fork it and pin them there",
                    go_quote(&s.r.raw),
                    short_sha(&s.r.reference.to_lowercase()),
                    shown.join("; "),
                ),
            );
        }
    }
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    // Every pinned action is read, also the popular ones, so the check runs only when it is asked for
    let Some(sess) = &env.online else { return Vec::new() };
    if !rule_enabled(env.config.as_deref(), ID) || !env.config.as_deref().is_some_and(|c| c.audit_pedantic(ID)) {
        return Vec::new();
    }
    vec![Box::new(OnlineUsesRule::new(
        ID,
        "Checks that actions pinned to a commit SHA do not pull in actions or images by a ref which can move",
        Arc::clone(sess),
        UnpinnableAction,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
