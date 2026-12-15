//! The Go unit tests of the expression family which lint whole files with the linter: the payloads of `github.event`
//! (event_payload_test.go), the inputs of an action (action_file_test.go), the falsy ternaries and the composite
//! conditions (rule_opt_in_test.go), the expressions of obfuscation (rule_obfuscation_test.go) and the template
//! injections which need the expression rule (template_injection_r3_test.go, template_injection_callers_test.go).

mod common;

use common::{temp_dir, with_fixture_rules, with_test_profile, without_missing_timeout};
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};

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
