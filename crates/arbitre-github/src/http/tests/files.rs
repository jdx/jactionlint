//! github_http_files_test.go and github_release_date_http_test.go.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::super::client::{HttpGitHubClient, HttpGitHubOptions};
use super::super::util::base64_encode;
use super::fake::{FakeGitHub, Resp};
use crate::client::{Ctx, GitHubClient};
use crate::error::Sentinel;

const HOUR: Duration = Duration::from_secs(3600);
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn o() -> HttpGitHubOptions {
    HttpGitHubOptions::default()
}

/// `contentsJSON`: the answer of the contents API for a file. The API wraps the base64 at 60 columns.
pub fn contents_json(content: &str) -> String {
    let enc = base64_encode(content.as_bytes());
    let lines: Vec<&str> = enc.as_bytes().chunks(60).map(|c| std::str::from_utf8(c).unwrap()).collect();
    let wrapped = lines.join("\n") + "\n";
    format!(
        r#"{{"type":"file","encoding":"base64","size":{},"content":{}}}"#,
        content.len(),
        serde_json::to_string(&wrapped).unwrap()
    )
}

fn at(f: &FakeGitHub, opts: HttpGitHubOptions, t: SystemTime) -> HttpGitHubClient {
    let mut c = f.client(opts);
    c.now = Arc::new(move || t);
    c
}

#[test]
fn file_content() {
    let action = "name: x\ndescription: y\ninputs:\n  a:\n    description: the a input\n    required: true\nruns:\n  using: composite\n  steps: []\n";
    let f = FakeGitHub::new();
    f.json("/repos/o/r/contents/action.yml", &contents_json(action));
    f.json("/repos/o/r/contents/sub/dir/action.yml", &contents_json(action));
    f.json("/repos/o/r/contents/dir", r#"[{"type":"file","name":"action.yml"}]"#);
    f.json("/repos/o/r/contents/link", r#"{"type":"symlink","target":"x"}"#);
    f.json("/repos/o/r/contents/huge", r#"{"type":"file","encoding":"none","size":2000000,"content":""}"#);
    let got_ref = Arc::new(Mutex::new(String::new()));
    let g2 = got_ref.clone();
    f.handle("/repos/o/r/contents/ref.yml", move |r| {
        *g2.lock().unwrap() = r.query("ref");
        Resp::ok(contents_json("x: 1\n"))
    });
    let c = f.client(HttpGitHubOptions { ttl: HOUR, ..o() });
    let ctx = Ctx::new();
    assert_eq!(c.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap(), action.as_bytes());
    assert_eq!(c.file_content(&ctx, "o", "r", "main", "sub/dir/action.yml").unwrap(), action.as_bytes());
    c.file_content(&ctx, "o", "r", "feature/x", "ref.yml").unwrap();
    assert_eq!(*got_ref.lock().unwrap(), "feature/x", "the ref goes in the query");
    // Nothing which is not a regular file with its content is a file
    for p in ["missing.yml", "dir", "link"] {
        let e = c.file_content(&ctx, "o", "r", "v1", p).unwrap_err();
        assert!(e.is(Sentinel::NotFound), "{p}: want NotFound, got {e}");
    }
    let e = c.file_content(&ctx, "o", "r", "v1", "huge").unwrap_err();
    assert!(!e.is(Sentinel::NotFound), "a file which is too large is an error, not a missing file: {e}");
}

#[test]
fn file_content_refuses_invalid_names() {
    let f = FakeGitHub::new();
    let c = f.client(o());
    let ctx = Ctx::new();
    let long = "a/".repeat(200);
    for p in
        ["", "../x", "a/../x", "./x", "a//b", "/abs", "a b", "a\\b", "a%2fb", "a%2e%2e", "a?b", "a#b", "a\x00b", &long]
    {
        assert!(c.file_content(&ctx, "o", "r", "v1", p).is_err(), "path {p:?} should be refused");
    }
    for rf in ["", "..", "a..b", "a b", "a%2fb", "a\x00b", "x/"] {
        assert!(c.file_content(&ctx, "o", "r", rf, "action.yml").is_err(), "ref {rf:?} should be refused");
    }
    for (a, b) in [("..", "r"), ("o", ".."), ("o/x", "r")] {
        assert!(c.file_content(&ctx, a, b, "v1", "action.yml").is_err(), "repository {a}/{b} should be refused");
    }
    assert_eq!(f.total(), 0, "requests were sent for invalid names");
}

/// A file at a full commit SHA cannot change, so it is used from the cache whatever its age. A file at a tag or a
/// branch follows the TTL like every other answer, and a TTL of zero asks again for both.
#[test]
fn file_at_a_commit_is_kept_for_ever() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/contents/action.yml", &contents_json("name: x\n"));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let t0 = SystemTime::now();
    let later =
        |opts: HttpGitHubOptions, d: Duration| at(&f, HttpGitHubOptions { cache_dir: dir.clone(), ..opts }, t0 + d);
    let n = || f.count("/repos/o/r/contents/action.yml");

    let first = later(HttpGitHubOptions { ttl: HOUR, ..o() }, Duration::ZERO);
    for rf in [SHA, "v1"] {
        first.file_content(&ctx, "o", "r", rf, "action.yml").unwrap();
    }
    assert_eq!(n(), 2);

    // A year later: the commit is served from the cache and counted apart, the tag is revalidated (a 304)
    let next = later(HttpGitHubOptions { ttl: HOUR, ..o() }, HOUR * 24 * 365);
    next.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap();
    assert_eq!(n(), 2, "a file at a full SHA needs no request");
    let a = next.answer_stats();
    assert!(a.immutable == 1 && a.cache == 0 && a.network == 0 && a.oldest_fetched.is_empty(), "{a:?}");
    next.file_content(&ctx, "o", "r", "v1", "action.yml").unwrap();
    assert_eq!(n(), 3, "a file at a tag follows the TTL");
    let a = next.answer_stats();
    assert!(a.immutable == 1 && a.network == 1, "{a:?}");

    // Within the TTL it is an ordinary cache answer
    let soon = later(HttpGitHubOptions { ttl: HOUR, ..o() }, Duration::from_secs(60));
    soon.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap();
    let a = soon.answer_stats();
    assert!(a.cache == 1 && a.immutable == 0, "{a:?}");

    // A TTL of zero asks for every answer to be checked, immutable or not
    let zero = later(o(), Duration::from_secs(60));
    let before = n();
    zero.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap();
    assert_eq!(n(), before + 1, "--online-cache-ttl=0 revalidates");

    // And the offline mode serves it, as it serves everything
    let off = later(HttpGitHubOptions { ttl: HOUR, offline: true, ..o() }, HOUR * 24 * 365);
    assert_eq!(off.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap(), b"name: x\n");
    assert!(off.file_content(&ctx, "o", "r", "v2", "action.yml").unwrap_err().is(Sentinel::NotCached));
}

/// A missing file is remembered for the TTL like any other 404, also for a commit.
#[test]
fn missing_file_follows_the_ttl() {
    let f = FakeGitHub::new();
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let c = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    for _ in 0..3 {
        assert!(c.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap_err().is(Sentinel::NotFound));
    }
    assert_eq!(f.count("/repos/o/r/contents/action.yml"), 1, "a missing file is asked for once within the TTL");
    let later = at(&f, HttpGitHubOptions { cache_dir: dir, ttl: HOUR, ..o() }, SystemTime::now() + 2 * HOUR);
    assert!(later.file_content(&ctx, "o", "r", SHA, "action.yml").unwrap_err().is(Sentinel::NotFound));
    assert_eq!(f.count("/repos/o/r/contents/action.yml"), 2, "a missing file is asked for again after the TTL");
}

/// The contents of an action are cached for the token that fetched them, like every answer.
#[test]
fn file_content_is_per_token() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r", r#"{"private":true,"visibility":"private","default_branch":"main"}"#);
    f.json("/repos/o/r/contents/action.yml", &contents_json("name: private\n"));
    let dir = f.tempdir();
    let ctx = Ctx::new();
    f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: "a".into(), ..o() })
        .file_content(&ctx, "o", "r", SHA, "action.yml")
        .unwrap();
    let e = f
        .client(HttpGitHubOptions { cache_dir: dir, ttl: HOUR, token: "b".into(), offline: true, ..o() })
        .file_content(&ctx, "o", "r", SHA, "action.yml")
        .unwrap_err();
    assert!(e.is(Sentinel::NotCached), "the file of a private repository must not reach another token: {e}");
}

#[test]
fn release_date() {
    let sha = "a".repeat(40);
    let ctx = Ctx::new();
    let published = crate::time::parse_rfc3339("2026-10-11T09:00:00Z");
    let committed = crate::time::parse_rfc3339("2026-10-01T08:30:00Z");
    let commit_path = format!("/repos/o/r/git/commits/{sha}");

    // a release
    let f = FakeGitHub::new();
    f.json(
        "/repos/o/r/releases/tags/v1.2.0",
        r#"{"tag_name":"v1.2.0","draft":false,"published_at":"2026-10-11T09:00:00Z"}"#,
    );
    let d = f.client(o()).release_date(&ctx, "o", "r", "v1.2.0", &sha).unwrap();
    assert!(d.published_at == published && d.committed_at.is_none(), "{d:?}");
    assert_eq!(f.count(&commit_path), 0, "the commit is not asked for when the release has a date");

    // a tag without a release has the date of the commit
    let f = FakeGitHub::new();
    f.json(
        &commit_path,
        &format!(r#"{{"sha":"{sha}","committer":{{"date":"2026-10-01T08:30:00Z"}},"author":{{"date":"2026-09-01T08:30:00Z"}}}}"#),
    );
    let d = f.client(o()).release_date(&ctx, "o", "r", "v1.2.0", &sha).unwrap();
    assert!(d.published_at.is_none() && d.committed_at == committed, "{d:?}");

    // a draft is not a release
    let f = FakeGitHub::new();
    f.json("/repos/o/r/releases/tags/v1.2.0", r#"{"draft":true,"published_at":"2026-10-11T09:00:00Z"}"#);
    f.json(&commit_path, r#"{"committer":{"date":"2026-10-01T08:30:00Z"}}"#);
    let d = f.client(o()).release_date(&ctx, "o", "r", "v1.2.0", &sha).unwrap();
    assert!(d.published_at.is_none() && d.committed_at == committed, "{d:?}");

    // a commit without a tag
    let f = FakeGitHub::new();
    f.json(&commit_path, r#"{"committer":{"date":"2026-10-01T08:30:00Z"}}"#);
    let d = f.client(o()).release_date(&ctx, "o", "r", "", &sha).unwrap();
    assert_eq!(d.committed_at, committed);
    assert_eq!(f.total(), 1);

    // a tag with a slash is looked up by its commit
    let f = FakeGitHub::new();
    f.json(&commit_path, r#"{"committer":{"date":"2026-10-01T08:30:00Z"}}"#);
    let d = f.client(o()).release_date(&ctx, "o", "r", "save/v1.0.0", &sha).unwrap();
    assert_eq!(d.committed_at, committed);
    assert_eq!(f.total(), 1, "the tag with a slash must not be put in a path");

    // unknown things have no date, and are no failure
    let f = FakeGitHub::new();
    let d = f.client(o()).release_date(&ctx, "o", "r", "v9", &sha).unwrap();
    assert!(d.time().is_none(), "{d:?}");

    // a failure is an error
    let f = FakeGitHub::new();
    f.handle("/repos/o/r/releases/tags/v1", |_| Resp::with(500, "boom\n"));
    assert!(f.client(o()).release_date(&ctx, "o", "r", "v1", &sha).is_err(), "a server error is not a missing release");

    // names are validated
    let f = FakeGitHub::new();
    let c = f.client(o());
    assert!(c.release_date(&ctx, "o/x", "r", "v1", &sha).is_err(), "an invalid owner");
    let d = c.release_date(&ctx, "o", "r", "../v1", "not-a-sha").unwrap();
    assert!(d.time().is_none() && f.total() == 0, "an invalid tag and commit send nothing");
}
