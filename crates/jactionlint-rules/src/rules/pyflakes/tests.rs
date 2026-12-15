//! The tests of rule_pyflakes_test.go, and of the rule with pyflakes and ruff when they are installed.

use jactionlint_workflow::ast::{Defaults, DefaultsRun};

use super::*;
use crate::external::{ConcurrentProcess, ExternalTools, look_path};
use crate::pass::Visitor;
use crate::rule::RuleEnv;

fn s(v: &str) -> Str {
    Str { value: v.to_string(), ..Default::default() }
}

fn defaults(shell: &str) -> Option<Defaults> {
    (!shell.is_empty()).then(|| Defaults {
        run: Some(DefaultsRun {
            shell: Some(s(shell)),
            working_directory: None,
            expression: None,
            pos: Pos::default(),
        }),
        pos: Pos::default(),
    })
}

#[test]
fn detect_python_shell() {
    // what, is python, workflow, job, step
    let tests = [
        ("no default shell", false, "", "", ""),
        ("workflow default", true, "python", "", ""),
        ("job default", true, "", "python", ""),
        ("step shell", true, "", "", "python"),
        ("custom shell", true, "python {0}", "", ""),
        ("other shell", false, "pwsh", "", ""),
        ("other custom shell", false, "bash -e {0}", "", ""),
    ];
    for (what, want, workflow, job, step) in tests {
        let mut r = RulePyflakes::new(None, Arc::default());
        r.visit_workflow_pre(&Workflow { defaults: defaults(workflow), ..Default::default() }).unwrap();
        r.visit_job_pre(&Job { defaults: defaults(job), ..Default::default() }).unwrap();
        let e =
            ExecRun { shell: (!step.is_empty()).then(|| s(step)), run: None, working_directory: None, run_pos: None };
        assert_eq!(r.is_python_shell(&e), want, "{what}");
    }
}

fn parse_all(input: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = input.as_bytes();
    while !rest.is_empty() {
        rest = parse_next_error(rest, Pos::new(1, 2), &mut found)
            .unwrap_or_else(|e| panic!("parse error {e:?} while reading input {input:?}"));
    }
    found.iter().map(|e| e.to_string()).collect()
}

#[test]
fn parse_pyflakes_output() {
    let one = ":1:2: pyflakes reported issue in this script: 1:7: undefined name 'foo' [pyflakes]";
    let tests: &[(&str, &str, &[&str])] = &[
        ("no error", "", &[]),
        ("ignore unrelated lines", "this line\nshould be\nignored\n", &[]),
        ("single error", "<stdin>:1:7: undefined name 'foo'\n", &[one]),
        (
            "multiple errors",
            "<stdin>:1:7: undefined name 'foo'\n<stdin>:1:7: undefined name 'foo'\n<stdin>:1:7: undefined name 'foo'\n",
            &[one, one, one],
        ),
        (
            "syntax error",
            "<stdin>:1:7: unexpected EOF while parsing\nprint(\n      ^\n",
            &[":1:2: pyflakes reported issue in this script: 1:7: unexpected EOF while parsing [pyflakes]"],
        ),
        (
            "ignore unrelated lines between multiple errors",
            "this line should be ignored\nthis line should be ignored\n<stdin>:1:7: undefined name 'foo'\nthis line should be ignored\nthis line should be ignored\n<stdin>:1:7: undefined name 'foo'\nthis line should be ignored\nthis line should be ignored\n",
            &[one, one],
        ),
        ("CRLF", "<stdin>:1:7: undefined name 'foo'\r\n<stdin>:1:7: undefined name 'foo'\r\n", &[one, one]),
    ];
    for (what, input, want) in tests {
        let have = parse_all(input);
        assert_eq!(have.len(), want.len(), "{what}: {have:?}");
        for (h, w) in have.iter().zip(want.iter()) {
            assert!(h.contains(w), "{what}: {h:?} does not contain {w:?}");
        }
    }
}

#[test]
fn parse_pyflakes_output_error() {
    let mut found = Vec::new();
    let err = parse_next_error(b"<stdin>:1:7: undefined name 'foo'", Pos::default(), &mut found).unwrap_err();
    assert!(err.contains(r"error message from pyflakes does not end with \n nor \r\n"), "{err}");
}

/// Lints the workflow with the rule, the commands of pyflakes and ruff, and returns the findings and the tracking.
fn lint_with(pyflakes: &str, ruff: &str, src: &str) -> Result<(Vec<Error>, Arc<ExternalTools>), String> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut env = RuleEnv::new("test.yaml", src.as_bytes(), ".");
    env.external.pyflakes = pyflakes.to_string();
    env.external.ruff = ruff.to_string();
    env.external.proc = Arc::new(ConcurrentProcess::new(4));
    let tools = env.external.tools.clone();
    let mut rules = (FACTORY.new)(&mut env);
    let mut observers = std::mem::take(&mut env.observers);
    let mut v = Visitor::new();
    for r in &mut rules {
        v.add_pass(r.as_mut());
    }
    for o in &mut observers {
        v.add_pass(o.as_mut());
    }
    v.visit(&w.unwrap())?;
    drop(v);
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by(jactionlint_core::error::compare);
    Ok((out, tools))
}

const WORKFLOW: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: python\n    steps:\n      - run: |\n          import os\n          print(foo)\n      - run: print(${{ github.sha }})\n      - run: echo $X\n        shell: bash\n";

#[test]
fn without_pyflakes_the_scripts_are_counted() {
    let (errs, tools) = lint_with("", "", WORKFLOW).unwrap();
    assert!(errs.is_empty());
    let s = tools.pyflakes.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.skipped_scripts), ("disabled", 2));
    let (_, tools) = lint_with("pyflakes-does-not-exist", "", WORKFLOW).unwrap();
    let s = tools.pyflakes.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.skipped_scripts), ("not found", 2));
}

#[test]
fn with_pyflakes() {
    let Ok(p) = look_path("pyflakes") else {
        eprintln!("skipped because \"pyflakes\" command does not exist in system");
        return;
    };
    let (errs, tools) = lint_with(&p, "", WORKFLOW).unwrap();
    let msgs: Vec<String> = errs.iter().map(|e| e.to_string()).collect();
    assert_eq!(
        msgs,
        [
            ":9:9: pyflakes reported issue in this script: 1:1: 'os' imported but unused [pyflakes]",
            ":9:9: pyflakes reported issue in this script: 2:7: undefined name 'foo' [pyflakes]",
            // The expression is replaced with underscores, as in v2
            ":12:9: pyflakes reported issue in this script: 1:7: undefined name '_________________' [pyflakes]",
        ]
    );
    assert_eq!(tools.pyflakes.snapshot().unwrap().scripts, 2);
}

/// `TestRuffReal`: the real ruff, when there is one that runs.
#[test]
fn with_ruff() {
    let name = std::env::var("JACTIONLINT_TEST_RUFF").unwrap_or_else(|_| "ruff".to_string());
    let Ok(ruff) = look_path(&name) else {
        eprintln!("ruff is not installed");
        return;
    };
    if !std::process::Command::new(&ruff).arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("ruff does not run");
        return;
    }
    let (errs, tools) = lint_with("", &ruff, WORKFLOW).unwrap();
    let msgs: Vec<String> = errs.iter().map(|e| e.message.clone()).collect();
    assert!(msgs.iter().any(|m| m.contains("F821 Undefined name `foo`")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("F401 `os` imported but unused")), "{msgs:?}");
    let s = tools.pyflakes.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.command.as_str(), s.scripts), ("ran", "", 2));
}
