//! The tests of rule_shellcheck_test.go, and of the rule with shellcheck when it is installed.

use jactionlint_workflow::ast::{Defaults, DefaultsRun, Runner};

use super::*;
use crate::external::{ConcurrentProcess, ExternalTools, look_path};
use crate::pass::Visitor;
use crate::rule::RuleEnv;

#[test]
fn sanitize_expressions_in_script_cases() {
    let cases = [
        ("", ""),
        ("foo", "foo"),
        ("${{}}", "_____"),
        ("${{ matrix.foo }}", "_________________"),
        ("aaa ${{ matrix.foo }} bbb", "aaa _________________ bbb"),
        ("${{}}${{}}", "__________"),
        ("p${{a}}q${{b}}r", "p______q______r"),
        ("${{", "${{"),
        ("}}", "}}"),
        ("aaa${{foo", "aaa${{foo"),
        ("a${{b}}${{c", "a______${{c"),
        ("a${{b}}c}}d", "a______c}}d"),
        ("a}}b${{c}}d", "a}}b______d"),
    ];
    for (input, want) in cases {
        assert_eq!(sanitize_expressions_in_script(input), want, "{input:?}");
    }
}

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

/// Regression of #409.
#[test]
fn detect_shell() {
    // what, want, workflow, job, step, runner
    let tests = [
        ("no default shell", "bash", "", "", "", ""),
        ("workflow default", "pwsh", "pwsh", "", "", ""),
        ("job default", "pwsh", "", "pwsh", "", ""),
        ("step config", "pwsh", "", "", "pwsh", ""),
        ("job default is more prioritized than workflow", "pwsh", "bash", "pwsh", "", ""),
        ("step config is more prioritized than job", "pwsh", "sh", "bash", "pwsh", ""),
        ("default shell detected from runner", "pwsh", "", "", "", "windows-latest"),
        ("workflow default is more prioritized than runner", "bash", "bash", "", "", "windows-latest"),
        ("job default is more prioritized than runner", "bash", "", "bash", "", "windows-latest"),
        ("step config is more prioritized than runner", "bash", "", "", "bash", "windows-latest"),
        ("no shell is detected from Ubuntu runner", "bash", "", "", "", "ubuntu-latest"),
        ("custom bash", "bash -e {0}", "bash -e {0}", "", "", ""),
        ("custom sh", "sh -e {0}", "sh -e {0}", "", "", ""),
    ];
    for (what, want, workflow, job, step, runner) in tests {
        let mut r = RuleShellcheck::new(None, Arc::default());
        let w = Workflow { defaults: defaults(workflow), ..Default::default() };
        r.visit_workflow_pre(&w).unwrap();
        let mut j = Job { defaults: defaults(job), ..Default::default() };
        if !runner.is_empty() {
            j.runs_on = Some(Runner { labels: Some(vec![s(runner)]), labels_expr: None, group: None });
        }
        r.visit_job_pre(&j).unwrap();
        let e =
            ExecRun { shell: (!step.is_empty()).then(|| s(step)), run: None, working_directory: None, run_pos: None };
        assert_eq!(r.shell_name(&e), want, "{what}");
    }
}

#[test]
fn has_multiline_expression_cases() {
    let tests = [
        ("", false),
        ("echo hello", false),
        ("echo ${{ github.sha }}", false),
        ("echo ${{ github.sha", false),
        ("echo ${{\n github.sha }}", true),
        ("echo ${{ a }}\necho ${{ b }}", false),
        ("echo ${{ a }}\necho ${{ b\n}}", true),
        ("${{ a }}\n${{ b }}\n", false),
    ];
    for (src, want) in tests {
        assert_eq!(has_multiline_expression(src), want, "{src:?}");
    }
}

#[test]
fn arguments() {
    let mut r = RuleShellcheck::new(None, Arc::default());
    assert_eq!(
        r.shellcheck_args("bash").join(" "),
        "--norc -f json -x --shell bash -e SC1091,SC2194,SC2050,SC2153,SC2154,SC2157,SC2043 -"
    );
    r.rcfile = "/repo/.shellcheckrc".to_string();
    r.extra_args = vec!["--severity=warning".to_string(), "--enable=all".to_string()];
    r.reenable = vec!["SC2154".to_string(), "SC1091".to_string()];
    assert_eq!(
        r.shellcheck_args("sh").join(" "),
        "--rcfile=/repo/.shellcheckrc -f json -x --shell sh -e SC2194,SC2050,SC2153,SC2157,SC2043 --severity=warning --enable=all -"
    );
    r.reenable = SHELLCHECK_DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        r.shellcheck_args("sh").join(" "),
        "--rcfile=/repo/.shellcheckrc -f json -x --shell sh --severity=warning --enable=all -"
    );
}

#[test]
fn offsets_of_shellcheck_columns() {
    // A tab moves to the next multiple of 8, plus one
    assert_eq!(shellcheck_offset("a\n\tb", 2, 9), Some(3));
    assert_eq!(shellcheck_offset("a\n\tb", 2, 1), Some(2));
    assert_eq!(shellcheck_offset("é b", 1, 3), Some(3));
    assert_eq!(shellcheck_offset("a", 3, 1), None);
}

/// Lints the workflow with the rule and the command of shellcheck, and returns the findings and the tracking.
pub(crate) fn lint_with(shellcheck: &str, src: &str) -> (Vec<Error>, Arc<ExternalTools>) {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let w = w.unwrap();
    let mut env = RuleEnv::new("test.yaml", src.as_bytes(), ".");
    env.external.shellcheck = shellcheck.to_string();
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
    v.visit(&w).unwrap();
    drop(v);
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by(jactionlint_core::error::compare);
    (out, tools)
}

const WORKFLOW: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo hello\n          cat $FILE\n      - run: echo $X\n        shell: pwsh\n      - run: echo ${{ github.sha }}\n";

#[test]
fn without_shellcheck_the_scripts_are_counted() {
    let (errs, tools) = lint_with("", WORKFLOW);
    assert!(errs.is_empty());
    let s = tools.shellcheck.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.scripts, s.skipped_scripts), ("disabled", 0, 2));
    let (_, tools) = lint_with("/nonexistent/dir/shellcheck", WORKFLOW);
    let s = tools.shellcheck.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.scripts, s.skipped_scripts), ("not found", 0, 2));
}

#[test]
fn with_shellcheck() {
    let Ok(sc) = look_path("shellcheck") else {
        eprintln!("skipped because \"shellcheck\" command does not exist in system");
        return;
    };
    let (errs, tools) = lint_with(&sc, WORKFLOW);
    let msgs: Vec<String> =
        errs.iter().map(|e| format!("{}:{}-{}:{} {}", e.line, e.column, e.end_line, e.end_column, e.message)).collect();
    assert_eq!(
        msgs,
        [
            "8:15-8:20 shellcheck reported issue in this script: SC2086:info:2:5: Double quote to prevent globbing and word splitting"
        ],
    );
    let s = tools.shellcheck.snapshot().unwrap();
    assert_eq!((s.status.as_str(), s.scripts, s.skipped_scripts), ("ran", 2, 0));
}

#[cfg(unix)]
#[test]
fn a_failing_shellcheck_is_a_fatal_error() {
    let Ok(f) = look_path("false") else { return };
    let (w, _) = jactionlint_workflow::parse(WORKFLOW);
    let mut env = RuleEnv::new("test.yaml", WORKFLOW.as_bytes(), ".");
    env.external.shellcheck = f.clone();
    let mut rules = (FACTORY.new)(&mut env);
    let mut v = Visitor::new();
    for r in &mut rules {
        v.add_pass(r.as_mut());
    }
    let err = v.visit(&w.unwrap()).unwrap_err();
    assert!(err.starts_with(&format!("`{f} --norc -f json -x --shell bash -e ")), "{err}");
    assert!(err.contains("did not run successfully while checking script at line "), "{err}");
    assert!(err.ends_with("exited with status 1 but stdout was empty. stderr: \"\""), "{err}");
}
