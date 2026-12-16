//! The tests of store_test.go, service_test.go and real_test.go.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value as Json, json};

use super::*;

/// A directory that is removed at the end of the test.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> TempDir {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        let p = std::env::temp_dir()
            .join(format!("jactionlint-test-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()));
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---- store_test.go

fn save(s: &Store, scope: &str, key: &str, version: &str, body: &str) -> Entry {
    let p = s.reserve(scope, key, version).unwrap_or_else(|e| panic!("reserve {key}: {e}"));
    fs::write(&p.path, body).unwrap();
    s.commit(&p, body.len() as i64).unwrap_or_else(|e| panic!("commit {key}: {e}"))
}

/// A store whose clock is the time in the cell.
fn new_store(dir: &TempDir) -> (Store, Arc<Mutex<SystemTime>>) {
    let mut s = Store::open(dir.path()).unwrap();
    // 2026-01-01T12:00:00Z
    let now = Arc::new(Mutex::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1767268800)));
    let clock = now.clone();
    s.now = Arc::new(move || *clock.lock().unwrap());
    (s, now)
}

fn advance(now: &Mutex<SystemTime>, d: Duration) {
    let mut t = now.lock().unwrap();
    *t += d;
}

const HOUR: Duration = Duration::from_secs(3600);
const DAY: Duration = Duration::from_secs(24 * 3600);

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn lookup_semantics() {
    let dir = TempDir::new();
    let (s, now) = new_store(&dir);
    let (main, feat) = ("refs/heads/main", "refs/heads/feature");
    save(&s, main, "npm-linux-abc", "v1", "main-abc");
    advance(&now, HOUR);
    save(&s, main, "npm-linux-def", "v1", "main-def");
    advance(&now, HOUR);
    save(&s, feat, "npm-linux-ghi", "v1", "feat-ghi");
    save(&s, main, "npm-linux-abc", "v2", "other version");

    type Case<'a> = (&'a str, &'a [&'a str], &'a str, &'a [&'a str], &'a str, &'a str);
    let cases: &[Case] = &[
        ("exact key", &[main], "npm-linux-abc", &[], "v1", "main-abc"),
        ("exact key, other version", &[main], "npm-linux-abc", &[], "v2", "other version"),
        ("version mismatch never matches", &[main], "npm-linux-abc", &["npm-"], "v3", ""),
        ("miss", &[main], "npm-linux-zzz", &[], "v1", ""),
        ("restore key prefix takes the newest", &[main], "npm-linux-zzz", &["npm-linux-"], "v1", "main-def"),
        ("restore keys in order", &[main], "x", &["nothing-", "npm-linux-a", "npm-"], "v1", "main-abc"),
        ("exact key beats a newer prefix match", &[main], "npm-linux-abc", &["npm-linux-d"], "v1", "main-abc"),
        ("feature scope sees its own save", &[feat, main], "npm-linux-ghi", &[], "v1", "feat-ghi"),
        ("feature falls back to the default branch", &[feat, main], "npm-linux-abc", &[], "v1", "main-abc"),
        ("the default branch does not see a feature save", &[main], "npm-linux-ghi", &[], "v1", ""),
        ("a prefix prefers the current scope", &[feat, main], "x", &["npm-linux-"], "v1", "feat-ghi"),
        ("keys are case sensitive", &[main], "NPM-LINUX-ABC", &[], "v1", ""),
    ];
    for &(name, scopes, key, restore, version, want) in cases {
        let e = s.lookup(&strings(scopes), key, &strings(restore), version).unwrap();
        match e {
            None => assert_eq!(want, "", "{name}: not found"),
            Some(e) => {
                assert_ne!(want, "", "{name}: found {}", e.key);
                assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), want, "{name}: found {}", e.key);
            }
        }
    }
}

#[test]
fn immutable_keys() {
    let dir = TempDir::new();
    let (s, _) = new_store(&dir);
    save(&s, "main", "k", "v", "first");
    assert!(matches!(s.reserve("main", "k", "v"), Err(CacheError::Exists)), "a saved key must be refused");
    // the same key in another scope or version is a different cache
    let p = s.reserve("feature", "k", "v").expect("other scope");
    s.abort(&p);
    s.reserve("main", "k", "v2").expect("other version");
    // a second reservation of a key being uploaded is refused too
    assert!(matches!(s.reserve("main", "k", "v2"), Err(CacheError::Exists)), "a key being uploaded must be refused");
    let ro_dir = TempDir::new();
    let mut ro = Store::open(ro_dir.path()).unwrap();
    ro.read_only = true;
    assert!(matches!(ro.reserve("main", "x", "v"), Err(CacheError::ReadOnly)));
}

#[test]
fn commit_checks_size() {
    let dir = TempDir::new();
    let (s, _) = new_store(&dir);
    let p = s.reserve("main", "k", "v").unwrap();
    fs::write(&p.path, "12345").unwrap();
    assert!(s.commit(&p, 99).is_err(), "a wrong size must fail");
    s.commit(&p, 5).unwrap();
    let p2 = s.reserve("main", "empty", "v").unwrap();
    let err = s.commit(&p2, 0).unwrap_err();
    assert_eq!(err.to_string(), "nothing was uploaded for empty");
}

#[test]
fn expiry_and_eviction() {
    let dir = TempDir::new();
    let (mut s, now) = new_store(&dir);
    s.ttl = 7 * DAY;
    let main = strings(&["main"]);
    save(&s, "main", "old", "v", "o");
    advance(&now, 6 * DAY);
    assert!(s.lookup(&main, "old", &[], "v").unwrap().is_some(), "an entry unread for 6 days must still be there");
    // the lookup refreshed it
    advance(&now, 6 * DAY);
    assert!(s.lookup(&main, "old", &[], "v").unwrap().is_some(), "a read refreshes the expiry");
    advance(&now, 8 * DAY);
    assert!(s.lookup(&main, "old", &[], "v").unwrap().is_none(), "an entry unread for 8 days must be gone");
    // an expired key can be saved again
    save(&s, "main", "old", "v", "new");

    // size cap: the least recently used entries go first
    s.max_bytes = 10;
    save(&s, "main", "a", "v", "aaaa");
    advance(&now, Duration::from_secs(60));
    save(&s, "main", "b", "v", "bbbb");
    advance(&now, Duration::from_secs(60));
    s.lookup(&main, "a", &[], "v").unwrap(); // a is now newer than b
    advance(&now, Duration::from_secs(60));
    save(&s, "main", "c", "v", "cccc");
    let es = s.list().unwrap();
    let keys: Vec<&str> = es.iter().map(|e| e.key.as_str()).collect();
    assert!(!keys.contains(&"b") && keys.contains(&"a") && keys.contains(&"c"), "eviction kept {keys:?}, want a and c");
    assert!(s.total_size().unwrap() <= 10);
    let files = fs::read_dir(s.dir().join("entries")).unwrap().count();
    assert_eq!(files, es.len(), "{files} archives for {} entries", es.len());
}

#[test]
fn remove_and_prune() {
    let dir = TempDir::new();
    let (s, _) = new_store(&dir);
    save(&s, "main", "go-1", "v", "x");
    save(&s, "main", "go-2", "v", "x");
    save(&s, "main", "rust-1", "v", "x");
    assert_eq!(s.remove("go-*").unwrap(), 2);
    assert_eq!(s.remove("rust-1").unwrap(), 1);
    assert_eq!(s.remove("nope").unwrap(), 0);
    // a stray archive is removed by prune
    let stray = s.dir().join("entries").join("stray.bin");
    fs::write(&stray, "x").unwrap();
    s.prune().unwrap();
    assert!(!stray.exists(), "prune left a stray archive");
}

#[test]
fn store_survives_reopen() {
    let dir = TempDir::new();
    let s = Store::open(dir.path()).unwrap();
    save(&s, "main", "k", "v", "body");
    let s2 = Store::open(dir.path()).unwrap();
    let e = s2.lookup(&strings(&["main"]), "k", &[], "v").unwrap().expect("found");
    assert_eq!(fs::read_to_string(s2.path(&e)).unwrap(), "body");
    fs::write(dir.path().join("index.json"), "{broken").unwrap();
    let err = s2.lookup(&strings(&["main"]), "k", &[], "v").unwrap_err();
    assert!(err.to_string().contains("is damaged (remove it to start over)"), "{err}");
}

/// Runs `f` with every save of the index failing, as on a full disk.
fn failing_saves<T>(f: impl FnOnce() -> T) -> T {
    store::FAIL_SAVE.with(|c| c.set(true));
    let out = f();
    store::FAIL_SAVE.with(|c| c.set(false));
    out
}

fn archives(s: &Store) -> usize {
    fs::read_dir(s.dir().join("entries")).unwrap().count()
}

/// A commit whose index cannot be saved keeps the entries that its eviction dropped, and leaves the upload where it
/// was, so that the commit can be tried again.
#[test]
fn failed_commit_keeps_entries_and_upload() {
    let dir = TempDir::new();
    let (mut s, now) = new_store(&dir);
    s.max_bytes = 10;
    let main = strings(&["main"]);
    save(&s, "main", "old", "v", "oooooo");
    advance(&now, Duration::from_secs(60));
    let p = s.reserve("main", "new", "v").unwrap();
    fs::write(&p.path, "nnnnnn").unwrap();
    assert!(failing_saves(|| s.commit(&p, 6)).is_err());
    let old = s.lookup(&main, "old", &[], "v").unwrap().expect("the old entry");
    assert_eq!(fs::read_to_string(s.path(&old)).unwrap(), "oooooo", "the archive of the old entry is gone");
    assert_eq!(fs::read_to_string(&p.path).unwrap(), "nnnnnn", "the upload is gone");
    assert!(s.lookup(&main, "new", &[], "v").unwrap().is_none());
    assert_eq!(archives(&s), 1);
    // the retry evicts the old entry, and only now deletes its archive
    let e = s.commit(&p, 6).unwrap();
    assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), "nnnnnn");
    assert!(s.lookup(&main, "old", &[], "v").unwrap().is_none());
    assert_eq!(archives(&s), 1);
}

/// A removal or a prune whose index cannot be saved deletes no archive that the index on disk still names.
#[test]
fn failed_remove_and_prune_keep_archives() {
    let dir = TempDir::new();
    let (mut s, now) = new_store(&dir);
    let main = strings(&["main"]);
    save(&s, "main", "k", "v", "data");
    assert!(failing_saves(|| s.remove("k")).is_err());
    let e = s.lookup(&main, "k", &[], "v").unwrap().expect("the entry");
    assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), "data");
    s.ttl = DAY;
    advance(&now, 2 * DAY);
    assert!(failing_saves(|| s.prune()).is_err());
    assert_eq!(archives(&s), 1, "prune deleted the archive of an entry of the index on disk");
    assert_eq!(s.prune().unwrap(), 1);
    assert_eq!(archives(&s), 0);
}

/// A reservation whose index cannot be saved is not pending: a retry gets an upload.
#[test]
fn failed_reservation_is_not_pending() {
    let dir = TempDir::new();
    let (s, _) = new_store(&dir);
    assert!(failing_saves(|| s.reserve("main", "k", "v")).is_err());
    assert!(s.find_pending("main", "k", "v").is_none());
    let p = s.reserve("main", "k", "v").expect("the retry of a failed reservation");
    assert!(matches!(s.reserve("main", "k", "v"), Err(CacheError::Exists)), "a reservation must still block");
    s.abort(&p);
}

/// Entries whose keys and versions join to the same text have archives of their own. Two entries that share an
/// archive, as v2 could name them, keep it until neither names it.
#[test]
fn distinct_entries_have_distinct_archives() {
    let dir = TempDir::new();
    let (s, _) = new_store(&dir);
    let sc = strings(&["s"]);
    let first = save(&s, "s", "a", "b\0c", "first");
    let second = save(&s, "s", "a\0b", "c", "second");
    assert_ne!(first.file, second.file);
    for (key, version, want) in [("a", "b\0c", "first"), ("a\0b", "c", "second")] {
        let e = s.lookup(&sc, key, &[], version).unwrap().expect(want);
        assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), want);
    }
    assert_eq!(s.remove("a").unwrap(), 1);
    let e = s.lookup(&sc, "a\0b", &[], "c").unwrap().expect("the other entry");
    assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), "second");

    // an index of v2 with two entries of one archive
    let shared = TempDir::new();
    fs::create_dir_all(shared.path().join("entries")).unwrap();
    let entry = |id: i64, key: &str| {
        json!({"id": id, "key": key, "version": "v", "scope": "s", "size": 4, "file": "same.bin",
            "created": "2026-01-01T12:00:00Z", "last_used": "2026-01-01T12:00:00Z"})
    };
    let ix = json!({"next_id": 3, "entries": [entry(1, "x"), entry(2, "y")]});
    fs::write(shared.path().join("index.json"), ix.to_string()).unwrap();
    fs::write(shared.path().join("entries").join("same.bin"), "data").unwrap();
    let (mut s, _) = new_store(&shared);
    s.ttl = Duration::ZERO;
    assert_eq!(s.remove("x").unwrap(), 1);
    let e = s.lookup(&sc, "y", &[], "v").unwrap().expect("y");
    assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), "data", "the removal of x deleted the archive of y");
    assert_eq!(s.remove("y").unwrap(), 1);
    assert_eq!(archives(&s), 0);
}

/// An archive larger than the whole cache is refused before anything is evicted: v2 saved it, evicted everything
/// with it, and reported a success.
#[test]
fn archive_larger_than_the_cache_is_refused() {
    let dir = TempDir::new();
    let (mut s, _) = new_store(&dir);
    s.max_bytes = 10;
    save(&s, "main", "small", "v", "aaaa");
    let p = s.reserve("main", "big", "v").unwrap();
    fs::write(&p.path, "bbbbbbbbbbb").unwrap();
    let err = s.commit(&p, 11).unwrap_err();
    assert_eq!(err.to_string(), "the upload of big has 11 bytes, more than the 10 bytes of the cache");
    let e = s.lookup(&strings(&["main"]), "small", &[], "v").unwrap().expect("the small entry was evicted");
    assert_eq!(fs::read_to_string(s.path(&e)).unwrap(), "aaaa");
    // one that fits by itself still evicts the others
    let p = s.reserve("main", "fits", "v").unwrap();
    fs::write(&p.path, "cccccccccc").unwrap();
    s.commit(&p, 10).unwrap();
    let keys: Vec<String> = s.list().unwrap().into_iter().map(|e| e.key).collect();
    assert_eq!(keys, ["fits"]);
}

/// The lock of a directory excludes a second lock of it, from another handle of the file, until it is dropped: on
/// Windows too, where v2 takes no lock.
#[test]
fn lock_dir_excludes_another_handle() {
    let dir = TempDir::new();
    let first = lock_dir(dir.path()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let path = dir.path().to_path_buf();
    let waiter = std::thread::spawn(move || {
        let second = lock_dir(&path).unwrap();
        tx.send(()).unwrap();
        drop(second);
    });
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "a second lock was taken while the first was held");
    drop(first);
    rx.recv_timeout(Duration::from_secs(10)).expect("the second lock after the first was dropped");
    waiter.join().unwrap();
}

/// The index of v2 and of the port is the same file.
#[test]
fn index_of_v2() {
    let dir = TempDir::new();
    fs::create_dir_all(dir.path().join("entries")).unwrap();
    // as Go writes it, in a time zone east of UTC
    let v2 = r#"{
 "next_id": 3,
 "entries": [
  {
   "id": 2,
   "key": "npm-<linux>",
   "version": "ver",
   "scope": "refs/heads/main",
   "size": 4,
   "file": "abc.bin",
   "created": "2026-01-01T13:00:00.123456789+01:00",
   "last_used": "2026-01-01T13:00:00.5+01:00"
  }
 ]
}"#;
    fs::write(dir.path().join("index.json"), v2).unwrap();
    fs::write(dir.path().join("entries").join("abc.bin"), "data").unwrap();
    let (mut s, now) = new_store(&dir);
    s.ttl = Duration::ZERO;
    let e = s.lookup(&strings(&["refs/heads/main"]), "npm-", &strings(&["npm-"]), "ver").unwrap().unwrap();
    // a SystemTime of Windows counts in 100 ns
    let nanos = if cfg!(windows) { 123456700 } else { 123456789 };
    let frac = if cfg!(windows) { "1234567" } else { "123456789" };
    assert_eq!(e.created, SystemTime::UNIX_EPOCH + Duration::new(1767268800, nanos));
    assert_eq!(e.last_used, *now.lock().unwrap());
    let p = s.reserve("refs/heads/main", "k", "ver").unwrap();
    assert_eq!(p.id, 3);
    s.abort(&p);
    let text = fs::read_to_string(dir.path().join("index.json")).unwrap();
    assert!(text.starts_with("{\n \"next_id\": 4,\n \"entries\": [\n  {\n   \"id\": 2,"), "{text}");
    assert!(text.contains(&format!("\"created\": \"2026-01-01T12:00:00.{frac}Z\"")), "{text}");
    s.remove("npm-*").unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("index.json")).unwrap(),
        "{\n \"next_id\": 4,\n \"entries\": null\n}"
    );
}

// ---- service_test.go

/// A request of the test client: the status, the body and the headers (names in lower case) of the answer.
pub(crate) fn http(
    method: &str,
    url: &str,
    token: &str,
    body: &[u8],
    hdr: &[(&str, &str)],
) -> (u16, Vec<u8>, BTreeMap<String, String>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, target) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let target = if target.is_empty() { "/" } else { target };
    let mut conn = TcpStream::connect(host).unwrap();
    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !token.is_empty() {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    for (k, v) in hdr {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    conn.write_all(req.as_bytes()).unwrap();
    conn.write_all(body).unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("an HTTP answer");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut data = raw[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    if headers.get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        let mut out = Vec::new();
        let mut rest = &data[..];
        loop {
            let nl = rest.windows(2).position(|w| w == b"\r\n").unwrap();
            let n = usize::from_str_radix(std::str::from_utf8(&rest[..nl]).unwrap().trim(), 16).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&rest[nl + 2..nl + 2 + n]);
            rest = &rest[nl + 2 + n + 2..];
        }
        data = out;
    } else if let Some(n) = headers.get("content-length").and_then(|n| n.parse::<usize>().ok()) {
        data.truncate(n);
    }
    (status, data, headers)
}

fn new_service(read_only: bool) -> (Service, Arc<Store>, TempDir) {
    let dir = TempDir::new();
    let mut st = Store::open(dir.path()).unwrap();
    st.read_only = read_only;
    let st = Arc::new(st);
    let svc = Service::new(st.clone(), strings(&["refs/heads/main"])).unwrap();
    (svc, st, dir)
}

const TWIRP: &str = "/twirp/github.actions.results.api.v1.CacheService/";

fn rpc(svc: &Service, method: &str, req: Json) -> Json {
    let b = serde_json::to_vec(&req).unwrap();
    let url = format!("{}{TWIRP}{method}", svc.origin());
    let (code, body, _) = http("POST", &url, svc.token(), &b, &[("Content-Type", "application/json")]);
    assert_eq!(code, 200, "{method}: {}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{method} answered {:?}, which is not JSON", String::from_utf8_lossy(&body)))
}

#[test]
fn v2_round_trip_small() {
    let (svc, _st, _dir) = new_service(false);
    let create = rpc(&svc, "CreateCacheEntry", json!({"key": "k1", "version": "ver"}));
    assert_eq!(create["ok"], true, "{create}");
    let up = create["signedUploadUrl"].as_str().unwrap();
    // the SDK keeps the query string and adds its own
    let (code, _, _) =
        http("PUT", up, "", b"archive-bytes", &[("x-ms-blob-type", "BlockBlob"), ("x-ms-version", "2024-11-04")]);
    assert_eq!(code, 201, "Put Blob");
    let fin = rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": "k1", "size_bytes": "13", "version": "ver"}));
    assert_eq!(fin["ok"], true, "{fin}");
    // the same key again: the client prints "Unable to reserve cache"
    let again = rpc(&svc, "CreateCacheEntry", json!({"key": "k1", "version": "ver"}));
    assert_eq!(again["ok"], false, "a saved key must not be reserved again: {again}");
    let get = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": "k1-miss", "restore_keys": ["k"], "version": "ver"}));
    assert!(get["ok"] == true && get["matchedKey"] == "k1", "{get}");
    let (code, body, hdr) = http("GET", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[]);
    assert_eq!((code, &body[..]), (200, &b"archive-bytes"[..]), "download");
    assert_eq!(hdr.get("content-type").map(String::as_str), Some("application/octet-stream"));
    // a range, as the concurrent download of @actions/cache asks
    let (code, body, hdr) =
        http("GET", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[("Range", "bytes=8-12")]);
    assert_eq!((code, &body[..]), (206, &b"bytes"[..]), "range");
    assert_eq!(hdr.get("content-range").map(String::as_str), Some("bytes 8-12/13"));
    let (code, body, hdr) = http("HEAD", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[]);
    assert!(code == 200 && body.is_empty(), "HEAD: {code} {body:?}");
    assert_eq!(hdr.get("content-length").map(String::as_str), Some("13"));
    let miss = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": "other", "version": "ver"}));
    assert_eq!(miss["ok"], false, "{miss}");
    let wrong = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": "k1", "version": "other-version"}));
    assert_eq!(wrong["ok"], false, "a different version must not match: {wrong}");
}

#[test]
fn v2_blocks_out_of_order() {
    let (svc, _st, _dir) = new_service(false);
    let create = rpc(&svc, "CreateCacheEntry", json!({"key": "big", "version": "v"}));
    let up = create["signed_upload_url"].as_str().unwrap().to_string();
    let parts = [("AAA=", "first-"), ("BBB=", "second-"), ("CCC=", "third")];
    // uploaded in a different order than the block list
    for i in [2, 0, 1] {
        let (id, data) = parts[i];
        let url = format!("{up}&comp=block&blockid={}", id.replace('=', "%3D"));
        let (code, _, _) = http("PUT", &url, "", data.as_bytes(), &[]);
        assert_eq!(code, 201, "Put Block {id}");
    }
    let list = r#"<?xml version="1.0" encoding="utf-8"?><BlockList><Latest>AAA=</Latest><Latest>BBB=</Latest><Latest>CCC=</Latest></BlockList>"#;
    assert_eq!(http("PUT", &format!("{up}&comp=blocklist"), "", list.as_bytes(), &[]).0, 201, "Put Block List");
    let size = "first-second-third".len();
    let fin =
        rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": "big", "sizeBytes": size.to_string(), "version": "v"}));
    assert_eq!(fin["ok"], true, "{fin}");
    let get = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": "big", "version": "v"}));
    let (_, body, _) = http("GET", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[]);
    assert_eq!(String::from_utf8_lossy(&body), "first-second-third");
    // an unknown block in the list is refused
    let create = rpc(&svc, "CreateCacheEntry", json!({"key": "bad", "version": "v"}));
    let up = create["signedUploadUrl"].as_str().unwrap();
    let (code, _, _) =
        http("PUT", &format!("{up}&comp=blocklist"), "", b"<BlockList><Latest>nope</Latest></BlockList>", &[]);
    assert_eq!(code, 400, "unknown block");
    // a size that disagrees with the upload does not commit
    let create = rpc(&svc, "CreateCacheEntry", json!({"key": "short", "version": "v"}));
    http("PUT", create["signedUploadUrl"].as_str().unwrap(), "", b"abc", &[("x-ms-blob-type", "BlockBlob")]);
    let fin = rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": "short", "size_bytes": "999", "version": "v"}));
    assert_eq!(fin["ok"], false, "{fin}");
}

#[test]
fn auth_and_signatures() {
    let (svc, st, _dir) = new_service(false);
    // every answer is JSON, because the client retries on a body that is not
    let token = svc.token().to_string();
    let cases: &[(&str, String, &str, u16)] = &[
        ("POST", format!("{TWIRP}CreateCacheEntry"), "", 401),
        ("POST", format!("{TWIRP}CreateCacheEntry"), "wrong", 401),
        ("POST", "/twirp/other.Service/CreateCacheEntry".to_string(), &token, 404),
        ("GET", "/_apis/artifactcache/cache?keys=k&version=v".to_string(), "", 401),
        ("GET", "/_apis/artifactcache/cache?keys=k&version=v".to_string(), &token, 204),
        ("GET", "/nope".to_string(), "", 404),
        ("GET", "/_blobs/dl/1?sig=bad".to_string(), "", 403),
        ("PUT", "/_blobs/up/1".to_string(), "", 403),
    ];
    for (method, path, token, want) in cases {
        let (code, body, hdr) = http(method, &format!("{}{path}", svc.origin()), token, b"{}", &[]);
        assert_eq!(code, *want, "{method} {path} (token {token:?})");
        if code != 204 {
            assert!(
                serde_json::from_slice::<Json>(&body).is_ok(),
                "{method} {path}: the body {:?} is not JSON (content-type {:?})",
                String::from_utf8_lossy(&body),
                hdr.get("content-type")
            );
        }
    }
    // a signature for one id does not work for another, or for the other direction
    let code = http("GET", &format!("{}/_blobs/dl/2?sig={}", svc.origin(), svc.sign("dl", 1)), "", b"", &[]).0;
    assert_eq!(code, 403, "a signature of another id was accepted");
    let code = http("GET", &format!("{}/_blobs/dl/1?sig={}", svc.origin(), svc.sign("up", 1)), "", b"", &[]).0;
    assert_eq!(code, 403, "an upload signature downloaded");
    // a step has the token, so a URL signed with it must not download an entry of a scope that lookups skip
    let other = save(&st, "refs/heads/other", "k", "v", "secret");
    let forged = store::hex(&service::hmac_sha256(svc.token().as_bytes(), format!("dl/{}", other.id).as_bytes()));
    let code = http("GET", &format!("{}/_blobs/dl/{}?sig={forged}", svc.origin(), other.id), "", b"", &[]).0;
    assert_eq!(code, 403, "a URL signed with the runtime token downloaded");
    let code =
        http("GET", &format!("{}/_blobs/dl/{}?sig={}", svc.origin(), other.id, svc.sign("dl", other.id)), "", b"", &[])
            .0;
    assert_eq!(code, 200, "a URL signed by the service did not download");
    let env = svc.env();
    assert!(env["ACTIONS_CACHE_URL"].ends_with('/'));
    assert_eq!(env["ACTIONS_CACHE_SERVICE_V2"], "true");
    assert_eq!(env["ACTIONS_RUNTIME_TOKEN"], svc.token());
}

#[test]
fn v1_round_trip() {
    let (svc, _st, _dir) = new_service(false);
    let base = format!("{}/_apis/artifactcache/", svc.origin());
    let (code, body, _) =
        http("POST", &format!("{base}caches"), svc.token(), br#"{"key":"v1key","version":"ver","cacheSize":10}"#, &[]);
    assert_eq!(code, 201, "reserve: {}", String::from_utf8_lossy(&body));
    let id = serde_json::from_slice::<Json>(&body).unwrap()["cacheId"].as_i64().unwrap();
    // two chunks, the second one first, as the client sends them concurrently
    let patch = |rng: &str, data: &str| {
        let (c, b, _) = http(
            "PATCH",
            &format!("{base}caches/{id}"),
            svc.token(),
            data.as_bytes(),
            &[("Content-Type", "application/octet-stream"), ("Content-Range", rng)],
        );
        assert_eq!(c, 204, "PATCH {rng}: {}", String::from_utf8_lossy(&b));
    };
    patch("bytes 5-9/*", "WORLD");
    patch("bytes 0-4/*", "HELLO");
    let (c, b, _) = http("POST", &format!("{base}caches/{id}"), svc.token(), br#"{"size":10}"#, &[]);
    assert_eq!(c, 204, "commit: {}", String::from_utf8_lossy(&b));
    let c =
        http("POST", &format!("{base}caches"), svc.token(), br#"{"key":"v1key","version":"ver","cacheSize":10}"#, &[])
            .0;
    assert_eq!(c, 409, "a saved key must conflict");
    let (code, body, _) = http("GET", &format!("{base}cache?keys=miss%2Cv1&version=ver"), svc.token(), b"", &[]);
    assert_eq!(code, 200, "lookup: {}", String::from_utf8_lossy(&body));
    let hit: Json = serde_json::from_slice(&body).unwrap();
    assert_eq!(hit["cacheKey"], "v1key", "{hit}");
    let (_, data, _) = http("GET", hit["archiveLocation"].as_str().unwrap(), "", b"", &[]);
    assert_eq!(data, b"HELLOWORLD");
    assert_eq!(
        http("GET", &format!("{base}cache?keys=none&version=ver"), svc.token(), b"", &[]).0,
        204,
        "a miss must be 204"
    );
}

/// A v1 upload commits only when its chunks wrote every byte: a missing chunk, or one whose body was shorter than its
/// range, leaves a hole of zeros in a file whose length is right.
#[test]
fn v1_commit_needs_every_chunk() {
    let (svc, _st, _dir) = new_service(false);
    let base = format!("{}/_apis/artifactcache/", svc.origin());
    let reserve = |key: &str| {
        let body = format!(r#"{{"key":"{key}","version":"ver","cacheSize":10}}"#);
        let (code, b, _) = http("POST", &format!("{base}caches"), svc.token(), body.as_bytes(), &[]);
        assert_eq!(code, 201, "reserve: {}", String::from_utf8_lossy(&b));
        serde_json::from_slice::<Json>(&b).unwrap()["cacheId"].as_i64().unwrap()
    };
    let patch = |id: i64, rng: &str, data: &str| {
        let hdr = [("Content-Type", "application/octet-stream"), ("Content-Range", rng)];
        let c = http("PATCH", &format!("{base}caches/{id}"), svc.token(), data.as_bytes(), &hdr).0;
        assert_eq!(c, 204, "PATCH {rng}");
    };
    let commit = |id: i64| http("POST", &format!("{base}caches/{id}"), svc.token(), br#"{"size":10}"#, &[]);
    let restore = |key: &str| {
        let (code, b, _) = http("GET", &format!("{base}cache?keys={key}&version=ver"), svc.token(), b"", &[]);
        if code == 204 {
            return None;
        }
        let hit: Json = serde_json::from_slice(&b).unwrap();
        Some(http("GET", hit["archiveLocation"].as_str().unwrap(), "", b"", &[]).1)
    };

    let id = reserve("tail");
    patch(id, "bytes 5-9/*", "WORLD");
    let (c, b, _) = commit(id);
    assert_eq!(c, 400, "a commit without the first chunk: {}", String::from_utf8_lossy(&b));
    assert!(
        String::from_utf8_lossy(&b).contains("has no chunk for the bytes from 0"),
        "{}",
        String::from_utf8_lossy(&b)
    );
    assert_eq!(restore("tail"), None);
    // the missing chunk completes it
    patch(id, "bytes 0-4/*", "HELLO");
    assert_eq!(commit(id).0, 204);
    assert_eq!(restore("tail").as_deref(), Some(&b"HELLOWORLD"[..]));

    // a chunk whose body is shorter than its range
    let id = reserve("short");
    patch(id, "bytes 0-8/*", "HELLO");
    patch(id, "bytes 9-9/*", "D");
    assert_eq!(commit(id).0, 400, "a commit with a hole after a short chunk");
    patch(id, "bytes 5-8/*", "WORL");
    assert_eq!(commit(id).0, 204);
    assert_eq!(restore("short").as_deref(), Some(&b"HELLOWORLD"[..]));
}

/// The chunks of a v1 upload are checked whichever API finalizes it, and a chunk does not create again the file of an
/// upload that was removed after an earlier chunk.
#[test]
fn v1_chunks_are_checked_on_every_path() {
    let (svc, st, _dir) = new_service(false);
    let base = format!("{}/_apis/artifactcache/", svc.origin());
    let reserve = |key: &str| {
        let body = format!(r#"{{"key":"{key}","version":"ver","cacheSize":10}}"#);
        let (code, b, _) = http("POST", &format!("{base}caches"), svc.token(), body.as_bytes(), &[]);
        assert_eq!(code, 201, "reserve: {}", String::from_utf8_lossy(&b));
        serde_json::from_slice::<Json>(&b).unwrap()["cacheId"].as_i64().unwrap()
    };
    let patch = |id: i64, rng: &str, data: &str| {
        let hdr = [("Content-Type", "application/octet-stream"), ("Content-Range", rng)];
        http("PATCH", &format!("{base}caches/{id}"), svc.token(), data.as_bytes(), &hdr).0
    };
    let finalize =
        |key: &str| rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": key, "sizeBytes": "10", "version": "ver"}));

    // FinalizeCacheEntryUpload of a v1 upload without its first chunk
    let id = reserve("twirp");
    assert_eq!(patch(id, "bytes 5-9/*", "WORLD"), 204);
    let fin = finalize("twirp");
    assert_eq!(fin["ok"], false, "{fin}");
    assert!(fin["message"].as_str().unwrap().contains("no chunk for the bytes from 0"), "{fin}");
    assert_eq!(patch(id, "bytes 0-4/*", "HELLO"), 204);
    assert_eq!(finalize("twirp")["ok"], true);

    // the file of the upload goes (as `cache prune` removes an upload left alone for an hour) between two chunks
    let id = reserve("pruned");
    assert_eq!(patch(id, "bytes 0-4/*", "HELLO"), 204);
    fs::remove_file(&st.pending(id).unwrap().path).unwrap();
    assert_eq!(patch(id, "bytes 5-9/*", "WORLD"), 404, "a chunk created the removed upload again");
    let (c, b, _) = http("POST", &format!("{base}caches/{id}"), svc.token(), br#"{"size":10}"#, &[]);
    assert_eq!(c, 400, "commit of a removed upload: {}", String::from_utf8_lossy(&b));
}

/// A block ID that is a path on Windows (a drive, a parent) names a file in the directory of the blocks.
#[test]
fn v2_block_ids_that_are_paths() {
    let (svc, _st, dir) = new_service(false);
    let up = rpc(&svc, "CreateCacheEntry", json!({"key": "k", "version": "v"}))["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_string();
    for (id, data) in [("C%3Aescaped", "one-"), ("..", "two-"), ("C%3A%5C..%5Cx", "three")] {
        assert_eq!(http("PUT", &format!("{up}&comp=block&blockid={id}"), "", data.as_bytes(), &[]).0, 201, "{id}");
    }
    let list = r"<BlockList><Latest>C:escaped</Latest><Latest>..</Latest><Latest>C:\..\x</Latest></BlockList>";
    assert_eq!(http("PUT", &format!("{up}&comp=blocklist"), "", list.as_bytes(), &[]).0, 201);
    assert_eq!(
        rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": "k", "sizeBytes": "13", "version": "v"}))["ok"],
        true
    );
    let get = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": "k", "version": "v"}));
    assert_eq!(http("GET", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[]).1, b"one-two-three");
    assert!(!Path::new("escaped").exists() && !dir.path().join("escaped").exists());
}

/// A block list with a block that was not uploaded leaves the upload as it was, and keeps the blocks for a list that
/// is right.
#[test]
fn v2_failed_block_list_leaves_the_upload() {
    let (svc, _st, _dir) = new_service(false);
    let put = |url: &str, data: &[u8]| http("PUT", url, "", data, &[("x-ms-blob-type", "BlockBlob")]).0;
    let finalize = |key: &str, size: usize| {
        rpc(&svc, "FinalizeCacheEntryUpload", json!({"key": key, "sizeBytes": size.to_string(), "version": "v"}))
    };
    let restore = |key: &str| {
        let get = rpc(&svc, "GetCacheEntryDownloadURL", json!({"key": key, "version": "v"}));
        http("GET", get["signedDownloadUrl"].as_str().unwrap(), "", b"", &[]).1
    };

    // a complete upload is not truncated by a list that fails
    let up = rpc(&svc, "CreateCacheEntry", json!({"key": "whole", "version": "v"}))["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(put(&up, b"whole"), 201);
    assert_eq!(put(&format!("{up}&comp=block&blockid=AAA%3D"), b"abc"), 201);
    let bad = b"<BlockList><Latest>AAA=</Latest><Latest>nope</Latest></BlockList>";
    assert_eq!(put(&format!("{up}&comp=blocklist"), bad), 400);
    assert_eq!(finalize("whole", 5)["ok"], true);
    assert_eq!(restore("whole"), b"whole");

    // a part of the archive cannot be committed, and the blocks stay for a list that is right
    let up = rpc(&svc, "CreateCacheEntry", json!({"key": "parts", "version": "v"}))["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(put(&format!("{up}&comp=block&blockid=AAA%3D"), b"abc"), 201);
    assert_eq!(put(&format!("{up}&comp=blocklist"), bad), 400);
    assert_eq!(finalize("parts", 3)["ok"], false, "a part of the archive was committed");
    assert_eq!(put(&format!("{up}&comp=blocklist"), b"<BlockList><Latest>AAA=</Latest></BlockList>"), 201);
    assert_eq!(finalize("parts", 3)["ok"], true);
    assert_eq!(restore("parts"), b"abc");
}

#[test]
fn read_only_service() {
    let (svc, _st, _dir) = new_service(true);
    let c = http(
        "POST",
        &format!("{}/_apis/artifactcache/caches", svc.origin()),
        svc.token(),
        br#"{"key":"k","version":"v","cacheSize":1}"#,
        &[],
    )
    .0;
    assert_eq!(c, 403, "v1 reserve on a read-only cache");
    let got = rpc(&svc, "CreateCacheEntry", json!({"key": "k", "version": "v"}));
    assert_eq!(got["ok"], false, "{got}");
    assert_eq!(
        svc.env().get("ACTIONS_CACHE_MODE").map(String::as_str),
        Some("read"),
        "clients are told the cache is read-only"
    );
}

/// The token of a service cannot change an upload of another service that shares the store and saves to another
/// scope, through the v1 API that finds an upload by its ID.
#[test]
fn v1_upload_of_another_scope() {
    let (main, st, _dir) = new_service(false);
    let feature = Service::new(st.clone(), strings(&["refs/heads/feature", "refs/heads/main"])).unwrap();
    let p = st.reserve("refs/heads/main", "k", "v").unwrap();
    fs::write(&p.path, "main").unwrap();
    let url = format!("{}/_apis/artifactcache/caches/{}", feature.origin(), p.id);
    let hdr = [("Content-Type", "application/octet-stream"), ("Content-Range", "bytes 0-3/*")];
    let (c, b, _) = http("PATCH", &url, feature.token(), b"evil", &hdr);
    assert_eq!(c, 404, "PATCH of another scope's upload: {}", String::from_utf8_lossy(&b));
    assert_eq!(http("POST", &url, feature.token(), br#"{"size":4}"#, &[]).0, 404, "commit of another scope's upload");
    assert_eq!(fs::read(&p.path).unwrap(), b"main");
    assert!(st.pending(p.id).is_some(), "the upload is still pending");
    // its own service still can
    let url = format!("{}/_apis/artifactcache/caches/{}", main.origin(), p.id);
    assert_eq!(http("PATCH", &url, main.token(), b"main", &hdr).0, 204);
    assert_eq!(http("POST", &url, main.token(), br#"{"size":4}"#, &[]).0, 204);
}

/// Sends a request whose body ends before its Content-Length (more than the 1 KiB that tiny_http reads at once) and
/// returns the status of the answer.
fn truncated_request(method: &str, url: &str, token: &str, hdr: &[(&str, &str)]) -> u16 {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, target) = rest.split_at(rest.find('/').unwrap());
    let mut conn = TcpStream::connect(host).unwrap();
    let mut req =
        format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: 4096\r\n");
    if !token.is_empty() {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    for (k, v) in hdr {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    conn.write_all(req.as_bytes()).unwrap();
    conn.write_all(&[b'x'; 2000]).unwrap();
    conn.shutdown(std::net::Shutdown::Write).unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).unwrap();
    let head = String::from_utf8_lossy(&raw);
    head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("no HTTP answer: {head:?}"))
}

/// A blob, a block or a chunk whose body ends before its Content-Length is an error, as in net/http, not a success
/// with the part that arrived.
#[test]
fn truncated_bodies_fail() {
    let (svc, st, _dir) = new_service(false);
    let up = rpc(&svc, "CreateCacheEntry", json!({"key": "blob", "version": "v"}))["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(truncated_request("PUT", &up, "", &[("x-ms-blob-type", "BlockBlob")]), 500, "Put Blob");
    assert_eq!(truncated_request("PUT", &format!("{up}&comp=block&blockid=AAA%3D"), "", &[]), 500, "Put Block");

    let base = format!("{}/_apis/artifactcache/", svc.origin());
    let (code, b, _) =
        http("POST", &format!("{base}caches"), svc.token(), br#"{"key":"v1","version":"v","cacheSize":4096}"#, &[]);
    assert_eq!(code, 201, "reserve: {}", String::from_utf8_lossy(&b));
    let id = serde_json::from_slice::<Json>(&b).unwrap()["cacheId"].as_i64().unwrap();
    let hdr = [("Content-Type", "application/octet-stream"), ("Content-Range", "bytes 0-4095/*")];
    assert_eq!(truncated_request("PATCH", &format!("{base}caches/{id}"), svc.token(), &hdr), 500, "v1 chunk");
    let (c, b, _) = http("POST", &format!("{base}caches/{id}"), svc.token(), br#"{"size":2000}"#, &[]);
    assert_eq!(c, 400, "a commit of the part of a chunk: {}", String::from_utf8_lossy(&b));
    assert!(st.pending(id).is_some());
}

/// The directories of the store are 0755 whatever the umask lets through, as v2 makes them, so that other users
/// cannot replace the index or an archive.
#[cfg(unix)]
#[test]
fn store_directories_are_not_writable_by_others() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let root = dir.path().join("a").join("store");
    // SAFETY: umask(2) cannot fail; the mask is put back at once (another test that creates a file meanwhile only
    // gets a broader mode)
    let old = unsafe { libc::umask(0) };
    let st = Store::open(&root);
    unsafe { libc::umask(old) };
    st.unwrap();
    for d in [dir.path().join("a"), root.clone(), root.join("entries"), root.join("pending")] {
        let mode = fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "{}", d.display());
    }
}

#[test]
fn log_and_close() {
    let (mut svc, _st, _dir) = new_service(false);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    svc.set_log(Some(Arc::new(move |l: &str| sink.lock().unwrap().push(l.to_string()))));
    http("GET", &format!("{}/nope", svc.origin()), "", b"", &[]);
    assert_eq!(*lines.lock().unwrap(), vec!["cache service: GET /nope".to_string()]);
    let origin = svc.origin().to_string();
    svc.close();
    assert!(TcpStream::connect(origin.trim_start_matches("http://")).is_err(), "the service still listens");
}

// ---- real_test.go

/// The tree of a directory: the names and hashes of its files.
fn tree(dir: &Path) -> String {
    use sha2::Digest;
    let mut names: Vec<_> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name()).collect();
    names.sort();
    let mut out = String::new();
    for n in names {
        let h = sha2::Sha256::digest(fs::read(dir.join(&n)).unwrap());
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        out.push_str(&format!("{}:{};", n.to_string_lossy(), &hex[..16]));
    }
    out
}

/// TestRealActionsCache: the service against the real @actions/cache library. It needs Node.js and the library, so it
/// only runs when JACTIONLINT_ACTIONS_CACHE_DIRS lists installs of it (a directory with node_modules/@actions/cache
/// each), separated by the path list separator of the OS:
///
/// ```text
/// mkdir v3 v6 && (cd v3 && npm i --ignore-scripts @actions/cache@3.3.0) && (cd v6 && npm i --ignore-scripts @actions/cache@6.3.0)
/// JACTIONLINT_ACTIONS_CACHE_DIRS=$PWD/v3:$PWD/v6 JACTIONLINT_BIG=1 cargo test -p jactionlint-runner real_actions_cache
/// ```
///
/// v3 uses the REST protocol; 4 and later use Twirp and the Azure blob SDK. JACTIONLINT_BIG=1 adds a 140 MiB
/// archive, which is above the 128 MiB limit of a single Put Blob and so goes through Put Block and Put Block List.
#[test]
fn real_actions_cache() {
    let Some(dirs) = std::env::var_os("JACTIONLINT_ACTIONS_CACHE_DIRS") else {
        eprintln!("skipped: JACTIONLINT_ACTIONS_CACHE_DIRS is not set");
        return;
    };
    let client = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../internal/runner/cache/testdata/client.mjs");
    for dir in std::env::split_paths(&dirs) {
        for big in [false, true] {
            if big && std::env::var_os("JACTIONLINT_BIG").is_none() {
                continue;
            }
            let name = format!("{}/big={big}", dir.file_name().unwrap().to_string_lossy());
            let (svc, _st, _sdir) = new_service(false);
            let work = TempDir::new();
            let data = work.path().join("data");
            fs::create_dir_all(&data).unwrap();
            let write = |name: &str, n: usize| {
                let mut b = vec![0u8; n];
                for chunk in b.chunks_mut(1 << 16) {
                    getrandom::fill(chunk).unwrap();
                }
                fs::write(data.join(name), b).unwrap();
            };
            write("small.bin", 300000);
            if big {
                write("big.bin", 140 << 20);
            }
            let before = tree(&data);
            fs::create_dir_all(work.path().join("tmp")).unwrap();
            let mut env: Vec<(String, String)> = vec![
                ("RUNNER_TEMP".into(), work.path().join("tmp").to_string_lossy().into_owned()),
                ("GITHUB_WORKSPACE".into(), work.path().to_string_lossy().into_owned()),
                ("GITHUB_REF".into(), "refs/heads/main".into()),
                ("GITHUB_SERVER_URL".into(), "https://github.com".into()),
                ("RUNNER_OS".into(), "Linux".into()),
            ];
            env.extend(svc.env());
            if dir.file_name().unwrap().to_string_lossy().contains("v3") {
                // libraries up to 3.x only know REST
                env.push(("ACTIONS_CACHE_SERVICE_V2".into(), String::new()));
            }
            let run = |args: &[&str]| -> String {
                let out = std::process::Command::new("node")
                    .arg(&client)
                    .arg(&dir)
                    .args(args)
                    .envs(env.iter().map(|(k, v)| (k, v)))
                    .output()
                    .unwrap_or_else(|e| panic!("{name}: node: {e}"));
                let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                assert!(out.status.success(), "{name}: node {args:?}: {}\n{text}", out.status);
                text
            };
            let d = data.to_string_lossy().into_owned();
            let out = run(&["save", &d, "key-1"]);
            assert!(out.contains("RESULT save") && !out.contains("RESULT save -1"), "{name}: save: {out}");
            fs::remove_dir_all(&data).unwrap();
            let out = run(&["restore", &d, "key-2", "key-"]);
            assert!(out.contains("RESULT restore \"key-1\""), "{name}: restore by prefix: {out}");
            assert_eq!(tree(&data), before, "{name}: the restored files differ");
            let out = run(&["restore", &d, "unknown"]);
            assert!(out.contains("RESULT restore undefined"), "{name}: a miss: {out}");
            let out = run(&["save", &d, "key-1"]);
            assert!(out.contains("RESULT save -1"), "{name}: a saved key must not be saved again: {out}");
            eprintln!("{name}: ok");
        }
    }
}
