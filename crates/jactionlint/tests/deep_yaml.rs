//! The command on YAML nested about as deep as the reader accepts (10,000 levels). Many walkers over such a document
//! recurse once per level, more than the main thread (8 MiB on Linux, 1 MiB on Windows) or another thread with the
//! default stack (2 MiB) holds; the command does that work on threads with a big stack (`jactionlint_core::stack`),
//! so it reports the file instead of aborting.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Just under the limit of the reader, with the levels of the mappings around the value.
const DEPTH: usize = 9_990;

/// A block sequence nested [`DEPTH`] levels deep, on one line: `- - - … x`.
fn nested() -> String {
    format!("{}x", "- ".repeat(DEPTH))
}

/// A workflow whose matrix has a value nested [`DEPTH`] levels deep: its conversion into a matrix value is the deepest
/// walker.
fn deep_matrix_workflow() -> String {
    let value = format!("          - {}", nested());
    let lines =
        ["on: push", "jobs:", "  test:", "    runs-on: ubuntu-latest", "    strategy:", "      matrix:", "        x:"];
    [&lines[..], &[value.as_str(), "    steps:", "      - run: echo hi", ""]].concat().join("\n")
}

/// A repository in the system temp dir, removed on drop.
struct Repo(PathBuf);

impl Repo {
    fn new(name: &str) -> Repo {
        let d = std::env::temp_dir().join(format!("jactionlint-deep-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::create_dir_all(d.join("home")).unwrap();
        Repo(d.canonicalize().unwrap())
    }

    fn write(&self, rel: &str, content: &str) -> &Repo {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
        self
    }

    /// Runs the command in the repository, with no user-global configuration.
    fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
        run_in(&self.0, args, stdin)
    }

    /// Lints in the repository with the rules of actionlint only, which the workflows of the tests pass.
    fn lint(&self, args: &[&str], stdin: Option<&str>) -> Output {
        self.run(&[&["--profile=correctness"], args].concat(), stdin)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_in(dir: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_jactionlint"));
    c.args(args)
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("home"))
        .env("HOME", dir.join("home"))
        .env("NO_COLOR", "1")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    if let Some(s) = stdin {
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), s.as_bytes()).unwrap();
    }
    child.wait_with_output().unwrap()
}

/// The command ended with one of its exit statuses, not by the abort of a stack overflow.
#[track_caller]
fn assert_status(out: &Output, want: i32) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(want), "status {}\nstderr: {stderr}\nstdout: {stdout}", out.status);
    assert!(!stderr.contains("overflowed its stack"), "{stderr}");
    stdout
}

#[test]
fn a_deep_matrix_value_in_one_file_is_linted_off_the_main_thread() {
    let r = Repo::new("matrix-one");
    r.write(".github/workflows/deep.yaml", &deep_matrix_workflow());
    let out = assert_status(&r.lint(&[".github/workflows/deep.yaml"], None), 0);
    assert_eq!(out, "");
}

#[test]
fn a_deep_matrix_value_on_stdin_is_linted_off_the_main_thread() {
    let r = Repo::new("matrix-stdin");
    assert_status(&r.lint(&["-"], Some(&deep_matrix_workflow())), 0);
}

#[test]
fn deep_matrix_values_in_many_files_are_linted_by_workers_with_a_big_stack() {
    let r = Repo::new("matrix-many");
    for i in 0..4 {
        r.write(&format!(".github/workflows/deep{i}.yaml"), &deep_matrix_workflow());
    }
    r.write(".github/workflows/bad.yaml", "on: push\njobs:\n  test:\n    steps:\n      - run: echo hi\n");
    let out = assert_status(&r.lint(&[], None), 1);
    assert!(out.contains("bad.yaml:3:3: \"runs-on\" section is missing in job \"test\""), "{out}");
    assert_eq!(out.lines().filter(|l| l.contains("deep")).count(), 0, "{out}");
}

#[test]
fn deep_rule_options_in_the_configuration_are_reported() {
    let r = Repo::new("config");
    r.write(
        ".github/workflows/ok.yaml",
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n",
    );
    r.write(
        ".github/jactionlint.yaml",
        &format!("rules:\n  forbidden-uses:\n    images-deny:\n      - {}\n", nested()),
    );
    let out = r.lint(&[], None);
    assert_status(&out, 3);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("could not parse config file"), "{stderr}");
}

#[test]
fn deep_rule_options_are_read_by_migrate_config() {
    let r = Repo::new("migrate");
    r.write(
        ".github/workflows/ok.yaml",
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n",
    );
    r.write(
        ".github/jactionlint.yaml",
        &format!("rules:\n  forbidden-uses:\n    images-deny:\n      - {}\n", nested()),
    );
    let out = r.run(&["--migrate-config"], None);
    assert_status(&out, 3);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("could not parse config file"), "{stderr}");
}

/// A matrix value as deep as the reader accepts: 10,000 levels of block indentation (the item, then nested sequences)
/// and, in the innermost one, 10,000 levels of flow mappings, plus `extra` more of them.
fn deepest_matrix_workflow(extra: usize) -> String {
    let flow = 10_000 + extra;
    let value = format!("          - {}{}x{}", "- ".repeat(9_994), "{a: ".repeat(flow), "}".repeat(flow));
    let lines =
        ["on: push", "jobs:", "  test:", "    runs-on: ubuntu-latest", "    strategy:", "      matrix:", "        x:"];
    [&lines[..], &[value.as_str(), "    steps:", "      - run: echo hi", ""]].concat().join("\n")
}

#[test]
fn a_matrix_value_as_deep_as_the_reader_accepts_is_linted() {
    let r = Repo::new("deepest");
    r.write(".github/workflows/deep.yaml", &deepest_matrix_workflow(0));
    r.write(".github/workflows/deeper.yaml", &deepest_matrix_workflow(1));
    let out = assert_status(&r.lint(&[".github/workflows/deep.yaml"], None), 0);
    assert_eq!(out, "");
    // Both files, by the workers
    let out = assert_status(&r.lint(&[], None), 1);
    assert_eq!(out.lines().filter(|l| l.contains("deep.yaml")).count(), 0, "{out}");
    assert!(out.contains("deeper.yaml:8:60001: could not parse as YAML: exceeded max depth of 10000"), "{out}");
}

/// Anchors that each nest the alias of the one before in 9,990 levels of flow mappings, each under the limit of the
/// reader and all of them under the limit of the nodes that aliases add, and a matrix value that aliases the last: a
/// tree about 100,000 levels deep once the aliases are replaced, which overflowed even the big stack.
#[test]
fn chained_aliases_past_the_depth_limit_are_a_syntax_error() {
    const LEVELS: usize = 9_990;
    let mut lines = vec!["on: push".to_string(), "x-anchors:".to_string()];
    for i in 0..9 {
        let inner = if i == 0 { "x".to_string() } else { format!("*a{}", i - 1) };
        lines.push(format!("  a{i}: &a{i} {}{inner}{}", "{a: ".repeat(LEVELS), "}".repeat(LEVELS)));
    }
    let value = format!("        x: [{}*a8{}]", "{a: ".repeat(LEVELS), "}".repeat(LEVELS));
    let job = ["jobs:", "  test:", "    runs-on: ubuntu-latest", "    strategy:", "      matrix:"];
    lines.extend(job.map(str::to_string));
    lines.extend([value, "    steps:".to_string(), "      - run: echo hi".to_string(), String::new()]);
    let r = Repo::new("chained-aliases");
    r.write(".github/workflows/deep.yaml", &lines.join("\n"));
    let out = assert_status(&r.lint(&[".github/workflows/deep.yaml"], None), 1);
    // a2 holds the alias of a1, which already nests 19,981 levels
    let want = format!(
        "deep.yaml:5:{}: could not parse as YAML: aliases nest the document more than 20000 levels deep",
        "  a2: &a2 ".len() + 4 * LEVELS + 1
    );
    assert!(out.contains(&want), "{}", &out[..out.len().min(2000)]);
}

#[test]
fn rule_options_as_deep_as_the_reader_accepts_are_reported() {
    let r = Repo::new("deepest-config");
    r.write(
        ".github/workflows/ok.yaml",
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n",
    );
    let value = format!("{}{}x{}", "- ".repeat(9_996), "[".repeat(10_000), "]".repeat(10_000));
    r.write(".github/jactionlint.yaml", &format!("rules:\n  forbidden-uses:\n    images-deny:\n      - {value}\n"));
    let out = r.lint(&[], None);
    assert_status(&out, 3);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("could not parse config file"), "{stderr}");
    assert!(!stderr.contains("exceeded max depth"), "{stderr}");
}

/// A workflow with a step that checks out the repository, which the rule artipacked reports and fixes, and an
/// unrelated key nested as deep as the reader accepts: 10,000 levels of block indentation, then 10,000 of flow
/// sequences. To find the steps it fixes, the rule indexes every mapping of the document, also in ordinary linting.
fn checkout_workflow() -> String {
    let deep = format!("{}{}x{}", "- ".repeat(9_999), "[".repeat(10_000), "]".repeat(10_000));
    let steps = "    steps:\n      - uses: actions/checkout@v4\n      - run: echo hi\n";
    format!("on: push\npermissions: {{}}\njobs:\n  test:\n    runs-on: ubuntu-latest\n{steps}x-deep:\n  {deep}\n")
}

const ARTIPACKED: &str = "actions/checkout leaves the GITHUB_TOKEN in the git config of the workspace";

#[test]
fn a_checkout_next_to_a_deep_key_is_reported() {
    let r = Repo::new("artipacked");
    r.write(".github/workflows/one.yaml", &checkout_workflow());
    let out = assert_status(&r.run(&["--oneline", ".github/workflows/one.yaml"], None), 1);
    assert!(out.contains(&format!("one.yaml:7:15: {ARTIPACKED}")), "{out}");
    assert!(out.contains("one.yaml:9:1: unexpected key \"x-deep\" for \"workflow\" section"), "{out}");
    // Several files, by the workers
    r.write(".github/workflows/two.yaml", &checkout_workflow());
    let out = assert_status(&r.run(&["--oneline"], None), 1);
    for f in ["one", "two"] {
        assert!(out.contains(&format!("{f}.yaml:7:15: {ARTIPACKED}")), "{out}");
    }
    assert!(!out.contains("could not parse"), "{out}");
}

#[test]
fn a_checkout_next_to_a_deep_key_is_fixed() {
    let r = Repo::new("artipacked-fix");
    let src = checkout_workflow();
    for f in ["one", "two"] {
        r.write(&format!(".github/workflows/{f}.yaml"), &src);
    }
    // One file, then the rest
    for args in [&["--fix", ".github/workflows/one.yaml"][..], &["--fix"][..]] {
        let out = assert_status(&r.run(&[&["--oneline"], args].concat(), None), 1);
        assert!(!out.contains(ARTIPACKED) && !out.contains("could not parse"), "{out}");
    }
    let fixed = src.replace(
        "      - uses: actions/checkout@v4\n",
        "      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n",
    );
    for f in ["one", "two"] {
        assert_eq!(std::fs::read_to_string(r.0.join(format!(".github/workflows/{f}.yaml"))).unwrap(), fixed, "{f}");
    }
}
