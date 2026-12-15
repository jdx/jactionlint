//! The Go unit tests of the online rules which lint whole files with the online checks served by fixtures
//! (online_test.go, online_pins_test.go, online_repojacking_test.go, rule_action_release_cooldown*_test.go and
//! rule_ref_version_mismatch_fix_test.go). The tests of HTTP clients and of the command are not here: the clients
//! answer from testdata/online/github.json or from the data of a test, never from the network.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use common::{online_fixture_client, temp_dir, without_missing_timeout};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use jactionlint_core::{NoFixCode, Severity};
use jactionlint_fix::engine::{FixMode, apply_fixes};
use jactionlint_github::client::{
    CompareStatus, GitHubAdvisory, GitHubBranchList, GitHubBranchScan, GitHubOwner, GitHubReleaseDate, GitHubRepo,
    GitHubTagList, RefNamespace,
};
use jactionlint_github::session::SessionOptions;
use jactionlint_github::time::parse_rfc3339;
use jactionlint_github::{
    Capability, Ctx, FixtureGitHubClient, GhError, GhResult, GitHubClient, OnlineSession, Sentinel,
};
use jactionlint_rules::support::online_pins::{PinProblem, pin_problems};

/// The clock of the Go tests (`releaseNow` in TestMain): 2026-10-13T12:00:00Z.
fn release_now() -> std::time::SystemTime {
    parse_rfc3339("2026-10-13T12:00:00Z").unwrap()
}

fn parse(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}"))
}

fn fixture(json: &str) -> Arc<dyn GitHubClient> {
    Arc::new(FixtureGitHubClient::new(json.as_bytes()).unwrap())
}

/// A fresh project directory for each lint.
fn project() -> Arc<Project> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = temp_dir(&format!("online-{}", N.fetch_add(1, Ordering::SeqCst)));
    Arc::new(Project::with_config(&d.to_string_lossy(), None))
}

fn linter(client: Arc<dyn GitHubClient>, cfg: Option<Config>, online: bool) -> Linter {
    let opts = LinterOptions {
        online,
        github_client: Some(client),
        config: Some(without_missing_timeout(cfg.unwrap_or_default())),
        now: Some(release_now()),
        ..Default::default()
    };
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

/// `lintOnline`: lints the workflow with the online checks served by the client.
fn lint_online(client: Arc<dyn GitHubClient>, cfg: Option<Config>, src: &str) -> (Vec<Error>, Linter) {
    let l = linter(client, cfg, true);
    let errs = l.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    (errs, l)
}

/// `workflowWith`.
fn workflow_with(steps: &[&str]) -> String {
    let mut b = String::from("on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n");
    for s in steps {
        b.push_str(&format!("      - {s}\n"));
    }
    b
}

/// `lineIDsOf`.
fn line_ids(errs: &[Error]) -> Vec<String> {
    errs.iter().map(|e| format!("{}:{}", e.line, e.id)).collect()
}

fn with_id<'a>(errs: &'a [Error], id: &str) -> Vec<&'a Error> {
    errs.iter().filter(|e| e.id == id).collect()
}

/// How the test client answers the date of a release.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReleaseAnswer {
    Inner,
    Fail,
    Empty,
}

/// The wrappers of the Go tests in one: a client which serves the client it wraps and has only the optional
/// interfaces of `caps` (a Go wrapper which embeds the `GitHubClient` interface hides the others). It counts the
/// calls (`countingClient`), can fail the resolution of refs (`resolveFailingClient`), the branch scan
/// (`scanFailingClient`) or every core call (`failingClient`), answers the dates of releases (`releaseFailingClient`,
/// `countingReleaseClient`) and serves files (`filesClient`).
struct TestClient {
    inner: Arc<dyn GitHubClient>,
    caps: Vec<Capability>,
    calls: AtomicUsize,
    fail: Option<GhError>,
    resolve_fails: bool,
    scan_fails: bool,
    owner_fails: bool,
    release: ReleaseAnswer,
    release_calls: AtomicUsize,
    /// "owner/repo@ref:path" with the owner and the repository in lower case.
    files: HashMap<String, String>,
    file_calls: AtomicUsize,
    asked: Mutex<Vec<String>>,
}

impl TestClient {
    fn new(inner: Arc<dyn GitHubClient>, caps: &[Capability]) -> TestClient {
        TestClient {
            inner,
            caps: caps.to_vec(),
            calls: AtomicUsize::new(0),
            fail: None,
            resolve_fails: false,
            scan_fails: false,
            owner_fails: false,
            release: ReleaseAnswer::Inner,
            release_calls: AtomicUsize::new(0),
            files: HashMap::new(),
            file_calls: AtomicUsize::new(0),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// `newFilesClient`.
    fn files(files: &[(String, String)]) -> TestClient {
        let mut c = TestClient::new(online_fixture_client(), &[Capability::Files]);
        c.files = files.iter().cloned().collect();
        c
    }

    fn core<T>(&self, f: impl FnOnce() -> GhResult<T>) -> GhResult<T> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => f(),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl GitHubClient for TestClient {
    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        self.core(|| self.inner.repository(ctx, owner, repo))
    }
    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        self.core(|| self.inner.tags(ctx, owner, repo))
    }
    fn resolve_ref(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        ns: RefNamespace,
        name: &str,
    ) -> GhResult<(String, bool)> {
        self.core(|| {
            if self.resolve_fails {
                return Err(GhError::msg("boom"));
            }
            self.inner.resolve_ref(ctx, owner, repo, ns, name)
        })
    }
    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        self.core(|| self.inner.branches(ctx, owner, repo, limit))
    }
    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        self.core(|| self.inner.compare(ctx, owner, repo, base, head))
    }
    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        self.core(|| self.inner.advisories(ctx, owner, repo))
    }
    fn supports(&self, cap: Capability) -> bool {
        self.caps.contains(&cap)
    }
    fn file_content(&self, _: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
        self.file_calls.fetch_add(1, Ordering::SeqCst);
        let key = format!("{}/{}@{git_ref}:{path}", owner.to_lowercase(), repo.to_lowercase());
        self.asked.lock().unwrap().push(key.clone());
        match self.files.get(&key) {
            Some(s) => Ok(s.as_bytes().to_vec()),
            None => Err(GhError::with(key, Sentinel::NotFound)),
        }
    }
    fn commit_on_any_branch(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        sha: &str,
        limit: usize,
    ) -> GhResult<GitHubBranchScan> {
        if self.scan_fails {
            return Err(GhError::sentinel(Sentinel::BranchScanUnavailable)
                .with_text(format!("{}: GraphQL: Could not resolve", Sentinel::BranchScanUnavailable.text())));
        }
        self.inner.commit_on_any_branch(ctx, owner, repo, sha, limit)
    }
    fn owner(&self, ctx: &Ctx, login: &str) -> GhResult<GitHubOwner> {
        if self.owner_fails {
            return Err(GhError::msg("blocked"));
        }
        self.inner.owner(ctx, login)
    }
    fn release_date(&self, ctx: &Ctx, owner: &str, repo: &str, tag: &str, sha: &str) -> GhResult<GitHubReleaseDate> {
        self.release_calls.fetch_add(1, Ordering::SeqCst);
        match self.release {
            ReleaseAnswer::Inner => self.inner.release_date(ctx, owner, repo, tag, sha),
            ReleaseAnswer::Fail => Err(GhError::msg("boom")),
            ReleaseAnswer::Empty => Ok(GitHubReleaseDate::default()),
        }
    }
}

const RULES_OFF_BUT: &str = "rules:\n  archived-uses: off\n  impostor-commit: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  ref-version-mismatch: off\n  stale-action-refs: off\n  repojacking: off\n";

#[test]
fn session_asks_once_per_repository() {
    let c = Arc::new(TestClient::new(online_fixture_client(), &[]));
    let src = workflow_with(&[
        "uses: actions/checkout@v4",
        "uses: actions/checkout@v4",
        "uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2",
        "uses: Actions/Checkout@v4", // GitHub is case-insensitive
    ]);
    // Every file of a run shares the session
    let (_, l) = lint_online(c.clone(), None, &src);
    let first = c.calls.load(Ordering::SeqCst);
    assert!(first > 0, "the online rules asked nothing");
    l.lint("other.yaml", src.as_bytes(), Some(project())).unwrap();
    assert_eq!(c.calls.load(Ordering::SeqCst), first, "a second file of the same run asked again");
    // The repository, its tags, the refs, no advisory lookups beyond one: nowhere near one request per use
    assert!(first <= 5, "{first} requests for one repository");
}

#[test]
fn online_rules_need_the_flag() {
    let mut c = TestClient::new(online_fixture_client(), &[]);
    c.fail = Some(GhError::msg("the network must not be used"));
    let c = Arc::new(c);
    let l = linter(c.clone(), Some(parse("profile: pedantic\n")), false);
    let src = workflow_with(&[
        "uses: actions/checkout@v4",
        "uses: actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529 # v1",
    ]);
    l.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    assert_eq!(c.calls.load(Ordering::SeqCst), 0, "the client was used without the online checks");
}

#[test]
fn online_config_key() {
    let cfg = parse("online: true\n");
    assert!(cfg.online);
    let l = linter(online_fixture_client(), Some(cfg), false);
    let src = workflow_with(&["uses: actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529"]);
    let errs = l.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    let got = line_ids(&errs);
    assert!(
        got.len() == 2 && got[0] == "6:impostor-commit",
        "the config key should turn the online checks on: {got:?}"
    );
    assert!(!parse("online: false\n").online);
    assert!(parse_config(b"online: sometimes\n").is_err(), "online takes a boolean");
}

#[test]
fn online_rules_follow_rule_levels() {
    let src = workflow_with(&["uses: actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529"]);
    let cfg = parse("rules:\n  stale-action-refs: off\n  impostor-commit: warning\n");
    let (errs, _) = lint_online(online_fixture_client(), Some(cfg), &src);
    assert!(
        errs.len() == 1 && errs[0].id == "impostor-commit" && errs[0].severity == Severity::Warn,
        "want only impostor-commit as a warning: {:?}",
        line_ids(&errs)
    );
    // Profiles do not matter for online rules
    for p in ["default", "pedantic", "correctness"] {
        let (errs, _) = lint_online(online_fixture_client(), Some(parse(&format!("profile: {p}\n"))), &src);
        let n = errs.iter().filter(|e| e.id == "impostor-commit" || e.id == "stale-action-refs").count();
        assert_eq!(n, 2, "profile {p}: want both online findings but got {:?}", line_ids(&errs));
    }
}

#[test]
fn known_vulnerable_actions_allow_option() {
    let src = workflow_with(&["uses: tj-actions/changed-files@v44"]);
    let cfg = parse("rules:\n  known-vulnerable-actions:\n    allow: [GHSA-mrrh-fwg8-r2c3]\n");
    let (errs, _) = lint_online(online_fixture_client(), Some(cfg), &src);
    assert!(errs.is_empty(), "the advisory is allowed: {:?}", line_ids(&errs));
    let (errs, _) = lint_online(online_fixture_client(), None, &src);
    assert_eq!(errs.len(), 1, "want the advisory reported: {:?}", line_ids(&errs));
    for bad in ["allow: GHSA-1", "allow: [1, 2]", "allow: {a: b}"] {
        let r = parse_config(format!("rules:\n  known-vulnerable-actions:\n    {bad}\n").as_bytes());
        assert!(r.as_ref().is_err_and(|e| e.contains("list of strings")), "{bad:?} should be refused: {:?}", r.err());
    }
}

#[test]
fn impostor_commit_max_branches() {
    let src = workflow_with(&["uses: actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529"]);
    // The fixture has two branches, the default one and releases/v1. With a limit of one branch the verdict is unknown.
    let cfg = parse("rules:\n  stale-action-refs: off\n  impostor-commit:\n    max-branches: 1\n");
    let (errs, _) = lint_online(online_fixture_client(), Some(cfg), &src);
    assert!(errs.is_empty(), "without all branches there is no verdict: {:?}", line_ids(&errs));
    let cfg = parse("rules:\n  stale-action-refs: off\n  impostor-commit:\n    max-branches: 2\n");
    let (errs, _) = lint_online(online_fixture_client(), Some(cfg), &src);
    assert_eq!(errs.len(), 1, "with all branches the commit is an impostor: {:?}", line_ids(&errs));
}

#[test]
fn online_skips_what_it_cannot_judge() {
    let src = workflow_with(&[
        "uses: ./local",
        "uses: docker://alpine:3.19",
        "uses: actions/checkout@${{ matrix.ref }}",
        "uses: actions/checkout", // No ref
        "uses: ../../x/y@v1",
        "uses: a b/c@v1",
        "uses: example/forgotten@v1",
        "uses: actions/checkout@abc1234", // Short SHA
    ]);
    let (errs, _) = lint_online(online_fixture_client(), None, &src);
    for e in &errs {
        assert!(
            ![
                "impostor-commit",
                "known-vulnerable-actions",
                "ref-confusion",
                "stale-action-refs",
                "archived-uses",
                "ref-version-mismatch"
            ]
            .contains(&e.id.as_str()),
            "unexpected finding {}: {}",
            e.id,
            e.message
        );
    }
}

#[test]
fn tag_commit_falls_back_to_the_ref_when_the_list_is_truncated() {
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let c = fixture(&format!(
        r#"{{"repos":{{"o/r":{{"tags":{{"tags":[{{"name":"v1","sha":"{a}"}}],"truncated":true}},
          "refs":{{"tags/v0":{{"sha":"{b}","found":true}},"tags/nope":{{"found":false}}}}}}}}}}"#
    ));
    let s = OnlineSession::new(c, SessionOptions::default());
    assert_eq!(s.tag_commit("o", "r", "v1").unwrap(), (a, true));
    assert_eq!(s.tag_commit("o", "r", "v0").unwrap(), (b, true));
    assert!(!s.tag_commit("o", "r", "nope").unwrap().1);
}

#[test]
fn stale_action_refs_is_silent_when_tags_are_truncated() {
    let c = fixture(r#"{"repos":{"o/r":{"repo":{"default_branch":"main"},"tags":{"tags":[],"truncated":true}}}}"#);
    let cfg = parse("rules:\n  impostor-commit: off\n  known-vulnerable-actions: off\n");
    let (errs, _) = lint_online(c, Some(cfg), &workflow_with(&[&format!("uses: o/r@{}", "c".repeat(40))]));
    assert!(errs.is_empty(), "{:?}", line_ids(&errs));
}

/// With more tags than were read, the commit may be a tagged release whose branch is gone. There is no verdict then,
/// as stale-action-refs does, unless a branch has the commit.
#[test]
fn impostor_commit_is_silent_when_tags_are_truncated() {
    let (sha, head) = ("c".repeat(40), "a".repeat(40));
    let run = |truncated: bool, compare: &str| {
        let c = fixture(&format!(
            r#"{{"repos":{{"o/r":{{"repo":{{"default_branch":"main"}},
              "tags":{{"tags":[],"truncated":{truncated}}},
              "branches":{{"branches":[{{"name":"main","sha":"{head}"}}]}},
              "refs":{{"heads/main":{{"sha":"{head}","found":true}}}},
              "compare":{{"{head}...{sha}":"{compare}"}}}}}}}}"#
        ));
        let cfg = parse("rules:\n  stale-action-refs: off\n  known-vulnerable-actions: off\n");
        lint_online(c, Some(cfg), &workflow_with(&[&format!("uses: o/r@{sha}")])).0
    };
    let errs = run(false, "diverged");
    assert!(errs.len() == 1 && errs[0].id == "impostor-commit", "an impostor: {:?}", line_ids(&errs));
    assert!(run(true, "diverged").is_empty(), "the tag list is truncated, so there is no verdict");
    // A commit that a branch has is the repository's own whatever the tags say
    assert!(run(true, "behind").is_empty(), "the commit is on the default branch");
}

/// GitHub publishes the advisories of an action in a subdirectory under the full package name, so the lookup of the
/// repository alone finds nothing for them.
#[test]
fn known_vulnerable_actions_finds_advisories_of_a_subdirectory() {
    let adv = r#"{"id":"GHSA-sub","summary":"setup-gradle leaks","severity":"high","url":"https://github.com/advisories/GHSA-sub",
      "vulnerabilities":[{"package":"gradle/actions/setup-gradle","range":"< 4.2.0","first_patched":"4.2.0"}]}"#;
    let c = fixture(&format!(
        r#"{{"repos":{{"gradle/actions":{{"repo":{{"default_branch":"main"}},
          "advisories":{{"list":[],"packages":{{"gradle/actions/setup-gradle":[{adv}]}}}}}}}}}}"#
    ));
    let cfg = parse("rules:\n  stale-action-refs: off\n");
    let (errs, _) = lint_online(
        c,
        Some(cfg),
        &workflow_with(&["uses: gradle/actions/setup-gradle@v4.1.0", "uses: gradle/actions/wrapper-validation@v4.1.0"]),
    );
    assert_eq!(line_ids(&errs), ["6:known-vulnerable-actions"], "want the advisory for the first step only");
    assert!(errs[0].message.contains("GHSA-sub"), "{}", errs[0].message);
}

/// A branch scan that fails does not stop the online rules: the branches are compared over REST.
#[test]
fn failing_branch_scans_do_not_stop_the_session() {
    let head = "a".repeat(40);
    let shas: Vec<String> = ["c", "d", "e", "f"].iter().map(|c| c.repeat(40)).collect();
    let compare: Vec<String> = shas.iter().map(|s| format!(r#""{head}...{s}":"diverged""#)).collect();
    let steps: Vec<String> = shas.iter().map(|s| format!("uses: o/r@{s}")).collect();
    let inner = fixture(&format!(
        r#"{{"repos":{{"o/r":{{"repo":{{"default_branch":"main"}},"tags":{{"tags":[]}},
          "branches":{{"branches":[{{"name":"main","sha":"{head}"}}]}},
          "refs":{{"heads/main":{{"sha":"{head}","found":true}}}},
          "compare":{{{}}}}}}}}}"#,
        compare.join(",")
    ));
    let mut c = TestClient::new(inner, &[Capability::BranchScan]);
    c.scan_fails = true;
    let cfg = parse("rules:\n  stale-action-refs: off\n  known-vulnerable-actions: off\n");
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let (errs, _) = lint_online(Arc::new(c), Some(cfg), &workflow_with(&steps));
    assert_eq!(
        with_id(&errs, "impostor-commit").len(),
        shas.len(),
        "want the impostor findings from the REST comparison: {:?}",
        line_ids(&errs)
    );
}

/// A tag that cannot be looked up is not a tag which does not exist.
#[test]
fn ref_version_mismatch_is_silent_when_the_tag_lookup_fails() {
    let sha = "c".repeat(40);
    let json = r#"{"repos":{"o/r":{"repo":{"default_branch":"main"},"tags":{"tags":[],"truncated":true},
      "refs":{"tags/v2":{"found":false},"tags/2":{"found":false}}}}}"#;
    let cfg = parse("rules:\n  stale-action-refs: off\n  impostor-commit: off\n  known-vulnerable-actions: off\n");
    let src = workflow_with(&[&format!("uses: o/r@{sha} # v2")]);
    let (errs, _) = lint_online(fixture(json), Some(cfg.clone()), &src);
    assert!(
        errs.len() == 1 && errs[0].id == "ref-version-mismatch",
        "a tag which does not exist is a mismatch: {:?}",
        line_ids(&errs)
    );
    let mut c = TestClient::new(fixture(json), &[]);
    c.resolve_fails = true;
    let (errs, _) = lint_online(Arc::new(c), Some(cfg), &src);
    assert!(errs.is_empty(), "{:?}", line_ids(&errs));
}

/// An ignore for an online rule is not unused while the online checks are off: the rule did not run.
#[test]
fn unused_ignore_of_online_rules() {
    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      # jactionlint ignore=impostor-commit\n      - uses: actions/checkout@v4\n";
    let cfg =
        parse("profile: pedantic\nrules:\n  unused-ignore: error\n  missing-timeout: off\n  stale-action-refs: off\n");
    let offline = linter(online_fixture_client(), Some(cfg.clone()), false);
    let errs = offline.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    assert!(
        with_id(&errs, "unused-ignore").is_empty(),
        "offline: the online rule could not report, so the ignore is not unused: {:?}",
        line_ids(&errs)
    );
    let (errs, _) = lint_online(online_fixture_client(), Some(cfg), src);
    assert_eq!(
        with_id(&errs, "unused-ignore").len(),
        1,
        "online: the rule ran and found nothing to ignore: {:?}",
        line_ids(&errs)
    );
}

/// A default branch which shares no history with the commit does not end the search: the other branches can have it.
#[test]
fn impostor_commit_searches_on_when_the_default_branch_has_no_common_history() {
    let sha = "c".repeat(40);
    let (main, dev) = ("a".repeat(40), "b".repeat(40));
    let run = |dev_compare: &str| {
        let c = fixture(&format!(
            r#"{{"repos":{{"o/r":{{"repo":{{"default_branch":"main"}},"tags":{{"tags":[]}},
              "branches":{{"branches":[{{"name":"main","sha":"{main}"}},{{"name":"dev","sha":"{dev}"}}]}},
              "refs":{{"heads/main":{{"sha":"{main}","found":true}}}},
              "compare":{{"{main}...{sha}":"not-found","{dev}...{sha}":"{dev_compare}"}}}}}}}}"#
        ));
        let cfg = parse("rules:\n  stale-action-refs: off\n  known-vulnerable-actions: off\n");
        lint_online(c, Some(cfg), &workflow_with(&[&format!("uses: o/r@{sha}")])).0
    };
    assert!(run("behind").is_empty(), "the commit is on dev");
    let errs = run("diverged");
    assert!(errs.len() == 1 && errs[0].id == "impostor-commit", "no branch has the commit: {:?}", line_ids(&errs));
    // GitHub does not know the commit at all (every comparison is a 404): that is not an impostor
    assert!(run("not-found").is_empty(), "an unknown commit");
}

/// With more tags than were read the tag of the exact version may be missing, so the version is not known.
#[test]
fn known_vulnerable_actions_is_silent_when_tags_are_truncated() {
    let sha = "c".repeat(40);
    let adv = r#"{"id":"GHSA-trunc","summary":"leaks","severity":"high","url":"https://github.com/advisories/GHSA-trunc",
      "vulnerabilities":[{"package":"o/r","range":"< 4.2.0","first_patched":"4.2.0"}]}"#;
    let run = |truncated: bool| {
        let c = fixture(&format!(
            r#"{{"repos":{{"o/r":{{"repo":{{"default_branch":"main"}},
              "tags":{{"tags":[{{"name":"v4.1.0","sha":"{sha}"}}],"truncated":{truncated}}},
              "refs":{{"tags/v4":{{"sha":"{sha}","found":true}}}},
              "advisories":{{"list":[{adv}]}}}}}}}}"#
        ));
        let cfg = parse("rules:\n  stale-action-refs: off\n  impostor-commit: off\n");
        lint_online(c, Some(cfg), &workflow_with(&[&format!("uses: o/r@{sha}")])).0
    };
    let errs = run(false);
    assert!(
        errs.len() == 1 && errs[0].id == "known-vulnerable-actions",
        "with all the tags read the commit is v4.1.0: {:?}",
        line_ids(&errs)
    );
    assert!(run(true).is_empty(), "the tag list is truncated");
}

// online_repojacking_test.go: the scenarios of TestRepojackingRequests, served by fixtures instead of an HTTP server

const REPOJACKING_CONFIG: &str = "rules:\n  impostor-commit: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  stale-action-refs: off\n  archived-uses: off\n  ref-version-mismatch: off\n  unpinned-uses: off\n";

#[test]
fn repojacking() {
    let moved = |from: &str, to: &str| format!(r#""{from}":{{"repo":{{"full_name":"{to}","default_branch":"main"}}}}"#);
    let tests: &[(&str, &str, String, &str, &str, bool, usize)] = &[
        // name, uses, repositories, owners, finding, owner lookup fails, skipped lookups
        (
            "owner does not exist",
            "uses: gone/act@v1",
            r#""gone/act":{"missing":true}"#.into(),
            r#""gone":false"#,
            r#"has the owner "gone", which does not exist"#,
            false,
            1, // the repository is not found, which every online rule counts
        ),
        (
            "repository not visible, owner exists",
            "uses: acme/private@v1",
            r#""acme/private":{"missing":true}"#.into(),
            r#""acme":true"#,
            "",
            false,
            1,
        ),
        (
            "moved to another owner, old owner gone",
            "uses: old/act@v1",
            moved("old/act", "new/act"),
            r#""old":false"#,
            r#"has moved to new/act and the owner "old" no longer exists"#,
            false,
            0,
        ),
        (
            "moved to another owner, old owner exists",
            "uses: old/act@v1",
            moved("old/act", "new/act"),
            r#""old":true"#,
            "",
            false,
            0,
        ),
        ("renamed in the account", "uses: same/old@v1", moved("same/old", "Same/new"), "", "", false, 0),
        (
            "the case of the owner",
            "uses: Actions/Checkout@v4",
            moved("actions/checkout", "actions/checkout"),
            "",
            "",
            false,
            0,
        ),
        // The owner lookup fails: nothing is known
        ("owner lookup forbidden", "uses: gone/act@v1", r#""gone/act":{"missing":true}"#.into(), "", "", true, 2),
    ];
    for (name, uses, repos, owners, finding, owner_fails, skipped) in tests {
        let inner = fixture(&format!(r#"{{"repos":{{{repos}}},"owners":{{{owners}}}}}"#));
        let mut c = TestClient::new(inner, &[Capability::Owners]);
        c.owner_fails = *owner_fails;
        let (errs, l) = lint_online(Arc::new(c), Some(parse(REPOJACKING_CONFIG)), &workflow_with(&[uses]));
        let found = with_id(&errs, "repojacking");
        if finding.is_empty() {
            assert!(found.is_empty(), "{name}: {:?}", found.iter().map(|e| &e.message).collect::<Vec<_>>());
        } else {
            assert!(found.len() == 1 && found[0].message.contains(finding), "{name}: want {finding:?} in {errs:?}");
        }
        assert_eq!(l.online_skipped(), *skipped, "{name}: skipped lookups");
    }
}

/// The same owner of several actions is asked for once.
#[test]
fn repojacking_asks_once_for_an_owner() {
    struct CountingOwners {
        inner: Arc<dyn GitHubClient>,
        owners: AtomicUsize,
    }
    impl GitHubClient for CountingOwners {
        fn repository(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<GitHubRepo> {
            self.inner.repository(ctx, o, r)
        }
        fn tags(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<GitHubTagList> {
            self.inner.tags(ctx, o, r)
        }
        fn resolve_ref(&self, ctx: &Ctx, o: &str, r: &str, ns: RefNamespace, n: &str) -> GhResult<(String, bool)> {
            self.inner.resolve_ref(ctx, o, r, ns, n)
        }
        fn branches(&self, ctx: &Ctx, o: &str, r: &str, l: usize) -> GhResult<GitHubBranchList> {
            self.inner.branches(ctx, o, r, l)
        }
        fn compare(&self, ctx: &Ctx, o: &str, r: &str, b: &str, h: &str) -> GhResult<CompareStatus> {
            self.inner.compare(ctx, o, r, b, h)
        }
        fn advisories(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<Vec<GitHubAdvisory>> {
            self.inner.advisories(ctx, o, r)
        }
        fn supports(&self, cap: Capability) -> bool {
            cap == Capability::Owners
        }
        fn owner(&self, ctx: &Ctx, login: &str) -> GhResult<GitHubOwner> {
            self.owners.fetch_add(1, Ordering::SeqCst);
            self.inner.owner(ctx, login)
        }
    }
    let inner = fixture(r#"{"repos":{"gone/a":{"missing":true},"gone/b":{"missing":true}},"owners":{"gone":false}}"#);
    let c = Arc::new(CountingOwners { inner, owners: AtomicUsize::new(0) });
    let src = workflow_with(&["uses: gone/a@v1", "uses: gone/b@v1", "uses: gone/a@v2"]);
    let (errs, _) = lint_online(c.clone(), Some(parse(REPOJACKING_CONFIG)), &src);
    assert_eq!(with_id(&errs, "repojacking").len(), 3, "{:?}", line_ids(&errs));
    assert_eq!(c.owners.load(Ordering::SeqCst), 1, "requests for the owner");
}

/// A client which cannot look up owners leaves everything as it is: no finding, and nothing counted for the owner.
#[test]
fn repojacking_without_owner_lookup() {
    let mut c = TestClient::new(online_fixture_client(), &[]);
    c.fail = Some(GhError::with("x", Sentinel::NotFound));
    let c = Arc::new(c);
    let s = OnlineSession::new(c.clone(), SessionOptions::default());
    assert!(s.owner("gone").unwrap_err().is(Sentinel::NoOwnerLookup));
    let s = OnlineSession::new(online_fixture_client(), SessionOptions::default());
    assert!(s.owner("a/b").unwrap_err().is(Sentinel::InvalidOwnerName));
    let (errs, l) = lint_online(c, Some(parse(REPOJACKING_CONFIG)), &workflow_with(&["uses: gone/a@v1"]));
    assert!(with_id(&errs, "repojacking").is_empty(), "{:?}", line_ids(&errs));
    assert_eq!(l.online_skipped(), 1, "the repository, which is missing");
}

// online_pins_test.go

const PIN_SHA1: &str = "1111111111111111111111111111111111111111";
const PIN_SHA2: &str = "2222222222222222222222222222222222222222";
const PIN_SHA3: &str = "3333333333333333333333333333333333333333";
const PIN_DIG: &str = "sha256:abababababababababababababababababababababababababababababababab";

/// `compositeOf`.
fn composite_of(steps: &[String]) -> String {
    format!(
        "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n{}    - run: echo\n      shell: bash\n",
        steps.concat()
    )
}

/// `stepUses`.
fn step_uses(spec: &str) -> String {
    format!("    - uses: {spec}\n")
}

fn action_yml(spec: &str, content: String) -> (String, String) {
    (format!("{spec}:action.yml"), content)
}

/// `remoteMetadataConfig` with unpinnable-action on (`pinConfig`), or with the YAML of `extra`.
fn pin_config(extra: &str) -> Config {
    parse(&format!("{RULES_OFF_BUT}{extra}"))
}

const PIN_ON: &str = "  unpinnable-action:\n    level: warning\n    pedantic: true\n";

fn problems(s: &OnlineSession, repo: &str) -> Vec<String> {
    pin_problems(s, "o", repo, "", PIN_SHA1).unwrap().iter().map(PinProblem::to_string).collect()
}

#[test]
fn pin_problems_of_an_action() {
    let c = TestClient::files(&[
        action_yml(
            &format!("o/a@{PIN_SHA1}"),
            composite_of(&[
                step_uses("actions/checkout@v4"), // 1: a tag
                step_uses("./local"),             // fine: the same commit
                step_uses("docker://alpine:3"),   // 2: an image tag
                step_uses(&format!("docker://alpine@{PIN_DIG}")),
                step_uses(&format!("o/dep@{PIN_SHA2}")), // pinned: read, and has 3
                step_uses("o/b@main"),                   // 4: a branch
                step_uses("o/c@${{ inputs.x }}"),        // not known
                step_uses("o/d@abcdef1"),                // 5: a short SHA is not a pin
            ]),
        ),
        action_yml(&format!("o/dep@{PIN_SHA2}"), composite_of(&[step_uses("actions/setup-node@v4")])),
        action_yml(
            &format!("o/img@{PIN_SHA1}"),
            "name: x\nruns:\n  using: docker\n  image: docker://alpine:3\n".into(),
        ),
        action_yml(&format!("o/reg@{PIN_SHA1}"), "name: x\nruns:\n  using: docker\n  image: ghcr.io/o/img:1\n".into()),
        action_yml(
            &format!("o/dig@{PIN_SHA1}"),
            format!("name: x\nruns:\n  using: docker\n  image: docker://alpine@{PIN_DIG}\n"),
        ),
        action_yml(&format!("o/file@{PIN_SHA1}"), "name: x\nruns:\n  using: docker\n  image: Dockerfile\n".into()),
        action_yml(&format!("o/js@{PIN_SHA1}"), "name: x\nruns:\n  using: node20\n  main: i.js\n".into()),
    ]);
    let s = OnlineSession::new(Arc::new(c), SessionOptions::default());
    let want = [
        r#"a composite step uses "actions/checkout@v4", a ref which can move and not a commit SHA"#.to_string(),
        r#"a composite step uses the Docker image "docker://alpine:3", a tag and not a digest"#.to_string(),
        format!(
            r#""o/dep@{PIN_SHA2}", which it uses, has a composite step which uses "actions/setup-node@v4", a ref which can move and not a commit SHA"#
        ),
        r#"a composite step uses "o/b@main", a ref which can move and not a commit SHA"#.to_string(),
        r#"a composite step uses "o/d@abcdef1", a ref which can move and not a commit SHA"#.to_string(),
    ];
    assert_eq!(problems(&s, "a"), want);
    assert_eq!(problems(&s, "img"), [r#"it runs the Docker image "docker://alpine:3", a tag and not a digest"#]);
    let reg = problems(&s, "reg");
    assert!(
        reg.len() == 1 && reg[0].contains(r#""ghcr.io/o/img:1""#),
        "an image of a registry without the scheme is an image too: {reg:?}"
    );
    for repo in ["dig", "file", "js", "missing"] {
        assert!(problems(&s, repo).is_empty(), "{repo}");
    }
}

/// The walk reads each pinned action once, goes two levels deep, and ends a cycle.
#[test]
fn pin_walk_is_depth_limited() {
    let names = ["a", "b", "c", "d"];
    let mut files = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let mut steps = vec![step_uses(&format!("actions/setup-{name}@v1"))];
        if let Some(next) = names.get(i + 1) {
            steps.push(step_uses(&format!("o/{next}@{PIN_SHA1}")));
        }
        files.push(action_yml(&format!("o/{name}@{PIN_SHA1}"), composite_of(&steps)));
    }
    let c = Arc::new(TestClient::files(&files));
    let s = OnlineSession::new(c.clone(), SessionOptions::default());
    let ps = pin_problems(&s, "o", "a", "", PIN_SHA1).unwrap();
    // a (level 1) and b (level 2): c is not read
    assert!(ps.len() == 2 && ps[0].holder.is_empty() && ps[1].holder == format!("o/b@{PIN_SHA1}"), "problems = {ps:?}");
    assert_eq!(c.file_calls.load(Ordering::SeqCst), 2, "lookups for two levels: {:?}", c.asked());
}

#[test]
fn unpinnable_action_rule_reports_what_it_should() {
    let c = Arc::new(TestClient::files(&[
        action_yml(&format!("o/loose@{PIN_SHA1}"), composite_of(&[step_uses("actions/checkout@v4")])),
        action_yml(&format!("o/tidy@{PIN_SHA1}"), composite_of(&[step_uses(&format!("actions/checkout@{PIN_SHA3}"))])),
        action_yml("o/loose@v1", composite_of(&[step_uses("actions/checkout@v4")])),
    ]));
    let src = workflow_with(&[
        &format!("uses: o/loose@{PIN_SHA1}"),
        &format!("uses: o/loose@{PIN_SHA1}"),
        &format!("uses: o/tidy@{PIN_SHA1}"),
        "uses: o/loose@v1", // not pinned: the other rule's business
        &format!("uses: o/gone@{PIN_SHA2}"),
        "uses: docker://alpine:3",
    ]);
    let (errs, l) = lint_online(c.clone(), Some(pin_config(PIN_ON)), &src);
    assert_eq!(line_ids(&errs), ["6:unpinnable-action", "7:unpinnable-action"], "{errs:?}");
    assert!(errs.iter().all(|e| e.severity == Severity::Warn));
    // Each file once: o/loose and o/tidy at their commit, the checkout which o/tidy pins and o/gone, which are not on
    // GitHub (action.yml and action.yaml). The action rule reads o/loose at its tag for its inputs too (v2 counts 7
    // lookups with it).
    let asked = c.asked();
    let pinned: Vec<&String> = asked.iter().filter(|k| !k.contains("@v1:")).collect();
    assert_eq!(pinned.len(), 6, "lookups: {asked:?}");
    let mut unique = asked.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), asked.len(), "each file is read once: {asked:?}");
    // o/gone and the checkout pinned by o/tidy are not on GitHub (fixtures), which the run counts
    assert!(l.online_skipped() > 0, "an action which cannot be read is a skipped lookup");
}

/// The check needs the option pedantic: it reads every pinned action, also the popular ones.
#[test]
fn unpinnable_action_is_only_pedantic() {
    let files = [
        action_yml(
            &format!("o/loose@{PIN_SHA1}"),
            composite_of(&[step_uses("actions/checkout@v4"), step_uses(&format!("o/dep@{PIN_SHA2}"))]),
        ),
        action_yml(&format!("o/dep@{PIN_SHA2}"), composite_of(&[])),
    ];
    let src = workflow_with(&[&format!("uses: o/loose@{PIN_SHA1}")]);
    let tests = [
        ("default", pin_config(""), false),
        ("option", pin_config(PIN_ON), true),
        ("pedantic profile", pin_config("profile: pedantic\n"), true),
        (
            "option off",
            pin_config("  unpinnable-action:\n    level: warning\n    pedantic: false\nprofile: pedantic\n"),
            false,
        ),
        ("rule off, pedantic", pin_config("  unpinnable-action: off\nprofile: pedantic\n"), false),
    ];
    for (name, cfg, want) in tests {
        let c = Arc::new(TestClient::files(&files));
        let (errs, _) = lint_online(c.clone(), Some(cfg), &src);
        assert_eq!(!with_id(&errs, "unpinnable-action").is_empty(), want, "{name}: {:?}", line_ids(&errs));
        let read = c.asked().iter().any(|k| k.contains("o/dep@"));
        assert_eq!(read, want, "{name}: what the pinned action pins is read: {:?}", c.asked());
    }
}

#[test]
fn unpinnable_action_lists_a_few_problems() {
    let steps: Vec<String> = (1..=5).map(|i| step_uses(&format!("o/d{i}@v1"))).collect();
    let c = TestClient::files(&[action_yml(&format!("o/many@{PIN_SHA1}"), composite_of(&steps))]);
    let (errs, _) =
        lint_online(Arc::new(c), Some(pin_config(PIN_ON)), &workflow_with(&[&format!("uses: o/many@{PIN_SHA1}")]));
    assert!(
        errs.len() == 1
            && errs[0].message.matches("a ref which can move").count() == 3
            && errs[0].message.contains("(and 2 more)"),
        "{errs:?}"
    );
}

/// An action which two steps pin to the same commit is read once and its problems are listed once, so that they do
/// not use up the places of the other dependencies.
#[test]
fn pin_problems_of_sibling_actions_are_not_repeated() {
    let c = TestClient::files(&[
        action_yml(
            &format!("o/a@{PIN_SHA1}"),
            composite_of(&[
                step_uses(&format!("o/dep@{PIN_SHA2}")),
                step_uses(&format!("o/dep@{PIN_SHA2}")),
                step_uses(&format!("o/dep@{}", PIN_SHA2.to_uppercase())),
                step_uses("o/other@v1"),
            ]),
        ),
        action_yml(&format!("o/dep@{PIN_SHA2}"), composite_of(&[step_uses("actions/setup-node@v4")])),
    ]);
    let s = OnlineSession::new(Arc::new(c), SessionOptions::default());
    let ps = pin_problems(&s, "o", "a", "", PIN_SHA1).unwrap();
    assert_eq!(ps.len(), 2, "want the problem of dep once and the one of o/other: {ps:?}");
}

/// The steps of a parallel group of a composite action are steps of the action: what they use is not frozen by the
/// pin either, and the group of a nested action is read too.
#[test]
fn pin_problems_read_parallel_groups() {
    let c = TestClient::files(&[
        action_yml(
            &format!("o/a@{PIN_SHA1}"),
            format!(
                "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n    - uses: o/dep@{PIN_SHA2}\n    - parallel:\n        - uses: actions/cache@v4\n        - uses: docker://alpine:3\n        - run: echo\n          shell: bash\n        - uses: o/dep@{PIN_SHA2}\n    - uses: o/other@v1\n"
            ),
        ),
        action_yml(
            &format!("o/dep@{PIN_SHA2}"),
            "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n    - parallel:\n        - uses: actions/setup-node@v4\n".into(),
        ),
    ]);
    let s = OnlineSession::new(Arc::new(c), SessionOptions::default());
    let got: Vec<String> = pin_problems(&s, "o", "a", "", PIN_SHA1)
        .unwrap()
        .iter()
        .map(|p| format!("{}|{}", p.target, p.holder))
        .collect();
    let want = [
        format!("actions/setup-node@v4|o/dep@{PIN_SHA2}"),
        "actions/cache@v4|".to_string(),
        "docker://alpine:3|".to_string(),
        "o/other@v1|".to_string(),
    ];
    assert_eq!(got, want);
}

/// `./path` in a step of a remote composite action is looked up in the workspace of the caller at run time, not in the
/// repository of the action, so it cannot be followed and is not reported. An action which two steps use is walked
/// once, and one which uses itself ends. (v2 walks with a depth of 10; here the depth is the one of the rule, which
/// reaches the same actions.)
#[test]
fn pin_problems_do_not_follow_local_paths_and_walk_each_action_once() {
    let c = Arc::new(TestClient::files(&[
        action_yml(
            &format!("o/a@{PIN_SHA1}"),
            composite_of(&[
                step_uses("./.github/actions/x"),
                step_uses("$/.github/actions/y"),
                step_uses(&format!("o/a@{PIN_SHA1}")), // itself
                step_uses(&format!("o/dep@{PIN_SHA2}")),
                step_uses(&format!("o/dep@{PIN_SHA2}")),
            ]),
        ),
        action_yml(
            &format!("o/dep@{PIN_SHA2}"),
            composite_of(&[step_uses(&format!("o/a@{PIN_SHA1}")), step_uses("actions/setup-node@v4")]),
        ),
    ]));
    let s = OnlineSession::new(c.clone(), SessionOptions::default());
    let ps = pin_problems(&s, "o", "a", "", PIN_SHA1).unwrap();
    assert!(ps.len() == 1 && ps[0].target == "actions/setup-node@v4", "problems = {ps:?}");
    assert_eq!(c.file_calls.load(Ordering::SeqCst), 2, "each action is read once: {:?}", c.asked());
}

// rule_action_release_cooldown*_test.go

const FRESH_A: &str = "example/fresh@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"; // v1.2.0, released 2 days before the clock
const FRESH_B: &str = "example/fresh@bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"; // v1.1.0, released 42 days before
const FRESH_C: &str = "example/fresh@cccccccccccccccccccccccccccccccccccccccc"; // v2.0.0, no release, committed 28 hours before
const FRESH_E: &str = "example/fresh@eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"; // no tag, committed 6 hours before

/// `cooldownCfg`.
fn cooldown_cfg(extra: &str) -> Config {
    parse(&format!(
        "rules:\n  archived-uses: off\n  impostor-commit: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  ref-version-mismatch: off\n  stale-action-refs: off\n{extra}"
    ))
}

/// `cooldownFindings`.
fn cooldown_findings(client: Arc<dyn GitHubClient>, cfg: Config, steps: &[&str]) -> Vec<Error> {
    let (errs, _) = lint_online(client, Some(cfg), &workflow_with(steps));
    errs.into_iter().filter(|e| e.id == "action-release-cooldown").collect()
}

#[test]
fn action_release_cooldown_is_opt_in() {
    let step = format!("uses: {FRESH_A}");
    let steps = [step.as_str()];
    let n = |cfg: Config| cooldown_findings(online_fixture_client(), cfg, &steps).len();
    assert_eq!(n(cooldown_cfg("")), 0, "the rule runs only when the configuration has an entry for it");
    assert_eq!(n(cooldown_cfg("  action-release-cooldown: warning\n")), 1, "enabled by its name");
    assert_eq!(n(cooldown_cfg("  action-release-cooldown: off\n")), 0, "turned off");
    // Only with the online checks
    let l = linter(online_fixture_client(), Some(parse("rules:\n  action-release-cooldown: warning\n")), false);
    let errs = l.lint("test.yaml", workflow_with(&steps).as_bytes(), Some(project())).unwrap();
    assert!(with_id(&errs, "action-release-cooldown").is_empty(), "offline there is nothing to ask");
}

#[test]
fn action_release_cooldown_days() {
    let tests = [
        ("", format!("uses: {FRESH_A}"), true), // 2 days old, 7 days by default
        ("", format!("uses: {FRESH_B}"), false),
        ("days: 1", format!("uses: {FRESH_A}"), false), // 2 days old
        ("days: 2", format!("uses: {FRESH_A}"), false),
        ("days: 3", format!("uses: {FRESH_A}"), true),
        ("days: 60", format!("uses: {FRESH_B}"), true),
        ("days: 1", format!("uses: {FRESH_C}"), false), // 28 hours
        ("days: 2", format!("uses: {FRESH_C}"), true),
        ("days: 1", format!("uses: {FRESH_E}"), true), // 6 hours
        ("days: 365", "uses: example/fresh@main".to_string(), false),
    ];
    for (days, step, want) in tests {
        let mut extra = String::from("  action-release-cooldown:\n    level: warning\n");
        if !days.is_empty() {
            extra.push_str(&format!("    {days}\n"));
        }
        let got = cooldown_findings(online_fixture_client(), cooldown_cfg(&extra), &[&step]);
        assert_eq!(got.len(), usize::from(want), "{days} {step}: {got:?}");
    }
}

#[test]
fn action_release_cooldown_days_is_validated() {
    for bad in ["days: 0", "days: -1", "days: soon", "days: 1.5"] {
        let src = format!("rules:\n  action-release-cooldown:\n    {bad}\n");
        assert!(parse_config(src.as_bytes()).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn action_release_cooldown_messages() {
    let tests = [
        (format!("uses: {FRESH_A}"), "v1.2.0 was released 2 days ago, on 2026-10-11"),
        ("uses: example/fresh@v1".to_string(), "v1.2.0 was released 2 days ago"), // the most specific tag of the commit
        (
            format!("uses: {FRESH_C}"),
            "v2.0.0 has no release on GitHub, and its commit cccccccccccc was made 28 hours ago",
        ),
        (format!("uses: {FRESH_E}"), "the commit eeeeeeeeeeee was made 6 hours ago"),
        ("uses: example/fresh@v2.0.0 # keep ".to_string(), "a tag moved to an older commit looks older than it is"),
    ];
    for (step, want) in tests {
        let got =
            cooldown_findings(online_fixture_client(), cooldown_cfg("  action-release-cooldown: warning\n"), &[&step]);
        assert_eq!(got.len(), 1, "{step}: {got:?}");
        assert!(got[0].message.contains(want), "{step}:\n{}\nwant {want:?}", got[0].message);
    }
}

#[test]
fn action_release_cooldown_without_dates() {
    let step = format!("uses: {FRESH_A}");
    let cfg = || cooldown_cfg("  action-release-cooldown: warning\n");
    // A client which cannot tell the date of a release: nothing is reported and nothing breaks
    let c = TestClient::new(online_fixture_client(), &[]);
    assert!(cooldown_findings(Arc::new(c), cfg(), &[&step]).is_empty(), "a client without dates");
    // A client whose lookup fails
    let mut c = TestClient::new(online_fixture_client(), &[Capability::ReleaseDates]);
    c.release = ReleaseAnswer::Fail;
    assert!(cooldown_findings(Arc::new(c), cfg(), &[&step]).is_empty(), "a failing lookup");
    // An answer without any date
    let mut c = TestClient::new(online_fixture_client(), &[Capability::ReleaseDates]);
    c.release = ReleaseAnswer::Empty;
    assert!(cooldown_findings(Arc::new(c), cfg(), &[&step]).is_empty(), "an answer without a date");
}

#[test]
fn action_release_cooldown_respects_the_deny_list() {
    let cfg = parse("online-options:\n  deny: [\"example/*\"]\nrules:\n  action-release-cooldown: warning\n");
    let mut c = TestClient::new(online_fixture_client(), &[Capability::ReleaseDates]);
    c.release = ReleaseAnswer::Empty;
    let c = Arc::new(c);
    let (errs, _) = lint_online(c.clone(), Some(cfg), &workflow_with(&[&format!("uses: {FRESH_A}")]));
    assert!(with_id(&errs, "action-release-cooldown").is_empty(), "a denied repository is not looked up");
    assert_eq!(c.release_calls.load(Ordering::SeqCst), 0, "release lookups for a denied repository");
}

#[test]
fn action_release_cooldown_asks_once_per_version() {
    let mut c = TestClient::new(online_fixture_client(), &[Capability::ReleaseDates]);
    c.release = ReleaseAnswer::Empty;
    let c = Arc::new(c);
    let (a, v1, v120) = (format!("uses: {FRESH_A}"), "uses: example/fresh@v1", "uses: example/fresh@v1.2.0");
    cooldown_findings(c.clone(), cooldown_cfg("  action-release-cooldown: warning\n"), &[&a, &a, v1, v120]);
    assert_eq!(c.release_calls.load(Ordering::SeqCst), 1, "lookups for one version");
}

#[test]
fn release_date_time() {
    let publ = parse_rfc3339("2026-01-02T03:04:05Z").unwrap();
    let com = publ - Duration::from_secs(48 * 3600);
    let d = GitHubReleaseDate { published_at: Some(publ), committed_at: Some(com) };
    assert_eq!(d.time(), Some((publ, true)), "the release wins");
    let d = GitHubReleaseDate { published_at: None, committed_at: Some(com) };
    assert_eq!(d.time(), Some((com, false)), "the commit date is the fallback");
    assert_eq!(GitHubReleaseDate::default().time(), None);
    assert!(publ > UNIX_EPOCH);
}

/// `TestActionReleaseCooldownIsOffUntilConfigured`: an opt-in rule does not run until the configuration has an entry
/// for it.
#[test]
fn action_release_cooldown_is_off_until_configured() {
    const ID: &str = "action-release-cooldown";
    for cfg in [Config::default(), parse("profile: pedantic\n"), parse("online: true\n")] {
        assert!(!cfg.rule_enabled(ID) && !cfg.rule_runs(ID, true) && cfg.rule_level(ID) == Severity::Off);
    }
    for (src, want) in [
        ("rules:\n  action-release-cooldown: warning\n", true),
        ("rules:\n  action-release-cooldown:\n    days: 7\n", true),
        ("rules:\n  action-release-cooldown: off\n", false),
        ("rules:\n  action-release-cooldown:\n    level: off\n", false),
    ] {
        let cfg = parse(src);
        assert_eq!(cfg.rule_runs(ID, true), want, "{src:?}: runs online");
        assert!(!cfg.rule_runs(ID, false), "{src:?}: an online rule does not run offline");
    }
}

#[test]
fn action_release_cooldown_with_truncated_tags() {
    let sha = "9".repeat(40);
    let json = format!(
        r#"{{"repos":{{"example/trunc":{{"tags":{{"tags":[{{"name":"v9","sha":"{sha}"}}],"truncated":true}},"refs":{{"tags/v9.1.0":{{"sha":"{sha}","found":true}}}},"release_dates":{{"tags/v9.1.0":{{"published_at":"2026-10-12T09:00:00Z"}},"tags/v9":{{"committed_at":"2026-10-12T09:00:00Z"}},"commits/{sha}":{{"committed_at":"2026-10-12T09:00:00Z"}}}}}}}}}}"#
    );
    let tests = [
        ("a commit whose version tag may be missing from the list", format!("uses: example/trunc@{sha}"), false),
        ("a moving tag which may hide a more specific one", "uses: example/trunc@v9".to_string(), false),
        ("a comment that the repository confirms", format!("uses: example/trunc@{sha} # v9.1.0"), true),
        ("a tag written out in full", "uses: example/trunc@v9.1.0".to_string(), true),
    ];
    for (name, step, want) in tests {
        let got = cooldown_findings(fixture(&json), cooldown_cfg("  action-release-cooldown: warning\n"), &[&step]);
        assert_eq!(got.len() == 1, want, "{name}: {got:?}");
        for e in &got {
            assert!(e.message.contains("v9.1.0 was released"), "{name}: judged by the release: {}", e.message);
        }
    }
}

// rule_ref_version_mismatch_fix_test.go

const RVM_CHECKOUT: &str = "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683"; // v4.2.2
const RVM_NO_TAGS: &str = "actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529"; // a commit no tag points to
const TAGS_SHA1: &str = "1111111111111111111111111111111111111111";
const TAGS_SHA2: &str = "2222222222222222222222222222222222222222";
const TAGS_SHA3: &str = "3333333333333333333333333333333333333333";

/// `lintRefVersionMismatch`.
fn lint_ref_version_mismatch(client: Arc<dyn GitHubClient>, src: &str) -> Vec<Error> {
    lint_online(client, None, src).0.into_iter().filter(|e| e.id == "ref-version-mismatch").collect()
}

/// `tagsClient`: example/tags, where v1 is also v1.2 and v1.2.3, v2 is v2.0.1 and v2.0.2 (which version is meant is
/// not known), and "release" is a tag which is not a version.
fn tags_client() -> Arc<dyn GitHubClient> {
    let tags = format!(
        r#"{{"name":"v1","sha":"{TAGS_SHA1}"}},{{"name":"v1.2","sha":"{TAGS_SHA1}"}},{{"name":"v1.2.3","sha":"{TAGS_SHA1}"}},{{"name":"v2","sha":"{TAGS_SHA2}"}},{{"name":"v2.0.1","sha":"{TAGS_SHA2}"}},{{"name":"v2.0.2","sha":"{TAGS_SHA2}"}},{{"name":"release","sha":"{TAGS_SHA3}"}},{{"name":"v3","sha":"{TAGS_SHA3}"}},{{"name":"v3.0.0","sha":"{TAGS_SHA3}"}}"#
    );
    fixture(&format!(
        r#"{{"repos":{{"example/tags":{{"tags":{{"tags":[{tags}]}},"refs":{{"heads/v1":{{"found":false}},"heads/v1.2":{{"found":false}},"heads/v1.2.3":{{"found":false}},"heads/v2":{{"found":false}},"heads/release":{{"found":false}},"heads/v3":{{"found":false}}}}}}}}}}"#
    ))
}

/// `applyFixes` with the mode: the source with the fixes applied, and how many were.
fn apply(src: &str, errs: &[Error], mode: FixMode) -> (String, usize) {
    let (out, n) = apply_fixes(src.as_bytes(), errs, mode);
    (String::from_utf8(out).unwrap(), n)
}

#[test]
fn ref_version_mismatch_fix() {
    let tests = [
        ("another version", "# v3.0.0", "# v4.2.2"),
        ("a moving tag which moved on", "# v4", "# v4.2.2"),
        ("a version which does not exist", "# v4.9.9", "# v4.2.2"),
        ("the words around the version stay", "# tag=v3 (updated by a bot)", "# tag=v4.2.2 (updated by a bot)"),
        (
            "a following comment stays attached",
            "# v3 # jactionlint ignore=unpinned-uses",
            "# v4.2.2 # jactionlint ignore=unpinned-uses",
        ),
        ("no white space after the hash", "#v3", "#v4.2.2"),
        ("ratchet", "# ratchet:actions/checkout@v3", "# ratchet:actions/checkout@v4.2.2"),
        ("ratchet, other case", "# Ratchet:Actions/Checkout@v3", "# Ratchet:Actions/Checkout@v4.2.2"),
    ];
    let mut cases: Vec<(String, String, String)> = tests
        .iter()
        .map(|(n, c, w)| (n.to_string(), format!("uses: {RVM_CHECKOUT} {c}"), format!("uses: {RVM_CHECKOUT} {w}")))
        .collect();
    cases.push((
        "quoted value".into(),
        format!(r#"uses: "{RVM_CHECKOUT}" # v3"#),
        format!(r#"uses: "{RVM_CHECKOUT}" # v4.2.2"#),
    ));
    for (name, step, want) in cases {
        let src = workflow_with(&[&step]);
        let errs = lint_ref_version_mismatch(online_fixture_client(), &src);
        assert_eq!(errs.len(), 1, "{name}: {errs:?}");
        let e = &errs[0];
        let fix = e.fix.as_ref().unwrap_or_else(|| panic!("{name}: an unsafe fix is expected: {:?}", e.no_fix));
        assert!(fix.unsafe_, "{name}: the fix is unsafe");
        assert!(
            e.message.contains("the SHA is wrong") && fix.description.contains("SHA is wrong"),
            "{name}: the message and the fix must say that the SHA can be the wrong part:\n{}\n{}",
            e.message,
            fix.description
        );
        // Plain --fix leaves it, --fix=unsafe applies it
        assert_eq!(apply(&src, &errs, FixMode::Safe), (src.clone(), 0), "{name}: the safe mode applied a fix");
        let (got, n) = apply(&src, &errs, FixMode::Unsafe);
        assert_eq!(n, 1, "{name}: fixes applied");
        assert_eq!(got, workflow_with(&[&want]), "{name}");
        let rest = lint_ref_version_mismatch(online_fixture_client(), &got);
        assert!(rest.is_empty(), "{name}: still reported after the fix: {rest:?}");
    }
}

#[test]
fn ref_version_mismatch_fix_keeps_crlf_and_multibyte() {
    let src = format!(
        "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - name: \"é日本\"\r\n        uses: {RVM_CHECKOUT} # v3 é日本\r\n"
    );
    let errs = lint_ref_version_mismatch(online_fixture_client(), &src);
    assert!(errs.len() == 1 && errs[0].fix.is_some(), "no fix: {errs:?}");
    assert_eq!(apply(&src, &errs, FixMode::Unsafe), (src.replacen("# v3 ", "# v4.2.2 ", 1), 1));
}

#[test]
fn ref_version_mismatch_no_fix() {
    let names = fixture(&format!(
        r#"{{"repos":{{"example/names":{{"tags":{{"tags":[{{"name":"v1.0.0","sha":"{TAGS_SHA1}"}},{{"name":"stable","sha":"{TAGS_SHA2}"}}]}}}}}}}}"#
    ));
    let tests = [
        ("the commit has no tag", online_fixture_client(), format!("uses: {RVM_NO_TAGS} # v4"), "no tag"),
        (
            "two versions of the same specificity",
            tags_client(),
            format!("uses: example/tags@{TAGS_SHA2} # v1.0.0"),
            "several versions",
        ),
        (
            "only tags which are not versions",
            names,
            format!("uses: example/names@{TAGS_SHA2} # v1.0.0"),
            "no version tag",
        ),
    ];
    for (name, client, step, reason) in tests {
        let errs = lint_ref_version_mismatch(client, &workflow_with(&[&step]));
        assert_eq!(errs.len(), 1, "{name}: {errs:?}");
        let e = &errs[0];
        assert!(e.fix.is_none(), "{name}: no fix expected: {:?}", e.fix);
        let nf = e.no_fix.as_ref().unwrap_or_else(|| panic!("{name}: a reason is expected"));
        assert!(nf.code == NoFixCode::NeedsJudgment && nf.reason.contains(reason), "{name}: {nf:?}");
    }
}

#[test]
fn ratchet_comments() {
    // ratchet names the action and its version: the comment is read as the version of the action
    let tests = [
        ("matches the commit", "# ratchet:actions/checkout@v4.2.2", false),
        ("names another version", "# ratchet:actions/checkout@v3.0.0", true),
        ("names another action", "# ratchet:actions/cache@v3", false),
        ("excludes the pin", "# ratchet:exclude", false),
        ("names a branch", "# ratchet:actions/checkout@main", false),
        ("is not at the start", "# see ratchet:actions/checkout@v3", false),
    ];
    for (name, comment, want) in tests {
        let errs = lint_ref_version_mismatch(
            online_fixture_client(),
            &workflow_with(&[&format!("uses: {RVM_CHECKOUT} {comment}")]),
        );
        assert_eq!(!errs.is_empty(), want, "{name}: {errs:?}");
    }
}
