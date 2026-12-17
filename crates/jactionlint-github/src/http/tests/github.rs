//! github_http_test.go.

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::super::cache::{CacheEntry, DiskCache, MAX_CACHED_BODY_BYTES, cache_key};
use super::super::client::{
    HttpGitHubClient, HttpGitHubOptions, MAX_GITHUB_PAGES, MAX_TAG_DEREFS, next_link, repo_url,
};
use super::fake::{FakeGitHub, Resp, Server, TempDir};
use crate::client::{CompareStatus, Ctx, GitHubClient, RefNamespace};
use crate::error::Sentinel;
use crate::names::{valid_git_ref_name, valid_github_owner, valid_github_repo};

fn o() -> HttpGitHubOptions {
    HttpGitHubOptions::default()
}

const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn ttl_and_etag() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r", r#"{"archived":true,"default_branch":"trunk"}"#);
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let c = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    for _ in 0..3 {
        let r = c.repository(&ctx, "o", "r").unwrap();
        assert!(r.archived && r.default_branch == "trunk", "{r:?}");
    }
    assert_eq!(f.count("/repos/o/r"), 1, "within the TTL one request is enough");
    // A new process (client) with the same cache directory sees the entry too
    let c2 = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    c2.repository(&ctx, "o", "r").unwrap();
    assert_eq!(f.count("/repos/o/r"), 1, "the cache should be shared between clients");
    // With a TTL of zero the answer is revalidated with its ETag, and the 304 answer is served from the cache
    let c3 = f.client(HttpGitHubOptions { cache_dir: dir, ..o() });
    let r = c3.repository(&ctx, "o", "r").unwrap();
    assert_eq!(r.default_branch, "trunk");
    assert_eq!(f.count("/repos/o/r"), 2, "want a revalidation request");
}

#[test]
fn cache_is_per_token() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r", r#"{"default_branch":"main"}"#);
    let dir = f.tempdir();
    let ctx = Ctx::new();
    for tok in ["token-a", "token-b", ""] {
        let c = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: tok.into(), ..o() });
        c.repository(&ctx, "o", "r").unwrap();
    }
    assert_eq!(f.count("/repos/o/r"), 3, "each credential has its own cache entries");
    let auth = f.auth();
    assert_eq!(auth[0], "Bearer token-a");
    assert_eq!(auth[2], "");
}

#[test]
fn not_found_is_remembered_and_typed() {
    let f = FakeGitHub::new();
    let c = f.client(HttpGitHubOptions { ttl: HOUR, ..o() });
    let ctx = Ctx::new();
    for _ in 0..2 {
        let e = c.repository(&ctx, "o", "gone").unwrap_err();
        assert!(e.is(Sentinel::NotFound), "{e}");
    }
    assert_eq!(f.count("/repos/o/gone"), 1, "a missing repository should be asked for once");
    let (sha, found) = c.resolve_ref(&ctx, "o", "gone", RefNamespace::Tags, "v1").unwrap();
    assert!(!found && sha.is_empty(), "a missing ref is not an error");
}

#[test]
fn rate_limit_stops_requests() {
    let f = FakeGitHub::new();
    let reset = crate::time::unix(SystemTime::now() + HOUR).0;
    f.json("/repos/o/cached", r#"{"default_branch":"main"}"#);
    f.handle("/repos/o/limited", move |_| {
        Resp::with(403, r#"{"message":"API rate limit exceeded for 1.2.3.4."}"#)
            .header("X-RateLimit-Remaining", "0")
            .header("X-RateLimit-Reset", reset.to_string())
    });
    let dir = f.tempdir();
    let ctx = Ctx::new();
    // Fill the cache, then expire it
    let warm = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "tok".into(), ..o() });
    warm.repository(&ctx, "o", "cached").unwrap();
    let c = f.client(HttpGitHubOptions { cache_dir: dir, token: "tok".into(), ..o() });
    let e = c.repository(&ctx, "o", "limited").unwrap_err();
    let rl = e.rate_limit_error().expect("a rate limit error");
    assert!(e.is(Sentinel::RateLimited));
    assert_eq!(crate::time::unix(rl.reset.unwrap()).0, reset);
    assert!(rl.authenticated);
    let before = f.total();
    for _ in 0..5 {
        assert!(c.repository(&ctx, "o", "other").unwrap_err().is(Sentinel::RateLimited));
    }
    assert_eq!(f.total(), before, "no request must be made once the limit is reached");
    // An expired entry is better than nothing
    let r = c.repository(&ctx, "o", "cached").unwrap();
    assert_eq!(r.default_branch, "main");
    assert!(c.repository(&ctx, "o", "other").unwrap_err().text().contains("resets at"));
}

#[test]
fn secondary_rate_limit_and_other_forbidden() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/slow", |_| {
        Resp::with(403, r#"{"message":"You have exceeded a secondary rate limit."}"#).header("Retry-After", "30")
    });
    f.handle("/repos/o/blocked", |_| Resp::with(403, r#"{"message":"Repository access blocked"}"#));
    let c = f.client(o());
    let ctx = Ctx::new();
    let e = c.repository(&ctx, "o", "blocked").unwrap_err();
    assert!(!e.is(Sentinel::RateLimited), "a blocked repository is not a rate limit: {e}");
    assert_eq!(e.status_code(), Some(403));
    assert!(e.text().contains("blocked"), "{e}");
    let e = c.repository(&ctx, "o", "slow").unwrap_err();
    let rl = e.rate_limit_error().expect("a rate limit error honoring Retry-After");
    assert!(rl.reset.unwrap().duration_since(SystemTime::now()).unwrap() >= Duration::from_secs(20), "{e}");
}

/// A token that an IP allowlist refuses (a 403 that is no rate limit) is retried without the token. A "not found"
/// of that anonymous request is a real answer. Any other anonymous failure keeps the 403.
#[test]
fn forbidden_token_anonymous_not_found() {
    let f = FakeGitHub::new();
    let deny = || Resp::with(403, r#"{"message":"IP allow list enabled"}"#);
    f.handle("/repos/o/r/git/ref/heads/v1", move |r| {
        if !r.header("Authorization").is_empty() {
            return deny();
        }
        Resp::with(404, r#"{"message":"Not Found"}"#)
    });
    f.handle("/repos/o/r/git/ref/heads/v2", move |_| deny());
    let c = f.client(HttpGitHubOptions { token: "t".into(), ..o() });
    let ctx = Ctx::new();
    let (_, ok) = c.resolve_ref(&ctx, "o", "r", RefNamespace::Heads, "v1").unwrap();
    assert!(!ok, "an anonymous 404 should be a missing branch");
    let e = c.resolve_ref(&ctx, "o", "r", RefNamespace::Heads, "v2").unwrap_err();
    assert_eq!(e.status_code(), Some(403), "an anonymous 403 should keep the first 403: {e}");
}

fn notices() -> (Arc<Mutex<Vec<String>>>, crate::session::Notify) {
    let v: Arc<Mutex<Vec<String>>> = Arc::default();
    let v2 = v.clone();
    (v, Arc::new(move |m: &str| v2.lock().unwrap().push(m.to_string())))
}

#[test]
fn rejected_token_falls_back_once() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |r| {
        if !r.header("Authorization").is_empty() {
            return Resp::with(401, r#"{"message":"Bad credentials"}"#);
        }
        Resp::ok(r#"{"default_branch":"main"}"#)
    });
    let (ns, notify) = notices();
    let c = f.client(HttpGitHubOptions { token: "stale".into(), notify: Some(notify), ..o() });
    let ctx = Ctx::new();
    c.repository(&ctx, "o", "r").expect("the request should succeed without the rejected token");
    f.handle("/repos/o/r2", |_| Resp::ok("{}"));
    c.repository(&ctx, "o", "r2").unwrap();
    let rejected = ns.lock().unwrap().iter().filter(|n| n.contains("rejected")).count();
    assert_eq!(rejected, 1, "the rejected token should be mentioned once: {:?}", ns.lock().unwrap());
    let with_auth = f.auth().iter().filter(|a| !a.is_empty()).count();
    assert_eq!(with_auth, 1, "the rejected token must not be sent again");
}

#[test]
fn unauthenticated_notice_once() {
    let f = FakeGitHub::new();
    f.json("/repos/o/a", "{}");
    f.json("/repos/o/b", "{}");
    let (ns, notify) = notices();
    let ctx = Ctx::new();
    let c = f.client(HttpGitHubOptions { notify: Some(notify.clone()), ..o() });
    let _ = c.repository(&ctx, "o", "a");
    let _ = c.repository(&ctx, "o", "b");
    {
        let ns = ns.lock().unwrap();
        assert!(ns.len() == 1 && ns[0].contains("unauthenticated"), "want one notice about missing token: {ns:?}");
    }
    let c = f.client(HttpGitHubOptions { token: "x".into(), notify: Some(notify), ..o() });
    let _ = c.repository(&ctx, "o", "a");
    assert_eq!(ns.lock().unwrap().len(), 1, "no notice with a token");
}

#[test]
fn server_error_is_an_error() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |_| Resp::status(502));
    let c = f.client(o());
    let ctx = Ctx::new();
    let e = c.repository(&ctx, "o", "r").unwrap_err();
    assert_eq!(e.status_code(), Some(502), "{e}");
    assert_eq!(f.count("/repos/o/r"), 3, "a server error is retried twice");
    assert_eq!(f.slept_for(), vec![Duration::from_millis(500), Duration::from_secs(1)], "an exponential backoff");

    let c = f.client(HttpGitHubOptions { retries: Some(0), ..o() });
    let before = f.count("/repos/o/r");
    let _ = c.repository(&ctx, "o", "r");
    assert_eq!(f.count("/repos/o/r") - before, 1, "retries: 0 sends one request");
}

#[test]
fn tags_pagination_and_truncation() {
    let f = FakeGitHub::new();
    let url = f.url.clone();
    f.handle("/repos/o/r/tags", move |r| {
        let page = |n: u32, next: bool| {
            let mut resp = Resp::ok(format!(r#"[{{"name":"v{n}","commit":{{"sha":"{n:040}"}}}}]"#));
            if next {
                resp = resp.header(
                    "Link",
                    format!(r#"<{url}/repos/o/r/tags?per_page=100&page={}>; rel="next", <{url}/x>; rel="last""#, n + 1),
                );
            }
            resp
        };
        match r.query("page").as_str() {
            "" | "1" => page(1, true),
            "2" => page(2, true),
            _ => page(3, false),
        }
    });
    let ctx = Ctx::new();
    let l = f.client(o()).tags(&ctx, "o", "r").unwrap();
    assert!(l.tags.len() == 3 && !l.truncated, "{l:?}");
    assert_eq!(l.tags[2].name, "v3");
    assert_eq!(l.tags[2].sha, format!("{:040}", 3));

    // A list that never ends is cut
    let f2 = FakeGitHub::new();
    let url2 = f2.url.clone();
    f2.handle("/repos/o/r/tags", move |_| {
        Resp::ok(r#"[{"name":"v1","commit":{"sha":"abc"}}]"#)
            .header("Link", format!(r#"<{url2}/repos/o/r/tags?page=9>; rel="next""#))
    });
    let l = f2.client(o()).tags(&ctx, "o", "r").unwrap();
    assert!(l.truncated && l.tags.len() == MAX_GITHUB_PAGES, "{l:?}");
}

#[test]
fn refuses_foreign_next_link() {
    let foreign = Arc::new(AtomicUsize::new(0));
    let f2 = foreign.clone();
    let other = Server::start(move |_| {
        f2.fetch_add(1, Ordering::SeqCst);
        Resp::ok("[]")
    });
    let f = FakeGitHub::new();
    let other_url = other.url.clone();
    f.handle("/repos/o/r/tags", move |_| Resp::ok("[]").header("Link", format!(r#"<{other_url}/steal>; rel="next""#)));
    let c = f.client(HttpGitHubOptions { token: "secret".into(), ..o() });
    assert!(c.tags(&Ctx::new(), "o", "r").is_err(), "a next link to another host should be refused");
    assert_eq!(foreign.load(Ordering::SeqCst), 0, "the token must not be sent to another host");
}

#[test]
fn resolve_ref_dereferences_annotated_tags() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/git/ref/tags/v1", r#"{"object":{"type":"tag","sha":"t1"}}"#);
    f.json("/repos/o/r/git/tags/t1", r#"{"object":{"type":"tag","sha":"t2"}}"#);
    f.json("/repos/o/r/git/tags/t2", r#"{"object":{"type":"commit","sha":"c0ffee"}}"#);
    f.json("/repos/o/r/git/ref/tags/light", r#"{"object":{"type":"commit","sha":"deadbeef"}}"#);
    f.json("/repos/o/r/git/ref/tags/tree", r#"{"object":{"type":"tree","sha":"abc"}}"#);
    f.json("/repos/o/r/git/ref/heads/feature/x", r#"{"object":{"type":"commit","sha":"f00"}}"#);
    let c = f.client(o());
    let ctx = Ctx::new();
    for (ns, name, sha, found) in [
        (RefNamespace::Tags, "v1", "c0ffee", true),
        (RefNamespace::Tags, "light", "deadbeef", true),
        (RefNamespace::Tags, "tree", "", false),
        (RefNamespace::Tags, "nope", "", false),
        (RefNamespace::Heads, "feature/x", "f00", true),
    ] {
        let got = c.resolve_ref(&ctx, "o", "r", ns, name).unwrap();
        assert_eq!(got, (sha.to_string(), found), "{name}");
    }
}

#[test]
fn tag_deref_loop_is_bounded() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/git/ref/tags/loop", r#"{"object":{"type":"tag","sha":"t"}}"#);
    f.json("/repos/o/r/git/tags/t", r#"{"object":{"type":"tag","sha":"t"}}"#);
    let c = f.client(o());
    let (_, found) = c.resolve_ref(&Ctx::new(), "o", "r", RefNamespace::Tags, "loop").unwrap();
    assert!(!found, "a tag that points to itself resolves to nothing");
    assert!(f.count("/repos/o/r/git/tags/t") <= MAX_TAG_DEREFS);
}

#[test]
fn compare_branches_and_advisories() {
    let f = FakeGitHub::new();
    let bad = Arc::new(Mutex::new(Vec::<String>::new()));
    let b1 = bad.clone();
    f.handle("/repos/o/r/compare/base...head", move |r| {
        if r.query("per_page") != "1" {
            b1.lock().unwrap().push("the comparison should ask for one commit only".into());
        }
        Resp::ok(r#"{"status":"behind"}"#)
    });
    f.handle("/repos/o/r/compare/base...weird", |_| Resp::ok(r#"{"status":"sideways"}"#));
    let url = f.url.clone();
    let b2 = bad.clone();
    f.handle("/repos/o/r/branches", move |r| {
        if r.query("per_page") != "2" {
            b2.lock().unwrap().push(format!("per_page = {}", r.query("per_page")));
        }
        Resp::ok(r#"[{"name":"main","commit":{"sha":"a"}},{"name":"dev","commit":{"sha":"b"}}]"#)
            .header("Link", format!(r#"<{url}/repos/o/r/branches?page=2>; rel="next""#))
    });
    let b3 = bad.clone();
    f.handle("/advisories", move |r| {
        if r.query("ecosystem") != "actions" || r.query("affects") != "o/r" {
            b3.lock().unwrap().push(format!("unexpected query {:?}", r.query));
        }
        Resp::ok(
            r#"[
		 {"ghsa_id":"GHSA-1","summary":"s","severity":"high","html_url":"u","vulnerabilities":[
		   {"package":{"ecosystem":"actions","name":"o/r"},"vulnerable_version_range":"< 2","first_patched_version":"2"},
		   {"package":{"ecosystem":"npm","name":"o/r"},"vulnerable_version_range":"< 9"}]},
		 {"ghsa_id":"GHSA-2","withdrawn_at":"2024-01-01T00:00:00Z","vulnerabilities":[]},
		 {"ghsa_id":"GHSA-3","vulnerabilities":[{"package":{"ecosystem":"actions","name":"o/r"},"vulnerable_version_range":"<= 1","first_patched_version":{"identifier":"2"}}]}]"#,
        )
    });
    let c = f.client(o());
    let ctx = Ctx::new();
    assert_eq!(c.compare(&ctx, "o", "r", "base", "head").unwrap(), CompareStatus::Behind);
    assert!(c.compare(&ctx, "o", "r", "base", "weird").is_err(), "an unknown status should be an error");
    assert!(c.compare(&ctx, "o", "r", "base", "unknown").unwrap_err().is(Sentinel::NotFound));
    let bs = c.branches(&ctx, "o", "r", 2).unwrap();
    assert!(bs.branches.len() == 2 && bs.truncated && bs.branches[1].name == "dev", "{bs:?}");
    let advs = c.advisories(&ctx, "o", "r").unwrap();
    assert_eq!(advs.len(), 2, "{advs:?}");
    assert!(advs[0].id == "GHSA-1" && advs[0].vulnerabilities.len() == 1, "{:?}", advs[0]);
    assert_eq!(advs[0].vulnerabilities[0].first_patched, "2");
    assert_eq!(advs[1].vulnerabilities[0].first_patched, "", "an object as first_patched_version is not understood");
    assert!(bad.lock().unwrap().is_empty(), "{:?}", bad.lock().unwrap());
}

#[test]
fn advisories_of_several_packages() {
    let f = FakeGitHub::new();
    let requests = Arc::new(AtomicUsize::new(0));
    let affects = Arc::new(Mutex::new(String::new()));
    let (r2, a2) = (requests.clone(), affects.clone());
    f.handle("/advisories", move |r| {
        r2.fetch_add(1, Ordering::SeqCst);
        *a2.lock().unwrap() = r.query("affects");
        // The same advisory is listed for both packages
        Resp::ok(
            r#"[
		 {"ghsa_id":"GHSA-1","vulnerabilities":[{"package":{"ecosystem":"actions","name":"o/r"},"vulnerable_version_range":"< 2"}]},
		 {"ghsa_id":"GHSA-1","vulnerabilities":[{"package":{"ecosystem":"actions","name":"o/r/sub"},"vulnerable_version_range":"< 2"}]},
		 {"ghsa_id":"GHSA-2","vulnerabilities":[{"package":{"ecosystem":"actions","name":"o/r/sub"},"vulnerable_version_range":"< 3"}]}]"#,
        )
    });
    let c = f.client(o());
    let advs = c.advisories_for_packages(&Ctx::new(), &["o/r".into(), "o/r/sub".into()]).unwrap();
    assert!(advs.len() == 2 && advs[0].id == "GHSA-1" && advs[1].id == "GHSA-2", "{advs:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(*affects.lock().unwrap(), "o/r,o/r/sub");
}

/// v2 cancels the request with a context deadline; the run of v3 is cancelled with its [`Ctx`], which ends the wait
/// for the answer at once.
#[test]
fn context_cancellation() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |_| {
        std::thread::sleep(Duration::from_secs(3));
        Resp::ok("{}")
    });
    let c = f.client(o());
    let ctx = Ctx::new();
    let ctx2 = ctx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        ctx2.cancel();
    });
    let start = std::time::Instant::now();
    let e = c.repository(&ctx, "o", "r").unwrap_err();
    assert!(e.is(Sentinel::Canceled), "want a cancellation but got {e}");
    assert!(start.elapsed() < Duration::from_secs(2), "cancellation should return promptly");
}

fn peak_server(f: &FakeGitHub, sleep: Duration) -> Arc<AtomicI32> {
    let cur = Arc::new(AtomicI32::new(0));
    let peak = Arc::new(AtomicI32::new(0));
    let (c2, p2) = (cur.clone(), peak.clone());
    f.handle("/repos/o/r", move |_| {
        let n = c2.fetch_add(1, Ordering::SeqCst) + 1;
        p2.fetch_max(n, Ordering::SeqCst);
        std::thread::sleep(sleep);
        c2.fetch_sub(1, Ordering::SeqCst);
        Resp::ok("{}")
    });
    peak
}

#[test]
fn limits_requests_in_flight() {
    let f = FakeGitHub::new();
    let peak = peak_server(&f, Duration::from_millis(20));
    let mut c = f.client(o());
    c.cache = None; // Every call must reach the server
    let c = Arc::new(c);
    let inflight = jactionlint_config::online::DEFAULT_ONLINE_IN_FLIGHT as usize;
    let hs: Vec<_> = (0..4 * inflight)
        .map(|_| {
            let c = c.clone();
            std::thread::spawn(move || {
                let _ = c.repository(&Ctx::new(), "o", "r");
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    let p = peak.load(Ordering::SeqCst);
    assert!(p as usize <= inflight && p > 0, "{p} requests ran at once. the limit is {inflight}");
}

#[test]
fn invalid_base_url() {
    for u in ["ftp://x", "not a url", "https://"] {
        assert!(HttpGitHubClient::new(HttpGitHubOptions { base_url: u.into(), ..o() }).is_err(), "{u}");
    }
}

#[test]
fn repo_url_escapes_every_segment() {
    assert_eq!(
        repo_url("o", "r", &["git", "ref", "heads", "feature", "a#b?c"]).unwrap(),
        "/repos/o/r/git/ref/heads/feature/a%23b%3Fc"
    );
    for (a, b) in [
        ("..", "r"),
        (".", "r"),
        ("o", ".."),
        ("o", "."),
        ("o", "..x"),
        ("o/x", "r"),
        ("o", "r/x"),
        ("", "r"),
        ("o", ""),
        ("o", "r\\x"),
        ("-o", "r"),
        ("o-", "r"),
    ] {
        assert!(repo_url(a, b, &[]).is_err(), "repoURL({a:?}, {b:?}) should be refused");
    }
    assert!(repo_url("o", "r", &["..", "x"]).is_err(), "a dot segment in the tail should be refused");
}

#[test]
fn github_name_validators() {
    let a39 = "a".repeat(39);
    let a40 = "a".repeat(40);
    for (s, want) in [
        ("o", true),
        ("actions", true),
        ("A-b-9", true),
        ("", false),
        ("-a", false),
        ("a-", false),
        ("a_b", false),
        ("a.b", false),
        ("a/b", false),
        ("..", false),
        (".", false),
        ("a b", false),
        (&a39, true),
        (&a40, false),
    ] {
        assert_eq!(valid_github_owner(s), want, "validGitHubOwner({s:?})");
    }
    let a100 = "a".repeat(100);
    let a101 = "a".repeat(101);
    for (s, want) in [
        ("r", true),
        ("a.b_c-d", true),
        (".github", true),
        ("", false),
        (".", false),
        ("..", false),
        ("..x", false),
        ("a/b", false),
        ("a\\b", false),
        ("a\x00b", false),
        ("a b", false),
        (&a100, true),
        (&a101, false),
    ] {
        assert_eq!(valid_github_repo(s), want, "validGitHubRepo({s:?})");
    }
    for (s, want) in [
        ("main", true),
        ("v1.2.3", true),
        ("feature/x", true),
        ("release/1.0", true),
        ("a@b", true),
        ("v1", true),
        ("", false),
        ("..", false),
        ("../../../../user", false),
        ("a/../b", false),
        ("a..b", false),
        ("/a", false),
        ("a/", false),
        ("a//b", false),
        ("a.lock", false),
        ("x/a.lock", false),
        ("a.", false),
        (".a", false),
        ("x/.a", false),
        ("a@{b", false),
        ("@", false),
        ("a b", false),
        ("a~b", false),
        ("a^b", false),
        ("a:b", false),
        ("a?b", false),
        ("a*b", false),
        ("a[b", false),
        ("a\\b", false),
        ("a\x00b", false),
        ("a\nb", false),
        ("a\x7fb", false),
        ("%2e%2e", false),
        ("a%2fb", false),
    ] {
        assert_eq!(valid_git_ref_name(s), want, "validGitRefName({s:?})");
    }
}

/// `pathRecorder`: a server which answers 404 to everything and records "escaped|decoded" paths.
fn path_recorder() -> (Server, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s2 = seen.clone();
    let srv = Server::start(move |r| {
        s2.lock().unwrap().push(format!("{}|{}", r.raw_path, r.path));
        Resp::not_found()
    });
    (srv, seen)
}

/// Names from a workflow of an untrusted pull request are never allowed to change the path of the request.
#[test]
fn never_leaves_the_repository_path() {
    let (srv, paths) = path_recorder();
    let dir = TempDir::new();
    let c = HttpGitHubClient::new(HttpGitHubOptions {
        base_url: srv.url.clone(),
        token: "secret".into(),
        cache_dir: dir.path(),
        ..o()
    })
    .unwrap();
    let ctx = Ctx::new();
    let owners = ["o", "..", ".", "o/../../x", "o/x", "", "o\\x", "o%2f..", "o\x00"];
    let repos = ["r", "..", ".", "..r", "r/../..", "r/x", "", "r\\x", "%2e%2e", "r\x00"];
    let refs = [
        "main",
        "../../../../../../user",
        "a/../../x",
        "%2e%2e",
        "%2e%2e/%2e%2e",
        "a%2fb",
        "a\\..\\b",
        "a\x00b",
        "/etc",
        "a/",
        ".hidden",
        "x/..",
        "..",
        "a..b",
        "feature/ok",
    ];
    for ow in owners {
        for r in repos {
            let _ = c.repository(&ctx, ow, r);
            let _ = c.tags(&ctx, ow, r);
            let _ = c.branches(&ctx, ow, r, 10);
            for rf in refs {
                let _ = c.resolve_ref(&ctx, ow, r, RefNamespace::Tags, rf);
                let _ = c.resolve_ref(&ctx, ow, r, RefNamespace::Heads, rf);
                let _ = c.compare(&ctx, ow, r, rf, "main");
                let _ = c.compare(&ctx, ow, r, "main", rf);
            }
        }
    }
    let paths = paths.lock().unwrap().clone();
    for p in &paths {
        let (esc, dec) = p.split_once('|').unwrap();
        assert!(esc.starts_with("/repos/o/r"), "request to {p} leaves /repos/o/r");
        assert!(!dec.split('/').any(|s| s == ".." || s == "."), "request to {p} has a dot segment");
        assert!(!(esc.contains("..") && !esc.contains("...")), "request to {p} contains ..");
    }
    assert!(!paths.is_empty(), "the valid names should have been requested");
}

#[test]
fn requests_only_for_validated_names() {
    let (srv, paths) = path_recorder();
    let dir = TempDir::new();
    let c =
        HttpGitHubClient::new(HttpGitHubOptions { base_url: srv.url.clone(), cache_dir: dir.path(), ..o() }).unwrap();
    let ctx = Ctx::new();
    for rf in ["../repo", "../../../../../../user", "%2e%2e", "a%2fb", "a\\b", "a\x00b"] {
        assert!(c.resolve_ref(&ctx, "o", "r", RefNamespace::Tags, rf).is_err(), "ref {rf:?}: want an error");
    }
    assert!(c.repository(&ctx, "..", "repo").is_err(), "owner .. should be refused");
    assert!(paths.lock().unwrap().is_empty(), "requests were sent for invalid names: {:?}", paths.lock().unwrap());
    c.resolve_ref(&ctx, "o", "r", RefNamespace::Heads, "feature/a#b").unwrap();
    let got = paths.lock().unwrap().clone();
    assert!(got.len() == 1 && got[0].starts_with("/repos/o/r/git/ref/heads/feature/a%23b|"), "{got:?}");
}

#[test]
fn refuses_redirects_of_authenticated_requests() {
    let foreign: Arc<Mutex<Vec<String>>> = Arc::default();
    let f2 = foreign.clone();
    let other = Server::start(move |r| {
        f2.lock().unwrap().push(r.header("Authorization"));
        Resp::ok("{}")
    });
    let f = FakeGitHub::new();
    let to = format!("{}/steal", other.url);
    f.handle("/repos/o/r", move |_| Resp::redirect(&to, 302));
    f.handle("/repos/o/same", |_| Resp::redirect("/repos/o/r2", 302));
    f.json("/repos/o/r2", r#"{"full_name":"o/r2"}"#);
    let ctx = Ctx::new();
    let c = f.client(HttpGitHubOptions { token: "secret".into(), ..o() });
    assert!(c.repository(&ctx, "o", "r").is_err(), "a redirect of an authenticated request to another host");
    assert!(foreign.lock().unwrap().is_empty(), "the other host was contacted");
    c.repository(&ctx, "o", "same").expect("a redirect inside the API should be followed");

    // Without a token the redirect is followed, but never with an Authorization header
    let anon = f.client(o());
    let _ = anon.repository(&ctx, "o", "r");
    for a in foreign.lock().unwrap().iter() {
        assert!(a.is_empty(), "Authorization {a} sent to another host");
    }
}

#[test]
fn next_links() {
    for (input, want) in [
        ("", ""),
        (r#"<https://x/a?page=2>; rel="next""#, "https://x/a?page=2"),
        (r#"<https://x/a?page=1>; rel="prev", <https://x/a?page=3>; rel="next""#, "https://x/a?page=3"),
        (r#"<https://x/a>; rel="last""#, ""),
        ("garbage", ""),
        (";;<>,,", ""),
    ] {
        assert_eq!(next_link(input), want, "nextLink({input:?})");
    }
}

#[test]
fn default_cache_dir() {
    use super::super::cache::default_github_cache_dir;
    // An absolute path has a volume on Windows, where the home directory is %USERPROFILE% (os.UserHomeDir)
    let (xdg, home_var, home) =
        if cfg!(windows) { (r"C:\xdg\cache", "USERPROFILE", r"C:\Users\u") } else { ("/xdg/cache", "HOME", "/home/u") };
    let env = |x: &'static str| {
        move |k: &str| {
            if k == "XDG_CACHE_HOME" {
                x.to_string()
            } else if k == home_var {
                home.to_string()
            } else {
                String::new()
            }
        }
    };
    let native = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
    let in_home = native(std::path::Path::new(home).join(".cache").join("jactionlint"));
    assert_eq!(default_github_cache_dir(&env(xdg)), native(std::path::Path::new(xdg).join("jactionlint")));
    // Not absolute: ignored, as the XDG spec says
    assert_eq!(default_github_cache_dir(&env("relative/path")), in_home);
    if cfg!(windows) {
        // no volume
        assert_eq!(default_github_cache_dir(&env("/xdg/cache")), in_home);
    }
    assert_eq!(default_github_cache_dir(&|_: &str| String::new()), "");
}

#[test]
fn disk_cache_bound_and_concurrency() {
    let tmp = TempDir::new();
    let dir = tmp.join("cache");
    let c = Arc::new(DiskCache::new(&dir, 20_000));
    let torn = Arc::new(AtomicUsize::new(0));
    let hs: Vec<_> = (0..8)
        .map(|g| {
            let (c, torn) = (c.clone(), torn.clone());
            std::thread::spawn(move || {
                for i in 0..40 {
                    let url = format!("http://x/{g}/{i}");
                    let key = cache_key("s", &url);
                    let mut e = CacheEntry::new(url.clone(), SystemTime::now(), 200);
                    e.body = vec![b'x'; 1000];
                    c.put(&key, &e);
                    if let Some(e) = c.get(&key, &url)
                        && e.body != vec![b'x'; 1000]
                    {
                        torn.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(torn.load(Ordering::SeqCst), 0, "read a torn entry");
    let mut total = 0;
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".tmp-"), "leftover temporary file {name}");
        total += e.metadata().unwrap().len();
    }
    // The bound is checked when files are added so the directory can exceed it by what was written since
    assert!(total <= 20_000 + 8 * 1400, "the cache grew to {total} bytes. the limit is 20000");
    assert!(total > 0, "the cache is empty");
}

#[test]
fn disk_cache_corrupt_and_foreign_entries() {
    let tmp = TempDir::new();
    let c = DiskCache::new(tmp.path(), 0);
    let key = cache_key("s", "http://x/a");
    std::fs::write(tmp.join(&format!("{key}.json")), "{broken").unwrap();
    assert!(c.get(&key, "http://x/a").is_none(), "a corrupt file is a miss");
    c.put(&key, &CacheEntry::new("http://x/other", SystemTime::now(), 200));
    assert!(c.get(&key, "http://x/a").is_none(), "an entry of another URL is a miss");
    let mut huge = CacheEntry::new("http://x/a", SystemTime::now(), 200);
    huge.body = vec![0; MAX_CACHED_BODY_BYTES + 1];
    c.put(&key, &huge);
    assert!(
        c.get(&key, "http://x/a").is_none_or(|e| e.body.len() <= MAX_CACHED_BODY_BYTES),
        "a huge answer must not be cached"
    );
}

#[test]
fn disk_cache_unwritable_directory_is_ignored() {
    let tmp = TempDir::new();
    let file = tmp.join("file");
    std::fs::write(&file, "").unwrap();
    let c = DiskCache::new(format!("{file}/sub"), 0); // A directory cannot be created below a file
    c.put("k", &CacheEntry::new("u", SystemTime::now(), 200));
    assert!(c.get("k", "u").is_none(), "nothing should have been stored");
}

/// `graphqlBranches`: the fake answers branch scans; `pages` has one list of compare statuses per page.
fn graphql_branches(f: &FakeGitHub, pages: Vec<Vec<&'static str>>, calls: Arc<AtomicUsize>) {
    f.handle("/graphql", move |r| {
        calls.fetch_add(1, Ordering::SeqCst);
        let req: serde_json::Value = match serde_json::from_slice(&r.body) {
            Ok(v) => v,
            Err(_) => return Resp::with(400, "bad request"),
        };
        let vars = &req["variables"];
        if vars["sha"].as_str().unwrap_or("").is_empty() {
            return Resp::with(400, "bad request");
        }
        let page: usize = vars["after"].as_str().and_then(|a| a.parse().ok()).unwrap_or(0);
        let nodes: Vec<String> =
            pages[page].iter().map(|s| format!(r#"{{"name":"b","compare":{{"status":"{s}"}}}}"#)).collect();
        Resp::ok(format!(
            r#"{{"data":{{"repository":{{"refs":{{"pageInfo":{{"hasNextPage":{},"endCursor":"{}"}},"nodes":[{}]}}}}}}}}"#,
            page + 1 < pages.len(),
            page + 1,
            nodes.join(",")
        ))
    });
}

#[test]
fn commit_on_any_branch() {
    let sha = "a".repeat(40);
    let ctx = Ctx::new();

    // not available without a token
    let f = FakeGitHub::new();
    let e = f.client(o()).commit_on_any_branch(&ctx, "o", "r", &sha, 100).unwrap_err();
    assert!(e.is(Sentinel::BranchScanUnavailable), "{e}");
    assert_eq!(f.total(), 0, "no request without a token");

    // found on the second page
    let f = FakeGitHub::new();
    let n = Arc::new(AtomicUsize::new(0));
    graphql_branches(&f, vec![vec!["DIVERGED", "AHEAD"], vec!["DIVERGED", "BEHIND"], vec!["BEHIND"]], n.clone());
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ttl: HOUR, ..o() });
    let scan = c.commit_on_any_branch(&ctx, "o", "r", &sha, 100).unwrap();
    assert!(scan.found && n.load(Ordering::SeqCst) == 2, "{scan:?} after {n:?} requests");
    // Asked again within the TTL
    let scan = c.commit_on_any_branch(&ctx, "o", "r", &sha, 100).unwrap();
    assert!(scan.found && n.load(Ordering::SeqCst) == 2, "the answer should come from the cache");
    assert_eq!(f.auth()[0], "Bearer tok", "the token must be sent");

    // on no branch
    let f = FakeGitHub::new();
    let n = Arc::new(AtomicUsize::new(0));
    graphql_branches(&f, vec![vec!["DIVERGED", "AHEAD"], vec!["DIVERGED"]], n.clone());
    let scan = f
        .client(HttpGitHubOptions { token: "tok".into(), ..o() })
        .commit_on_any_branch(&ctx, "o", "r", &sha, 100)
        .unwrap();
    assert!(!scan.found && scan.complete && n.load(Ordering::SeqCst) == 2, "{scan:?}");

    // limit
    let f = FakeGitHub::new();
    let n = Arc::new(AtomicUsize::new(0));
    graphql_branches(&f, vec![vec!["DIVERGED", "AHEAD", "DIVERGED"], vec!["BEHIND"]], n.clone());
    let scan = f
        .client(HttpGitHubOptions { token: "tok".into(), ..o() })
        .commit_on_any_branch(&ctx, "o", "r", &sha, 2)
        .unwrap();
    assert!(!scan.found && !scan.complete, "branches beyond the limit are not looked at: {scan:?}");
    assert_eq!(n.load(Ordering::SeqCst), 1);

    // errors
    let f = FakeGitHub::new();
    f.handle("/graphql", |_| {
        Resp::ok(r#"{"data":{"repository":null},"errors":[{"message":"Could not resolve to a Repository"}]}"#)
    });
    let e = f
        .client(HttpGitHubOptions { token: "tok".into(), ..o() })
        .commit_on_any_branch(&ctx, "o", "r", &sha, 10)
        .unwrap_err();
    assert!(e.is(Sentinel::BranchScanUnavailable) && e.text().contains("Could not resolve"), "{e}");
    assert_eq!(e.text(), "branch scan unavailable: GraphQL: Could not resolve to a Repository");

    // partial data with errors: a scan with holes cannot give a verdict
    let f = FakeGitHub::new();
    f.handle("/graphql", |_| {
        Resp::ok(r#"{"data":{"repository":{"refs":{"pageInfo":{"hasNextPage":false,"endCursor":""},"nodes":[{"name":"b","compare":null}]}}},"errors":[{"message":"Field error"}]}"#)
    });
    let e = f
        .client(HttpGitHubOptions { token: "tok".into(), ..o() })
        .commit_on_any_branch(&ctx, "o", "r", &sha, 10)
        .unwrap_err();
    assert!(e.is(Sentinel::BranchScanUnavailable), "{e}");

    // rejected token and rate limit
    let f = FakeGitHub::new();
    f.handle("/graphql", |_| Resp::status(401));
    let (ns, notify) = notices();
    let c = f.client(HttpGitHubOptions { token: "bad".into(), notify: Some(notify), ..o() });
    assert!(c.commit_on_any_branch(&ctx, "o", "r", &sha, 10).unwrap_err().is(Sentinel::BranchScanUnavailable));
    {
        let ns = ns.lock().unwrap();
        assert!(ns.len() == 1 && ns[0].contains("rejected"), "notices: {ns:?}");
    }
    let f = FakeGitHub::new();
    f.handle("/graphql", |_| Resp::with(403, r#"{"message":"secondary rate limit"}"#).header("Retry-After", "60"));
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    assert!(c.commit_on_any_branch(&ctx, "o", "r", &sha, 10).unwrap_err().is(Sentinel::RateLimited));
    let e = c.commit_on_any_branch(&ctx, "o", "r", &"b".repeat(40), 10).unwrap_err();
    assert!(e.is(Sentinel::RateLimited) && f.count("/graphql") == 1, "no second request after the limit: {e}");

    // unsafe names and short SHAs are not sent
    let f = FakeGitHub::new();
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    for (a, b, s) in [("o\"x", "r", sha.as_str()), ("o", "r{", sha.as_str()), ("o", "r", "abc")] {
        assert!(c.commit_on_any_branch(&ctx, a, b, s, 10).unwrap_err().is(Sentinel::BranchScanUnavailable));
    }
    assert_eq!(f.total(), 0, "nothing should be sent");
}

#[test]
fn graphql_url() {
    for (base, want) in [
        ("https://api.github.com", "https://api.github.com/graphql"),
        ("https://ghe.example.com/api/v3", "https://ghe.example.com/api/graphql"),
        ("https://ghe.example.com/api/v3/", "https://ghe.example.com/api/graphql"),
    ] {
        let c = HttpGitHubClient::new(HttpGitHubOptions { base_url: base.into(), ..o() }).unwrap();
        assert_eq!(c.graphql_url(), want, "{base}");
    }
    let c = HttpGitHubClient::new(HttpGitHubOptions { graphql_url: "https://api.github.com/x/graphql".into(), ..o() })
        .unwrap();
    assert_eq!(c.graphql_url(), "https://api.github.com/x/graphql", "the explicit URL wins");
    // The token is sent to the GraphQL URL, so it must be on the host of the REST API
    let (ns, notify) = notices();
    let c = HttpGitHubClient::new(HttpGitHubOptions {
        graphql_url: "https://evil.example.com/graphql".into(),
        notify: Some(notify),
        ..o()
    })
    .unwrap();
    assert_eq!(c.graphql_url(), "https://api.github.com/graphql");
    assert_eq!(ns.lock().unwrap().len(), 1, "a GraphQL URL on another host must be ignored");
}

/// The JSON of the scan in the cache is the one of v2 (`json.Marshal` of `GitHubBranchScan`).
#[test]
fn branch_scan_cache_is_the_one_of_v2() {
    let sha = "a".repeat(40);
    let f = FakeGitHub::new();
    graphql_branches(&f, vec![vec!["BEHIND"]], Arc::new(AtomicUsize::new(0)));
    let dir = f.tempdir();
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ttl: HOUR, cache_dir: dir.clone(), ..o() });
    c.commit_on_any_branch(&Ctx::new(), "O", "R", &sha, 7).unwrap();
    let name = format!("graphql:branch-scan:o/r@{sha}:7");
    let e = DiskCache::new(&dir, 0).get(&cache_key(&c.scope("tok"), &name), &name).expect("the scan is cached");
    assert_eq!(String::from_utf8(e.body).unwrap(), r#"{"Found":true,"Complete":false}"#);
    assert_eq!(c.base_string(), f.url);
}
