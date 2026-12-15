//! The port of rule_dependabot_cooldown.go: the updates of a Dependabot configuration wait for a new version to age
//! before proposing it.
//!
//! TODO(step 11): the fixes (`addCooldown`, `addDefaultDays`, `raiseDays` with the `dependabotSource` of
//! dependabot_fix.go). A finding has v2's reason for having no fix when the options give one (no "default-days"
//! option, or one out of range); when the option is valid v2 attaches a fix, or says that the update is not written in
//! a way the fix can edit, and the port attaches neither until then.

use std::collections::HashSet;

use jactionlint_core::{NoFix, NoFixCode};
use jactionlint_dependabot::parse::MAX_COOLDOWN_DAYS;
use jactionlint_dependabot::{DependabotUpdate, ast::DependabotCooldown};
use jactionlint_workflow::ast::{Int, Pos};

use crate::dependabot::{DependabotPass, DependabotRule, DependabotRuleFactory, or_default};
use crate::pass::VisitResult;
use crate::rule::RuleBase;
use crate::support::helpers::rule_enabled;

/// The rule ID.
pub const ID: &str = "dependabot-cooldown";

/// The cooldown Dependabot applies when "default-days" is not set (`dependabotImplicitCooldownDays`).
pub const IMPLICIT_COOLDOWN_DAYS: i64 = 3;

/// The minimum "default-days" when the rule is not configured with the "days" option
/// (`dependabotDefaultMinCooldownDays`).
pub const DEFAULT_MIN_COOLDOWN_DAYS: i64 = 7;

/// `dependabotSemverCooldownEcosystems`: the ecosystems for which Dependabot reads "semver-major-days",
/// "semver-minor-days" and "semver-patch-days" of a cooldown. For the others only "default-days" counts. The list is
/// the table of the options reference ("SemVer-bump days supported"), and zizmor uses the same one.
const SEMVER_COOLDOWN_ECOSYSTEMS: &[&str] = &[
    "apm",
    "bun",
    "bundler",
    "cargo",
    "composer",
    "conda",
    "deno",
    "dotnet-sdk",
    "elm",
    "gomod",
    "gradle",
    "julia",
    "maven",
    "mix",
    "npm",
    "nuget",
    "pip",
    "pub",
    "rust-toolchain",
    "sbt",
    "swift",
    "uv",
];

/// `RuleDependabotCooldown`.
pub struct RuleDependabotCooldown {
    base: RuleBase,
    /// The reason the current update gets no fix from its options. `None` when the options allow one.
    why: Option<NoFix>,
}

impl RuleDependabotCooldown {
    /// `NewRuleDependabotCooldown`.
    pub fn new() -> RuleDependabotCooldown {
        RuleDependabotCooldown {
            base: RuleBase::new(
                ID,
                "Checks that updates of dependabot.yml set a cooldown of at least the minimum number of days",
            ),
            why: None,
        }
    }

    /// `report`: the finding, with the reason why it has no fix.
    fn report(&mut self, pos: Pos, msg: String) {
        self.base.report_id(ID, pos, msg);
        // TODO(step 11): the fix, and the NoFix of an update which the fix cannot edit
        if let Some(why) = &self.why {
            self.base.no_fix_last(why.clone());
        }
    }
}

impl Default for RuleDependabotCooldown {
    fn default() -> RuleDependabotCooldown {
        RuleDependabotCooldown::new()
    }
}

/// `dependabotUpdatesDisabled`: whether the version updates of the entry are turned off: "open-pull-requests-limit: 0"
/// or an ignore of every dependency and every kind of update. A cooldown only delays version updates, so it has no
/// purpose there.
pub fn updates_disabled(u: &DependabotUpdate) -> bool {
    if let Some(l) = &u.open_pull_requests_limit
        && l.expression.is_none()
        && l.value == 0
    {
        return true;
    }
    for i in u.ignore() {
        if i.dependency_name.as_ref().is_none_or(|n| n.value != "*")
            || !i.versions.as_deref().unwrap_or_default().is_empty()
        {
            continue;
        }
        let types = i.update_types.as_deref().unwrap_or_default();
        if types.is_empty() {
            return true;
        }
        let all: HashSet<&str> = types.iter().map(|t| t.value.as_str()).collect();
        if ["version-update:semver-major", "version-update:semver-minor", "version-update:semver-patch"]
            .iter()
            .all(|t| all.contains(t))
        {
            return true;
        }
    }
    false
}

/// One of the "semver-*-days" keys of a cooldown (`dependabotSemverDays`). `days` is `None` when the key is not set.
struct SemverDays<'a> {
    key: &'static str,
    days: Option<&'a Int>,
}

impl DependabotPass for RuleDependabotCooldown {
    fn visit_dependabot_update(&mut self, u: &DependabotUpdate) -> VisitResult {
        if updates_disabled(u) {
            return Ok(()); // a cooldown delays pull requests that are never opened
        }
        let cfg = or_default(self.base.config());
        let min_days = cfg.rule_option_number(ID, "days").map_or(DEFAULT_MIN_COOLDOWN_DAYS, |v| v as i64);
        let fix_option = cfg.rule_option_number(ID, "default-days");
        let cooldown: Option<&DependabotCooldown> = u.cooldown.as_ref();

        // A "default-days" which is not a valid number is a syntax error of its own. Reporting a missing key and
        // adding a second one would only leave two keys, of which the last one wins. The periods below are still
        // compared.
        let invalid_default = cooldown.is_some_and(|c| c.has_default_days && c.default_days.is_none());

        // A period for one kind of update replaces "default-days" for that kind, so each one has to reach the minimum
        // as well. Dependabot reads these keys only for the ecosystems whose versions it can compare as SemVer.
        let mut semver: Vec<SemverDays<'_>> = Vec::new();
        if let (Some(c), Some(e)) = (cooldown, &u.package_ecosystem)
            && SEMVER_COOLDOWN_ECOSYSTEMS.contains(&e.value.as_str())
        {
            semver = vec![
                SemverDays { key: "semver-major-days", days: c.semver_major_days.as_ref() },
                SemverDays { key: "semver-minor-days", days: c.semver_minor_days.as_ref() },
                SemverDays { key: "semver-patch-days", days: c.semver_patch_days.as_ref() },
            ];
        }
        let default_days = cooldown.and_then(|c| c.default_days.as_ref());
        let days = default_days.map_or(IMPLICIT_COOLDOWN_DAYS, |d| d.value);
        // Whether a "default-days" that is long enough is written, which the advice to remove a period needs: the
        // message of the finding names the key.
        let written_long = default_days.is_some() && days >= min_days;
        // Dependabot reads a period that is not positive as not set: the kind of update waits for "default-days",
        // written or implicit. Such a period is short only when that is, or when it is not known (a value that is not
        // a number).
        let default_long = !invalid_default && days >= min_days;
        let is_short =
            |s: &SemverDays<'_>| s.days.is_some_and(|d| d.value < min_days && (d.value > 0 || !default_long));
        let mut short = false;
        let mut set = 0;
        for s in &semver {
            if s.days.is_some_and(|d| d.value > 0) {
                set += 1;
            }
            short = short || is_short(s);
        }

        // "default-days" is compared even when each kind of update has its own period. Dependabot uses it for an
        // update that is none of the three kinds: a version that it cannot read as SemVer, and a version whose major,
        // minor and patch numbers do not rise, like 1.0.0-rc.1 to 1.0.0 (cooldown_days_for of dependabot-core).
        let default_ok = invalid_default || days >= min_days;
        if default_ok && !short {
            return Ok(());
        }
        // what "default-days" is still for, in the message of an update that gives every kind a period
        let rest = if set > 0 && set == semver.len() {
            ". the three \"semver-*-days\" periods do not cover every update: Dependabot uses \"default-days\" for a version that is not SemVer and for one whose major, minor and patch numbers do not rise, such as a pre-release to its release"
        } else {
            ""
        };

        // The fix needs a number of days chosen by the user. There is no default on purpose.
        let option = "dependabot-cooldown.default-days".to_string();
        self.why = match fix_option {
            None => Some(NoFix {
                code: NoFixCode::OptionRequired,
                reason: "set the dependabot-cooldown option default-days to enable the fix, jactionlint does not choose a number of days".to_string(),
                option,
            }),
            Some(v) if (v as i64) < min_days || (v as i64) > MAX_COOLDOWN_DAYS => Some(NoFix {
                code: NoFixCode::OptionInvalid,
                reason: format!(
                    "the dependabot-cooldown option default-days must be between {min_days} and {MAX_COOLDOWN_DAYS} for the fix to use it"
                ),
                option,
            }),
            Some(_) => None,
        };
        let hint = if self.why.as_ref().is_some_and(|w| w.code == NoFixCode::OptionRequired) {
            ". set \"default-days\" in the \"dependabot-cooldown\" rule options of the configuration to turn on the --fix fix"
        } else {
            ""
        };

        // Without its period a kind of update waits for "default-days", which is advice only when that is long enough
        let remove = if written_long { ", or remove it so that \"default-days\" applies" } else { "" };
        for s in &semver {
            if let Some(d) = s.days
                && is_short(s)
            {
                let m = format!(
                    "\"cooldown.{}\" is {}, which is less than the minimum {min_days} days. set it to at least {min_days}{remove}{hint}",
                    s.key, d.value
                );
                self.report(d.pos, m);
            }
        }
        if default_ok {
            return Ok(());
        }

        match cooldown {
            None => {
                let m = format!(
                    "\"cooldown\" is not set in this update, so Dependabot applies its implicit cooldown of {IMPLICIT_COOLDOWN_DAYS} days. set \"cooldown.default-days\" to at least {min_days} to avoid updating to a version right after its release{hint}"
                );
                self.report(u.pos, m);
            }
            Some(c) => match &c.default_days {
                None => {
                    let m = format!(
                        "\"cooldown\" does not set \"default-days\", so Dependabot applies its implicit cooldown of {IMPLICIT_COOLDOWN_DAYS} days{rest}. set \"default-days\" to at least {min_days}{hint}"
                    );
                    self.report(c.pos, m);
                }
                Some(d) => {
                    let m = format!(
                        "\"cooldown.default-days\" is {}, which is less than the minimum {min_days} days{rest}. set it to at least {min_days}{hint}",
                        d.value
                    );
                    self.report(d.pos, m);
                }
            },
        }
        Ok(())
    }
}

impl DependabotRule for RuleDependabotCooldown {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

pub static FACTORY: DependabotRuleFactory = DependabotRuleFactory {
    name: ID,
    ids: &[ID],
    new: |ctx| {
        if !rule_enabled(ctx.config.as_deref(), ID) {
            return None;
        }
        Some(Box::new(RuleDependabotCooldown::new()))
    },
};
