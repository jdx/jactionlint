//! The tests of rule_fail_fast_action_inputs_test.go.

use std::sync::Arc;

use super::*;
use crate::pass::Visitor;

const FAIL_FAST_CONFIG: &str = "rules:\n  fail-fast-action-inputs: warn\n";

fn lint(cfg: &str, src: &str) -> Vec<(usize, String)> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleFailFastActionInputs::new();
    r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs().into_iter().map(|e| (e.line, e.message)).collect()
}

/// `markedWantLines`: the lines which end with "# want".
fn want_lines(src: &str) -> Vec<usize> {
    src.lines().enumerate().filter(|(_, l)| l.ends_with("# want")).map(|(i, _)| i + 1).collect()
}

#[test]
fn rule_fail_fast_action_inputs() {
    const HEAD: &str = "on: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests: &[(&str, bool, &str)] = &[
        (
            "upload-artifact",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        with:\n          path: dist\n",
        ),
        (
            "upload-artifact pinned",
            true,
            "      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4.6.2 # want\n        with:\n          path: dist\n",
        ),
        (
            "upload-artifact without a name",
            true,
            "      - uses: actions/upload-artifact@v3 # want\n        with:\n          name: x\n          path: dist\n",
        ),
        (
            "gh-release with files",
            true,
            "      - uses: softprops/action-gh-release@v2 # want\n        with:\n          files: dist/*\n",
        ),
        (
            "release-action with artifacts",
            true,
            "      - uses: ncipollo/release-action@v1 # want\n        with:\n          artifacts: dist/*\n",
        ),
        (
            "test results",
            true,
            "      - uses: EnricoMi/publish-unit-test-result-action@v2 # want\n        with:\n          files: report.xml\n",
        ),
        (
            "test results of a variant",
            true,
            "      - uses: EnricoMi/publish-unit-test-result-action/composite@v2 # want\n        with:\n          files: report.xml\n",
        ),
        (
            "junit report",
            true,
            "      - uses: mikepenz/action-junit-report@v5 # want\n        with:\n          report_paths: '**/TEST-*.xml'\n",
        ),
        (
            "a job that runs on a condition of its own",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: github.event_name == 'push'\n        with:\n          path: dist\n",
        ),
        // The inputs may come from an expression: the input may be among them
        (
            "a with that is one expression",
            true,
            "      - uses: actions/upload-artifact@v4\n        with: ${{ fromJSON(inputs.upload) }}\n",
        ),
        (
            "a with with an insert key",
            true,
            "      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n          ${{ insert }}: ${{ matrix.inputs }}\n",
        ),
        (
            "gh-release with an insert key",
            true,
            "      - uses: softprops/action-gh-release@v2\n        with:\n          files: dist/*\n          ${{ insert }}: ${{ matrix.inputs }}\n",
        ),
        // The input is given, whatever its value: the person decided
        (
            "error",
            true,
            "      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n          if-no-files-found: error\n",
        ),
        (
            "warn on purpose",
            true,
            "      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n          if-no-files-found: warn\n",
        ),
        (
            "ignore on purpose",
            true,
            "      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n          if-no-files-found: ignore\n",
        ),
        (
            "an expression",
            true,
            "      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n          if-no-files-found: ${{ inputs.strict && 'error' || 'warn' }}\n",
        ),
        (
            "gh-release which does not fail on purpose",
            true,
            "      - uses: softprops/action-gh-release@v2\n        with:\n          files: dist/*\n          fail_on_unmatched_files: false\n",
        ),
        // The input does not matter for the step
        (
            "gh-release without files",
            true,
            "      - uses: softprops/action-gh-release@v2\n        with:\n          tag_name: v1\n",
        ),
        ("gh-release without a with", true, "      - uses: softprops/action-gh-release@v2\n"),
        (
            "release-action without artifacts",
            true,
            "      - uses: ncipollo/release-action@v1\n        with:\n          tag: v1\n",
        ),
        // A step which is best effort
        (
            "after a failure",
            true,
            "      - uses: actions/upload-artifact@v4\n        if: failure()\n        with:\n          path: logs\n",
        ),
        (
            "cancelled",
            true,
            "      - uses: actions/upload-artifact@v4\n        if: cancelled()\n        with:\n          path: logs\n",
        ),
        (
            "failure and a condition",
            true,
            "      - uses: actions/upload-artifact@v4\n        if: failure() && github.ref == 'refs/heads/main'\n        with:\n          path: logs\n",
        ),
        (
            "failure or cancelled",
            true,
            "      - uses: actions/upload-artifact@v4\n        if: ${{ failure() || cancelled() }}\n        with:\n          path: logs\n",
        ),
        (
            "not success",
            true,
            "      - uses: actions/upload-artifact@v4\n        if: ${{ !success() }}\n        with:\n          path: logs\n",
        ),
        (
            "always is true after a success",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: ${{ always() }}\n        with:\n          path: logs\n",
        ),
        (
            "not cancelled is true after a success",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: ${{ !cancelled() }}\n        with:\n          path: dist\n",
        ),
        (
            "not failure is the success path",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: ${{ !failure() }}\n        with:\n          path: dist\n",
        ),
        (
            "success or failure",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: success() || failure()\n        with:\n          path: dist\n",
        ),
        (
            "failure or a condition is true after a success",
            true,
            "      - uses: actions/upload-artifact@v4 # want\n        if: failure() || github.event_name == 'push'\n        with:\n          path: dist\n",
        ),
        (
            "a job that only runs after a failure",
            false,
            "on: push\njobs:\n  t:\n    if: failure()\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/upload-artifact@v4\n        with:\n          path: logs\n",
        ),
        (
            "a job that runs after a failure or a cancellation",
            false,
            "on: push\njobs:\n  t:\n    needs: [a]\n    if: ${{ failure() || cancelled() }}\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/upload-artifact@v4\n        with:\n          path: logs\n",
        ),
    ];
    for (what, head, src) in tests {
        let src = if *head { format!("{HEAD}{src}") } else { src.to_string() };
        let have: Vec<usize> = lint(FAIL_FAST_CONFIG, &src).into_iter().map(|(l, _)| l).collect();
        assert_eq!(have, want_lines(&src), "{what}");
    }
}

/// The rule is in the pedantic profile only.
#[test]
fn profile() {
    const SRC: &str = "on: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n";
    for (profile, want) in [("correctness", 0), ("default", 0), ("pedantic", 1)] {
        assert_eq!(lint(&format!("profile: {profile}\n"), SRC).len(), want, "{profile}");
    }
}

#[test]
fn message() {
    const SRC: &str = "on: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n";
    let errs = lint(FAIL_FAST_CONFIG, SRC);
    assert_eq!(
        errs,
        [(
            6,
            "actions/upload-artifact does not fail by default: the step only warns when \"path\" matches no file, so a build which produced nothing stays green and the artifact is missing. set \"if-no-files-found: error\" (the default is \"warn\")".to_string()
        )]
    );
}

/// Every entry of the table names its source and an input.
#[test]
fn fail_fast_table() {
    for (name, e) in FAIL_FAST_TABLE {
        assert!(
            *name == name.to_lowercase()
                && !e.name.is_empty()
                && !e.value.is_empty()
                && !e.default.is_empty()
                && !e.problem.is_empty()
                && e.source.starts_with("https://"),
            "{name}: incomplete entry"
        );
    }
}
