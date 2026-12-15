//! The port of rule_typosquat_uses.go: actions whose "owner/repo" is one typo away from a popular action of another
//! owner, like "action/checkout" instead of "actions/checkout". An attacker can register the misspelled account and
//! serve malicious code to everyone who copied the typo.

use std::sync::OnceLock;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_data::popular_actions::popular_actions;
use jactionlint_workflow::ast::{Exec, Job, Step, Str, walk_steps};
use jactionlint_workflow::uses::UsesRef;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;

const ID: &str = "typosquat-uses";

/// `popularActionSlugs`: the "owner/repo" of the popular actions, lower-cased. v2 builds it from a Go map, so the
/// order (which decides the popular action a typo is reported against, when it is near two) is random there; here
/// it is the sorted order of the data.
fn popular_action_slugs() -> &'static [String] {
    static SLUGS: OnceLock<Vec<String>> = OnceLock::new();
    SLUGS.get_or_init(|| {
        let mut ret: Vec<String> = Vec::new();
        for (spec, _) in popular_actions() {
            let mut slug = spec.split_once('@').map_or(*spec, |(s, _)| s);
            if let Some(i) = slug.find('/')
                && let Some(j) = slug[i + 1..].find('/')
            {
                slug = &slug[..i + 1 + j];
            }
            let slug = go_to_lower(slug);
            if !ret.contains(&slug) {
                ret.push(slug);
            }
        }
        ret
    })
}

/// `RuleTyposquatUses`.
pub struct RuleTyposquatUses {
    base: RuleBase,
    /// The slugs ("owner/repo") which are never reported, lower-cased.
    allow: Vec<String>,
}

impl RuleTyposquatUses {
    /// `NewRuleTyposquatUses`.
    pub fn new(allow: &[String]) -> RuleTyposquatUses {
        RuleTyposquatUses {
            base: RuleBase::new(ID, "Checks for actions which look like a typo of a popular action"),
            allow: allow.iter().map(|a| go_to_lower(a.trim())).collect(),
        }
    }

    fn check(&mut self, uses: Option<&Str>) {
        let Some(uses) = uses else { return };
        let u = UsesRef::parse(&uses.value);
        if !u.is_repo() || u.dynamic {
            return;
        }
        let slug = go_to_lower(&format!("{}/{}", u.owner, u.repo));
        if u.owner.len() < 3 {
            return;
        }
        if self.allow.contains(&slug) {
            return;
        }
        let popular = popular_action_slugs();
        if popular.contains(&slug) {
            return; // A popular action itself, however close to another one
        }
        for p in popular {
            let owner = p.split_once('/').map_or(p.as_str(), |(o, _)| o);
            if slug.starts_with(&format!("{owner}/")) {
                continue; // The owner is right: a wrong repository name fails to resolve
            }
            if within_one_edit(&slug, p) {
                let msg = format!(
                    "{} looks like a typo of the popular action {}, which belongs to another account. a typosquatted account can serve malicious code. check the name; to accept it as is, add {} to the \"allow\" option of the \"typosquat-uses\" rule",
                    go_quote(&format!("{}/{}", u.owner, u.repo)),
                    go_quote(p),
                    go_quote(&slug)
                );
                self.base.report_id(ID, uses.pos, msg);
                return;
            }
        }
    }
}

/// `withinOneEdit`: whether `b` is one edit away from `a`: one character inserted, removed or substituted, or two
/// neighboring characters swapped. Equal strings are not.
pub fn within_one_edit(a: &str, b: &str) -> bool {
    if a == b {
        return false;
    }
    let (mut ra, mut rb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ra.len() > rb.len() {
        std::mem::swap(&mut ra, &mut rb);
    }
    if rb.len() - ra.len() > 1 {
        return false;
    }
    let mut i = 0;
    while i < ra.len() && ra[i] == rb[i] {
        i += 1;
    }
    if ra.len() == rb.len() {
        if i + 1 < ra.len() && ra[i] == rb[i + 1] && ra[i + 1] == rb[i] && ra[i + 2..] == rb[i + 2..] {
            return true; // Swapped
        }
        return ra.get(i + 1..).unwrap_or_default() == rb.get(i + 1..).unwrap_or_default(); // Substituted
    }
    ra[i..] == rb[i + 1..] // Inserted
}

impl Pass for RuleTyposquatUses {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(c) = &n.workflow_call {
            self.check(c.uses.as_ref());
        }
        walk_steps(n.steps.as_deref().unwrap_or_default(), &mut |s: &Step| {
            if let Some(Exec::Action(a)) = &s.exec {
                self.check(a.uses.as_ref());
            }
        });
        Ok(())
    }
}

impl Rule for RuleTyposquatUses {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "typosquat-uses",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let cfg = config_or_default(env.config.as_deref());
        if !cfg.rule_enabled(ID) {
            return Vec::new();
        }
        vec![Box::new(RuleTyposquatUses::new(&cfg.rule_option_strings(ID, "allow").unwrap_or_default()))]
    },
};

#[cfg(test)]
mod tests;
