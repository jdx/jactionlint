//! The tests of external_tools_test.go, rule_ruff_test.go and changed_since_test.go which run the command: the binary
//! runs with its own PATH, so that shellcheck, pyflakes and git are there or not without changing the environment of
//! the tests.

// Every test runs the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_arbitre");

/// `toolProject`: a project with one workflow that has two shell scripts and a Python script.
fn tool_project(name: &str) -> PathBuf {
    let dir = common::temp_dir(name);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let wd = dir.join(".github/workflows");
    std::fs::create_dir_all(&wd).unwrap();
    let src = "on: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo one\n      - run: echo two\n        shell: bash\n      - run: print(\"py\")\n        shell: python\n";
    let f = wd.join("ci.yaml");
    std::fs::write(&f, src).unwrap();
    f
}

/// `emptyPath`: a directory for PATH, without shellcheck and pyflakes.
fn empty_path(name: &str) -> PathBuf {
    let d = common::temp_dir(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs the command with the PATH and returns the exit status (3 is a failure of the run, 2 a wrong option), stdout
/// and stderr.
fn run(path: &Path, dir: Option<&Path>, args: &[&str]) -> (i32, String, String) {
    let mut c = Command::new(BIN);
    c.args(args).env("PATH", path).env_remove("ARBITRE_NO_HINTS").env_remove("ARBITRE_ONLINE");
    if let Some(d) = dir {
        c.current_dir(d);
    }
    let out = c.output().unwrap();
    let s = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (out.status.code().unwrap_or(-1), s(out.stdout), s(out.stderr))
}

fn f(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn explicit_tool_must_exist() {
    let file = tool_project("explicit_tool");
    let path = std::env::var_os("PATH").map(PathBuf::from).unwrap_or_default();
    for tool in ["shellcheck", "pyflakes"] {
        let flag = format!("--{tool}=/nonexistent/dir/{tool}");
        let (status, _, stderr) = run(&path, None, &[&flag, f(&file)]);
        assert_eq!(status, 3, "{stderr}");
        for want in [flag.as_str(), "not found or is not executable", &format!("--{tool}= to turn")] {
            assert!(stderr.contains(want), "stderr should contain {want:?}: {stderr:?}");
        }
    }

    // A command name which is not in PATH
    let empty = empty_path("explicit_tool_path");
    let (status, _, stderr) = run(&empty, None, &["--shellcheck=shellcheck", f(&file)]);
    assert!(status == 3 && stderr.contains("--shellcheck=shellcheck"), "{status}: {stderr}");

    // A file which is not executable
    #[cfg(unix)]
    {
        let p = empty.join("not-executable");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        let (status, _, stderr) = run(&empty, None, &[&format!("--shellcheck={}", f(&p)), f(&file)]);
        assert!(status == 3 && stderr.contains("not executable"), "{status}: {stderr}");
    }

    // An empty command turns the tool off without a word
    let (status, stdout, stderr) = run(&empty, None, &["--shellcheck=", "--pyflakes=", f(&file)]);
    assert!(status == 0 && stderr.is_empty(), "{status}: {stdout} {stderr}");

    // --shellcheck-rcfile must name a file, and --ruff a command
    // On Windows `/nonexistent/rc` has no volume, so it is not absolute (filepath.IsAbs of Go) and is joined to the
    // working directory, which the command inherits, with the native separator: `"D:\\...\\nonexistent\\rc"` (%q
    // doubles each backslash).
    let (status, _, stderr) = run(&empty, None, &["--shellcheck=", "--shellcheck-rcfile=/nonexistent/rc", f(&file)]);
    let rc = if cfg!(windows) {
        let cwd = std::env::current_dir().unwrap();
        arbitre_core::gofmt::go_quote(&arbitre_config::gopath::join(&[f(&cwd), "/nonexistent/rc"]))
    } else {
        r#""/nonexistent/rc""#.to_string()
    };
    let want = format!("--shellcheck-rcfile: the shellcheckrc {rc} does not exist or is not a file");
    assert!(status == 3 && stderr.contains(&want), "{status}: stderr should contain {want:?}: {stderr}");
    let (status, _, stderr) = run(&empty, None, &["--ruff=/nonexistent/ruff", f(&file)]);
    assert!(
        status == 3 && stderr.contains("--ruff=/nonexistent/ruff: the command was not found or is not executable"),
        "{status}: {stderr}"
    );
}

#[test]
fn missing_default_tool_is_noted() {
    let file = tool_project("missing_default");
    let empty = empty_path("missing_default_path");
    let (status, stdout, stderr) = run(&empty, None, &[f(&file)]);
    assert_eq!(status, 0, "a missing tool must not fail the run: {stdout} {stderr}");
    for want in [
        "note: shellcheck was not found, so it did not check 2 shell scripts. install it, or pass --shellcheck= to skip it on purpose\n",
        "note: pyflakes was not found, so it did not check 1 Python script. install it, or pass --pyflakes= to skip it on purpose\n",
    ] {
        assert_eq!(stderr.matches(want).count(), 1, "stderr should contain {want:?} once: {stderr:?}");
    }
    assert!(!stdout.contains("was not found"), "the note belongs to stderr: {stdout:?}");

    // Silenced by --no-hints
    let (status, _, stderr) = run(&empty, None, &["--no-hints", f(&file)]);
    assert!(status == 0 && stderr.is_empty(), "{status}: {stderr:?}");
    let out = Command::new(BIN).arg(f(&file)).env("PATH", &empty).env("ARBITRE_NO_HINTS", "1").output().unwrap();
    assert!(out.stderr.is_empty(), "{:?}", String::from_utf8_lossy(&out.stderr));

    // Turning only one tool off leaves the other note
    let (_, _, stderr) = run(&empty, None, &["--pyflakes=", f(&file)]);
    assert!(!stderr.contains("pyflakes") && stderr.contains("shellcheck was not found"), "{stderr:?}");

    // --select of a rule which needs no tool runs none
    let (_, _, stderr) = run(&empty, None, &["--select", "shellcheck", f(&file)]);
    assert!(!stderr.contains("pyflakes") && stderr.contains("shellcheck was not found"), "{stderr:?}");
    let (_, _, stderr) = run(&empty, None, &["--select", "missing-timeout", f(&file)]);
    assert!(stderr.is_empty(), "{stderr:?}");

    // No script, no note
    let g = file.with_file_name("uses.yaml");
    std::fs::write(&g, "on: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - uses: actions/checkout@08c6903cd8c0fde910a37f88322edcfb5dd907a8 # v5.0.0\n        with:\n          persist-credentials: false\n").unwrap();
    let (status, stdout, stderr) = run(&empty, None, &[f(&g)]);
    assert!(status == 0 && stderr.is_empty(), "{status}: {stdout} {stderr:?}");
}

fn sarif_tools(stdout: &str) -> (Option<Value>, Vec<String>) {
    let log: Value = serde_json::from_str(stdout).unwrap();
    let run = &log["runs"][0];
    let notes = run["invocations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|i| i["toolConfigurationNotifications"].as_array().cloned().unwrap_or_default())
        .map(|n| n["message"]["text"].as_str().unwrap().to_string())
        .collect();
    (run["properties"].get("externalTools").cloned(), notes)
}

#[test]
fn sarif_reports_external_tools() {
    let file = tool_project("sarif_tools");
    let empty = empty_path("sarif_tools_path");

    // Not found
    let (status, stdout, stderr) = run(&empty, None, &["--format", "sarif", f(&file)]);
    assert_eq!(status, 0, "{stderr}");
    assert!(stderr.is_empty(), "a structured format keeps the log free of the note: {stderr:?}");
    let (tools, notes) = sarif_tools(&stdout);
    assert_eq!(
        tools.unwrap(),
        serde_json::json!({
            "pyflakes": {"status": "not found", "command": "pyflakes", "scripts": 0, "skippedScripts": 1},
            "shellcheck": {"status": "not found", "command": "shellcheck", "scripts": 0, "skippedScripts": 2},
        })
    );
    assert!(notes.len() == 2 && notes.concat().contains("shellcheck was not found"), "{notes:?}");

    // Ran
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = empty_path("sarif_tools_fake");
        for (name, script) in
            [("shellcheck", "#!/bin/sh\ncat >/dev/null\necho '[]'\n"), ("pyflakes", "#!/bin/sh\ncat >/dev/null\n")]
        {
            let p = dir.join(name);
            std::fs::write(&p, script).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The fake commands are scripts of sh, which needs a PATH of its own
        let path = std::env::join_paths([dir.clone(), "/bin".into(), "/usr/bin".into()]).unwrap();
        let (status, stdout, stderr) = run(Path::new(&path), None, &["--format", "sarif", f(&file)]);
        assert!(status == 0 && stderr.is_empty(), "{status}: {stderr}");
        let (tools, notes) = sarif_tools(&stdout);
        let tools = tools.unwrap();
        assert_eq!(tools["shellcheck"]["status"], "ran");
        assert_eq!(tools["shellcheck"]["scripts"], 2);
        assert_eq!(tools["shellcheck"].get("skippedScripts"), None);
        assert_eq!(tools["pyflakes"]["status"], "ran");
        assert_eq!(tools["pyflakes"]["scripts"], 1);
        assert!(notes.is_empty(), "a tool which ran needs no notification: {notes:?}");
    }

    // Turned off on purpose
    let (status, stdout, _) = run(&empty, None, &["--format", "sarif", "--shellcheck=", "--pyflakes=", f(&file)]);
    assert_eq!(status, 0);
    assert!(!stdout.contains("externalTools"), "a tool that was turned off is not listed: {stdout}");
}

/// `TestToolsNobodyNeededAreNotListed`.
#[test]
fn tools_nobody_needed_are_not_listed() {
    let empty = empty_path("nobody_needed_path");
    let root = common::temp_dir("nobody_needed");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let wd = root.join(".github/workflows");
    std::fs::create_dir_all(&wd).unwrap();
    std::fs::write(wd.join("uses.yaml"), "on: push\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - uses: actions/checkout@08c6903cd8c0fde910a37f88322edcfb5dd907a8\n").unwrap();
    std::fs::write(wd.join("python.yaml"), "on: push\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: print(1)\n        shell: python\n").unwrap();
    let (_, stdout, _) = run(&empty, None, &["--format", "sarif", f(&wd.join("uses.yaml"))]);
    assert!(!stdout.contains("\"externalTools\""), "{stdout}");
    let (_, stdout, _) = run(&empty, None, &["--format", "sarif", f(&wd.join("python.yaml"))]);
    let tools = sarif_tools(&stdout).0.unwrap();
    assert_eq!(tools.as_object().unwrap().keys().collect::<Vec<_>>(), ["pyflakes"], "{tools}");
}

/// `TestRuffReplacesPyflakes`: with --ruff, the Python scripts are checked by ruff, which must run.
#[cfg(unix)]
#[test]
fn ruff_replaces_pyflakes() {
    use std::os::unix::fs::PermissionsExt;
    let file = tool_project("ruff");
    let dir = empty_path("ruff_fake");
    let ruff = dir.join("ruff");
    let out = r#"[{"code":"F821","message":"Undefined name `x`","location":{"row":1,"column":7},"end_location":{"row":1,"column":8}}]"#;
    std::fs::write(&ruff, format!("#!/bin/sh\ncat >/dev/null\necho '{out}'\nexit 1\n")).unwrap();
    std::fs::set_permissions(&ruff, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths([dir.clone(), "/bin".into(), "/usr/bin".into()]).unwrap();
    let (status, stdout, stderr) =
        run(Path::new(&path), None, &["--no-color", "--shellcheck=", "--ruff", f(&ruff), f(&file)]);
    assert_eq!(status, 1, "{stdout} {stderr}");
    assert!(stdout.contains("ruff reported issue in this script: 1:7: F821 Undefined name `x` [pyflakes]"), "{stdout}");
    assert!(stderr.is_empty(), "{stderr}");
}

/// A shellcheck that fails ends the run with an error that names the command and the script.
#[cfg(unix)]
#[test]
fn failing_shellcheck_is_an_error() {
    let file = tool_project("failing_shellcheck");
    // A script which fails, as `false` does, since `false` is not in /bin or /usr/bin on every system
    let dir = empty_path("failing_shellcheck_bin");
    let script = dir.join("failing-shellcheck");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&script, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let arg = format!("--shellcheck={}", script.display());
    let (status, _, stderr) = run(&dir, None, &[&arg, "--pyflakes=", f(&file)]);
    assert_eq!(status, 3, "{stderr}");
    // Both bash scripts (lines 11 and 12) run at once, and the error is the one of whichever fails first, as in v2
    assert!(
        ["11", "12"]
            .iter()
            .any(|l| stderr.contains(&format!("did not run successfully while checking script at line {l},"))),
        "{stderr}"
    );
    assert!(stderr.contains("exited with status 1 but stdout was empty"), "{stderr}");
}

// --- --changed-since ---

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn write(dir: &Path, name: &str, content: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

const CHANGED_WORKFLOW_A: &str =
    "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n";

/// `newChangedRepo`: a workflow on main, and a branch feature that adds a job to it. `None` without git.
fn new_changed_repo(name: &str) -> Option<PathBuf> {
    common::tool("git")?;
    let dir = common::temp_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    git(&dir, &["checkout", "-q", "-b", "main"]);
    write(&dir, ".github/workflows/a.yaml", CHANGED_WORKFLOW_A);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "base"]);
    git(&dir, &["checkout", "-q", "-b", "feature"]);
    write(
        &dir,
        ".github/workflows/a.yaml",
        &format!("{CHANGED_WORKFLOW_A}  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo b\n"),
    );
    git(&dir, &["commit", "-q", "-am", "add job b"]);
    Some(dir)
}

fn path_env() -> PathBuf {
    std::env::var_os("PATH").map(PathBuf::from).unwrap_or_default()
}

/// `TestChangedSinceCommand`.
#[test]
fn changed_since_command() {
    let Some(dir) = new_changed_repo("changed_command") else { return };
    let run = |args: &[&str]| {
        let mut all = vec![
            "--no-color",
            "--profile",
            "correctness",
            "--select",
            "missing-timeout",
            "--shellcheck=",
            "--pyflakes=",
            "--format",
            "oneline",
        ];
        all.extend_from_slice(args);
        run(&path_env(), Some(&dir), &all)
    };
    let (status, out, _) = run(&[]);
    assert!(status == 1 && out.matches("[missing-timeout]").count() == 2, "a full run: {status}\n{out}");
    let (status, out, stderr) = run(&["--changed-since", "main"]);
    assert!(
        status == 1
            && out.matches("[missing-timeout]").count() == 1
            && out.contains("a.yaml:8:")
            && stderr
                .contains("note: 1 finding(s) outside the changed lines since main are not shown (--changed-since)"),
        "--changed-since: {status}\n{out}\n{stderr}"
    );
    let (status, out, stderr) = run(&["--changed-since", "main", "--changed-scope", "files"]);
    assert!(status == 1 && out.matches("[missing-timeout]").count() == 2 && stderr.is_empty(), "{out}\n{stderr}");
    // Nothing changed since the branch itself: no finding, and the exit status says so
    let (status, out, _) = run(&["--changed-since", "feature"]);
    assert!(status == 0 && !out.contains("missing-timeout"), "nothing changed: {status}\n{out}");
    let (status, _, stderr) = run(&["--changed-since", "nope"]);
    assert!(status == 3 && stderr.contains("does not know the revision"), "an unknown revision: {status}: {stderr}");
    for (args, want) in [
        (&["--changed-scope", "files"][..], "only with --changed-since"),
        (&["--changed-since", "main", "--changed-scope", "all"], "invalid value"),
        (&["--changed-since", "main", "--fix"], "cannot be combined"),
        (&["--changed-since", "main", "-"], "stdin"),
        (&["--changed-since="], "needs a revision"),
    ] {
        let (status, _, stderr) = run(args);
        assert!(status == 2 && stderr.contains(want), "{args:?}: {status}: {stderr}");
    }

    // The working tree counts: a new file is all changed
    write(&dir, ".github/workflows/new.yaml", CHANGED_WORKFLOW_A);
    let (_, out, _) = run(&["--changed-since", "main"]);
    assert!(out.contains("new.yaml:4:") && out.contains("a.yaml:8:") && !out.contains("a.yaml:4:"), "{out}");

    // SARIF says what was left out, and JSON prints no note
    let (_, out, stderr) = run(&["--changed-since", "main", "--format", "sarif"]);
    let log: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        log["runs"][0]["properties"]["changedSince"],
        serde_json::json!({"since": "main", "scope": "lines", "hidden": 1})
    );
    assert!(stderr.is_empty(), "{stderr}");
    let (_, _, stderr) = run(&["--changed-since", "main", "--format", "json"]);
    assert!(!stderr.contains("--changed-since"), "{stderr}");

    // Without git the option fails loudly. As in v2 the first question to git is whether it knows the revision
    let (status, _, stderr) = run_without_git(&dir);
    assert!(status == 3 && stderr.contains("git does not know the revision \"main\""), "{status}: {stderr}");
}

/// A git found through a relative directory of PATH is not run, by `--changed-since` or by the other reads of the
/// repository: v2's lookup refuses it (`exec.ErrDot`) as git missing, so a checkout cannot run its own git.
#[cfg(unix)]
#[test]
fn changed_since_does_not_run_a_git_relative_to_the_current_directory() {
    use std::os::unix::fs::PermissionsExt;
    let Some(dir) = new_changed_repo("changed_relative_git") else { return };
    let marker = dir.join("relative-git-ran");
    let fake = dir.join("bin/git");
    write(&dir, "bin/git", &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()));
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from("bin:");
    path.push(path_env());
    let (status, _, stderr) =
        run(Path::new(&path), Some(&dir), &["--shellcheck=", "--pyflakes=", "--changed-since", "main"]);
    assert!(!marker.exists(), "the git of the checkout ran: {status}: {stderr}");
    assert!(status == 3 && stderr.contains("git does not know the revision \"main\""), "{status}: {stderr}");
}

fn run_without_git(dir: &Path) -> (i32, String, String) {
    let empty = empty_path("changed_no_git");
    run(&empty, Some(dir), &["--shellcheck=", "--pyflakes=", "--changed-since", "main"])
}

/// `TestChangedSinceFailsWithoutFindings`.
#[test]
fn changed_since_fails_without_findings() {
    let Some(dir) = new_changed_repo("changed_no_findings") else { return };
    let run = |since: &str, args: &[&str]| {
        let mut all =
            vec!["--no-color", "--profile", "correctness", "--shellcheck=", "--pyflakes=", "--changed-since", since];
        all.extend_from_slice(args);
        let (s, o, e) = run(&path_env(), Some(&dir), &all);
        (s, o + &e)
    };
    let (status, out) = run("main", &[]);
    assert!(status == 0 && out.is_empty(), "a clean repository: {status}\n{out}");
    for args in [&[][..], &[".github/workflows/a.yaml"]] {
        let (status, out) = run("no-such-branch", args);
        assert!(status == 3 && out.contains("does not know the revision"), "{args:?}: {status}\n{out}");
    }
}

/// `TestChangedSinceDirectoryStartingWithTwoDots`.
#[test]
fn changed_since_directory_starting_with_two_dots() {
    let Some(dir) = new_changed_repo("changed_two_dots") else { return };
    write(&dir, "..foo/x.yaml", CHANGED_WORKFLOW_A);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "dots"]);
    let outside_dir = common::temp_dir("changed_two_dots_outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside = outside_dir.join("outside.yaml");
    std::fs::write(&outside, CHANGED_WORKFLOW_A).unwrap();
    let (_, out, stderr) = run(
        &path_env(),
        Some(&dir),
        &[
            "--no-color",
            "--format",
            "oneline",
            "--select",
            "missing-timeout",
            "--changed-since",
            "feature",
            "..foo/x.yaml",
            ".github/workflows/a.yaml",
            f(&outside),
        ],
    );
    assert!(
        !out.contains("x.yaml") && !out.contains("a.yaml") && out.contains("outside.yaml"),
        "..foo/x.yaml and a.yaml did not change, the file outside every repository is shown: {out}\n{stderr}"
    );
}

/// `TestChangedSinceKeepsTheSharedFindingOfTheChangedLine` and `TestChangedSinceCountsASharedFindingOnce`: a finding
/// that every use of a broken local action reports is one finding. Under --changed-since the copy on a changed line is
/// the one that is shown, and when no copy is shown it is hidden once.
#[test]
fn changed_since_shared_findings() {
    if common::tool("git").is_none() {
        return;
    }
    let dir = common::temp_dir("changed_shared");
    git(&dir, &["init", "-q"]);
    git(&dir, &["checkout", "-q", "-b", "main"]);
    let wf = |name: &str| {
        format!(
            "name: {name}\non: push\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n"
        )
    };
    write(
        &dir,
        ".github/actions/x/action.yml",
        "name: x\ndescription: x\noutputs: nope\nruns:\n  using: composite\n  steps: []\n",
    );
    for n in ["a", "b", "c"] {
        write(&dir, &format!(".github/workflows/{n}.yaml"), &wf(n));
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "base"]);
    git(&dir, &["checkout", "-q", "-b", "feature"]);
    let lint = |since: &[&str]| -> (Vec<String>, Value) {
        let mut args = vec!["--format", "sarif", "--select", "invalid-local-action", "--shellcheck=", "--pyflakes="];
        args.extend_from_slice(since);
        let (_, out, stderr) = run(&path_env(), Some(&dir), &args);
        let log: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out} {stderr}"));
        let run = &log["runs"][0];
        let files = run["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"].as_str().unwrap().to_string())
            .collect();
        (files, run["properties"]["changedSince"].clone())
    };

    let (full, _) = lint(&[]);
    assert!(full.len() == 1 && full[0].ends_with("a.yaml"), "a full run keeps the first copy: {full:?}");

    // A copy of the finding is on a changed line: it is shown, and nothing is hidden
    write(
        &dir,
        ".github/workflows/b.yaml",
        &wf("b").replace("- uses: ./.github/actions/x", "- uses: ./.github/actions/x # changed"),
    );
    let (shown, info) = lint(&["--changed-since", "main"]);
    assert!(shown.len() == 1 && shown[0].ends_with("b.yaml"), "the copy on the changed file is shown: {shown:?}");
    assert_eq!(info["hidden"], 0, "{info}");

    // Only a line away from every copy changed: the finding is hidden, once and not three times
    write(&dir, ".github/workflows/b.yaml", &wf("b"));
    write(&dir, ".github/workflows/c.yaml", &wf("c").replace("name: c", "name: c2"));
    let (shown, info) = lint(&["--changed-since", "main"]);
    assert!(shown.is_empty(), "{shown:?}");
    assert_eq!(info["hidden"], 1, "{info}");
}
