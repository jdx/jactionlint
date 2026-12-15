//! The unit tests of the expression rule: `TestPayloadOfWorkflow` of event_payload_test.go and the helpers of
//! rule_expression.go. The tests which lint whole files with the linter are in crates/jactionlint/tests/expression.rs.

use jactionlint_expr::ExprError;

use super::*;
use crate::rules::triggers_test::{config, lint};

#[test]
fn payload_of_workflow_knows_the_events() {
    let tests: &[(&str, bool, Option<&[&str]>)] = &[
        ("push", true, Some(&["push"])),
        ("[push, pull_request]", true, Some(&["push", "pull_request"])),
        ("{push: {branches: [main]}, pull_request: {}}", true, Some(&["push", "pull_request"])),
        ("[push, pull_request, push]", true, Some(&["push", "pull_request"])),
        ("push", false, None), // the universe has no events
        ("workflow_dispatch", true, None),
        ("[push, workflow_dispatch]", true, None),
        ("{push: {}, schedule: [{cron: '0 0 * * *'}]}", true, None),
        ("[push, workflow_call]", true, None),
        ("repository_dispatch", true, None),
        ("[push, repository_dispatch]", true, None),
        ("[push, image_version]", true, None),
        ("[push, project]", true, None),
        ("[push, no_such_event]", true, None),
    ];
    for (on, strict, want) in tests {
        let src = format!("on: {on}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n");
        let (w, errs) = jactionlint_workflow::parse(&src);
        let w = w.unwrap_or_else(|| panic!("parse error: {errs:?}"));
        let p = payload_of_workflow(&w, *strict);
        match want {
            None if *strict => {
                assert!(p.is_none(), "{on}: want no payload but got the one of {:?}", p.unwrap().events())
            }
            None => assert!(p.is_some_and(|p| p.events().is_none()), "{on}: want the payload of all the events"),
            Some(want) => {
                let events = p.as_ref().and_then(|p| p.events()).unwrap_or_else(|| panic!("{on}: no payload"));
                assert_eq!(events, *want, "{on}");
            }
        }
    }
}

#[test]
fn strict_event_payloads_follow_the_profile_and_the_option() {
    assert!(!strict_event_payloads(None));
    assert!(!strict_event_payloads(Some(&config("profile: default\n"))));
    assert!(strict_event_payloads(Some(&config("profile: pedantic\n"))));
    let off = "profile: pedantic\nrules:\n  undefined-property:\n    strict-event-payloads: false\n";
    assert!(!strict_event_payloads(Some(&config(off))));
    assert!(strict_event_payloads(Some(&config("rules:\n  undefined-property:\n    strict-event-payloads: true\n"))));
}

#[test]
fn composite_contexts_drop_what_the_runner_does_not_pass() {
    let ctx = ["env", "github", "needs", "secrets", "vars"];
    assert_eq!(composite_contexts(&ctx, false), ["env", "github"]);
    assert_eq!(composite_contexts(&ctx, true), ["env", "github", "needs", "vars"]);
}

#[test]
fn composite_expr_errors_say_what_to_do() {
    let e = |id: &'static str, msg: &str| ExprError { message: msg.to_string(), offset: 0, line: 1, column: 1, id };
    let errs = vec![
        e("context-availability", "context \"secrets\" is not allowed here. available contexts are \"env\"."),
        e("context-availability", "context \"vars\" is not allowed here. no context is available here."),
        e("context-availability", "context \"env\" is not allowed here. x"),
        e("undefined-property", "context \"secrets\" is not allowed here. x"),
    ];
    let got: Vec<String> = composite_expr_errors(errs, &["secrets", "vars"]).into_iter().map(|e| e.message).collect();
    assert_eq!(
        got,
        [
            "context \"secrets\" is not allowed in a composite action because secrets are not passed to it. declare an input and let the workflow pass the secret with \"with:\". available contexts are \"env\".",
            "context \"vars\" is not allowed here in a composite action because the runner passes it only to the \"if:\" of a step without ${{ }}. declare an input and let the workflow pass the value with \"with:\". no context is available here.",
            "context \"env\" is not allowed here. x",
            "context \"secrets\" is not allowed here. x",
        ]
    );
}

#[test]
fn falsy_literals() {
    let parse = |s: &str| jactionlint_expr::parse_expression(&format!("{s}}}}}")).unwrap().0;
    for s in ["null", "false", "0", "0.0", "''"] {
        assert!(is_falsy_literal(&parse(s)), "{s}");
    }
    for s in ["true", "1", "'a'", "github.sha"] {
        assert!(!is_falsy_literal(&parse(s)), "{s}");
    }
}

/// The findings of the expression rule alone, as "line:col: message [id]".
fn findings(cfg: &str, src: &str) -> Vec<String> {
    lint(&[&FACTORY], Some(config(cfg)), src)
        .into_iter()
        .map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id))
        .collect()
}

#[test]
fn a_reusable_workflow_input_of_the_wrong_type() {
    // The metadata of a local reusable workflow is read from the repository, so without one nothing is checked
    let src = "on: push\njobs:\n  a:\n    uses: ./.github/workflows/r.yml\n    with:\n      n: ${{ github.sha }}\n";
    assert!(findings("", src).is_empty());
}

#[test]
fn uses_with_an_expression() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@${{ github.sha }}\n";
    assert_eq!(
        findings("", src),
        [
            "6:32: an expression is not allowed in \"uses\": the action or the reusable workflow is resolved when the workflow file is read, before any expression is evaluated. write the name of the action literally and choose its behavior with \"with:\" [context-availability]"
        ]
    );
}

#[test]
fn types_of_runs_on_and_falsy_ternaries() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ${{ 1 }}\n    steps:\n      - run: echo ${{ github.ref == 'x' && '' || 'y' }}\n";
    assert_eq!(
        findings("rules:\n  obfuscation: off\n  unsound-ternary: error\n", src),
        [
            "4:14: type of expression at \"runs-on\" must be string or array but found type \"number\" [expression-type]",
            "6:44: value \"''\" after && is always falsy so the expression always evaluates to the value after ||. \"a && b || c\" works as a ternary only when b is truthy [unsound-ternary]",
        ]
    );
}
