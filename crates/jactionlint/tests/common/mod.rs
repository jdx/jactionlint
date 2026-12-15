//! What the golden tests share: the configuration of the fixtures of the Go tests (config_helpers_test.go), the
//! comparison of the findings with a golden file, the filter of the findings of the rules which are not ported yet,
//! and the list of the known gaps.
//!
//! A golden file of v2 lists every finding, of every rule. The port does not have every rule yet, so the findings
//! of the rules which are not ported are left out on both sides: a golden line names the kind of its finding, which
//! is the name of the rule implementation (a factory of `jactionlint_rules`), so a line is compared when its kind is
//! ported. A rule family ported in step 8 adds its kind, and its findings are compared from then on, in every fixture.
//! A fixture whose compared findings still differ is a gap: the gaps files list them, and the tests fail when a
//! fixture outside the list differs (a regression) or a listed one matches (run with `UPDATE_GOLDEN_GAPS=1`).
#![allow(dead_code)]

#[cfg(all(feature = "run", feature = "http"))]
pub mod run;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint::Error;
use jactionlint_config::registry::{Profile, lookup_rule};
use jactionlint_config::{Config, RuleConfig};
use jactionlint_core::Severity;

/// A name no other test of any process uses.
pub fn unique(prefix: &str) -> String {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{prefix}{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()
    )
}

/// A directory that is removed with its content when dropped (`t.TempDir`).
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        let p = std::env::temp_dir().join(unique("jactionlint-run-test-"));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The root of the repository.
pub fn root() -> PathBuf {
    canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// The real path of an existing file, as a user would write it. On Windows `canonicalize` returns a verbatim path
/// (`\\?\C:\...`), in which `/` is not a separator and `..` is not resolved; the drive path it names is the same file.
pub fn canonical(p: &Path) -> PathBuf {
    let real = p.canonicalize().unwrap();
    #[cfg(windows)]
    if let Some(drive) =
        real.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|s| s.as_bytes().get(1) == Some(&b':'))
    {
        return PathBuf::from(drive);
    }
    real
}

/// The testdata directory of the Go implementation.
pub fn testdata() -> PathBuf {
    root().join("testdata")
}

/// The path of the external tool, or `None` (with a line on stderr) when it is not installed: the tests which need it
/// are skipped then, as in the Go tests.
pub fn tool(name: &str) -> Option<String> {
    match jactionlint_rules::external::look_path(name) {
        Ok(p) => Some(p),
        Err(_) => {
            eprintln!("skipped because {name:?} command does not exist in system");
            None
        }
    }
}

/// `skipWithoutNode`: whether node 20 or later is installed, for github-script-syntax.
pub fn have_node() -> bool {
    let ok = tool("node").is_some_and(|p| jactionlint_rules::rules::github_script_syntax::node_is_recent(&p));
    if !ok {
        eprintln!("skipped because node 20 or later is not installed");
    }
    ok
}

/// The kinds whose findings the port reports: the names of the ported rule implementations, the findings of the
/// parsers, and the findings of the linter about the ignores and the baseline.
pub fn ported_kinds() -> &'static BTreeSet<String> {
    static K: OnceLock<BTreeSet<String>> = OnceLock::new();
    K.get_or_init(|| {
        let mut s: BTreeSet<String> = jactionlint_rules::ported_kinds().into_iter().map(str::to_string).collect();
        s.insert("ignore".to_string());
        s.insert("unused-baseline-entry".to_string());
        s
    })
}

/// Whether the rule ID is reported by the port.
pub fn ported_id(id: &str) -> bool {
    jactionlint::ported_rule_ids().contains(id)
}

/// The kind in the brackets at the end of a line of a golden file.
pub fn kind_of(line: &str) -> Option<&str> {
    let l = line.trim_end_matches('/').trim_end_matches('$');
    // A regular expression escapes the brackets (`\[expression\]/`), so the escaped form must be tried first
    let l = l.strip_suffix(r"\]").or_else(|| l.strip_suffix(']'))?;
    let i = l.rfind('[')?;
    Some(l[i + 1..].trim_start_matches('\\'))
}

/// The rule IDs in double quotes in a message, for the findings about ignores: an ignore of a rule which is not
/// ported is never reported as unused by the port, since the rule did not run.
fn quoted_ids(line: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find('"') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('"') else { break };
        let w = after[..j].replace('\\', "");
        if lookup_rule(&w).is_some() {
            ids.push(w);
        }
        rest = &after[j + 1..];
    }
    ids
}

/// Whether a line of a golden file is the finding of a ported rule.
pub fn ported_line(line: &str) -> bool {
    let Some(kind) = kind_of(line) else { return false };
    // A regular expression may accept several kinds (`\[(expression|workflow-call)\]`): one ported kind is enough
    let kinds = kind.strip_prefix('(').and_then(|k| k.strip_suffix(')')).unwrap_or(kind);
    if !kinds.split('|').any(|k| ported_kinds().contains(k)) {
        return false;
    }
    // An ignore for a rule which is not ported is not judged by the port
    kind != "ignore" || quoted_ids(line).iter().all(|id| ported_id(id))
}

/// Whether a finding of the port is one which the golden files compare.
pub fn ported_finding(e: &Error) -> bool {
    // The rules expression and workflow-call both report a reusable workflow which cannot be read, at the same place
    // with the same message, and v2 keeps the one of workflow-call: until that rule is ported, the golden files have
    // no line of it to compare
    if e.id == "invalid-local-workflow" && !ported_kinds().contains("workflow-call") {
        return false;
    }
    ported_kinds().contains(&e.kind)
}

/// A regular expression of Go for the regex crate: a brace which does not make a repetition (`{.+}`) is a literal in
/// Go and an error in the regex crate.
pub fn go_regex(re: &str) -> String {
    let b = re.as_bytes();
    let mut out = String::with_capacity(re.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if i + 1 < b.len() => {
                out.push_str(&re[i..i + 2]);
                i += 2;
                continue;
            }
            b'{' => {
                let rest = &re[i + 1..];
                let n = rest.find('}').filter(|&j| {
                    let q = &rest[..j];
                    let (lo, hi) = q.split_once(',').unwrap_or((q, ""));
                    !lo.is_empty() && lo.bytes().all(|c| c.is_ascii_digit()) && hi.bytes().all(|c| c.is_ascii_digit())
                });
                match n {
                    Some(j) => {
                        out.push_str(&re[i..i + j + 2]);
                        i += j + 2;
                        continue;
                    }
                    None => out.push_str("\\{"),
                }
            }
            b'}' => out.push_str("\\}"),
            _ => {
                let c = re[i..].chars().next().unwrap();
                out.push(c);
                i += c.len_utf8();
                continue;
            }
        }
        i += 1;
    }
    out
}

pub fn matches(want: &str, have: &str) -> bool {
    if want.len() > 1 && want.starts_with('/') && want.ends_with('/') {
        regex::Regex::new(&go_regex(&want[1..want.len() - 1])).unwrap().is_match(have)
    } else {
        want == have
    }
}

/// The kinds of the regular expressions of the golden files which do not end with the kind
/// (`/test\.yaml:5:14: label "macos-12" is unknown/`), by golden file under testdata. A line is compared when its
/// kind is ported, whatever the port reports, so that a finding which goes missing fails the test.
const KINDLESS_LINES: &[(&str, &str)] = &[
    ("err/macos12_runner.out", "runner-label"),
    ("err/outputs_map_object.out", "expression"),
    ("err/workflow_call_secrets.out", "expression"),
];

/// Whether the line is a regular expression without the kind, of a ported kind (see [`KINDLESS_LINES`]).
fn kindless_ported(golden: &Path, line: &str) -> bool {
    if kind_of(line).is_some() || line.len() < 2 || !line.starts_with('/') || !line.ends_with('/') {
        return false;
    }
    let name = golden.strip_prefix(testdata()).unwrap_or(golden).to_string_lossy().replace('\\', "/");
    let Some((_, kind)) = KINDLESS_LINES.iter().find(|(f, _)| *f == name) else {
        panic!("{}: add the kind of {line} to KINDLESS_LINES", golden.display());
    };
    ported_kinds().contains(*kind)
}

/// `checkErrors` on the findings of the ported rules: `None` when they match the golden file, else the difference.
pub fn compare(golden: &Path, errs: &[Error]) -> Option<String> {
    // Like the Go test, a golden file that cannot be read stops the test: reading it as empty would let a fixture
    // without findings pass without any comparison
    let text = std::fs::read_to_string(golden).unwrap_or_else(|e| panic!("could not read {}: {e}", golden.display()));
    let mut errs: Vec<Error> = errs.iter().filter(|e| ported_finding(e)).cloned().collect();
    errs.sort_by(jactionlint::error::compare);
    // Only the path is made portable, as `filepath.ToSlash(errs[i].Filepath)` of the Go test: a message can quote a
    // backslash
    for e in errs.iter_mut() {
        e.filepath = e.filepath.replace('\\', "/");
    }
    let actual: Vec<String> = errs.iter().map(|e| e.to_string()).collect();
    let expected: Vec<String> =
        text.lines().filter(|l| ported_line(l) || kindless_ported(golden, l)).map(str::to_string).collect();
    if expected.len() == actual.len() && expected.iter().zip(&actual).all(|(w, h)| matches(w, h)) {
        return None;
    }
    Some(format!("  want:\n    {}\n  have:\n    {}", expected.join("\n    "), actual.join("\n    ")))
}

/// The rules which the fixtures turn off unless their configuration sets them (`withFixtureRules`).
const FIXTURE_OFF_RULES: &[&str] = &[
    "local-action-checkout",
    "workflow-run-names",
    "unsound-ternary",
    "missing-timeout",
    "insecure-commands",
    "secrets-inherit",
    "unsound-contains",
    // batchHFixtureOffRules
    "concurrency-cancels-prs",
    "concurrency-cancels-release",
    "gate-job-skipped-on-failure",
    "untrusted-checkout",
    "untrusted-artifact",
    "unused-job-output",
    // batchDDefaultRules
    "github-env",
    "github-env-untrusted-input",
    "adhoc-packages",
    "unlocked-install",
    "unpinned-tools",
    "use-trusted-publishing",
    "superfluous-actions",
];

/// `withFixtureRules`, and the correctness profile of the Go tests for a configuration without a profile
/// (`implicitProfile` in TestMain).
pub fn with_fixture_rules(mut c: Config) -> Config {
    for id in FIXTURE_OFF_RULES {
        if !c.rules.contains_key(*id) {
            c.rules.insert(id.to_string(), RuleConfig::with_level(Severity::Off));
        }
    }
    with_test_profile(c)
}

/// The correctness profile for a configuration which sets none, as the Go tests run (`implicitProfile`).
pub fn with_test_profile(mut c: Config) -> Config {
    if c.profile.is_none() {
        c.profile = Some(Profile::Correctness);
    }
    c
}

/// `withoutMissingTimeout`.
pub fn without_missing_timeout(mut c: Config) -> Config {
    if c.profile != Some(Profile::Pedantic) && !c.rules.contains_key("missing-timeout") {
        c.rules.insert("missing-timeout".to_string(), RuleConfig::with_level(Severity::Off));
    }
    with_test_profile(c)
}

/// `fixtureConfig`: the fixture configuration with the rules turned on.
pub fn fixture_config(enable: &[&str]) -> Config {
    let mut c = with_fixture_rules(Config::default());
    for id in enable {
        c.rules.insert(id.to_string(), RuleConfig::with_level(Severity::Error));
    }
    c
}

/// The fixtures listed in a gaps file.
pub fn read_gaps(path: &str) -> BTreeSet<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Checks the differences against the gaps file, or rewrites the file with `UPDATE_GOLDEN_GAPS=1`. `diffs` has the
/// name and the difference of each fixture which differs; `total` is the number of fixtures.
pub fn check_gaps(path: &str, header: &str, diffs: Vec<(String, String)>, total: usize) {
    let known = read_gaps(path);
    let gaps: BTreeSet<String> = diffs.iter().map(|(n, _)| n.clone()).collect();
    if std::env::var_os("UPDATE_GOLDEN_GAPS").is_some() {
        let mut s = String::from(header);
        for g in &gaps {
            s.push_str(g);
            s.push('\n');
        }
        std::fs::write(path, s).unwrap();
        eprintln!("{} of {total} fixtures match ({} gaps)", total - gaps.len(), gaps.len());
        return;
    }
    let regressions: Vec<String> =
        diffs.iter().filter(|(n, _)| !known.contains(n)).map(|(n, d)| format!("{n}:\n{d}")).collect();
    let fixed: Vec<&String> = known.difference(&gaps).collect();
    let mut msg = String::new();
    if !regressions.is_empty() {
        msg.push_str(&format!(
            "{} fixtures differ from the Go golden files:\n{}\n",
            regressions.len(),
            regressions.join("\n")
        ));
    }
    if !fixed.is_empty() {
        msg.push_str(&format!(
            "{} fixtures in {path} match now, remove them (UPDATE_GOLDEN_GAPS=1): {fixed:?}\n",
            fixed.len()
        ));
    }
    assert!(msg.is_empty(), "{msg}");
}

/// Copies a directory recursively, for the tests which need a repository (a `.git` directory) around testdata.
pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&p, &t);
        } else {
            std::fs::copy(&p, &t).unwrap();
        }
    }
}

/// A new empty directory for one test, under the system temporary directory.
///
/// Not under the target directory: in a checkout whose `target` is a plain directory, as in CI, that is inside the
/// jactionlint repository, which its `.gitignore` hides. A test project would then be part of that repository, and
/// git (which skips a project's fake, empty `.git`) would answer for the jactionlint checkout instead of the project.
///
/// Directly in the temporary directory, with a name no other call has used, and created anew (private on Unix), so
/// that neither another user on the host nor an earlier run owns it or put files in it.
pub fn temp_dir(name: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    loop {
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("jactionlint-test-{name}-{}-{n}", std::process::id()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        match b.create(&d) {
            Ok(()) => return canonical(&d),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", d.display()),
        }
    }
}

/// The fixture client of the GitHub API with testdata/online/github.json (`onlineFixtureClient`).
pub fn online_fixture_client() -> std::sync::Arc<dyn jactionlint_github::GitHubClient> {
    let b = std::fs::read(testdata().join("online").join("github.json")).unwrap();
    std::sync::Arc::new(jactionlint_github::FixtureGitHubClient::new(&b).unwrap())
}

/// Points GITHUB_REPOSITORY at the repository whose environments the online fixtures have, as TestLinterLintError
/// does for the `_online` fixtures (see `environmentGates`).
pub fn set_online_repository() {
    // SAFETY: the tests of this binary read no environment variable from another thread meanwhile, and only the
    // environment gates of the online checks read this one
    unsafe { std::env::set_var("GITHUB_REPOSITORY", "example/environments") };
}
