//! The port of rule_deprecated_runner_label.go: a warning ahead of the retirement of a GitHub-hosted runner label
//! (macos-14, ubuntu-22.04). The label still works until its day; from that day on unknown-runner-label reports it.

use std::time::SystemTime;

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_data::runner_labels::{Day, runner_label_retirement_of};
use jactionlint_workflow::ast::{Job, Matrix, Runner, Str};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::mutable_runner_label::matrix_labels;
use crate::rules::runner_label::config_or_default;

/// `RuleDeprecatedRunnerLabel`: warns ahead of the retirement of a GitHub-hosted runner label.
pub struct RuleDeprecatedRunnerLabel {
    base: RuleBase,
    /// The current time; `None` is the clock.
    now: Option<SystemTime>,
}

impl RuleDeprecatedRunnerLabel {
    pub fn new(now: Option<SystemTime>) -> RuleDeprecatedRunnerLabel {
        RuleDeprecatedRunnerLabel {
            base: RuleBase::new("deprecated-runner-label", "Checks for runner labels that GitHub is going to retire"),
            now,
        }
    }

    fn check(&mut self, l: &Str) {
        let Some(r) = runner_label_retirement_of(&l.value) else { return };
        if r.is_retired(Day::of(self.now.unwrap_or_else(SystemTime::now))) {
            return; // a label which is gone is reported by unknown-runner-label
        }
        let mut msg = format!("runner label {} is deprecated: GitHub retires it on {}", go_quote(&l.value), r.retired);
        if !r.note.is_empty() {
            msg += " and ";
            msg += r.note.strip_prefix("GitHub ").unwrap_or(r.note);
        }
        msg += &format!(". use {} instead ({})", r.use_text(), r.source);
        self.base.report_id("deprecated-runner-label", l.pos, msg);
    }
}

/// `runsOnSelfHosted`: whether the labels of runs-on have "self-hosted", also as a value of the matrix that one of
/// several labels selects (`[${{ matrix.pool }}, macos-14]`). When the matrix value is all of runs-on, each value makes
/// a job of its own, so "self-hosted" in it does not make the others self-hosted.
fn runs_on_self_hosted(r: &Runner, m: Option<&Matrix>) -> bool {
    let labels = r.labels.as_deref().unwrap_or_default();
    if labels.iter().any(|l| go_equal_fold(&l.value, "self-hosted")) {
        return true;
    }
    if r.labels_expr.is_some() || labels.len() < 2 {
        return false;
    }
    labels.iter().any(|l| matrix_labels(l, m).iter().any(|v| go_equal_fold(&v.value, "self-hosted")))
}

impl Pass for RuleDeprecatedRunnerLabel {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(runs_on) = &n.runs_on else { return Ok(()) };
        let m = n.strategy.as_ref().and_then(|s| s.matrix.as_ref());
        if runs_on_self_hosted(runs_on, m) {
            return Ok(()); // the other labels are labels of the runner pool
        }
        if let Some(e) = &runs_on.labels_expr {
            for l in matrix_labels(e, m) {
                self.check(&l);
            }
            return Ok(());
        }
        for l in runs_on.labels.iter().flatten() {
            if l.contains_expression() {
                for v in matrix_labels(l, m) {
                    self.check(&v);
                }
                continue;
            }
            self.check(l);
        }
        Ok(())
    }
}

impl Rule for RuleDeprecatedRunnerLabel {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "deprecated-runner-label",
    ids: &["deprecated-runner-label"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        if !config_or_default(env.config.as_deref()).rule_enabled("deprecated-runner-label") {
            return Vec::new();
        }
        vec![Box::new(RuleDeprecatedRunnerLabel::new(env.now))]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::runner_label::{lint_with, test_config, test_day};
    use jactionlint_data::runner_labels::{default_runner_os_compat, runner_label_retirements};

    fn runs_on(v: &str) -> String {
        format!("on: push\njobs:\n  j:\n    runs-on: {v}\n    steps:\n      - run: echo\n")
    }

    fn lint_at(day: &str, cfg: &str, src: &str) -> Vec<jactionlint_core::Error> {
        lint_with(&[&FACTORY], test_config(cfg), Some(test_day(day)), src)
    }

    #[test]
    fn retirement_table() {
        let mut seen = std::collections::HashSet::new();
        for r in runner_label_retirements() {
            assert!(r.label == r.label.to_lowercase() && seen.insert(r.label), "{}", r.label);
            let retired = r.retired_on();
            if !r.deprecated.is_empty() {
                assert!(Day::parse(r.deprecated).unwrap() < retired, "{}", r.label);
            }
            assert!(
                !r.use_instead.is_empty() && r.source.starts_with("https://github.com/actions/runner-images/issues/"),
                "{}",
                r.label
            );
            for u in r.use_instead {
                assert!(default_runner_os_compat(u).is_some(), "{}: {u}", r.label);
                assert!(runner_label_retirement_of(u).is_none(), "{}: {u}", r.label);
            }
            assert_eq!(default_runner_os_compat(r.label).is_some(), !r.deprecated.is_empty(), "{}", r.label);
        }
    }

    #[test]
    fn deprecated_runner_label() {
        let cfg = "profile: pedantic\n";
        let cases: Vec<(&str, &str, String, &[&str])> = vec![
            (
                "macos-14 before its day",
                "2026-10-13",
                runs_on("macos-14"),
                &[
                    r#""macos-14" is deprecated: GitHub retires it on 2026-11-02 and fails jobs on it on scheduled brownout days in October 2026. use "macos-15" or "macos-26""#,
                ],
            ),
            ("the day before", "2026-11-01", runs_on("macos-14"), &["retires it on 2026-11-02"]),
            ("macos-14-large", "2026-10-13", runs_on("[macos-14-large]"), &[r#"use "macos-15-large" or "macos-26-large""#]),
            (
                "macos-14-xlarge in upper case",
                "2026-10-13",
                runs_on("MACOS-14-XLARGE"),
                &[r#"use "macos-15-xlarge" or "macos-26-xlarge""#],
            ),
            (
                "ubuntu-22.04",
                "2026-10-13",
                runs_on("ubuntu-22.04"),
                &[r#""ubuntu-22.04" is deprecated: GitHub retires it on 2027-04-17"#],
            ),
            (
                "ubuntu-22.04-arm",
                "2026-10-13",
                runs_on("ubuntu-22.04-arm"),
                &[r#"use "ubuntu-24.04-arm" or "ubuntu-26.04-arm""#],
            ),
            ("before the deprecation started", "2026-06-01", runs_on("macos-14"), &["retires it on 2026-11-02"]),
            (
                "matrix values",
                "2026-10-13",
                "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-24.04, ubuntu-22.04]\n        include:\n          - os: macos-14\n    steps:\n      - run: echo\n".to_string(),
                &["ubuntu-22.04", "macos-14"],
            ),
            (
                "expression of the matrix in a list",
                "2026-10-13",
                "on: push\njobs:\n  j:\n    runs-on: ['${{ matrix.os }}']\n    strategy:\n      matrix:\n        os: [macos-14]\n    steps:\n      - run: echo\n".to_string(),
                &["macos-14"],
            ),
            ("on the day of the retirement", "2026-11-02", runs_on("macos-14"), &[]),
            ("after the retirement", "2027-01-01", runs_on("macos-14"), &[]),
            ("ubuntu-22.04 on its day", "2027-04-17", runs_on("ubuntu-22.04"), &[]),
            ("the pool of self-hosted runners", "2026-10-13", runs_on("[self-hosted, macos-14]"), &[]),
            (
                "self-hosted selected by the matrix next to the label",
                "2026-10-13",
                "on: push\njobs:\n  j:\n    runs-on: ['${{ matrix.pool }}', macos-14]\n    strategy:\n      matrix:\n        pool: [self-hosted]\n    steps:\n      - run: echo\n".to_string(),
                &[],
            ),
            (
                "self-hosted is the whole runs-on of its own job",
                "2026-10-13",
                "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.pool }}\n    strategy:\n      matrix:\n        pool: [self-hosted, macos-14]\n    steps:\n      - run: echo\n".to_string(),
                &["macos-14"],
            ),
            ("a label of today", "2026-10-13", runs_on("macos-15"), &[]),
            ("a moving label", "2026-10-13", runs_on("macos-latest"), &[]),
            ("an already retired label", "2026-10-13", runs_on("macos-13"), &[]),
            ("an expression", "2026-10-13", runs_on("${{ vars.RUNNER }}"), &[]),
            ("a larger runner named by its owner", "2026-10-13", runs_on("macos-14-custom"), &[]),
        ];
        for (what, day, src, want) in cases {
            let got: Vec<String> = lint_at(day, cfg, &src).into_iter().map(|e| e.message).collect();
            assert_eq!(got.len(), want.len(), "{what}: {got:?}");
            for (g, w) in got.iter().zip(want) {
                assert!(g.contains(w), "{what}: {w:?} is not in {g:?}");
            }
        }
    }

    #[test]
    fn deprecated_runner_label_profile() {
        // The warning is for the pedantic profile only
        for cfg in ["profile: correctness\n", "profile: default\n"] {
            assert!(lint_at("2026-10-13", cfg, &runs_on("macos-14")).is_empty(), "{cfg}");
        }
        let errs = lint_at("2026-10-13", "profile: pedantic\n", &runs_on("macos-14"));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].fix.is_none(), "a fix would invent the image to move to");
    }
}
