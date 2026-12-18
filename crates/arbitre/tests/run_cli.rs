//! The tests of the command line of `arbitre run` and `arbitre cache` (internal/runner/cli_test.go): --list
//! and its JSON, the usage errors, --dry-run and the cache command. None of them runs a step, so they run the command
//! in this process, but the cache command, which works in the working directory and reads `ARBITRE_CACHE_DIR`,
//! and so runs as the binary.

// `arbitre run`, through the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use std::path::Path;

use arbitre_runner::cache::Store;
use arbitre_runner::cli::{EXIT_ERROR, EXIT_FAILURE, EXIT_OK, EXIT_USAGE};
use arbitre_runner::contexts::read_repo_info;
use serde_json::Value;

use common::run::{TempDir, repo_with, run_bin, run_main};

fn list_testdata(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/list").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

const ONE_JOB: &str = "on: push\njobs:\n  j:\n    runs-on: x\n    steps: [{run: e}]\n";

/// `TestListGolden`.
#[test]
fn list_golden() {
    // git on Windows may check the golden out with CRLF
    let want = list_testdata("ci.golden").replace("\r\n", "\n");
    let dir = repo_with(&[("ci.yml", &list_testdata("ci.yml"))]);
    let full = dir.path().join(".github/workflows/ci.yml");
    for arg in ["ci", "ci.yml", &full.to_string_lossy()] {
        let (code, out, err) = run_main(dir.path(), &["--list", arg]);
        assert!(
            code == EXIT_OK && out == want,
            "run --list {arg}: code {code}\n--- got ---\n{out}\n--- want ---\n{want}\nstderr: {err}"
        );
    }
    let (code, out, _) = run_main(dir.path(), &["--list"]);
    assert!(code == EXIT_OK && out == want, "run --list (no workflow): code {code}\n{out}");
}

/// `TestListJobSelection`.
#[test]
fn list_job_selection() {
    let dir = repo_with(&[("ci.yml", &list_testdata("ci.yml"))]);
    let (code, out, err) = run_main(dir.path(), &["--list", "-j", "shards"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(
        out.contains("shards") && out.contains("lint") && !out.contains("test (") && !out.contains("release"),
        "selection wrong:\n{out}"
    );
    let (code, _, err) = run_main(dir.path(), &["--list", "-j", "nope"]);
    assert!(code == EXIT_USAGE && err.contains(r#"no job "nope""#), "unknown job: code {code}: {err}");
}

/// `TestListJSON`.
#[test]
fn list_json() {
    let dir = repo_with(&[("ci.yml", &list_testdata("ci.yml"))]);
    let (code, out, err) = run_main(dir.path(), &["--list", "--json", "-j", "test"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let plans: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    let plans = plans.as_array().unwrap();
    assert!(plans.len() == 1 && plans[0]["jobs"].as_array().unwrap().len() == 4, "plans = {plans:?}");
    let test = plans[0]["jobs"].as_array().unwrap().iter().find(|j| j["id"] == "test").expect("no job test");
    let cells = test["cells"].as_array().unwrap();
    assert!(
        test["selected"] == true && cells.len() == 3 && cells[2]["matrix"]["os"] == "my-runner",
        "test job = {test:?}"
    );
}

/// `TestEventNote`.
#[test]
fn event_note() {
    let dir = repo_with(&[("a.yml", "on: pull_request\njobs:\n  j:\n    runs-on: x\n    steps: [{run: e}]\n")]);
    let (_, out, _) = run_main(dir.path(), &["--list", "--event", "push"]);
    assert!(out.contains(r#"no "push" trigger"#), "no note:\n{out}");
    let (_, out, _) = run_main(dir.path(), &["--list", "--event", "pull_request"]);
    assert!(!out.contains("note:"), "unexpected note:\n{out}");
}

/// `TestUsageErrors`.
#[test]
fn usage_errors() {
    let dir = repo_with(&[("a.yml", ONE_JOB), ("b.yml", ONE_JOB)]);
    let cases: &[(&str, &[&str], i32, &str)] = &[
        ("two workflows without --list", &[], EXIT_USAGE, "2 workflows"),
        ("unknown workflow", &["--list", "zzz"], EXIT_USAGE, r#"no workflow "zzz""#),
        ("json without list", &["--json", "a"], EXIT_USAGE, "--json can only be used with --list"),
        ("unknown flag", &["--bogus"], EXIT_USAGE, "bogus"),
        ("two args", &["--list", "a", "b"], EXIT_USAGE, "one workflow"),
        (
            "allow-net without proxy",
            &["--allow-net", "x.example", "--no-lint", "a"],
            EXIT_USAGE,
            "only applies to --net=proxy",
        ),
        ("learn with none", &["--learn", "--net=none", "--no-lint", "a"], EXIT_USAGE, "--learn needs --net=proxy"),
        ("bad sandbox value", &["--sandbox=maybe", "--no-lint", "a"], EXIT_USAGE, "--sandbox must be on or off"),
        ("bad secret", &["--secret", "nope", "a"], EXIT_USAGE, "NAME=VALUE"),
    ];
    for (name, args, want_code, msg) in cases {
        let (code, _, err) = run_main(dir.path(), args);
        assert!(
            code == *want_code && err.contains(msg),
            "{name}: code {code} (want {want_code}), stderr {err:?} (want {msg:?})"
        );
    }
}

/// `TestInvalidWorkflow`.
#[test]
fn invalid_workflow() {
    let dir = repo_with(&[("bad.yml", "on: push\njobs:\n  j:\n    steps: [{run: e}\n")]);
    let (code, _, err) = run_main(dir.path(), &["--list", "bad"]);
    assert!(code == EXIT_ERROR && err.contains("not a valid workflow"), "code {code}: {err:?}");
}

/// A workflow in UTF-16 with a byte order mark is read as the linter reads it (yaml.v4 decodes it in v2).
#[test]
fn utf16_workflow() {
    let dir = repo_with(&[]);
    let mut b = vec![0xff, 0xfe];
    b.extend(ONE_JOB.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
    std::fs::write(dir.path().join(".github/workflows/u.yml"), b).unwrap();
    let (code, out, err) = run_main(dir.path(), &["--list", "u"]);
    assert!(code == EXIT_OK && out.contains("u.yml") && err.is_empty(), "code {code}\n{out}\n{err}");
}

/// `TestListJobInSomeWorkflowsOnly`.
#[test]
fn list_job_in_some_workflows_only() {
    let dir = repo_with(&[
        ("a.yml", "on: push\njobs:\n  build:\n    runs-on: x\n    steps: [{run: e}]\n"),
        ("b.yml", "on: push\njobs:\n  test:\n    runs-on: x\n    steps: [{run: e}]\n"),
        ("c.yml", "on: push\njobs:\n  lint:\n    runs-on: x\n    steps: [{run: e}]\n"),
    ]);
    let (code, out, err) = run_main(dir.path(), &["--list", "-j", "test"]);
    assert!(
        code == EXIT_OK && out.contains("b.yml") && !out.contains("a.yml") && err.is_empty(),
        "a job that only some workflows have: code {code}\n{out}\n{err}"
    );
    let (code, _, err) = run_main(dir.path(), &["--list", "-j", "nowhere"]);
    assert!(
        code == EXIT_USAGE && err.contains("no workflow has the job nowhere"),
        "a job that no workflow has: code {code} {err:?}"
    );
}

/// `TestListResolvesExpressions`.
#[test]
fn list_resolves_expressions() {
    let src = r#"name: dyn
on: workflow_dispatch
jobs:
  build:
    runs-on: self-hosted
    steps: [{run: e}]
  matrixed:
    name: Test ${{ matrix.os }} on ${{ inputs.suffix }}
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: ${{ fromJSON(inputs.oses) }}
        include: ${{ fromJSON(inputs.extra) }}
    steps: [{run: e}]
  whole:
    runs-on: self-hosted
    strategy: ${{ fromJSON(inputs.strategy) }}
    steps: [{run: e}]
  skipped:
    if: github.event_name == 'push'
    runs-on: self-hosted
    steps: [{run: e}]
  runtime:
    needs: build
    runs-on: self-hosted
    strategy:
      matrix:
        n: ${{ fromJSON(needs.build.outputs.n) }}
    steps: [{run: e}]
"#;
    let dir = repo_with(&[("dyn.yml", src)]);
    let (code, out, err) = run_main(
        dir.path(),
        &[
            "--list",
            "dyn",
            "-e",
            "workflow_dispatch",
            "-i",
            r#"oses=["box-a","box-b"]"#,
            "-i",
            r#"extra=[{"os":"box-a","gpu":true}]"#,
            "-i",
            "suffix=ci",
            "-i",
            r#"strategy={"matrix":{"v":[1,2]}}"#,
        ],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    for want in [
        "matrixed (box-a, true)   runs-on: box-a   name: Test box-a on ci",
        "matrixed (box-b)   runs-on: box-b   name: Test box-b on ci",
        "whole (1)",
        "whole (2)",
        "skipped   runs-on: self-hosted   if: github.event_name == 'push'   => if is false",
        "runtime (matrix known at run time: ${{ fromJSON(needs.build.outputs.n) }})",
    ] {
        assert!(out.contains(want), "output lacks {want:?}:\n{out}");
    }
}

/// `TestListBadInput`.
#[test]
fn list_bad_input() {
    let dir = repo_with(&[("a.yml", ONE_JOB)]);
    let (code, _, err) = run_main(dir.path(), &["--list", "-i", "novalue"]);
    assert!(code == EXIT_USAGE && err.contains("NAME=VALUE"), "code {code} {err:?}");
    let missing = dir.path().join("missing.json");
    let (code, _, err) = run_main(dir.path(), &["--list", "--event-file", &missing.to_string_lossy()]);
    assert!(code == EXIT_USAGE && err.contains("missing.json"), "code {code} {err:?}");
}

/// `TestListWithoutTheInputsAMatrixNeeds`.
#[test]
fn list_without_the_inputs_a_matrix_needs() {
    let src = r#"on:
  workflow_dispatch:
    inputs:
      debug:
        type: boolean
        default: true
      count:
        type: number
        default: "3"
      env:
        default: staging
jobs:
  matrixed:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: ${{ fromJSON(inputs.oses) }}
    steps: [{run: e}]
  typed:
    if: inputs.debug == true && inputs.count == 3 && inputs.env == 'staging'
    runs-on: x
    steps: [{run: e}]
  later:
    needs: typed
    if: needs.typed.result == 'success'
    runs-on: x
    steps: [{run: e}]
"#;
    let dir = repo_with(&[("w.yml", src)]);
    let (code, out, err) = run_main(dir.path(), &["--list", "w", "-e", "workflow_dispatch"]);
    assert_eq!(code, EXIT_OK, "a matrix that needs an input that was not given made the plan fail:\n{err}");
    for want in [
        "matrixed (matrix known at run time: cannot be evaluated yet",
        "typed   runs-on: x   if: inputs.debug == true",
        "=> if is true",
    ] {
        assert!(out.contains(want), "output lacks {want:?}\n{out}");
    }
    // the condition that reads needs is left alone instead of being evaluated against an empty context
    for line in out.lines() {
        assert!(!(line.contains("later") && line.contains("=> if is")), "a condition on needs was evaluated: {line}");
    }
    // a boolean given with -i is a boolean
    let (_, out, _) = run_main(dir.path(), &["--list", "w", "-e", "workflow_dispatch", "-i", "debug=false"]);
    assert!(out.contains("=> if is false"), "-i debug=false:\n{out}");
}

/// `TestCacheCommand`. `arbitre cache` works on the repository of the working directory and reads
/// `ARBITRE_CACHE_DIR`, so this test runs the binary.
#[test]
fn cache_command() {
    let state = TempDir::new();
    let dir = repo_with(&[]);
    let repo = read_repo_info(&dir.path().to_string_lossy());
    let id = arbitre_runner::engine::sanitize_name(&format!("{}-{}", repo.owner, repo.name));
    let repo_dir = state.path().join("cache").join(id);
    let st = Store::open(&repo_dir).unwrap();
    for k in ["go-a", "go-b", "rust-a"] {
        let p = st.reserve("refs/heads/main", k, "v").unwrap();
        std::fs::write(&p.path, "12345").unwrap();
        st.commit(&p, 5).unwrap();
    }
    let state_env = state.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let mut all = vec!["cache"];
        all.extend_from_slice(args);
        run_bin(Some(dir.path()), &all, &[("ARBITRE_CACHE_DIR", &state_env)])
    };
    let (code, out, _) = run(&["path"]);
    assert!(code == 0 && same_dir(Path::new(out.trim()), &repo_dir), "path: {code} {out:?}");
    let (code, out, _) = run(&["ls"]);
    assert!(
        code == 0 && out.contains("go-a") && out.contains("rust-a") && out.contains("5 B") && out.contains("main"),
        "ls: {code}\n{out}"
    );
    let (code, out, _) = run(&["rm", "go-*"]);
    assert!(code == 0 && out.contains("removed 2 entries"), "rm prefix: {code} {out:?}");
    let (code, _, _) = run(&["rm", "nothing"]);
    assert_eq!(code, EXIT_FAILURE, "rm of nothing must fail");
    let (code, out, _) = run(&["prune"]);
    assert!(code == 0 && out.contains("removed"), "prune: {code} {out:?}");
    let (code, out, _) = run(&["ls", "--all"]);
    assert!(code == 0 && out.contains("rust-a"), "ls --all: {code} {out:?}");
    for args in [&[][..], &["nope"], &["rm"], &["--bogus"], &["ls", "--cache-size", "x"]] {
        let (code, _, _) = run(args);
        assert_eq!(code, EXIT_USAGE, "{args:?}: exit {code}, want usage");
    }
    let (code, out, _) = run(&["--help"]);
    assert!(code == 0 && out.contains("prune"), "help: {code}");
}

/// Whether two paths name the same directory: the working directory of the binary may be reached through a symbolic
/// link (/tmp on macOS), as `os.Getwd` may be in v2.
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// `TestListSeesEventInputsAndDoesNotGuessStatuses`.
#[test]
fn list_sees_event_inputs_and_does_not_guess_statuses() {
    let src = r#"on:
  workflow_dispatch:
    inputs:
      tag:
        default: v1
      flag:
        type: boolean
        default: true
jobs:
  first:
    runs-on: x
    steps: [{run: e}]
  by-event-input:
    needs: first
    if: github.event.inputs.tag == 'v1' && github.event.inputs.flag == 'true'
    runs-on: x
    steps: [{run: e}]
  after-failure:
    needs: first
    if: failure()
    runs-on: x
    steps: [{run: e}]
  always-true:
    needs: first
    if: failure() || true
    runs-on: x
    steps: [{run: e}]
  not-pushed:
    needs: first
    if: github.event_name == 'push'
    runs-on: x
    steps: [{run: e}]
"#;
    let line = |out: &str, job: &str| -> String {
        out.lines().find(|l| l.trim().starts_with(&format!("{job} "))).unwrap_or_default().to_string()
    };
    let dir = repo_with(&[("w.yml", src)]);
    let (_, out, _) = run_main(dir.path(), &["--list", "w", "-e", "workflow_dispatch"]);
    let l = line(&out, "by-event-input");
    assert!(!l.contains("=> if is"), "success of the needed job is not known, so the condition is not decided: {l}");
    let l = line(&out, "after-failure");
    assert!(!l.contains("=> if is"), "failure() with needs must stay open: {l}");
    let l = line(&out, "always-true");
    assert!(l.contains("=> if is true"), "failure() || true is definite: {l}");
    let l = line(&out, "not-pushed");
    assert!(l.contains("=> if is false"), "a false condition stays false whatever the needs do: {l}");
    // without needs the inputs are visible in github.event.inputs
    let src2 = src.replacen("  by-event-input:\n    needs: first\n", "  by-event-input:\n", 1);
    let dir2 = repo_with(&[("w.yml", &src2)]);
    let (_, out, _) = run_main(dir2.path(), &["--list", "w", "-e", "workflow_dispatch"]);
    let l = line(&out, "by-event-input");
    assert!(l.contains("=> if is true"), "github.event.inputs is not filled: {l}");
}

/// `TestDryRun`.
#[test]
fn dry_run() {
    let src = r#"name: dry
on: push
env:
  WORKFLOW_ENV: from-workflow
jobs:
  build:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest]
    steps:
      - id: v
        run: |
          echo "version=1" >> "$GITHUB_OUTPUT"
          echo "building on ${{ matrix.os }} as ${{ github.actor }} in ${{ github.repository }}"
        env:
          TOKEN: ${{ secrets.TOKEN }}
          PLAIN: x
      - if: failure()
        run: echo "only after a failure"
      - uses: actions/cache@v4
        with:
          path: ~/.cache
          key: k-${{ matrix.os }}
      - name: deploy with ${{ secrets.TOKEN }}
        run: echo "the output is '${{ steps.v.outputs.version }}'"
        shell: python
        working-directory: sub
"#;
    let dir = repo_with(&[]);
    let marker = dir.path().join("must-not-exist");
    let wf = src.replacen(
        r#"echo "version=1" >> "$GITHUB_OUTPUT""#,
        &format!(r#"touch {}; echo "version=1" >> "$GITHUB_OUTPUT""#, marker.display()),
        1,
    );
    std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
    std::fs::write(dir.path().join(".github/workflows/dry.yml"), wf).unwrap();
    // A subprocess, to turn the color off whatever the environment of the test is
    let dir_arg = dir.path().to_string_lossy().into_owned();
    let (code, out, err) = run_bin(
        None,
        &["run", "-C", &dir_arg, "dry", "--dry-run", "--no-lint", "--secret", "TOKEN=hunter2"],
        &[("NO_COLOR", "1")],
    );
    assert_eq!(code, EXIT_OK, "{out}\n{err}");
    if cfg!(target_os = "linux") {
        for want in [
            "[job] build (ubuntu-latest)  [dry run, on this machine]",
            "building on ubuntu-latest as ",
            "env TOKEN=***",
            "env PLAIN=x",
            "if: failure()  => false",
            "uses: actions/cache@v4",
            "with key=k-ubuntu-latest",
            "with path=~/.cache",
            "shell: python {0}",
            "working-directory: sub",
            "] deploy with ***",
            "the output is ''",
            "[job] build (macos-latest): skipped (runs-on macos-latest needs macOS",
        ] {
            assert!(out.contains(want), "dry run lacks {want:?}\n{out}");
        }
    }
    assert!(!out.contains("hunter2"), "a secret leaked into the dry run\n{out}");
    assert!(!marker.exists(), "a dry run ran a step");
    assert!(!dir.path().join(".arbitre").exists(), "a dry run created a run directory");
}

/// `TestListShowsWhereCellsRun`.
#[test]
fn list_shows_where_cells_run() {
    let src = r#"on: push
jobs:
  j:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
    steps: [{run: e}]
  boxed:
    runs-on: ubuntu-latest
    container: ubuntu:24.04
    steps: [{run: e}]
  db:
    runs-on: self-hosted
    services:
      pg:
        image: postgres
    steps: [{run: e}]
"#;
    let dir = repo_with(&[("w.yml", src)]);
    let (_, out, _) = run_main(dir.path(), &["--list", "w", "--container"]);
    for want in [
        "j (ubuntu-latest)   runs-on: ubuntu-latest   => runs in a container: ubuntu:24.04@sha256:fe81",
        "j (macos-latest)   runs-on: macos-latest   => skipped: needs macOS",
        "j (windows-latest)   runs-on: windows-latest   => skipped: needs Windows",
        "=> runs in the job container ubuntu:24.04",
    ] {
        if want.contains("macos-latest") && cfg!(target_os = "macos")
            || want.contains("windows-latest") && cfg!(windows)
        {
            continue; // that cell is for this machine
        }
        assert!(out.contains(want), "--list lacks {want:?}\n{out}");
    }
    let (_, out, _) = run_main(dir.path(), &["--list", "w"]);
    assert!(
        out.contains("=> runs on this machine with its services in containers"),
        "--list lacks the note about services\n{out}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            out.contains(
                "j (ubuntu-latest)   runs-on: ubuntu-latest   => skipped: needs Linux (--container runs it in a Linux container)"
            ),
            "on macOS a Linux cell says how to run it\n{out}"
        );
    }
}

/// `TestOwnWorkflowsPlanAndDryRun`: the workflows of this repository go through --list and --dry-run, which catches
/// regressions of the evaluator and of the matrix expansion without running a step.
#[test]
fn own_workflows_plan_and_dry_run() {
    let root = common::root();
    let mut files: Vec<String> = std::fs::read_dir(root.join(".github/workflows"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".yml") || n.ends_with(".yaml"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    if files.is_empty() {
        eprintln!("skipped: no workflows in {}", root.display());
        return;
    }
    let mut failures = Vec::new();
    for name in &files {
        for args in [&["--list"][..], &["--list", "--json"], &["--dry-run", "--no-lint"]] {
            let mut all = vec![name.as_str()];
            all.extend_from_slice(args);
            let (code, out, err) = run_main(&root, &all);
            if code != EXIT_OK {
                failures.push(format!("{name} {args:?}: exit {code}\n{out}\n{err}"));
            }
            if out.is_empty() {
                failures.push(format!("{name} {args:?}: no output"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
