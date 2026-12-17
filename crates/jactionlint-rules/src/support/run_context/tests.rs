//! The tests of run_script_test.go, and of the shell and the environment of a step.

use super::*;
use jactionlint_workflow::ast::Exec;

fn parse(src: &str) -> Workflow {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    w.unwrap()
}

fn steps(w: &Workflow, job: &str) -> Vec<Step> {
    w.jobs.as_ref().unwrap()[job].steps.clone().unwrap()
}

fn exec_run(s: &Step) -> &ExecRun {
    match &s.exec {
        Some(Exec::Run(r)) => r,
        _ => panic!("not a run step"),
    }
}

/// `TestAnalyzeRunPositions`: the positions of the analyzed script are positions in the workflow file.
#[test]
fn analyze_run_positions() {
    const HEAD: &str = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n";
    for (name, steps_src, exact) in [
        ("literal", "      - run: |\n          echo hi\n          echo a=1 >> $GITHUB_ENV\n", true),
        (
            "literal strip",
            "      - name: x\n        run: |-\n            echo hi\n\n            echo a=1 >> $GITHUB_ENV\n",
            true,
        ),
        ("literal keep", "      - run: |+\n         echo a=1 >> $GITHUB_ENV\n", true),
        ("literal leading blank", "      - run: |\n\n          echo a=1 >> $GITHUB_ENV\n", true),
        (
            "literal expr",
            "      - run: |\n          echo ${{\n            github.ref\n          }}\n          echo a=1 >> $GITHUB_ENV\n",
            true,
        ),
        ("plain", "      - run: echo a=1 >> $GITHUB_ENV\n", true),
        ("double quoted", "      - run: \"echo a=1 >> $GITHUB_ENV\"\n", true),
        ("single quoted", "      - run: 'echo a=1 >> $GITHUB_ENV'\n", true),
    ] {
        let src = format!("{HEAD}{steps_src}");
        let w = parse(&src);
        let st = steps(&w, "test");
        let a = analyze_run(Some(exec_run(&st[0]))).unwrap_or_else(|| panic!("{name}: not analyzed"));
        let ws = a.script.writes_to(&["GITHUB_ENV"]);
        assert_eq!(ws.len(), 1, "{name}");
        let off = ws[0].redirect.loc.offset;
        let p = a.with_origin(|s, o| s.position(o, off));
        assert_eq!(p.exact, exact, "{name}");
        let line = src.split('\n').nth(p.line - 1).unwrap();
        assert!(line[p.col - 1..].starts_with(">> $GITHUB_ENV"), "{name}: {p:?} is at {:?}", &line[p.col - 1..]);
        assert_eq!(a.pos(off), Pos::new(p.line, p.col));
    }
}

/// `TestAnalyzeRunSkips`.
#[test]
fn analyze_run_skips() {
    let w = parse(
        "on: push\njobs:\n  test:\n    runs-on: windows-latest\n    steps:\n      - run: Write-Host hi\n        shell: pwsh\n      - run: echo hi\n        shell: python\n      - run: if true; then\n",
    );
    for (i, s) in steps(&w, "test").iter().enumerate() {
        assert!(analyze_run(Some(exec_run(s))).is_none(), "step {i} must not be analyzed");
    }
    assert!(analyze_run(None).is_none());
}

#[test]
fn shells_and_env() {
    let w = parse(
        r#"on: [push, pull_request_target]
env:
  A: wf
  B: wf
defaults:
  run:
    shell: sh
permissions:
  id-token: write
jobs:
  test:
    runs-on: [self-hosted, Windows]
    defaults:
      run:
        shell: 'C:\bin\Bash.EXE -eo pipefail {0}'
    env:
      b: job
    steps:
      - run: echo
        env:
          C: step
      - run: echo
        shell: ${{ matrix.shell }}
      - run: echo
        shell: python {0}
  other:
    runs-on: ubuntu-latest
    permissions: {}
    steps:
      - run: echo
"#,
    );
    let mut c = RunContext::default();
    assert!(!c.has_trigger(&["push"]));
    c.enter_workflow(&w);
    assert!(c.has_trigger(&["release", "pull_request_target"]));
    assert!(!c.has_trigger(&["release"]));
    assert!(c.grants_id_token());
    let jobs = w.jobs.as_ref().unwrap();
    c.enter_job(&jobs["test"]);
    assert!(c.windows_runner());
    let st = steps(&w, "test");
    assert_eq!(c.shell_name(exec_run(&st[0])), "bash");
    assert!(c.shell_errexit(exec_run(&st[0])));
    assert_eq!(c.shell_name(exec_run(&st[1])), "");
    assert!(!c.shell_errexit(exec_run(&st[1])));
    assert_eq!(c.shell_name(exec_run(&st[2])), "python");
    assert!(!c.shell_errexit(exec_run(&st[2])));
    assert!(c.script(Some(exec_run(&st[0]))).is_some());
    assert!(c.script(Some(exec_run(&st[2]))).is_none());
    assert_eq!(c.env_value(&st[0], "C").map(|s| s.value.as_str()), Some("step"));
    assert_eq!(c.env_value(&st[0], "A").map(|s| s.value.as_str()), Some("wf"));
    // the job sets "b", which is the variable B on Windows only
    assert_eq!(c.env_value(&st[0], "B").map(|s| s.value.as_str()), Some("job"));
    assert_eq!(c.env_context_value(&st[0], "B").map(|s| s.value.as_str()), Some("job"));
    assert!(c.env_value(&st[0], "D").is_none());
    c.leave_job();
    c.enter_job(&jobs["other"]);
    assert!(!c.windows_runner());
    let st = steps(&w, "other");
    assert_eq!(c.shell_name(exec_run(&st[0])), "sh");
    assert!(!c.grants_id_token());
    assert!(!c.permissions_come_from_caller());
}

#[test]
fn permissions_from_the_caller() {
    let job = "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    for (on, want) in [("on: workflow_call\n", true), ("on: [workflow_call, push]\n", false), ("on: push\n", false)] {
        let w = parse(&format!("{on}{job}"));
        let mut c = RunContext::default();
        c.enter_workflow(&w);
        c.enter_job(&w.jobs.as_ref().unwrap()["j"]);
        assert_eq!(c.permissions_come_from_caller(), want, "{on}");
    }
}

#[test]
fn template_errexits() {
    for (t, want) in [
        ("bash -e {0}", true),
        ("bash -eo pipefail {0}", true),
        ("bash -o errexit {0}", true),
        ("bash --noprofile --norc {0}", false),
        ("bash {0} -e", false),
        ("sh -x {0}", false),
    ] {
        assert_eq!(template_errexit(t), want, "{t}");
    }
}
