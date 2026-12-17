//! The port of rule_action_release_cooldown.go: an action pinned to a version which was released less than a number
//! of days ago. A compromised release of an action is usually found and taken down within days, and a pin that waits
//! for a release to age is not hit by it. It is the check of pinact's --min-age, and the twin of dependabot-cooldown,
//! which asks the same of the updates that Dependabot proposes.
//!
//! The date is the one of the release of GitHub which the tag names (published_at). A tag without a release has the
//! date of its commit, which is older than the tag when the tag was moved to an older commit, and so can hide a fresh
//! release. It does not report a branch.

use std::sync::Arc;
use std::time::SystemTime;

use jactionlint_core::gofmt::go_quote;
use jactionlint_github::OnlineSession;
use jactionlint_github::session::short_sha;
use jactionlint_github::time::{unix, utc_fields};
use jactionlint_github::version::parse_advisory_version;
use jactionlint_workflow::uses::RefKind;

use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::ref_version_mismatch::version_spellings;
use crate::support::helpers::rule_enabled;
use crate::support::online_uses::{OnlineCheck, OnlineUsesRule, UsesSite};
use crate::support::pin_version::{pick_version_tag, specific_version_tag};
use crate::support::popular::comment_version_at;

const ID: &str = "action-release-cooldown";

/// `actionReleaseCooldownDefaultDays`: the cooldown when the rule is enabled without the option "days". It is the one
/// of dependabot-cooldown.
pub const ACTION_RELEASE_COOLDOWN_DEFAULT_DAYS: i64 = 7;

const NANOS_PER_HOUR: i128 = 3600 * 1_000_000_000;

/// `RuleActionReleaseCooldown`.
pub struct ActionReleaseCooldown {
    days: i64,
    /// The clock of the linter (`LinterOptions.Now`); `None` is the clock of the system (`releaseNow`).
    now: Option<SystemTime>,
}

/// The nanoseconds since the Unix epoch.
fn nanos(t: SystemTime) -> i128 {
    let (s, n) = unix(t);
    i128::from(s) * 1_000_000_000 + i128::from(n)
}

impl OnlineCheck for ActionReleaseCooldown {
    fn check(&mut self, base: &mut RuleBase, sess: &OnlineSession, sites: &[UsesSite]) {
        let cooldown = i128::from(self.days) * 24 * NANOS_PER_HOUR;
        for s in sites {
            let Some((sha, tag)) = version_of(base, sess, s) else { continue };
            let d = match sess.release_date(&s.r.owner, &s.r.repo, &tag, &sha) {
                Ok(d) => d,
                Err(e) => {
                    s.skipped(base, "the release date", &e);
                    continue;
                }
            };
            let Some((at, release)) = d.time() else {
                let what = if tag.is_empty() { short_sha(&sha) } else { tag.as_str() };
                base.debug(&format!("{}: no date for {what}", s.r.raw));
                continue;
            };
            let now = self.now.unwrap_or_else(SystemTime::now);
            let age = nanos(now) - nanos(at);
            if age >= cooldown {
                continue;
            }
            let what = if release && !tag.is_empty() {
                format!("{tag} was released {}", ago(age, at))
            } else if !tag.is_empty() {
                format!("{tag} has no release on GitHub, and its commit {} was made {}", short_sha(&sha), ago(age, at))
            } else {
                format!("the commit {} was made {}", short_sha(&sha), ago(age, at))
            };
            let caveat = if release {
                ""
            } else {
                " (the date of a commit is not the one of a release: a tag moved to an older commit looks older than it is)"
            };
            base.report_id(
                ID,
                s.pos,
                format!(
                    "{} {} is at a version that is younger than the cooldown of {} days: {what}{caveat}. wait for the version to age before you use it: a compromised release is usually found within days",
                    s.what(),
                    go_quote(&s.r.raw),
                    self.days,
                ),
            );
        }
    }
}

/// `versionOf`: the commit and the tag whose date to ask for. The tag is the most specific version tag of the commit:
/// the one a pin names in its comment, and the one of a release. It is empty when the commit has none. `None` for
/// what has no date: a branch, an abbreviated SHA, a tag which does not exist.
fn version_of(base: &RuleBase, sess: &OnlineSession, s: &UsesSite) -> Option<(String, String)> {
    let idx = match sess.tags(&s.r.owner, &s.r.repo) {
        Ok(i) => i,
        Err(e) => {
            s.skipped(base, "the tags", &e);
            return None;
        }
    };
    let (sha, mut tag) = match s.r.ref_kind {
        RefKind::FullSha => (s.r.reference.to_lowercase(), String::new()),
        RefKind::SemverTag | RefKind::Other => match sess.tag_commit(&s.r.owner, &s.r.repo, &s.r.reference) {
            Err(e) => {
                s.skipped(base, &format!("the tag {}", s.r.reference), &e);
                return None;
            }
            Ok((_, false)) => return None, // A branch moves by design, and has no release
            Ok((c, true)) => (c, s.r.reference.clone()),
        },
        _ => return None,
    };
    let tagged = idx.tags_of(&sha);
    let picked = if s.r.ref_kind == RefKind::FullSha {
        pick_version_tag(tagged, "", true)
    } else {
        specific_version_tag(tagged, &s.r.reference)
    };
    if let Some(t) = picked {
        tag = t;
    }
    if idx.truncated && !is_release_version_tag(&tag) {
        // The repository has more tags than were read, so the version tag of the commit may be missing, and the date of
        // the commit would stand for the date of the release, which is older. Only a version which is known to be the
        // one of the commit is judged: a tag written out in full, or the tag which the comment of a pin names when the
        // repository confirms that it points to the commit.
        let named = comment_tag(sess, s, &sha);
        if named.is_empty() {
            base.debug(&format!(
                "{}: {} has more tags than were read, so the version of the commit is not known",
                s.r.raw,
                s.repo_slug()
            ));
            return None;
        }
        tag = named;
    }
    Some((sha, tag))
}

/// `commentTag`: the tag which the version comment of a pin names, when the repository says that the tag points to
/// the commit.
fn comment_tag(sess: &OnlineSession, s: &UsesSite, sha: &str) -> String {
    let Some(c) = &s.comment else { return String::new() };
    if s.r.ref_kind != RefKind::FullSha {
        return String::new();
    }
    let Some((v, _, _)) = comment_version_at(&c.text, Some(&s.r)) else { return String::new() };
    if !is_release_version_tag(&v) {
        return String::new();
    }
    for name in version_spellings(&v) {
        if let Ok((c, true)) = sess.tag_commit(&s.r.owner, &s.r.repo, &name)
            && c == sha
        {
            return name;
        }
    }
    String::new()
}

/// `isReleaseVersionTag`: the tag is a version with three numbers ("v4.2.2"), the one of a release.
fn is_release_version_tag(tag: &str) -> bool {
    parse_advisory_version(tag).is_some_and(|v| v.nums.len() >= 3)
}

/// `ago`: how long ago something happened: "3 days ago, on 2026-10-10", "5 hours ago, on 2026-10-13". `age` is in
/// nanoseconds.
fn ago(age: i128, at: SystemTime) -> String {
    let (y, m, d, ..) = utc_fields(at);
    let date = format!("{y:04}-{m:02}-{d:02}");
    if age < 0 {
        format!("in the future, on {date}")
    } else if age < NANOS_PER_HOUR {
        format!("less than an hour ago, on {date}")
    } else if age < 48 * NANOS_PER_HOUR {
        format!("{} hours ago, on {date}", age / NANOS_PER_HOUR)
    } else {
        format!("{} days ago, on {date}", age / (24 * NANOS_PER_HOUR))
    }
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    // Opt-in (see RuleInfo.OptIn): the rule is not enabled until the configuration has an entry for it
    let Some(sess) = &env.online else { return Vec::new() };
    if !rule_enabled(env.config.as_deref(), ID) {
        return Vec::new();
    }
    let days = env
        .config
        .as_deref()
        .and_then(|c| c.rule_option_number(ID, "days"))
        .map_or(ACTION_RELEASE_COOLDOWN_DEFAULT_DAYS, |v| v as i64);
    vec![Box::new(OnlineUsesRule::new(
        ID,
        "Checks that the version of an action is older than the cooldown",
        Arc::clone(sess),
        ActionReleaseCooldown { days, now: env.now },
    ))]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::Applies, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_github::time::from_unix;

    #[test]
    fn ago_says_how_long() {
        let at = from_unix(1_791_633_600, 0); // 2026-10-10T12:00:00Z
        assert_eq!(ago(-1, at), "in the future, on 2026-10-10");
        assert_eq!(ago(NANOS_PER_HOUR - 1, at), "less than an hour ago, on 2026-10-10");
        assert_eq!(ago(28 * NANOS_PER_HOUR + 5, at), "28 hours ago, on 2026-10-10");
        assert_eq!(ago(3 * 24 * NANOS_PER_HOUR + 7 * NANOS_PER_HOUR, at), "3 days ago, on 2026-10-10");
    }
}
