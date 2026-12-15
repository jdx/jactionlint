//! The port of rule_self_repository.go: `uses: ./path`, for which the self-repository form `uses: $/path` is better.
//! Both name an action or a reusable workflow of the repository running the workflow, but `./path` is looked up in
//! the workspace at run time, where an earlier step can have put something else, and a policy that requires pinning
//! cannot tell it apart from an arbitrary directory. `$/` always resolves to the commit that runs the workflow.
//!
//! The fix is unsafe: `$/` needs runner 2.336.0 or newer, actionlint 1.7.12 and older reject it, and when a step
//! replaces the workspace with another checkout `./` and `$/` are not the same code.

use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Fix, NoFix, NoFixCode};
use jactionlint_workflow::ast::{Exec, Job, Step, Str};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::source::SourceIndex;

const ID: &str = "self-repository";

/// `RuleSelfRepository`.
pub struct RuleSelfRepository {
    base: RuleBase,
    /// The source of the file, to attach fixes. Without it the findings have no fix.
    src: Option<Vec<u8>>,
    idx: Option<SourceIndex>,
}

impl RuleSelfRepository {
    /// `NewRuleSelfRepository`.
    pub fn new(src: Option<Vec<u8>>) -> RuleSelfRepository {
        RuleSelfRepository {
            base: RuleBase::new(
                ID,
                "Checks that actions and reusable workflows of the same repository are referenced as \"$/path\" instead of \"./path\"",
            ),
            src,
            idx: None,
        }
    }

    fn enabled(&self) -> bool {
        config_or_default(self.base.config()).rule_enabled(ID)
    }

    fn check(&mut self, u: Option<&Str>, workflow_call: bool) {
        let Some(u) = u else { return };
        let Some(rest) = u.value.strip_prefix("./") else { return };
        let suggested = format!("$/{rest}");
        let msg = if workflow_call {
            // A reusable workflow is resolved before any step runs, so nothing can replace it
            format!(
                "{} is a path that cannot be told apart from an arbitrary directory by a policy that requires pinning. use the self-repository syntax {}, which names the reusable workflow of this repository at the commit running the workflow",
                go_quote(&u.value),
                go_quote(&suggested)
            )
        } else {
            format!(
                "{} is looked up in the workspace at run time, where an earlier step can replace it. use the self-repository syntax {} which always refers to the commit running the workflow",
                go_quote(&u.value),
                go_quote(&suggested)
            )
        };
        let no_fix = NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the value is not written in a way the fix can edit exactly (quoted with an escape, an anchor or a folded scalar), write the \"$/\" form by hand".to_string(),
            option: String::new(),
        };
        let Some(src) = &self.src else {
            self.base.report_id(ID, u.pos, msg);
            self.base.no_fix_last(no_fix);
            return;
        };
        let idx = self.idx.get_or_insert_with(|| SourceIndex::new(src));
        match idx.self_repository_edit(u.pos) {
            Some(edit) => {
                let fix = Fix {
                    description: "Use the self-repository syntax \"$/\" (needs runner 2.336.0 or newer; actionlint 1.7.12 and older reject it)".to_string(),
                    unsafe_: true,
                    edits: vec![edit],
                };
                self.base.report_with_fix(ID, u.pos, msg, Some(fix));
            }
            None => {
                self.base.report_id(ID, u.pos, msg);
                self.base.no_fix_last(no_fix);
            }
        }
    }
}

impl Pass for RuleSelfRepository {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if !self.enabled() {
            return Ok(());
        }
        if let Some(Exec::Action(a)) = &n.exec {
            self.check(a.uses.as_ref(), false);
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.enabled() {
            return Ok(());
        }
        if let Some(c) = &n.workflow_call {
            self.check(c.uses.as_ref(), true);
        }
        Ok(())
    }
}

impl Rule for RuleSelfRepository {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "self-repository",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        // The source is kept only when the rule can report something: it is off unless the configuration enables it
        let src = config_or_default(env.config.as_deref()).rule_enabled(ID).then(|| env.src.to_vec());
        vec![Box::new(RuleSelfRepository::new(src))]
    },
};

#[cfg(test)]
mod tests;
