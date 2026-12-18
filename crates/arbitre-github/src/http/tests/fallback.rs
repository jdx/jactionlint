//! online_ghes_fallback_test.go, online_ghes_fallback_release_date_test.go and online_ghes_fallback_registry_test.go:
//! the fallback of an Enterprise Server to github.com. The tests of v2 which run the whole command (fallbackRun) are
//! ported here at the level of the client which `new_default_client` makes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::super::auth::without_token_variables;
#[cfg(unix)]
use super::super::auth::{RunGh, run_gh_auth_token};
use super::super::fallback::{FallbackGitHubClient, add_answers};
use super::super::registry::RegistryEndpoints;
use super::super::{DefaultClientOptions, Env, new_default_client_in};
use super::fake::{FakeGitHub, FakeRegistry, Resp, TempDir, collector, env};
use crate::client::{
    Capability, CompareStatus, Ctx, GitHubAdvisory, GitHubBranchList, GitHubClient, GitHubRepo, GitHubTagList,
    OnlineAnswers, RefNamespace,
};
use crate::error::{Cause, GhError, GhResult, NetFailure, RateLimitError, Sentinel};
use crate::fixture::FixtureGitHubClient;
use crate::session::MAX_CONSECUTIVE_GITHUB_FAILURES;

const GHES_TOKEN: &str = "ghes-token";
const DOTCOM_TOKEN: &str = "dotcom-token";

fn fixture(data: &str) -> Arc<FixtureGitHubClient> {
    Arc::new(FixtureGitHubClient::new(data.as_bytes()).unwrap())
}

/// `stubClient`: answers every question of a repository with the error, and counts the questions.
#[derive(Default)]
struct StubClient {
    err: Mutex<Option<GhError>>,
    repo: Mutex<Option<GitHubRepo>>,
    n: AtomicUsize,
}

impl StubClient {
    fn failing(e: GhError) -> Arc<StubClient> {
        Arc::new(StubClient { err: Mutex::new(Some(e)), ..Default::default() })
    }

    fn with_repo() -> Arc<StubClient> {
        Arc::new(StubClient { repo: Mutex::new(Some(GitHubRepo::default())), ..Default::default() })
    }
}

impl GitHubClient for StubClient {
    fn repository(&self, _: &Ctx, _: &str, _: &str) -> GhResult<GitHubRepo> {
        self.n.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = self.err.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(self.repo.lock().unwrap().clone().unwrap_or_default())
    }
    fn tags(&self, _: &Ctx, _: &str, _: &str) -> GhResult<GitHubTagList> {
        unimplemented!()
    }
    fn resolve_ref(&self, _: &Ctx, _: &str, _: &str, _: RefNamespace, _: &str) -> GhResult<(String, bool)> {
        unimplemented!()
    }
    fn branches(&self, _: &Ctx, _: &str, _: &str, _: usize) -> GhResult<GitHubBranchList> {
        unimplemented!()
    }
    fn compare(&self, _: &Ctx, _: &str, _: &str, _: &str, _: &str) -> GhResult<CompareStatus> {
        unimplemented!()
    }
    fn advisories(&self, _: &Ctx, _: &str, _: &str) -> GhResult<Vec<GitHubAdvisory>> {
        unimplemented!()
    }
}

fn not_found() -> GhError {
    GhError::with("x", Sentinel::NotFound)
}

fn timeout() -> GhError {
    GhError::of("dial: i/o timeout", Cause::Net(NetFailure::Timeout))
}

fn rate_limited() -> GhError {
    let rl = RateLimitError { reset: Some(SystemTime::now() + Duration::from_secs(3600)), ..Default::default() };
    let text = rl.text(SystemTime::now());
    GhError::rate_limit(rl, text)
}

fn host_scoped(e: &GhError) -> bool {
    !e.host().is_empty()
}

/// The routing, without HTTP: the first host which has the repository answers everything about it.
#[test]
fn routing() {
    let a40 = "1".repeat(40);
    let b40 = "4".repeat(40);
    let primary = fixture(&format!(
        r#"{{"repos":{{"corp/a":{{"repo":{{"archived":false}},"tags":{{"tags":[{{"name":"v1","sha":"{a40}"}}]}}}},"corp/gone":{{"missing":true}},"actions/checkout":{{"missing":true}},"both/x":{{"repo":{{"default_branch":"server"}},"tags":{{"tags":[]}}}}}}}}"#
    ));
    let secondary = fixture(&format!(
        r#"{{"repos":{{"actions/checkout":{{"repo":{{"archived":false}},"tags":{{"tags":[{{"name":"v4","sha":"{b40}"}}]}},"advisories":{{"list":[{{"id":"GHSA-x","summary":"s","vulnerabilities":[]}}]}}}},"corp/gone":{{"missing":true}},"corp/a":{{"missing":true}},"both/x":{{"repo":{{"default_branch":"dotcom"}},"tags":{{"tags":[]}}}}}}}}"#
    ));
    let c = FallbackGitHubClient::new(primary.clone(), secondary.clone());
    let ctx = Ctx::new();
    let tags = c.tags(&ctx, "corp", "a").unwrap();
    assert!(tags.tags.len() == 1 && tags.tags[0].name == "v1", "{tags:?}");
    let tags = c.tags(&ctx, "actions", "checkout").unwrap();
    assert!(tags.tags.len() == 1 && tags.tags[0].name == "v4", "{tags:?}");
    assert_eq!(c.repository(&ctx, "both", "x").unwrap().default_branch, "server", "the Server must win");
    assert!(c.repository(&ctx, "corp", "gone").unwrap_err().is(Sentinel::NotFound), "on neither host");
    assert!(c.tags(&ctx, "corp", "gone").unwrap_err().is(Sentinel::NotFound), "on neither host");
    // The advisories are the ones of github.com
    if let Ok(adv) = c.advisories(&ctx, "corp", "a") {
        assert!(adv.is_empty(), "{adv:?}");
    }
    let adv = c.advisories_for_packages(&ctx, &["actions/checkout".into()]).unwrap();
    assert_eq!(adv.len(), 1);
    // Every repository is routed once
    let calls = primary.calls() + secondary.calls();
    c.repository(&ctx, "actions", "checkout").unwrap();
    assert_eq!(primary.calls() + secondary.calls(), calls, "the route of a repository is not remembered");
}

#[test]
fn without_token_variables_of_gh() {
    let e: Vec<(String, String)> = [
        ("PATH", "/bin"),
        ("GH_TOKEN", "a"),
        ("github_token", "b"),
        ("GITHUB_TOKEN", "c"),
        ("GH_HOST", "x"),
        ("GITHUB_TOKEN_OF_SOMEONE", "d"),
        ("GH_ENTERPRISE_TOKEN", "e"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let got: Vec<String> = without_token_variables(&e).iter().map(|(k, v)| format!("{k}={v}")).collect();
    assert_eq!(got.join(" "), "PATH=/bin GH_HOST=x GITHUB_TOKEN_OF_SOMEONE=d GH_ENTERPRISE_TOKEN=e");
}

/// The environments of the workflow are the ones of the Server, and the wrapper has no owner lookup.
#[test]
fn environments_are_the_servers() {
    let primary = fixture(
        r#"{"repos":{"corp/ci":{"repo":{},"environments":{"release":{"found":true,"required_reviewers":true}}}}}"#,
    );
    let secondary = fixture("{}");
    let c = FallbackGitHubClient::new(primary, secondary.clone());
    let env = c.environment(&Ctx::new(), "corp", "ci", "release").unwrap();
    assert!(env.required_reviewers, "{env:?}");
    assert_eq!(secondary.calls(), 0, "github.com was asked about an environment");
    assert!(!c.supports(Capability::Owners), "the owner lookup of github.com says nothing about a Server");
}

/// A github.com which does not answer is not asked again after a few timeouts in a row.
#[test]
fn stops_asking_a_github_com_which_times_out() {
    let primary = StubClient::failing(not_found());
    let secondary = StubClient::failing(timeout());
    let c = FallbackGitHubClient::new(primary.clone(), secondary.clone());
    for i in 0..10 {
        let e = c.repository(&Ctx::new(), "o", &format!("r{i}")).unwrap_err();
        assert!(host_scoped(&e), "repository {i}: the failure of github.com must be the one of a host: {e}");
    }
    assert_eq!(secondary.n.load(Ordering::SeqCst), MAX_CONSECUTIVE_GITHUB_FAILURES as usize);
    assert_eq!(primary.n.load(Ordering::SeqCst), 10);
}

/// A failure in between which is not one of an outage starts the count again.
#[test]
fn counts_failures_in_a_row() {
    let c = FallbackGitHubClient::new(StubClient::failing(not_found()), Arc::new(StubClient::default()));
    for _ in 0..MAX_CONSECUTIVE_GITHUB_FAILURES - 1 {
        let _ = c.after_secondary::<()>(Err(timeout()));
    }
    let _ = c.after_secondary(Ok(()));
    for _ in 0..MAX_CONSECUTIVE_GITHUB_FAILURES - 1 {
        let _ = c.after_secondary::<()>(Err(timeout()));
    }
    assert!(c.secondary_down().is_none(), "github.com was given up too early");
    let _ = c.after_secondary::<()>(Err(timeout()));
    assert!(c.secondary_down().is_some(), "github.com was not given up");
}

/// Without a fallback the advice is the one it always was.
#[test]
fn rate_limit_advice_without_a_fallback() {
    let now = SystemTime::now();
    let s = RateLimitError::default().text(now);
    assert!(s.contains("GITHUB_TOKEN"), "{s}");
    let s = RateLimitError { token_hint: "X or Y".into(), ..Default::default() }.text(now);
    assert!(!s.contains("GITHUB_TOKEN") && s.contains("X or Y"), "{s}");
    let s = RateLimitError { authenticated: true, token_hint: "X".into(), ..Default::default() }.text(now);
    assert!(!s.contains('X'), "a request with a token needs no advice: {s}");
}

/// The count of failures in a row restarts at every answer of github.com.
#[test]
fn any_answer_of_github_com_ends_the_streak() {
    type Answer = fn(&FallbackGitHubClient, &StubClient);
    let cases: [(&str, Answer); 4] = [
        ("a repository which it has", |c, sec| {
            *sec.err.lock().unwrap() = None;
            *sec.repo.lock().unwrap() = Some(GitHubRepo::default());
            let _ = c.repository(&Ctx::new(), "o", "found");
        }),
        ("a repository which it does not have", |c, sec| {
            *sec.err.lock().unwrap() = Some(not_found());
            let _ = c.repository(&Ctx::new(), "o", "missing");
        }),
        ("a refusal", |c, _| {
            let _ = c.after_secondary::<()>(Err(GhError::status(403, String::new())));
        }),
        ("a rejected request", |c, _| {
            let _ = c.after_secondary::<()>(Err(GhError::status(422, String::new())));
        }),
    ];
    for (name, answer) in cases {
        let sec = StubClient::failing(timeout());
        let c = FallbackGitHubClient::new(StubClient::failing(not_found()), sec.clone());
        for _ in 0..MAX_CONSECUTIVE_GITHUB_FAILURES - 1 {
            let _ = c.after_secondary::<()>(Err(timeout()));
        }
        answer(&c, &sec);
        for _ in 0..MAX_CONSECUTIVE_GITHUB_FAILURES - 1 {
            let _ = c.after_secondary::<()>(Err(timeout()));
        }
        assert!(c.secondary_down().is_none(), "{name}: given up although it answered in between");
        let _ = c.after_secondary::<()>(Err(timeout()));
        assert!(c.secondary_down().is_some(), "{name}: not given up after failures in a row");
    }
    // A server error is an outage, like a timeout
    let c = FallbackGitHubClient::new(Arc::new(StubClient::default()), Arc::new(StubClient::default()));
    for _ in 0..MAX_CONSECUTIVE_GITHUB_FAILURES {
        let _ = c.after_secondary::<()>(Err(GhError::status(502, String::new())));
    }
    assert!(c.secondary_down().is_some(), "server errors in a row did not make github.com down");
}

#[test]
fn releases_are_of_the_host_which_has_the_repository() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"releases":{"v1":{"found":true,"immutable":true}}},"actions/checkout":{"missing":true},"both/x":{"repo":{},"releases":{"v1":{"found":true}}}}}"#,
    );
    let secondary = fixture(
        r#"{"repos":{"actions/checkout":{"repo":{},"releases":{"v4.2.2":{"found":true,"immutable":true},"v4":{"found":false}}},"both/x":{"repo":{},"releases":{"v1":{"found":true,"immutable":true}}}}}"#,
    );
    let c = FallbackGitHubClient::new(primary.clone(), secondary);
    let ctx = Ctx::new();
    assert!(c.release(&ctx, "corp", "a", "v1").unwrap().immutable);
    assert!(c.release(&ctx, "actions", "checkout", "v4.2.2").unwrap().immutable);
    let before = primary.calls();
    assert!(c.release(&ctx, "actions", "checkout", "v4").unwrap_err().is(Sentinel::NotFound));
    assert_eq!(primary.calls(), before, "the Server was asked about a repository of github.com");
    assert!(!c.release(&ctx, "both", "x", "v1").unwrap().immutable, "the Server must win");
}

#[test]
fn release_with_github_com_down() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"releases":{"v1":{"found":true,"immutable":true}}},"actions/checkout":{"missing":true},"actions/setup-go":{"missing":true}}}"#,
    );
    let secondary = StubClient::failing(rate_limited());
    let c = FallbackGitHubClient::new(primary, secondary.clone());
    let ctx = Ctx::new();
    let e = c.release(&ctx, "actions", "checkout", "v4.2.2").unwrap_err();
    assert!(host_scoped(&e) && e.is(Sentinel::RateLimited), "want the rate limit of the host: {e}");
    assert!(c.release(&ctx, "corp", "a", "v1").unwrap().immutable, "the Server must go on");
    assert!(c.release(&ctx, "actions", "setup-go", "v7.0.0").unwrap_err().is(Sentinel::RateLimited));
    assert_eq!(secondary.n.load(Ordering::SeqCst), 1, "github.com is not asked again");
}

#[test]
fn release_and_release_date_without_lookup() {
    let c = FallbackGitHubClient::new(StubClient::with_repo(), Arc::new(StubClient::default()));
    assert!(c.release(&Ctx::new(), "o", "r", "v1").unwrap_err().is(Sentinel::NoReleaseLookup));
    let c = FallbackGitHubClient::new(StubClient::with_repo(), Arc::new(StubClient::default()));
    assert!(c.release_date(&Ctx::new(), "o", "r", "v1", "").unwrap_err().is(Sentinel::ReleaseDatesUnsupported));
}

#[test]
fn files_are_of_the_host_which_has_the_repository() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"files":{"v1:action.yml":{"found":true,"content":"server"}}},"actions/checkout":{"missing":true},"both/x":{"repo":{},"files":{"v1:action.yml":{"found":true,"content":"server"}}}}}"#,
    );
    let secondary = fixture(
        r#"{"repos":{"actions/checkout":{"repo":{},"files":{"v4:action.yml":{"found":true,"content":"github.com"}}},"both/x":{"repo":{},"files":{"v1:action.yml":{"found":true,"content":"github.com"}}}}}"#,
    );
    let c = FallbackGitHubClient::new(primary.clone(), secondary);
    let ctx = Ctx::new();
    for (owner, repo, rf, want) in
        [("corp", "a", "v1", "server"), ("actions", "checkout", "v4", "github.com"), ("both", "x", "v1", "server")]
    {
        assert_eq!(c.file_content(&ctx, owner, repo, rf, "action.yml").unwrap(), want.as_bytes(), "{owner}/{repo}");
    }
    let before = primary.calls();
    assert!(c.file_content(&ctx, "actions", "checkout", "v4", "other.yml").unwrap_err().is(Sentinel::NotFound));
    assert_eq!(primary.calls(), before, "the Server was asked for a file of a repository of github.com");
}

#[test]
fn file_with_github_com_down() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"files":{"v1:action.yml":{"found":true,"content":"server"}}},"actions/checkout":{"missing":true}}}"#,
    );
    let c = FallbackGitHubClient::new(primary, StubClient::failing(rate_limited()));
    let ctx = Ctx::new();
    let e = c.file_content(&ctx, "actions", "checkout", "v4", "action.yml").unwrap_err();
    assert!(host_scoped(&e) && e.is(Sentinel::RateLimited), "want the rate limit of the host: {e}");
    assert_eq!(c.file_content(&ctx, "corp", "a", "v1", "action.yml").unwrap(), b"server");
}

#[test]
fn release_dates_are_of_the_host_which_has_the_repository() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"release_dates":{"tags/v1":{"published_at":"2026-10-01T00:00:00Z"}}},"actions/checkout":{"missing":true},"both/x":{"repo":{},"release_dates":{"tags/v1":{"published_at":"2026-10-02T00:00:00Z"}}}}}"#,
    );
    let secondary = fixture(
        r#"{"repos":{"actions/checkout":{"repo":{},"release_dates":{"tags/v4.2.2":{"published_at":"2024-10-23T00:00:00Z"}}},"both/x":{"repo":{},"release_dates":{"tags/v1":{"published_at":"2020-01-01T00:00:00Z"}}}}}"#,
    );
    let c = FallbackGitHubClient::new(primary.clone(), secondary);
    let ctx = Ctx::new();
    let year = |d: crate::client::GitHubReleaseDate| crate::time::utc_fields(d.published_at.unwrap()).0;
    assert_eq!(year(c.release_date(&ctx, "corp", "a", "v1", "").unwrap()), 2026, "the Server has it");
    let before = primary.calls();
    assert_eq!(year(c.release_date(&ctx, "actions", "checkout", "v4.2.2", "").unwrap()), 2024);
    assert_eq!(primary.calls(), before + 1, "the question where the repository is, and nothing else");
    assert_eq!(year(c.release_date(&ctx, "both", "x", "v1", "").unwrap()), 2026, "the Server must win");
}

#[test]
fn release_date_with_github_com_down() {
    let primary = fixture(
        r#"{"repos":{"corp/a":{"repo":{},"release_dates":{"tags/v1":{"published_at":"2026-10-01T00:00:00Z"}}},"actions/checkout":{"missing":true},"actions/setup-go":{"missing":true}}}"#,
    );
    let secondary = StubClient::failing(rate_limited());
    let c = FallbackGitHubClient::new(primary, secondary.clone());
    let ctx = Ctx::new();
    let e = c.release_date(&ctx, "actions", "checkout", "v4.2.2", "").unwrap_err();
    assert!(host_scoped(&e) && e.is(Sentinel::RateLimited), "{e}");
    assert!(c.release_date(&ctx, "corp", "a", "v1", "").unwrap().published_at.is_some(), "the Server must go on");
    assert!(c.release_date(&ctx, "actions", "setup-go", "v7.0.0", "").unwrap_err().is(Sentinel::RateLimited));
    assert_eq!(secondary.n.load(Ordering::SeqCst), 1);
}

/// Every field of the answers is added up.
#[test]
fn answers_of_both_hosts_are_added_up_field_by_field() {
    let mut a = OnlineAnswers {
        network: 1,
        cache: 1,
        stale: 1,
        immutable: 1,
        oldest_fetched: "2026-02-01T00:00:00Z".into(),
        cache_ttl_seconds: 1,
    };
    let b = OnlineAnswers {
        network: 2,
        cache: 2,
        stale: 2,
        immutable: 2,
        oldest_fetched: "2026-01-01T00:00:00Z".into(),
        cache_ttl_seconds: 2,
    };
    add_answers(&mut a, &b);
    let want = OnlineAnswers {
        network: 3,
        cache: 3,
        stale: 3,
        immutable: 3,
        oldest_fetched: "2026-01-01T00:00:00Z".into(),
        cache_ttl_seconds: 2,
    };
    assert_eq!(a, want);
}

/// `newTwoHosts`: a fake Enterprise Server and a fake github.com. The Server has corp/internal and, when `both` is
/// set, actions/checkout too. github.com has actions/checkout and example/archived.
struct TwoHosts {
    ghes: FakeGitHub,
    dotcom: FakeGitHub,
}

impl TwoHosts {
    fn new(both: bool) -> TwoHosts {
        let h = TwoHosts { ghes: FakeGitHub::new(), dotcom: FakeGitHub::new() };
        h.ghes.json("/repos/corp/internal", r#"{"archived":true,"default_branch":"main","private":true}"#);
        h.ghes.json("/repos/corp/internal/tags", "[]");
        if both {
            h.ghes.json("/repos/actions/checkout", r#"{"archived":false,"default_branch":"main"}"#);
            h.ghes.json("/repos/actions/checkout/tags", "[]");
        }
        h.ghes.json("/advisories", "[]");
        h.dotcom.json("/repos/actions/checkout", r#"{"archived":false,"default_branch":"main"}"#);
        h.dotcom.json("/repos/actions/checkout/tags", "[]");
        h.dotcom.json("/repos/example/archived", r#"{"archived":true,"default_branch":"main"}"#);
        h.dotcom.json("/repos/example/archived/tags", "[]");
        h.dotcom.json("/advisories", "[]");
        h
    }

    /// The client of a run with GITHUB_API_URL at the Server, its token in GITHUB_TOKEN and GITHUB_COM_TOKEN set,
    /// plus `vars`, which replace these.
    fn client(
        &self,
        fallback: bool,
        vars: &[(&str, &str)],
        tweak: impl FnOnce(&mut DefaultClientOptions, &mut Env),
    ) -> (Arc<dyn GitHubClient>, Arc<Mutex<Vec<String>>>) {
        let cache = self.ghes.tempdir();
        let mut all: Vec<(&str, &str)> = vec![
            ("GITHUB_API_URL", &self.ghes.url),
            ("GITHUB_TOKEN", GHES_TOKEN),
            ("GITHUB_COM_TOKEN", DOTCOM_TOKEN),
            ("XDG_CACHE_HOME", &cache),
        ];
        for (k, v) in vars {
            all.retain(|(k2, _)| k2 != k);
            all.push((k, v));
        }
        let mut e = Env {
            getenv: env(&all),
            read_file: Arc::new(|n: &str| Err(format!("open {n}: no such file or directory"))),
            run_gh: None,
            run_gh_keyring: None,
            github_com_api_url: self.dotcom.url.clone(),
            registry: RegistryEndpoints::default(),
            owner_lookup_host: String::new(),
        };
        let (ns, notify) = collector();
        let mut o = DefaultClientOptions { notify: Some(notify), ..Default::default() };
        o.options.github_com_fallback = Some(fallback);
        tweak(&mut o, &mut e);
        (new_default_client_in(o, &e).unwrap().0, ns)
    }

    /// The lookups of the four repositories of `fallbackRun`.
    fn lookups(&self, c: &Arc<dyn GitHubClient>) {
        let ctx = Ctx::new();
        for (owner, repo) in
            [("corp", "internal"), ("actions", "checkout"), ("example", "archived"), ("nowhere", "none")]
        {
            if c.repository(&ctx, owner, repo).is_ok() {
                c.tags(&ctx, owner, repo).unwrap();
            }
        }
    }
}

#[test]
fn github_com_fallback_routes_by_repository() {
    let h = TwoHosts::new(false);
    let (c, _) = h.client(true, &[], |_, _| {});
    let ctx = Ctx::new();
    assert!(c.repository(&ctx, "corp", "internal").unwrap().archived);
    assert!(c.repository(&ctx, "example", "archived").unwrap().archived);
    assert!(!c.repository(&ctx, "actions", "checkout").unwrap().archived);
    assert!(c.repository(&ctx, "nowhere", "none").unwrap_err().is(Sentinel::NotFound));
    h.lookups(&c);
    for (p, n) in [
        ("/repos/corp/internal", 1),
        ("/repos/actions/checkout", 1),
        ("/repos/example/archived", 1),
        ("/repos/nowhere/none", 1),
    ] {
        assert_eq!(h.ghes.count(p), n, "Server: {p}");
    }
    for p in ["/repos/actions/checkout/tags", "/repos/example/archived/tags"] {
        assert_eq!(h.ghes.count(p), 0, "Server: a request for {p}, which it does not have");
    }
    for (p, n) in [
        ("/repos/actions/checkout", 1),
        ("/repos/example/archived", 1),
        ("/repos/nowhere/none", 1),
        ("/repos/corp/internal", 0),
    ] {
        assert_eq!(h.dotcom.count(p), n, "github.com: {p}");
    }
    // Both hosts' answers are counted
    assert_eq!(c.answer_stats().network as usize, h.ghes.total() + h.dotcom.total());
}

/// Every token goes to its own host, and without GITHUB_COM_TOKEN github.com is asked without a token, never with
/// the one of the Server.
#[test]
fn github_com_fallback_tokens_stay_with_their_host() {
    let h = TwoHosts::new(false);
    let (c, _) = h.client(true, &[("GH_TOKEN", "gh-token-of-the-server")], |_, _| {});
    h.lookups(&c);
    assert!(h.ghes.auth().iter().all(|a| *a == format!("Bearer {GHES_TOKEN}")), "{:?}", h.ghes.auth());
    assert!(!h.dotcom.auth().is_empty(), "github.com was not asked");
    assert!(h.dotcom.auth().iter().all(|a| *a == format!("Bearer {DOTCOM_TOKEN}")), "{:?}", h.dotcom.auth());

    let h = TwoHosts::new(false);
    let (c, ns) = h.client(true, &[("GITHUB_COM_TOKEN", ""), ("GH_TOKEN", "")], |_, _| {});
    h.lookups(&c);
    assert!(!h.dotcom.auth().is_empty(), "github.com was not asked");
    assert!(h.dotcom.auth().iter().all(|a| a.is_empty()), "{:?}", h.dotcom.auth());
    let ns = ns.lock().unwrap().join("\n");
    assert!(ns.contains("GITHUB_COM_TOKEN"), "no notice about the missing token for github.com:\n{ns}");
}

#[test]
fn github_com_fallback_token_sources() {
    // variable of the option
    let h = TwoHosts::new(false);
    let (c, _) = h.client(true, &[("GITHUB_COM_TOKEN", ""), ("MY_DOTCOM", "mine")], |o, _| {
        o.options.github_com_token_env = "MY_DOTCOM".into();
    });
    h.lookups(&c);
    assert!(!h.dotcom.auth().is_empty() && h.dotcom.auth().iter().all(|a| a == "Bearer mine"), "{:?}", h.dotcom.auth());
    // file of the option
    let h = TwoHosts::new(false);
    let dir = TempDir::new();
    let f = dir.join("token");
    std::fs::write(&f, "from-file\n").unwrap();
    let (c, _) = h.client(true, &[], |o, e| {
        o.options.github_com_token_file = f.clone();
        e.read_file = Arc::new(super::super::auth::read_token_file_limited);
    });
    h.lookups(&c);
    assert!(h.dotcom.auth().iter().all(|a| a == "Bearer from-file"), "{:?}", h.dotcom.auth());
}

/// Without the option the Server is the only host; with it, the Server wins when both have the repository; and a
/// failure of the Server is no reason to ask github.com.
#[test]
fn github_com_fallback_is_opt_in_and_only_for_not_found() {
    let h = TwoHosts::new(false);
    let (c, _) = h.client(false, &[], |_, _| {});
    h.lookups(&c);
    assert_eq!(h.dotcom.total(), 0, "github.com was asked without the option");

    let h = TwoHosts::new(true);
    let (c, _) = h.client(true, &[], |_, _| {});
    h.lookups(&c);
    assert_eq!(h.ghes.count("/repos/actions/checkout"), 1);
    assert_eq!(h.dotcom.count("/repos/actions/checkout") + h.dotcom.count("/repos/actions/checkout/tags"), 0);

    for status in [403, 500] {
        let h = TwoHosts::new(false);
        h.ghes.handle("/repos/actions/checkout", move |_| Resp::with(status, r#"{"message":"no"}"#));
        let (c, _) = h.client(true, &[], |o, _| {
            o.options.max_rate_limit_wait = Some(0);
            o.options.retries = Some(0);
        });
        h.lookups(&c);
        assert_eq!(h.dotcom.count("/repos/actions/checkout"), 0, "github.com was asked after a {status} of the Server");
    }
}

/// The fallback means nothing for github.com.
#[test]
fn github_com_fallback_has_no_effect_on_github_com() {
    let f = FakeGitHub::new();
    let cache = f.tempdir();
    let e = Env {
        getenv: env(&[("GITHUB_TOKEN", "tok"), ("XDG_CACHE_HOME", &cache)]),
        read_file: Arc::new(|n: &str| Err(format!("open {n}: no such file or directory"))),
        run_gh: None,
        run_gh_keyring: None,
        github_com_api_url: f.url.clone(),
        registry: RegistryEndpoints::default(),
        owner_lookup_host: String::new(),
    };
    let (ns, notify) = collector();
    let mut o = DefaultClientOptions { notify: Some(notify), ..Default::default() };
    o.options.github_com_fallback = Some(true);
    let (c, _) = new_default_client_in(o, &e).unwrap();
    // The client of api.github.com looks up owners; the fallback does not
    assert!(c.supports(Capability::Owners), "api.github.com is the primary host: nothing to fall back to");
    assert!(ns.lock().unwrap().join("\n").contains("no effect"), "{:?}", ns.lock().unwrap());
}

/// The advice of a rate limit of github.com names the token of github.com, not the one of the Server.
#[test]
fn github_com_fallback_rate_limit_advice_is_for_github_com() {
    let h = TwoHosts::new(false);
    for p in ["/repos/actions/checkout", "/repos/example/archived", "/repos/nowhere/none", "/advisories"] {
        h.dotcom.handle(p, |_| {
            Resp::with(403, r#"{"message":"API rate limit exceeded"}"#)
                .header("X-RateLimit-Remaining", "0")
                .header("X-RateLimit-Reset", "4102444800") // 2100
        });
    }
    let (c, _) = h.client(true, &[("GITHUB_COM_TOKEN", ""), ("GH_TOKEN", "")], |_, _| {});
    let ctx = Ctx::new();
    let e = c.repository(&ctx, "actions", "checkout").unwrap_err();
    assert!(e.is(Sentinel::RateLimited) && e.host() == "api.github.com", "{e}");
    assert!(!e.text().contains("GITHUB_TOKEN") && !e.text().contains("GH_TOKEN"), "{e}");
    assert!(e.text().contains("GITHUB_COM_TOKEN"), "the advice does not name the token of the fallback: {e}");
    // The Server still answers, and github.com is not asked again
    assert!(c.repository(&ctx, "corp", "internal").unwrap().archived);
    assert!(c.repository(&ctx, "example", "archived").unwrap_err().is(Sentinel::RateLimited));
    assert_eq!(h.dotcom.total(), 1, "requests to github.com after its rate limit was reached");
}

/// `fakeGH`: a gh which prints $GH_TOKEN or $GITHUB_TOKEN when one is set, and else what "gh auth login" stored.
#[cfg(unix)]
fn fake_gh() -> TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let script = "#!/bin/sh\nif [ -n \"$GH_TOKEN\" ]; then echo \"$GH_TOKEN\"; elif [ -n \"$GITHUB_TOKEN\" ]; then echo \"$GITHUB_TOKEN\"; else echo keyring-token; fi\n";
    let p = dir.join("gh");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// gh must not be able to print the token of the Server for github.com.
#[cfg(unix)]
#[test]
fn github_com_fallback_gh_does_not_see_the_token_of_the_server() {
    let dir = fake_gh();
    let e: Vec<(String, String)> =
        vec![("GH_TOKEN".into(), "server-gh-token".into()), ("GITHUB_TOKEN".into(), "server-github-token".into())];
    let ctx = Ctx::new();
    let out = run_gh_auth_token(&ctx, "github.com", &dir.path(), &e, true).unwrap();
    assert_eq!(out.trim(), "keyring-token");
    // What the probe shows for the other function: this is what the sanitizing is for
    let out = run_gh_auth_token(&ctx, "github.com", &dir.path(), &e, false).unwrap();
    assert_eq!(out.trim(), "server-gh-token");
}

/// End to end: with no GITHUB_COM_TOKEN, the token of github.com is the one of the keyring of gh.
#[cfg(unix)]
#[test]
fn github_com_fallback_token_from_gh_is_not_the_token_of_the_server() {
    let h = TwoHosts::new(false);
    let dir = fake_gh();
    let path = dir.path();
    let proc_env: Vec<(String, String)> =
        vec![("GH_TOKEN".into(), "server-gh-token".into()), ("GITHUB_TOKEN".into(), GHES_TOKEN.into())];
    let gh = |keyring_only: bool| -> RunGh {
        let (path, proc_env) = (path.clone(), proc_env.clone());
        Arc::new(move |ctx: &Ctx, host: &str| run_gh_auth_token(ctx, host, &path, &proc_env, keyring_only))
    };
    let (c, _) = h.client(true, &[("GITHUB_COM_TOKEN", ""), ("GH_TOKEN", "server-gh-token")], |_, e| {
        e.run_gh = Some(gh(false));
        e.run_gh_keyring = Some(gh(true));
    });
    h.lookups(&c);
    assert!(!h.dotcom.auth().is_empty(), "github.com was not asked");
    assert!(h.dotcom.auth().iter().all(|a| a == "Bearer keyring-token"), "{:?}", h.dotcom.auth());
    assert!(h.ghes.auth().iter().all(|a| *a == format!("Bearer {GHES_TOKEN}")), "{:?}", h.ghes.auth());
}

/// `ghcrRequestsOf`: the credentials which reached ghcr.io (a fake which denies every manifest, so that the token is
/// tried) when the image client of the run asks for a private image.
fn ghcr_credentials(api_url: &str, token: &str, fallback: bool, dotcom_token: &str) -> Vec<String> {
    let ghcr = FakeRegistry::new();
    ghcr.manifest(|_| Resp::status(404));
    let cache = TempDir::new();
    let cache_path = cache.path();
    let e = Env {
        getenv: env(&[
            ("GITHUB_API_URL", api_url),
            ("GITHUB_TOKEN", token),
            ("GITHUB_COM_TOKEN", dotcom_token),
            ("XDG_CACHE_HOME", &cache_path),
        ]),
        read_file: Arc::new(|n: &str| Err(format!("open {n}: no such file or directory"))),
        run_gh: None,
        run_gh_keyring: None,
        // Never asked: only the registry is
        github_com_api_url: "https://api.github.com".into(),
        registry: RegistryEndpoints { hub_auth: String::new(), hub_registry: String::new(), ghcr: ghcr.url.clone() },
        owner_lookup_host: String::new(),
    };
    let mut o = DefaultClientOptions::default();
    o.options.github_com_fallback = Some(fallback);
    let (_, img) = new_default_client_in(o, &e).unwrap();
    let _ = img.expect("an image client").image_digest(&Ctx::new(), "ghcr.io", "acme/private", "1");
    let (tokens, manifests) = ghcr.requests();
    let mut creds = Vec::new();
    for r in tokens.iter().chain(manifests.iter()) {
        let auth = r.split('|').nth(1).unwrap_or("");
        let auth = match auth.strip_prefix("Basic ") {
            Some(b) => String::from_utf8(super::super::util::base64_decode(b).unwrap()).unwrap(),
            None => auth.to_string(),
        };
        if !auth.is_empty() && !auth.starts_with("Bearer t-") {
            creds.push(auth);
        }
    }
    creds
}

/// ghcr.io is the registry of github.com. An Enterprise Server without the fallback gives it no token, and with the
/// fallback it gets the token of github.com, never the one of the Server.
#[test]
fn ghcr_never_gets_the_token_of_the_server() {
    let server = "https://ghes.example.com/api/v3";
    assert!(ghcr_credentials(server, "server-token", false, "").is_empty(), "a Server without the fallback");
    let got = ghcr_credentials(server, "server-token", true, "dotcom-token");
    assert!(!got.is_empty(), "the token of github.com was not used for the private image");
    for cred in got {
        assert!(!cred.contains("server-token") && cred.contains("dotcom-token"), "wrong credentials: {cred}");
    }
    assert!(ghcr_credentials(server, "server-token", true, "").is_empty(), "the fallback without a token");
    // api.github.com itself: its token is the one of ghcr.io
    let got = ghcr_credentials("", "dotcom-token", false, "");
    assert!(!got.is_empty() && got.iter().all(|c| c.contains("dotcom-token")), "{got:?}");
}
