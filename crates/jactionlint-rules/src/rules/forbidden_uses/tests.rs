//! The tests of rule_forbidden_uses_test.go and rule_forbidden_images_test.go.

use std::sync::Arc;

use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;

/// The findings of the rule for the source, sorted as the linter sorts them (`lintFileWithConfig`).
fn lint(cfg: &str, src: &str) -> Vec<Error> {
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), "");
    env.config = Some(cfg.clone());
    let mut rules = (FACTORY.new)(&mut env);
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        v.add_pass(r.as_mut());
    }
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by(jactionlint_core::error::compare);
    out
}

#[test]
fn uses_patterns() {
    for (pattern, uses, want) in [
        ("*", "actions/checkout@v4", true),
        ("*", "octo/repo/.github/workflows/w.yaml@v1", true),
        ("*", "./local", false),
        ("*", "docker://alpine", false),
        ("actions/*", "actions/checkout@v4", true),
        ("actions/*", "actions/cache/save@v4", true),
        ("actions/*", "Actions/Checkout@v4", true),
        ("actions/*", "actionsx/checkout@v4", false),
        ("actions/*", "octo/actions/x@v1", false),
        ("actions/cache", "actions/cache@v4", true),
        ("actions/cache", "actions/cache/save@v4", false),
        ("actions/cache", "Actions/Cache@v4", true),
        ("actions/cache/*", "actions/cache@v4", true),
        ("actions/cache/*", "actions/cache/save@v4", true),
        ("actions/cache/*", "actions/cache2@v4", false),
        ("actions/cache/save", "actions/cache/save@v4", true),
        ("actions/cache/save", "actions/cache@v4", false),
        ("actions/checkout@v4", "actions/checkout@v4", true),
        ("actions/checkout@v4", "actions/checkout@v3", false),
        ("actions/checkout@v4", "actions/checkout@V4", false),
        ("actions/*@v4", "actions/cache@v4", true),
        ("actions/*@v4", "actions/cache@v5", false),
        ("actions/*@v*", "actions/cache@v5", true),
        ("actions/setup-*", "actions/setup-node@v4", true),
        ("actions/setup-*", "actions/checkout@v4", false),
        ("*/checkout", "actions/checkout@v4", true),
        ("*/checkout", "actions/checkout/sub@v4", false),
        ("*/checkout/*", "actions/checkout/sub@v4", true),
        ("octo/shared/.github/workflows/ci.yaml@v1", "octo/shared/.github/workflows/ci.yaml@v1", true),
        ("octo/shared/.github/workflows/*", "octo/shared/.github/workflows/ci.yaml@v1", true),
        (" actions/* ", "actions/checkout@v4", true),
        ("actions/*/", "actions/checkout@v4", true),
        ("", "actions/checkout@v4", false),
    ] {
        assert_eq!(UsesPattern::parse(pattern).matches(&UsesRef::parse(uses)), want, "{pattern:?} on {uses:?}");
    }
}

#[test]
fn config() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: octo/repo@v1\n";
    for (what, cfg, lines) in [
        ("no config does nothing", "", vec![]),
        ("enabled without a list does nothing", "rules:\n  forbidden-uses: error\n", vec![]),
        ("empty lists do nothing", "rules:\n  forbidden-uses: {allow: [], deny: []}\n", vec![]),
        ("allow", "rules:\n  forbidden-uses: {allow: ['actions/*']}\n", vec![7]),
        ("deny", "rules:\n  forbidden-uses: {deny: ['actions/*']}\n", vec![6]),
        ("deny wins", "rules:\n  forbidden-uses: {allow: ['*'], deny: ['octo/*']}\n", vec![7]),
        ("turned off", "rules:\n  forbidden-uses: {level: off, deny: ['*']}\n", vec![]),
        ("ref", "rules:\n  forbidden-uses: {allow: ['actions/checkout@v4', 'octo/repo@v2']}\n", vec![7]),
    ] {
        let got: Vec<usize> = lint(cfg, src).iter().map(|e| e.line).collect();
        assert_eq!(got, lines, "{what}");
    }
    for bad in [
        "rules:\n  forbidden-uses: {allow: 1}\n",
        "rules:\n  forbidden-uses: {allow: [1]}\n",
        "rules:\n  forbidden-uses: {allow: x}\n",
        "rules:\n  forbidden-uses: {nope: []}\n",
    ] {
        assert!(jactionlint_config::parse_config(bad.as_bytes()).is_err(), "{bad}");
    }
    // dynamic uses are not judged
    let src =
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: octo/repo@${{ inputs.ref }}\n";
    assert!(lint("rules:\n  forbidden-uses: {deny: ['*']}\n", src).is_empty());

    let msgs: Vec<String> = lint(
        "rules:\n  forbidden-uses: {allow: ['b/*', 'a/*', 'b/*']}\n",
        "on: push\njobs:\n  a:\n    uses: o/r/.github/workflows/w.yml@v1\n",
    )
    .into_iter()
    .map(|e| e.message)
    .collect();
    assert_eq!(
        msgs,
        [
            "reusable workflow \"o/r/.github/workflows/w.yml@v1\" is not allowed because it matches no pattern in the \"allow\" list of the \"forbidden-uses\" rule (\"a/*\", \"b/*\"). use an allowed one or add a pattern to the configuration"
        ]
    );
}

#[test]
fn images() {
    const WF: &str = "on: push
jobs:
  a:
    runs-on: ubuntu-latest
    container: node:20
    services:
      db:
        image: postgres:16
      cache:
        image: ghcr.io/my-org/cache:1
    steps:
      - uses: docker://alpine:3
      - uses: docker://registry.example.com/team/tool:2
      - run: docker run --rm busybox:1 true
";
    let tests: &[(&str, &str, &[&str])] = &[
        ("no list", "", &[]),
        (
            "deny a name",
            "    images-deny: [\"postgres\"]\n",
            &[
                "image of service \"db\" \"postgres:16\" is forbidden by pattern \"postgres\" in the \"images-deny\" list",
            ],
        ),
        (
            "deny a registry",
            "    images-deny: [\"ghcr.io/*\", \"docker.io/library/alpine\"]\n",
            &[
                "\"ghcr.io/my-org/cache:1\" is forbidden by pattern \"ghcr.io/*\"",
                "\"alpine:3\" is forbidden by pattern \"docker.io/library/alpine\"",
            ],
        ),
        (
            "deny a tag",
            "    images-deny: [\"node:20\"]\n",
            &["container image \"node:20\" is forbidden by pattern \"node:20\""],
        ),
        ("deny another tag of it", "    images-deny: [\"node:18\"]\n", &[]),
        (
            "allow only a registry",
            "    images-allow: [\"ghcr.io/my-org/*\", \"registry.example.com/*\"]\n",
            &[
                "container image \"node:20\" is not allowed",
                "image of service \"db\" \"postgres:16\" is not allowed",
                "image \"alpine:3\" is not allowed",
                "image of \"docker run\" \"busybox:1\" is not allowed",
            ],
        ),
        (
            "the deny list wins",
            "    images-allow: [\"*\"]\n    images-deny: [\"busybox\"]\n",
            &["image of \"docker run\" \"busybox:1\" is forbidden by pattern \"busybox\""],
        ),
        (
            "allow the library and the registries",
            "    images-allow: [\"docker.io/library/*\", \"ghcr.io/*\", \"registry.example.com/*\"]\n",
            &[],
        ),
    ];
    for (name, cfg, want) in tests {
        let got: Vec<String> = lint(&format!("rules:\n  forbidden-uses:\n    level: error\n{cfg}"), WF)
            .into_iter()
            .map(|e| e.message)
            .collect();
        assert_eq!(got.len(), want.len(), "{name}: {got:?}");
        for (g, w) in got.iter().zip(want.iter()) {
            assert!(g.contains(w), "{name}: want {w:?} in {g:?}");
        }
    }

    // expressions are not judged
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container: ${{ inputs.image }}\n    steps:\n      - run: docker run \"$IMAGE\"\n";
    assert!(lint("rules:\n  forbidden-uses:\n    level: error\n    images-allow: [\"ghcr.io/*\"]\n", src).is_empty());
    assert!(jactionlint_config::parse_config(b"rules:\n  forbidden-uses:\n    images-deny: [\"a b\"]\n").is_err());
}
