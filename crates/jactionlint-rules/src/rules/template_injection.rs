//! The port of rule_template_injection.go: the `${{ }}` expansions in scripts which the check of the expression rule
//! does not cover: objects which hold attacker controlled properties, environment variables which are set from
//! attacker controlled properties, and every other expansion. Expansions of the properties which are known to be
//! attacker controlled are reported by the expression rule because it already checks every expression.
//!
//! The rule has no factory of its own: the factory "expression" creates it with the expression rule ([`new_rule`]),
//! and its findings are of the kind "expression".
//!
//! v2 keeps the workflow and the job in the rule between the callbacks. The port judges every job and step in
//! `visit_workflow_pre`, where it holds the workflow, in the order the visitor would visit them.

pub mod agent_actions;
pub mod context;
pub mod fix;
pub mod shell_scan;
pub mod sinks;

use std::cell::RefCell;
use std::collections::HashMap;

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

pub use self::context::{CtxRef, TiContext, TiTier, expr_context_refs, ti_enabled};
pub use self::fix::{TiFixInput, TiFixPlan, plan_template_injection_fixes};
pub use self::sinks::{InjectionSink, code_strings_of, is_code_exec_input};
use crate::pass::{Pass, VisitResult};
use crate::rule::{Rule, RuleBase, RuleEnv};
use crate::rules::triggers_util::rule_enabled;
use crate::support::exprs::scan_exprs;
use crate::support::source::SourceIndex;

const ID: &str = "template-injection";

/// `RuleTemplateInjection`.
pub struct RuleTemplateInjection {
    base: RuleBase,
    src: SourceIndex,
}

/// `NewRuleTemplateInjection`: the rule which the factory "expression" returns with the expression rule. The source
/// of the file gives the exact positions of the tokens of a string which spans several lines.
pub fn new_rule(env: &RuleEnv<'_>) -> Box<dyn Rule> {
    Box::new(RuleTemplateInjection {
        // the findings are of the same kind as the ones of the expression rule
        base: RuleBase::new(
            "expression",
            "Checks for ${{ }} expansions in scripts which let attacker controlled text become code",
        ),
        src: SourceIndex::new(env.src),
    })
}

impl RuleTemplateInjection {
    /// `reportSinks`: reports the attacker controlled expressions in the strings that are read as command lines by
    /// docker or a shell, or as the prompt or the arguments of an AI agent.
    fn report_sinks(&mut self, wf: &Workflow, ctx: &TiContext<'_>, sinks: &[InjectionSink<'_>]) {
        if sinks.is_empty() || !rule_enabled(&self.base, ID) {
            return;
        }
        for s in sinks {
            for sp in scan_exprs(s.s) {
                if let Some(h) = ctx.sink_hit_of(&sp) {
                    let pos = sp.tok_pos(Some(&self.src), s.s, h.r.node.token());
                    let mut msg = h.message(&sp.src, s);
                    let note = wf.caller_warning();
                    if !note.is_empty() {
                        msg = format!("{msg}. {note}");
                    }
                    self.base.report_id(ID, pos, msg);
                }
            }
        }
    }

    fn visit_job(&mut self, wf: &Workflow, job: &Job) {
        // VisitJobPre
        let ctx = TiContext {
            wf: Some(wf),
            job: Some(job),
            outsider_text: ti_enabled(self.base.config(), TiTier::Input),
            ..Default::default()
        };
        self.report_sinks(wf, &ctx, &sinks::job_sinks(job));
        // the matrix of this job is looked at once
        let matrix = RefCell::new(HashMap::new());
        for s in job.steps.iter().flatten() {
            self.visit_step(wf, job, s, &matrix);
        }
    }

    /// The step and the steps of a `parallel` group in it, as the visitor visits them.
    fn visit_step(&mut self, wf: &Workflow, job: &Job, step: &Step, matrix: &RefCell<HashMap<String, bool>>) {
        self.check_step(wf, job, step, matrix);
        if let Some(Exec::Parallel(p)) = &step.exec {
            for s in p.steps.iter().flatten() {
                self.visit_step(wf, job, s, matrix);
            }
        }
    }

    /// `VisitStep`.
    fn check_step(&mut self, wf: &Workflow, job: &Job, step: &Step, matrix: &RefCell<HashMap<String, bool>>) {
        if !rule_enabled(&self.base, ID) {
            return;
        }
        let cfg = self.base.config();
        let ctx = TiContext {
            wf: Some(wf),
            job: Some(job),
            step: Some(step),
            matrix: Some(matrix),
            outsider_text: ti_enabled(cfg, TiTier::Input),
        };
        self.report_sinks(wf, &ctx, &sinks::step_sinks(step));
        for code in code_strings_of(step) {
            let mut plan: Option<TiFixPlan> = None;
            for sp in scan_exprs(code.s) {
                let cl = ctx.classify(&sp);
                // The expression rule reports a direct property (the class has no reference then). One which it did
                // not report, like github.event.issue['Title'], which match_untrusted reads case-insensitively, is
                // ours.
                let Some(r) = &cl.r else { continue };
                if cl.tier == TiTier::None || !ti_enabled(self.base.config(), cl.tier) {
                    continue;
                }
                let plan = plan.get_or_insert_with(|| {
                    plan_template_injection_fixes(&TiFixInput {
                        idx: &self.src,
                        ctx: &ctx,
                        cfg: self.base.config(),
                        s: code.s,
                        run: code.run,
                    })
                });
                let pos = sp.tok_pos(Some(&self.src), code.s, r.node.token());
                let name = go_quote(&r.display(&sp.src));
                let source = go_quote(&cl.source);
                let mut msg = match cl.tier {
                    TiTier::Direct => format!(
                        "{name} is potentially untrusted. avoid using it directly in inline scripts. instead, pass it through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details"
                    ),
                    TiTier::Subtree => format!(
                        "{name} includes potentially untrusted properties such as {source}. avoid expanding it in inline scripts. instead, pass the properties you need through environment variables"
                    ),
                    TiTier::Env => format!(
                        "environment variable {name} holds the potentially untrusted input {source}. expanding it with ${{{{ }}}} in an inline script is as dangerous as using the input directly. instead, read it as a variable of the shell"
                    ),
                    TiTier::Input => format!(
                        "{name} is {}, which is not validated and can hold shell syntax. avoid using it directly in inline scripts. instead, pass it through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details",
                        cl.source
                    ),
                    TiTier::Trusted => format!(
                        "{name} is expanded with ${{{{ }}}} into an inline script. its value is not controlled by an attacker, but an expansion in a script is easy to get wrong when the script changes. instead, read it as a variable of the shell"
                    ),
                    _ => format!(
                        "{name} is expanded with ${{{{ }}}} into an inline script, so a value with shell syntax changes what the script does. instead, pass it through an environment variable and read it as a variable of the shell"
                    ),
                };
                let note = wf.caller_warning();
                if !note.is_empty() {
                    msg = format!("{msg}. {note}");
                }
                let e = self.base.error_id_at(ID, pos, msg);
                e.kind = "expression".to_string();
                e.retired_id = cl.tier.retired_id().to_string();
                plan.apply(e, sp.start);
            }
        }
    }
}

impl Pass for RuleTemplateInjection {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            self.visit_job(n, j);
        }
        Ok(())
    }
}

impl Rule for RuleTemplateInjection {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

#[cfg(test)]
mod tests;
