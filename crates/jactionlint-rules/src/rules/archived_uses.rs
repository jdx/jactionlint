//! The port of rule_archived_uses.go: actions and reusable workflows whose repository is archived. An archived
//! repository is read-only and unmaintained: its vulnerabilities, and those of what it vendors, will not be fixed.

use std::sync::Arc;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_github::OnlineSession;
use jactionlint_workflow::uses::UsesRef;

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::superfluous_actions::superfluous_instead;
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};

const ID: &str = "archived-uses";

/// `archivedReplacements`: the maintained successors of well-known actions whose repository was archived. They are
/// only shown for a repository that the online check found archived, so a name in the table that is not archived is
/// harmless. The actions that superfluous-actions knows (actions/create-release, actions/upload-release-asset) have
/// their replacement there.
const ARCHIVED_REPLACEMENTS: &[(&str, &str)] = &[
    ("actions/setup-ruby", "`ruby/setup-ruby`"),
    ("actions/setup-elixir", "`erlef/setup-beam`"),
    ("actions/setup-haskell", "`haskell-actions/setup`"),
    ("actions-rs/toolchain", "`dtolnay/rust-toolchain`, or `rustup` in a script step"),
    ("actions-rs/cargo", "`cargo` in a script step"),
    ("actions-rs/clippy-check", "`cargo clippy` in a script step"),
    ("actions-rs/audit-check", "`cargo audit` in a script step"),
    ("actions-rs/install", "`cargo install --locked` in a script step"),
    ("actions-rs/tarpaulin", "`cargo tarpaulin` in a script step"),
    ("actions-rs/grcov", "`grcov` in a script step"),
    ("crazy-max/ghaction-docker-meta", "`docker/metadata-action`"),
    ("8398a7/action-slack", "`slackapi/slack-github-action`"),
    ("marvinpinto/action-automatic-releases", "`gh release create` in a script step"),
    ("nick-invision/retry", "`nick-fields/retry`"),
];

/// The entries of `superfluousActions` whose source is `sourceArchivedGH`: the actions GitHub archived, whose README
/// points to the release actions.
const ARCHIVED_BY_GITHUB: &[&str] = &["actions/create-release", "actions/upload-release-asset"];

/// `archivedReplacement`: the advice for the archived action, or "" when it is not known: the successor from the
/// table above or, for the actions that do what the runner can do, the advice of superfluous-actions ("use `gh
/// release create` in a script step"). The text is the whole sentence after "replace it with" for a successor and a
/// sentence of its own otherwise.
fn archived_replacement(u: &UsesRef) -> String {
    let name = go_to_lower(&u.canonical_name());
    if let Some((_, r)) = ARCHIVED_REPLACEMENTS.iter().find(|(n, _)| *n == name) {
        return format!("replace it with {r}");
    }
    if ARCHIVED_BY_GITHUB.contains(&name.as_str())
        && let Some(instead) = superfluous_instead(&name)
    {
        return instead.to_string();
    }
    String::new()
}

/// `RuleArchivedUses`.
pub struct ArchivedUses;

impl OnlineCheck for ArchivedUses {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        for s in sites {
            let repo = match sess.repository(&s.r.owner, &s.r.repo) {
                Ok(r) => r,
                Err(e) => {
                    s.skipped(base, "the repository", &e);
                    continue;
                }
            };
            if repo.archived {
                let mut instead = archived_replacement(&s.r);
                if instead.is_empty() {
                    instead =
                        "replace it with a maintained alternative, or run the commands yourself in a \"run:\" step"
                            .into();
                }
                base.report_id(
                    ID,
                    s.pos,
                    format!(
                        "{} {} is in the archived repository {}, which is read-only and no longer maintained, so problems in it will not be fixed. {}",
                        s.what(),
                        go_quote(&s.r.raw),
                        s.repo_slug(),
                        instead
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
        "Checks that actions and reusable workflows are not in archived repositories",
        Arc::clone(sess),
        ArchivedUses,
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };
