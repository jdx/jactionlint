//! The port of rule_mutable_runner_label.go: the labels of GitHub-hosted runners which GitHub moves to newer images
//! (`ubuntu-latest`).

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_data::runner_labels::{github_hosted_runner_labels, latest_runner_image};
use jactionlint_workflow::ast::{Job, Matrix, RawYamlValue, Str, contains_expression};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::runner_label::config_or_default;
use crate::support::exprs::template_exprs;
use crate::support::matrix::overwritten_include_values;
use crate::support::refs::chain_of;
use crate::support::source::SourceIndex;

/// `RuleMutableRunnerLabel`: reports GitHub-hosted runner labels that GitHub moves to newer images ("ubuntu-latest").
/// A job on such a label can break without any change in the repository.
pub struct RuleMutableRunnerLabel {
    base: RuleBase,
    /// The source, to attach a fix.
    src: Option<SourceIndex>,
}

/// `mutableRunnerLabelRegex`.
static MUTABLE_RUNNER_LABEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(ubuntu|windows|macos)-latest(-.+)?$").unwrap());

/// `currentRunnerLabel`: the fixed label that a "-latest" label is the same image as, or "", and a move of the label
/// that is in progress or announced, or "".
fn current_runner_label(label: &str) -> (String, &'static str) {
    let l = go_to_lower(label);
    let Some(m) = MUTABLE_RUNNER_LABEL_RE.captures(&l) else { return (String::new(), "") };
    let Some(img) = latest_runner_image(&m[1]) else { return (String::new(), "") };
    // The suffix of a larger runner ("-large") is kept when the fixed label with it is a known label
    let suffix = l.strip_prefix(&format!("{}-latest", &m[1])).unwrap_or(&l);
    let cand = format!("{}{suffix}", img.pin);
    if github_hosted_runner_labels().contains(&cand.as_str()) {
        return (cand, img.rollout);
    }
    (String::new(), "")
}

impl RuleMutableRunnerLabel {
    /// `NewRuleMutableRunnerLabel`: the source is used to attach a fix; it can be empty.
    pub fn new(src: &[u8]) -> RuleMutableRunnerLabel {
        RuleMutableRunnerLabel {
            base: RuleBase::new("mutable-runner-label", "Checks for runner labels that GitHub moves to newer images"),
            src: (!src.is_empty()).then(|| SourceIndex::new(src)),
        }
    }

    fn check(&mut self, l: &Str, direct: bool) {
        if !MUTABLE_RUNNER_LABEL_RE.is_match(&l.value) {
            return;
        }
        let mut msg = format!(
            "runner label {} is an alias that GitHub moves to newer images, so the job can break without a change in this repository.",
            go_quote(&l.value)
        );
        let (cur, rollout) = current_runner_label(&l.value);
        if !cur.is_empty() && !rollout.is_empty() {
            msg += &format!(" use a fixed label such as {}, {rollout}", go_quote(&cur));
        } else if !cur.is_empty() {
            msg += &format!(" use a fixed label such as {}, which is the same image today", go_quote(&cur));
        } else {
            msg += " use a label with a version";
        }
        let (fix, no_fix) = self.fix_for(l, direct);
        self.base.report_with_fix("mutable-runner-label", l.pos, msg, fix);
        if let Some(nf) = no_fix {
            self.base.no_fix_last(nf);
        }
    }

    /// The fix of the finding about the label, or why it has none.
    fn fix_for(&self, l: &Str, direct: bool) -> (Option<Fix>, Option<NoFix>) {
        if !direct {
            // The value is also used by expressions on the matrix, so it is not replaced by a fix
            return (
                None,
                Some(NoFix {
                    code: NoFixCode::UnsupportedShape,
                    reason: "the label comes from a matrix, whose value expressions of the job may also read, so the fix does not replace it. change it in the matrix by hand".to_string(),
                    option: String::new(),
                }),
            );
        }
        let pins = config_or_default(self.base.config())
            .rule_option_string_map("mutable-runner-label", "pin")
            .unwrap_or_default();
        let Some(to) = pins.iter().find(|(k, _)| go_equal_fold(k, &l.value)).map(|(_, v)| v.clone()) else {
            return (
                None,
                Some(NoFix {
                    code: NoFixCode::OptionRequired,
                    reason: format!(
                        "set an entry for {} in the mutable-runner-label option pin to enable the fix, jactionlint does not choose an image",
                        go_quote(&l.value)
                    ),
                    option: "mutable-runner-label.pin".to_string(),
                }),
            );
        };
        if let Some(edit) = self.label_edit(l, &to) {
            let description = format!("Use {to} as configured in the pin option");
            return (Some(Fix { description, unsafe_: false, edits: vec![edit] }), None);
        }
        (
            None,
            Some(NoFix {
                code: NoFixCode::UnsupportedShape,
                reason: "the label is not written as a plain or quoted scalar that the fix can edit exactly (an escape, an anchor or a folded scalar), change it by hand".to_string(),
                option: String::new(),
            }),
        )
    }

    /// `labelEdit`: the edit that replaces the label at the position when the source has it as a plain or quoted
    /// scalar.
    fn label_edit(&self, l: &Str, to: &str) -> Option<TextEdit> {
        let idx = self.src.as_ref()?;
        let mut off = idx.offset_of(l.pos)?;
        let src = &idx.src;
        if off < src.len() && (src[off] == b'"' || src[off] == b'\'') {
            off += 1;
        }
        let end = off + l.value.len();
        if end > src.len() || &src[off..end] != l.value.as_bytes() {
            return None; // an escape, an anchor or a folded scalar
        }
        Some(TextEdit { start: off, end, new_text: to.to_string() })
    }
}

/// `matrixLabels`: the values of the matrix that `${{ matrix.key }}` selects, with their positions.
pub(crate) fn matrix_labels(label: &Str, m: Option<&Matrix>) -> Vec<Str> {
    let Some(m) = m else { return Vec::new() };
    if !label.is_expression_assigned() {
        return Vec::new();
    }
    let (exprs, ok) = template_exprs(label);
    if !ok || exprs.len() != 1 {
        return Vec::new();
    }
    let (chain, _, ok) = chain_of(&exprs[0]);
    if !ok || chain.len() != 2 || chain[0] != "matrix" {
        return Vec::new();
    }
    let prop = &chain[1];
    let mut ret = Vec::new();
    let mut add = |v: &RawYamlValue| {
        if let RawYamlValue::String { value, pos, .. } = v
            && !contains_expression(value)
        {
            ret.push(Str { value: value.clone(), pos: *pos, ..Default::default() });
        }
    };
    for (name, row) in m.rows.iter().flatten() {
        if go_equal_fold(name, prop) {
            row.values.iter().for_each(&mut add);
        }
    }
    if let Some(inc) = &m.include {
        // A value which later entries replace in every job it is added to is no label
        let replaced = overwritten_include_values(m, prop);
        for (i, c) in inc.combinations.iter().enumerate() {
            for (key, a) in c.assigns.iter().flatten() {
                if go_equal_fold(key, prop) && !replaced.contains(&i) {
                    add(&a.value);
                }
            }
        }
    }
    ret
}

impl Pass for RuleMutableRunnerLabel {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(runs_on) = &n.runs_on else { return Ok(()) };
        if !config_or_default(self.base.config()).rule_enabled("mutable-runner-label") {
            return Ok(());
        }
        let labels = runs_on.labels.as_deref().unwrap_or_default();
        if labels.iter().any(|l| go_equal_fold(&l.value, "self-hosted")) {
            return Ok(()); // the other labels are labels of the runner pool
        }
        let m = n.strategy.as_ref().and_then(|s| s.matrix.as_ref());
        if let Some(e) = &runs_on.labels_expr {
            for l in matrix_labels(e, m) {
                self.check(&l, false);
            }
            return Ok(());
        }
        for l in labels {
            if l.contains_expression() {
                for v in matrix_labels(l, m) {
                    self.check(&v, false);
                }
                continue;
            }
            self.check(l, true);
        }
        Ok(())
    }
}

impl Rule for RuleMutableRunnerLabel {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "mutable-runner-label",
    ids: &["mutable-runner-label"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| vec![Box::new(RuleMutableRunnerLabel::new(env.src))],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::runner_label::{lint_with, test_config};

    #[test]
    fn current_label() {
        assert_eq!(current_runner_label("windows-latest"), ("windows-2025".to_string(), ""));
        assert_eq!(current_runner_label("macos-latest-xlarge"), ("macos-26-xlarge".to_string(), ""));
        assert_eq!(current_runner_label("ubuntu-latest-8-cores"), (String::new(), ""));
        assert!(!current_runner_label("Ubuntu-Latest").1.is_empty());
    }

    #[test]
    fn include_value_replaced_in_every_job() {
        // The one job runs on ubuntu-24.04: the second entry replaces the label that the first added
        let src = "on: push\njobs:\n  a:\n    runs-on: ${{ matrix.runner }}\n    strategy:\n      matrix:\n        n: [1]\n        include:\n          - runner: ubuntu-latest\n          - runner: ubuntu-24.04\n    steps:\n      - run: echo\n";
        let errs = lint_with(&[&FACTORY], test_config("profile: pedantic\n"), None, src);
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn findings_and_fixes() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [windows-latest, ubuntu-24.04]\n    steps:\n      - run: echo\n  c:\n    runs-on: [self-hosted, ubuntu-latest]\n    steps:\n      - run: echo\n";
        let errs = lint_with(&[&FACTORY], test_config("profile: pedantic\n"), None, src);
        assert_eq!(errs.len(), 2, "{errs:?}");
        assert_eq!((errs[0].line, errs[0].column), (4, 14));
        assert_eq!(errs[0].no_fix.as_ref().unwrap().code, NoFixCode::OptionRequired);
        assert_eq!((errs[1].line, errs[1].column), (11, 14));
        assert!(errs[1].message.contains("\"windows-2025\", which is the same image today"), "{}", errs[1].message);
        assert_eq!(errs[1].no_fix.as_ref().unwrap().code, NoFixCode::UnsupportedShape);

        let cfg = "profile: pedantic\nrules:\n  mutable-runner-label:\n    pin:\n      Ubuntu-Latest: ubuntu-24.04\n";
        let errs = lint_with(&[&FACTORY], test_config(cfg), None, src);
        let fix = errs[0].fix.as_ref().unwrap();
        assert_eq!(fix.description, "Use ubuntu-24.04 as configured in the pin option");
        assert_eq!(&src[fix.edits[0].start..fix.edits[0].end], "ubuntu-latest");
        assert!(lint_with(&[&FACTORY], test_config("profile: default\n"), None, src).is_empty());
    }
}
