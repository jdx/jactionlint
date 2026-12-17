//! The port of first_run_hint.go: the note after a run of the text format which found many findings.

use std::sync::atomic::Ordering;

use jactionlint_config::baseline::UNUSED_BASELINE_ENTRY_ID;
use jactionlint_config::registry::Profile;

use super::{Cfg, Linter, or_default};
use crate::format::FileResult;
use crate::format::summary::count_noun;

/// `runHintMinFindings`: the number of findings from which a run prints the hint. docs/usage.md names it.
const RUN_HINT_MIN_FINDINGS: usize = 20;

/// `inCI`: the process runs in a CI service, whose log a person reads later.
pub fn in_ci() -> bool {
    if std::env::var("GITHUB_ACTIONS").is_ok_and(|v| !v.is_empty() && v != "false") {
        return true;
    }
    std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0")
}

/// `HintsDisabledByEnv`: JACTIONLINT_NO_HINTS asks for no hints about the run.
pub fn hints_disabled_by_env() -> bool {
    std::env::var("JACTIONLINT_NO_HINTS").is_ok_and(|v| !v.is_empty() && v != "0" && v != "false")
}

impl Linter {
    /// `noteRunProfile`: a file was linted with more than the checks of actionlint, which the hint needs.
    pub(crate) fn note_run_profile(&self, cfg: &Cfg) {
        if or_default(cfg).effective_profile() != Profile::Correctness {
            self.hint_beyond_correctness.store(true, Ordering::Relaxed);
        }
    }

    /// `reportRunHint`: one line on the log after a run of the text format which found many findings, saying how to
    /// see them counted, how to adopt them gradually and how to get the checks of actionlint only. Only when the
    /// caller asked for it and the log is read by a person: a terminal or a CI log.
    pub(crate) fn report_run_hint(&self, results: &[FileResult]) {
        if !self.run_hints || !self.hint_beyond_correctness.load(Ordering::Relaxed) || !self.printer.is_text() {
            return;
        }
        if !self.log_out.is_terminal() && !in_ci() {
            return;
        }
        let (mut findings, mut files, mut hidden) = (0, 0, 0);
        for r in results {
            hidden += r.baselined.len();
            if r.baseline_file {
                continue;
            }
            let n = r.errs.iter().filter(|e| e.id != UNUSED_BASELINE_ENTRY_ID).count();
            findings += n;
            if n > 0 {
                files += 1;
            }
        }
        if findings < RUN_HINT_MIN_FINDINGS {
            return;
        }
        let head = format!("note: {} in {}", count_noun(findings, "finding"), count_noun(files, "file"));
        let lead = if hidden == 0 && !self.hint_baseline.load(Ordering::Relaxed) {
            // No baseline yet: most likely the first run of the default profile, so say the way in first
            format!(
                "{head}, which is a lot for a first run of the default profile. to adopt the checks without fixing everything first, record the findings with --baseline-write: later runs then fail only on new findings"
            )
        } else {
            head
        };
        let tips = [
            "see --format summary for the counts per rule",
            "the name at the end of a finding is its rule ID, which --ignore, the config and ignore comments accept",
            "for the checks of actionlint only use --profile correctness",
        ];
        self.log_out.write_str(&format!(
            "{lead}. {}. silence this note with --no-hints or JACTIONLINT_NO_HINTS=1\n",
            tips.join("; ")
        ));
    }
}
