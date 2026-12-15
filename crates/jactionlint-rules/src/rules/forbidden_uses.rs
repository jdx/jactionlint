//! The port of rule_forbidden_uses.go: the actions and reusable workflows which the "allow" and "deny" lists of the
//! configuration reject, and the container images which "images-allow" and "images-deny" reject: the image of
//! `container:` and `services:`, of `uses: docker://` and of `docker run`, `docker create` and `docker pull` in a
//! script. The rule does nothing without one of the lists.

use jactionlint_config::uses::UsesPattern;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Container, Exec, Job, Pos, Step, Str, Workflow, walk_steps};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::action::repo_of_url_uses;
use crate::rules::docker_cli::docker_images_of;
use crate::rules::image_ref::image_pattern_matches;
use crate::support::run_context::RunContext;

const ID: &str = "forbidden-uses";

/// `RuleForbiddenUses`.
pub struct RuleForbiddenUses {
    base: RuleBase,
    ctx: RunContext,
    allow: Vec<UsesPattern>,
    deny: Vec<UsesPattern>,
    images_allow: Vec<String>,
    images_deny: Vec<String>,
    /// Reads `uses: https://host/owner/repo@ref` as owner/repo@ref (the platform is Forgejo or Gitea).
    url_uses: bool,
}

impl RuleForbiddenUses {
    /// `newRuleForbiddenUses`: the rule for the lists, or `None` when all four are empty.
    pub fn new(
        allow: &[String],
        deny: &[String],
        images_allow: Vec<String>,
        images_deny: Vec<String>,
    ) -> Option<RuleForbiddenUses> {
        if allow.is_empty() && deny.is_empty() && images_allow.is_empty() && images_deny.is_empty() {
            return None;
        }
        Some(RuleForbiddenUses {
            base: RuleBase::new(ID, "Checks `uses:` against the allow and deny lists of the configuration"),
            ctx: RunContext::default(),
            allow: allow.iter().map(|s| UsesPattern::parse(s)).collect(),
            deny: deny.iter().map(|s| UsesPattern::parse(s)).collect(),
            images_allow,
            images_deny,
            url_uses: false,
        })
    }

    fn images_active(&self) -> bool {
        !self.images_allow.is_empty() || !self.images_deny.is_empty()
    }

    fn check_container(&mut self, c: Option<&Container>, what: &str) {
        let Some(img) = c.and_then(|c| c.image.as_ref()) else { return };
        if img.value.is_empty() || img.contains_expression() {
            return;
        }
        self.check_image(&img.value, img.pos, what);
    }

    /// `checkImage`: reports an image that the lists "images-deny" and "images-allow" do not accept.
    fn check_image(&mut self, r: &str, pos: Pos, what: &str) {
        if !self.images_active() || r.is_empty() || r.contains("${{") {
            return;
        }
        if let Some(p) = image_pattern_matches(&self.images_deny, r) {
            let msg = format!(
                "{what} {} is forbidden by pattern {} in the \"images-deny\" list of the \"forbidden-uses\" rule. remove it or change the configuration",
                go_quote(r),
                go_quote(p)
            );
            self.base.report_id(ID, pos, msg);
            return;
        }
        if self.images_allow.is_empty() {
            return;
        }
        if image_pattern_matches(&self.images_allow, r).is_none() {
            let msg = format!(
                "{what} {} is not allowed because it matches no pattern in the \"images-allow\" list of the \"forbidden-uses\" rule ({}). use an allowed one or add a pattern to the configuration",
                go_quote(r),
                quote_join(&self.images_allow)
            );
            self.base.report_id(ID, pos, msg);
        }
    }

    fn check(&mut self, uses: Option<&Str>) {
        let Some(uses) = uses else { return };
        let value = if self.url_uses { repo_of_url_uses(&uses.value) } else { uses.value.as_str() };
        let u = UsesRef::parse(value);
        if u.kind == UsesKind::Docker && !u.dynamic {
            let img = uses.value.strip_prefix("docker://").unwrap_or(&uses.value);
            self.check_image(img, uses.pos, "image");
            return;
        }
        if !u.is_repo() || u.dynamic {
            return;
        }
        if let Some(p) = self.deny.iter().find(|p| p.matches(&u)) {
            let msg = format!(
                "{} {} is forbidden by pattern {} in the \"deny\" list of the \"forbidden-uses\" rule. remove it or change the configuration",
                uses_noun(&u),
                go_quote(&uses.value),
                go_quote(p.as_str())
            );
            self.base.report_id(ID, uses.pos, msg);
            return;
        }
        if self.allow.is_empty() || self.allow.iter().any(|p| p.matches(&u)) {
            return;
        }
        let pats: Vec<String> = self.allow.iter().map(|p| p.as_str().to_string()).collect();
        let msg = format!(
            "{} {} is not allowed because it matches no pattern in the \"allow\" list of the \"forbidden-uses\" rule ({}). use an allowed one or add a pattern to the configuration",
            uses_noun(&u),
            go_quote(&uses.value),
            quote_join(&pats)
        );
        self.base.report_id(ID, uses.pos, msg);
    }
}

/// `usesNoun`: what a reference points to in a message.
fn uses_noun(u: &UsesRef) -> &'static str {
    if u.kind == UsesKind::ReusableWorkflow { "reusable workflow" } else { "action" }
}

/// `quoteJoin` (rule_required_actions.go): the values quoted, without duplicates, sorted and joined with ", ".
fn quote_join(vs: &[String]) -> String {
    let mut qs: Vec<String> = Vec::new();
    for v in vs {
        let q = go_quote(v);
        if !qs.contains(&q) {
            qs.push(q);
        }
    }
    qs.sort();
    qs.join(", ")
}

impl Pass for RuleForbiddenUses {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        if let Some(img) = n.action.as_ref().and_then(|a| a.runs.as_ref()).and_then(|r| r.image.as_ref())
            && let Some(r) = img.value.strip_prefix("docker://")
        {
            self.check_image(r, img.pos, "image");
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        if let Some(c) = &n.workflow_call {
            self.check(c.uses.as_ref());
        }
        walk_steps(n.steps.as_deref().unwrap_or_default(), &mut |s: &Step| {
            if let Some(Exec::Action(a)) = &s.exec {
                self.check(a.uses.as_ref());
            }
        });
        if self.images_active() {
            self.check_container(n.container.as_ref(), "container image");
            if let Some(services) = n.services.as_ref().and_then(|s| s.value.as_ref()) {
                let mut ids: Vec<&String> = services.keys().collect();
                ids.sort();
                for id in ids {
                    self.check_container(Some(&services[id].container), &format!("image of service {}", go_quote(id)));
                }
            }
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    /// Checks the images of `docker run` and the like in a script.
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if !self.images_active() {
            return Ok(());
        }
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        for c in &a.script.commands {
            if let Some(img) = docker_images_of(c) {
                let pos = a.pos(img.word.loc.offset);
                self.check_image(&img.reference, pos, &format!("image of {}", go_quote(&img.command)));
            }
        }
        Ok(())
    }
}

impl Rule for RuleForbiddenUses {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "forbidden-uses",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let Some(cfg) = env.config.as_deref() else { return Vec::new() };
        if !cfg.rule_enabled(ID) {
            return Vec::new();
        }
        let opt = |name: &str| cfg.rule_option_strings(ID, name).unwrap_or_default();
        let Some(mut r) = RuleForbiddenUses::new(&opt("allow"), &opt("deny"), opt("images-allow"), opt("images-deny"))
        else {
            return Vec::new();
        };
        r.url_uses = cfg.allows_url_uses();
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
