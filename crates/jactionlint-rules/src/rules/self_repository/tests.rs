//! The tests of self-repository in rule_precision_test.go, ux_test.go, no_fix_sites_test.go and rule_policy_test.go.

use std::sync::Arc;

use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;

fn lint(cfg: Option<&str>, src: &str) -> Vec<Error> {
    let cfg = cfg.map(|c| Arc::new(jactionlint_config::parse_config(c.as_bytes()).unwrap()));
    // An unused anchor is a finding of the parser, not an error
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.iter().all(|e| e.id == "unused-anchor"), "{errs:?}");
    let mut env = RuleEnv::new("w.yaml", src.as_bytes(), "");
    env.config = cfg.clone();
    let mut rules = (FACTORY.new)(&mut env);
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        if let Some(c) = &cfg {
            r.base_mut().set_config(c.clone());
        }
        v.add_pass(r.as_mut());
    }
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by(jactionlint_core::error::compare);
    out
}

/// Applies the edits of the fixes, the last one first.
fn apply(src: &str, errs: &[Error]) -> String {
    let mut edits: Vec<_> = errs.iter().filter_map(|e| e.fix.as_ref()).flat_map(|f| f.edits.iter()).collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut out = src.to_string();
    for e in edits {
        out.replace_range(e.start..e.end, &e.new_text);
    }
    out
}

#[test]
fn message_of_a_workflow_call() {
    let src = "on: push\njobs:\n  call:\n    uses: ./.github/workflows/x.yml\n  steps:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/y\n";
    let got: Vec<String> =
        lint(Some("rules:\n  self-repository: warn\n"), src).into_iter().map(|e| e.message).collect();
    assert_eq!(
        got,
        [
            "\"./.github/workflows/x.yml\" is a path that cannot be told apart from an arbitrary directory by a policy that requires pinning. use the self-repository syntax \"$/.github/workflows/x.yml\", which names the reusable workflow of this repository at the commit running the workflow",
            "\"./.github/actions/y\" is looked up in the workspace at run time, where an earlier step can replace it. use the self-repository syntax \"$/.github/actions/y\" which always refers to the commit running the workflow",
        ]
    );
}

#[test]
fn fix_is_unsafe_and_warns_about_older_tools() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n";
    let errs = lint(Some("rules:\n  self-repository: error\n"), src);
    assert_eq!(errs.len(), 1);
    let fix = errs[0].fix.as_ref().expect("a fix");
    assert!(fix.unsafe_ && fix.description.contains("actionlint"), "{fix:?}");
}

#[test]
fn no_fix_for_an_anchor() {
    let src = "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: &p ./.github/actions/x\n";
    let errs = lint(Some("rules:\n  self-repository: warn\n"), src);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].fix.is_none());
    assert_eq!(errs[0].no_fix.as_ref().map(|n| n.code), Some(NoFixCode::UnsupportedShape));
}

#[test]
fn fix() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n      - uses: \"./quoted\"\n      - uses: './'\n      - uses: $/ok\n  b:\n    uses: ./.github/workflows/y.yml\n";
    let want = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: $/.github/actions/x\n      - uses: \"$/quoted\"\n      - uses: '$/'\n      - uses: $/ok\n  b:\n    uses: $/.github/workflows/y.yml\n";
    let cfg = Some("rules:\n  self-repository: warn\n");
    let errs = lint(cfg, src);
    assert_eq!(errs.len(), 4, "{errs:?}");
    let got = apply(src, &errs);
    assert_eq!(got, want);
    assert!(lint(cfg, &got).is_empty());
}

#[test]
fn only_with_the_pedantic_profile() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./x\n";
    assert!(lint(None, src).is_empty());
    assert!(lint(Some("profile: default\n"), src).is_empty());
    assert_eq!(lint(Some("profile: pedantic\n"), src).len(), 1);
}
