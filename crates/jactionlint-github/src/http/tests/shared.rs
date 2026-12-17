//! github_http_shared_test.go and github_http_purge_test.go: which cached answers serve which credentials. An answer
//! fetched without a token serves every run; one fetched with a token serves only that token (v2 shares it with
//! every other token while the repository is known to be public).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use super::super::cache::{CacheEntry, cache_key};
use super::super::client::{HttpGitHubClient, HttpGitHubOptions};
use super::fake::{FakeGitHub, Resp};
use crate::client::{Ctx, GitHubBranchScan, GitHubClient};
use crate::error::{GhResult, Sentinel};

const HOUR: Duration = Duration::from_secs(3600);
const MINUTE: Duration = Duration::from_secs(60);

fn o() -> HttpGitHubOptions {
    HttpGitHubOptions::default()
}

fn at(c: HttpGitHubClient, t: SystemTime) -> HttpGitHubClient {
    let mut c = c;
    c.now = Arc::new(move || t);
    c
}

fn tags_json(name: &str, c: char) -> String {
    format!(r#"[{{"name":"{name}","commit":{{"sha":"{}"}}}}]"#, c.to_string().repeat(40))
}

fn not_cached<T: std::fmt::Debug>(r: GhResult<T>) -> bool {
    matches!(r, Err(e) if e.is(Sentinel::NotCached))
}

/// An answer fetched with a token serves that token only, whether the repository is public or not: no other token
/// and no run without one gets it from the cache, and no request is made to find out whether the repository is
/// public. v2 shared it with every other token when the repository was public.
#[test]
fn a_token_answer_serves_only_that_token() {
    let sha = "a".repeat(40);
    for (name, repo) in [
        ("public", r#"{"private":false,"visibility":"public","default_branch":"main"}"#),
        ("private", r#"{"private":true,"visibility":"private","default_branch":"main"}"#),
    ] {
        let f = FakeGitHub::new();
        f.json("/repos/o/r", repo);
        f.json("/repos/o/r/tags", &tags_json("v1", 'a'));
        f.json("/repos/o/r/contents/action.yml", &super::files::contents_json("name: x\n"));
        f.handle("/graphql", |_| Resp::ok(SCAN_BODY));
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let cl = |token: &str, offline: bool| {
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() })
        };
        let a = cl("token-a", false);
        a.repository(&ctx, "o", "r").unwrap();
        a.tags(&ctx, "o", "r").unwrap();
        a.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap();
        a.commit_on_any_branch(&ctx, "o", "r", &sha, 10).unwrap();
        assert_eq!(f.count("/repos/o/r"), 1, "{name}: the visibility was asked again");

        let own = cl("token-a", true);
        assert!(own.repository(&ctx, "o", "r").is_ok(), "{name}: the token's own answer");
        assert!(own.tags(&ctx, "o", "r").is_ok(), "{name}: the token's own answer");
        assert!(own.commit_on_any_branch(&ctx, "o", "r", &sha, 10).is_ok(), "{name}: the token's own scan");
        for tok in ["", "token-b"] {
            let c = cl(tok, true);
            assert!(not_cached(c.repository(&ctx, "o", "r")), "{name}, token {tok:?}: the repository was shared");
            assert!(not_cached(c.tags(&ctx, "o", "r")), "{name}, token {tok:?}: the tags were shared");
            assert!(
                not_cached(c.file_content(&ctx, "o", "r", "v1", "action.yml")),
                "{name}, token {tok:?}: the file was shared"
            );
            assert!(c.commit_on_any_branch(&ctx, "o", "r", &sha, 10).is_err(), "{name}, token {tok:?}: the scan");
        }
    }
}

/// An answer fetched without a token is public: it serves a run with a token too. A "not found" does not, since a
/// token may see more.
#[test]
fn an_anonymous_answer_serves_a_token() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/tags", &tags_json("anon", 'a'));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let cl = |token: &str, offline: bool| {
        f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() })
    };
    cl("", false).tags(&ctx, "o", "r").unwrap();
    assert!(cl("", false).repository(&ctx, "o", "private").is_err(), "the fake answers 404");
    let b = cl("token-b", true);
    let tags = b.tags(&ctx, "o", "r").unwrap();
    assert_eq!(tags.tags[0].name, "anon");
    assert!(not_cached(b.repository(&ctx, "o", "private")), "an anonymous not found served a token");
}

/// A copy of a token's answer that v2 made for everybody (in its shared slot, or anywhere with a confirmation time)
/// is never served, however fresh its confirmation.
#[test]
fn a_copy_that_v2_shared_is_not_served() {
    let f = FakeGitHub::new();
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let probe = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    let host = probe.base.host.clone();
    for (path, scope) in [("/repos/o/r/tags?per_page=100", format!("{host}|shared")), ("/repos/o/r", probe.scope(""))] {
        let u = format!("{}{path}", probe.base_string());
        let mut e = CacheEntry::new(u.clone(), t0, 200);
        e.body = if path.ends_with("tags?per_page=100") {
            tags_json("v1", 'a').into_bytes()
        } else {
            br#"{"private":false,"default_branch":"main"}"#.to_vec()
        };
        e.shared = Some(t0);
        probe.cache_put(&cache_key(&scope, &u), &e);
    }
    for tok in ["", "token-b"] {
        let c = at(
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: tok.into(), offline: true, ..o() }),
            t0 + MINUTE,
        );
        assert!(not_cached(c.tags(&ctx, "o", "r")), "token {tok:?}: v2's shared copy was served");
        assert!(not_cached(c.repository(&ctx, "o", "r")), "token {tok:?}: a copy with a confirmation was served");
    }
}

const SCAN_BODY: &str = r#"{"data":{"repository":{"refs":{"pageInfo":{"hasNextPage":false,"endCursor":""},"nodes":[{"name":"b","compare":{"status":"DIVERGED"}}]}}}}"#;

/// The GraphQL scan follows the same wait and stale policy as the REST requests when the limit is used up.
#[test]
fn graphql_honors_a_recorded_rate_limit() {
    let sha = "a".repeat(40);
    let run = |reset: Duration, seed: bool| -> (GhResult<GitHubBranchScan>, FakeGitHub, usize) {
        let f = FakeGitHub::new();
        let posts = Arc::new(AtomicUsize::new(0));
        let p2 = posts.clone();
        f.handle("/graphql", move |_| {
            p2.fetch_add(1, Ordering::SeqCst);
            Resp::ok(SCAN_BODY)
        });
        let dir = f.tempdir();
        let ctx = Ctx::new();
        if seed {
            // An expired answer in the cache of the token
            let c = f.client(HttpGitHubOptions { cache_dir: dir.clone(), token: "tok".into(), ttl: HOUR, ..o() });
            c.commit_on_any_branch(&ctx, "o", "r", &sha, 10).unwrap();
            posts.store(0, Ordering::SeqCst);
        }
        let now = SystemTime::now() + 2 * HOUR; // the cached answer is stale
        let c = at(f.client(HttpGitHubOptions { cache_dir: dir, token: "tok".into(), ttl: HOUR, ..o() }), now);
        c.set_rate_limited(Some(now + reset), true);
        let r = c.commit_on_any_branch(&ctx, "o", "r", &sha, 10);
        (r, f, posts.load(Ordering::SeqCst))
    };
    // Far away: the stale answer, no request
    let (r, _, posts) = run(HOUR, true);
    assert!(
        r.as_ref().is_ok_and(|s| s.complete) && posts == 0,
        "stale answer expected without a request: {r:?}, {posts}"
    );
    // Far away and nothing cached: the error, no request
    let (r, _, posts) = run(HOUR, false);
    assert!(matches!(&r, Err(e) if e.is(Sentinel::RateLimited)) && posts == 0, "{r:?}, {posts}");
    // Soon: it waits, then asks
    let (r, f, posts) = run(Duration::from_secs(3), false);
    assert!(r.as_ref().is_ok_and(|s| s.complete) && posts == 1 && f.slept_for().len() == 1, "{r:?}, {posts}");
}

/// An answer shared by an earlier version sits in the anonymous slot, carries no confirmation time: it is an
/// anonymous entry like any other, served within the TTL and expired through the TTL.
#[test]
fn anonymous_slot_entry_expires_through_the_freshness_check() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/tags", &tags_json("new", 'b'));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    // Plant what an earlier commit of the stack wrote: a token's answer in the anonymous slot
    let probe = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    let u = format!("{}/repos/o/r/tags?per_page=100", probe.base_string());
    let mut e = CacheEntry::new(u.clone(), t0, 200);
    e.body = tags_json("old", 'a').into_bytes();
    probe.cache_put(&cache_key(&probe.scope(""), &u), &e);
    let name = |d: Duration| {
        let c = at(f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() }), t0 + d);
        c.tags(&ctx, "o", "r").unwrap().tags[0].name.clone()
    };
    assert_eq!(name(MINUTE), "old");
    assert_eq!(f.count("/repos/o/r/tags"), 0, "within the TTL the entry is served");
    assert_eq!(name(2 * HOUR), "new");
    assert_eq!(f.count("/repos/o/r/tags"), 1, "an expired entry must be fetched again");
}

/// A GraphQL scan answered with a rate limit that ends later than the client waits uses the expired answer of the
/// cache when there is one, the error otherwise.
#[test]
fn graphql_rate_limited_answer_falls_back_to_stale() {
    let sha = "a".repeat(40);
    for seed in [true, false] {
        let f = FakeGitHub::new();
        let limited = Arc::new(AtomicBool::new(false));
        let posts = Arc::new(AtomicUsize::new(0));
        let (l2, p2) = (limited.clone(), posts.clone());
        f.handle("/graphql", move |_| {
            p2.fetch_add(1, Ordering::SeqCst);
            if l2.load(Ordering::SeqCst) {
                let reset = crate::time::unix(SystemTime::now() + HOUR).0;
                return Resp::with(403, r#"{"message":"API rate limit exceeded"}"#)
                    .header("X-RateLimit-Remaining", "0")
                    .header("X-RateLimit-Reset", reset.to_string());
            }
            Resp::ok(SCAN_BODY)
        });
        let dir = f.tempdir();
        let ctx = Ctx::new();
        if seed {
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), token: "tok".into(), ttl: HOUR, ..o() })
                .commit_on_any_branch(&ctx, "o", "r", &sha, 10)
                .unwrap();
        }
        limited.store(true, Ordering::SeqCst);
        let now = SystemTime::now() + 2 * HOUR; // the cached answer is stale
        let c = at(f.client(HttpGitHubOptions { cache_dir: dir, token: "tok".into(), ttl: HOUR, ..o() }), now);
        posts.store(0, Ordering::SeqCst);
        let r = c.commit_on_any_branch(&ctx, "o", "r", &sha, 10);
        if seed {
            assert!(r.as_ref().is_ok_and(|s| s.complete), "the stale answer is better than none: {r:?}");
        } else {
            assert!(matches!(&r, Err(e) if e.is(Sentinel::RateLimited)), "want the rate limit: {r:?}");
        }
        assert!(posts.load(Ordering::SeqCst) == 1 && f.slept_for().is_empty(), "want one request and no wait");
        // The limit is recorded: the next scan does not ask again
        let r = c.commit_on_any_branch(&ctx, "o", "r", &sha, 10);
        assert!(seed == r.is_ok() && posts.load(Ordering::SeqCst) == 1, "second scan: {r:?}");
    }
}
