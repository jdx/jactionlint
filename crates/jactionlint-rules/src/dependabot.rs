//! The interface of the rules of Dependabot configurations (dependabot.go): the counterpart of [`Pass`](crate::Pass)
//! and [`Rule`](crate::Rule) for `.github/dependabot.yml`, the visitor and the factories of the built-in rules. The
//! syntax errors ("dependabot-syntax") are reported by the parser of jactionlint-dependabot, not by a rule.

pub mod source;

use std::sync::{Arc, OnceLock};

use jactionlint_config::Config;
use jactionlint_core::time::Instant;
use jactionlint_dependabot::{Dependabot, DependabotUpdate};
use jactionlint_workflow::graph::CallGraph;

use crate::pass::{DebugLog, VisitResult};
use crate::rule::RuleBase;

/// The callbacks of a traversal of a Dependabot configuration (`DependabotPass`). Every method does nothing by
/// default.
pub trait DependabotPass {
    /// Called for the root node before its children.
    fn visit_dependabot_pre(&mut self, _node: &Dependabot) -> VisitResult {
        Ok(())
    }
    /// Called for each item of "updates".
    fn visit_dependabot_update(&mut self, _node: &DependabotUpdate) -> VisitResult {
        Ok(())
    }
    /// Called for the root node after its children.
    fn visit_dependabot_post(&mut self, _node: &Dependabot) -> VisitResult {
        Ok(())
    }
}

/// A rule of Dependabot configurations (`DependabotRule`), which reports findings into its [`RuleBase`].
pub trait DependabotRule: DependabotPass {
    fn base(&self) -> &RuleBase;
    fn base_mut(&mut self) -> &mut RuleBase;
}

/// `DependabotVisitor`: calls every pass at the root, at each item of "updates" and at the root again.
#[derive(Default)]
pub struct DependabotVisitor<'p> {
    passes: Vec<&'p mut dyn DependabotPass>,
    dbg: Option<DebugLog>,
}

impl<'p> DependabotVisitor<'p> {
    pub fn new() -> DependabotVisitor<'p> {
        DependabotVisitor { passes: Vec::new(), dbg: None }
    }

    /// `AddPass`.
    pub fn add_pass(&mut self, p: &'p mut dyn DependabotPass) {
        self.passes.push(p);
    }

    /// `EnableDebug`.
    pub fn enable_debug(&mut self, log: DebugLog) {
        self.dbg = Some(log);
    }

    /// `Visit`.
    pub fn visit(&mut self, n: &Dependabot) -> VisitResult {
        let t = Instant::now();
        for p in self.passes.iter_mut() {
            p.visit_dependabot_pre(n)?;
        }
        for u in n.updates() {
            for p in self.passes.iter_mut() {
                p.visit_dependabot_update(u)?;
            }
        }
        for p in self.passes.iter_mut() {
            p.visit_dependabot_post(n)?;
        }
        if let Some(d) = &self.dbg {
            let what = format!("Visiting {} updates", n.updates().len());
            d(&format!("[DependabotVisitor] {what} took {}ms\n", t.elapsed().as_millis()));
        }
        Ok(())
    }
}

/// What the constructors of the built-in rules need (`dependabotRuleContext`).
pub struct DependabotRuleContext<'a> {
    pub path: &'a str,
    /// The root of the repository which has the configuration, if any (`project`).
    pub project_root: Option<&'a str>,
    /// The call graph of that repository, whose action files the rule dependabot-missing-actions-update reads
    /// (`Project.ActionFiles`).
    pub graph: Option<&'a CallGraph>,
    pub config: Option<Arc<Config>>,
    /// The content of the file. Rules with an automatic fix compute byte offsets from it.
    pub src: &'a [u8],
}

/// Creates one rule implementation for Dependabot configurations (`dependabotRuleFactory`). It returns `None` when
/// the rule is not needed for the file.
pub struct DependabotRuleFactory {
    /// The name of the rule, the kind of its findings.
    pub name: &'static str,
    /// The rule IDs it reports. Each must be in the registry of jactionlint-config.
    pub ids: &'static [&'static str],
    pub new: fn(&DependabotRuleContext<'_>) -> Option<Box<dyn DependabotRule>>,
}

/// `dependabotRuleFactories`: the built-in rules in the order they are applied (the order of the `init` functions of
/// their files in v2).
pub fn factories() -> &'static [&'static DependabotRuleFactory] {
    static F: OnceLock<Vec<&'static DependabotRuleFactory>> = OnceLock::new();
    F.get_or_init(|| {
        vec![
            &crate::rules::dependabot_cooldown::FACTORY,
            &crate::rules::dependabot_execution::FACTORY,
            &crate::rules::dependabot_missing_actions_update::FACTORY,
            &crate::rules::dependabot_registry_credentials::FACTORY,
        ]
    })
}

/// `newDependabotRules`: the rules for one file.
pub fn new_dependabot_rules(ctx: &DependabotRuleContext<'_>) -> Vec<Box<dyn DependabotRule>> {
    factories().iter().filter_map(|f| (f.new)(ctx)).collect()
}

/// The configuration of a rule without one: the default configuration, as a nil `*Config` of v2.
pub(crate) fn or_default(cfg: Option<&Config>) -> &Config {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    cfg.unwrap_or_else(|| DEFAULT.get_or_init(Config::default))
}
