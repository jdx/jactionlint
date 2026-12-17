//! The tests of the rule: TestPitfallArtipacked of pitfalls_test.go, TestArtipackedFix of rule_policy_test.go and the
//! policy fixture of testdata.

use std::sync::Arc;

use super::*;
use crate::pass::Visitor;

fn lint(cfg: &str, src: &str) -> Vec<String> {
    let (_, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    lint_errs(cfg, src).into_iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
}

/// The findings of the rule, also for a workflow with syntax errors (`with:` without inputs).
fn lint_errs(cfg: &str, src: &str) -> Vec<jactionlint_core::Error> {
    let (w, _) = jactionlint_workflow::parse(src);
    let mut r = RuleArtipacked::new(Some(src.as_bytes()));
    r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    r.base.take_errs()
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

/// `TestArtipackedFix` (rule_policy_test.go), with the fixes applied by the engine of jactionlint-fix.
#[test]
fn artipacked_fix() {
    use jactionlint_fix::engine::{FixMode, apply_fixes};
    const H: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    const P: &str = "        with:\n          persist-credentials: false\n";
    // the source (after H), the fixed source ("" when no fix), and whether the fix is unsafe
    let tests: &[(&str, String, String, bool)] = &[
        ("no with", format!("{H}      - uses: actions/checkout@v4\n      - run: echo hi\n"), format!("{H}      - uses: actions/checkout@v4\n{P}      - run: echo hi\n"), false),
        (
            "uses with a trailing comment and keys after it",
            format!("{H}      - name: Checkout\n        uses: actions/checkout@v4 # v4\n        id: co\n"),
            format!("{H}      - name: Checkout\n        uses: actions/checkout@v4 # v4\n{P}        id: co\n"),
            false,
        ),
        (
            "with has inputs and a comment before the first",
            format!("{H}      - uses: actions/checkout@v4\n        with:\n          # the changelog needs history\n          fetch-depth: 0\n"),
            format!("{H}      - uses: actions/checkout@v4\n{P}          # the changelog needs history\n          fetch-depth: 0\n"),
            false,
        ),
        (
            "empty with",
            format!("{H}      - uses: actions/checkout@v4\n        with:\n      - run: echo hi\n"),
            format!("{H}      - uses: actions/checkout@v4\n{P}      - run: echo hi\n"),
            false,
        ),
        (
            "windows line endings",
            format!("{H}      - uses: actions/checkout@v4\n").replace('\n', "\r\n"),
            format!("{H}      - uses: actions/checkout@v4\n{P}").replace('\n', "\r\n"),
            false,
        ),
        (
            "no final newline",
            format!("{H}      - uses: actions/checkout@v4"),
            format!("{H}      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false"),
            false,
        ),
        (
            "a later git push next to an upload of the workspace makes it unsafe",
            format!("{H}      - uses: actions/checkout@v4\n      - run: git push origin HEAD\n      - uses: actions/upload-artifact@v4\n        with:\n          path: .\n"),
            format!("{H}      - uses: actions/checkout@v4\n{P}      - run: git push origin HEAD\n      - uses: actions/upload-artifact@v4\n        with:\n          path: .\n"),
            true,
        ),
        (
            "a later pushing action next to an upload of the workspace makes it unsafe",
            format!("{H}      - uses: actions/checkout@v4\n      - uses: stefanzweifel/git-auto-commit-action@v5\n      - uses: actions/upload-artifact@v4\n        with:\n          path: ${{{{ github.workspace }}}}\n"),
            format!("{H}      - uses: actions/checkout@v4\n{P}      - uses: stefanzweifel/git-auto-commit-action@v5\n      - uses: actions/upload-artifact@v4\n        with:\n          path: ${{{{ github.workspace }}}}\n"),
            true,
        ),
        (
            "git before the checkout does not matter",
            format!("{H}      - run: git push\n      - uses: actions/checkout@v4\n"),
            format!("{H}      - run: git push\n      - uses: actions/checkout@v4\n{P}"),
            false,
        ),
        ("flow step", format!("{H}      - {{uses: actions/checkout@v4}}\n"), format!("{H}      - {{with: {{persist-credentials: false}}, uses: actions/checkout@v4}}\n"), false),
        (
            "flow step with other keys",
            format!("{H}      - {{ name: co, uses: actions/checkout@v4, id: c }}\n"),
            format!("{H}      - {{ with: {{persist-credentials: false}}, name: co, uses: actions/checkout@v4, id: c }}\n"),
            false,
        ),
        (
            "flow step with a flow with",
            format!("{H}      - {{uses: actions/checkout@v4, with: {{fetch-depth: 0}}}}\n"),
            format!("{H}      - {{uses: actions/checkout@v4, with: {{persist-credentials: false, fetch-depth: 0}}}}\n"),
            false,
        ),
        (
            "flow step over several lines",
            format!("{H}      - {{\n          uses: actions/checkout@v4,\n          with: {{\n            # history\n            fetch-depth: 0,\n          }},\n        }}\n"),
            format!("{H}      - {{\n          uses: actions/checkout@v4,\n          with: {{\n            # history\n            persist-credentials: false, fetch-depth: 0,\n          }},\n        }}\n"),
            false,
        ),
        (
            "flow step in a flow sequence",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps: [{uses: actions/checkout@v4}]\n".to_string(),
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps: [{with: {persist-credentials: false}, uses: actions/checkout@v4}]\n".to_string(),
            false,
        ),
        (
            "multi-line flow with in a block step",
            format!("{H}      - uses: actions/checkout@v4\n        with: {{\n          fetch-depth: 0,\n          submodules: true\n        }}\n"),
            format!("{H}      - uses: actions/checkout@v4\n        with: {{\n          persist-credentials: false, fetch-depth: 0,\n          submodules: true\n        }}\n"),
            false,
        ),
        (
            "multi-line empty flow with",
            format!("{H}      - uses: actions/checkout@v4\n        with: {{\n        }}\n"),
            format!("{H}      - uses: actions/checkout@v4\n        with: {{ persist-credentials: false \n        }}\n"),
            false,
        ),
        ("flow step with an anchored with", format!("{H}      - {{uses: actions/checkout@v4, with: &w {{fetch-depth: 0}}}}\n"), String::new(), false),
        ("flow step whose first key is an anchor", format!("{H}      - {{&k uses: actions/checkout@v4}}\n"), String::new(), false),
        ("flow step with an empty with", format!("{H}      - {{uses: actions/checkout@v4, with: }}\n"), String::new(), false),
        (
            "flow with gets the entry first",
            format!("{H}      - uses: actions/checkout@v4\n        with: {{fetch-depth: 0}}\n"),
            format!("{H}      - uses: actions/checkout@v4\n        with: {{persist-credentials: false, fetch-depth: 0}}\n"),
            false,
        ),
        (
            "flow with and spaces",
            format!("{H}      - uses: actions/checkout@v4\n        with: {{ fetch-depth: 0 }}\n"),
            format!("{H}      - uses: actions/checkout@v4\n        with: {{ persist-credentials: false, fetch-depth: 0 }}\n"),
            false,
        ),
        (
            "empty flow with",
            format!("{H}      - uses: actions/checkout@v4\n        with: {{}}\n"),
            format!("{H}      - uses: actions/checkout@v4\n        with: {{ persist-credentials: false }}\n"),
            false,
        ),
        (
            "two checkouts",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          path: sub\n".to_string(),
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n          path: sub\n".to_string(),
            false,
        ),
    ];
    let cfg = "rules:\n  artipacked: error\n";
    for (name, src, want, unsafe_) in tests {
        let errs = lint_errs(cfg, src);
        assert!(!errs.is_empty(), "{name}: no artipacked error");
        if want.is_empty() {
            for e in &errs {
                assert!(e.fix.is_none(), "{name}: an unfixable finding must not carry a fix: {:?}", e.fix);
                let why = e.no_fix.as_ref().unwrap_or_else(|| panic!("{name}: an unfixable finding says why"));
                assert_eq!(why.code, jactionlint_core::NoFixCode::UnsupportedShape, "{name}");
                assert_eq!(why.reason, NO_FIX_REASON, "{name}");
            }
            continue;
        }
        for e in &errs {
            let f = e.fix.as_ref().unwrap_or_else(|| panic!("{name}: no fix: {:?}", e.no_fix));
            assert_eq!(f.unsafe_, *unsafe_, "{name}");
            assert_eq!(f.description, "Set persist-credentials: false", "{name}");
        }
        // a safe-only run applies safe fixes only
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
        if *unsafe_ {
            assert!(n == 0 && got == src.as_bytes(), "{name}: an unsafe fix was applied in safe mode");
        }
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
        assert_ne!(n, 0, "{name}: no fix was applied");
        let got = String::from_utf8(got).unwrap();
        assert_eq!(got, *want, "{name}");
        // linting the result is clean and fixing again changes nothing
        let again = lint_errs(cfg, &got);
        assert!(again.is_empty(), "{name}: the fixed source still has findings: {again:?}");
    }
}

/// A fix which does not hold once the file is parsed again is dropped for the reason, and the others stay.
#[test]
fn artipacked_fix_is_verified() {
    use fix::{InputFixer, StepMappings, index_step_mappings, with_input_edit};
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/checkout@v3\n";
    let errs = lint_errs("rules:\n  artipacked: error\n", src);
    assert_eq!(errs.len(), 2);
    assert!(errs.iter().all(|e| e.fix.is_some()), "{errs:?}");

    // the edits of the steps: the path from the document to each step
    let doc = jactionlint_fix::verify::parse_yaml_first(src.as_bytes()).unwrap();
    let mut steps = StepMappings::new();
    index_step_mappings(&doc.root, &mut Vec::new(), &mut steps);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[&(6, 15)].path, [0, 3, 1, 3, 0]);
    let (w, _) = jactionlint_workflow::parse(src);
    let w = w.unwrap();
    let Some(Exec::Action(a)) = &w.jobs.as_ref().unwrap()["j"].steps.as_ref().unwrap()[0].exec else { panic!() };
    let idx = crate::support::source::SourceIndex::new(src.as_bytes());
    let (edit, path) = with_input_edit(&steps, src.as_bytes(), &idx, a, "persist-credentials", "false").unwrap();
    assert_eq!(path, [0, 3, 1, 3, 0]);
    assert_eq!(edit.new_text, "\n        with:\n          persist-credentials: false");

    // without the source, no fix and no reason
    let mut f = InputFixer::new(None, NO_FIX_REASON);
    let mut base = RuleBase::new("artipacked", "");
    f.report(&mut base, "artipacked", a.uses.as_ref().unwrap().pos, "m".into(), a, ("k", "v"), "d".into(), false);
    f.verify(&mut base);
    assert!(base.errs()[0].fix.is_none() && base.errs()[0].no_fix.is_none());

    // a fix whose result does not have the input in the step is dropped by the check, and the others stay
    let Some(Exec::Action(b)) = &w.jobs.as_ref().unwrap()["j"].steps.as_ref().unwrap()[1].exec else { panic!() };
    let mut f = InputFixer::new(Some(src.as_bytes()), NO_FIX_REASON);
    let mut base = RuleBase::new("artipacked", "");
    // the value reads back as a, not 'a'
    f.report(&mut base, "artipacked", a.uses.as_ref().unwrap().pos, "m".into(), a, ("k", "'a'"), "d".into(), false);
    f.report(&mut base, "artipacked", b.uses.as_ref().unwrap().pos, "m".into(), b, ("k", "v"), "d".into(), false);
    assert!(base.errs().iter().all(|e| e.fix.is_some()));
    f.verify(&mut base);
    let errs = base.errs();
    assert!(errs[0].fix.is_none() && errs[0].no_fix.as_ref().unwrap().reason == NO_FIX_REASON, "{errs:?}");
    assert!(errs[1].fix.is_some() && errs[1].no_fix.is_none(), "{errs:?}");
    assert!(errs.iter().all(|e| e.kind == "artipacked"));
}

/// A fix that edits a node which an alias repeats elsewhere (the `with:` of the step, the step, or the steps of its
/// job, with an anchor that an alias names) would change the other place too: the other checkout would lose its
/// credential, which a later push of its job needs. There is no fix then, and an anchor elsewhere does not matter.
/// Not in v2, which fixed these.
#[test]
fn artipacked_fix_leaves_a_shared_node_alone() {
    const SHARED: &str = "YAML anchor and alias";
    const HEAD: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n";
    const PUSHER: &str = "  b:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests: &[(&str, String, &str)] = &[
        (
            "with: with an anchor",
            format!(
                "{HEAD}      - uses: actions/checkout@v4\n        with: &shared\n          fetch-depth: 0\n{PUSHER}      - uses: actions/checkout@v4\n        with: *shared\n      - run: git push\n"
            ),
            SHARED,
        ),
        (
            "flow with: with an anchor",
            format!(
                "{HEAD}      - uses: actions/checkout@v4\n        with: &shared {{fetch-depth: 0}}\n{PUSHER}      - uses: actions/checkout@v4\n        with: *shared\n      - run: git push\n"
            ),
            // flow_mapping_edit already refuses a flow mapping with an anchor
            "not written in a way",
        ),
        (
            "step with an anchor",
            format!(
                "{HEAD}      - &co\n        uses: actions/checkout@v4\n{PUSHER}      - *co\n      - run: git push\n"
            ),
            SHARED,
        ),
        (
            "steps with an anchor",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps: &steps\n      - uses: actions/checkout@v4\n  b:\n    runs-on: ubuntu-latest\n    steps: *steps\n".to_string(),
            SHARED,
        ),
        (
            "anchor elsewhere",
            format!(
                "{HEAD}      - uses: actions/checkout@v4\n        with:\n          fetch-depth: 0\n{PUSHER}      - uses: actions/checkout@v4\n        with: &other\n          persist-credentials: true\n      - uses: actions/checkout@v4\n        with: *other\n      - run: git push\n"
            ),
            "",
        ),
    ];
    for (name, src, want) in tests {
        let errs = lint_errs("rules:\n  artipacked: error\n", src);
        assert!(!errs.is_empty(), "{name}: no finding");
        for e in &errs {
            if want.is_empty() {
                assert!(e.fix.is_some(), "{name}: want a fix: {e:?}");
                continue;
            }
            assert!(e.fix.is_none(), "{name}: want no fix: {:?}", e.fix);
            let n = e.no_fix.as_ref().unwrap_or_else(|| panic!("{name}: no reason: {e:?}"));
            assert!(
                n.code == jactionlint_core::NoFixCode::UnsupportedShape && n.reason.contains(want),
                "{name}: reason {:?}",
                n.reason
            );
        }
    }
}
