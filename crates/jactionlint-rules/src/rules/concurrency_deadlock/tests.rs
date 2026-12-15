use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use crate::pass::Visitor;

/// Lints the caller with the groups of the called workflow at .github/workflows/build.yml, as the linter gives them
/// from the call graph of the repository.
fn lint_caller(caller: &str, callee: Option<&str>) -> Vec<jactionlint_core::Error> {
    let mut w = jactionlint_workflow::parse(caller).0.unwrap();
    if let Some(callee) = callee {
        let c = jactionlint_workflow::parse(callee).0.unwrap();
        if let Some(g) = groups_of_workflow(&c) {
            w.callee_groups = Some(HashMap::from([(".github/workflows/build.yml".to_string(), Arc::new(g))]));
        }
    }
    let mut r = RuleConcurrencyDeadlock::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w).unwrap();
    r.base.take_errs()
}

#[test]
fn concurrency_deadlock() {
    let caller_with = |conc: &str| format!("on: push\n{conc}jobs:\n  call:\n    uses: ./.github/workflows/build.yml\n");
    let callee_with = |top: &str, job: &str| {
        format!(
            "on: workflow_call\n{top}jobs:\n  build:\n{job}    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
        )
    };
    let group = |g: &str| format!("concurrency:\n  group: {g}\n");
    let job_group = |g: &str| format!("    concurrency:\n      group: {g}\n");
    let tests: Vec<(&str, String, String, &[usize])> = vec![
        (
            "the same group with expressions",
            caller_with(&group("${{ github.workflow }}-${{ github.sha }}")),
            callee_with(&group("${{ github.workflow }}-${{ github.sha }}"), ""),
            &[3],
        ),
        (
            "spaces and case do not matter",
            caller_with(&group("${{github.workflow}}-${{ GitHub.Ref }}")),
            callee_with(&group("${{ github.workflow }}-${{github.ref}}"), ""),
            &[3],
        ),
        ("the same static group", caller_with(&group("ci")), callee_with(&group("CI"), ""), &[3]),
        (
            "the group of a job of the called workflow",
            caller_with(&group("${{ github.workflow }}-${{ github.ref }}")),
            callee_with("", &job_group("${{ github.workflow }}-${{ github.ref }}")),
            &[3],
        ),
        (
            "the pull request",
            caller_with(&group("${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}")),
            callee_with(&group("${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"), ""),
            &[3],
        ),
        ("the bare form", caller_with("concurrency: ci\n"), callee_with("concurrency: ci\n", ""), &[2]),
        (
            "different groups",
            caller_with(&group("${{ github.workflow }}-${{ github.sha }}")),
            callee_with(&group("${{ github.workflow }}-${{ github.ref }}"), ""),
            &[],
        ),
        (
            "the caller has its own part",
            caller_with(&group("${{ github.workflow }}-caller-${{ github.sha }}")),
            callee_with(&group("${{ github.workflow }}-${{ github.sha }}"), ""),
            &[],
        ),
        (
            "the called workflow has no group",
            caller_with(&group("${{ github.workflow }}-${{ github.sha }}")),
            callee_with("", ""),
            &[],
        ),
        ("the caller has no group", caller_with(""), callee_with(&group("${{ github.workflow }}"), ""), &[]),
        (
            "an input is not known",
            caller_with(&group("g-${{ inputs.x }}")),
            callee_with(&group("g-${{ inputs.x }}"), ""),
            &[],
        ),
        (
            "the job of the called workflow is not the job of the caller",
            caller_with(&group("g-${{ github.job }}")),
            callee_with(&group("g-${{ github.job }}"), ""),
            &[],
        ),
        (
            "matrix is not known",
            caller_with(&group("g-${{ matrix.x }}")),
            callee_with("", &job_group("g-${{ matrix.x }}")),
            &[],
        ),
        (
            "a function that is not known",
            caller_with(&group("g-${{ hashFiles('x') }}")),
            callee_with(&group("g-${{ hashFiles('x') }}"), ""),
            &[],
        ),
        (
            "the whole concurrency is an expression",
            caller_with("concurrency: ${{ fromJSON(vars.C) }}\n"),
            callee_with("concurrency: ${{ fromJSON(vars.C) }}\n", ""),
            &[],
        ),
        (
            "a job group of the caller is not compared",
            "on: push\njobs:\n  call:\n    concurrency:\n      group: g\n    uses: ./.github/workflows/build.yml\n"
                .to_string(),
            callee_with(&group("g"), ""),
            &[],
        ),
    ];
    for (what, caller, callee, want) in &tests {
        let got: Vec<usize> = lint_caller(caller, Some(callee)).iter().map(|e| e.line).collect();
        assert_eq!(got, *want, "{what}");
    }
}

#[test]
fn needs_project() {
    let src = "on: push\nconcurrency:\n  group: ci\njobs:\n  call:\n    uses: ./.github/workflows/build.yml\n";
    assert!(lint_caller(src, None).is_empty());
}

#[test]
fn message() {
    let errs = lint_caller(
        "on: push\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.sha }}\njobs:\n  call:\n    uses: ./.github/workflows/build.yml\n",
        Some(
            "on: workflow_call\njobs:\n  build:\n    concurrency:\n      group: ${{ github.workflow }}-${{ github.sha }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        ),
    );
    assert!(errs.len() == 1 && errs[0].line == 3 && errs[0].column == 10, "{errs:?}");
    for want in ["job \"build\"", ".github/workflows/build.yml (line 5)", "job \"call\"", "deadlock"] {
        assert!(errs[0].message.contains(want), "{want}: {}", errs[0].message);
    }
}
