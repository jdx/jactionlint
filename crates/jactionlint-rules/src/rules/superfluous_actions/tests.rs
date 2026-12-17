//! The tests of rule_superfluous_actions_runners_test.go, with a few cases of the table.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint_core::Error;
use jactionlint_workflow::ast::Workflow;
use jactionlint_workflow::graph::CallGraph;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;

const CFG: &str = "profile: default\nrules:\n  superfluous-actions: error\n";

fn run(cfg: &str, w: &Workflow) -> Vec<Error> {
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let mut env = RuleEnv::new("ci.yaml", b"", "");
    env.config = Some(cfg.clone());
    let mut rules = (FACTORY.new)(&mut env);
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
        v.add_pass(r.as_mut());
    }
    v.visit(w).unwrap();
    drop(v);
    rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect()
}

/// The findings of the rule, none when the file is not valid YAML (as one case of v2's table is not).
fn lint(cfg: &str, src: &str) -> Vec<Error> {
    let (w, _) = jactionlint_workflow::parse(src);
    w.map(|w| run(cfg, &w)).unwrap_or_default()
}

/// `superfluousFile`: a job on the runner, with one superfluous action.
fn superfluous_file(on: &str, runs_on: &str, extra: &str) -> String {
    format!(
        "{on}jobs:\n  j:\n{extra}    runs-on: {runs_on}\n    steps:\n      - uses: softprops/action-gh-release@v2\n"
    )
}

const CALL_ONLY: &str = "on:\n  workflow_call:\n    inputs:\n      runner:\n        type: string\n";
const CALL_DFLT: &str =
    "on:\n  workflow_call:\n    inputs:\n      runner:\n        type: string\n        default: ubuntu-24.04\n";

/// `callerWorkflow`: calls the reusable workflow main.yml with the value (or without "with:" when it is empty).
fn caller_workflow(with: &str) -> String {
    let mut src = "on: push\njobs:\n  call:\n    uses: ./.github/workflows/main.yml\n".to_string();
    if !with.is_empty() {
        src.push_str(&format!("    with:\n      runner: {with}\n"));
    }
    src
}

/// `lintInProject`: the reusable workflow main.yml linted in a repository with the callers, as the linter does it.
fn lint_in_project(callers: &[(&str, String)], src: &str) -> Vec<Error> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "jactionlint-superfluous-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let wd = root.join(".github/workflows");
    std::fs::create_dir_all(&wd).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(wd.join("main.yml"), src).unwrap();
    for (name, body) in callers {
        std::fs::write(wd.join(name), body).unwrap();
    }
    let g = CallGraph::new(root.to_str().unwrap());
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut w = w.unwrap();
    let rel = ".github/workflows/main.yml";
    w.caller_events = Some(g.caller_events_of(rel));
    w.caller_jobs = g.caller_jobs_of(rel);
    let errs = run(CFG, &w);
    std::fs::remove_dir_all(&root).unwrap();
    errs
}

#[test]
fn runner_expressions() {
    let in_ = |runs_on: &str| superfluous_file("on: push\n", runs_on, "");
    let matrix = |runs_on: &str| {
        superfluous_file("on: push\n", runs_on, "    strategy:\n      matrix:\n        os: [ubuntu-24.04, macos-14]\n")
    };
    for (name, src, want) in [
        // conditions between labels
        ("ternary of two labels", in_("${{ github.event_name == 'push' && 'ubuntu-24.04' || 'macos-14' }}"), 1),
        (
            "ternary with a larger runner",
            in_("${{ github.repository_owner == 'astral-sh' && 'github-ubuntu-24.04-x86_64-4' || 'ubuntu-latest' }}"),
            1,
        ),
        (
            "ternary of an expression with !contains",
            in_(
                "${{ !contains(github.event.pull_request.labels.*.name, 'full') && 'ubuntu-24.04' || 'macos-15-intel' }}",
            ),
            1,
        ),
        ("nested ternary", in_("${{ a && 'x' || b && 'ubuntu-24.04' || 'macos-14' }}"), 1),
        ("ternary with a matrix value", matrix("${{ github.event_name == 'push' && matrix.os || 'ubuntu-24.04' }}"), 1),
        (
            "ternary with a self-hosted label",
            in_("${{ github.event_name == 'push' && 'self-hosted' || 'ubuntu-24.04' }}"),
            0,
        ),
        ("ternary with an unknown else", in_("${{ github.event_name == 'push' && 'ubuntu-24.04' || vars.RUNNER }}"), 0),
        ("ternary with an unknown then", in_("${{ github.event_name == 'push' && vars.RUNNER || 'ubuntu-24.04' }}"), 0),
        ("default for a variable", in_("${{ vars.RUNNER || 'ubuntu-24.04' }}"), 0),
        ("default for an input", in_("${{ inputs.runner || 'ubuntu-24.04' }}"), 0),
        ("a condition only", in_("${{ github.event_name == 'push' }}"), 0),
        ("a variable", in_("${{ vars.RUNNER }}"), 0),
        ("an environment variable", in_("${{ env.RUNNER }}"), 0),
        ("a secret", in_("${{ secrets.RUNNER }}"), 0),
        ("an output of another job", in_("${{ needs.setup.outputs.runner }}"), 0),
        ("a provider label", in_("runs-on=${{ github.run_id }}/runner=2cpu-linux-x64"), 0),
        (
            "a provider label from a variable",
            in_("${{ format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}"),
            0,
        ),
        // fromJSON of a literal
        ("fromJSON of a string", in_("${{ fromJSON('\"ubuntu-24.04\"') }}"), 1),
        ("fromJSON of a list", in_("${{ fromJSON('[\"ubuntu-24.04\", \"x64\"]') }}"), 1),
        (
            "fromJSON of a list in a condition",
            in_("${{ github.event_name == 'push' && fromJSON('[\"ubuntu-24.04\"]') || 'macos-14' }}"),
            1,
        ),
        ("fromJSON of a list with self-hosted", in_("${{ fromJSON('[\"self-hosted\", \"linux\"]') }}"), 0),
        (
            "fromJSON of a list in a condition with self-hosted",
            in_("${{ github.event_name == 'push' && fromJSON('[\"self-hosted\"]') || 'ubuntu-24.04' }}"),
            0,
        ),
        ("fromJSON of an output", in_("${{ fromJSON(needs.setup.outputs.runner) }}"), 0),
        ("fromJSON of text that is not JSON", in_("${{ fromJSON('ubuntu-24.04') }}"), 0),
        ("fromJSON of a list that holds a number", in_("${{ fromJSON('[1]') }}"), 0),
        ("fromJSON of an object", in_("${{ fromJSON('{\"a\": \"b\"}') }}"), 0),
        ("fromJSON of an empty list", in_("${{ fromJSON('[]') }}"), 0),
        ("a literal expression", in_("${{ 'ubuntu-24.04' }}"), 1),
        // the matrix
        ("matrix value", matrix("${{ matrix.os }}"), 1),
        ("matrix value in a list", matrix("[\"${{ matrix.os }}\"]"), 1),
        ("matrix value and a label", matrix("[\"${{ matrix.os }}\", x64]"), 1),
        ("matrix value of a property that is not there", matrix("${{ matrix.other }}"), 0),
        // labels without expressions
        ("hosted", in_("ubuntu-latest"), 1),
        ("self-hosted", in_("[Self-Hosted, linux]"), 0),
    ] {
        assert_eq!(lint(CFG, &src).len(), want, "{name}");
    }
}

/// A case of `TestSuperfluousActionsRunnerInputsOfCallers`: its name, the reusable workflow, its callers and the
/// number of findings.
type Case<'a> = (&'a str, String, Vec<(&'a str, String)>, usize);

#[test]
fn runner_inputs_of_callers() {
    let use_ = "${{ inputs.runner }}";
    let matrix_caller = |os: &str| {
        format!(
            "on: push\njobs:\n  call:\n    strategy:\n      matrix:\n        os: [{os}]\n    uses: ./.github/workflows/main.yml\n    with:\n      runner: ${{{{ matrix.os }}}}\n"
        )
    };
    let cases: Vec<Case> = vec![
        ("a literal", superfluous_file(CALL_ONLY, use_, ""), vec![("a.yml", caller_workflow("ubuntu-24.04"))], 1),
        (
            "two callers, both hosted",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("ubuntu-24.04")), ("b.yml", caller_workflow("macos-14"))],
            1,
        ),
        (
            "a caller that leaves it out and the default",
            superfluous_file(CALL_DFLT, use_, ""),
            vec![("a.yml", caller_workflow(""))],
            1,
        ),
        ("a quoted literal", superfluous_file(CALL_ONLY, use_, ""), vec![("a.yml", caller_workflow("\"ubuntu-24.04\""))], 1),
        (
            "a condition of literals",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("${{ github.event_name == 'push' && 'ubuntu-24.04' || 'macos-14' }}"))],
            1,
        ),
        (
            "a JSON list",
            superfluous_file(CALL_ONLY, "${{ fromJSON(inputs.runner) }}", ""),
            vec![("a.yml", caller_workflow("'[\"ubuntu-24.04\"]'"))],
            1,
        ),
        (
            "text and an input",
            superfluous_file(CALL_ONLY, "${{ inputs.runner }}-latest", ""),
            vec![("a.yml", caller_workflow("ubuntu"))],
            0,
        ),
        (
            "the matrix of the caller",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", matrix_caller("ubuntu-24.04, macos-14"))],
            1,
        ),
        (
            "the matrix of the caller with self-hosted",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", matrix_caller("ubuntu-24.04, self-hosted"))],
            0,
        ),
        ("no caller", superfluous_file(CALL_ONLY, use_, ""), vec![], 0),
        ("no caller and a default", superfluous_file(CALL_DFLT, use_, ""), vec![], 0),
        (
            "a self-hosted caller",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("self-hosted")), ("b.yml", caller_workflow("ubuntu-24.04"))],
            0,
        ),
        (
            "a caller that passes a variable",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("ubuntu-24.04")), ("b.yml", caller_workflow("${{ vars.RUNNER }}"))],
            0,
        ),
        (
            "a caller that passes a secret",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("${{ secrets.RUNNER }}"))],
            0,
        ),
        (
            "a caller that leaves it out and no default",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow(""))],
            0,
        ),
        (
            "a caller that passes its own input",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![("a.yml", caller_workflow("${{ inputs.runner }}"))],
            0,
        ),
        (
            "a caller that is only called",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![(
                "a.yml",
                "on:\n  workflow_call:\n    inputs:\n      runner:\n        type: string\njobs:\n  call:\n    uses: ./.github/workflows/main.yml\n    with:\n      runner: ubuntu-24.04\n".to_string(),
            )],
            0,
        ),
        (
            "also started by a person",
            superfluous_file(
                &format!("{CALL_ONLY}  workflow_dispatch:\n    inputs:\n      runner:\n        type: string\n"),
                use_,
                "",
            ),
            vec![("a.yml", caller_workflow("ubuntu-24.04"))],
            0,
        ),
        (
            "an input that is not declared",
            superfluous_file("on:\n  workflow_call:\n", use_, ""),
            vec![("a.yml", caller_workflow("ubuntu-24.04"))],
            0,
        ),
        (
            "another input",
            superfluous_file(CALL_ONLY, "${{ inputs.other }}", ""),
            vec![("a.yml", caller_workflow("ubuntu-24.04"))],
            0,
        ),
        (
            "a default that is an expression",
            superfluous_file(
                "on:\n  workflow_call:\n    inputs:\n      runner:\n        type: string\n        default: ${{ vars.RUNNER }}\n",
                use_,
                "",
            ),
            vec![("a.yml", caller_workflow(""))],
            0,
        ),
        (
            "a workflow that calls another repository",
            superfluous_file(CALL_ONLY, use_, ""),
            vec![(
                "a.yml",
                "on: push\njobs:\n  call:\n    uses: octo/repo/.github/workflows/main.yml@v1\n    with:\n      runner: ubuntu-24.04\n".to_string(),
            )],
            0,
        ),
    ];
    for (name, src, callers, want) in cases {
        assert_eq!(lint_in_project(&callers, &src).len(), want, "{name}");
    }
}

#[test]
fn runner_expression_message() {
    let src = superfluous_file("on: push\n", "${{ github.event_name == 'push' && 'ubuntu-24.04' || 'macos-14' }}", "");
    let got = lint(CFG, &src);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].to_string(),
        ":6:15: action \"softprops/action-gh-release@v2\" is superfluous: the runner already has the tools to do this. use `gh release create` in a script step [superfluous-actions]"
    );
}

#[test]
fn pedantic_entries() {
    let src = superfluous_file("on: push\n", "ubuntu-latest", "")
        .replace("softprops/action-gh-release", "dtolnay/rust-toolchain");
    assert!(lint(CFG, &src).is_empty());
    assert_eq!(lint("rules:\n  superfluous-actions:\n    level: error\n    pedantic: true\n", &src).len(), 1);
}
