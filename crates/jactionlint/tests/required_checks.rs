//! The tests of rule_unreachable_required_check_test.go: the rule unreachable-required-check and the findings of the
//! declarations of "required-checks" which the linter reports at the end of the run (`finishRequiredChecksRun`).
//! TestParseRequiredChecks is in jactionlint-config.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_core::Severity;

const ID: &str = "unreachable-required-check";

/// A new repository for one test.
fn new_root(name: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = common::temp_dir(&format!("required-checks-{name}-{}", N.fetch_add(1, Ordering::Relaxed)));
    d.to_string_lossy().into_owned()
}

fn write(root: &str, path: &str, body: &str) {
    let p = Path::new(root).join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// `ignoreProject`: a repository with the config file and the workflows.
fn project(cfg: &str, workflows: &[(&str, &str)]) -> String {
    let root = new_root("project");
    std::fs::create_dir_all(Path::new(&root).join(".git")).unwrap();
    for (name, body) in workflows {
        write(&root, &format!(".github/workflows/{name}"), body);
    }
    write(&root, ".github/jactionlint.yaml", cfg);
    root
}

/// `newIgnoreLinter`.
fn linter(root: &str) -> Linter {
    linter_with(LinterOptions {
        working_dir: root.to_string(),
        config_file: format!("{root}/.github/jactionlint.yaml"),
        ..Default::default()
    })
}

fn linter_with(opts: LinterOptions) -> Linter {
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

fn of_rule(errs: &[Error], id: &str) -> Vec<Error> {
    errs.iter().filter(|e| e.id == id).cloned().collect()
}

/// `lintRequiredChecks`: the findings of the rule as "FILE:LINE: [info: ]MESSAGE".
fn lint_required_checks(cfg: &str, workflows: &[(&str, &str)]) -> Vec<String> {
    let root = project(cfg, workflows);
    let errs = linter(&root).lint_repository(&root).unwrap();
    of_rule(&errs, ID)
        .iter()
        .map(|e| {
            let sev = if e.severity == Severity::Info { "info: " } else { "" };
            format!("{}:{}: {sev}{}", e.filepath.replace('\\', "/"), e.line, e.message)
        })
        .collect()
}

/// `expectFindings`: each finding contains the parts of one expectation, in order.
#[track_caller]
fn expect_findings(got: &[String], want: &[&[&str]]) {
    assert_eq!(got.len(), want.len(), "got {} findings, want {}:\n{}", got.len(), want.len(), got.join("\n"));
    for (g, parts) in got.iter().zip(want) {
        for p in *parts {
            assert!(g.contains(p), "finding does not contain {p:?}:\n{g}");
        }
    }
}

const GATE_WORKFLOW: &str = r#"on:
  pull_request:
  merge_group:
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - run: make test
  gate:
    name: CI gate
    needs: [test]
    if: always()
    runs-on: ubuntu-latest
    steps:
      - run: test "${{ needs.test.result }}" = success
"#;

#[test]
fn always_reporting_gate() {
    let cfg = "required-checks:\n  - name: CI gate\n    events: [pull_request, merge_group]\n    branches: [main]\n";
    expect_findings(&lint_required_checks(cfg, &[("ci.yaml", GATE_WORKFLOW)]), &[]);
}

#[test]
fn unresolvable_name() {
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: ci gate\n", &[("ci.yaml", GATE_WORKFLOW)]),
        &[&[
            ".github/jactionlint.yaml:2: ",
            r#"no job of the workflows in .github/workflows reports the required check "ci gate""#,
            r#"did you mean "CI gate"?"#,
        ]],
    );
}

#[test]
fn job_of_reusable_workflow_is_named_by_its_caller() {
    let callee = "on: workflow_call\njobs:\n  unit:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let caller = "on: pull_request\njobs:\n  call:\n    name: ci\n    uses: ./.github/workflows/unit.yaml\n";
    let ws = [("ci.yaml", caller), ("unit.yaml", callee)];
    expect_findings(&lint_required_checks("required-checks:\n  - name: ci / unit\n", &ws), &[]);
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: unit\n", &ws),
        &[&[".github/jactionlint.yaml:2: ", r#"the required check "unit""#, r#"did you mean "ci / unit"?"#]],
    );
}

#[test]
fn missing_event() {
    let wf = "on:\n  pull_request:\njobs:\n  gate:\n    name: CI gate\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let cfg = "required-checks:\n  - name: CI gate\n    events: [pull_request, merge_group]\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", wf)]),
        &[&[
            ".github/workflows/ci.yaml:2: ",
            r#"required check "CI gate" never reports for a merge queue group, because the workflow does not run on "merge_group""#,
            r#"add "merge_group" to "on:""#,
            "declared at .github/jactionlint.yaml:2",
        ]],
    );
}

#[test]
fn event_covered_by_another_workflow() {
    // GitHub accepts the check from any workflow which reports it
    let pr = "on: pull_request\njobs:\n  gate:\n    name: CI gate\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let mq = "on: merge_group\njobs:\n  gate:\n    name: CI gate\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let cfg = "required-checks:\n  - name: CI gate\n    events: [pull_request, merge_group]\n";
    expect_findings(&lint_required_checks(cfg, &[("pr.yaml", pr), ("mq.yaml", mq)]), &[]);
}

#[test]
fn excluded_by_path_filters() {
    let cfg = "required-checks:\n  - name: test\n";
    let paths = "on:\n  pull_request:\n    paths:\n      - 'src/**'\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", paths)]),
        &[&[
            ".github/workflows/ci.yaml:3: ",
            r#"required check "test" never reports for a pull request which changes only "README.md", because no entry of "paths" of "pull_request" matches "README.md""#,
        ]],
    );
    let ignore = "on:\n  pull_request:\n    paths-ignore:\n      - '**.md'\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", ignore)]),
        &[&[
            ".github/workflows/ci.yaml:4: ",
            r#"for a pull request which changes only "README.md", because the entry "**.md" of "paths-ignore" of "pull_request" matches "README.md""#,
        ]],
    );
}

#[test]
fn path_filter_with_opposite_twin() {
    // GitHub's documented workaround: a second workflow with the same job name and the opposite filter reports the
    // check when the first one is skipped
    let run = "on:\n  pull_request:\n    paths: ['src/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let skip = "on:\n  pull_request:\n    paths-ignore: ['src/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo skipped\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("ci.yaml", run), ("ci-skip.yaml", skip)]),
        &[],
    );
}

#[test]
fn branch_filter() {
    let wf = "on:\n  pull_request:\n    branches: [main]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let ws = [("ci.yaml", wf)];
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n    branches: [main, release]\n", &ws),
        &[&[
            ".github/workflows/ci.yaml:3: ",
            r#"never reports for a pull request into "release", because no entry of "branches" of "pull_request" matches the branch "release""#,
        ]],
    );
    expect_findings(&lint_required_checks("required-checks:\n  - name: test\n    branches: [main]\n", &ws), &[]);
    // Without declared branches the filter cannot be judged
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &ws),
        &[&[
            ".github/jactionlint.yaml:2: info: ",
            r#"cannot determine whether the required check "test""#,
            r#"filters "pull_request" by branch and the declaration names no "branches""#,
        ]],
    );
}

#[test]
fn activity_types() {
    let wf = "on:\n  pull_request:\n    types: [opened, reopened]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("ci.yaml", wf)]),
        &[&[
            ".github/workflows/ci.yaml:3: ",
            r#"never reports for a commit pushed to a pull request, because the "types" of "pull_request" do not include "synchronize""#,
        ]],
    );
}

#[test]
fn matrix_names() {
    let wf = r#"on: pull_request
jobs:
  test:
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest]
        node: [20, 22]
    runs-on: ${{ matrix.os }}
    steps:
      - run: make test
  named:
    name: e2e on ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest]
    runs-on: ${{ matrix.os }}
    steps:
      - run: make e2e
"#;
    let cfg = "required-checks:\n  - name: test (ubuntu-latest, 20)\n  - name: test (22, macos-latest)\n  - name: e2e on ubuntu-latest\n  - name: test (windows-latest, 20)\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", wf)]),
        &[&[".github/jactionlint.yaml:5: ", r#"reports the required check "test (windows-latest, 20)""#]],
    );
}

#[test]
fn matrix_job_that_never_runs() {
    let wf = "on: pull_request\njobs:\n  test:\n    if: false\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    runs-on: ${{ matrix.os }}\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test (ubuntu-latest)\n", &[("ci.yaml", wf)]),
        &[&[
            ".github/workflows/ci.yaml:4: ",
            r#"required check "test (ubuntu-latest)" is never reported, because job "test" never runs"#,
        ]],
    );
}

#[test]
fn conditional_job_still_reports() {
    // A job skipped by its condition reports a check which counts as passing: it is not a missing check
    let wf = "on: pull_request\njobs:\n  deploy-preview:\n    if: github.event.pull_request.head.repo.fork == false\n    runs-on: ubuntu-latest\n    steps:\n      - run: make preview\n";
    expect_findings(&lint_required_checks("required-checks:\n  - name: deploy-preview\n", &[("ci.yaml", wf)]), &[]);
}

#[test]
fn undecidable() {
    for (what, check, wf, why) in [
        (
            "dynamic job name",
            "test-main",
            "on: pull_request\njobs:\n  test:\n    name: test-${{ github.base_ref }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
            r#"job "test" of .github/workflows/ci.yaml has a name computed at runtime"#,
        ),
        (
            "matrix from an expression",
            "test (ubuntu-latest)",
            "on: pull_request\njobs:\n  test:\n    strategy:\n      matrix: ${{ fromJSON(vars.MATRIX) }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
            "has a matrix that is not a literal list of values",
        ),
        (
            "reusable workflow of another repository",
            "test / unit",
            "on: pull_request\njobs:\n  test:\n    uses: octo-org/ci/.github/workflows/test.yaml@v1\n",
            r#"calls the reusable workflow "octo-org/ci/.github/workflows/test.yaml@v1" of another repository"#,
        ),
        (
            "paths filter with a negation",
            "test",
            "on:\n  pull_request:\n    paths: ['src/**', '!src/docs/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
            r#"cannot evaluate the "paths" of "pull_request""#,
        ),
        (
            "paths filter with an expression",
            "test",
            "on:\n  pull_request:\n    paths: ['${{ vars.SRC }}/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
            r#"cannot evaluate the "paths" of "pull_request""#,
        ),
    ] {
        let got = lint_required_checks(&format!("required-checks:\n  - name: {check}\n"), &[("ci.yaml", wf)]);
        assert_eq!(got.len(), 1, "{what}: {got:?}");
        expect_findings(
            &got,
            &[&[".github/jactionlint.yaml:2: info: ", "cannot determine whether the required check", why]],
        );
    }
}

#[test]
fn rule_can_be_turned_off() {
    let cfg = "rules:\n  unreachable-required-check: off\nrequired-checks:\n  - name: missing\n";
    expect_findings(&lint_required_checks(cfg, &[("ci.yaml", GATE_WORKFLOW)]), &[]);
}

#[test]
fn runs_in_every_profile() {
    let cfg = "profile: correctness\nrequired-checks:\n  - name: missing\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", GATE_WORKFLOW)]),
        &[&[r#"reports the required check "missing""#]],
    );
}

#[test]
fn judges_the_linted_content() {
    // The workflow on the disk has no job "CI gate"; the content being linted (an editor buffer) adds it. Both the
    // workflow pass and the declaration in the config file must judge the linted content.
    let on_disk = "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let root = project("required-checks:\n  - name: CI gate\n", &[("ci.yaml", on_disk)]);
    let p = Arc::new(Project::new(&root).unwrap());
    let errs =
        linter(&root).lint(&format!("{root}/.github/workflows/ci.yaml"), GATE_WORKFLOW.as_bytes(), Some(p)).unwrap();
    let got = of_rule(&errs, ID);
    assert!(got.is_empty(), "the linted content reports the check, but got: {got:?}");
}

#[test]
fn path_gap_outside_the_named_paths() {
    // Every path that a filter names is covered, but a change of another file starts no workflow
    let wf = "on:\n  pull_request:\n    paths: [README.md, 'docs/**', 'src/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("ci.yaml", wf)]),
        &[&[
            ".github/workflows/ci.yaml:3: ",
            r#"for a pull request which changes only "package.json", because no entry of "paths" of "pull_request" matches "package.json""#,
        ]],
    );
    // When no example finds the gap, the rule says it cannot tell instead of passing
    let wide = "on:\n  pull_request:\n    paths: [README.md, 'docs/**', 'src/**', '*.json', '.github/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("ci.yaml", wide)]),
        &[&[".github/jactionlint.yaml:2: info: ", "they may still skip a change of another file"]],
    );
    // A filter that matches every file leaves no gap
    let all = "on:\n  pull_request:\n    paths: ['**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(&lint_required_checks("required-checks:\n  - name: test\n", &[("ci.yaml", all)]), &[]);
}

#[test]
fn bare_name_of_a_matrix_job() {
    let matrix = |cond: &str| {
        format!(
            "on: pull_request\njobs:\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make lint\n  test:\n{cond}    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n    runs-on: ${{{{ matrix.os }}}}\n    steps:\n      - run: make test\n"
        )
    };
    let cfg = "required-checks:\n  - name: test\n";
    // A matrix job that never runs is reported under its bare name
    expect_findings(&lint_required_checks(cfg, &[("ci.yaml", &matrix("    if: false\n"))]), &[]);
    // A matrix job that may be skipped reports its bare name only then
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", &matrix("    needs: [lint]\n"))]),
        &[&[
            ".github/jactionlint.yaml:2: info: ",
            r#"job "test" of .github/workflows/ci.yaml reports its unexpanded name only when GitHub skips it"#,
        ]],
    );
    // A matrix job that always runs never reports it: suggest an expanded name
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", &matrix(""))]),
        &[&[
            ".github/jactionlint.yaml:2: ",
            r#"reports the required check "test""#,
            r#"did you mean "test (ubuntu-latest)"?"#,
        ]],
    );
}

#[test]
fn blames_only_the_workflow_whose_filter_is_the_cause() {
    // release.yaml has a job of the same name but does not run on pull requests: it is not told to add the event
    let release = "on:\n  push:\n    tags: ['v*']\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make release\n";
    let ci = "on:\n  pull_request:\n    paths: ['src/**']\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make build\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: build\n", &[("release.yaml", release), ("ci.yaml", ci)]),
        &[&[".github/workflows/ci.yaml:3: ", r#"no entry of "paths" of "pull_request" matches "README.md""#]],
    );
}

#[test]
fn declaration_findings_in_the_baseline() {
    let root = project("baseline: auto\nrequired-checks:\n  - name: missing\n", &[("ci.yaml", GATE_WORKFLOW)]);
    let res = linter(&root).write_baseline(&[], "").unwrap();
    let n = entries_of_rule(&res.path);
    assert_eq!(n, 1, "the baseline has {n} entries of the rule, want the finding of the declaration");
    let errs = linter(&root).lint_repository(&root).unwrap();
    let got = of_rule(&errs, ID);
    assert!(got.is_empty(), "the baseline accepts the finding of the declaration, but got: {got:?}");
}

/// The entries of the baseline file for the rule. The Go tests run with only the rule under test, so they count all
/// the entries; the port runs every ported rule, whose findings are in the baseline too.
fn entries_of_rule(path: &str) -> usize {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    v["entries"].as_array().unwrap().iter().filter(|e| e["rule"] == ID).count()
}

/// `writeRepo`: the files of a repository under a new directory.
fn write_repo(files: &[(&str, &str)]) -> String {
    let root = new_root("repo");
    write(&root, ".git/HEAD", "ref: refs/heads/main\n");
    for (p, body) in files {
        write(&root, p, body);
    }
    root
}

#[test]
fn reusable_workflow_cycle_ends() {
    // A workflow that calls itself four times would expand to 4^10 names without cycle detection
    let me = "on: [pull_request, workflow_call]\njobs:\n  a:\n    uses: ./.github/workflows/ci.yaml\n  b:\n    uses: ./.github/workflows/ci.yaml\n  c:\n    uses: ./.github/workflows/ci.yaml\n  d:\n    uses: ./.github/workflows/ci.yaml\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: a / b / c\n", &[("ci.yaml", me)]),
        &[&[".github/jactionlint.yaml:2: info: ", "which is already on the path of calls (a cycle)"]],
    );
}

#[test]
fn shared_workflows_linted_in_parallel() {
    // The files are linted in parallel and share the parsed workflows of the repository
    let wf = |n: usize| {
        format!(
            "on: pull_request\njobs:\n  prep:\n    if: github.event.pull_request.draft == false\n    runs-on: ubuntu-latest\n    steps:\n      - run: make prep\n  test{n}:\n    needs: [prep]\n    if: ${{{{ !cancelled() && github.actor != 'bot' }}}}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    runs-on: ${{{{ matrix.os }}}}\n    steps:\n      - run: make test\n"
        )
    };
    let bodies: Vec<(String, String)> = (0..8).map(|i| (format!("ci{i}.yaml"), wf(i))).collect();
    let ws: Vec<(&str, &str)> = bodies.iter().map(|(n, b)| (n.as_str(), b.as_str())).collect();
    let mut cfg = "required-checks:\n".to_string();
    for i in 0..8 {
        cfg.push_str(&format!("  - name: test{i}\n  - name: test{i} (ubuntu-latest)\n"));
    }
    for f in lint_required_checks(&cfg, &ws) {
        assert!(f.contains("info: "), "unexpected finding: {f}");
    }
}

#[test]
fn one_config_for_several_repositories() {
    // --config-file applies one config to two repositories: each is judged with its own workflows
    let dir = new_root("shared");
    let shared = format!("{dir}/jactionlint.yaml");
    std::fs::write(&shared, "required-checks:\n  - name: CI gate\n").unwrap();
    let with_gate = write_repo(&[(".github/workflows/ci.yaml", GATE_WORKFLOW)]);
    let without = write_repo(&[(
        ".github/workflows/ci.yaml",
        "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
    )]);
    let l = linter_with(LinterOptions { config_file: shared, ..Default::default() });
    let errs = l
        .lint_files(
            &[format!("{with_gate}/.github/workflows/ci.yaml"), format!("{without}/.github/workflows/ci.yaml")],
            None,
        )
        .unwrap();
    let got = of_rule(&errs, ID);
    assert!(
        got.len() == 1 && got[0].message.contains(r#"reports the required check "CI gate""#),
        "want one finding for the repository without the job, got {got:?}"
    );
}

#[test]
fn baseline_entry_of_a_fixed_declaration_is_unused() {
    let root = project("baseline: auto\nrequired-checks:\n  - name: missing\n", &[("ci.yaml", GATE_WORKFLOW)]);
    linter(&root).write_baseline(&[], "").unwrap();
    // The declaration is fixed: the entry of the baseline matches nothing
    write(&root, ".github/jactionlint.yaml", "baseline: auto\nrequired-checks:\n  - name: CI gate\n");
    let l = linter_with(LinterOptions {
        working_dir: root.clone(),
        config_file: format!("{root}/.github/jactionlint.yaml"),
        baseline_check: true,
        ..Default::default()
    });
    let errs = l.lint_repository(&root).unwrap();
    let got = of_rule(&errs, "unused-baseline-entry");
    assert!(
        got.len() == 1 && got[0].message.contains(ID),
        "want the entry of the fixed declaration reported as unused, got {got:?}"
    );
}

#[test]
fn expression_with_braces_in_a_string() {
    // The "}}" in the string does not end the expression
    let wf = "on: pull_request\njobs:\n  build:\n    name: \"${{ github.event.pull_request.draft && '}}' || 'ci' }} build\"\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: ci build\n", &[("ci.yaml", wf)]),
        &[&[".github/jactionlint.yaml:2: info: ", "has a name computed at runtime"]],
    );
}

#[test]
fn only_workflow_files_count() {
    // A file in .github/workflows that GitHub does not run (not .yml or .yaml) reports no check, also when it is
    // linted
    let root = project(
        "required-checks:\n  - name: CI gate\n",
        &[(
            "ci.yaml",
            "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
        )],
    );
    let p = Arc::new(Project::new(&root).unwrap());
    let errs = linter(&root)
        .lint(&format!("{root}/.github/workflows/ci.yaml.bak"), GATE_WORKFLOW.as_bytes(), Some(p))
        .unwrap();
    let got = of_rule(&errs, ID);
    assert_eq!(got.len(), 1, "a backup file must not report the check, got {got:?}");
}

#[test]
fn matrix_values_as_github_prints_them() {
    // GitHub prints the unquoted 1.10 as 1.1: the rule does not claim that "test (1.10)" is reported
    let wf = "on: pull_request\njobs:\n  test:\n    strategy:\n      matrix:\n        go: [1.10]\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test (1.10)\n", &[("ci.yaml", wf)]),
        &[&[".github/jactionlint.yaml:2: info: ", "has a matrix that is not a literal list of values"]],
    );
}

#[test]
fn unknown_names_of_workflows_that_do_not_start() {
    // The job with a dynamic name runs only on push, so it cannot report the check of a pull request
    let release = "on: push\njobs:\n  build:\n    name: ${{ github.ref_name }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n";
    let ci = "on:\n  pull_request:\n    paths: ['src/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("release.yaml", release), ("ci.yaml", ci)]),
        &[&[".github/workflows/ci.yaml:3: ", r#"no entry of "paths" of "pull_request" matches "README.md""#]],
    );
}

#[test]
fn declaration_findings_follow_the_ignores() {
    for cfg in [
        "paths:\n  .github/jactionlint.yaml:\n    ignore: [unreachable-required-check]\nrequired-checks:\n  - name: missing\n",
        "ignores:\n  - rule: unreachable-required-check\n    file: .github/jactionlint.yaml\n    reason: the check is added later\nrequired-checks:\n  - name: missing\n",
    ] {
        let root = project(cfg, &[("ci.yaml", GATE_WORKFLOW)]);
        let errs = linter(&root).lint_repository(&root).unwrap();
        for e in errs {
            assert!(e.id != ID && e.id != "unused-ignore", "config {cfg:?}: unexpected finding: {}", e.message);
        }
    }
}

#[test]
fn explicit_success_may_run_after_a_skipped_job() {
    let job = |cond: &str| {
        format!(
            "on: pull_request\njobs:\n  never:\n    if: false\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  test:\n    needs: [never]\n{cond}    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    runs-on: ${{{{ matrix.os }}}}\n    steps:\n      - run: make test\n"
        )
    };
    let cfg = "required-checks:\n  - name: test (ubuntu-latest)\n";
    expect_findings(
        &lint_required_checks(cfg, &[("ci.yaml", &job(""))]),
        &[&[r#"job "test" needs job "never", which never runs"#]],
    );
    expect_findings(&lint_required_checks(cfg, &[("ci.yaml", &job("    if: ${{ !success() }}\n"))]), &[]);
}

#[test]
fn matrix_name_shared_by_combinations() {
    // Two combinations have the name "test on ubuntu-latest": the names are still known
    let wf = "on: pull_request\njobs:\n  test:\n    name: test on ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        node: [20, 22]\n    runs-on: ${{ matrix.os }}\n    steps:\n      - run: make test\n";
    let ws = [("ci.yaml", wf)];
    expect_findings(&lint_required_checks("required-checks:\n  - name: test on ubuntu-latest\n", &ws), &[]);
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test on windows-latest\n", &ws),
        &[&[".github/jactionlint.yaml:2: ", r#"reports the required check "test on windows-latest""#]],
    );
}

#[test]
fn path_gap_with_a_negation() {
    // "**" does not cover every file when a later "!" entry removes some: the rule cannot tell
    let wide = "on:\n  pull_request:\n    paths: ['**', '!private/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    // named covers every example change (x is the example of "**"), so only the proof of coverage is left
    let named = "on:\n  pull_request:\n    paths: ['*.md', 'docs/**', 'src/**', '*.json', '.github/**', x]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(
        &lint_required_checks("required-checks:\n  - name: test\n", &[("wide.yaml", wide), ("named.yaml", named)]),
        &[&[
            ".github/jactionlint.yaml:2: info: ",
            r#"cannot evaluate the path filters of "pull_request" in .github/workflows/wide.yaml"#,
        ]],
    );
}

#[test]
fn workflow_without_path_filters_covers_the_others() {
    // a.yaml cannot be evaluated, but b.yaml starts for every change: there is nothing to report
    let a = "on:\n  pull_request:\n    paths: ['**', '!private/**']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    let b = "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n";
    expect_findings(&lint_required_checks("required-checks:\n  - name: test\n", &[("a.yaml", a), ("b.yaml", b)]), &[]);
}

#[test]
fn partial_baseline_write_refreshes_the_config() {
    let root = project("baseline: auto\nrequired-checks:\n  - name: missing\n", &[("ci.yaml", GATE_WORKFLOW)]);
    linter(&root).write_baseline(&[], "").unwrap();
    // The declaration is fixed, then the baseline is written for one workflow: the entry of the config is gone
    write(&root, ".github/jactionlint.yaml", "baseline: auto\nrequired-checks:\n  - name: CI gate\n");
    let res = linter(&root).write_baseline(&[format!("{root}/.github/workflows/ci.yaml")], "").unwrap();
    let n = entries_of_rule(&res.path);
    assert_eq!(n, 0, "the baseline keeps {n} entries of the fixed declaration");
}

#[test]
fn path_ignore_from_another_working_directory() {
    // The key of "paths" is relative to the repository, also when the linter runs in its parent directory
    let root = project(
        "paths:\n  .github/jactionlint.yaml:\n    ignore: [unreachable-required-check]\nrequired-checks:\n  - name: missing\n",
        &[("ci.yaml", GATE_WORKFLOW)],
    );
    let parent = Path::new(&root).parent().unwrap().to_string_lossy().into_owned();
    let l = linter_with(LinterOptions {
        working_dir: parent,
        config_file: format!("{root}/.github/jactionlint.yaml"),
        ..Default::default()
    });
    let errs = l.lint_repository(&root).unwrap();
    let got = of_rule(&errs, ID);
    assert!(got.is_empty(), "the paths ignore does not apply: {got:?}");
}

#[test]
fn each_run_reads_the_workflows_again() {
    // A linter which is used again sees the workflows as they are now, also the ones it does not lint
    let cfg = "required-checks:\n  - name: CI gate\n    events: [pull_request, merge_group]\n    branches: [main]\n";
    let other = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let root = project(cfg, &[("ci.yaml", GATE_WORKFLOW), ("other.yaml", other)]);
    let l = linter(&root);
    let file = format!("{root}/.github/workflows/other.yaml");
    assert!(of_rule(&l.lint_file(&file, None).unwrap(), ID).is_empty());
    // The only job which reports the check is renamed
    write(&root, ".github/workflows/ci.yaml", &GATE_WORKFLOW.replace("name: CI gate", "name: CI gate 2"));
    let errs = of_rule(&l.lint_file(&file, None).unwrap(), ID);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("\"CI gate\""), "{}", errs[0].message);
}

#[test]
fn declarations_of_a_failed_run_are_not_reported_by_the_next() {
    // A run which fails before its end (a file it cannot read) leaves nothing for the next run on the same linter
    let a = project("required-checks:\n  - name: missing\n", &[("ci.yaml", GATE_WORKFLOW)]);
    let b = project("", &[("ci.yaml", GATE_WORKFLOW)]);
    let l = linter_with(LinterOptions::default());
    let files = [format!("{a}/.github/workflows/ci.yaml"), format!("{a}/.github/workflows/missing.yaml")];
    let e = l.lint_files(&files, None).unwrap_err();
    assert!(e.message.contains("could not read"), "{}", e.message);
    let errs = of_rule(&l.lint_file(&format!("{b}/.github/workflows/ci.yaml"), None).unwrap(), ID);
    assert!(errs.is_empty(), "the declaration of the failed run is not reported: {errs:?}");
    // The run of A itself still reports it
    let errs = of_rule(&l.lint_file(&files[0], None).unwrap(), ID);
    assert_eq!(errs.len(), 1, "{errs:?}");
}


/// `TestRequiredCheckDeclarationsWithFix`: `--diff` reports the finding of the declaration once.
#[test]
fn declarations_with_fix() {
    let root = project("required-checks:\n  - name: missing\n", &[("ci.yaml", GATE_WORKFLOW)]);
    let opts = jactionlint::linter::fix::FixOptions {
        dry_run: true,
        ..jactionlint::linter::fix::FixOptions::new(jactionlint_fix::FixMode::Safe)
    };
    let res = linter(&root).fix_files(&[format!("{root}/.github/workflows/ci.yaml")], None, &opts).unwrap();
    let got = of_rule(&res.errors, ID);
    assert_eq!(got.len(), 1, "--fix reports {} findings of the declaration, want 1", got.len());
}
