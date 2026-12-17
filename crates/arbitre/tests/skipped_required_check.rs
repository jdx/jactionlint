//! The tests of the rule skipped-required-check: a required job that its `if:` skips for a required event.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitre::{Linter, LinterOptions, Output};

const ID: &str = "skipped-required-check";

fn lint(cfg: &str, workflows: &[(&str, &str)]) -> Vec<String> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let root = common::temp_dir(&format!("skipped-required-check-{}", N.fetch_add(1, Ordering::Relaxed)));
    let root = root.to_string_lossy().into_owned();
    std::fs::create_dir_all(Path::new(&root).join(".git")).unwrap();
    for (name, body) in workflows {
        let p = Path::new(&root).join(".github/workflows").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    std::fs::write(Path::new(&root).join(".github/arbitre.yaml"), cfg).unwrap();
    let opts = LinterOptions {
        working_dir: root.clone(),
        config_file: format!("{root}/.github/arbitre.yaml"),
        ..Default::default()
    };
    let errs = Linter::new(Output::discard(), Output::discard(), opts).unwrap().lint_repository(&root).unwrap();
    errs.iter()
        .filter(|e| e.id == ID)
        .map(|e| format!("{}:{}: {}", e.filepath.replace('\\', "/"), e.line, e.message))
        .collect()
}

const CFG: &str = "profile: pedantic\nrequired-checks:\n  - name: Check\n    events: [merge_group, pull_request]\n";

fn workflow(cond: &str) -> String {
    let cond = if cond.is_empty() { String::new() } else { format!("    if: {cond}\n") };
    format!(
        "on:\n  merge_group:\n  pull_request:\njobs:\n  check:\n    name: Check\n{cond}    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n"
    )
}

#[test]
fn reports_a_condition_that_skips_a_required_event() {
    for cond in [
        "${{ github.event_name == 'pull_request' }}",
        "github.event_name == 'pull_request'",
        "github.event_name != 'merge_group'",
        "github.event_name == 'Pull_Request'",
        "${{ !(github.event_name == 'merge_group') }}",
        "${{ github.event_name == 'pull_request' && github.actor != 'bot' }}",
        "${{ github.event_name == 'pull_request' || github.event_name == 'push' }}",
    ] {
        let got = lint(CFG, &[("ci.yaml", &workflow(cond))]);
        assert_eq!(got.len(), 1, "{cond}: {got:?}");
        assert!(got[0].starts_with(".github/workflows/ci.yaml:7:"), "{cond}: {got:?}");
        assert!(got[0].contains(r#"required check "Check" is skipped on "merge_group" by its job condition"#));
    }
}

#[test]
fn leaves_alone_what_it_cannot_prove() {
    for cond in [
        "",
        "${{ github.event_name == 'pull_request' || github.event_name == 'merge_group' }}",
        "${{ github.event_name != 'push' }}",
        "${{ github.ref == 'refs/heads/main' }}",
        "${{ github.event_name == 'pull_request' || github.actor == 'bot' }}",
        "${{ always() }}",
        "true",
    ] {
        let got = lint(CFG, &[("ci.yaml", &workflow(cond))]);
        assert!(got.is_empty(), "{cond}: {got:?}");
    }
}

#[test]
fn only_the_declared_events_count() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n";
    let got = lint(cfg, &[("ci.yaml", &workflow("${{ github.event_name == 'pull_request' }}"))]);
    assert!(got.is_empty(), "{got:?}"); // pull_request is the default event, and the job runs for it
}

#[test]
fn another_job_reporting_the_check_counts() {
    let other = "on: merge_group\njobs:\n  check:\n    name: Check\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let got = lint(CFG, &[("ci.yaml", &workflow("${{ github.event_name == 'pull_request' }}")), ("other.yaml", other)]);
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn off_outside_pedantic() {
    let cfg = CFG.replace("profile: pedantic\n", "");
    assert!(lint(&cfg, &[("ci.yaml", &workflow("${{ github.event_name == 'pull_request' }}"))]).is_empty());
}

#[test]
fn reports_a_job_that_never_runs() {
    for cond in ["${{ false }}", "false", "${{ !true }}"] {
        let got = lint(CFG, &[("ci.yaml", &workflow(cond))]);
        assert_eq!(got.len(), 2, "{cond}: {got:?}"); // merge_group and pull_request
    }
}

#[test]
fn an_alternate_workflow_must_start_for_the_branch() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n    branches: [main]\n    events: [merge_group]\n";
    let release = "on:\n  merge_group:\n    branches: [release]\njobs:\n  check:\n    name: Check\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let main = "on:\n  merge_group:\njobs:\n  check:\n    name: Check\n    if: ${{ github.event_name == 'pull_request' }}\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let got = lint(cfg, &[("a.yaml", main), ("b.yaml", release)]);
    assert_eq!(got.len(), 1, "{got:?}");
}

#[test]
fn blames_a_skipped_job_only_for_a_branch_it_starts_on() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n    branches: [main, release]\n    events: [merge_group]\n";
    let wf = |cond: &str| {
        format!(
            "on:\n  merge_group:\n    branches: [main]\njobs:\n  check:\n    name: Check\n{cond}    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n"
        )
    };
    let skipped = wf("    if: ${{ github.event_name == 'pull_request' }}\n");
    let got = lint(cfg, &[("a.yaml", &skipped), ("b.yaml", &wf(""))]);
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn a_synchronize_only_workflow_still_starts() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n";
    let wf = "on:\n  pull_request:\n    types: [synchronize]\njobs:\n  check:\n    name: Check\n    if: false\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    assert_eq!(lint(cfg, &[("ci.yaml", wf)]).len(), 1);
}

#[test]
fn coverage_is_judged_for_each_activity() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n";
    let skipped = "on: pull_request\njobs:\n  check:\n    name: Check\n    if: false\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let sync = "on:\n  pull_request:\n    types: [synchronize]\njobs:\n  check:\n    name: Check\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    assert_eq!(lint(cfg, &[("a.yaml", skipped), ("b.yaml", sync)]).len(), 1);
}

#[test]
fn a_reopened_only_workflow_still_starts() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Check\n";
    let wf = "on:\n  pull_request:\n    types: [reopened]\njobs:\n  check:\n    name: Check\n    if: false\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    assert_eq!(lint(cfg, &[("ci.yaml", wf)]).len(), 1);
}

#[test]
fn a_skipped_reusable_caller_is_no_coverage() {
    let cfg = "profile: pedantic\nrequired-checks:\n  - name: Caller / Child\n";
    let plain = "on: pull_request\njobs:\n  x:\n    name: Caller / Child\n    if: github.event_name == 'push'\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let called = "on: workflow_call\njobs:\n  child:\n    name: Child\n    runs-on: ubuntu-24.04\n    steps:\n      - run: make test\n";
    let caller = "on: pull_request\njobs:\n  caller:\n    name: Caller\n    if: github.event_name == 'push'\n    uses: ./.github/workflows/called.yaml\n";
    let got = lint(cfg, &[("a.yaml", plain), ("b.yaml", caller), ("called.yaml", called)]);
    assert_eq!(got.len(), 1, "{got:?}");
}
