//! The tests of rule_required_actions_test.go.

use super::*;
use crate::pass::Visitor;

fn req(action: &str, version: &str) -> RequiredActionRule {
    RequiredActionRule { action: action.into(), version: version.into() }
}

fn run(required: Vec<RequiredActionRule>, w: &Workflow) -> Vec<String> {
    let mut r = RuleRequiredActions::new(required).expect("a rule");
    r.visit_workflow_pre(w).unwrap();
    r.base.take_errs().iter().map(|e| e.to_string()).collect()
}

fn lint(src: &str, required: Vec<RequiredActionRule>) -> Vec<String> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleRequiredActions::new(required).expect("a rule");
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs().iter().map(|e| e.to_string()).collect()
}

#[test]
fn new_rule() {
    assert!(RuleRequiredActions::new(Vec::new()).is_none());
    let r = RuleRequiredActions::new(vec![req("actions/checkout", "v3")]).unwrap();
    assert_eq!(r.base.name(), "required-actions");
    assert_eq!(r.base.description(), "Checks that required GitHub Actions are used in workflows");
    assert_eq!(r.required, [req("actions/checkout", "v3")]);
}

#[test]
fn parse_action_refs() {
    for (input, want) in [
        ("actions/checkout@v3", Some(("actions/checkout", "v3"))),
        ("", None),
        ("docker://alpine:latest", None),
        ("./.github/actions/foo@v1", None),
        ("$/.github/actions/foo@v1", None),
        ("actions/checkout@", None),
        ("/foo@v1", None),
        ("github/codeql-action/init@v3", Some(("github/codeql-action/init", "v3"))),
        ("a/b@c@d", Some(("a/b", "c@d"))),
        ("actions/checkout", None),
    ] {
        assert_eq!(parse_action_ref(input), want, "{input:?}");
    }
}

fn one_step(uses: &str) -> String {
    format!("on: push\njobs:\n  build:\n    runs-on: x\n    steps:\n      - uses: {uses}\n")
}

#[test]
fn rule_required_actions() {
    assert_eq!(
        run(vec![req("actions/checkout", "v3")], &Workflow::default()),
        [":1:1: required action \"actions/checkout\" (version \"v3\") is not used in this workflow [required-actions]"]
    );
    let two = "on: push\njobs:\n  build:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v3\n      - uses: actions/setup-node@v2\n";
    let wrong = "on: push\njobs:\n  build:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v2\n      - uses: actions/setup-node@v2\n";
    for (required, src, want) in [
        (vec![req("actions/checkout", "v3")], one_step("actions/checkout@v3"), None),
        (
            vec![req("actions/checkout", "v3")],
            one_step("actions/setup-node@v2"),
            Some(
                ":3:3: required action \"actions/checkout\" (version \"v3\") is not used in this workflow [required-actions]",
            ),
        ),
        (
            vec![req("actions/checkout", "")],
            one_step("actions/setup-node@v2"),
            Some(":3:3: required action \"actions/checkout\" is not used in this workflow [required-actions]"),
        ),
        (
            vec![req("actions/checkout", "v3")],
            one_step("actions/checkout@v2"),
            Some(":3:3: action \"actions/checkout\" must use version \"v3\" but found \"v2\" [required-actions]"),
        ),
        (vec![req("actions/checkout", "v3"), req("actions/setup-node", "v2")], two.to_string(), None),
        (
            vec![req("actions/checkout", "v3"), req("actions/setup-node", "v2")],
            one_step("actions/checkout@v3"),
            Some(
                ":3:3: required action \"actions/setup-node\" (version \"v2\") is not used in this workflow [required-actions]",
            ),
        ),
        (
            vec![req("actions/checkout", "v3"), req("actions/setup-node", "v2")],
            wrong.to_string(),
            Some(":3:3: action \"actions/checkout\" must use version \"v3\" but found \"v2\" [required-actions]"),
        ),
    ] {
        let got = lint(&src, required);
        match want {
            None => assert!(got.is_empty(), "{src}: {got:?}"),
            Some(w) => assert_eq!(got, [w], "{src}"),
        }
    }
}

#[test]
fn parsed_workflow() {
    let src = r#"on: push
jobs:
  zzz:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v3
      - uses: Actions/Setup-Node@v2
      - uses: ./local
      - uses: docker://alpine:3
  aaa:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: github/codeql-action/init@v3
  call:
    uses: org/repo/.github/workflows/ci.yml@main
  par:
    runs-on: ubuntu-latest
    steps:
      - parallel:
          - uses: parallel/only@v1
          - parallel:
              - uses: nested/only@v2
      - uses: $/local-action@v1
  dyn:
    runs-on: ubuntu-latest
    steps:
      - uses: dyn/ref@${{ inputs.ref }}
      - uses: ${{ inputs.action }}@v1
"#;
    for (name, required, want) in [
        ("any matching use satisfies", req("actions/checkout", "v4"), None),
        ("no version constraint", req("actions/checkout", ""), None),
        ("case insensitive", req("actions/setup-node", "v2"), None),
        ("subpath", req("github/codeql-action/init", "v3"), None),
        (
            "base repo does not match subpath",
            req("github/codeql-action", ""),
            Some(":3:3: required action \"github/codeql-action\" is not used in this workflow [required-actions]"),
        ),
        ("action used only in a parallel group", req("parallel/only", "v1"), None),
        ("action used only in a nested parallel group", req("nested/only", "v2"), None),
        ("dynamic ref satisfies any required version", req("dyn/ref", "v9"), None),
        (
            "dynamic action name is not matched",
            req("inputs/action", ""),
            Some(":3:3: required action \"inputs/action\" is not used in this workflow [required-actions]"),
        ),
        ("reusable workflow", req("org/repo/.github/workflows/ci.yml", "main"), None),
        (
            "mismatch lists all versions",
            req("actions/checkout", "v2"),
            Some(
                ":3:3: action \"actions/checkout\" must use version \"v2\" but found \"v3\", \"v4\" [required-actions]",
            ),
        ),
    ] {
        let got = lint(src, vec![required]);
        match want {
            None => assert!(got.is_empty(), "{name}: {got:?}"),
            Some(w) => assert_eq!(got, [w], "{name}"),
        }
    }
}

#[test]
fn pos_is_deterministic() {
    let src = "on: push\njobs:\n  b:\n    runs-on: x\n    steps:\n      - run: a\n  a:\n    runs-on: x\n    steps:\n      - run: a\n";
    let got = lint(src, vec![req("a/b", "")]);
    assert_eq!(got.len(), 1);
    assert!(got[0].starts_with(":3:3:"), "{got:?}");
}

#[test]
fn factory_is_opt_in() {
    let src = "on: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let mut env = crate::rule::RuleEnv::new("a.yaml", src.as_bytes(), "");
    assert!((FACTORY.new)(&mut env).is_empty());
    env.config = Some(std::sync::Arc::new(jactionlint_config::Config::default()));
    assert!((FACTORY.new)(&mut env).is_empty());
    let cfg = jactionlint_config::parse_config(b"required-actions:\n  - action: actions/checkout\n").unwrap();
    env.config = Some(std::sync::Arc::new(cfg));
    assert_eq!((FACTORY.new)(&mut env).len(), 1);
}

#[test]
fn quote_join_skips_duplicates_and_dynamic() {
    let vs: Vec<String> = ["v4", "v3", DYNAMIC_VERSION, "v4"].iter().map(|s| s.to_string()).collect();
    assert_eq!(quote_join(&vs), "\"v3\", \"v4\"");
}
