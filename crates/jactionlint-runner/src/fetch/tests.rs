//! The tests of fetch.go in actions_test.go (`TestExtractRefusesEscapes`, the download part of
//! `TestRemoteActionPinningAndTrust`), and of the redirect rule.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

use super::*;
use crate::archive::{GzWriter, Header, TarWriter};

/// A directory that is removed at the end of the test.
pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new() -> TempDir {
        let p = std::env::temp_dir().join(format!("jactionlint-test-{}-{}", random_suffix(), random_suffix()));
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A request that a [`TestServer`] saw.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub(crate) path: String,
    pub(crate) headers: HashMap<String, String>,
}

/// An answer: status, headers, body.
pub(crate) type Answer = (u16, Vec<(String, String)>, Vec<u8>);

/// An HTTP server on a loopback port (httptest.Server).
pub(crate) struct TestServer {
    pub(crate) url: String,
    server: Arc<tiny_http::Server>,
    pub(crate) seen: Arc<Mutex<Vec<Seen>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    pub(crate) fn new(f: impl Fn(&Seen) -> Answer + Send + 'static) -> TestServer {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (s, log) = (server.clone(), seen.clone());
        let thread = std::thread::spawn(move || {
            for mut req in s.incoming_requests() {
                let s = Seen {
                    path: req.url().to_string(),
                    headers: req
                        .headers()
                        .iter()
                        .map(|h| (h.field.as_str().as_str().to_lowercase(), h.value.as_str().to_string()))
                        .collect(),
                };
                let mut body = Vec::new();
                let _ = req.as_reader().read_to_end(&mut body);
                log.lock().unwrap().push(s.clone());
                let (code, headers, data) = f(&s);
                let mut resp = tiny_http::Response::from_data(data).with_status_code(code);
                for (k, v) in headers {
                    resp.add_header(tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap());
                }
                let _ = req.respond(resp);
            }
        });
        TestServer { url, server, seen, thread: Some(thread) }
    }

    pub(crate) fn hits(&self, path: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|s| s.path == path).count()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The tests that change the bases of the downloads run one at a time.
fn bases_lock() -> MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

struct Bases(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Bases {
    fn set(url: &str) -> Bases {
        let g = bases_lock();
        set_bases(Some((url.to_string(), url.to_string())));
        Bases(g)
    }
}

impl Drop for Bases {
    fn drop(&mut self) {
        set_bases(None);
    }
}

/// `makeTarGz`: a tarball with one top-level directory, and a `link` that leaves it.
pub(crate) fn make_tar_gz(top: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let hdr = |typeflag, name: String, size: usize, linkname: &str| Header {
        typeflag,
        name,
        linkname: linkname.to_string(),
        size: size as i64,
        mode: 0o644,
        ..Header::default()
    };
    tw.write_header(&hdr(archive::TYPE_DIR, format!("{top}/"), 0, "")).unwrap();
    for (name, body) in files {
        if *name == "link" {
            tw.write_header(&hdr(archive::TYPE_SYMLINK, format!("{top}/link"), 0, "../../etc/passwd")).unwrap();
            continue;
        }
        tw.write_header(&hdr(archive::TYPE_REG, format!("{top}/{name}"), body.len(), "")).unwrap();
        tw.write_all(body.as_bytes()).unwrap();
    }
    tw.finish().unwrap().finish().unwrap()
}

#[test]
fn shas() {
    assert!(is_sha(&"a".repeat(40)));
    assert!(is_sha("0123456789abcdef0123456789abcdef01234567"));
    assert!(!is_sha(&"A".repeat(40)));
    assert!(!is_sha(&"a".repeat(39)));
    assert!(!is_sha(&"g".repeat(40)));
}

#[test]
fn in_dir_and_links() {
    for (root, p, want) in [
        ("/a/b", "/a/b", true),
        ("/a/b", "/a/b/c", true),
        ("/a/b", "/a/b/../c", false),
        ("/a/b", "/a/bc", false),
        ("/a/b", "/a", false),
        ("/a/b", "b", false),
        ("a", "a/../../b", false),
        ("a", "a/./x", true),
        (".", "x", true),
        (".", "../x", false),
    ] {
        assert_eq!(in_dir(root, p), want, "in_dir({root:?}, {p:?})");
    }
    assert!(is_abs_link("/etc/passwd"));
    assert!(is_abs_link("\\windows"));
    assert!(!is_abs_link("a/b"));
    assert!(!is_abs_link("../a"));
}

/// The part of `TestRemoteActionPinningAndTrust` that is in fetch.go: a ref resolved, a tarball downloaded once and
/// then taken from the cache, a link out of the repository dropped.
#[test]
fn remote_action_download() {
    let sha = "a".repeat(40);
    let tarball = make_tar_gz(
        &format!("owner-repo-{}", &sha[..7]),
        &[
            ("action.yml", "runs:\n  using: composite\n"),
            ("sub/action.yml", "runs:\n  using: composite\n"),
            ("run.sh", "#!/bin/sh\n"),
            ("link", ""),
        ],
    );
    let (sha2, tb) = (sha.clone(), tarball.clone());
    let srv = TestServer::new(move |r| match r.path.to_lowercase().as_str() {
        "/repos/owner/repo/commits/v1" => (200, vec![], sha2.clone().into_bytes()),
        "/repos/owner/repo/commits/odd" => (200, vec![], b"not a sha".to_vec()),
        p if p == format!("/owner/repo/tar.gz/{sha2}") => (200, vec![], tb.clone()),
        _ => (404, vec![], b"404 page not found\n".to_vec()),
    });
    let _b = Bases::set(&srv.url);
    let ctx = Context::background();

    assert_eq!(resolve_ref_with(&ctx, "owner", "repo", "v1", "").unwrap(), sha);
    assert_eq!(resolve_ref_with(&ctx, "owner", "repo", &sha, "").unwrap(), sha, "a SHA is not resolved");
    let seen = srv.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].headers.get("accept").map(String::as_str), Some("application/vnd.github.sha"));
    assert_eq!(seen[0].headers.get("user-agent").map(String::as_str), Some("jactionlint"));
    assert!(!seen[0].headers.contains_key("authorization"));
    assert_eq!(
        resolve_ref_with(&ctx, "owner", "repo", "nope", "").unwrap_err(),
        "cannot resolve owner/repo@nope: GitHub answered 404 Not Found"
    );
    assert_eq!(
        resolve_ref_with(&ctx, "owner", "repo", "odd", "").unwrap_err(),
        "cannot resolve owner/repo@odd: unexpected answer"
    );

    let state = TempDir::new();
    let (dir, cached) = fetch_repo_with(&ctx, &state.0, "Owner", "Repo", &sha, "").unwrap();
    assert!(!cached);
    assert_eq!(dir, state.0.join("actions/owner/repo").join(&sha));
    assert_eq!(fs::read_to_string(dir.join("sub/action.yml")).unwrap(), "runs:\n  using: composite\n");
    assert!(dir.join(".jactionlint-complete").is_file());
    assert!(fs::symlink_metadata(dir.join("link")).is_err(), "a link out of the repository was kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join("action.yml")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0);
    }
    let (again, cached) = fetch_repo_with(&ctx, &state.0, "owner", "repo", &sha, "").unwrap();
    assert!(cached && again == dir);
    assert_eq!(srv.hits(&format!("/Owner/Repo/tar.gz/{sha}")), 1);
    assert_eq!(srv.hits(&format!("/owner/repo/tar.gz/{sha}")), 0, "the second use should come from the cache");
    // no temporary directory is left
    let left: Vec<_> = fs::read_dir(state.0.join("actions/owner/repo")).unwrap().collect();
    assert_eq!(left.len(), 1);

    let other = "b".repeat(40);
    let err = fetch_repo_with(&ctx, &state.0, "owner", "repo", &other, "").unwrap_err();
    assert_eq!(
        err,
        format!("cannot download owner/repo@{other}: 404 Not Found (is it private? set GITHUB_TOKEN for jactionlint)")
    );
    assert_eq!(fetch_repo_with(&ctx, &state.0, "owner", "repo", "v1", "").unwrap_err(), r#""v1" is not a commit SHA"#);
    for (o, r) in [("a/b", "c"), ("", "c"), ("o", ".."), ("o", "a\\b")] {
        assert_eq!(fetch_repo_with(&ctx, &state.0, o, r, &sha, "").unwrap_err(), format!("invalid repository {o}/{r}"));
    }
    // a cancelled context ends the download
    let done = Context::background();
    done.cancel();
    let err = fetch_repo_with(&done, &state.0, "owner", "repo", &other, "").unwrap_err();
    assert!(err.ends_with("context canceled"), "{err}");
}

/// With a token, the tarball comes from the API, which redirects to storage: the token is not sent there.
#[test]
fn token_is_dropped_on_redirect() {
    let sha = "c".repeat(40);
    let tarball = make_tar_gz("top", &[("action.yml", "x")]);
    let sha2 = sha.clone();
    let srv = TestServer::new(move |r| {
        if r.path == format!("/repos/owner/repo/tarball/{sha2}") {
            return (302, vec![("Location".into(), "/storage/blob".into())], vec![]);
        }
        if r.path == "/storage/blob" {
            return (200, vec![], tarball.clone());
        }
        if let Some(n) = r.path.strip_prefix("/loop/") {
            let n: u32 = n.parse().unwrap();
            return (302, vec![("Location".into(), format!("/loop/{}", n + 1))], vec![]);
        }
        (404, vec![], vec![])
    });
    let _b = Bases::set(&srv.url);
    let state = TempDir::new();
    let ctx = Context::background();
    let (dir, _) = fetch_repo_with(&ctx, &state.0, "owner", "repo", &sha, "secret").unwrap();
    assert_eq!(fs::read_to_string(dir.join("action.yml")).unwrap(), "x");
    let seen = srv.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].headers.get("authorization").map(String::as_str), Some("Bearer secret"));
    assert!(!seen[1].headers.contains_key("authorization"), "the token followed the redirect");

    let err = get_following(&ctx, &format!("{}/loop/0", srv.url), "t").unwrap_err();
    assert_eq!(err, format!("Get \"{}/loop/6\": too many redirects", srv.url));
    assert_eq!(srv.hits("/loop/5"), 1);
    assert_eq!(srv.hits("/loop/6"), 0);
}

fn tar_gz_of(headers: &[(Header, &[u8])]) -> Vec<u8> {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    for (h, data) in headers {
        tw.write_header(h).unwrap();
        tw.write_all(data).unwrap();
    }
    tw.finish().unwrap().finish().unwrap()
}

/// `TestExtractRefusesEscapes`.
#[test]
fn extract_refuses_escapes() {
    let h = |typeflag, name: &str, linkname: &str, size| Header {
        typeflag,
        name: name.into(),
        linkname: linkname.into(),
        size,
        mode: 0o644,
        ..Header::default()
    };
    for (what, hdr) in [
        ("dotdot", h(archive::TYPE_REG, "top/../../evil", "", 1)),
        ("absolute", h(archive::TYPE_REG, "/etc/evil", "", 1)),
        ("hardlink", h(archive::TYPE_LINK, "top/h", "/etc/passwd", 0)),
        ("device", h(archive::TYPE_CHAR, "top/dev", "", 0)),
    ] {
        let data: &[u8] = if hdr.size > 0 { b"x" } else { b"" };
        let z = tar_gz_of(&[(hdr, data)]);
        let parent = TempDir::new();
        let dst = parent.0.join("dst");
        fs::create_dir(&dst).unwrap();
        let err = extract_tar_gz(&z[..], &dst);
        assert!(err.is_err(), "{what}: want an error");
        assert!(fs::symlink_metadata(parent.0.join("evil")).is_err(), "{what}: a file escaped");
    }
    let err = extract_tar_gz(&tar_gz_of(&[(h(archive::TYPE_REG, "top/../../evil", "", 1), b"x")])[..], Path::new("."))
        .unwrap_err();
    assert_eq!(err, r#"unsafe path "top/../../evil""#);
    let err =
        extract_tar_gz(&tar_gz_of(&[(h(archive::TYPE_CHAR, "top/dev", "", 0), b"")])[..], Path::new(".")).unwrap_err();
    assert_eq!(err, r#""top/dev" is a kind of file that an action repository must not contain"#);
    assert_eq!(extract_tar_gz(&b""[..], Path::new(".")).unwrap_err(), "EOF");

    // a link out of the tree is dropped, one inside is kept
    let z = tar_gz_of(&[
        (h(archive::TYPE_REG, "top/a.txt", "", 1), b"a"),
        (h(archive::TYPE_SYMLINK, "top/in", "a.txt", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/out", "../../../etc/passwd", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/abs", "/etc/passwd", 0), b""),
    ]);
    let dst = TempDir::new();
    extract_tar_gz(&z[..], &dst.0).unwrap();
    assert!(fs::symlink_metadata(dst.0.join("in")).is_ok(), "the inner link was dropped");
    for n in ["out", "abs"] {
        assert!(fs::symlink_metadata(dst.0.join(n)).is_err(), "the link {n} was kept");
    }
}

/// A link whose text stays inside the tree but that goes through another link can lead out of it on disk: such a
/// link is dropped, and nothing is created through it. A link through another one that stays inside is kept.
#[cfg(unix)]
#[test]
fn extract_drops_links_that_escape_through_links() {
    let h = |typeflag, name: &str, linkname: &str, size| Header {
        typeflag,
        name: name.into(),
        linkname: linkname.into(),
        size,
        mode: 0o644,
        ..Header::default()
    };
    let z = tar_gz_of(&[
        (h(archive::TYPE_REG, "top/a.txt", "", 1), b"a"),
        (h(archive::TYPE_DIR, "top/x/", "", 0), b""),
        // x/up is the top of the tree, so x/up/.. is the directory above it
        (h(archive::TYPE_SYMLINK, "top/x/up", "..", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/esc", "x/up/..", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/esc/evil", "a.txt", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/later", "esc2/..", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/esc2", "x/up", 0), b""),
        (h(archive::TYPE_SYMLINK, "top/in", "x/up/a.txt", 0), b""),
    ]);
    let parent = TempDir::new();
    let dst = parent.0.join("dst");
    fs::create_dir(&dst).unwrap();
    extract_tar_gz(&z[..], &dst).unwrap();
    assert!(fs::symlink_metadata(parent.0.join("evil")).is_err(), "a link was created out of the tree");
    for n in ["esc", "esc/evil", "later"] {
        assert!(fs::symlink_metadata(dst.join(n)).is_err(), "the link {n} was kept");
    }
    for n in ["x/up", "esc2"] {
        assert!(fs::symlink_metadata(dst.join(n)).is_ok_and(|m| m.file_type().is_symlink()), "{n} was dropped");
    }
    assert_eq!(fs::read_to_string(dst.join("in")).unwrap(), "a");
}

/// The marker of a finished download is a file of its own: a downloaded repository that has an entry of that name,
/// a link to a file of another cached commit say, does not make the runner write through it.
#[cfg(unix)]
#[test]
fn download_marker_is_not_written_through_a_link() {
    let (sha, other) = ("a".repeat(40), "b".repeat(40));
    let h = |typeflag, name: String, linkname: String, size| Header {
        typeflag,
        name,
        linkname,
        size,
        mode: 0o644,
        ..Header::default()
    };
    let top = "owner-repo-aaaaaaa";
    let tarball = tar_gz_of(&[
        (h(archive::TYPE_REG, format!("{top}/action.yml"), String::new(), 1), b"x"),
        (h(archive::TYPE_DIR, format!("{top}/x/"), String::new(), 0), b""),
        (h(archive::TYPE_SYMLINK, format!("{top}/x/up"), "..".into(), 0), b""),
        (
            h(archive::TYPE_SYMLINK, format!("{top}/.jactionlint-complete"), format!("x/up/../{other}/action.yml"), 0),
            b"",
        ),
    ]);
    let (sha2, tb) = (sha.clone(), tarball.clone());
    let srv = TestServer::new(move |r| match r.path.as_str() {
        p if p == format!("/owner/repo/tar.gz/{sha2}") => (200, vec![], tb.clone()),
        _ => (404, vec![], Vec::new()),
    });
    let _b = Bases::set(&srv.url);
    let state = TempDir::new();
    let victim = state.0.join("actions/owner/repo").join(&other);
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("action.yml"), "runs:\n  using: composite\n").unwrap();
    fs::write(victim.join(".jactionlint-complete"), "").unwrap();
    let (dir, _) = fetch_repo_with(&Context::background(), &state.0, "owner", "repo", &sha, "").unwrap();
    assert_eq!(fs::read_to_string(victim.join("action.yml")).unwrap(), "runs:\n  using: composite\n");
    let m = fs::symlink_metadata(dir.join(".jactionlint-complete")).unwrap();
    assert!(m.is_file(), "the marker is not a plain file");

    // a marker that the archive brings as a plain file is replaced, not an error
    let d = TempDir::new();
    fs::write(d.0.join(".jactionlint-complete"), "x").unwrap();
    write_marker(&d.0).unwrap();
    assert_eq!(fs::read_to_string(d.0.join(".jactionlint-complete")).unwrap(), "");
    // and one that is a link inside the download is not written through
    fs::write(d.0.join("action.yml"), "x").unwrap();
    fs::remove_file(d.0.join(".jactionlint-complete")).unwrap();
    std::os::unix::fs::symlink("action.yml", d.0.join(".jactionlint-complete")).unwrap();
    write_marker(&d.0).unwrap();
    assert_eq!(fs::read_to_string(d.0.join("action.yml")).unwrap(), "x");
    assert!(fs::symlink_metadata(d.0.join(".jactionlint-complete")).unwrap().is_file());
}

/// The limits on the number of entries and their size.
#[test]
fn extract_limits() {
    let big = Header {
        typeflag: archive::TYPE_REG,
        name: "top/big".into(),
        size: MAX_ARCHIVE_BYTES as i64 + 1,
        ..Header::default()
    };
    // only the header: the size is checked before the data is read
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    tw.write_header(&big).unwrap();
    let z = tw.into_inner().finish().unwrap();
    let dst = TempDir::new();
    assert_eq!(extract_tar_gz(&z[..], &dst.0).unwrap_err(), "archive too large");
}

/// A download that finishes after another job installed the same commit keeps that install, whose files the other
/// job may be running, and drops its own; an unfinished directory left by an interrupted attempt is replaced.
#[test]
fn publish_keeps_a_finished_install() {
    let state = TempDir::new();
    let root = state.0.join("actions");
    let dir = root.join("owner/repo").join("a".repeat(40));
    let incoming = |body: &str| {
        let t = mkdir_temp(&root.join("owner/repo"), ".incoming-").unwrap();
        fs::write(t.join("action.yml"), body).unwrap();
        fs::write(t.join(".jactionlint-complete"), b"").unwrap();
        t
    };
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("partial"), "left by an interrupted attempt").unwrap();
    let first = incoming("first");
    assert_eq!(publish(&first, &dir, &root), Ok(false));
    assert_eq!(fs::read_to_string(dir.join("action.yml")).unwrap(), "first");
    assert!(!dir.join("partial").exists(), "the unfinished directory was kept");

    let second = RemoveOnDrop(incoming("second"));
    assert_eq!(publish(&second.0, &dir, &root), Ok(true));
    assert_eq!(fs::read_to_string(dir.join("action.yml")).unwrap(), "first", "the finished install was replaced");
    drop(second);
    let left: Vec<_> = fs::read_dir(root.join("owner/repo")).unwrap().collect();
    assert_eq!(left.len(), 1, "{left:?}");
}

/// Like `os.MkdirTemp`, the directory of a download (and so the install it becomes) is only the user's, whatever the
/// umask: an action fetched with a token may be private.
#[cfg(unix)]
#[test]
fn mkdir_temp_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new();
    let t = mkdir_temp(&root.0, ".incoming-").unwrap();
    assert!(t.file_name().unwrap().to_str().unwrap().starts_with(".incoming-"), "{t:?}");
    assert_eq!(fs::metadata(&t).unwrap().permissions().mode() & 0o777, 0o700);
    let dir = root.0.join("owner/repo").join("a".repeat(40));
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    assert_eq!(publish(&t, &dir, &root.0), Ok(false));
    assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
}
