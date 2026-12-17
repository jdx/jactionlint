//! The cases of action_graph_test.go and action_dirs_test.go.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A temporary directory, removed when dropped.
pub(crate) struct TempDir(String);

impl TempDir {
    pub(crate) fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "jactionlint-workflow-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir(p.to_string_lossy().to_string())
    }

    pub(crate) fn path(&self) -> &str {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

/// `copyActionFixture`: copies testdata/actions/<name> to a temporary directory. The directory "github" becomes
/// ".github", and config.yaml is not copied.
pub(crate) fn copy_action_fixture(name: &str) -> TempDir {
    fn copy(src: &Path, dst: &Path, top: bool) {
        for e in fs::read_dir(src).unwrap() {
            let e = e.unwrap();
            let mut n = e.file_name().to_string_lossy().to_string();
            if top && n == "config.yaml" {
                continue;
            }
            if top && n == "github" {
                n = ".github".to_string();
            }
            let out = dst.join(&n);
            if e.file_type().unwrap().is_dir() {
                fs::create_dir_all(&out).unwrap();
                copy(&e.path(), &out, false);
            } else {
                fs::copy(e.path(), out).unwrap();
            }
        }
    }
    let dir = TempDir::new();
    copy(&testdata().join("actions").join(name), Path::new(dir.path()), true);
    dir
}

/// `writeTree`.
pub(crate) fn write_tree(root: &str, files: &[(&str, &str)]) {
    for (p, c) in files {
        let full = Path::new(root).join(p);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, c).unwrap();
    }
}

fn caller_names(c: &ActionCallers) -> Vec<&str> {
    c.callers.iter().map(|cl| cl.workflow.as_str()).collect()
}

#[test]
fn call_graph_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CallGraph>();
    assert_send_sync::<Workflow>();
}

#[test]
fn action_callers_several_workflows() {
    let root = copy_action_fixture("callers");
    let g = CallGraph::new(root.path());
    let c = g.callers_of(".github/actions/setup");
    assert_eq!(
        caller_names(&c),
        [".github/workflows/ci.yaml", ".github/workflows/pr.yaml", ".github/workflows/release.yaml"]
    );
    let (cl, trigger) = c.dangerous().unwrap();
    assert_eq!((cl.workflow.as_str(), trigger), (".github/workflows/pr.yaml", "pull_request_target"));
    assert!(c.runs_on("release").is_some(), "release.yaml runs on release");
    assert!(c.runs_on("schedule").is_none(), "no workflow runs on schedule");
    let d = c.describe();
    assert!(d.contains("pr.yaml and 2 other") && d.contains("\"pull_request_target\""), "{d}");
    assert_eq!(
        d,
        "called from .github/workflows/pr.yaml and 2 other workflow(s), which runs on \"pull_request_target\""
    );
    // The steps which call the action directly
    assert_eq!(c.callers[0].calls.len(), 1);
    assert_eq!(c.callers[0].calls[0].uses.as_ref().unwrap().value, "./.github/actions/setup");

    let only = g.callers_of(".github/actions/pr-only");
    assert_eq!(caller_names(&only), [".github/workflows/pr.yaml"]);

    let none = g.callers_of(".github/actions/unused");
    assert!(!none.known() && none.events().is_empty(), "nothing calls the action: {none:?}");
    assert!(none.describe().contains("no local workflow calls this action"), "{}", none.describe());
    assert!(Arc::ptr_eq(&g.callers_of(".github/actions/setup"), &c), "callers must be memoized");
    assert!(Arc::ptr_eq(&g.callers_of("./.github/actions/setup/"), &c), "the directory is cleaned");
}

#[test]
fn action_callers_through_reusable_workflow_and_cycles() {
    let root = copy_action_fixture("nested");
    let g = CallGraph::new(root.path());
    for dir in [".github/actions/inner", ".github/actions/outer"] {
        let c = g.callers_of(dir);
        assert_eq!(caller_names(&c), [".github/workflows/release.yaml"], "{dir}");
        assert_eq!(c.callers[0].events.len(), 1, "{dir}: events of release.yaml");
        assert!(c.callers[0].calls.is_empty(), "{dir}: called through another node");
    }
    // outer is reached through the reusable workflow; inner through outer as well
    assert_eq!(g.callers_of(".github/actions/outer").callers[0].via, [".github/workflows/build.yaml"]);
    assert_eq!(
        g.callers_of(".github/actions/inner").callers[0].via,
        [".github/workflows/build.yaml", ".github/actions/outer"]
    );
    let c = g.callers_of(".github/actions/inner");
    assert_eq!(
        c.describe(),
        "called from .github/workflows/release.yaml (through .github/workflows/build.yaml and .github/actions/outer), which runs on \"push\""
    );

    // The reusable workflow is called by release.yaml, which has its own events
    let wc = g.caller_events_of(".github/workflows/build.yaml");
    assert!(wc.known);
    assert_eq!(wc.events.iter().map(Event::event_name).collect::<Vec<_>>(), ["push"]);
    let wc = g.caller_events_of(".github/workflows/release.yaml");
    assert!(!wc.known && wc.events.is_empty(), "nothing calls release.yaml");
    assert_eq!(g.caller_jobs_of(".github/workflows/build.yaml").len(), 1);
    assert!(g.caller_jobs_of(".github/workflows/release.yaml").is_empty());
}

#[test]
fn call_graph_cycles_and_missing_targets() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            (
                ".github/workflows/ci.yml",
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./a\n      - uses: ./missing\n      - uses: ./../outside\n      - uses: ./${{ matrix.dir }}\n      - uses: $/b/\n",
            ),
            ("a/action.yml", "runs:\n  using: composite\n  steps:\n    - uses: ./b\n    - uses: ./a\n"),
            ("b/action.yml", "runs:\n  using: composite\n  steps:\n    - uses: ./a\n"),
        ],
    );
    let g = CallGraph::new(root.path());
    for d in ["a", "b"] {
        assert_eq!(caller_names(&g.callers_of(d)), [".github/workflows/ci.yml"], "{d}");
    }
    assert_eq!(g.action_paths(), [format!("{}/a/action.yml", root.path()), format!("{}/b/action.yml", root.path())]);
    assert!(g.action("a").is_some_and(Workflow::is_composite));
    assert!(g.action("missing").is_none());
    assert_eq!(g.action_file("b"), Some("b/action.yml"));
}

#[test]
fn call_graph_reads_utf16_files() {
    fn utf16le(s: &str) -> Vec<u8> {
        let mut b = vec![0xff, 0xfe];
        b.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        b
    }
    let root = TempDir::new();
    write_tree(root.path(), &[("b/action.yml", "runs:\n  using: node20\n  main: a.js\n")]);
    let files = [
        (
            ".github/workflows/ci.yml",
            "on: pull_request_target\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./a\n",
        ),
        ("a/action.yml", "runs:\n  using: composite\n  steps:\n    - uses: ./b\n"),
    ];
    for (p, c) in files {
        let full = Path::new(root.path()).join(p);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, utf16le(c)).unwrap();
    }
    let g = CallGraph::new(root.path());
    for d in ["a", "b"] {
        let c = g.callers_of(d);
        assert_eq!(caller_names(&c), [".github/workflows/ci.yml"], "{d}");
        assert_eq!(c.dangerous().map(|(_, t)| t), Some("pull_request_target"), "{d}: the triggers are read");
    }
}

#[test]
fn discovers_actions() {
    let root = TempDir::new();
    let node = "runs:\n  using: node20\n  main: a.js\n";
    write_tree(
        root.path(),
        &[
            (
                ".github/workflows/ci.yml",
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./tools/custom\n      - uses: ./no/metadata\n",
            ),
            ("action.yaml", node),
            (".github/actions/x/action.yml", node),
            ("tools/custom/action.yml", node),
            ("vendor/other/action.yml", node), // nothing refers to it
            ("node_modules/p/action.yml", node),
            // An action monorepo keeps its actions in directories of the root, and an action may sit below the
            // workflows
            ("hassfest/action.yml", node),
            (".github/workflows/dir/action.yaml", node),
        ],
    );
    let g = CallGraph::new(root.path());
    let prefix = format!("{}/", root.path());
    let paths = g.action_paths();
    let rel: Vec<&str> = paths.iter().map(|p| p.strip_prefix(&prefix).unwrap()).collect();
    assert_eq!(
        rel,
        [
            ".github/actions/x/action.yml",
            ".github/workflows/dir/action.yaml",
            "action.yaml",
            "hassfest/action.yml",
            "tools/custom/action.yml"
        ]
    );
}

#[test]
fn reusable_workflow_callers() {
    let root = TempDir::new();
    let callee = "on:\n  workflow_call:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    write_tree(
        root.path(),
        &[
            (
                ".github/workflows/a.yml",
                "on: pull_request\njobs:\n  x:\n    uses: ./.github/workflows/callee.yml\n    secrets: inherit\n  y:\n    uses: ./.github/workflows/only-called.yml\n",
            ),
            (
                ".github/workflows/b.yml",
                "on: push\njobs:\n  x:\n    uses: ./.github/workflows/callee.yml\n    secrets: inherit\n",
            ),
            (".github/workflows/callee.yml", callee),
            (
                ".github/workflows/only-called.yml",
                "on:\n  workflow_call:\njobs:\n  a:\n    uses: ./.github/workflows/leaf.yml\n",
            ),
            (".github/workflows/leaf.yml", callee),
            (
                ".github/workflows/orphan.yml",
                "on:\n  workflow_call:\njobs:\n  a:\n    uses: ./.github/workflows/leaf2.yml\n",
            ),
            (".github/workflows/leaf2.yml", callee),
        ],
    );
    let g = CallGraph::new(root.path());
    assert!(g.all_callers_inherit_secrets(".github/workflows/callee.yml"));
    assert!(!g.all_callers_inherit_secrets(".github/workflows/only-called.yml"));
    assert!(!g.all_callers_inherit_secrets(".github/workflows/a.yml"), "nothing calls a.yml");

    let wc = g.caller_events_of(".github/workflows/callee.yml");
    assert!(wc.known);
    assert_eq!(wc.events.iter().map(Event::event_name).collect::<Vec<_>>(), ["pull_request", "push"]);
    // leaf.yml is called through only-called.yml, which a.yml calls
    let wc = g.caller_events_of(".github/workflows/leaf.yml");
    assert!(wc.known);
    assert_eq!(wc.events.iter().map(Event::event_name).collect::<Vec<_>>(), ["pull_request"]);
    // orphan.yml is only called, by nothing in the repository
    assert!(!g.caller_events_of(".github/workflows/leaf2.yml").known);

    let jobs = g.caller_jobs_of(".github/workflows/callee.yml");
    assert_eq!(jobs.iter().map(|j| j.id.value.as_str()).collect::<Vec<_>>(), ["x", "x"]);
    assert_eq!(g.callers(&GraphNode::workflow(".github/workflows/callee.yml")).len(), 2);
    assert_eq!(
        g.callees(&GraphNode::workflow(".github/workflows/a.yml")),
        [GraphNode::workflow(".github/workflows/callee.yml"), GraphNode::workflow(".github/workflows/only-called.yml")]
    );
}

#[test]
fn local_targets() {
    assert_eq!(local_target("./a/b"), Some(GraphNode::action("a/b")));
    assert_eq!(local_target("./"), Some(GraphNode::action(".")));
    assert_eq!(local_target("$/b/"), Some(GraphNode::action("b")));
    assert_eq!(local_target("./.github/workflows/x.yml"), Some(GraphNode::workflow(".github/workflows/x.yml")));
    assert_eq!(local_target("./../x"), None);
    assert_eq!(local_target("./${{ matrix.dir }}"), None);
    assert_eq!(local_target("actions/checkout@v4"), None);
    assert_eq!(canon_local_uses_spec("$/a"), Some("./a".to_string()));
    assert_eq!(canon_local_uses_spec("docker://x"), None);
}

#[test]
fn trigger_danger_ranks() {
    assert_eq!(trigger_danger("pull_request_target"), 6);
    assert_eq!(trigger_danger("issue_comment"), 5);
    assert_eq!(trigger_danger("pull_request"), 3);
    assert_eq!(trigger_danger("schedule"), 1);
    assert_eq!(trigger_danger("check_run"), 0);
}

#[test]
fn project_workflow_files_skips_dirs_and_links() {
    let root = TempDir::new();
    let dir = format!("{}/.github/workflows", root.path());
    write_tree(
        root.path(),
        &[
            (".github/workflows/b.yml", "x"),
            (".github/workflows/a.yaml", "x"),
            (".github/workflows/notes.txt", "x"),
            (".github/workflows/sub/c.yml", "x"),
            (".github/workflows/dir.yml/d.yml", "x"),
        ],
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing.yml", format!("{dir}/dangling.yml")).unwrap();
        std::os::unix::fs::symlink("sub", format!("{dir}/linkdir.yml")).unwrap();
        std::os::unix::fs::symlink("b.yml", format!("{dir}/link.yml")).unwrap();
    }
    let mut want = vec![format!("{dir}/a.yaml"), format!("{dir}/b.yml")];
    if cfg!(unix) {
        want.push(format!("{dir}/link.yml"));
    }
    assert_eq!(project_workflow_files(&dir).unwrap(), want);
    assert!(project_workflow_files(&format!("{}/missing", root.path())).is_err());
}

/// Paths are text: a workflow file whose name is not UTF-8 is an error, which v2 lints; other entries with such names
/// are skipped as before, and the call graph skips the file.
#[cfg(unix)]
#[test]
fn project_workflow_files_rejects_names_which_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let root = TempDir::new();
    let dir = format!("{}/.github/workflows", root.path());
    write_tree(root.path(), &[(".github/workflows/ci.yml", "x"), (".github/workflows/a\u{FFFD}.yml", "x")]);
    let raw = |n: &[u8]| std::path::Path::new(&dir).join(std::ffi::OsStr::from_bytes(n));
    // macOS does not allow such names
    if std::fs::write(raw(b"notes\xff.txt"), "x").is_err() {
        return;
    }
    std::fs::create_dir(raw(b"dir\xff.yml")).unwrap();
    // The file of the replaced name is not linted in place of the other one, nor twice
    assert_eq!(project_workflow_files(&dir).unwrap(), [format!("{dir}/a\u{FFFD}.yml"), format!("{dir}/ci.yml")]);
    std::fs::write(raw(b"a\xff.yml"), "x").unwrap();
    let err = project_workflow_files(&dir).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(err.to_string(), format!("{}: the path is not valid UTF-8", go_quote(&format!("{dir}/a\u{FFFD}.yml"))));
    assert_eq!(workflow_files(&dir, false).unwrap().len(), 2);
}

/// `writeActionTree`: an action.yml in each directory.
fn write_action_tree(root: &str, dirs: &[&str]) {
    for d in dirs {
        let p = Path::new(root).join(d).join("action.yml");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "name: a\nruns:\n  using: composite\n  steps: []\n").unwrap();
    }
}

fn run_git(dir: &str, args: &[&str]) {
    let out = Command::new("git").current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn standard_action_dirs_uses_git_listing() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is not installed");
        return;
    }
    let root = TempDir::new();
    let r = root.path();
    run_git(r, &["init", "-q"]);
    write_action_tree(
        r,
        &[
            ".",
            ".github/actions/tracked",
            "untracked",
            "ignored/deep",
            "clone/sub",
            "node_modules/pkg",
            ".github/workflows",
        ],
    );
    fs::write(format!("{r}/.gitignore"), "ignored/\n").unwrap();
    // A repository cloned inside the root, which is not part of it
    run_git(&format!("{r}/clone"), &["init", "-q"]);
    run_git(r, &["add", "action.yml", ".github", ".gitignore"]);
    // The global config of the developer could hide untracked files
    run_git(r, &["config", "status.showUntrackedFiles", "normal"]);
    assert_eq!(standard_action_dirs(r).0, [".github/actions/tracked", ".", "untracked"]);

    // A home directory kept as a repository of dotfiles hides its untracked files
    run_git(r, &["config", "status.showUntrackedFiles", "no"]);
    assert_eq!(standard_action_dirs(r).0, [".github/actions/tracked", "."]);
}

#[test]
fn standard_action_dirs_walk_skips_nested_repositories() {
    let root = TempDir::new(); // no .git, so the tree is walked
    let r = root.path();
    write_action_tree(r, &[".", "a", "clone/sub", "jj/sub", "testdata/x", ".github/workflows"]);
    for m in ["clone/.git", "jj/.jj"] {
        fs::create_dir_all(format!("{r}/{m}")).unwrap();
    }
    assert_eq!(standard_action_dirs(r).0, ["a", "."]);
}

/// An action file below a name which is not valid UTF-8 is found by the walk and kept apart, rather than skipped when
/// the changed name cannot be opened, and the directory of the changed name is not read in its place. Linux only:
/// macOS does not allow such names.
#[cfg(target_os = "linux")]
#[test]
fn action_files_whose_paths_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let root = TempDir::new();
    let r = root.path();
    let raw = |n: &[u8]| Path::new(r).join(std::ffi::OsStr::from_bytes(n));
    write_action_tree(r, &["ok", "a\u{FFFD}"]);
    let action = fs::read(format!("{r}/ok/action.yml")).unwrap();
    for d in [&b"a\xff"[..], b"x\xff/sub", b"node_modules/p\xff"] {
        fs::create_dir_all(raw(d)).unwrap();
        fs::write(raw(d).join("action.yml"), &action).unwrap();
    }
    let want_dirs = ["a\u{FFFD}", "ok"];
    let want_not_utf8 = ["a\u{FFFD}/action.yml", "x\u{FFFD}/sub/action.yml"];

    // The walk, in the byte order of the names, which puts the lossy twin (EF BF BD) before a\xff
    let walked = walk_action_files(r);
    assert_eq!(walked.files, ["a\u{FFFD}/action.yml", "ok/action.yml"]);
    assert_eq!(walked.not_utf8, ["a\u{FFFD}/action.yml", "x\u{FFFD}/sub/action.yml"]);
    let (dirs, not_utf8) = standard_action_dirs(r);
    assert_eq!(dirs, want_dirs);
    assert_eq!(not_utf8, want_not_utf8);
    let g = CallGraph::new(r);
    assert_eq!(g.not_utf8_action_paths(), want_not_utf8.map(|f| gopath::join(&[r, f])));
    assert_eq!(g.action_paths(), want_dirs.map(|d| gopath::join(&[r, d, "action.yml"])));

    // The listing of git, which is bytes
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is not installed");
        return;
    }
    run_git(r, &["init", "-q"]);
    run_git(r, &["config", "status.showUntrackedFiles", "normal"]);
    let listed = git_action_files(r).unwrap();
    assert_eq!(listed.files, ["a\u{FFFD}/action.yml", "ok/action.yml"]);
    assert_eq!(
        listed.not_utf8,
        ["a\u{FFFD}/action.yml", "node_modules/p\u{FFFD}/action.yml", "x\u{FFFD}/sub/action.yml"]
    );
    let (dirs, not_utf8) = standard_action_dirs(r);
    assert_eq!(dirs, want_dirs);
    assert_eq!(not_utf8, want_not_utf8);
    // A tracked file which was deleted is not listed, whatever its name
    run_git(r, &["add", "."]);
    fs::remove_file(raw(b"a\xff/action.yml")).unwrap();
    assert_eq!(
        git_action_files(r).unwrap().not_utf8,
        ["node_modules/p\u{FFFD}/action.yml", "x\u{FFFD}/sub/action.yml"]
    );
}

#[test]
fn workflow_trigger_events_and_actor_events() {
    let (w, _) = parse("on:\n  push:\n  workflow_call:\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n");
    let mut w = w.unwrap();
    assert_eq!(w.trigger_events().len(), 2);
    assert_eq!(w.caller_warning(), "");
    // A reusable workflow whose callers are not known
    assert_eq!(w.actor_events(), (Vec::new(), false));
    w.caller_events = Some(WorkflowCallers { events: Vec::new(), known: true });
    let (ev, known) = w.actor_events();
    assert!(known);
    assert_eq!(ev.iter().map(|e| e.event_name()).collect::<Vec<_>>(), ["push"]);

    let root = copy_action_fixture("callers");
    let g = CallGraph::new(root.path());
    let (a, _) = parse_action("name: x\nruns:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n");
    let mut a = a.unwrap();
    assert_eq!(a.actor_events(), (Vec::new(), false));
    assert!(a.trigger_events().is_empty());
    a.action.as_mut().unwrap().callers = Some(g.callers_of(".github/actions/setup"));
    assert_eq!(
        a.trigger_events().iter().map(|e| e.event_name()).collect::<Vec<_>>(),
        ["push", "pull_request_target", "release"]
    );
    assert!(a.actor_events().1);
    assert_eq!(
        a.caller_warning(),
        "this action is called from .github/workflows/pr.yaml and 2 other workflow(s), which runs on \"pull_request_target\""
    );
    a.action.as_mut().unwrap().callers = Some(g.callers_of(".github/actions/unused"));
    assert_eq!(a.caller_warning(), "");
}
