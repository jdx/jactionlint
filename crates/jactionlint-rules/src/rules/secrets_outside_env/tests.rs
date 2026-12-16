//! The tests of rule_secrets_outside_env_test.go and rule_secrets_outside_env_call_test.go.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::rule::RuleEnv;
use crate::rules::triggers_test::{config, lines, lint};

const JOB: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

/// `TestSecretsOutsideEnv`.
#[test]
fn secrets_outside_env() {
    let step = |env: &str| {
        format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n{env}")
    };
    let cfg = || Some(config("rules:\n  secrets-outside-env: {level: error, allow: [Coverage_Token]}\n"));
    let call = "on: push\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n";
    for (what, src, want) in [
        ("outside", step("          X: ${{ secrets.A }}\n"), vec![8]),
        ("once per use", step("          X: ${{ secrets.A }} ${{ secrets.B || secrets['C'] }}\n"), vec![8, 8, 8]),
        ("github token", step("          X: ${{ secrets.GITHUB_TOKEN }}\n"), vec![]),
        ("allowed", step("          X: ${{ secrets.COVERAGE_TOKEN }}\n"), vec![]),
        (
            "environment",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: prod\n    steps:\n      - run: echo ${{ secrets.A }}\n".into(),
            vec![],
        ),
        (
            "environment mapping",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    environment:\n      name: prod\n    steps:\n      - run: echo ${{ secrets.A }}\n".into(),
            vec![],
        ),
        (
            "with of an action",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: octo/repo@v1\n        with:\n          token: ${{ secrets.A }}\n".into(),
            vec![8],
        ),
        (
            "reusable workflow",
            "on: workflow_call\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ secrets.A }}\n".into(),
            vec![],
        ),
        (
            "reusable workflow mapping",
            "on:\n  workflow_call:\n    inputs: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ secrets.A }}\n".into(),
            vec![],
        ),
        (
            "reusable workflow which also has other triggers",
            "on: [push, workflow_call]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ secrets.A }}\n".into(),
            vec![6],
        ),
        (
            "matrix row",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        t: [\"${{ secrets.A }}\"]\n    steps:\n      - run: echo\n".into(),
            vec![7],
        ),
        (
            "matrix include",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        include:\n          - t: ${{ secrets.A }}\n    steps:\n      - run: echo\n".into(),
            vec![8],
        ),
        (
            "timeout",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: ${{ secrets.A }}\n    steps:\n      - run: echo\n".into(),
            vec![5],
        ),
        ("workflow level env is not a job", format!("on: push\nenv:\n  X: ${{{{ secrets.A }}}}\njobs:\n  a:\n{JOB}"), vec![]),
        ("job calling a workflow", format!("{call}    secrets:\n      s: ${{{{ secrets.A }}}}\n"), vec![6]),
        (
            "job calling a workflow with an allowed secret",
            format!("{call}    secrets:\n      s: ${{{{ secrets.Coverage_Token }}}}\n"),
            vec![],
        ),
        ("job calling a workflow with the token", format!("{call}    secrets:\n      s: ${{{{ secrets.GITHUB_TOKEN }}}}\n"), vec![]),
        ("job calling a workflow with inherit", format!("{call}    secrets: inherit\n"), vec![]),
        (
            "job calling a workflow with several secrets",
            format!("{call}    secrets:\n      s: ${{{{ secrets.A }}}}\n      t: ${{{{ secrets.B }}}}\n"),
            vec![6, 7],
        ),
        ("job calling a workflow without secrets", format!("{call}    with:\n      x: 1\n"), vec![]),
    ] {
        assert_eq!(lines(&lint(&[&FACTORY], cfg(), &src), ID), want, "{what}");
    }
}

/// `TestSecretsOutsideEnvCallSitesAreTheSecretsMapping`.
#[test]
fn call_sites_are_the_secrets_mapping() {
    let cfg = || Some(config("rules:\n  secrets-outside-env: warn\n"));
    let call = |body: &str| format!("on: push\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n{body}");
    for (name, src, want) in [
        ("a secret under secrets", call("    secrets:\n      s: ${{ secrets.A }}\n"), vec!["A"]),
        ("inherit with a secret in if", call("    if: ${{ secrets.A != '' }}\n    secrets: inherit\n"), vec![]),
        ("inherit with a secret in with", call("    with:\n      x: ${{ secrets.A }}\n    secrets: inherit\n"), vec![]),
        (
            "a secret in with next to secrets",
            call("    with:\n      x: ${{ secrets.B }}\n    secrets:\n      s: ${{ secrets.A }}\n"),
            vec!["A"],
        ),
        (
            "a secret in the name",
            call("    name: ${{ secrets.B }}\n    secrets:\n      s: ${{ secrets.A }}\n"),
            vec!["A"],
        ),
        (
            "a secret in the strategy",
            call(
                "    strategy:\n      matrix:\n        k: [\"${{ secrets.B }}\"]\n    secrets:\n      s: ${{ secrets.A }}\n",
            ),
            vec!["A"],
        ),
        (
            "two secrets under secrets",
            call("    secrets:\n      s: ${{ secrets.A }}\n      t: ${{ secrets.B }}\n"),
            vec!["A", "B"],
        ),
        ("the token under secrets", call("    secrets:\n      s: ${{ secrets.GITHUB_TOKEN }}\n"), vec![]),
    ] {
        let mut got = Vec::new();
        for e in lint(&[&FACTORY], cfg(), &src) {
            assert!(e.message.contains("is passed to a reusable workflow"), "{name}: {}", e.message);
            got.push(e.message.split('"').nth(1).unwrap().to_string());
        }
        assert_eq!(got, want, "{name}");
    }
}

/// A local callee which reads the secret only in jobs with an environment (secrets_outside_env_callee_environment of
/// testdata/projects).
fn lint_with_callee(src: &str) -> Vec<usize> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let root: PathBuf = std::env::temp_dir().join(format!(
        "jactionlint-secrets-outside-env-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let wf = root.join(".github/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("callee.yaml"),
        "on: workflow_call\njobs:\n  j:\n    runs-on: ubuntu-latest\n    environment: prod\n    steps:\n      - run: echo ${{ secrets.TOKEN }}\n",
    )
    .unwrap();
    let root_s = root.to_str().unwrap().to_string();
    let (w, _) = jactionlint_workflow::parse(src);
    let cfg = Arc::new(config("rules:\n  secrets-outside-env: error\n"));
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), ".");
    env.config = Some(cfg.clone());
    env.local_reusable_workflows = Arc::new(LocalReusableWorkflowCache::new(&root_s, &root_s, None));
    let mut rules = (FACTORY.new)(&mut env);
    rules[0].base_mut().set_config(cfg);
    let mut v = crate::pass::Visitor::new();
    v.add_pass(rules[0].as_mut());
    v.visit(&w.unwrap()).unwrap();
    let got: Vec<usize> = rules[0].base_mut().take_errs().iter().map(|e| e.line).collect();
    let _ = std::fs::remove_dir_all(&root);
    got
}

#[test]
fn callee_reads_in_env_only() {
    let src = "on: push\njobs:\n  a:\n    uses: ./.github/workflows/callee.yaml\n    secrets:\n      token: ${{ secrets.TOKEN }}\n      other: ${{ secrets.TOKEN }}\n  b:\n    uses: ./.github/workflows/callee.yaml\n    secrets:\n      TOKEN: x${{ secrets.TOKEN }}\n";
    // The same-name mapping is protected by the environment of the callee; another name or a transformed value is not
    assert_eq!(lint_with_callee(src), [7, 11]);
}

/// An alias gives the value of `OTHER` the position and the text of the value of `TOKEN`; it is still checked with
/// its own key, as v2 does, and reported (at the position of the anchor).
#[test]
fn aliased_secret_keeps_its_key() {
    let src = "on: push\njobs:\n  a:\n    uses: ./.github/workflows/callee.yaml\n    secrets:\n      TOKEN: &t ${{ secrets.TOKEN }}\n      OTHER: *t\n";
    assert_eq!(lint_with_callee(src), [6]);
}
