//! The Go unit tests of the untrusted family (rule_untrusted_checkout*_test.go, rule_untrusted_artifact*_test.go,
//! rule_workflow_run_test.go, rule_dangerous_triggers*_test.go), as data.
//!
//! Those tests lint a workflow in a temporary repository with other workflows and local actions next to it, which
//! needs the whole linter (the call graph, the callers of reusable workflows and actions). untrusted_cases.jsonl has
//! one line for each lint call of the Go tests, recorded from v2 with what the case wrote and the findings of v2, by
//! `TestRustUntrustedCases` (rust_untrusted_cases_test.go; `JACTIONLINT_UPDATE_RUST_UNTRUSTED=1 go test -run
//! TestRustUntrustedCases .` writes it again):
//!
//! - `others` (with `src` at `path`): `lintInProject` and `lintFileInProjectWith`, a project whose configuration is
//!   `config` (the default one when it is empty);
//! - `files`: `writeProject` and `LintFiles` of `path`, with `config` as the configuration of the linter;
//! - `noproject`: `lintFileWithConfig`, the file without a repository.
//!
//! The findings of the rules of the family must be the same, in the same order. The Go tests only check the lines
//! and parts of the messages; the recorded findings are the whole of them.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use common::{temp_dir, with_test_profile};
use jactionlint::project::Project;
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use serde_json::Value;

const CASES: &str = include_str!("untrusted_cases.jsonl");

/// The rule IDs of the family.
const IDS: [&str; 4] = ["dangerous-triggers", "untrusted-artifact", "untrusted-checkout", "workflow-run-names"];

/// The configuration of a case, with the correctness profile of the Go tests when it sets none.
fn config(src: &str) -> Config {
    if src.is_empty() {
        return with_test_profile(Config::default());
    }
    with_test_profile(parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}")))
}

fn write(root: &Path, files: &BTreeMap<String, String>) {
    for (name, body) in files {
        let p = root.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

fn strings(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect())
        .unwrap_or_default()
}

/// Lints one recorded case and returns the findings of the family.
fn run(i: usize, case: &Value) -> Vec<String> {
    let cfg = case["config"].as_str().unwrap_or_default();
    let path = case["path"].as_str().unwrap();
    let errs = if case["noproject"].as_bool() == Some(true) {
        let opts = LinterOptions { config: Some(config(cfg)), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        l.lint(path, case["src"].as_str().unwrap().as_bytes(), None).unwrap()
    } else if case.get("files").is_some() {
        let root = temp_dir(&format!("untrusted-{i}"));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        write(&root, &strings(&case["files"]));
        let opts = LinterOptions {
            working_dir: root.to_string_lossy().into_owned(),
            config: Some(config(cfg)),
            ..Default::default()
        };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let errs = l.lint_files(&[root.join(path).to_string_lossy().into_owned()], None).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        errs
    } else {
        let root = temp_dir(&format!("untrusted-{i}"));
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        write(&root, &strings(&case["others"]));
        let src = case["src"].as_str().unwrap();
        write(&root, &BTreeMap::from([(path.to_string(), src.to_string())]));
        let l = Linter::new(Output::discard(), Output::discard(), LinterOptions::default()).unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let proj = Arc::new(Project::with_config(&root_s, Some(config(cfg))));
        let errs = l.lint(&root.join(path).to_string_lossy(), src.as_bytes(), Some(proj)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        errs
    };
    errs.iter()
        .filter(|e| IDS.contains(&e.id.as_str()))
        .map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id))
        .collect()
}

#[test]
fn go_unit_tests_of_the_untrusted_family() {
    let mut failed = Vec::new();
    let mut n = 0;
    for (i, line) in CASES.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap();
        let want: Vec<String> =
            case["findings"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        let got = run(i, &case);
        n += 1;
        if got != want {
            failed.push(format!(
                "{} (line {}):\n  want: {want:#?}\n  got:  {got:#?}",
                case["test"].as_str().unwrap(),
                i + 1
            ));
        }
    }
    assert!(failed.is_empty(), "{} of {n} cases differ:\n{}", failed.len(), failed.join("\n"));
}

/// A local action in UTF-16 is read like v2's `ParseAction` reads it: the checkout in it is reported at the step
/// which calls it, as for the case "head in the action itself" of the recorded cases.
#[test]
fn a_utf16_local_action_is_read() {
    let action = "name: checkout-pr\ndescription: d\ninputs:\n  ref:\n    description: r\n    default: main\nruns:\n  using: composite\n  steps:\n    - uses: actions/checkout@v1\n      with:\n        ref: ${{ github.event.pull_request.head.sha }}\n";
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend(action.encode_utf16().flat_map(u16::to_le_bytes));
    let root = temp_dir("untrusted-utf16");
    std::fs::create_dir_all(root.join(".github/actions/checkout-pr")).unwrap();
    std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
    std::fs::write(root.join(".github/actions/checkout-pr/action.yml"), utf16).unwrap();
    let src = "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/checkout-pr\n      - run: make\n";
    let path = root.join(".github/workflows/main.yml");
    std::fs::write(&path, src).unwrap();
    let l = Linter::new(Output::discard(), Output::discard(), LinterOptions::default()).unwrap();
    let proj =
        Arc::new(Project::with_config(&root.to_string_lossy(), Some(config("rules:\n  untrusted-checkout: error\n"))));
    let errs = l.lint(&path.to_string_lossy(), src.as_bytes(), Some(proj)).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let found: Vec<(usize, usize)> =
        errs.iter().filter(|e| e.id == "untrusted-checkout").map(|e| (e.line, e.column)).collect();
    assert_eq!(found, [(6, 15)], "{errs:?}");
}

/// `find` from above a checkout or a download in a subdirectory runs what it finds there, and an inline `awk` or `sed`
/// program that starts commands runs code. v2 counts neither (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn find_and_awk_run_code() {
    let lint = |cfg: &str, src: &str| -> Vec<String> {
        let case = serde_json::json!({"config": cfg, "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_000, &case).into_iter().filter(|f| !f.contains("[workflow-run-names]")).collect()
    };
    let checkout = |path: &str, run: &str| {
        let src = format!(
            "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v1\n        with:\n          ref: ${{{{ github.event.pull_request.head.sha }}}}\n{path}      - run: {run}\n"
        );
        lint("rules:\n  untrusted-checkout: error\n", &src)
    };
    let found = |v: Vec<String>| v.iter().map(|f| f.split(':').next().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(found(checkout("          path: pr\n", r"find . -name '*.sh' -exec sh {} \;")), ["8"]);
    assert_eq!(found(checkout("          path: pr\n", r"find . -maxdepth 1 -name '*.sh' -exec sh {} \;")), [""; 0]);
    assert_eq!(found(checkout("          path: pr\n", r"find . -name '*.sh' -exec chmod +x {} \;")), [""; 0]);
    assert_eq!(found(checkout("", r"find . -name '*.sh' -exec env sh {} \;")), ["8"]);
    assert_eq!(found(checkout("", r#"awk 'BEGIN { system("sh ./payload.sh") }'"#)), ["8"]);
    assert_eq!(found(checkout("", r"awk '{ print $1 }' data.txt")), [""; 0]);
    assert_eq!(found(checkout("          path: pr\n", r#"awk 'BEGIN { system("sh pr/payload.sh") }'"#)), ["8"]);
    assert_eq!(found(checkout("", "sed -n '1e sh ./payload.sh' input.txt")), ["8"]);
    assert_eq!(found(checkout("", "sed -i 's/e/E/' input.txt")), [""; 0]);
    assert_eq!(found(checkout("          path: pr\n", r"cd base && find . -exec sh {} \;")), [""; 0]);

    let artifact = |run: &str| {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: {run}\n"
        );
        lint("rules:\n  untrusted-artifact: error\n", &src)
    };
    assert_eq!(found(artifact(r"find . -name '*.sh' -exec sh {} \;")), ["9"]);
    assert_eq!(found(artifact(r"find base -name '*.sh' -exec sh {} \;")), [""; 0]);
}

/// A step that validates the artifact holds back a later use only when it runs whenever that use runs and its failure
/// stops the job first. v2 takes any step that validates for a check (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_check_of_an_artifact_must_run() {
    let lint = |check: &str, use_if: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        if: github.event.workflow_run.conclusion == 'success'\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: sha256sum -c pr/checksums\n{check}      - run: bash pr/run.sh\n{use_if}"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_001, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    // the check always runs and stops the job
    assert_eq!(lint("", ""), [""; 0]);
    assert_eq!(lint("        if: success()\n", ""), [""; 0]);
    assert_eq!(lint("        if: ${{ github.event.workflow_run.conclusion == 'success' }}\n", ""), [""; 0]);
    assert_eq!(lint("        if: matrix.os == 'linux'\n", "        if: matrix.os == 'linux'\n"), [""; 0]);
    assert_eq!(lint("        if: ${{ matrix.os=='linux' }}\n", "        if: Matrix.OS == 'linux'\n"), [""; 0]);
    assert_eq!(
        lint("        if: github.event_name == 'workflow_run'\n", "        if: github.event_name == 'workflow_run'\n"),
        [""; 0]
    );
    // it may be skipped, it does not stop the job, or the use runs after its failure
    assert_eq!(lint("        if: false\n", ""), ["9"]);
    assert_eq!(lint("        if: matrix.os == 'linux'\n", ""), ["9"]);
    assert_eq!(lint("        continue-on-error: true\n", ""), ["9"]);
    assert_eq!(lint("", "        if: always()\n"), ["9"]);
    // the same text outside string literals is not the same condition
    assert_eq!(lint("        if: matrix.mode == 'dry run'\n", "        if: matrix.mode == 'dryrun'\n"), ["9"]);
    // the same condition may have another value at the use when it reads what the steps change (a condition that
    // reads `steps` is a guard, so the use is not reported at all)
    for c in [
        "env.MODE == 'check'",
        "job.status == 'success'",
        "github.action_status == 'success'",
        // the runner creates these files for each step
        "github.output != ''",
        "github.state != ''",
        "github.step_summary != ''",
        "github.env != ''",
        "github.path != ''",
        "github['OUTPUT'] != ''",
        // a property it does not know may belong to the step too
        "github.artifacts != ''",
        "hashFiles('pr/checksums') != ''",
        "${{ matrix.os == 'linux' }} && ${{ matrix.arch == 'x64' }}",
    ] {
        let c = format!("        if: {c}\n");
        assert_eq!(lint(&c, &c), ["9"], "{c}");
    }
    // success() that is negated or compared is true after the failure of the check
    assert_eq!(lint("", "        if: success()\n"), [""; 0]);
    assert_eq!(lint("", "        if: ${{ success() && github.ref == 'refs/heads/main' }}\n"), [""; 0]);
    assert_eq!(lint("", "        if: ${{ !success() }}\n"), ["9"]);
    assert_eq!(lint("", "        if: success() == false\n"), ["9"]);
    assert_eq!(lint("", "        if: success() || github.ref == 'refs/heads/main'\n"), ["9"]);

    // a check beside the download in a parallel group runs while the artifact is downloaded, so it may finish before
    // the artifact is there and does not hold back a use after the group
    let grouped = |group: &str, after: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - parallel:\n          - uses: actions/download-artifact@v4\n            with:\n              name: pr\n              path: pr\n              run-id: ${{{{ github.event.workflow_run.id }}}}\n              github-token: ${{{{ github.token }}}}\n{group}{after}      - run: bash pr/run.sh\n"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_001, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    let check = "sha256sum -c pr/checksums";
    assert_eq!(grouped(&format!("          - run: {check}\n"), ""), ["10"]);
    // a check after the group of the download runs after the download, in a step or in a later group
    assert_eq!(grouped("          - run: echo hi\n", &format!("      - run: {check}\n")), [""; 0]);
    assert_eq!(
        grouped(
            "          - run: echo hi\n",
            &format!("      - parallel:\n          - run: {check}\n          - run: echo hi\n")
        ),
        [""; 0]
    );
    // a check in the group does not count, even when another check follows the group
    assert_eq!(grouped(&format!("          - run: {check}\n"), &format!("      - run: {check}\n")), [""; 0]);
}

/// A `github-script` that checks the permission of the user is a gate when it throws, fails or exits with a status
/// that is not 0, not when it exits with success. v2 takes any `process.exit` (see "v3 differs from v2" in
/// docs/rust-port.md).
#[test]
fn a_permission_check_that_exits_with_success_is_no_gate() {
    let lint = |exit: &str| -> Vec<String> {
        let src = format!(
            "on: issue_comment\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: |\n            const {{ data }} = await github.rest.repos.getCollaboratorPermissionLevel({{ owner: context.repo.owner, repo: context.repo.repo, username: context.actor }});\n            if (!['admin', 'write'].includes(data.permission)) {{ {exit} }}\n      - id: pr\n        uses: xt0rted/pull-request-comment-branch@v3\n      - uses: actions/checkout@v4\n        with:\n          ref: ${{{{ steps.pr.outputs.head_sha }}}}\n      - run: make\n"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-checkout: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_002, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-checkout]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    assert_eq!(lint("process.exit(1);"), [""; 0]);
    assert_eq!(lint("process.exit(code);"), [""; 0]);
    assert_eq!(lint("process.exit(0);"), ["15"]);
    assert_eq!(lint("process.exit();"), ["15"]);
    assert_eq!(lint("process.exit( 0 );"), ["15"]);
}

/// A `github-script` whose permission check is in a comment is no gate. v2 reads the comments (see "v3 differs from
/// v2" in docs/rust-port.md).
#[test]
fn a_permission_check_in_a_comment_is_no_gate() {
    let lint = |script: &str| {
        let script = script.replace('\n', "\n            ");
        found(
            "untrusted-checkout",
            &format!(
                "on: issue_comment\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: |\n            {script}\n      - id: pr\n        uses: xt0rted/pull-request-comment-branch@v3\n      - uses: actions/checkout@v4\n        with:\n          ref: ${{{{ steps.pr.outputs.head_sha }}}}\n      - run: make\n"
            ),
        )
        .len()
    };
    let check = "const { data } = await github.rest.repos.getCollaboratorPermissionLevel({ owner: context.repo.owner, repo: context.repo.repo, username: context.actor });";
    let deny = "if (data.permission !== 'admin') { throw new Error('not allowed'); }";
    assert_eq!(lint(&format!("{check}\n{deny}")), 0);
    assert_eq!(lint(&format!("// {check}\n// {deny}\ncore.info('no check for now')")), 1);
    assert_eq!(lint(&format!("/*\n{check}\n{deny}\n*/\ncore.info('no check for now')")), 1);
    assert_eq!(lint(&format!("{check}\n// {deny}\ncore.info(data.permission)")), 1);
    // a string that looks like a comment
    assert_eq!(lint(&format!("core.info('see https://docs.github.com');\n{check}\n{deny}")), 0);
}

/// Workflows that share a name are all started by a `workflow_run` that waits for that name: the name is trusted only
/// when each of them is. v2 keeps the facts of the last file (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn workflows_with_the_same_name() {
    let lint = |a: &str, z: &str| -> Vec<String> {
        let src = "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{ github.event.workflow_run.id }}\n          github-token: ${{ github.token }}\n      - run: bash pr/run.sh\n";
        let wf = |on: &str| {
            format!("name: Build\non: {on}\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n")
        };
        let case = serde_json::json!({
            "config": "rules:\n  untrusted-artifact: error\n",
            "others": {".github/workflows/a.yml": wf(a), ".github/workflows/z.yml": wf(z)},
            "path": ".github/workflows/main.yml",
            "src": src,
        });
        run(10_003, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    assert_eq!(lint("pull_request", "push"), ["9"]);
    assert_eq!(lint("push", "pull_request"), ["9"]);
    assert_eq!(lint("push", "push"), [""; 0]);
}

/// A check of an artifact in a `parallel:` group runs beside the other steps of the group, so it holds back only the
/// steps after the group; and a check whose script handles its own failure (`|| true`) does not stop the job (see
/// "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_check_of_an_artifact_must_stop_the_job_first() {
    let lint = |steps: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n{steps}"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_004, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    let check = "sha256sum -c pr/checksums";
    let use_ = "bash pr/run.sh";
    // beside the use in a parallel group
    assert_eq!(lint(&format!("      - parallel:\n          - run: {check}\n          - run: {use_}\n")), ["9"]);
    // in a group before the use, or before the group of the use
    assert_eq!(
        lint(&format!("      - parallel:\n          - run: {check}\n          - run: echo hi\n      - run: {use_}\n")),
        [""; 0]
    );
    assert_eq!(
        lint(&format!("      - run: {check}\n      - parallel:\n          - run: {use_}\n          - run: echo hi\n")),
        [""; 0]
    );
    // the script of the check swallows its failure
    assert_eq!(lint(&format!("      - run: {check} || true\n      - run: {use_}\n")), ["9"]);
    assert_eq!(lint(&format!("      - run: {check} || echo mismatch\n      - run: {use_}\n")), ["9"]);
    assert_eq!(lint(&format!("      - run: {check} || exit 1\n      - run: {use_}\n")), [""; 0]);
    assert_eq!(
        lint(&format!(
            "      - run: |\n          if ! {check}; then\n            exit 1\n          fi\n      - run: {use_}\n"
        )),
        [""; 0]
    );
}

/// A download step that validates the artifact itself is a check like a later step that validates: it holds back
/// the uses after it only when its failure stops the job. v2 skips such a download step whatever its check does (see
/// "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_download_step_that_checks_must_stop_the_job_too() {
    let lint = |check: &str, extra: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          gh run download ${{{{ github.event.workflow_run.id }}}} -n pr -D pr\n          {check}\n        env:\n          GH_TOKEN: ${{{{ github.token }}}}\n{extra}      - run: bash pr/run.sh\n"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_007, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    let check = "sha256sum -c pr/checksums";
    assert_eq!(lint(check, ""), [""; 0]);
    assert_eq!(lint(&format!("{check} || exit 1"), ""), [""; 0]);
    // the check swallows its failure, or the step may fail without stopping the job
    assert_eq!(lint(&format!("{check} || true"), ""), ["9"]);
    assert_eq!(lint(check, "        continue-on-error: true\n"), ["9"]);
    // a later check still holds the use back
    assert_eq!(lint(&format!("{check} || true"), &format!("      - run: {check}\n")), [""; 0]);
}

/// A `cd` out of the download directory ends the commands that run in it: `find` after it reaches the directory only
/// when it looks from above it. v2 counts every command after a `cd` into the directory.
#[test]
fn leaving_the_artifact_directory() {
    let lint = |run_: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: |\n          {run_}\n"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_005, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    assert_eq!(lint(r"cd pr && ls && cd .. && find base -exec sh {} \;"), ["9"]); // the cd .. may not happen
    assert_eq!(lint("cd pr\n          ls\n          cd ..\n          find base -exec sh {} \\;"), [""; 0]);
    assert_eq!(lint("cd pr\n          ls\n          cd ..\n          find . -exec sh {} \\;"), ["9"]);
    assert_eq!(lint("cd pr\n          ./run.sh"), ["9"]);
    assert_eq!(lint(r#"awk 'BEGIN { system("cd pr && ./run.sh") }'"#), ["9"]);
    // a write to the environment reads the artifact only from a command that may run in the directory
    let env = "echo \"X=$(cat README)\" >> \"$GITHUB_ENV\"";
    assert_eq!(lint(&format!("cd pr\n          ls\n          cd ..\n          {env}")), [""; 0]);
    assert_eq!(lint(&format!("cd pr\n          {env}")), ["9"]);
    assert_eq!(lint(&format!("cd pr\n          ls\n          cd .. || true\n          {env}")), ["9"]);
    let read = "read -r X < README\n          echo \"X=$X\" >> \"$GITHUB_ENV\"";
    assert_eq!(lint(&format!("cd pr\n          ls\n          cd ..\n          {read}")), [""; 0]);
    assert_eq!(lint(&format!("cd pr\n          {read}")), ["9"]);
}

/// A path is read from where the command runs too: after `cd base` or with `working-directory: base`, `../pr/run.sh`
/// is a file of `pr/`. v2 reads a path from the root of the workspace only (see "v3 differs from v2" in
/// docs/rust-port.md).
#[test]
fn a_path_from_the_directory_of_the_command() {
    let found = |cfg: &str, src: String| -> Vec<String> {
        let case = serde_json::json!({"config": cfg, "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_006, &case)
            .into_iter()
            .filter(|f| !f.contains("[workflow-run-names]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    let checkout = |wd: &str, run: &str| {
        found(
            "rules:\n  untrusted-checkout: error\n",
            format!(
                "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v1\n        with:\n          ref: ${{{{ github.event.pull_request.head.sha }}}}\n          path: pr\n      - run: |\n          {run}\n{wd}"
            ),
        )
    };
    let wd = "        working-directory: base\n";
    assert_eq!(checkout("", "cd base\n          bash ../pr/run.sh"), ["8"]);
    assert_eq!(checkout(wd, "bash ../pr/run.sh"), ["8"]);
    assert_eq!(checkout(wd, "python3 ../pr/check.py"), ["8"]);
    assert_eq!(checkout(wd, "python3 check.py ../pr"), [""; 0]); // a script of base/ reads pr/
    assert_eq!(checkout(wd, "bash ../base2/run.sh"), [""; 0]);
    assert_eq!(checkout("", "bash ../pr/run.sh"), [""; 0]); // out of the workspace

    let artifact = |wd: &str, run: &str| {
        found(
            "rules:\n  untrusted-artifact: error\n",
            format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: |\n          {run}\n{wd}"
            ),
        )
    };
    assert_eq!(artifact("", "cd base\n          bash ../pr/run.sh"), ["9"]);
    assert_eq!(artifact(wd, "unzip ../pr/x.zip"), ["9"]);
    assert_eq!(artifact(wd, "echo \"X=$(cat ../pr/id)\" >> \"$GITHUB_ENV\""), ["9"]);
    assert_eq!(artifact(wd, "read -r X < ../pr/id\n          echo \"X=$X\" >> \"$GITHUB_ENV\""), ["9"]);
    assert_eq!(artifact(wd, "unzip ../base2/x.zip"), [""; 0]);
}

/// A permission check that fails in a local action stops the job, so what the action checked out before or beside it
/// runs only in the steps of the caller that run after a failure; unless the step that calls the action continues on
/// error, when the later steps run whoever started the job. `continue-on-error` written as an expression may be true.
/// v2 does not look at the calling step for this (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_failed_check_in_an_action_does_not_stop_a_caller_that_continues_on_error() {
    let lint = |event: &str, action_steps: &str, with: &str, continue_on_error: &str| -> Vec<String> {
        let action = format!("name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n{action_steps}");
        let src = format!(
            "on: {event}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/checkout-pr\n{continue_on_error}        with:\n          {with}\n      - run: make\n"
        );
        let case = serde_json::json!({
            "config": "rules:\n  untrusted-checkout: error\n",
            "others": {".github/actions/checkout-pr/action.yml": action},
            "path": ".github/workflows/main.yml",
            "src": src,
        });
        run(10_008, &case).into_iter().filter(|f| f.contains("[untrusted-checkout]")).collect()
    };
    let lines = |v: Vec<String>| v.iter().map(|f| f.split(':').next().unwrap().to_string()).collect::<Vec<_>>();
    let checkout = "    - uses: actions/checkout@v1\n      with:\n        ref: ${{ inputs.ref }}\n";
    let check =
        "    - uses: sushichop/action-repository-permission@v3\n      with:\n        required-permission: write\n";
    let beside = "    - parallel:\n        - uses: actions/checkout@v1\n          with:\n            ref: ${{ inputs.ref }}\n        - uses: sushichop/action-repository-permission@v3\n          with:\n            required-permission: write\n".to_string();
    let before = format!("{checkout}{check}");
    let after_always = format!("{check}{}", checkout.replace("      with:\n", "      if: always()\n      with:\n"));
    let after = format!("{check}{checkout}");
    let head = "ref: ${{ github.event.pull_request.head.sha }}";
    let prt = "pull_request_target";
    for steps in [&before, &beside, &after_always] {
        assert_eq!(lines(lint(prt, steps, head, "")), [""; 0], "{steps}");
        assert_eq!(lines(lint(prt, steps, head, "        continue-on-error: false\n")), [""; 0], "{steps}");
        assert_eq!(lines(lint(prt, steps, head, "        continue-on-error: true\n")), ["6"], "{steps}");
        assert_eq!(
            lines(lint(prt, steps, head, "        continue-on-error: ${{ github.event.pull_request.draft }}\n")),
            ["6"],
            "{steps}"
        );
    }
    // the action stops at the check, before its checkout, whatever the caller does
    assert_eq!(lines(lint(prt, &after, head, "        continue-on-error: true\n")), [""; 0]);
    // a check of the commenter holds at one moment, so a checkout of the branch before it is reported as behind it,
    // unless the caller goes on after the check fails
    let pr = "ref: refs/pull/${{ github.event.issue.number }}/head";
    let behind = "a permission check of the user who commented lets the job start";
    let found = lint("issue_comment", &before, pr, "");
    assert!(found.len() == 1 && found[0].contains(behind), "{found:#?}");
    let found = lint("issue_comment", &before, pr, "        continue-on-error: true\n");
    assert!(found.len() == 1 && !found[0].contains(behind), "{found:#?}");
}

/// A check of an artifact with `background: true` runs while the job goes on with the next steps, so it holds back
/// only the steps after a `wait-all`, or a `wait` that names it, that comes after it; a `cancel` before that wait may
/// stop it. v2 takes any step that validates for a check (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_check_of_an_artifact_in_the_background_must_be_waited_for() {
    let lint = |steps: &str| -> Vec<String> {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n{steps}"
        );
        let case = serde_json::json!({"config": "rules:\n  untrusted-artifact: error\n", "others": {}, "path": ".github/workflows/main.yml", "src": src});
        run(10_009, &case)
            .into_iter()
            .filter(|f| f.contains("[untrusted-artifact]"))
            .map(|f| f.split(':').next().unwrap().to_string())
            .collect()
    };
    let check = "      - id: sum\n        run: sha256sum -c pr/checksums\n        background: true\n";
    let other = "      - id: other\n        run: sleep 1\n        background: true\n";
    let use_ = "      - run: bash pr/run.sh\n";
    // not waited for: the use may run before the check fails, or before it ends
    assert_eq!(lint(&format!("{check}{use_}")), ["9"]);
    assert_eq!(lint(&format!("{}{use_}", check.replace("true", "${{ inputs.bg }}"))), ["9"]);
    // waited for before the use
    assert_eq!(lint(&format!("{check}      - wait-all:\n{use_}")), [""; 0]);
    assert_eq!(lint(&format!("{check}      - wait-all: true\n{use_}")), [""; 0]);
    assert_eq!(lint(&format!("{check}      - wait: sum\n{use_}")), [""; 0]);
    assert_eq!(lint(&format!("{check}{other}      - wait: [other, SUM]\n{use_}")), [""; 0]);
    // a wait for another step, a wait after the use, or a wait before the check does not wait for it
    assert_eq!(lint(&format!("{other}{check}      - wait: other\n{use_}")), ["9"]);
    assert_eq!(lint(&format!("{check}{use_}      - wait: sum\n")), ["9"]);
    assert_eq!(lint(&format!("{other}      - wait-all:\n{check}{use_}")), ["9"]);
    // a check without an ID is waited for by wait-all only
    let no_id = check.replace("      - id: sum\n        run:", "      - run:");
    assert_eq!(lint(&format!("{no_id}      - wait-all:\n{use_}")), [""; 0]);
    assert_eq!(lint(&format!("{other}{no_id}      - wait: other\n{use_}")), ["9"]);
    // a cancel before the wait may stop the check before it fails
    assert_eq!(lint(&format!("{check}      - cancel: sum\n      - wait-all:\n{use_}")), ["9"]);
    // a wait that may be skipped waits for nothing; one that runs whenever the job goes on does
    assert_eq!(lint(&format!("{check}      - wait: sum\n        if: ${{{{ false }}}}\n{use_}")), ["9"]);
    assert_eq!(lint(&format!("{check}      - wait-all:\n        if: github.ref == 'refs/heads/main'\n{use_}")), ["9"]);
    assert_eq!(lint(&format!("{check}      - wait: sum\n        if: always()\n{use_}")), [""; 0]);
    assert_eq!(lint(&format!("{check}      - wait: sum\n        if: ${{{{ success() }}}}\n{use_}")), [""; 0]);
    // a check that does not run in the background
    assert_eq!(lint(&format!("{}{use_}", check.replace("true", "false"))), [""; 0]);

    // a download in the background: a check counts only when it starts after a wait for the download
    let bg = |steps: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - id: dl\n        uses: actions/download-artifact@v4\n        background: true\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n{steps}"
            ),
        )
        .len()
    };
    let check = "      - run: sha256sum -c pr/checksums\n";
    let wait = "      - wait: dl\n";
    assert_eq!(bg(&format!("{check}{wait}{use_}")), 1);
    assert_eq!(bg(&format!("{wait}{check}{use_}")), 0);
    assert_eq!(bg(&format!("{wait}        if: ${{{{ false }}}}\n{check}{use_}")), 1);
}

/// A permission check with `background: true` holds back only the steps after a wait for it, in the job, in a job that
/// the job of the checkout needs, and in a local action that the job calls. v2 does not look at `background:` (see
/// "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_permission_check_in_the_background_must_be_waited_for() {
    let gate = "      - id: perm\n        uses: sushichop/action-repository-permission@v3\n        background: true\n        with:\n          required-permission: write\n";
    let checkout = "      - uses: actions/checkout@v1\n        with:\n          ref: ${{ github.event.pull_request.head.sha }}\n      - run: make\n";
    let lint = |src: String, others: Value| -> usize {
        let case = serde_json::json!({"config": "rules:\n  untrusted-checkout: error\n", "others": others, "path": ".github/workflows/main.yml", "src": src});
        run(10_010, &case).into_iter().filter(|f| f.contains("[untrusted-checkout]")).count()
    };
    let job = |steps: &str| {
        lint(
            format!("on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{steps}"),
            serde_json::json!({}),
        )
    };
    assert_eq!(job(&format!("{}{checkout}", gate.replace("        background: true\n", ""))), 0);
    assert_eq!(job(&format!("{gate}{checkout}")), 1);
    assert_eq!(job(&format!("{gate}      - wait-all:\n{checkout}")), 0);
    assert_eq!(job(&format!("{gate}      - wait: perm\n{checkout}")), 0);
    assert_eq!(job(&format!("{gate}      - cancel: perm\n      - wait-all:\n{checkout}")), 1);
    assert_eq!(job(&format!("{gate}      - wait-all:\n        if: ${{{{ false }}}}\n{checkout}")), 1);

    // the check in a job that the job of the checkout needs
    let needed = |after: &str| {
        lint(
            format!(
                "on: pull_request_target\njobs:\n  gate:\n    runs-on: ubuntu-latest\n    steps:\n{gate}{after}      - run: echo ok\n  j:\n    needs: gate\n    runs-on: ubuntu-latest\n    steps:\n{checkout}"
            ),
            serde_json::json!({}),
        )
    };
    assert_eq!(needed(""), 1);
    assert_eq!(needed("      - wait-all:\n"), 0);

    // the check in a local action that checks out the code the caller runs
    let action = |after: &str| {
        let steps = format!(
            "    - uses: actions/checkout@v1\n      with:\n        ref: ${{{{ github.event.pull_request.head.sha }}}}\n    - id: perm\n      uses: sushichop/action-repository-permission@v3\n      background: true\n      with:\n        required-permission: write\n{after}"
        );
        lint(
            "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/checkout-pr\n      - run: make\n".to_string(),
            serde_json::json!({".github/actions/checkout-pr/action.yml": format!("name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n{steps}")}),
        )
    };
    assert_eq!(action(""), 1);
    assert_eq!(action("    - wait-all:\n"), 0);
}

/// The findings of one rule of the family for a workflow in a project with no other files, as "line:column".
fn found(id: &str, src: &str) -> Vec<String> {
    let case = serde_json::json!({"config": format!("rules:\n  {id}: error\n"), "others": {}, "path": ".github/workflows/main.yml", "src": src});
    // each call its own directory, as the tests run in parallel
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(20_000);
    run(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), &case)
        .into_iter()
        .filter(|f| f.ends_with(&format!("[{id}]")))
        .map(|f| f.splitn(3, ':').take(2).collect::<Vec<_>>().join(":"))
        .collect()
}

/// Many assignments and many git commands in one script: each command asks only about the variables it reads, and
/// the value of a variable is walked once for each of its assignments, not for each command. Asking about every
/// variable at every command, each time walking all the assignments, took about a minute for a script of 3,000 of
/// each.
#[test]
fn many_assignments_and_git_commands() {
    let n = 1500;
    let mut run_ = String::new();
    for i in 0..n {
        run_.push_str(&format!("          V{i}=x{i}\n"));
    }
    run_.push_str("          REF=${{ github.event.pull_request.head.sha }}\n");
    for _ in 0..n {
        run_.push_str("          git status\n");
    }
    run_.push_str("          git checkout \"$REF\"\n          make\n");
    let src =
        format!("on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n{run_}");
    let start = std::time::Instant::now();
    assert_eq!(found("untrusted-checkout", &src).len(), 1);
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "{:?}", start.elapsed());
}

/// A run step without `working-directory` runs in the one of `defaults.run` of the job, or else of the workflow, for
/// the code it runs and for the checkout it makes. v2 reads the step only (see "v3 differs from v2" in
/// docs/rust-port.md).
#[test]
fn the_default_working_directory() {
    let checkout = |defaults: &str, job_defaults: &str, steps: &str| {
        found(
            "untrusted-checkout",
            &format!(
                "on: pull_request_target\n{defaults}jobs:\n  j:\n    runs-on: ubuntu-latest\n{job_defaults}    steps:\n      - uses: actions/checkout@v1\n        with:\n          ref: ${{{{ github.event.pull_request.head.sha }}}}\n          path: pr\n{steps}"
            ),
        )
    };
    let wf = "defaults:\n  run:\n    working-directory: pr\n";
    let job = "    defaults:\n      run:\n        working-directory: pr\n";
    let base = "    defaults:\n      run:\n        working-directory: base\n";
    let make = "      - run: make\n";
    assert_eq!(checkout("", "", make), [""; 0]);
    assert_eq!(checkout(wf, "", make).len(), 1);
    assert_eq!(checkout("", job, make).len(), 1);
    // the job overrides the workflow, and the step both
    assert_eq!(checkout(wf, base, make), [""; 0]);
    assert_eq!(checkout("", job, "      - run: make\n        working-directory: base\n"), [""; 0]);
    // a path from the default directory
    assert_eq!(checkout("", base, "      - run: bash ../pr/run.sh\n").len(), 1);

    let artifact = |job_defaults: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n{job_defaults}    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: payload\n          path: payload\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: bash run.sh\n"
            ),
        )
    };
    assert_eq!(artifact(""), [""; 0]);
    assert_eq!(artifact("    defaults:\n      run:\n        working-directory: payload\n"), ["12:15"]);
}

/// An action that runs what is in the workspace runs the code of a checkout in a subdirectory when an input of it
/// names that directory (`context: ./pr` of docker/build-push-action). v2 counts such an action only for a checkout
/// at the root (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_workspace_action_on_the_directory_of_a_checkout() {
    let lint = |with: &str| {
        found(
            "untrusted-checkout",
            &format!(
                "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v1\n        with:\n          ref: ${{{{ github.event.pull_request.head.sha }}}}\n          path: pr\n      - uses: docker/build-push-action@v6\n        with:\n{with}"
            ),
        )
        .len()
    };
    assert_eq!(lint("          context: ./pr\n"), 1);
    assert_eq!(lint("          context: pr/app\n"), 1);
    assert_eq!(lint("          context: ${{ github.workspace }}/pr\n"), 1);
    assert_eq!(lint("          context: .\n          file: pr/Dockerfile\n"), 1);
    // the Dockerfile of the workspace by an absolute path, with the default git context
    assert_eq!(lint("          file: ${{ github.workspace }}/pr/Dockerfile\n"), 1);
    assert_eq!(lint("          file: ${{ github.workspace }}/base/Dockerfile\n"), 0);
    assert_eq!(lint("          file: pr/Dockerfile\n"), 0); // in the git context
    // another directory, the root, or the remote context
    assert_eq!(lint("          context: ./base\n"), 0);
    assert_eq!(lint("          context: .\n"), 0);
    assert_eq!(lint("          context: base/../pr2\n"), 0);
    assert_eq!(lint("          push: false\n"), 0);
}

/// A condition on the event of the triggering run is a guard when the whole condition keeps out the events of pull
/// requests: the negation and `||` count. v2 reads only the comparison the event is in (see "v3 differs from v2" in
/// docs/rust-port.md).
#[test]
fn a_guard_on_the_event_of_the_triggering_run() {
    let lint = |cond: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    if: {cond}\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: payload\n          path: payload\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: bash payload/run.sh\n"
            ),
        )
        .len()
    };
    let ev = "github.event.workflow_run.event";
    let other = "github.event.workflow_run.conclusion == 'success'";
    assert_eq!(lint(&format!("{ev} == 'push'")), 0);
    assert_eq!(lint(&format!("{ev} == 'push' && {other}")), 0);
    assert_eq!(lint(&format!("{ev} == 'push' || {ev} == 'schedule'")), 0);
    assert_eq!(lint(&format!("!({ev} != 'push')")), 0);
    assert_eq!(lint(&format!("({ev} == 'push') == true")), 0);
    assert_eq!(lint(&format!("{ev} != 'pull_request'")), 0); // as in v2
    // the condition lets a pull request through
    assert_eq!(lint(&format!("${{{{ !({ev} == 'push') }}}}")), 1);
    assert_eq!(lint(&format!("{ev} == 'push' || {other}")), 1);
    assert_eq!(lint(&format!("({ev} == 'push') == false")), 1);
    assert_eq!(lint(&format!("{ev} == 'pull_request'")), 1);
}

/// One artifact downloaded by name without a directory lands in the root of the workspace, not in a directory of its
/// name: any command of the workspace may run or read it, until a checkout at the root cleans the workspace. v2 takes
/// the name for the directory (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn an_artifact_in_the_root_of_the_workspace() {
    let wr = "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let action = |uses: &str, with: &str, after: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - uses: {uses}\n        with:\n{with}          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n{after}"
            ),
        )
        .len()
    };
    let dl = "actions/download-artifact@v4";
    let name = "          name: pr\n";
    assert_eq!(action(dl, name, "      - run: bash run.sh\n"), 1);
    assert_eq!(action(dl, name, "      - run: echo \"PR=$(cat pr_number.txt)\" >> \"$GITHUB_ENV\"\n"), 1);
    assert_eq!(action(dl, name, "      - run: npm ci\n"), 1);
    assert_eq!(action(dl, name, "      - uses: ./.github/actions/comment\n"), 1);
    assert_eq!(action(dl, &format!("{name}          path: .\n"), "      - run: bash run.sh\n"), 1);
    assert_eq!(action("dawidd6/action-download-artifact@v6", name, "      - run: bash run.sh\n"), 1);
    // in a directory, by a regular expression, or all artifacts each in a directory of its name
    assert_eq!(action(dl, &format!("{name}          path: pr\n"), "      - run: bash run.sh\n"), 0);
    assert_eq!(
        action(
            "dawidd6/action-download-artifact@v6",
            &format!("{name}          name_is_regexp: true\n"),
            "      - run: bash run.sh\n"
        ),
        0
    );
    assert_eq!(action(dl, "          pattern: pr-*\n", "      - run: bash run.sh\n"), 0);
    // several artifacts merged into the root, or into a directory
    let merged = "          pattern: pr-*\n          merge-multiple: true\n";
    assert_eq!(action(dl, merged, "      - run: bash run.sh\n"), 1);
    assert_eq!(action(dl, &format!("{merged}          path: pr\n"), "      - run: bash run.sh\n"), 0);
    assert_eq!(action(dl, &format!("{merged}          path: pr\n"), "      - run: bash pr/run.sh\n"), 1);
    // a checkout at the root cleans the workspace
    assert_eq!(action(dl, name, "      - uses: actions/checkout@v4\n      - run: npm ci\n"), 0);
    assert_eq!(
        action(
            dl,
            name,
            "      - uses: actions/checkout@v4\n        with:\n          clean: false\n      - run: npm ci\n"
        ),
        1
    );
    assert_eq!(
        action(
            dl,
            name,
            "      - uses: actions/checkout@v4\n        with:\n          path: base\n      - run: npm ci\n"
        ),
        1
    );
    // a checkout that may fail before it cleans: with continue-on-error, or for a step that runs after a failure
    let checkout = "      - uses: actions/checkout@v4\n";
    assert_eq!(action(dl, name, &format!("{checkout}        continue-on-error: true\n      - run: npm ci\n")), 1);
    assert_eq!(action(dl, name, &format!("{checkout}      - if: always()\n        run: npm ci\n")), 1);
    assert_eq!(action(dl, name, &format!("{checkout}      - if: success()\n        run: npm ci\n")), 0);
    // a download in the background may put the files back after the checkout, unless it is waited for before
    let bg = |steps: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - id: dl\n        uses: {dl}\n        background: true\n        with:\n{name}          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n{steps}"
            ),
        )
        .len()
    };
    assert_eq!(bg(&format!("{checkout}      - wait: dl\n      - run: npm ci\n")), 1);
    assert_eq!(bg(&format!("      - wait: dl\n{checkout}      - run: npm ci\n")), 0);
    assert_eq!(bg(&format!("      - wait: dl\n        if: ${{{{ false }}}}\n{checkout}      - run: npm ci\n")), 1);

    let gh = |cmd: &str| {
        found(
            "untrusted-artifact",
            &format!("{wr}      - run: |\n          {cmd}\n        env:\n          GH_TOKEN: ${{{{ github.token }}}}\n      - run: bash run.sh\n"),
        )
        .len()
    };
    let id = "${{ github.event.workflow_run.id }}";
    assert_eq!(gh(&format!("gh run download {id} -n pr")), 1);
    assert_eq!(gh(&format!("gh run download {id} -n pr -D pr")), 0);
    assert_eq!(gh(&format!("gh run download {id} -n pr -n logs")), 0);
}

/// The text of a check that a command only prints, or that is in a comment, checks nothing: the use of the artifact
/// after it is reported. v2 takes any match (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn printed_text_is_no_check() {
    let lint = |check: &str| {
        found(
            "untrusted-artifact",
            &format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: payload\n          path: payload\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: {check}\n      - run: bash payload/run.sh\n"
            ),
        )
        .len()
    };
    assert_eq!(lint("echo 'grep -E'"), 1);
    assert_eq!(lint("echo done # sha256sum -c payload/sums"), 1);
    assert_eq!(lint("sha256sum -c payload/sums"), 0);
}

/// A check holds the use back only when its failure reaches the end of its step: not when a shell without `set -e`
/// goes on after it, when the status of `check && x` is overwritten, or when the `exit 1` of the script is not the
/// handler of its failure. v2 takes any step that validates for a check (see "v3 differs from v2" in
/// docs/rust-port.md).
#[test]
fn the_failure_of_a_check_must_end_its_step() {
    let lint = |check: &str, extra: &str| {
        let check = check.replace('\n', "\n          ");
        found(
            "untrusted-artifact",
            &format!(
                "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: payload\n          path: payload\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: |\n          {check}\n{extra}      - run: bash payload/run.sh\n"
            ),
        )
        .len()
    };
    let check = "grep -Eq '^[0-9]+$' payload/id";
    assert_eq!(lint(&format!("{check}; echo done"), ""), 0);
    assert_eq!(lint(&format!("{check}; echo done"), "        shell: bash {0}\n"), 1);
    assert_eq!(lint(&format!("set -e\n{check}; echo done"), "        shell: bash {0}\n"), 0);
    assert_eq!(lint(&format!("set -- -e\n{check}; echo done"), "        shell: bash {0}\n"), 1);
    assert_eq!(lint(&format!("{check} || true\nexit 0\nexit 1"), ""), 1);
    assert_eq!(lint(&format!("{check} || exit 1\nexit 0"), ""), 0);
    assert_eq!(lint(&format!("{check} && :\n:"), ""), 1);
    assert_eq!(lint(&format!("{check} && :"), ""), 0);
    // `exit` without a status leaves with the status of the command before it
    assert_eq!(lint(&format!("{check} && exit\n:"), ""), 1);
    assert_eq!(lint(&format!("{check} || exit\n:"), ""), 0);
    assert_eq!(lint(&format!("if ! {check}; then exit; fi\n:"), ""), 1);
    assert_eq!(lint(&format!("{check} || {{ echo bad; exit; }}\n:"), ""), 1);
    assert_eq!(lint(&format!("{check} || {{ echo bad; false; exit; }}\n:"), "        shell: bash {0}\n"), 0);
    // a check in a function runs where the function is called, and not at all when it is not
    let func = format!("check() {{ {check}; }}");
    assert_eq!(lint(&format!("{func}\necho done"), ""), 1);
    assert_eq!(lint(&format!("{func}\ncheck\necho done"), ""), 0);
    assert_eq!(lint(&format!("{func}\ncheck || true\necho done"), ""), 1);
    assert_eq!(lint(&format!("{func}\ncheck || exit 1\necho done"), "        shell: bash {0}\n"), 0);
    assert_eq!(lint(&format!("{func}\nif ! check; then exit 1; fi\necho done"), "        shell: bash {0}\n"), 0);
    assert_eq!(lint(&format!("{func}\nset +e\ncheck\necho done"), ""), 1);
    assert_eq!(lint(&format!("check() {{ {check} || return 1; echo ok; }}\ncheck; echo done"), ""), 0);
    assert_eq!(lint(&format!("check() {{ {check} || return 1; }}\ncheck || true"), ""), 1);
    assert_eq!(lint(&format!("check() {{ {check} || exit 1; }}\ncheck || true"), ""), 0);
    assert_eq!(lint(&format!("{func}\nrun() {{ check; }}\nrun\necho done"), ""), 0);
    assert_eq!(lint(&format!("{func}\nrun() {{ check; }}\necho done"), ""), 1);
    // a check in a part of the script that may not run stops the step only when the step also fails without it
    assert_eq!(lint(&format!("if [ -f x ]; then {check}; fi"), ""), 1);
    assert_eq!(lint(&format!("if [ -f x ]; then {check}; else exit 1; fi"), ""), 0);
    assert_eq!(lint(&format!("[ -f x ] && {check}"), ""), 0);
    assert_eq!(lint(&format!("[ -f x ] && {check}\necho done"), ""), 1);
    assert_eq!(lint(&format!("for f in a b; do {check}; done"), ""), 1);
    assert_eq!(lint(&format!("{func}\nif false; then check; fi"), ""), 1);
    assert_eq!(lint(&format!("{func}\nif [ -f x ]; then check; fi\ncheck\necho done"), ""), 0);
}

/// The commands after the download in the same script use the artifact as a later step would, up to the first check
/// of the script; and a step that validates may use the artifact before its first check. v2 looks at the steps after
/// the download only, and skips a step that validates (see "v3 differs from v2" in docs/rust-port.md).
#[test]
fn a_use_in_the_step_of_the_download_or_of_a_check() {
    let wr = "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let id = "${{ github.event.workflow_run.id }}";
    let same = |after: &str| {
        let after = after.replace('\n', "\n          ");
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - run: |\n          gh run download {id} -n build -D payload\n          {after}\n        env:\n          GH_TOKEN: ${{{{ github.token }}}}\n"
            ),
        )
    };
    assert_eq!(same("bash payload/run.sh"), ["9:9"]);
    assert_eq!(same("cd payload\n./run.sh"), ["9:9"]);
    assert_eq!(same("echo \"X=$(cat payload/x)\" >> \"$GITHUB_ENV\""), ["9:9"]);
    // before the download, or after a check
    assert_eq!(
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - run: |\n          bash payload/run.sh\n          gh run download {id} -n build -D payload\n        env:\n          GH_TOKEN: ${{{{ github.token }}}}\n"
            )
        ),
        [""; 0]
    );
    assert_eq!(same("sha256sum -c payload/sums\nbash payload/run.sh"), [""; 0]);
    assert_eq!(same("grep -qE '^[0-9]+$' payload/id && bash payload/run.sh"), [""; 0]);
    // after a check that does not hold the use back
    assert_eq!(same("grep -Eq '^[0-9]+$' payload/id || true\nbash payload/run.sh"), ["9:9"]);
    assert_eq!(same("grep -Eq '^[0-9]+$' payload/id | tee log\nbash payload/run.sh"), ["9:9"]);
    // a later stage of the pipeline of the check runs beside it, whatever its outcome
    assert_eq!(same("grep -Eq '^[0-9]+$' payload/id | bash payload/run.sh"), ["9:9"]);
    assert_eq!(same("if grep -Eq '^[0-9]+$' payload/id; then echo ok; fi\nbash payload/run.sh"), ["9:9"]);
    assert_eq!(same("if grep -Eq '[^0-9]' payload/id; then exit 1; fi\nbash payload/run.sh"), [""; 0]);

    // a check of the download step holds back the later steps only when it runs after the download
    let later = |run: &str| {
        let run = run.replace('\n', "\n          ");
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - run: |\n          {run}\n        env:\n          GH_TOKEN: ${{{{ github.token }}}}\n      - run: bash payload/run.sh\n"
            ),
        )
        .len()
    };
    let dl = format!("gh run download {id} -n build -D payload");
    assert_eq!(later(&format!("sha256sum -c payload/sums\n{dl}")), 1);
    assert_eq!(later(&format!("sha256sum -c payload/sums || exit 1\n{dl}\necho done")), 1);
    assert_eq!(later(&format!("{dl}\nsha256sum -c payload/sums")), 0);
    assert_eq!(later(&format!("grep -Eq '^[0-9]+$' id\n{dl}\nsha256sum -c payload/sums")), 0);
    // past the calls of a function that the rule follows, a check in it stops the step no more
    let calls = "check\n".repeat(65);
    assert_eq!(later(&format!("{dl}\ncheck() {{ sha256sum -c payload/sums; }}\n{calls}")), 1);

    let check = |run: &str| {
        let run = run.replace('\n', "\n          ");
        found(
            "untrusted-artifact",
            &format!(
                "{wr}      - uses: actions/download-artifact@v4\n        with:\n          name: payload\n          path: payload\n          run-id: {id}\n          github-token: ${{{{ github.token }}}}\n      - run: |\n          {run}\n"
            ),
        )
        .len()
    };
    assert_eq!(check("bash payload/run.sh; test \"$VALUE\" -eq 123"), 1);
    assert_eq!(check("tar -xf payload/a.tar\nsha256sum -c sums"), 1);
    assert_eq!(check("test \"$(cat payload/id)\" -eq 123 && bash payload/run.sh"), 0);
    assert_eq!(check("if [[ $(cat payload/id) =~ ^[0-9]+$ ]]; then bash payload/run.sh; fi"), 0);
    assert_eq!(check("grep -Eq '^[0-9]+$' payload/id || true\nbash payload/run.sh"), 1);
    assert_eq!(check("grep -Eq '^[0-9]+$' payload/id || echo bad; bash payload/run.sh"), 1);
    assert_eq!(check("grep -Eq '^[0-9]+$' payload/id || exit 1; bash payload/run.sh"), 0);
    assert_eq!(check("echo \"ID=$(grep -E '^[0-9]+$' payload/id)\" >> \"$GITHUB_ENV\""), 0);
    // the output of the pipeline is what the check lets through, but a later stage runs whatever it lets through
    assert_eq!(check("grep -E '^[0-9]+$' payload/id | head -n 1 >> \"$GITHUB_ENV\""), 0);
    assert_eq!(check("grep -E '^[0-9]+$' payload/id | tr -d '\\n' | cut -c 1-8 >> \"$GITHUB_ENV\""), 0);
    assert_eq!(check("grep -qE '^ok$' payload/x | cat payload/x >> \"$GITHUB_OUTPUT\""), 1);
    assert_eq!(check("grep -E '^ok$' payload/x | head -n 1 payload/y >> \"$GITHUB_OUTPUT\""), 1);
    assert_eq!(check("grep -E '^ok$' payload/x | echo \"X=$(cat payload/y)\" >> \"$GITHUB_OUTPUT\""), 1);
    assert_eq!(check("grep -qE '^ok$' payload/x | cat < payload/x >> \"$GITHUB_OUTPUT\""), 1);
    assert_eq!(check("grep -qE '^ok$' payload/x | { read -r X < payload/y; echo \"X=$X\"; } >> \"$GITHUB_OUTPUT\""), 1);
    assert_eq!(check("grep -E '^ok$' < payload/x | head -n 1 >> \"$GITHUB_OUTPUT\""), 0);
    assert_eq!(check("grep -E '^ok$' payload/x | head -n 1 >> \"$GITHUB_OUTPUT\" < /dev/null"), 0);
    assert_eq!(check("grep -Eq '^[0-9]+$' payload/id | bash payload/run.sh"), 1);
    assert_eq!(check("set -o pipefail\ngrep -Eq '^[0-9]+$' payload/id | tar -xf payload/a.tar"), 1);
    // a check in a function holds back what runs after it in the function, or after the call in the statement of the
    // call, not what runs before the call or after a check that lets the script go on
    let func = "check() { sha256sum -c payload/sums; }";
    assert_eq!(check(&format!("{func}\nbash payload/run.sh\ncheck")), 1);
    assert_eq!(check(&format!("{func}\nbash payload/run.sh && check")), 1);
    assert_eq!(check(&format!("{func}\ncheck && bash payload/run.sh")), 0);
    assert_eq!(check(&format!("{func}\ncheck\nbash payload/run.sh")), 0);
    assert_eq!(check("check() { sha256sum -c payload/sums || true; bash payload/run.sh; }\ncheck"), 1);
    assert_eq!(check("check() { sha256sum -c payload/sums && bash payload/run.sh; }\ncheck || true"), 0);
    assert_eq!(check("check() { grep -Eq '^[0-9]+$' payload/id | bash payload/run.sh; }\ncheck"), 1);
    assert_eq!(check("get() { echo \"ID=$(grep -E '^[0-9]+$' payload/id)\" >> \"$GITHUB_ENV\"; }\nget"), 0);
    // a command of the function runs at each call of it, so each call must hold it back
    let body = "check() { sha256sum -c payload/sums; bash payload/run.sh; }";
    assert_eq!(check(&format!("{body}\ncheck\ncheck")), 0);
    assert_eq!(check(&format!("{body}\ncheck || true\ncheck")), 1);
    assert_eq!(check(&format!("{body}\ncheck\ncheck || true")), 1);
    // nor past the calls that the rule follows, so a call it does not follow may run it unchecked
    assert_eq!(check(&format!("{body}\n{}check || true", "check\n".repeat(64))), 1);
    // the options at a check in a function are those of the call, changed by what the function runs before the check
    let run = "set -e\naudit\nbash payload/run.sh";
    assert_eq!(check(&format!("audit() {{ sha256sum -c payload/sums; :; }}\n{run}")), 0);
    assert_eq!(check(&format!("audit() {{ set +e; sha256sum -c payload/sums; :; }}\n{run}")), 1);
    assert_eq!(check(&format!("audit() {{ [ -f x ] && set +e; sha256sum -c payload/sums; :; }}\n{run}")), 1);
    assert_eq!(check(&format!("audit() {{ sha256sum -c payload/sums; set +e; }}\n{run}")), 0);
    assert_eq!(check("set +e\naudit() { set -e; sha256sum -c payload/sums; }\naudit\nbash payload/run.sh"), 0);
    // a check in a part of the script that may not run holds back only what does not run either without it
    let sums = "sha256sum -c payload/sums";
    assert_eq!(check(&format!("if [ -f payload/sums ]; then {sums}; fi\nbash payload/run.sh")), 1);
    assert_eq!(check(&format!("if [ -f payload/sums ]; then {sums}; bash payload/run.sh; fi")), 0);
    assert_eq!(check(&format!("if [ -f payload/sums ]; then {sums}; else exit 1; fi\nbash payload/run.sh")), 0);
    assert_eq!(check(&format!("if a; then if b; then {sums}; fi; exit 1; fi\nbash payload/run.sh")), 1);
    assert_eq!(check(&format!("{func}\nif false; then check; fi\nbash payload/run.sh")), 1);
}
