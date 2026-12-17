//! The tests of rule_deprecated_node_runtime_test.go.

use std::sync::Arc;

use super::*;
use crate::pass::Visitor;

const ENABLED: &str = "rules:\n  deprecated-node-runtime: warning\n";

fn run(cfg: &str, w: Workflow) -> Vec<(usize, String)> {
    let mut r = RuleDeprecatedNodeRuntime::new();
    r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w).unwrap();
    let mut errs: Vec<_> = r.base.take_errs().into_iter().map(|e| (e.line, e.message)).collect();
    errs.sort();
    errs
}

fn lint_workflow(cfg: &str, src: &str) -> Vec<(usize, String)> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    run(cfg, w.unwrap())
}

fn lint_action(cfg: &str, src: &str) -> Vec<(usize, String)> {
    let (w, errs) = jactionlint_workflow::parse_action(src);
    assert!(errs.is_empty(), "{errs:?}");
    run(cfg, w.unwrap())
}

#[test]
fn in_action_metadata() {
    const HEAD: &str = "name: x\ndescription: x\nruns:\n  using: ";
    for (name, src, want) in [
        ("node20", format!("{HEAD}node20\n  main: index.js\n"), 1),
        ("node20 in capitals, which the runner accepts", format!("{HEAD}NODE20\n  main: index.js\n"), 1),
        ("node16", format!("{HEAD}node16\n  main: index.js\n"), 1),
        ("node12", format!("{HEAD}node12\n  main: index.js\n"), 1),
        ("node24 is the runtime that runners have", format!("{HEAD}node24\n  main: index.js\n"), 0),
        ("a future runtime", format!("{HEAD}node26\n  main: index.js\n"), 0),
        ("composite", format!("{HEAD}composite\n  steps:\n    - run: echo\n      shell: bash\n"), 0),
        ("docker", format!("{HEAD}docker\n  image: docker://alpine:3\n"), 0),
    ] {
        let found = lint_action(ENABLED, &src);
        assert_eq!(found.len(), want, "{name}: {found:?}");
        if want > 0 {
            assert_eq!(found[0].0, 4, "{name}");
        }
    }
    let found = lint_action(ENABLED, &format!("{HEAD}node20\n  main: index.js\n"));
    assert_eq!(
        found[0].1,
        "\"runs.using\" of this action is \"node20\", but Node.js 20 was removed from GitHub Actions on 2026-09-23, so the runner runs the action on Node.js 24 instead of the runtime it declares. declare \"node24\" and test the action on Node.js 24 (GitHub Enterprise Server and old self-hosted runners may still need the old name)"
    );
}

/// `TestDeprecatedNodeRuntimeIsPedantic`: the rule reports only when it is enabled.
#[test]
fn is_pedantic() {
    let src = "name: x\ndescription: x\nruns:\n  using: node20\n  main: index.js\n";
    for cfg in ["profile: correctness\n", "profile: default\n", ""] {
        assert!(lint_action(cfg, src).is_empty(), "{cfg:?}");
    }
    assert_eq!(lint_action("profile: pedantic\n", src).len(), 1);
}

fn lint_steps(steps: &str) -> Vec<(usize, String)> {
    let src = format!(
        "on: push\npermissions: {{}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n{steps}"
    );
    lint_workflow(ENABLED, &src)
}

#[test]
fn of_popular_actions() {
    const SHA: &str = "11bd71901bbe5b1630ceea73d27597364c9af683";
    let sha = format!("actions/checkout@{SHA}");
    let tests: Vec<(&str, String, &str, &str)> = vec![
        (
            "a node20 major",
            "actions/checkout@v4".into(),
            r#"update the action to "actions/checkout@v5" or newer, which declares "node24""#,
            "",
        ),
        (
            "a full version of a node20 major",
            "actions/checkout@v4.2.2".into(),
            r#"(checked as "actions/checkout@v4", the major version of the tag)"#,
            "",
        ),
        (
            "a commit with a version comment",
            format!("{sha} # v4.2.2"),
            r##"the version comment "# v4.2.2" says so"##,
            "",
        ),
        (
            "an action in a subdirectory",
            "actions/cache/restore@v4".into(),
            r#""actions/cache/restore@v5" or newer"#,
            "",
        ),
        (
            "a newer major which is also node20 is skipped",
            "actions/download-artifact@v5".into(),
            r#""actions/download-artifact@v7" or newer"#,
            "",
        ),
        (
            "a path of the CodeQL action",
            "github/codeql-action/analyze@v3".into(),
            r#""github/codeql-action/analyze@v4" or newer"#,
            "",
        ),
        (
            "a key which is not a major version",
            "actions/download-artifact@v3-node20".into(),
            r#"update the action to a release that declares "node24""#,
            "or newer",
        ),
        ("the node24 major", "actions/checkout@v5".into(), "", ""),
        ("the latest major", "actions/checkout@v7".into(), "", ""),
        ("a runtime older than node20 is outdated-action-runner's", "actions/checkout@v3".into(), "", ""),
        ("a commit without a version comment", sha.clone(), "", ""),
        ("a branch", "actions/checkout@main".into(), "", ""),
        ("an action that is not known", "someone/unknown-action@v1".into(), "", ""),
        ("a local action", "./.github/actions/setup".into(), "", ""),
        ("a docker image", "docker://alpine:3".into(), "", ""),
    ];
    for (name, uses, want, not_in) in tests {
        let found = lint_steps(&format!("      - uses: {uses}\n"));
        if want.is_empty() {
            assert!(found.is_empty(), "{name}: {found:?}");
            continue;
        }
        assert!(found.len() == 1 && found[0].1.contains(want), "{name}: want {want:?}, got {found:?}");
        if !not_in.is_empty() {
            assert!(!found[0].1.contains(not_in), "{name}: {found:?}");
        }
        assert_eq!(found[0].0, 8, "{name}");
    }
}

#[test]
fn in_composite_steps() {
    let src = "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - uses: actions/setup-node@v4\n";
    let found = lint_action(ENABLED, src);
    assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [6], "{found:?}");
}

#[test]
fn environment_variables() {
    let tests: &[(&str, &str, &[usize])] = &[
        (
            "workflow env",
            "on: push\nenv:\n  ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[3],
        ),
        (
            "job env",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: true\n    steps:\n      - run: echo\n",
            &[6],
        ),
        (
            "step env",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: 'true'\n",
            &[8],
        ),
        (
            "both at once",
            "on: push\nenv:\n  FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: true\n  ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION: true\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[3, 4],
        ),
        (
            "the value does not matter",
            "on: push\nenv:\n  ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION: false\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[3],
        ),
        (
            "another variable",
            "on: push\nenv:\n  FORCE_COLOR: 1\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[],
        ),
        (
            "a name that only contains it",
            "on: push\nenv:\n  MY_FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: 1\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[],
        ),
        (
            "an env made of an expression",
            "on: push\nenv: ${{ fromJSON(vars.ENV) }}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            &[],
        ),
        (
            "the env of a container",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container:\n      image: alpine:3\n      env:\n        FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: true\n    steps:\n      - run: echo\n",
            &[],
        ),
        (
            "the name in a script is not an env",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo FORCE_JAVASCRIPT_ACTIONS_TO_NODE24=true\n",
            &[],
        ),
    ];
    for (name, src, want) in tests {
        let lines: Vec<usize> = lint_workflow(ENABLED, src).into_iter().map(|f| f.0).collect();
        assert_eq!(lines, *want, "{name}");
    }
}

#[test]
fn environment_variables_in_composite_steps() {
    let src = "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n      env:\n        FORCE_JAVASCRIPT_ACTIONS_TO_NODE24: true\n";
    let found = lint_action(ENABLED, src);
    assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [9]);
}

#[test]
fn ignores_workflows() {
    let src = "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo using node20\n";
    assert!(lint_workflow(ENABLED, src).is_empty());
}

/// `TestPopularActionRuntimesData`.
#[test]
fn popular_action_runtimes_data() {
    use jactionlint_data::popular_actions::{is_outdated_popular_action, popular_action, popular_action_runtimes};
    let node = Regex::new(r"^node[0-9]+$").unwrap();
    for (spec, rt) in popular_action_runtimes() {
        assert!(popular_action(spec).is_some(), "{spec} has a runtime but no metadata");
        assert!(!is_outdated_popular_action(spec), "{spec} is outdated and has a runtime");
        assert!(node.is_match(rt), "{spec} has the runtime {rt:?}");
    }
    for (spec, want) in [
        ("actions/checkout@v4", "node20"),
        ("actions/checkout@v5", "node24"),
        ("github/codeql-action/init@v3", "node20"),
    ] {
        assert_eq!(popular_action_runtime(spec), Some(want), "{spec}");
    }
}
