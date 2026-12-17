//! The Go unit tests of the expression family which lint whole files with the linter: the payloads of `github.event`
//! (event_payload_test.go), the inputs of an action (action_file_test.go), the falsy ternaries and the composite
//! conditions (rule_opt_in_test.go), the expressions of obfuscation (rule_obfuscation_test.go) and the template
//! injections which need the expression rule (template_injection_r3_test.go, template_injection_callers_test.go), and
//! the fixes of template injection (template_injection_test.go, whole_value_expressions_test.go).

mod common;

use common::{temp_dir, with_fixture_rules, with_test_profile, without_missing_timeout};
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use jactionlint_core::NoFixCode;
use jactionlint_fix::{FixMode, apply_fixes};

fn parse(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}"))
}

fn lint_path(cfg: Config, path: &str, src: &str) -> Vec<Error> {
    let opts = LinterOptions { config: Some(cfg), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    l.lint(path, src.as_bytes(), None).unwrap()
}

/// `lintWithConfig`: test.yaml with the configuration (the default one for `None`).
fn lint_with_config(cfg: Option<&str>, src: &str) -> Vec<Error> {
    let c = cfg.map(parse).unwrap_or_default();
    lint_path(with_test_profile(without_missing_timeout(c)), "test.yaml", src)
}

/// `lintActionSource`.
fn lint_action_source(src: &str) -> Vec<Error> {
    lint_path(with_fixture_rules(Config::default()), ".github/actions/x/action.yml", src)
}

/// `ruleSwitch`.
fn rule_switch(id: &str, enabled: bool) -> String {
    format!("rules:\n  {id}: {}\n", if enabled { "error" } else { "off" })
}

fn with_id(errs: &[Error], id: &str) -> Vec<String> {
    errs.iter().filter(|e| e.id == id).map(|e| e.message.clone()).collect()
}

/// `eventPayloadFindings`: the findings about a property of `github.event` of a workflow with the `on:` and one step
/// which reads the expression.
fn event_payload_findings(on: &str, expr: &str, cfg: &str) -> Vec<String> {
    let src = format!(
        "on: {on}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"${{{{ {expr} }}}}\"\n"
    );
    with_id(&lint_with_config((!cfg.is_empty()).then_some(cfg), &src), "undefined-property")
}

const STRICT: &str = "rules:\n  undefined-property:\n    strict-event-payloads: true\n";

#[test]
fn event_payload_typos() {
    // A property which no webhook event has is reported in every mode, where it is.
    let tests = [
        (
            "workflow_run",
            "github.event.worflow_run.head_commit.message",
            r#"property "worflow_run" is not defined in github.event: no webhook event has it in its payload. did you mean "workflow_run"?"#,
        ),
        (
            "pull_request",
            "github.event.pull_request.titel",
            r#"property "titel" is not defined in github.event.pull_request: no webhook event has it in its payload. did you mean "title"?"#,
        ),
        (
            "pull_request",
            "github.event.pull_request.head.rfe",
            r#"property "rfe" is not defined in github.event.pull_request.head: "#,
        ),
        (
            "push",
            "github.event.head_commit.mesage",
            r#"property "mesage" is not defined in github.event.head_commit: "#,
        ),
        ("push", "github.event.commits[0].mesage", r#"property "mesage" is not defined in github.event.commits[]: "#),
        ("push", "github.event.commits.*.mesage", r#"property "mesage" is not defined in github.event.commits.*: "#),
        (
            "push",
            "join(github.event.commits.*.author.nmae)",
            r#"property "nmae" is not defined in github.event.commits.*.author: "#,
        ),
        ("push", "github.event.push.ref", r#"property "push" is not defined in github.event: "#),
        ("push", "github['event']['pull_reqeust']", r#"property "pull_reqeust" is not defined in github.event: "#),
        ("issues", "github.event.issue['titel']", r#"property "titel" is not defined in github.event.issue: "#),
        (
            "[push, pull_request]",
            "github.event.repository.defalut_branch",
            r#"property "defalut_branch" is not defined in github.event.repository: "#,
        ),
        (
            "release",
            "github.event.release.assets[0].browser_download_ulr",
            r#"property "browser_download_ulr" is not defined in github.event.release.assets[]: "#,
        ),
    ];
    for (on, expr, want) in tests {
        for cfg in ["", STRICT] {
            let got = event_payload_findings(on, expr, cfg);
            assert_eq!(got.len(), 1, "{on}/{expr}/{}: {got:?}", !cfg.is_empty());
            // In the strict mode the message says which events the workflow has instead
            let want = if cfg.is_empty() { want } else { want.split(':').next().unwrap() };
            assert!(got[0].contains(want), "{on}/{expr}: want {want:?} in {:?}", got[0]);
        }
    }
}

#[test]
fn event_payload_strict_reports_properties_of_other_events() {
    // A property of the payload of another event is a read which evaluates to null: it is reported only in the strict
    // mode, so that a defensive read (`github.event.pull_request.number || github.ref`) is not.
    let tests = [
        (
            "push",
            "github.event.pull_request.number",
            r#"property "pull_request" is not defined in github.event, the payload of the event "push""#,
        ),
        (
            "push",
            "github.event.action",
            r#"property "action" is not defined in github.event, the payload of the event "push""#,
        ),
        (
            "issues",
            "github.event.number",
            r#"property "number" is not defined in github.event, the payload of the event "issues""#,
        ),
        (
            "pull_request",
            "github.event.issue.title",
            r#"property "issue" is not defined in github.event, the payload of the event "pull_request""#,
        ),
        (
            "[issue_comment, issues]",
            "github.event.pull_request.number",
            r#"the payload of the events "issue_comment", "issues""#,
        ),
        (
            "issue_comment",
            "github.event.issue.pull_request.head.ref",
            r#"property "head" is not defined in github.event.issue.pull_request, the payload of the event "issue_comment""#,
        ),
        (
            "pull_request_target",
            "github.event.inputs.x",
            r#"property "inputs" is not defined in github.event, the payload of the event "pull_request_target""#,
        ),
    ];
    for (on, expr, want) in tests {
        let got = event_payload_findings(on, expr, "");
        // issue.pull_request.head is in no payload, so it is a typo of every mode
        assert!(
            got.is_empty() || expr.contains("issue.pull_request.head"),
            "{on}/{expr}: the default mode reports {got:?}"
        );
        let got = event_payload_findings(on, expr, STRICT);
        assert!(got.len() == 1 && got[0].contains(want), "{on}/{expr}: want one finding with {want:?} but got {got:?}");
    }
}

#[test]
fn event_payload_pedantic_profile_is_strict() {
    let cfg = "profile: pedantic\n";
    assert_eq!(event_payload_findings("push", "github.event.pull_request.number", cfg).len(), 1);
    let off = format!("{cfg}rules:\n  undefined-property:\n    strict-event-payloads: false\n");
    assert!(event_payload_findings("push", "github.event.pull_request.number", &off).is_empty());
    assert_eq!(event_payload_findings("push", "github.event.pull_reqest.number", &off).len(), 1);
    // The rule turned off reports nothing
    let off_rule = "rules:\n  undefined-property: off\n";
    assert!(event_payload_findings("push", "github.event.pull_reqest.number", off_rule).is_empty());
}

/// The properties of the payload which belong to dispatches and schedules are in no webhook, and a read of them in a
/// workflow of other events is reported in the strict mode only.
#[test]
fn event_payload_not_reported_by_default() {
    for expr in ["github.event.inputs.x", "github.event.client_payload.x.y", "github.event.schedule"] {
        assert!(event_payload_findings("pull_request", expr, "").is_empty(), "{expr}");
        assert_eq!(event_payload_findings("pull_request", expr, STRICT).len(), 1, "{expr} in the strict mode");
    }
}

#[test]
fn event_payload_not_reported() {
    let tests = [
        // The properties of the payloads
        ("pull_request", "github.event.pull_request.title"),
        ("pull_request", "github.event.pull_request.head.ref"),
        ("pull_request", "github.event.pull_request.head.repo.fork"),
        ("pull_request", "github.event.pull_request.labels.*.name"),
        ("pull_request", "contains(github.event.pull_request.labels.*.name, 'x')"),
        ("pull_request", "github.event.pull_request.requested_reviewers[0].login"),
        ("pull_request", "github.event.number"),
        ("pull_request_target", "github.event.pull_request.merged"),
        ("push", "github.event.head_commit.message"),
        ("push", "github.event.commits[0].author.name"),
        ("push", "join(github.event.commits.*.id)"),
        ("push", "github.event.repository.default_branch"),
        ("workflow_run", "github.event.workflow_run.head_branch"),
        ("workflow_run", "github.event.workflow_run.pull_requests[0].number"),
        ("issue_comment", "github.event.issue.pull_request.url"),
        ("issue_comment", "github.event.comment.body"),
        ("issues", "github.event.issue.type"),
        ("release", "github.event.release.assets[0].name"),
        ("release", "github.event.release.tag_name"),
        ("[push, pull_request]", "github.event.pull_request.title"),
        // Names are not case sensitive
        ("pull_request", "github.event.Pull_Request.TITLE"),
        ("pull_request", "github['event']['PULL_REQUEST']['Title']"),
        // What is arbitrary or an account is not looked into
        ("push", "github.event.sender.anything"),
        ("push", "github.event.pusher.anything"),
        ("pull_request", "github.event.pull_request.user.anything"),
        ("pull_request", "github.event.organization.anything"),
        ("pull_request", "github.event.pull_request.head.repo.anything"),
        ("pull_request", "github.event.changes.title.from"),
        // The payload is not known
        ("workflow_dispatch", "github.event.worflow_run"),
        ("[push, workflow_dispatch]", "github.event.worflow_run"),
        ("repository_dispatch", "github.event.worflow_run"),
        ("schedule:\n    - cron: '0 0 * * *'", "github.event.worflow_run"),
        ("{push: {}, schedule: [{cron: '0 0 * * *'}]}", "github.event.worflow_run"),
        ("workflow_call", "github.event.worflow_run"),
        ("[push, workflow_call]", "github.event.worflow_run"),
        ("project_card", "github.event.worflow_run"),
        ("[push, project_card]", "github.event.worflow_run"),
    ];
    for (on, expr) in tests {
        for cfg in ["", STRICT] {
            let got = event_payload_findings(on, expr, cfg);
            assert!(got.is_empty(), "{on}/{expr}/{}: want no finding but got {got:?}", !cfg.is_empty());
        }
    }
}

/// The type of github.event stays an untyped object: the payload only decides about the names of properties.
#[test]
fn event_payload_keeps_types_of_expressions() {
    for expr in [
        "github.event.pull_request",
        "github.event.pull_request.labels",
        "github.event.commits",
        "github.event.pull_request.number == 'x'",
        "github.event.pull_request == ''",
        "github.event.issue.pull_request != null",
        "startsWith(github.event.pull_request.title, 'x')",
    ] {
        let src = format!(
            "on: [pull_request, push, issues]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"${{{{ {expr} }}}}\"\n"
        );
        let got = with_id(&lint_with_config(Some(STRICT), &src), "expression-type");
        assert!(got.is_empty(), "{expr}: {got:?}");
    }
}

#[test]
fn event_payload_where_the_expression_is() {
    let src = r#"on: push
run-name: ${{ github.event.pushh.ref }}
concurrency:
  group: ${{ github.event.pul.number }}
env:
  A: ${{ github.event.pull_reqest.number }}
jobs:
  j:
    if: github.event.issue_comment
    runs-on: ubuntu-latest
    env:
      B: ${{ github.event.headcommit.id }}
    steps:
      - name: ${{ github.event.sendr.login }}
        if: ${{ github.event.bse_ref }}
        with-nothing: x
        run: echo ok
"#;
    assert_eq!(with_id(&lint_with_config(None, src), "undefined-property").len(), 7);
}

#[test]
fn event_payload_composite() {
    // A composite action is called by any workflow
    let src = "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - run: echo ${{ github.event.worflow_run.head_commit.message }}\n      shell: bash\n";
    let got = with_id(&lint_action_source(src), "undefined-property");
    assert!(got.is_empty(), "a composite action is loose: {got:?}");
}

/// The default of an input is evaluated before the inputs exist.
#[test]
fn action_input_default_cannot_read_inputs() {
    let src = "name: x\ndescription: x\ninputs:\n  a:\n    description: a\n    default: ${{ inputs.b }}\n  b:\n    description: b\nruns:\n  using: node20\n  main: index.js\n";
    // The runner evaluates a default with the contexts github, strategy, matrix, job and runner only
    let errs = lint_action_source(src);
    assert!(
        errs.iter().any(|e| e.message.contains(r#"context "inputs" is not allowed here"#)),
        "inputs.b in a default must be an error: {errs:?}"
    );
}

/// Only a composite action is told that secrets are not passed to it.
#[test]
fn secrets_message_is_for_composite_actions_only() {
    let src = "name: x\ndescription: x\ninputs:\n  a:\n    description: a\n    default: ${{ secrets.T }}\nruns:\n  using: node20\n  main: index.js\n";
    for e in lint_action_source(src) {
        assert!(!e.message.contains("composite action"), "not a composite action: {e:?}");
    }
}

/// The runner passes needs and vars to a step of a composite action only when its if: has no ${{ }} (#373). The
/// count of require-expression-wrapping of the Go test waits for that rule.
#[test]
fn composite_if_without_expression_can_read_needs_and_vars() {
    for cond in [
        "vars.NAME != ''",
        "needs.build.result == 'success'",
        "success() && VARS.NAME",
        "github.ref == 'refs/heads/main'",
        "env.FLAG == 'true'",
    ] {
        let src = format!(
            "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n      if: {cond}\n"
        );
        let cfg = without_missing_timeout(parse(&rule_switch("require-expression-wrapping", true)));
        for e in lint_path(cfg, ".github/actions/x/action.yml", &src) {
            assert_ne!(e.kind, "expression", "{cond}: a bare if: of a composite step can read needs and vars: {e:?}");
        }
    }
}

#[test]
fn check_falsy_ternary() {
    let tests = [
        ("github.ref == 'x' && '' || 'staging-'", 1),
        ("github.ref == 'x' && 0 || 1", 1),
        ("github.ref == 'x' && 0.0 || 1", 1),
        ("github.ref == 'x' && false || 'y'", 1),
        ("github.ref == 'x' && null || 'y'", 1),
        ("a.b && c.d && '' || 'y'", 1),
        ("(github.ref == 'x' && '') || 'y'", 1),
        ("github.ref == 'x' && 'a' || 'b'", 0),
        ("github.ref == 'x' && 1 || 2", 0),
        ("github.ref == 'x' && true || false", 0),
        ("github.ref == 'x' && github.sha || 'b'", 0), // not a literal; could be falsy but undecidable
        ("github.ref == 'x' && '' ", 0),               // no ||
        ("github.ref == 'x' || ''", 0),
        ("github.ref == 'x' && (false || 'y')", 0),
    ];
    for (expr, want) in tests {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{{{ {expr} }}}}\n"
        );
        for enabled in [false, true] {
            let errs = lint_with_config(Some(&rule_switch("unsound-ternary", enabled)), &src);
            let got = errs.iter().filter(|e| e.message.contains("always falsy")).count();
            assert_eq!(got, if enabled { want } else { 0 }, "{expr} enabled={enabled}: {errs:?}");
        }
    }
}

fn falsy_ternary_positions(src: &str) -> Vec<(usize, usize)> {
    let errs = lint_with_config(Some(&rule_switch("unsound-ternary", true)), src);
    errs.iter().filter(|e| e.id == "unsound-ternary").map(|e| (e.line, e.column)).collect()
}

#[test]
fn check_falsy_ternary_position() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ github.ref == 'x' && '' || 'y' }}\n";
    assert_eq!(falsy_ternary_positions(src), [(6, 44)]);
    // The column of a token on a later line of a literal block must account for the stripped indentation.
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo ${{\n            github.ref == 'x' && '' || 'y'\n          }}\n";
    assert_eq!(falsy_ternary_positions(src), [(8, 34)]);
}

#[test]
fn obfuscation_of_expressions() {
    let cfg = "rules:\n  obfuscation: warn\n";
    let tests = [
        ("format('{0}', 'a')", 1),
        ("'literal'", 1),
        // the only way to write the characters that start an expression
        ("'${{'", 0),
        ("'${{ github.sha }}'", 0),
        ("format('{0}{1}', '$', '{{ github.sha }}')", 0),
        ("format('${{{{ {0} }}}}', 'github.sha')", 0),
        ("'x' && '${{'", 0),
        ("toJSON('${{ a }}')", 0),
        ("'$'", 0),
        ("'${'", 0),
        // the value of a constant decides, not the strings that are written in it
        ("true && '$'", 0),
        ("true && '${'", 0),
        ("'x' && '$'", 0),
        ("'' || '$'", 0),
        ("1 == 1 && '$'", 0),
        ("format('{0}{1}', format('{0}', '$'), '{{ a }}')", 0),
        ("format('{0}', true && '$')", 0),
        ("true && format('{0}{1}', '$', '{')", 0),
        ("join(fromJSON('[\"$\"]'))", 0),
        ("'$' && 'x'", 1),
        ("false && '${{'", 1),
        ("'a' || '$'", 1),
        ("1 == 1 && 'x'", 1),
        ("'$x'", 1),
        ("'{{'", 1),
        ("format('{0}', '$a')", 1),
        // a constant part is replaced by a literal inside the expression, where the characters are harmless
        ("github.x || toJSON('${{')", 1),
        ("1 == 1", 1),
        ("fromJSON(toJSON('[1]'))", 1),
        ("fromJSON(toJSON(github.event))", 0),
        ("vars[github.job]", 1),
        ("vars[format('X_{0}', github.job)]", 1),
        ("github['sha']", 0),
        ("github.event.commits[0]", 0),
        ("format('{0}', github.sha)", 0),
        ("github.sha", 0),
        // a constant part of an expression that is not constant as a whole
        ("fromJSON(format('{{\"group\":{0},\"labels\":{1}}}', toJSON(vars.GROUP), toJSON('ubuntu-24.04')))", 1),
        ("github.x || 'true' && 'false'", 1),
        ("github.ref == 'refs/heads/main' && startsWith('release/1', 'release/')", 1),
        ("vars.A || !true", 1),
        ("toJSON('a') == toJSON('b') && github.x", 1),
        ("fromJSON(toJSON('[1]')) && github.x", 1),
        ("github.ref == 'refs/heads/main' && 'a' || 'b'", 0),
        ("github.x || 'fallback'", 0),
        ("fromJSON('[\"a\",\"b\"]')", 0),
        ("fromJSON(vars.MATRIX || '[\"a\"]')", 0),
        ("toJSON(github.event)", 0),
        ("contains(github.ref, 'x') || contains(fromJSON('[\"a\"]'), 'a')", 0),
    ];
    for (expr, want) in tests {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    env:\n      X: ${{{{ {expr} }}}}\n    steps:\n      - run: echo\n"
        );
        let got = with_id(&lint_with_config(Some(cfg), &src), "obfuscation");
        assert_eq!(got.len(), want, "{expr}: {got:?}");
    }
}

/// The constant conditions of if: belong to constant-condition.
#[test]
fn obfuscation_leaves_constant_if_to_constant_condition() {
    let cfg = "rules:\n  obfuscation: warn\n";
    for cond in ["format('{0}', 'a')", "${{ format('{0}', 'a') }}"] {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: {cond}\n"
        );
        let got = with_id(&lint_with_config(Some(cfg), &src), "obfuscation");
        assert!(got.is_empty(), "{cond}: {got:?}");
    }
    // a constant part of a condition that is not constant as a whole is not reported by constant-condition
    for (cond, want) in [
        ("'shadow' == 'execute' && github.event_name == 'push'", 1),
        ("${{ 'shadow' == 'execute' && github.event_name != 'x' }}", 1),
        ("github.event_name == 'push' || 'a' == 'b'", 1),
        ("github.event_name == 'push' && !cancelled()", 0),
        ("github.ref_name == 'main'", 0),
    ] {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: \"{cond}\"\n"
        );
        let got = with_id(&lint_with_config(Some(cfg), &src), "obfuscation");
        assert_eq!(got.len(), want, "{cond}: {got:?}");
    }
}

/// `lintTemplateInjection`.
fn lint_template_injection(path: &str, src: &str) -> Vec<String> {
    let cfg = parse("profile: correctness\nrules:\n  template-injection: error\n  local-action-checkout: off\n");
    with_id(&lint_path(cfg, path, src), "template-injection")
}

/// In a composite action every input is text: the whole object is reported like inputs.title is.
#[test]
fn template_injection_reports_the_inputs_object_of_an_action() {
    let action = "name: x\ndescription: d\ninputs:\n  title:\n    description: t\nruns:\n  using: composite\n  steps:\n    - run: echo \"${{ inputs }}\"\n      shell: bash\n";
    assert_eq!(lint_template_injection("action.yml", action).len(), 1);
}

/// A composite action which declares no input has nothing in inputs that the caller controls.
#[test]
fn template_injection_ignores_the_inputs_object_of_an_action_without_inputs() {
    let action = "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: echo \"${{ inputs }}\"\n      shell: bash\n";
    assert!(lint_template_injection("action.yml", action).is_empty());
}

/// github.event of a reusable workflow is the event of its caller, so the path of the workflow file that started a
/// workflow_run counts in a workflow which only a workflow_run workflow calls.
#[test]
fn template_injection_workflow_run_path_through_callers() {
    let callee = "on: workflow_call\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo '${{ github.event.workflow_run.path }}'\n";
    let caller = |on: &str| format!("on:\n  {on}\njobs:\n  c:\n    uses: ./.github/workflows/callee.yml\n");
    let run = caller("workflow_run:\n    workflows: [ci]");
    let push = caller("push:");
    type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, usize);
    let tests: [Case<'_>; 4] = [
        ("called by a workflow_run workflow", vec![("a.yml", &run)], 1),
        ("called by a push workflow", vec![("a.yml", &push)], 0),
        ("called by both", vec![("a.yml", &push), ("b.yml", &run)], 1),
        ("no local caller", vec![], 0),
    ];
    let cfg = "profile: default\nrules:\n  dangerous-triggers: off\n  unpinned-uses: off\n  missing-permissions: off\n  missing-timeout: off\n  concurrency-limits: off\n";
    for (i, (name, files, want)) in tests.into_iter().enumerate() {
        let root = temp_dir(&format!("expression-callers-{i}"));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let wf = root.join(".github/workflows");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(wf.join("callee.yml"), callee).unwrap();
        for (n, body) in files {
            std::fs::write(wf.join(n), body).unwrap();
        }
        let opts = LinterOptions {
            working_dir: root.to_string_lossy().into_owned(),
            config: Some(parse(cfg)),
            ..Default::default()
        };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let errs = l.lint_files(&[wf.join("callee.yml").to_string_lossy().into_owned()], None).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let got = with_id(&errs, "template-injection");
        assert_eq!(got.len(), want, "{name}: {got:?}");
    }
}

// --- the fixes of template-injection (template_injection_test.go) ---------------------------------------------------

/// `tiConfig`: every template injection finding and nothing else that would add noise to the fixtures.
fn ti_config() -> &'static str {
    "profile: pedantic\nrules:\n  concurrency-limits: off\n  missing-permissions: off\n  missing-timeout: off\n  anonymous-definition: off\n  require-shell: off\n  require-expression-wrapping: off\n  unpinned-uses: off\n  undefined-property:\n    strict-event-payloads: false\n"
}

/// `tiWorkflow`.
fn ti_workflow(runs: &str) -> String {
    format!("on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{runs}")
}

/// `fixAll`: lints and applies the fixes until nothing is left to apply, and returns the source and the findings of
/// the last run.
fn fix_all(cfg: Option<&str>, src: &str, mode: FixMode) -> (String, Vec<Error>) {
    let mut src = src.to_string();
    for _ in 0..10 {
        let errs = lint_with_config(cfg, &src);
        let (out, n) = apply_fixes(src.as_bytes(), &errs, mode);
        if n == 0 {
            return (src, errs);
        }
        src = String::from_utf8(out).unwrap();
    }
    panic!("fixing does not converge:\n{src}");
}

/// `TestTemplateInjectionFixes`.
#[test]
fn template_injection_fixes() {
    // name, the step, the step after the safe fixes, the step after all the fixes ("" when it is the same as safe)
    let tests: &[(&str, &str, &str, &str)] = &[
        // Quoting the list makes one item of it, and the script means the items
        (
            "a word list is not quoted",
            "      - run: |\n          for f in ${{ github.event.issue.title }}; do echo \"$f\"; done\n",
            "      - run: |\n          for f in ${{ github.event.issue.title }}; do echo \"$f\"; done\n",
            "",
        ),
        (
            "double quotes with a new env",
            "      - run: echo \"${{ github.event.issue.title }}\"\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "default environment variable",
            "      - run: echo \"${{ github.head_ref }} ${{ runner.temp }}\"\n",
            "      - run: echo \"${GITHUB_HEAD_REF} ${RUNNER_TEMP}\"\n",
            "",
        ),
        (
            "single quotes around the whole word",
            "      - run: echo '${{ github.event.issue.title }}'\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "single quotes in a longer word",
            "      - run: echo 'title=${{ github.event.issue.title }}!'\n",
            "      - run: echo 'title='\"${ISSUE_TITLE}\"'!'\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        // An argument may be meant to expand to several words, so even the unsafe mode leaves it
        (
            "an unquoted argument is not quoted",
            "      - run: echo ${{ github.event.issue.title }}\n",
            "      - run: echo ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "an unquoted assignment value is a single word",
            "      - run: TITLE=${{ github.event.issue.title }}\n",
            "      - run: TITLE=${{ github.event.issue.title }}\n",
            "      - run: TITLE=\"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
        ),
        // the word after a redirection operator is its target, even when it looks like NAME=value
        (
            "a redirection target that looks like an assignment is not fixed",
            "      - run: A=1 > FILE=${{ github.event.issue.title }}\n",
            "      - run: A=1 > FILE=${{ github.event.issue.title }}\n",
            "      - run: A=1 > FILE=${{ github.event.issue.title }}\n",
        ),
        // ${A} hides the command word from the scanner, so B=... is an argument, not a prefix assignment
        (
            "an assignment-looking argument after a braced variable is not fixed",
            "      - run: echo ${A} B=${{ github.event.issue.title }}\n",
            "      - run: echo ${A} B=${{ github.event.issue.title }}\n",
            "      - run: echo ${A} B=${{ github.event.issue.title }}\n",
        ),
        (
            "block scalar with several expressions and one variable",
            "      - name: x\n        run: |\n          echo \"${{ github.event.issue.title }}\"\n          echo \"title is ${{ github.event.issue.title }}\" \"${{ github.event.issue.body }}\"\n",
            "      - name: x\n        run: |\n          echo \"${ISSUE_TITLE}\"\n          echo \"title is ${ISSUE_TITLE}\" \"${ISSUE_BODY}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n          ISSUE_BODY: ${{ github.event.issue.body }}\n",
            "",
        ),
        (
            "yaml single quoted",
            "      - run: 'echo \"${{ github.event.issue.title }}\"'\n",
            "      - run: 'echo \"${ISSUE_TITLE}\"'\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "workspace and runner paths",
            "      - run: echo \"${{ github.workspace }} ${{ runner.os }}\"\n",
            "      - run: echo \"${GITHUB_WORKSPACE} ${RUNNER_OS}\"\n",
            "",
        ),
        (
            "multi-byte characters before the expression",
            "      - run: |\n          echo \"\u{3042}\u{3044} ${{ github.event.issue.title }}\"\n",
            "      - run: |\n          echo \"\u{3042}\u{3044} ${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "existing env block",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        env:\n          A: b\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n          A: b\n",
            "",
        ),
        (
            "existing variable for the same expression",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        env:\n          T: ${{ github.event.issue.title }}\n",
            "      - run: echo \"${T}\"\n        env:\n          T: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "name taken by another value",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        env:\n          ISSUE_TITLE: other\n",
            "      - run: echo \"${ISSUE_TITLE_2}\"\n        env:\n          ISSUE_TITLE_2: ${{ github.event.issue.title }}\n          ISSUE_TITLE: other\n",
            "",
        ),
        (
            "env variable read through the shell",
            "      - run: echo \"${{ env.TITLE }}\"\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            "      - run: echo \"${TITLE}\"\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "step with other keys after run",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash\n        name: x\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n        shell: bash\n        name: x\n",
            "",
        ),
        (
            "a name before run and a following step",
            "      - name: a\n        run: |\n          echo \"${{ github.head_ref }} ${{ inputs.x }}\"\n\n      - run: echo ok\n",
            "      - name: a\n        run: |\n          echo \"${GITHUB_HEAD_REF} ${INPUTS_X}\"\n        env:\n          INPUTS_X: ${{ inputs.x }}\n\n      - run: echo ok\n",
            "",
        ),
        (
            "an input, a release tag and a payload field",
            "      - run: echo \"${{ inputs.title }} ${{ github.event.release.tag_name }} ${{ github.event.client_payload.ref }}\"\n",
            "      - run: echo \"${INPUTS_TITLE} ${RELEASE_TAG_NAME} ${CLIENT_PAYLOAD_REF}\"\n        env:\n          INPUTS_TITLE: ${{ inputs.title }}\n          RELEASE_TAG_NAME: ${{ github.event.release.tag_name }}\n          CLIENT_PAYLOAD_REF: ${{ github.event.client_payload.ref }}\n",
            "",
        ),
        (
            "not provable: command substitution",
            "      - run: echo \"$(echo ${{ github.event.issue.title }})\"\n",
            "      - run: echo \"$(echo ${{ github.event.issue.title }})\"\n",
            "",
        ),
        (
            "not provable: function call",
            "      - run: echo \"${{ toJSON(github.event.issue) }}\"\n",
            "      - run: echo \"${{ toJSON(github.event.issue) }}\"\n",
            "",
        ),
        (
            "not provable: comment",
            "      - run: |\n          echo hi # ${{ github.event.issue.title }}\n",
            "      - run: |\n          echo hi # ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "pwsh is not fixed",
            "      - run: Write-Host \"${{ github.event.issue.title }}\"\n        shell: pwsh\n",
            "      - run: Write-Host \"${{ github.event.issue.title }}\"\n        shell: pwsh\n",
            "",
        ),
        (
            "explicit sh",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: sh\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n        shell: sh\n",
            "",
        ),
        (
            "bash template",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash {0}\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n        shell: bash {0}\n",
            "",
        ),
        (
            "bash with options",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash -eo pipefail {0}\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n        shell: bash -eo pipefail {0}\n",
            "",
        ),
        (
            "bash with long options",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash --noprofile --norc -eo pipefail {0}\n",
            "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n        shell: bash --noprofile --norc -eo pipefail {0}\n",
            "",
        ),
        (
            "a shell that is not understood",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash -c '{0}'\n",
            "      - run: echo \"${{ github.event.issue.title }}\"\n        shell: bash -c '{0}'\n",
            "",
        ),
        // The quotes of the replacement are escaped for the double quoted YAML scalar
        (
            "yaml quoted string with quotes in the replacement",
            "      - run: \"X=${{ github.event.issue.title }}\"\n",
            "      - run: \"X=${{ github.event.issue.title }}\"\n",
            "      - run: \"X=\\\"${ISSUE_TITLE}\\\"\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
        ),
        (
            "single quoted yaml string",
            "      - run: 'X=${{ github.event.issue.title }}'\n",
            "      - run: 'X=${{ github.event.issue.title }}'\n",
            "      - run: 'X=\"${ISSUE_TITLE}\"'\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
        ),
        // the position of the expression after the escapes is exact, so the fix applies
        (
            "yaml quoted string keeps working",
            "      - run: \"echo \\\"${{ github.event.issue.title }}\\\"\"\n",
            "      - run: \"echo \\\"${ISSUE_TITLE}\\\"\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
            "      - run: \"echo \\\"${ISSUE_TITLE}\\\"\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
        ),
        (
            "bracket test",
            "      - run: '[[ \"${{ github.head_ref }}\" == main ]] && echo hi'\n",
            "      - run: '[[ \"${{ github.head_ref }}\" == main ]] && echo hi'\n",
            "      - run: '[[ \"${GITHUB_HEAD_REF}\" == main ]] && echo hi'\n",
        ),
        // A variable which the script assigns may hold another value where the expression was: it is neither made
        // nor reused nor read in place of the expression (v2 looks at the env: blocks only)
        (
            "a new name the script assigns",
            "      - run: |\n          ISSUE_TITLE=local\n          echo \"${{ github.event.issue.title }}\"\n",
            "      - run: |\n          ISSUE_TITLE=local\n          echo \"${ISSUE_TITLE_2}\"\n        env:\n          ISSUE_TITLE_2: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "a variable of the step the script assigns",
            "      - run: |\n          read -r T\n          echo \"${{ github.event.issue.title }}\"\n        env:\n          T: ${{ github.event.issue.title }}\n",
            "      - run: |\n          read -r T\n          echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n          T: ${{ github.event.issue.title }}\n",
            "",
        ),
        // ${{ env.TITLE }} in a new variable of the step's env: would not read the TITLE of that env:, which the
        // script reads
        (
            "an env variable of the step the script assigns",
            "      - run: |\n          TITLE=x\n          echo \"${{ env.TITLE }}\"\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            "      - run: |\n          TITLE=x\n          echo \"${{ env.TITLE }}\"\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "an env variable of the step the script assigns, set from another one",
            "      - run: |\n          TITLE=x\n          echo \"${{ env.TITLE }}\"\n        env:\n          T2: ${{ env.TITLE }}\n          TITLE: ${{ github.event.issue.title }}\n",
            "      - run: |\n          TITLE=x\n          echo \"${{ env.TITLE }}\"\n        env:\n          T2: ${{ env.TITLE }}\n          TITLE: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "a default variable the script assigns",
            "      - run: |\n          export GITHUB_HEAD_REF=x\n          echo \"${{ github.head_ref }}\"\n",
            "      - run: |\n          export GITHUB_HEAD_REF=x\n          echo \"${HEAD_REF}\"\n        env:\n          HEAD_REF: ${{ github.head_ref }}\n",
            "",
        ),
        // A new variable of the step would change what ${{ env.ISSUE_TITLE }} reads in the step: the name is taken
        (
            "a name the step reads through the env context",
            "      - run: echo \"${{ github.event.issue.title }} / ${{ env.ISSUE_TITLE }}\"\n",
            "      - run: echo \"${ISSUE_TITLE_2} / ${{ env.ISSUE_TITLE }}\"\n        env:\n          ISSUE_TITLE_2: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "a name the condition of the step reads by index",
            "      - if: env['Issue_Title'] != ''\n        run: echo \"${{ github.event.issue.title }}\"\n",
            "      - if: env['Issue_Title'] != ''\n        run: echo \"${ISSUE_TITLE_2}\"\n        env:\n          ISSUE_TITLE_2: ${{ github.event.issue.title }}\n",
            "",
        ),
        (
            "the step reads the whole env context",
            "      - if: contains(toJSON(env), 'x')\n        run: echo \"${{ github.event.issue.title }}\"\n",
            "      - if: contains(toJSON(env), 'x')\n        run: echo \"${{ github.event.issue.title }}\"\n",
            "",
        ),
    ];
    for &(name, step, safe, unsafe_) in tests {
        let src = ti_workflow(step);
        let (out, errs) = fix_all(Some(ti_config()), &src, FixMode::Safe);
        assert_eq!(out, ti_workflow(safe), "{name}: safe fix");
        for e in &errs {
            assert!(!e.fix.as_ref().is_some_and(|f| !f.unsafe_), "{name}: a safe fix remains after fixing: {e:?}");
            assert_ne!(e.kind, "syntax-check", "{name}: fixed workflow does not parse: {e:?}");
        }
        let want = if unsafe_.is_empty() { safe } else { unsafe_ };
        let (out, errs) = fix_all(Some(ti_config()), &src, FixMode::Unsafe);
        assert_eq!(out, ti_workflow(want), "{name}: unsafe fix");
        for e in &errs {
            assert!(e.fix.is_none(), "{name}: a fix remains after fixing: {e:?}");
            assert_ne!(e.kind, "syntax-check", "{name}: fixed workflow does not parse: {e:?}");
        }
    }
}

/// A value of the step's `env:` cannot read the other variables of that `env:`: `${{ env.TITLE }}` moved into a new
/// variable there reads the `TITLE` of the job. The fix moves it when only the job sets `TITLE`, and says why it does
/// not when the step sets it too.
#[test]
fn template_injection_fix_of_an_env_variable_the_script_assigns() {
    let job = |step_env: &str, script: &str| {
        format!(
            "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    env:\n      TITLE: ${{{{ github.event.issue.title }}}}\n    steps:\n      - run: |\n          TITLE=x\n          {script}\n{step_env}"
        )
    };
    let src = job("", "echo \"${{ env.TITLE }}\"");
    let (out, _) = fix_all(Some(ti_config()), &src, FixMode::Safe);
    assert_eq!(out, job("        env:\n          ENV_TITLE: ${{ env.TITLE }}\n", "echo \"${ENV_TITLE}\""));

    let step_env = "        env:\n          TITLE: ${{ github.event.issue.body }}\n";
    let src = job(step_env, "echo \"${{ env.TITLE }}\"");
    for mode in [FixMode::Safe, FixMode::Unsafe] {
        let (out, _) = fix_all(Some(ti_config()), &src, mode);
        assert_eq!(out, src, "the step sets TITLE");
    }
    let left: Vec<_> = lint_with_config(Some(ti_config()), &src)
        .into_iter()
        .filter(|e| e.id == "template-injection" && e.message.contains("env.TITLE"))
        .collect();
    assert!(!left.is_empty(), "the expression is not reported");
    for e in left {
        assert!(
            e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::NeedsJudgment),
            "the expression has a fix or no reason: {e:?}"
        );
    }
}

/// An `env:` of the job or the workflow written as an expression may define the variable a fix would add to the step,
/// which would then hide it from the script and from the `${{ env.NAME }}` that the fix leaves. No new variable is
/// made, and the finding says why; a default variable of the runner is still read.
#[test]
fn template_injection_fix_with_an_env_from_an_expression() {
    for (job_env, wf_env) in [("    env: ${{ fromJSON(vars.E) }}\n", ""), ("", "env: ${{ fromJSON(vars.E) }}\n")] {
        let src = format!(
            "on: pull_request_target\n{wf_env}jobs:\n  j:\n    runs-on: ubuntu-latest\n{job_env}    steps:\n      - run: echo \"${{{{ github.event.issue.title }}}} / ${{{{ env.ISSUE_TITLE }}}} / ${{{{ github.head_ref }}}}\"\n"
        );
        for mode in [FixMode::Safe, FixMode::Unsafe] {
            let (out, _) = fix_all(Some(ti_config()), &src, mode);
            assert_eq!(out, src.replace("${{ github.head_ref }}", "${GITHUB_HEAD_REF}"), "{job_env}{wf_env}");
        }
        let left: Vec<_> = lint_with_config(Some(ti_config()), &src)
            .into_iter()
            .filter(|e| e.id == "template-injection" && e.message.contains("github.event.issue.title"))
            .collect();
        assert!(!left.is_empty(), "the expression is not reported");
        for e in left {
            assert!(
                e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::NeedsJudgment),
                "the expression has a fix or no reason: {e:?}"
            );
        }
    }
}

/// The fix of the default findings must not rewrite expansions which the configuration does not report.
#[test]
fn template_injection_fix_is_only_for_findings() {
    let src = ti_workflow("      - run: echo \"${{ github.event.issue.title }} ${{ inputs.x }}\"\n");
    let (out, _) = fix_all(None, &src, FixMode::Safe);
    let want = ti_workflow(
        "      - run: echo \"${ISSUE_TITLE} ${{ inputs.x }}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
    );
    assert_eq!(out, want);
}

#[test]
fn template_injection_fix_runs_on_windows() {
    let src = "on: pull_request_target\njobs:\n  j:\n    runs-on: windows-latest\n    steps:\n      - run: echo \"${{ github.event.issue.title }}\"\n";
    let (out, errs) = fix_all(Some(ti_config()), src, FixMode::Unsafe);
    assert_eq!(out, src, "a script of the default shell of Windows is changed");
    assert_eq!(with_id(&errs, "template-injection").len(), 1, "want the finding to remain: {errs:?}");
    let bash = src.replacen("      - run:", "      - shell: bash\n        run:", 1);
    let (out, _) = fix_all(Some(ti_config()), &bash, FixMode::Safe);
    assert!(out.contains("${ISSUE_TITLE}"), "a bash script on Windows is not fixed: {out}");
}

#[test]
fn template_injection_fix_crlf() {
    let src = ti_workflow("      - run: echo \"${{ github.event.issue.title }}\"\n").replace('\n', "\r\n");
    let (out, _) = fix_all(Some(ti_config()), &src, FixMode::Safe);
    let want = ti_workflow(
        "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
    )
    .replace('\n', "\r\n");
    assert_eq!(out, want);
}

#[test]
fn template_injection_fix_no_trailing_newline() {
    let src = ti_workflow("      - run: echo \"${{ github.event.issue.title }}\"\n");
    let (out, _) = fix_all(Some(ti_config()), src.trim_end_matches('\n'), FixMode::Safe);
    let want = ti_workflow(
        "      - run: echo \"${ISSUE_TITLE}\"\n        env:\n          ISSUE_TITLE: ${{ github.event.issue.title }}\n",
    );
    assert_eq!(out, want.trim_end_matches('\n'));
}

#[test]
fn template_injection_fix_container_paths() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    container: alpine\n    steps:\n      - run: echo \"${{ github.workspace }} ${{ runner.os }}\"\n";
    let (out, _) = fix_all(Some(ti_config()), src, FixMode::Safe);
    let want = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    container: alpine\n    steps:\n      - run: echo \"${WORKSPACE} ${RUNNER_OS}\"\n        env:\n          WORKSPACE: ${{ github.workspace }}\n";
    assert_eq!(out, want);
}

/// An expression the fix cannot replace must not get an environment variable that nothing reads.
#[test]
fn template_injection_fix_adds_only_the_variables_it_uses() {
    let src = ti_workflow(
        "      - run: A=${{ github.event.issue.title }}; B=\"${{ github.event.pull_request.title }}\"; echo ${{ github.event.issue.title }}\n",
    );
    let (out, _) = fix_all(Some(ti_config()), &src, FixMode::Unsafe);
    assert!(
        out.contains("A=\"${ISSUE_TITLE}\"") && out.contains("echo ${{ github.event.issue.title }}"),
        "the assignment is fixed and the argument is not:\n{out}"
    );
    assert!(
        out.matches("ISSUE_TITLE:").count() == 1 && out.contains("PULL_REQUEST_TITLE: ${{"),
        "each variable is defined once:\n{out}"
    );
}

/// An expression twice on a line, once in single quotes (a safe fix) and once unquoted (an unsafe one), is fixed
/// completely in one run of the unsafe mode, and the safe mode leaves only the unsafe one.
#[test]
fn template_injection_fix_twice_on_one_line() {
    let src = ti_workflow(
        "      - run: unzip -n '${{ github.event.issue.title }}/x.zip' -d ${{ github.event.issue.title }}; D=${{ github.event.issue.title }}\n",
    );
    let (safe, _) = fix_all(Some(ti_config()), &src, FixMode::Safe);
    assert!(
        safe.contains(
            r#"''"${ISSUE_TITLE}"'/x.zip' -d ${{ github.event.issue.title }}; D=${{ github.event.issue.title }}"#
        ),
        "safe mode fixes the quoted one only:\n{safe}"
    );
    let (out, left) = fix_all(Some(ti_config()), &src, FixMode::Unsafe);
    assert!(
        out.contains(r#"''"${ISSUE_TITLE}"'/x.zip' -d ${{ github.event.issue.title }}; D="${ISSUE_TITLE}""#),
        "both are replaced:\n{out}"
    );
    // Only the argument is left, and it says why
    let left: Vec<_> = left.iter().filter(|e| e.id == "template-injection" || e.id == "expression").collect();
    assert_eq!(left.len(), 1, "want one finding left: {left:?}");
    let e = left[0];
    assert!(
        e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::NeedsJudgment),
        "the argument has no fix and a reason: {e:?}"
    );
}

/// An unquoted expression in a position that is not provably a single word is reported with the reason why it is not
/// quoted, in every mode, and a quoted one or an assignment value is still fixed.
#[test]
fn template_injection_unquoted_arguments_have_no_fix() {
    for script in [
        "echo ${{ github.event.issue.title }}",
        "rm -rf ${{ github.event.issue.title }}",
        "git checkout ${{ github.head_ref }}",
        "echo hi > ${{ github.event.issue.title }}",
        "X=1 echo ${{ github.event.issue.title }}",
        "export T=${{ github.event.issue.title }}",
        "for f in ${{ github.event.issue.title }}; do echo \"$f\"; done",
        "files=(${{ github.event.issue.title }})",
    ] {
        let src = ti_workflow(&format!("      - run: {script}\n"));
        for mode in [FixMode::Safe, FixMode::Unsafe] {
            let (out, _) = fix_all(Some(ti_config()), &src, mode);
            assert_eq!(out, src, "{script:?} must not be fixed");
        }
        let mut found = false;
        for e in lint_with_config(Some(ti_config()), &src) {
            if e.id != "template-injection" && e.id != "expression" || e.kind == "syntax-check" {
                continue;
            }
            found = true;
            assert!(e.fix.is_none(), "{script:?} has a fix: {e:?}");
            assert!(
                e.no_fix
                    .as_ref()
                    .is_some_and(|n| n.code == NoFixCode::NeedsJudgment && n.reason.contains("word splitting")),
                "{script:?} has no reason: {e:?}"
            );
        }
        assert!(found, "{script:?} is not reported");
    }
    // A quoted expression is fixed
    let src = ti_workflow("      - run: echo \"${{ github.event.issue.title }}\"\n");
    for e in lint_with_config(Some(ti_config()), &src) {
        if e.id == "template-injection" || e.id == "expression" {
            assert!(e.fix.is_some() && e.no_fix.is_none(), "a quoted expression has a fix: {e:?}");
        }
    }
}

/// `TestTemplateInjectionFixUsesTheSpellingOfTheEnvKey` (template_injection_r3_test.go): the fix reads the variable
/// which the runner exports, and the runner exports the key as it is spelled.
#[test]
fn template_injection_fix_uses_the_spelling_of_the_env_key() {
    let head = "on: issues\njobs:\n  j:\n    runs-on: ubuntu-latest\n";
    let tests = [
        (
            "the key spelled in mixed case",
            "    env:\n      Foo: ${{ github.event.issue.title }}\n    steps:\n      - run: X=${{ env.FOO }}\n",
            r#"X="${Foo}""#,
        ),
        (
            "the key spelled in upper case",
            "    env:\n      FOO: ${{ github.event.issue.title }}\n    steps:\n      - run: X=${{ env.foo }}\n",
            r#"X="${FOO}""#,
        ),
        (
            "levels which spell the key differently",
            "    env:\n      Foo: ${{ github.event.issue.title }}\n    steps:\n      - run: X=${{ env.FOO }}\n        env:\n          FOO: ${{ github.event.issue.title }}\n",
            "",
        ),
    ];
    let cfg = parse("profile: correctness\nrules:\n  template-injection: error\n  local-action-checkout: off\n");
    for (name, body, want) in tests {
        let src = format!("{head}{body}");
        let errs: Vec<Error> =
            lint_path(cfg.clone(), "test.yaml", &src).into_iter().filter(|e| e.id == "template-injection").collect();
        let (out, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
        let out = String::from_utf8(out).unwrap();
        if want.is_empty() {
            assert_eq!(n, 0, "{name}: want no fix but got\n{out}");
            continue;
        }
        assert!(out.contains(want), "{name}: want {want} in\n{out}");
    }
    // An env: whose variables come from an expression may define the key in another spelling, at the level that wins
    // or beside it: the fix does not guess, and says why. Not in v2.
    let title = "${{ github.event.issue.title }}";
    let dynamic = "${{ fromJSON(vars.E) }}";
    let insert = format!("${{{{ insert }}}}: {dynamic}");
    for (name, body) in [
        (
            "a dynamic env of the step",
            format!(
                "    env:\n      Foo: {title}\n    steps:\n      - run: X=${{{{ env.FOO }}}}\n        env: {dynamic}\n"
            ),
        ),
        (
            "a dynamic env of the job",
            format!(
                "    env: {dynamic}\n    steps:\n      - run: X=${{{{ env.FOO }}}}\n        env:\n          Foo: {title}\n"
            ),
        ),
        (
            "an insert in the env of the job",
            format!("    env:\n      Foo: {title}\n      {insert}\n    steps:\n      - run: X=${{{{ env.FOO }}}}\n"),
        ),
        (
            "a dynamic env of the workflow",
            format!("    steps:\n      - run: X=${{{{ env.FOO }}}}\n        env:\n          Foo: {title}\n"),
        ),
    ] {
        let src = if name.contains("workflow") {
            format!("on: issues\nenv: {dynamic}\njobs:\n  j:\n    runs-on: ubuntu-latest\n{body}")
        } else {
            format!("{head}{body}")
        };
        let errs: Vec<Error> =
            lint_path(cfg.clone(), "test.yaml", &src).into_iter().filter(|e| e.id == "template-injection").collect();
        assert!(!errs.is_empty(), "{name}: the finding is still expected");
        for e in &errs {
            assert!(
                e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::NeedsJudgment),
                "{name}: the expression has a fix or no reason: {e:?}"
            );
        }
    }
}

/// `TestTemplateInjectionFixIsNotOfferedForDynamicEnv` (whole_value_expressions_test.go): the fix of
/// template-injection adds a variable to the env of the step. It does not when the env has variables which come from
/// an expression: one of them can have the name the fix chooses, which GitHub rejects as defined twice.
#[test]
fn template_injection_fix_is_not_offered_for_dynamic_env() {
    let head = "on:\n  issues:\n    types: [opened]\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n";
    let run = "      - run: echo \"${{ github.event.issue.title }}\"\n";
    let pedantic = || {
        let mut c = Config::default();
        c.profile = Some(jactionlint_config::registry::Profile::Pedantic);
        c
    };
    for (name, env) in [
        ("whole", "        env: ${{ fromJSON(vars.E) }}\n"),
        ("insert", "        env:\n          ${{ insert }}: ${{ fromJSON(vars.E) }}\n"),
        ("insert, plain", "        env:\n          A: b\n          ${{ insert }}: ${{ fromJSON(vars.E) }}\n"),
    ] {
        let errs = lint_path(pedantic(), "test.yaml", &format!("{head}{run}{env}"));
        let ti: Vec<_> = errs.iter().filter(|e| e.id == "template-injection").collect();
        assert!(!ti.is_empty(), "{name}: the finding is still expected");
        assert!(ti.iter().all(|e| e.fix.is_none()), "{name}: no fix is wanted: {ti:?}");
    }
    // the control: a plain env gets the fix
    let errs = lint_path(pedantic(), "test.yaml", &format!("{head}{run}        env:\n          A: b\n"));
    assert!(
        errs.iter().any(|e| e.id == "template-injection" && e.fix.is_some()),
        "the control: a plain env gets the fix"
    );
}

/// The seeds of `FuzzTemplateInjectionFix`: the unsafe fixes of a script, as a block scalar and as a plain scalar,
/// leave a workflow which parses.
#[test]
fn template_injection_fix_seeds_keep_the_workflow_valid() {
    let cfg = "profile: pedantic\n";
    for script in [
        "echo \"${{ github.event.issue.title }}\"",
        "echo '${{ github.head_ref }}' ${{ inputs.x }}\ncat <<EOF\n${{ github.sha }}\nEOF",
        "x=$(echo ${{ env.A }}) # ${{ github.actor }}",
        "[[ \"${{ github.ref_name }}\" == a ]] && echo '${{ github.event.issue.body }}'",
    ] {
        for block in [true, false] {
            let step = if block {
                format!("      - run: |\n          {}\n", script.replace('\n', "\n          "))
            } else if script.contains([
                '\n', '#', ':', '\'', '"', '[', ']', '{', '}', ',', '&', '*', '!', '|', '>', '%', '@', '`', '\\',
            ]) {
                continue; // not a plain YAML scalar
            } else {
                format!("      - run: {script}\n")
            };
            let src = ti_workflow(&step);
            let errs = lint_with_config(Some(cfg), &src);
            if errs.iter().any(|e| e.kind == "syntax-check") {
                continue;
            }
            let (out, _) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
            let out = String::from_utf8(out).unwrap();
            let left = lint_with_config(Some(cfg), &out);
            assert!(
                !left.iter().any(|e| e.kind == "syntax-check"),
                "the fix broke the workflow:\n{src}\n--- became ---\n{out}"
            );
        }
    }
}
