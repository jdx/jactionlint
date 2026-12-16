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

/// `find` from above a checkout or a download in a subdirectory runs what it finds there, and an inline `awk` program
/// that starts commands runs code. v2 counts neither (see "v3 differs from v2" in docs/rust-port.md).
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

    let artifact = |run: &str| {
        let src = format!(
            "on:\n  workflow_run:\n    workflows: [Build]\n    types: [completed]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/download-artifact@v4\n        with:\n          name: pr\n          path: pr\n          run-id: ${{{{ github.event.workflow_run.id }}}}\n          github-token: ${{{{ github.token }}}}\n      - run: {run}\n"
        );
        lint("rules:\n  untrusted-artifact: error\n", &src)
    };
    assert_eq!(found(artifact(r"find . -name '*.sh' -exec sh {} \;")), ["9"]);
    assert_eq!(found(artifact(r"find base -name '*.sh' -exec sh {} \;")), [""; 0]);
}
