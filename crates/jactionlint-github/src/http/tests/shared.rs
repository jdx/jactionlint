//! github_http_shared_test.go and github_http_purge_test.go: the answers that a token shares with other tokens.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::super::cache::{CacheEntry, MAX_CACHED_BODY_BYTES, cache_key};
use super::super::client::{Answer, HttpGitHubClient, HttpGitHubOptions, SHARED_VISIBILITY_TTL};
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

/// An answer fetched with one token serves another token when the repository is public, and only then.
#[test]
fn shares_public_answers_across_tokens() {
    for (name, repo, shared) in [
        ("public", r#"{"private":false,"visibility":"public","default_branch":"main"}"#, true),
        ("private", r#"{"private":true,"visibility":"private","default_branch":"main"}"#, false),
        ("internal", r#"{"private":true,"visibility":"internal","default_branch":"main"}"#, false),
        ("unknown", r#"{"default_branch":"main"}"#, false),
    ] {
        let f = FakeGitHub::new();
        f.json("/repos/o/r", repo);
        f.json("/repos/o/r/tags", &tags_json("v1", 'a'));
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let a = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "token-a".into(), ..o() });
        a.tags(&ctx, "o", "r").unwrap();
        // The token of the next CI job, offline: only what the first one left in the cache
        let b = f.client(HttpGitHubOptions {
            cache_dir: dir.clone(),
            ttl: HOUR,
            token: "token-b".into(),
            offline: true,
            ..o()
        });
        let r = b.tags(&ctx, "o", "r");
        if shared {
            assert!(
                r.as_ref().is_ok_and(|t| t.tags.len() == 1),
                "{name}: a public answer must serve another token: {r:?}"
            );
        } else {
            assert!(not_cached(r), "{name}: a private answer must never reach another token");
        }
        // Nor an anonymous run
        let c = f.client(HttpGitHubOptions { cache_dir: dir, ttl: HOUR, offline: true, ..o() });
        assert_eq!(c.tags(&ctx, "o", "r").is_ok(), shared, "{name}: anonymous");
    }
}

/// A repository that was public and is private now stops being shared at the next fetch.
#[test]
fn stops_sharing_when_a_repository_turns_private() {
    let f = FakeGitHub::new();
    let body = Arc::new(Mutex::new(r#"{"private":false,"default_branch":"main"}"#));
    let b2 = body.clone();
    f.handle("/repos/o/r", move |_| Resp::ok(*b2.lock().unwrap()));
    f.handle("/repos/o/r/tags", |_| Resp::ok("[]"));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let tok = |t: &str, offline: bool| {
        f.client(HttpGitHubOptions { cache_dir: dir.clone(), token: t.into(), offline, ..o() })
    };
    tok("a", false).tags(&ctx, "o", "r").unwrap();
    *body.lock().unwrap() = r#"{"private":true,"default_branch":"main"}"#;
    tok("a", false).repository(&ctx, "o", "r").unwrap();
    // ttl 0: the tags are fetched again with a new client that now knows the repository is private
    tok("a", false).tags(&ctx, "o", "r").unwrap();
    assert!(not_cached(tok("b", true).tags(&ctx, "o", "r")), "the repository is private now");
}

/// A check of the visibility made before an answer does not cover it: the repository may have turned private in
/// between. The file read a minute after the repository was found public, and after it turned private, reaches no
/// other token; while the repository stays public, the file is shared after a check made after it.
#[test]
fn shares_only_on_a_check_made_after_the_answer() {
    for turns_private in [true, false] {
        let f = FakeGitHub::new();
        let private = Arc::new(AtomicBool::new(false));
        let p2 = private.clone();
        f.handle("/repos/o/r", move |_| {
            Resp::ok(if p2.load(Ordering::SeqCst) {
                r#"{"private":true,"visibility":"private","default_branch":"main"}"#
            } else {
                r#"{"private":false,"visibility":"public","default_branch":"main"}"#
            })
        });
        f.json("/repos/o/r/contents/action.yml", &super::files::contents_json("name: secret\n"));
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let t0 = SystemTime::now();
        let now = Arc::new(Mutex::new(t0));
        let mut a = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() });
        let n2 = now.clone();
        a.now = Arc::new(move || *n2.lock().unwrap());

        a.repository(&ctx, "o", "r").unwrap();
        assert_eq!(f.count("/repos/o/r"), 1);
        private.store(turns_private, Ordering::SeqCst);
        *now.lock().unwrap() = t0 + MINUTE;
        a.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap();
        assert_eq!(f.count("/repos/o/r"), 2, "the visibility must be asked after the file");

        let later = t0 + MINUTE + Duration::from_secs(1);
        for tok in ["", "b"] {
            let c = at(
                f.client(HttpGitHubOptions {
                    cache_dir: dir.clone(),
                    ttl: HOUR,
                    token: tok.into(),
                    offline: true,
                    ..o()
                }),
                later,
            );
            let r = c.file_content(&ctx, "o", "r", "v1", "action.yml");
            if turns_private {
                assert!(not_cached(r), "token {tok:?}: the file of a repository that turned private was shared");
            } else {
                assert!(r.is_ok(), "token {tok:?}: the file of a public repository must be shared: {r:?}");
            }
        }
    }
}

/// A check of the visibility is dated when its request goes out, not when the sharing decided to make it: a check
/// that first waited longer than `SHARED_VISIBILITY_TTL` (here for a retry; a rate limit or a slot is the same) and
/// then found the repository public still lets the answer be shared.
#[test]
fn shares_after_a_slow_check() {
    let f = FakeGitHub::new();
    let checks = Arc::new(AtomicUsize::new(0));
    let c2 = checks.clone();
    f.handle("/repos/o/r", move |_| {
        if c2.fetch_add(1, Ordering::SeqCst) == 0 {
            return Resp::with(503, "busy\n");
        }
        Resp::ok(r#"{"private":false,"visibility":"public","default_branch":"main"}"#)
    });
    f.json("/repos/o/r/contents/action.yml", &super::files::contents_json("name: x\n"));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let now = Arc::new(Mutex::new(t0));
    let mut a = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() });
    let n2 = now.clone();
    a.now = Arc::new(move || *n2.lock().unwrap());
    let wait = SHARED_VISIBILITY_TTL + MINUTE;
    let n3 = now.clone();
    a.sleep = Arc::new(move |_, _| {
        *n3.lock().unwrap() += wait;
        Ok(())
    });

    a.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 2, "the check must be retried after the 503");
    let later = t0 + wait + Duration::from_secs(1);
    for tok in ["", "b"] {
        let c = at(
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: tok.into(), offline: true, ..o() }),
            later,
        );
        let r = c.file_content(&ctx, "o", "r", "v1", "action.yml");
        assert!(r.is_ok(), "token {tok:?}: the file of a public repository must be shared after a slow check: {r:?}");
    }
}

/// Concurrent lookups can finish out of order: a check that found the repository public but was slow to answer does
/// not replace what a newer request found. The file waits for a check that is held back at the server; meanwhile the
/// repository turns private and a newer request (the repository endpoint, a 404 or a 403) sees it so. The older check
/// then answers "public": nothing gets shared, and the run still knows the repository is private.
#[test]
fn an_older_check_does_not_replace_a_newer_one() {
    for newer in ["private", "404", "403"] {
        let f = FakeGitHub::new();
        let (sent_tx, sent_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let sent_tx = Mutex::new(sent_tx);
        let release_rx = Mutex::new(release_rx);
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        f.handle("/repos/o/r", move |_| {
            if c2.fetch_add(1, Ordering::SeqCst) == 0 {
                // The server saw the repository public, then the answer took its time
                sent_tx.lock().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
                return Resp::ok(r#"{"private":false,"visibility":"public","default_branch":"main"}"#);
            }
            match newer {
                "private" => Resp::ok(r#"{"private":true,"visibility":"private","default_branch":"main"}"#),
                "404" => Resp::not_found(),
                _ => Resp::with(403, r#"{"message":"Resource not accessible"}"#),
            }
        });
        f.json("/repos/o/r/contents/action.yml", &super::files::contents_json("name: secret\n"));
        let dir = f.tempdir();
        let t0 = SystemTime::now();
        let now = Arc::new(Mutex::new(t0));
        let mut a = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() });
        let n2 = now.clone();
        a.now = Arc::new(move || *n2.lock().unwrap());

        std::thread::scope(|s| {
            let slow = s.spawn(|| a.file_content(&Ctx::new(), "o", "r", "v1", "action.yml"));
            sent_rx.recv().unwrap(); // the check of the file is out
            *now.lock().unwrap() = t0 + MINUTE;
            let _ = a.repository(&Ctx::new(), "o", "r"); // newer, and it lands first
            release_tx.send(()).unwrap();
            slow.join().unwrap().unwrap();
        });
        // A 403 is asked once more without the token
        assert!(calls.load(Ordering::SeqCst) >= 2, "{newer}");

        let later = t0 + MINUTE + Duration::from_secs(1);
        for tok in ["", "b"] {
            let c = at(
                f.client(HttpGitHubOptions {
                    cache_dir: dir.clone(),
                    ttl: HOUR,
                    token: tok.into(),
                    offline: true,
                    ..o()
                }),
                later,
            );
            let r = c.file_content(&Ctx::new(), "o", "r", "v1", "action.yml");
            assert!(not_cached(r), "{newer}, token {tok:?}: an older check let the file be shared");
            let r = c.repository(&Ctx::new(), "o", "r");
            assert!(not_cached(r), "{newer}, token {tok:?}: an older check let the repository be shared");
        }
    }
}

/// The visibility comes from the answer that just arrived, not from the cache read back after it. The token's slot
/// holds an older answer that called the repository public; the server now calls it private, with a body the cache
/// does not store (too large), so the slot keeps the older answer. Nothing gets shared, and the older answer does not
/// become a confirmation that the repository is public.
#[test]
fn visibility_comes_from_the_answer_not_the_cache() {
    let f = FakeGitHub::new();
    let private = format!(
        r#"{{"private":true,"visibility":"private","default_branch":"main"}}{}"#,
        " ".repeat(MAX_CACHED_BODY_BYTES + 1)
    );
    f.handle("/repos/o/r", move |_| Resp::ok(private.clone()));
    f.json("/repos/o/r/contents/action.yml", &super::files::contents_json("name: secret\n"));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let a = at(f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() }), t0);
    // What the token saw two hours ago, expired: the client asks again
    let u = format!("{}/repos/o/r", a.base_string());
    let mut old = CacheEntry::new(u.clone(), t0 - 2 * HOUR, 200);
    old.body = br#"{"private":false,"visibility":"public","default_branch":"main"}"#.to_vec();
    a.cache_put(&cache_key(&a.scope("a"), &u), &old);

    let r = a.repository(&ctx, "o", "r").unwrap();
    assert!(r.private, "the server said private");
    assert_eq!(f.count("/repos/o/r"), 1);
    // A later answer of the same run is not shared on the strength of the older body either
    a.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap();

    let later = t0 + Duration::from_secs(1);
    for tok in ["", "b"] {
        let c = at(
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: tok.into(), offline: true, ..o() }),
            later,
        );
        assert!(
            not_cached(c.repository(&ctx, "o", "r")),
            "token {tok:?}: the older public answer was shared for a repository the server called private"
        );
        assert!(
            not_cached(c.file_content(&ctx, "o", "r", "v1", "action.yml")),
            "token {tok:?}: the file of a private repository was shared"
        );
    }
}

/// What is shared, and the time it counts from, is the answer that arrived, never what the cache holds. The write of
/// the answer failed here (the test leaves it out), so the slot of the token still holds the same body, fetched before
/// the last check of the repository. The repository turned private since: that check, made before the answer arrived,
/// does not confirm it. The repository is asked again, and nothing is shared. The same for a GraphQL scan, which v2 and
/// an earlier v3 shared from the cache without comparing it with the scan that just finished.
#[test]
fn an_older_copy_in_the_cache_does_not_confirm_the_answer_that_arrived() {
    let sha = "a".repeat(40);
    for scan in [false, true] {
        let f = FakeGitHub::new();
        let private = Arc::new(AtomicBool::new(false));
        let p2 = private.clone();
        f.handle("/repos/o/r", move |_| {
            Resp::ok(if p2.load(Ordering::SeqCst) {
                r#"{"private":true,"visibility":"private","default_branch":"main"}"#
            } else {
                r#"{"private":false,"visibility":"public","default_branch":"main"}"#
            })
        });
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let t0 = SystemTime::now();
        let now = Arc::new(Mutex::new(t0));
        let mut a = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() });
        let n2 = now.clone();
        a.now = Arc::new(move || *n2.lock().unwrap());

        a.repository(&ctx, "o", "r").unwrap(); // public, checked at t0
        let (u, body) = if scan {
            (format!("graphql:branch-scan:o/r@{sha}:10"), br#"{"Found":true,"Complete":false}"#.to_vec())
        } else {
            (format!("{}/repos/o/r/tags?per_page=100", a.base_string()), tags_json("v1", 'a').into_bytes())
        };
        // What the token received a second before the check
        let mut older = CacheEntry::new(u.clone(), t0 - Duration::from_secs(1), 200);
        older.body = body.clone();
        a.cache_put(&cache_key(&a.scope("a"), &u), &older);

        private.store(true, Ordering::SeqCst);
        let arrived = t0 + MINUTE;
        *now.lock().unwrap() = arrived;
        let fresh = Answer { status: 200, body, sent: Some(arrived), received: Some(arrived), ..Answer::default() };
        a.share_if_public(&ctx, &u, "o", "r", false, &fresh);
        assert_eq!(f.count("/repos/o/r"), 2, "scan {scan}: the answer needs a check sent after it arrived");

        let later = arrived + Duration::from_secs(1);
        for tok in ["", "b"] {
            let c = at(
                f.client(HttpGitHubOptions {
                    cache_dir: dir.clone(),
                    ttl: HOUR,
                    token: tok.into(),
                    offline: true,
                    ..o()
                }),
                later,
            );
            let shared = if scan {
                c.commit_on_any_branch(&ctx, "o", "r", &sha, 10).is_ok()
            } else {
                c.tags(&ctx, "o", "r").is_ok()
            };
            assert!(!shared, "scan {scan}, token {tok:?}: an answer of a private repository was shared");
        }
    }
}

/// A check of the visibility that the token is refused for (a 403 that is not a rate limit, or a 401 that drops the
/// token, with the anonymous request refused as well) counts like a refused request for the repository: the
/// repository is private for the rest of the run, so the shared copies that another token left are no longer served,
/// and the shared copy of the repository endpoint goes. v2 only skips the answer it was about to share.
#[test]
fn a_refused_check_marks_the_repository_private() {
    for status in [403u16, 401] {
        let f = FakeGitHub::new();
        let refused = Arc::new(AtomicBool::new(false));
        let r2 = refused.clone();
        f.handle("/repos/o/r", move |_| {
            if r2.load(Ordering::SeqCst) {
                return Resp::with(status, r#"{"message":"Resource not accessible"}"#);
            }
            Resp::ok(r#"{"private":false,"visibility":"public","default_branch":"main"}"#)
        });
        f.json("/repos/o/r/tags", &tags_json("v1", 'a'));
        f.json("/repos/o/r/branches", &tags_json("main", 'b'));
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let t0 = SystemTime::now();
        let cl = |token: &str, offline: bool, d: Duration| {
            at(
                f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() }),
                t0 + d,
            )
        };
        // An earlier job shares the repository and its tags
        let x = cl("x", false, Duration::ZERO);
        x.repository(&ctx, "o", "r").unwrap();
        x.tags(&ctx, "o", "r").unwrap();
        cl("", true, Duration::from_secs(1)).tags(&ctx, "o", "r").expect("the tags are shared");

        // This job reads the branches; the check that follows them is refused
        refused.store(true, Ordering::SeqCst);
        let mut a = cl("a", false, MINUTE);
        a.branches(&ctx, "o", "r", 10).unwrap();
        assert_eq!(f.count("/repos/o/r"), 3, "{status}: the check and its anonymous retry");
        a.offline = true;
        assert!(not_cached(a.tags(&ctx, "o", "r")), "{status}: a shared copy was served after a refused check");
        let later = MINUTE + Duration::from_secs(1);
        for tok in ["", "b"] {
            assert!(
                not_cached(cl(tok, true, later).repository(&ctx, "o", "r")),
                "{status}, token {tok:?}: the shared repository survived a refused check"
            );
            assert!(
                not_cached(cl(tok, true, later).branches(&ctx, "o", "r", 10)),
                "{status}, token {tok:?}: the branches were shared"
            );
        }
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

/// The visibility that decides whether an answer may enter the shared slot must be fresh, and a shared copy is not
/// served once its confirmation is old.
#[test]
fn sharing_fails_closed_on_stale_visibility() {
    let f = FakeGitHub::new();
    let body = Arc::new(Mutex::new(r#"{"private":false,"default_branch":"main"}"#));
    let b2 = body.clone();
    f.handle("/repos/o/r", move |_| Resp::ok(*b2.lock().unwrap()));
    f.json("/repos/o/r/tags", &tags_json("v1", 'a'));
    f.json("/repos/o/r/branches", &tags_json("main", 'b'));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let cl = |token: &str, offline: bool, d: Duration| {
        at(
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() }),
            t0 + d,
        )
    };

    // Public: the tags are shared
    cl("a", false, Duration::ZERO).tags(&ctx, "o", "r").unwrap();
    cl("", true, MINUTE).tags(&ctx, "o", "r").expect("a fresh public copy is shared");

    // Ten minutes later the repository is private. Its body is still fresh in the cache (TTL one hour).
    *body.lock().unwrap() = r#"{"private":true,"default_branch":"main"}"#;
    // The shared copy has outlived its confirmation: nobody gets it, not even offline
    for tok in ["", "b"] {
        assert!(not_cached(cl(tok, true, 10 * MINUTE).tags(&ctx, "o", "r")), "token {tok:?}: an old confirmation");
    }
    // A token which still reads it fetches something new: the visibility is asked again, not taken from the cache
    cl("a", false, 10 * MINUTE).branches(&ctx, "o", "r", 10).unwrap();
    let later = 10 * MINUTE + Duration::from_secs(1);
    assert!(not_cached(cl("b", true, later).branches(&ctx, "o", "r", 10)), "the branches of a private repository");
    assert!(not_cached(cl("", true, later).branches(&ctx, "o", "r", 10)), "anonymous: the branches of a private one");
}

/// When the visibility cannot be refreshed nothing is shared.
#[test]
fn does_not_share_when_visibility_cannot_be_refreshed() {
    let f = FakeGitHub::new();
    let repo_ok = Arc::new(AtomicBool::new(true));
    let r2 = repo_ok.clone();
    f.handle("/repos/o/r", move |_| {
        if !r2.load(Ordering::SeqCst) {
            return Resp::with(500, "boom\n");
        }
        Resp::ok(r#"{"private":false,"default_branch":"main"}"#)
    });
    f.json("/repos/o/r/tags", "[]");
    f.json("/repos/o/r/branches", "[]");
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let cl = |token: &str, offline: bool, d: Duration| {
        at(
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() }),
            t0 + d,
        )
    };
    cl("a", false, Duration::ZERO).tags(&ctx, "o", "r").unwrap();
    repo_ok.store(false, Ordering::SeqCst);
    let _ = cl("a", false, 10 * MINUTE).branches(&ctx, "o", "r", 10);
    let r = cl("", true, 10 * MINUTE + Duration::from_secs(1)).branches(&ctx, "o", "r", 10);
    assert!(not_cached(r), "shared although the visibility could not be refreshed");
}

/// A copy that a token made for everybody must not replace, hide or take along what the server answered to a
/// request without a token.
#[test]
fn sharing_keeps_the_anonymous_slot() {
    let f = FakeGitHub::new();
    let body = Arc::new(Mutex::new(r#"{"private":false,"default_branch":"main"}"#));
    let b2 = body.clone();
    f.handle("/repos/o/r", move |_| Resp::ok(*b2.lock().unwrap()));
    f.handle("/repos/o/r/tags", |r| {
        if r.header("Authorization").is_empty() {
            return Resp::ok(tags_json("anon", 'a'));
        }
        Resp::ok(format!(
            r#"[{{"name":"auth1","commit":{{"sha":"{}"}}}},{{"name":"auth2","commit":{{"sha":"{}"}}}}]"#,
            "b".repeat(40),
            "c".repeat(40)
        ))
    });
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let names = |c: HttpGitHubClient| {
        c.tags(&ctx, "o", "r").unwrap().tags.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(",")
    };
    let cl = |token: &str, ttl: Duration, offline: bool| {
        f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl, token: token.into(), offline, ..o() })
    };
    assert_eq!(names(cl("", HOUR, false)), "anon");
    // A token asks again (no TTL) and shares its answer
    assert_eq!(names(cl("a", Duration::ZERO, false)), "auth1,auth2");
    // The anonymous answer is still the anonymous one
    assert_eq!(names(cl("", HOUR, true)), "anon", "the answer of a token replaced the anonymous one");
    // The repository turns private: the shared copy goes, the anonymous answer stays
    *body.lock().unwrap() = r#"{"private":true,"default_branch":"main"}"#;
    cl("a", Duration::ZERO, false).repository(&ctx, "o", "r").unwrap();
    assert_eq!(names(cl("", HOUR, true)), "anon", "purging the shared copy took the anonymous answer along");
}

/// A 403 (not a rate limit) on the repository endpoint purges the shared copy too.
#[test]
fn repository_forbidden_purges_the_shared_copy() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |_| Resp::ok(r#"{"private":false,"default_branch":"main"}"#));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let cl = |token: &str, offline: bool| {
        f.client(HttpGitHubOptions { cache_dir: dir.clone(), token: token.into(), offline, ..o() })
    };
    cl("a", false).repository(&ctx, "o", "r").unwrap();
    cl("", true).repository(&ctx, "o", "r").expect("a fresh public copy is shared");
    // Now every request is refused, with or without a token
    f.handle("/repos/o/r", |_| Resp::with(403, "{\"message\":\"Resource not accessible\"}\n"));
    assert!(cl("a", false).repository(&ctx, "o", "r").is_err(), "want the 403");
    assert!(not_cached(cl("", true).repository(&ctx, "o", "r")), "the shared copy survived a 403");
}

/// A 401 on the repository endpoint (the token was revoked) purges the shared copy through the same fail-closed
/// route as a 403 or 404.
#[test]
fn repository_unauthorized_purges_the_shared_copy() {
    for (name, anon_status) in [("anonymous retry is refused too", 401), ("anonymous retry says not found", 404)] {
        let f = FakeGitHub::new();
        let revoked = Arc::new(AtomicBool::new(false));
        let rv = revoked.clone();
        f.handle("/repos/o/r", move |r| {
            if rv.load(Ordering::SeqCst) {
                if !r.header("Authorization").is_empty() {
                    return Resp::with(401, "{\"message\":\"Bad credentials\"}\n");
                }
                return if anon_status == 401 {
                    Resp::with(401, "{\"message\":\"Bad credentials\"}\n")
                } else {
                    Resp::with(404, "{\"message\":\"Not Found\"}\n")
                };
            }
            Resp::ok(r#"{"private":false,"default_branch":"main"}"#)
        });
        f.json("/repos/o/r/tags", &tags_json("v1", 'a'));
        let dir = f.tempdir();
        let ctx = Ctx::new();
        let cl = |token: &str, offline: bool| {
            f.client(HttpGitHubOptions { cache_dir: dir.clone(), token: token.into(), offline, ..o() })
        };
        let a = cl("a", false);
        a.repository(&ctx, "o", "r").unwrap();
        a.tags(&ctx, "o", "r").unwrap();
        cl("", true).tags(&ctx, "o", "r").unwrap_or_else(|e| panic!("{name}: a fresh public copy is shared: {e}"));
        cl("", true).repository(&ctx, "o", "r").unwrap_or_else(|e| panic!("{name}: the repository is shared: {e}"));

        revoked.store(true, Ordering::SeqCst);
        let mut b = cl("a", false);
        let _ = b.repository(&ctx, "o", "r"); // the answer is not the point: what stays in the cache is
        assert_eq!(b.current_token(), "", "{name}: the 401 must drop the token");
        for tok in ["", "other"] {
            // A not found that the anonymous retry cached is an anonymous answer, not the shared copy
            let r = cl(tok, true).repository(&ctx, "o", "r");
            assert!(r.is_err(), "{name}: token {tok:?}: the shared repository copy survived a 401: {r:?}");
        }
        // The shared copies of the other requests are blocked for the rest of the run that saw the 401...
        b.offline = true;
        assert!(not_cached(b.tags(&ctx, "o", "r")), "{name}: the shared tags were served after the 401");
        // ... and expire with their confirmation in the runs that did not
        let c = at(cl("", true), SystemTime::now() + SHARED_VISIBILITY_TTL + MINUTE);
        assert!(not_cached(c.tags(&ctx, "o", "r")), "{name}: the shared tags outlived their confirmation");
    }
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
