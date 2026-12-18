//! The names of jactionlint, as arbitre was called before v3, which v3 still reads with a warning: the config files
//! `jactionlint.yaml` and `jactionlint.yml` (in `.github` and in the user-global directory) and the inline ignore
//! comments `# jactionlint ignore=`. v4 will stop reading them.

mod common;

use std::path::Path;

use common::run::{TempDir, repo_with, run_bin};

/// A workflow with a missing-timeout finding (line 4) and a concurrency-limits one (line 1), which the config files
/// and the comments of the tests turn off.
const WORKFLOW: &str =
    "on: push\npermissions: {}\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

fn write(dir: &Path, name: &str, src: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, src).unwrap();
}

/// Runs arbitre in the repository with an empty user-global config directory, or `xdg`, and returns the exit
/// status and stdout and stderr together.
fn lint(repo: &Path, xdg: Option<&Path>) -> (i32, String) {
    let empty = TempDir::new();
    let xdg = xdg.unwrap_or(empty.path()).to_string_lossy().into_owned();
    let (code, out, err) = run_bin(Some(repo), &["--no-color"], &[("XDG_CONFIG_HOME", &xdg)]);
    (code, format!("{err}{out}"))
}

fn count(out: &str, s: &str) -> usize {
    out.matches(s).count()
}

#[test]
fn old_config_file_is_read_with_a_warning() {
    for name in ["jactionlint.yaml", "jactionlint.yml"] {
        let repo = repo_with(&[("ci.yaml", WORKFLOW)]);
        write(repo.path(), &format!(".github/{name}"), "rules:\n  missing-timeout: off\n");
        let (_, out) = lint(repo.path(), None);
        assert!(!out.contains("[missing-timeout]"), "{name}: the old config file was not read: {out}");
        assert!(out.contains("[concurrency-limits]"), "{out}");
        let renamed = name.replace("jactionlint", "arbitre");
        let want = format!(
            "warning: config file \".github/{name}\" has the name of jactionlint, which is now arbitre. rename it to \".github/{renamed}\""
        );
        assert_eq!(count(&out, &want), 1, "{out}");
    }
}

#[test]
fn new_config_file_wins_over_the_old_one() {
    let repo = repo_with(&[("ci.yaml", WORKFLOW)]);
    write(repo.path(), ".github/jactionlint.yaml", "rules:\n  missing-timeout: off\n");
    write(repo.path(), ".github/arbitre.yml", "rules:\n  concurrency-limits: off\n");
    let (_, out) = lint(repo.path(), None);
    assert!(out.contains("[missing-timeout]"), "the old config file was read: {out}");
    assert!(!out.contains("[concurrency-limits]"), "the new config file was not read: {out}");
    let want = "warning: config file \".github/jactionlint.yaml\" is ignored since \".github/arbitre.yml\" exists";
    assert_eq!(count(&out, want), 1, "{out}");
    assert!(!out.contains("has the name of jactionlint"), "{out}");
}

#[test]
fn new_config_file_alone_has_no_warning() {
    let repo = repo_with(&[("ci.yaml", WORKFLOW)]);
    write(repo.path(), ".github/arbitre.yaml", "rules:\n  missing-timeout: off\n");
    let (_, out) = lint(repo.path(), None);
    assert!(!out.contains("[missing-timeout]"), "{out}");
    assert!(!out.contains("jactionlint"), "{out}");
}

#[test]
fn old_global_config_file_is_read_with_a_warning() {
    let repo = repo_with(&[("ci.yaml", WORKFLOW)]);
    let xdg = TempDir::new();
    write(xdg.path(), "jactionlint/jactionlint.yaml", "rules:\n  missing-timeout: off\n");
    let (_, out) = lint(repo.path(), Some(xdg.path()));
    assert!(!out.contains("[missing-timeout]"), "the old global config file was not read: {out}");
    assert_eq!(count(&out, "has the name of jactionlint, which is now arbitre. rename it to"), 1, "{out}");
    // The path is quoted like Go's %q, so a Windows separator shows as `\\`.
    assert!(out.replace("\\\\", "/").contains("arbitre/arbitre.yaml"), "{out}");

    // The directory of arbitre wins
    write(xdg.path(), "arbitre/arbitre.yaml", "rules:\n  concurrency-limits: off\n");
    let (_, out) = lint(repo.path(), Some(xdg.path()));
    assert!(out.contains("[missing-timeout]") && !out.contains("[concurrency-limits]"), "{out}");
    assert_eq!(count(&out, "is ignored since"), 1, "{out}");
}

#[test]
fn old_ignore_comment_works_with_a_warning() {
    let wf = WORKFLOW
        .replace("on: push\n", "on: push # jactionlint ignore=concurrency-limits\n")
        .replace("  test:\n", "  # jactionlint ignore=missing-timeout\n  test:\n");
    let repo = repo_with(&[("ci.yaml", &wf)]);
    let (code, out) = lint(repo.path(), None);
    assert_eq!(code, 0, "the old ignore comments did not work: {out}");
    for line in [1, 4] {
        // The file is named with the separator of the platform, as in the findings.
        let file = std::path::Path::new(".github").join("workflows").join("ci.yaml");
        let want = format!(
            "warning: {}:{line}: \"# jactionlint ignore=\" has the name of jactionlint, which is now arbitre. write \"# arbitre ignore=\" instead",
            file.display()
        );
        assert_eq!(count(&out, &want), 1, "{out}");
    }
}

#[test]
fn new_ignore_comment_has_no_warning() {
    let wf = WORKFLOW
        .replace("on: push\n", "on: push # arbitre ignore=concurrency-limits\n")
        .replace("  test:\n", "  # arbitre ignore=missing-timeout\n  test:\n");
    let repo = repo_with(&[("ci.yaml", &wf)]);
    let (code, out) = lint(repo.path(), None);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("jactionlint"), "{out}");
}
