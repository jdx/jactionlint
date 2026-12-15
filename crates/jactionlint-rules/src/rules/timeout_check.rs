//! The port of rule_timeout_check.go: `timeout-minutes` of jobs, which the configuration can require and bound.
//! https://docs.github.com/en/actions/writing-workflows/workflow-syntax-for-github-actions#jobsjob_idtimeout-minutes

use std::collections::HashMap;

use jactionlint_core::gofmt::go_format_float;
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_fix::source::SrcDoc;
use jactionlint_workflow::ast::{Job, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::runner_label::config_or_default;
use crate::rules::ubuntu_slim_limits::{UBUNTU_SLIM_MAX_TIMEOUT_MINUTES, runs_only_on_ubuntu_slim};

/// `RuleTimeoutCheck`: checks "timeout-minutes" of jobs. The rule IDs missing-timeout and timeout-too-long are
/// configured in "rules".
pub struct RuleTimeoutCheck {
    base: RuleBase,
    /// The content of the file, which the fix edits.
    src: Vec<u8>,
    /// Where the fix adds "timeout-minutes" to each job which may need it, by the position of the job (`locateJob` of
    /// the `srcDoc` of v2, found when the workflow is entered): `None` for a job which is not written in the block
    /// style. The map is `None` when the source has a line break the helpers do not understand.
    sites: Option<HashMap<(usize, usize), Option<JobSite>>>,
}

/// What [`SrcDoc::insert_after_line`] needs to add a line to a job: the end of the line after which it goes, the line
/// break and the indentation of the keys of the job.
#[derive(Clone, Copy)]
struct JobSite {
    at: usize,
    eol: &'static str,
    body_indent: usize,
}

impl RuleTimeoutCheck {
    /// `NewRuleTimeoutCheck`, with the content of the file for the fix.
    pub fn new(src: &[u8]) -> RuleTimeoutCheck {
        RuleTimeoutCheck {
            src: src.to_vec(),
            base: RuleBase::new(
                "timeout-check",
                "Checks that timeout-minutes is set at jobs and does not exceed the configured maximum (opt-in by config)",
            ),
            sites: None,
        }
    }

    /// `fixMinutes`: the timeout-minutes to add to a job. There is deliberately no built-in number: the fix is only
    /// offered when "default-minutes" of missing-timeout is configured. The value is lowered to the maximum of
    /// timeout-too-long, when that is set, and to 15 on a job that runs only on ubuntu-slim.
    fn fix_minutes(&self, n: &Job) -> Option<i64> {
        let cfg = config_or_default(self.base.config());
        let v = cfg.rule_option_number("missing-timeout", "default-minutes")?;
        if v < 1.0 {
            return None;
        }
        let mut minutes = v as i64;
        if cfg.rule_enabled("timeout-too-long")
            && let Some(max) = cfg.rule_option_number("timeout-too-long", "max")
            && max >= 1.0
            && minutes as f64 > max
        {
            minutes = max as i64;
        }
        // GitHub ends a job on a single-CPU runner after 15 minutes: a longer timeout would be reported by
        // ubuntu-slim-limits
        if minutes > UBUNTU_SLIM_MAX_TIMEOUT_MINUTES && runs_only_on_ubuntu_slim(n) {
            minutes = UBUNTU_SLIM_MAX_TIMEOUT_MINUTES;
        }
        Some(minutes)
    }

    /// `fixMissing`: the fix adding "timeout-minutes" to the job, or the reason why there is none.
    fn fix_missing(&self, n: &Job) -> (Option<Fix>, Option<NoFix>) {
        let Some(minutes) = self.fix_minutes(n) else {
            let set = config_or_default(self.base.config())
                .rule_option_number("missing-timeout", "default-minutes")
                .is_some();
            if set {
                return (
                    None,
                    Some(NoFix {
                        code: NoFixCode::OptionInvalid,
                        reason: "the missing-timeout option default-minutes must be at least 1 for the fix to add timeout-minutes".to_string(),
                        option: "missing-timeout.default-minutes".to_string(),
                    }),
                );
            }
            return (
                None,
                Some(NoFix {
                    code: NoFixCode::OptionRequired,
                    reason: "set the missing-timeout option default-minutes to enable the fix, jactionlint does not choose a timeout".to_string(),
                    option: "missing-timeout.default-minutes".to_string(),
                }),
            );
        };
        let Some(sites) = &self.sites else { return (None, None) };
        let Some(site) = sites.get(&(n.pos.line, n.pos.col)).copied().flatten() else {
            return (
                None,
                Some(NoFix {
                    code: NoFixCode::UnsupportedShape,
                    reason: "the job is not written in the block style, so timeout-minutes cannot be added to it"
                        .to_string(),
                    option: String::new(),
                }),
            );
        };
        let new_text = format!("{}{}timeout-minutes: {minutes}", site.eol, " ".repeat(site.body_indent));
        (
            Some(Fix {
                description: format!("Add timeout-minutes: {minutes}"),
                unsafe_: false,
                edits: vec![TextEdit { start: site.at, end: site.at, new_text }],
            }),
            None,
        )
    }
}

/// `allStepsHaveTimeout`: whether the job has steps and every one of them sets "timeout-minutes". A value given by an
/// expression counts as set. This is the exception of ghalint policy 012. It does not bound the whole job: GitHub
/// does not apply the timeout of a step to setting up the job, to the post step of an action or to completing the job.
fn all_steps_have_timeout(n: &Job) -> bool {
    let steps = n.steps.as_deref().unwrap_or_default();
    !steps.is_empty() && steps.iter().all(|s| s.timeout_minutes.is_some())
}

impl Pass for RuleTimeoutCheck {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.sites = None;
        let Some(d) = SrcDoc::new(&self.src) else { return Ok(()) };
        let mut sites = HashMap::new();
        if config_or_default(self.base.config()).rule_enabled("missing-timeout") {
            for j in n.jobs.iter().flat_map(|m| m.values()) {
                if j.timeout_minutes.is_some() || j.workflow_call.is_some() {
                    continue;
                }
                let site = d.locate_job(j).map(|site| JobSite {
                    at: d.lines[site.after].end,
                    eol: d.eol(site.after),
                    body_indent: site.body_indent,
                });
                sites.insert((j.pos.line, j.pos.col), site);
            }
        }
        self.sites = Some(sites);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let cfg = config_or_default(self.base.config());
        let required = cfg.rule_enabled("missing-timeout");
        let mut max_minutes = 0.0;
        if cfg.rule_enabled("timeout-too-long") {
            max_minutes = cfg.rule_option_number("timeout-too-long", "max").unwrap_or(0.0);
        }
        if !required && max_minutes <= 0.0 {
            return Ok(());
        }

        if n.workflow_call.is_some() {
            // Jobs calling a reusable workflow do not support timeout-minutes
            return Ok(());
        }

        let Some(t) = &n.timeout_minutes else {
            if required {
                let steps_bounded = all_steps_have_timeout(n);
                if steps_bounded && cfg.rule_option_bool("missing-timeout", "accept-step-timeouts").unwrap_or(false) {
                    return Ok(());
                }
                let mut msg = "\"timeout-minutes\" is not set at this job. Set it to avoid wasting runner minutes when the job hangs".to_string();
                if cfg.rule_option_number("missing-timeout", "default-minutes").is_none() {
                    msg += ". Set \"default-minutes\" in the \"missing-timeout\" rule options of the configuration to turn on the --fix fix";
                }
                if steps_bounded {
                    msg += ". Every step sets \"timeout-minutes\", which does not cover setting up the job or the post steps of actions. Set \"accept-step-timeouts\" in the \"missing-timeout\" rule options of the configuration to accept a job like this";
                }
                let (fix, no_fix) = self.fix_missing(n);
                self.base.report_with_fix("missing-timeout", n.pos, msg, fix);
                if let Some(nf) = no_fix {
                    self.base.no_fix_last(nf);
                }
            }
            return Ok(());
        };

        // The value is not known when it is an expression
        if t.expression.is_none() && max_minutes > 0.0 && t.value > max_minutes {
            self.base.report_id(
                "timeout-too-long",
                t.pos,
                format!(
                    "\"timeout-minutes\" is {}, which is greater than the maximum {} minutes allowed by the configuration",
                    go_format_float(t.value),
                    go_format_float(max_minutes)
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleTimeoutCheck {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "timeout-check",
    ids: &["missing-timeout", "timeout-too-long"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| vec![Box::new(RuleTimeoutCheck::new(env.src))],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::runner_label::{lint_with, test_config};

    fn testdata(name: &str) -> String {
        std::fs::read_to_string(format!("{}/../../testdata/timeout_check/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn lint(src: &str, cfg: &str) -> Vec<jactionlint_core::Error> {
        lint_with(&[&FACTORY], test_config(cfg), None, src)
    }

    #[test]
    fn timeout_check() {
        let src = testdata("required.yaml");
        let cases: &[(&str, &str, &[&str])] = &[
            ("the correctness profile does not require the key", "profile: correctness\n", &[]),
            (
                "default profile requires the key",
                "profile: default\n",
                &[r#""timeout-minutes" is not set at this job"#],
            ),
            ("the rule can be turned off", "rules:\n  missing-timeout: off\n", &[]),
            ("required", "rules:\n  missing-timeout: error\n", &[r#""timeout-minutes" is not set at this job"#]),
            (
                "required with max",
                "rules:\n  missing-timeout: error\n  timeout-too-long: {max: 30}\n",
                &[
                    r#""timeout-minutes" is not set at this job"#,
                    r#""timeout-minutes" is 45, which is greater than the maximum 30 minutes"#,
                ],
            ),
            (
                "max only does not require the key",
                "rules:\n  missing-timeout: off\n  timeout-too-long: {max: 30}\n",
                &[r#""timeout-minutes" is 45, which is greater than the maximum 30 minutes"#],
            ),
            ("max equal to value is allowed", "rules:\n  missing-timeout: off\n  timeout-too-long: {max: 45}\n", &[]),
        ];
        for (what, cfg, want) in cases {
            let errs = lint(&src, cfg);
            assert_eq!(errs.len(), want.len(), "{what}: {errs:?}");
            for (e, w) in errs.iter().zip(*want) {
                assert_eq!(e.kind, "timeout-check");
                assert!(e.message.contains(w), "{what}: {w:?} is not in {:?}", e.message);
            }
        }
    }

    #[test]
    fn error_positions() {
        let errs =
            lint(&testdata("required.yaml"), "rules:\n  missing-timeout: error\n  timeout-too-long: {max: 30}\n");
        assert_eq!(errs.len(), 2);
        assert_eq!((errs[0].line, errs[0].column), (3, 3));
        assert_eq!(errs[1].line, 14);
    }

    #[test]
    fn step_timeouts() {
        let src = testdata("step_timeouts.yaml");
        const HINT: &str = r#"Every step sets "timeout-minutes""#;
        let cases: &[(&str, &[usize], &[bool])] = &[
            ("profile: default\n", &[3, 10, 15, 21], &[true, true, false, false]),
            ("profile: pedantic\n", &[3, 10, 15, 21], &[true, true, false, false]),
            (
                "profile: default\nrules:\n  missing-timeout:\n    accept-step-timeouts: true\n",
                &[15, 21],
                &[false, false],
            ),
            (
                "profile: default\nrules:\n  missing-timeout:\n    accept-step-timeouts: false\n",
                &[3, 10, 15, 21],
                &[true, true, false, false],
            ),
        ];
        for (cfg, lines, hints) in cases {
            let errs = lint(&src, cfg);
            let have: Vec<usize> = errs.iter().map(|e| e.line).collect();
            assert_eq!(have, *lines, "{cfg}");
            let have: Vec<bool> = errs.iter().map(|e| e.message.contains(HINT)).collect();
            assert_eq!(have, *hints, "{cfg}");
        }
    }

    #[test]
    fn no_fix_reasons() {
        let src = testdata("required.yaml");
        let errs = lint(&src, "profile: default\n");
        let nf = errs[0].no_fix.as_ref().unwrap();
        assert_eq!((nf.code, nf.option.as_str()), (NoFixCode::OptionRequired, "missing-timeout.default-minutes"));
        let errs = lint(&src, "profile: default\nrules:\n  missing-timeout:\n    default-minutes: 0\n");
        if let Some(e) = errs.first() {
            assert_eq!(e.no_fix.as_ref().map(|n| n.code), Some(NoFixCode::OptionInvalid));
        }
    }

    /// The fix adds the key after runs-on, at the indentation of the job, with the line breaks of the file, and a job
    /// in the flow style has the reason instead.
    #[test]
    fn fix_edits() {
        const CFG: &str = "rules:\n  missing-timeout:\n    default-minutes: 30\n";
        let src = "on: push\r\njobs:\r\n  a:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: echo\r\n  b: {runs-on: ubuntu-latest, steps: [{run: echo}]}\r\n";
        let errs = lint(src, CFG);
        assert_eq!(errs.len(), 2, "{errs:?}");
        let f = errs[0].fix.as_ref().unwrap();
        assert_eq!((f.description.as_str(), f.unsafe_), ("Add timeout-minutes: 30", false));
        let at = src.find("ubuntu-latest\r\n").unwrap() + "ubuntu-latest".len();
        assert_eq!(f.edits, vec![TextEdit { start: at, end: at, new_text: "\r\n    timeout-minutes: 30".into() }]);
        assert!(errs[1].fix.is_none());
        assert_eq!(errs[1].no_fix.as_ref().map(|n| n.code), Some(NoFixCode::UnsupportedShape));
        // A job on ubuntu-slim gets at most 15 minutes
        let errs = lint("on: push\njobs:\n  a:\n    runs-on: ubuntu-slim\n    steps:\n      - run: echo\n", CFG);
        assert_eq!(errs[0].fix.as_ref().unwrap().description, "Add timeout-minutes: 15");
    }
}
