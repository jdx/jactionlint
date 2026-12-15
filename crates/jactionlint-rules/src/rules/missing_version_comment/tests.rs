//! The offline tests of rule_missing_version_comment_test.go and rule_missing_version_comment_words_test.go.

use std::sync::Arc;

use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;

const CHECKOUT: &str = "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683"; // v4.2.2
const ENABLED: &str = "rules:\n  missing-version-comment: warning\n";

/// `workflowWith`.
fn workflow_with(steps: &[&str]) -> String {
    let mut s = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n".to_string();
    for st in steps {
        s += &format!("      - {st}\n");
    }
    s
}

/// Lints with the rules the factory creates for the configuration.
fn lint(cfg: &str, src: &str, action: bool) -> Vec<Error> {
    let (w, errs) = if action { jactionlint_workflow::parse_action(src) } else { jactionlint_workflow::parse(src) };
    assert!(errs.is_empty(), "{errs:?}");
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let mut env = RuleEnv::new("test.yaml", src.as_bytes(), "");
    env.config = Some(cfg.clone());
    let mut rules = (FACTORY.new)(&mut env);
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        let p: &mut dyn Pass = r.as_mut();
        v.add_pass(p);
    }
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect()
}

#[test]
fn profile() {
    let src = workflow_with(&[&format!("uses: {CHECKOUT}")]);
    assert_eq!(lint("profile: pedantic\n", &src, false).len(), 1);
    for cfg in ["profile: default\n", "profile: correctness\n", ""] {
        assert!(lint(cfg, &src, false).is_empty(), "{cfg:?}: the rule is pedantic");
    }
    assert_eq!(lint(ENABLED, &src, false).len(), 1, "the rule can be enabled by its name");
}

#[test]
fn of_action_file() {
    let src = format!("name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - uses: {CHECKOUT}\n");
    assert_eq!(lint(ENABLED, &src, true).len(), 1);
}

/// `TestMissingVersionCommentNeedsOnlineForTheFix`.
#[test]
fn needs_online_for_the_fix() {
    let errs = lint(ENABLED, &workflow_with(&[&format!("uses: {CHECKOUT}")]), false);
    assert_eq!(errs.len(), 1);
    let e = &errs[0];
    assert!(e.fix.is_none());
    assert_eq!(e.no_fix.as_ref().map(|n| n.code), Some(NoFixCode::OnlineRequired));
    assert_eq!(
        e.message,
        format!(
            "action \"{CHECKOUT}\" is pinned to a commit but has no comment which names its version. add one like \"# v1.2.3\" after it: Dependabot and Renovate read it to update the pin, and it tells a reader what the commit is"
        )
    );
    assert_eq!((e.line, e.column), (6, 15));
}

#[test]
fn comments() {
    for (comment, want) in [
        ("# v4.2.2", false),
        ("# tag=v4.2.2", false),
        ("# pin@v4.2.2", false),
        ("# main", false),
        ("# branch: master (bot)", false),
        ("# ratchet:actions/checkout@v4", false),
        ("# needed", true),
        ("# zizmor: ignore[artipacked]", true),
    ] {
        let errs = lint(ENABLED, &workflow_with(&[&format!("uses: {CHECKOUT} {comment}")]), false);
        assert_eq!(errs.len(), usize::from(want), "{comment:?}: {errs:?}");
        if want {
            let e = &errs[0];
            assert!(e.message.contains(&format!("but its comment {} names no version", go_quote(comment))), "{e:?}");
            assert_eq!(e.no_fix.as_ref().map(|n| n.code), Some(NoFixCode::NeedsJudgment));
        }
    }
    // Not pinned to a commit, a local action, a Docker image, an expression
    for uses in [
        "actions/checkout@v4",
        "./x",
        "docker://alpine@sha256:0123",
        "${{ x }}@0123456789012345678901234567890123456789",
    ] {
        assert!(lint(ENABLED, &workflow_with(&[&format!("uses: {uses}")]), false).is_empty(), "{uses}");
    }
}

#[test]
fn reusable_workflow_call() {
    let src =
        "on: push\njobs:\n  call:\n    uses: o/r/.github/workflows/w.yml@11bd71901bbe5b1630ceea73d27597364c9af683\n";
    let errs = lint(ENABLED, src, false);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].message.starts_with("reusable workflow \"o/r/.github/workflows/w.yml@"), "{errs:?}");
}

/// `TestMentionsVersion`.
#[test]
fn mentions_version_words() {
    for (text, want) in [
        ("v4", true),
        ("4.2.2", true),
        ("pin@v7.0.1", true),
        ("Release v4.4.1", true),
        ("codeql-bundle-v2.19.0", true),
        ("v2.x", true),
        ("Claude Code 2.1.280", true),
        ("(v4)", true),
        ("v4.2.2-rc1", true),
        ("pinv4.38.2", false),
        ("v4abc", false),
        ("1.2abc", false),
        ("1.2.3abc", false),
        ("v1.2.3beta", false),
        ("v1.2.3.", true),
        ("1.2.3.4", true),
        ("abc4", false),
        ("needed for the cache", false),
        ("zizmor: ignore[artipacked]", false),
        ("v", false),
        ("", false),
    ] {
        assert_eq!(mentions_version(text), want, "{text:?}");
    }
}

#[test]
fn names_branch_words() {
    for (text, want) in [
        ("main", true),
        ("Master (updated by a bot)", true),
        ("branch=main", true),
        ("BRANCH: develop", true),
        ("`main`", true),
        ("mainline", false),
        ("feature", false),
        ("", false),
    ] {
        assert_eq!(names_branch(text), want, "{text:?}");
    }
}
