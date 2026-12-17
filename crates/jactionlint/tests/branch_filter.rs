//! The tests of rule_branch_filter_test.go: the rule unmatched-branch-filter in real clones of new repositories,
//! through the linter, since what the rule reports depends on the ignores and on the rules a factory skipped.

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint::project::Project;
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::parse_config;
use jactionlint_workflow::git::is_git_redirecting_env;

const ID: &str = "unmatched-branch-filter";
const WF: &str = ".github/workflows/ci.yaml";
const JOBS: &str = "jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
const DEFAULT: &str = "profile: default\n";
const PEDANTIC: &str = "profile: default\nrules:\n  unmatched-branch-filter:\n    pedantic: true\n";

/// Whether git can be run; the tests say so and pass without it, as the Go tests skip.
fn has_git() -> bool {
    let ok = Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("git is not installed");
    }
    ok
}

/// A new empty directory.
fn new_dir(name: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = common::temp_dir(&format!("branch-filter-{name}-{}", N.fetch_add(1, Ordering::Relaxed)));
    d.to_string_lossy().into_owned()
}

/// `gitRun`: runs git in the directory (none for the working directory), without a hook of the global configuration
/// and without the variables of the environment which point git elsewhere.
fn git_run(dir: &str, args: &[&str]) {
    let hooks = format!("{}/no-hooks", new_dir("hooks"));
    let mut cmd = Command::new("git");
    cmd.args(["-c", &format!("core.hooksPath={hooks}")]);
    if !dir.is_empty() {
        cmd.args(["-C", dir]);
    }
    cmd.args(args);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_git_redirecting_env) {
            cmd.env_remove(name);
        }
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `branchRepo`: a repository whose default branch is `def` and which has the other branches too, cloned with the
/// arguments of git clone. It returns the root of the clone.
fn branch_repo(def: &str, branches: &[&str], clone_args: &[&str]) -> String {
    let src = new_dir("origin");
    let dst = format!("{}/clone", new_dir("clone"));
    git_run(&src, &["init", "-q", &format!("--initial-branch={def}")]);
    git_run(
        &src,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    for b in branches {
        git_run(&src, &["branch", b]);
    }
    let mut args = vec!["-c", "protocol.file.allow=always", "clone", "-q", "--no-local", "--origin", "origin"];
    args.extend_from_slice(clone_args);
    args.extend([src.as_str(), dst.as_str()]);
    git_run("", &args);
    dst
}

/// `lintBranchFilterWith`: lints the workflow written at `rel` in the clone at `root` with the configuration, and
/// returns the messages of the findings whose rule ID is one of `ids`.
fn lint_ids(opts: LinterOptions, root: &str, rel: &str, cfg: &str, workflow: &str, ids: &[&str]) -> Vec<String> {
    let p = format!("{root}/{rel}");
    std::fs::create_dir_all(Path::new(&p).parent().unwrap()).unwrap();
    std::fs::write(&p, workflow).unwrap();
    let cfg = parse_config(cfg.as_bytes()).unwrap();
    let opts = LinterOptions { working_dir: root.to_string(), config: Some(cfg), ..opts };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let project = Arc::new(Project::with_config(root, None));
    let errs = l.lint(&p, workflow.as_bytes(), Some(project)).unwrap();
    errs.into_iter().filter(|e| ids.contains(&e.id.as_str())).map(|e| e.message).collect()
}

/// `lintBranchFilter`: the messages of the rule for the workflow at `rel` in the clone at `root`.
fn lint_branch_filter(root: &str, rel: &str, cfg: &str, workflow: &str) -> Vec<String> {
    lint_ids(LinterOptions::default(), root, rel, cfg, workflow, &[ID])
}

/// Each message contains the part of the expectation at its index.
#[track_caller]
fn check(cfg: &str, got: &[String], want: &[&str]) {
    assert_eq!(got.len(), want.len(), "config {cfg:?}: got {} messages, want {}: {got:?}", got.len(), want.len());
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!(g.contains(w), "config {cfg:?}: message {i} is {g:?}, want it to contain {w:?}");
    }
}

/// `TestUnmatchedBranchFilter`.
#[test]
fn unmatched_branch_filter() {
    if !has_git() {
        return;
    }
    struct Case {
        name: &'static str,
        def: &'static str,
        branches: &'static [&'static str],
        on: &'static str,
        /// Parts of the messages, in order, without the option pedantic.
        want: &'static [&'static str],
        /// The same with the option pedantic.
        pedantic: &'static [&'static str],
    }
    let cases = [
        Case {
            name: "master in a repository whose default branch is main",
            def: "main",
            branches: &[],
            on: "on:\n  push:\n    branches: [master]\n  pull_request:\n    branches: [master]\n",
            want: &[
                r#"the entry "master" of "branches" names no branch of the repository, whose default branch is "main", so "push" never starts the workflow for "main". replace "master" with "main""#,
                r#"so "pull_request" never starts the workflow for "main""#,
            ],
            pedantic: &[r#""push" never starts"#, r#""pull_request" never starts"#],
        },
        Case {
            name: "main in a repository whose default branch is master",
            def: "master",
            branches: &[],
            on: "on:\n  pull_request_target:\n    branches: [main]\n  merge_group:\n    branches: [main]\n",
            want: &[
                r#"the entry "main" of "branches" names no branch of the repository, whose default branch is "master", so "pull_request_target" never starts"#,
                r#"so "merge_group" never starts the workflow for "master""#,
            ],
            pedantic: &[r#""pull_request_target" never starts"#, r#""merge_group" never starts"#],
        },
        Case {
            name: "master next to an entry that matches the default branch",
            def: "main",
            branches: &[],
            on: "on:\n  push:\n    branches: [main, master]\n  pull_request:\n    branches: ['ma*', master]\n",
            want: &[],
            pedantic: &[
                r#"the entry "master" of "branches" names no branch of the repository, so it matches nothing"#,
                r#""master" of "branches" names no branch"#,
            ],
        },
        Case {
            name: "a negation may match the default branch",
            def: "main",
            branches: &[],
            on: "on:\n  push:\n    branches: ['**', '!release/**', master]\n",
            want: &[],
            pedantic: &[r#""master" of "branches" names no branch of the repository, so it matches nothing"#],
        },
        Case {
            name: "master which is a branch too",
            def: "main",
            branches: &["master"],
            on: "on:\n  push:\n    branches: [master]\n",
            want: &[],
            pedantic: &[],
        },
        Case {
            name: "a stale branch other than the default ones",
            def: "main",
            branches: &["develop"],
            on: "on:\n  push:\n    branches: [develop, devel]\n",
            want: &[],
            pedantic: &[
                r#"the entry "devel" of "branches" names no branch of the repository, so it matches nothing. the branch may have been renamed or deleted"#,
            ],
        },
        Case {
            name: "branches-ignore",
            def: "main",
            branches: &[],
            on: "on:\n  push:\n    branches-ignore: [master, gh-pages]\n",
            want: &[],
            pedantic: &[
                r#"the entry "master" of "branches-ignore" names no branch of the repository, so it ignores nothing"#,
                r#""gh-pages" of "branches-ignore""#,
            ],
        },
        Case {
            name: "wildcards and expressions are not looked at",
            def: "main",
            branches: &[],
            on: "on:\n  push:\n    branches: ['release/**', 'v[0-9]', 'feature-?', 'mast*']\n",
            want: &[],
            pedantic: &[],
        },
        Case {
            name: "workflow_run filters the branches of other runs",
            def: "main",
            branches: &[],
            on: "on:\n  workflow_run:\n    workflows: [CI]\n    branches: [master]\n",
            want: &[],
            pedantic: &[],
        },
        Case {
            name: "a nested branch name",
            def: "main",
            branches: &["release/v1"],
            on: "on:\n  push:\n    branches: [release/v1, release/v2]\n",
            want: &[],
            pedantic: &[r#""release/v2" of "branches""#],
        },
    ];
    for tc in cases {
        let root = branch_repo(tc.def, tc.branches, &[]);
        for (cfg, want) in [(DEFAULT, tc.want), (PEDANTIC, tc.pedantic)] {
            let got = lint_branch_filter(&root, WF, cfg, &format!("{}{JOBS}", tc.on));
            check(&format!("{}: {cfg}", tc.name), &got, want);
        }
    }
}

const ON_MASTER: &str =
    "on:\n  push:\n    branches: [master]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

/// `TestUnmatchedBranchFilterNeedsEveryBranch`: the rule says nothing when the clone may not know every branch of the
/// repository, or when the file is not a workflow of the repository.
#[test]
fn needs_every_branch() {
    if !has_git() {
        return;
    }
    // A single-branch clone
    let root = branch_repo("main", &["master"], &["--single-branch"]);
    check("single-branch clone", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);

    // No default branch of origin
    let root = branch_repo("main", &[], &[]);
    git_run(&root, &["remote", "set-head", "origin", "-d"]);
    check("no default branch of origin", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);

    // No remote
    let root = new_dir("no-remote");
    git_run(&root, &["init", "-q", "--initial-branch=main"]);
    check("no remote", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);

    // Not a workflow of the repository
    let root = branch_repo("main", &[], &[]);
    for rel in ["testdata/.github/workflows/ci.yaml", ".github/workflows/nested/ci.yaml"] {
        check(rel, &lint_branch_filter(&root, rel, PEDANTIC, ON_MASTER), &[]);
    }

    // An escaped key
    let root = branch_repo("main", &[], &[]);
    let got = lint_branch_filter(
        &root,
        WF,
        DEFAULT,
        "on:\n  push:\n    \"br\\u0061nches\": [master]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    assert_eq!(got.len(), 1, "an escaped key: want one finding, got {got:?}");

    // A negative refspec
    let root = branch_repo("main", &["master"], &[]);
    git_run(&root, &["config", "--add", "remote.origin.fetch", "^refs/heads/master"]);
    git_run(&root, &["update-ref", "-d", "refs/remotes/origin/master"]);
    check("a negative refspec", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);

    // The remote-tracking branch of the default branch was pruned
    let root = branch_repo("main", &[], &[]);
    git_run(&root, &["update-ref", "-d", "refs/remotes/origin/main"]);
    git_run(&root, &["branch", "-q", "-m", "main", "local"]);
    check("the default branch was pruned", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);

    // The default branch was pruned but a local branch has its name
    let root = branch_repo("main", &[], &[]);
    git_run(&root, &["update-ref", "-d", "refs/remotes/origin/main"]);
    check("a local branch has the pruned name", &lint_branch_filter(&root, WF, PEDANTIC, ON_MASTER), &[]);
}

const ON_IGNORED: &str = "on:\n  push:\n    branches: [master] # jactionlint ignore=unmatched-branch-filter\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

/// The findings of unused-ignore and of the rule for `ON_IGNORED` in the clone.
fn unused_ignores(root: &str, opts: LinterOptions) -> Vec<String> {
    lint_ids(opts, root, WF, "profile: default\nrules:\n  unused-ignore: error\n", ON_IGNORED, &["unused-ignore", ID])
}

/// `TestUnmatchedBranchFilterIgnoreSurvivesAClone`: an ignore comment which suppresses a finding in a full clone is not
/// reported as unused in a clone that cannot say which branches the repository has, such as the checkout of a CI job.
#[test]
fn ignore_survives_a_clone() {
    if !has_git() {
        return;
    }
    let full = branch_repo("main", &[], &[]);
    check("full clone", &unused_ignores(&full, LinterOptions::default()), &[]);
    let ci = branch_repo("main", &[], &[]);
    git_run(&ci, &["remote", "set-head", "origin", "-d"]);
    check("clone without origin/HEAD", &unused_ignores(&ci, LinterOptions::default()), &[]);
}
