//! The tests of the rule: TestPitfallArtipacked of pitfalls_test.go and the policy fixture of testdata.

use std::sync::Arc;

use super::*;
use crate::pass::Visitor;

fn lint(cfg: &str, src: &str) -> Vec<String> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleArtipacked::new();
    r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs().into_iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
}

/// zizmor#1098 and #1043: a checkout whose credential a later push uses, and the first version of the action.
#[test]
fn pitfalls() {
    const UP: &str = "      - uses: actions/upload-artifact@v4\n        with:\n          path: .\n";
    let tests: &[(&str, &str, bool, usize)] = &[
        ("plain", "      - uses: actions/checkout@v4\n", false, 1),
        ("a later push", "      - uses: actions/checkout@v4\n      - run: git push origin HEAD\n", false, 0),
        (
            "a later push in a longer script",
            "      - uses: actions/checkout@v4\n      - run: |\n          git add .\n          git commit -m x\n          git push\n",
            false,
            0,
        ),
        (
            "a later pushing action",
            "      - uses: actions/checkout@v4\n      - uses: stefanzweifel/git-auto-commit-action@v5\n",
            false,
            0,
        ),
        (
            "a push before the checkout does not count",
            "      - run: git push\n      - uses: actions/checkout@v4\n",
            false,
            1,
        ),
        ("a commit alone is no push", "      - uses: actions/checkout@v4\n      - run: git commit -am x\n", false, 1),
        (
            "a push and an upload of the workspace",
            "      - uses: actions/checkout@v4\n      - run: git push\n",
            true,
            1,
        ),
        (
            "a push and an upload of dist",
            "      - uses: actions/checkout@v4\n      - run: git push\n      - uses: actions/upload-artifact@v4\n        with:\n          path: dist\n",
            false,
            0,
        ),
        ("checkout v1 has no such input", "      - uses: actions/checkout@v1\n", false, 0),
        ("checkout v1.0.0", "      - uses: actions/checkout@v1.0.0\n", false, 0),
        ("checkout v2", "      - uses: actions/checkout@v2\n", false, 1),
        (
            "a push that never runs",
            "      - uses: actions/checkout@v4\n      - if: false\n        run: git push\n",
            false,
            1,
        ),
        (
            "a push that runs next to one that does not",
            "      - uses: actions/checkout@v4\n      - if: false\n        run: git push\n      - run: git push\n",
            false,
            0,
        ),
        (
            "checkout v1 pinned to a commit",
            "      - uses: actions/checkout@544eadc6bf3d226fd7a7a9f0dc5b5bf7ca0675b9 # v1\n",
            false,
            0,
        ),
        (
            "checkout v1.0.0 pinned to a commit",
            "      - uses: actions/checkout@544eadc6bf3d226fd7a7a9f0dc5b5bf7ca0675b9 # v1.0.0\n",
            false,
            0,
        ),
        ("checkout v5", "      - uses: actions/checkout@v5\n", false, 1),
        ("checkout v6 keeps the credential out of the workspace", "      - uses: actions/checkout@v6\n", false, 0),
        ("checkout v6.0.2", "      - uses: actions/checkout@v6.0.2\n", false, 0),
        ("checkout v10", "      - uses: actions/checkout@v10\n", false, 0),
        ("checkout v6 and an upload of the workspace", "      - uses: actions/checkout@v6\n", true, 0),
        (
            "checkout v6 pinned to a commit",
            "      - uses: actions/checkout@de0fac2e4500dabe0009e67214ff5f5447ce83dd # v6.0.2\n",
            false,
            0,
        ),
        (
            "checkout v5 pinned to a commit",
            "      - uses: actions/checkout@93cb6efe18208431cddfb8368fd83d5badbf9bfd # v5.0.1\n",
            false,
            1,
        ),
        (
            "checkout v4 pinned to a commit",
            "      - uses: actions/checkout@544eadc6bf3d226fd7a7a9f0dc5b5bf7ca0675b9 # v4.1.0\n",
            false,
            1,
        ),
    ];
    for (what, steps, up, want) in tests {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-24.04\n    steps:\n{steps}{}",
            if *up { UP } else { "" }
        );
        assert_eq!(lint("rules:\n  artipacked: error\n", &src).len(), *want, "{what}");
    }
}

/// testdata/policy/artipacked.yaml with its configuration gives the findings of its .out file.
#[test]
fn policy_fixture() {
    let dir = format!("{}/../../testdata/policy", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(format!("{dir}/artipacked.yaml")).unwrap();
    let cfg = std::fs::read_to_string(format!("{dir}/artipacked.cfg.yaml")).unwrap();
    let want: Vec<String> = std::fs::read_to_string(format!("{dir}/artipacked.out"))
        .unwrap()
        .lines()
        .map(|l| l.strip_prefix("test.yaml:").unwrap().to_string())
        .collect();
    assert_eq!(lint(&cfg, &src), want);
}

#[test]
fn script_runs_splits_commands() {
    let run = |script: &str, shell: Option<&str>| {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n{}\n{}",
            script.lines().map(|l| format!("          {l}")).collect::<Vec<_>>().join("\n"),
            shell.map_or(String::new(), |s| format!("        shell: {s}\n"))
        );
        let (w, _) = jactionlint_workflow::parse(&src);
        let w = w.unwrap();
        let Some(Exec::Run(e)) = &w.jobs.as_ref().unwrap()["j"].steps.as_ref().unwrap()[0].exec else { panic!() };
        script_runs(e, git_push_re())
    };
    assert!(run("git push", None));
    assert!(!run("echo 'run git push by hand'", None));
    assert!(!run("# git push", None));
    assert!(run("bash -c 'git push'", None));
    assert!(run("echo 'git push'", Some("pwsh")));
}
