//! `TestRemoteActionPinningAndTrust` of internal/runner/actions_test.go: actions of another repository, served by a
//! fake GitHub on a loopback port, run when pinned to a commit SHA, come from the cache the second time, and are
//! refused when unpinned unless --trust-actions.
//!
//! The downloads are pointed at the fake server with `fetch::set_bases`, which only reaches this process, so the
//! workflow runs here and not in the jactionlint binary; the steps go through the sandbox, which starts this binary
//! again as its helper, so the test has its own harness, as tests/containers does: `main` calls `maybe_helper`
//! first. As in v2, it skips on Windows and where the sandbox cannot run steps.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jactionlint_runner::archive::{GzWriter, Header, TYPE_DIR, TYPE_REG, TYPE_SYMLINK, TarWriter};
use jactionlint_runner::{cli, fetch, sandbox};

/// `makeTarGz`: a tarball with one top-level directory; the file named `link` is a link out of the tree.
fn make_tar_gz(top: &str, files: &[(&str, &str)]) -> Vec<u8> {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let hdr = |typeflag, name: String, size: usize, linkname: &str, mode| Header {
        typeflag,
        name,
        linkname: linkname.to_string(),
        size: size as i64,
        mode,
        ..Header::default()
    };
    tw.write_header(&hdr(TYPE_DIR, format!("{top}/"), 0, "", 0o755)).unwrap();
    for (name, body) in files {
        if *name == "link" {
            tw.write_header(&hdr(TYPE_SYMLINK, format!("{top}/link"), 0, "../../etc/passwd", 0)).unwrap();
            continue;
        }
        tw.write_header(&hdr(TYPE_REG, format!("{top}/{name}"), body.len(), "", 0o644)).unwrap();
        tw.write_all(body.as_bytes()).unwrap();
    }
    tw.finish().unwrap().finish().unwrap()
}

/// The fake GitHub: the API and codeload on one port, counting the requests by path. The downloads go back to GitHub
/// when it is dropped.
struct FakeGitHub {
    server: Arc<tiny_http::Server>,
    hits: Arc<Mutex<BTreeMap<String, usize>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeGitHub {
    fn new(routes: BTreeMap<String, Vec<u8>>) -> FakeGitHub {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let hits = Arc::new(Mutex::new(BTreeMap::new()));
        let (srv, seen) = (server.clone(), hits.clone());
        let thread = std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                let path = req.url().split('?').next().unwrap_or_default().to_string();
                *seen.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                let (code, data) = match routes.get(&path) {
                    Some(d) => (200, d.clone()),
                    None => (404, b"404 page not found\n".to_vec()),
                };
                let _ = req.respond(tiny_http::Response::from_data(data).with_status_code(code));
            }
        });
        fetch::set_bases(Some((url.clone(), url)));
        FakeGitHub { server, hits, thread: Some(thread) }
    }

    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

impl Drop for FakeGitHub {
    fn drop(&mut self) {
        fetch::set_bases(None);
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `actionRepo` without files: a repository under the home directory (not /tmp, which the sandbox lets steps write),
/// removed when dropped, with the state directory of jactionlint next to it.
struct HomeRepo {
    base: PathBuf,
    dir: PathBuf,
}

impl Drop for HomeRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl HomeRepo {
    fn new(workflow: &str) -> Option<HomeRepo> {
        let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
        let base = Path::new(&home).join(format!(".jactionlint-test-remote-{}", std::process::id()));
        let dir = base.join("repo");
        std::fs::create_dir_all(dir.join(".github/workflows")).ok()?;
        let r = HomeRepo { base, dir };
        std::fs::create_dir(r.dir.join(".git")).unwrap();
        r.set_workflow(workflow);
        std::fs::write(r.dir.join("tracked.txt"), "original\n").unwrap();
        Some(r)
    }

    fn set_workflow(&self, wf: &str) {
        std::fs::write(self.dir.join(".github/workflows/w.yml"), wf).unwrap();
    }

    /// `mustRun`: runs `jactionlint run -C <dir> w --no-lint <args>` and returns stdout and stderr.
    fn must_run(&self, want_code: i32, args: &[&str]) -> String {
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let err = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut all = vec!["-C".to_string(), self.dir.to_string_lossy().into_owned(), "w".into(), "--no-lint".into()];
        all.extend(args.iter().map(|s| s.to_string()));
        let lint = |_: &str, _: &str, _: &mut dyn Write| true;
        let code = cli::main(&all, out.clone(), err.clone(), &lint);
        let s = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap()).into_owned();
        let (stdout, stderr) = (s(&out), s(&err));
        assert_eq!(code, want_code, "stdout:\n{stdout}\nstderr:\n{stderr}");
        format!("{stdout}{stderr}")
    }
}

fn remote_action_pinning_and_trust(r: &HomeRepo) {
    // a repository served over HTTP: owner/repo at one commit
    let sha = "a".repeat(40);
    let tarball = make_tar_gz(
        &format!("owner-repo-{}", &sha[..7]),
        &[
            (
                "action.yml",
                "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: echo remote action ran, input=${{ inputs.x }}\ninputs:\n  x:\n    default: dflt\n",
            ),
            (
                "sub/action.yml",
                "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: echo subpath action ran\n",
            ),
            (
                ".github/workflows/parent.yml",
                "on: workflow_call\njobs:\n  inner:\n    uses: ./.github/workflows/child.yml\n",
            ),
            (
                ".github/workflows/child.yml",
                "on: workflow_call\njobs:\n  c:\n    runs-on: self-hosted\n    steps:\n      - run: echo remote child ran\n",
            ),
            ("link", ""),
        ],
    );
    let tar_path = format!("/owner/repo/tar.gz/{sha}");
    let srv = FakeGitHub::new(BTreeMap::from([
        ("/repos/owner/repo/commits/v1".to_string(), sha.clone().into_bytes()),
        (tar_path.clone(), tarball),
    ]));

    r.set_workflow(&format!(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - uses: owner/repo@{sha}\n        with:\n          x: given\n      - uses: owner/repo/sub@{sha}\n"
    ));
    let out = r.must_run(0, &[]);
    assert!(
        out.contains("remote action ran, input=given")
            && out.contains("subpath action ran")
            && out.contains("downloaded owner/repo@aaaaaaaaaaaa"),
        "remote action did not run:\n{out}"
    );
    assert_eq!(srv.hits(&tar_path), 1, "the second use should come from the cache");
    // the second run uses the cache and does not download
    r.must_run(0, &[]);
    assert_eq!(srv.hits(&tar_path), 1, "a second run downloaded again");

    // a `./` call of a workflow of another repository is a file of that commit, not of the checkout
    std::fs::write(
        r.dir.join(".github/workflows/child.yml"),
        "on: workflow_call\njobs:\n  c:\n    runs-on: self-hosted\n    steps:\n      - run: echo local child ran\n",
    )
    .unwrap();
    r.set_workflow(&format!("on: push\njobs:\n  j:\n    uses: owner/repo/.github/workflows/parent.yml@{sha}\n"));
    let out = r.must_run(0, &[]);
    assert!(
        out.contains("remote child ran") && !out.contains("local child ran"),
        "the nested call did not run the file of the pinned commit:\n{out}"
    );
    std::fs::remove_file(r.dir.join(".github/workflows/child.yml")).unwrap();

    // a subpath cannot leave the pinned commit for another one in the cache
    let pinned = find_dir(&r.base.join("state"), &sha).expect("the pinned commit is not in the cache");
    let other = "b".repeat(40);
    let other_dir = pinned.parent().unwrap().join(&other);
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(
        other_dir.join("action.yml"),
        "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: echo other commit ran\n",
    )
    .unwrap();
    for sub in [format!("../{other}"), format!("sub/../../{other}")] {
        r.set_workflow(&format!(
            "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - uses: owner/repo/{sub}@{sha}\n"
        ));
        let out = r.must_run(1, &[]);
        assert!(
            out.contains("points outside the repository") && !out.contains("other commit ran"),
            "{sub}: the subpath left the pinned commit:\n{out}"
        );
    }

    // an unpinned ref is refused unless --trust-actions
    r.set_workflow("on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - uses: owner/repo@v1\n");
    let out = r.must_run(1, &[]);
    assert!(
        out.contains("is not pinned to a commit SHA") && out.contains("--trust-actions"),
        "unpinned action was not refused:\n{out}"
    );
    assert!(!out.contains("remote action ran"), "an unpinned action ran:\n{out}");
    let out = r.must_run(0, &["--trust-actions"]);
    assert!(
        out.contains(&format!("owner/repo@v1 is {sha}")) && out.contains("remote action ran"),
        "--trust-actions:\n{out}"
    );
}

/// The directory named `name` under `root`.
fn find_dir(root: &Path, name: &str) -> Option<std::path::PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let p = e.path();
        if !e.file_type().ok()?.is_dir() {
            continue;
        }
        if e.file_name() == name {
            return Some(p);
        }
        if let Some(found) = find_dir(&p, name) {
            return Some(found);
        }
    }
    None
}

fn main() {
    sandbox::maybe_helper();
    if cfg!(windows) {
        println!("\nrunning 0 tests: steps do not run on Windows\n");
        return;
    }
    let name = "remote_action_pinning_and_trust";
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
        println!("\nrunning 0 tests\n");
        return;
    }
    println!("\nrunning 1 test");
    if let Err(e) = sandbox::available(sandbox::Net::Open) {
        println!("test {name} ... skipped: {e}\n");
        return;
    }
    let Some(r) = HomeRepo::new("on: push\njobs: {}\n") else {
        println!("test {name} ... skipped: cannot create a directory under the home directory\n");
        return;
    };
    // SAFETY: no other thread runs yet; the variables are those of the runner, which v2's test empties too
    unsafe {
        std::env::set_var("JACTIONLINT_CACHE_DIR", r.base.join("state"));
        for k in ["JACTIONLINT_GITHUB_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"] {
            std::env::set_var(k, "");
        }
    }
    remote_action_pinning_and_trust(&r);
    println!("test {name} ... ok\n");
}
