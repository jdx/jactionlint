//! The tests of rule_typosquat_uses_test.go.

use std::sync::Arc;

use jactionlint_core::Error;
use jactionlint_workflow::ast::Pos;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;

fn lint(cfg: &str, src: &str) -> Vec<Error> {
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), "");
    env.config = Some(cfg.clone());
    let mut rules = (FACTORY.new)(&mut env);
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
        v.add_pass(r.as_mut());
    }
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect()
}

const CFG: &str = "rules:\n  typosquat-uses: {level: error, allow: [Acme/Setup-Node]}\n";

#[test]
fn typosquat_uses() {
    for (uses, want) in [
        ("action/checkout@v4", true),
        ("actions/checkout@v4", false),
        ("actionss/checkout@v4", true),
        ("acitons/checkout@v4", true),
        ("dokcer/login-action@v3", true),
        ("docker/login-action/sub@v3", false),
        ("Docker/Login-Action@v3", false),
        ("dokcer/login-action/sub@v3", true),
        ("actions/chekout@v4", false),  // right owner
        ("someone/checkout@v4", false), // far from any owner
        ("acme/setup-node@v4", false),  // allowed
        ("Acme/Setup-Node@v4", false),  // allowed
        ("actions/checkout/.github/workflows/x.yaml@v4", false),
        ("./actions/checkout", false),
        ("docker://action/checkout", false),
        ("ab/checkout@v4", false), // very short owner
    ] {
        let src = format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n");
        assert_eq!(!lint(CFG, &src).is_empty(), want, "{uses}");
    }
    let src = "on: push\njobs:\n  a:\n    uses: dokcer/login-action/.github/workflows/w.yaml@v3\n";
    assert_eq!(lint(CFG, src).len(), 1, "the reusable workflow should be reported");
}

#[test]
fn message() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: action/checkout@v4\n";
    let errs = lint(CFG, src);
    assert_eq!(
        errs.iter().map(|e| e.to_string()).collect::<Vec<_>>(),
        ["ci.yaml:6:15: \"action/checkout\" looks like a typo of the popular action \"actions/checkout\", which belongs to another account. a typosquatted account can serve malicious code. check the name; to accept it as is, add \"action/checkout\" to the \"allow\" option of the \"typosquat-uses\" rule [typosquat-uses]"
            .replace("ci.yaml", "")]
    );
}

#[test]
fn popular_actions_are_no_typos() {
    let slugs = popular_action_slugs();
    assert!(slugs.len() >= 50, "too few popular actions: {}", slugs.len());
    let mut rule = RuleTyposquatUses::new(&[]);
    let mut report = |slug: &str| {
        rule.base.take_errs();
        rule.check(Some(&Str { value: format!("{slug}@v1"), pos: Pos { line: 1, col: 1 }, ..Default::default() }));
        !rule.base.errs().is_empty()
    };
    for s in slugs {
        // No popular action is a typo of another one
        assert!(!report(s), "popular action {s:?} is reported");
        let (owner, repo) = s.split_once('/').unwrap();
        // Removing a character of the owner is a typo as long as the result is not an owner of its own
        if owner.len() >= 5 {
            let typo = format!("{}/{repo}", &owner[..owner.len() - 1]);
            if !slugs.contains(&typo) {
                assert!(report(&typo), "{typo:?} should be reported as a typo of {s:?}");
            }
        }
    }
}

#[test]
fn within_one_edit_cases() {
    for (a, b, want) in [
        ("abc", "abc", false),
        ("abc", "abd", true),
        ("abc", "ab", true),
        ("ab", "abc", true),
        ("abc", "xbc", true),
        ("abc", "bac", true),
        ("abc", "acb", true),
        ("abc", "cba", false),
        ("abc", "a", false),
        ("", "a", true),
        ("", "", false),
        ("actions/checkout", "action/checkout", true),
        ("actions/checkout", "actoins/checkout", true),
        ("actions/checkout", "actoins/chekcout", false),
        ("日本語", "日本", true),
    ] {
        assert_eq!(within_one_edit(a, b), want, "{a:?} {b:?}");
        assert_eq!(within_one_edit(b, a), want, "{b:?} {a:?}");
    }
}
