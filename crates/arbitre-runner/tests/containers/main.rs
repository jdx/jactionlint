//! The tests of containers_test.go that run jobs: container jobs, services, --container and Docker actions, against
//! a fake engine (a script that records its arguments, answers the queries of arbitre and runs `exec` on this
//! machine), so they need no Docker. As in v2, they skip where the sandbox cannot run steps.
//!
//! Steps that run on this machine go through the sandbox, which starts this binary again as its helper, and the
//! tests set environment variables for the engine, so this suite has its own small harness, as tests/sandbox_escape
//! does: `main` calls `maybe_helper` first and runs the tests one by one. Arguments that are not flags filter the
//! tests by name.

mod tests;

use std::collections::BTreeMap;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitre_runner::{cli, sandbox};

/// The payload of a skipped test.
struct Skip(String);

fn skip(msg: impl Into<String>) -> ! {
    panic_any(Skip(msg.into()))
}

/// A directory that is removed with its content when dropped (`t.TempDir`).
struct TempDir(PathBuf);

impl TempDir {
    fn new_in(parent: &Path, prefix: &str) -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = parent.join(format!("{prefix}{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn new() -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), "arbitre-ctr-test-")
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The state a test leaves behind: the variables it set (`t.Setenv`) and its directories, undone when dropped.
#[derive(Default)]
struct T {
    saved: Vec<(String, Option<String>)>,
    dirs: Vec<TempDir>,
}

impl T {
    /// `t.Setenv`. The harness runs one test at a time, and no thread of a run is left when a test sets a variable.
    fn setenv(&mut self, k: &str, v: &str) {
        if !self.saved.iter().any(|(s, _)| s == k) {
            self.saved.push((k.to_string(), std::env::var(k).ok()));
        }
        // SAFETY: see above
        unsafe { std::env::set_var(k, v) };
    }

    fn temp_dir(&mut self) -> PathBuf {
        let d = TempDir::new();
        let p = d.path().to_path_buf();
        self.dirs.push(d);
        p
    }
}

impl Drop for T {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..).rev() {
            // SAFETY: as in setenv
            unsafe {
                match v {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

fn write(p: &Path, body: &str, mode: u32) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = mode;
}

/// `runIn`: runs `arbitre run -C dir args...` and returns the exit status, stdout and stderr.
fn run_in(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut all = vec!["-C".to_string(), dir.to_string_lossy().into_owned()];
    all.extend(args.iter().map(|s| s.to_string()));
    let lint = |_: &str, _: &str, _: &mut dyn Write| true;
    let code = cli::main(&all, out.clone(), err.clone(), &lint);
    let s = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap()).into_owned();
    (code, s(&out), s(&err))
}

/// `repoWith`.
fn repo_with(t: &mut T, files: &[(&str, &str)]) -> PathBuf {
    let dir = t.temp_dir();
    std::fs::create_dir(dir.join(".git")).unwrap();
    for (name, src) in files {
        write(&dir.join(".github/workflows").join(name), src, 0o644);
    }
    dir
}

/// `homeRepo`: a repository under the home directory, with its own state directory.
fn home_repo(t: &mut T, workflow: &str) -> PathBuf {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else { skip("no home directory") };
    let base = TempDir::new_in(Path::new(&home), ".arbitre-test-");
    let dir = base.path().join("repo");
    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    std::fs::create_dir(dir.join(".git")).unwrap();
    write(&dir.join(".github/workflows/w.yml"), workflow, 0o644);
    write(&dir.join("tracked.txt"), "original\n", 0o644);
    t.setenv("ARBITRE_CACHE_DIR", &base.path().join("state").to_string_lossy());
    t.dirs.push(base);
    dir
}

/// `actionRepo`.
fn action_repo(t: &mut T, workflow: &str, files: &[(&str, &str)]) -> PathBuf {
    if let Err(err) = sandbox::available(sandbox::Net::Open) {
        skip(err);
    }
    let dir = home_repo(t, workflow);
    for (name, body) in files {
        let mode = if name.ends_with(".sh") { 0o755 } else { 0o644 };
        write(&dir.join(name), body, mode);
    }
    dir
}

/// `mustRun`: runs workflow w without the linter and returns stdout and stderr.
fn must_run(dir: &Path, want: i32, args: &[&str]) -> String {
    let mut all = vec!["w", "--no-lint"];
    all.extend(args);
    let (code, out, err) = run_in(dir, &all);
    assert_eq!(code, want, "exit {code}, want {want}\nstdout:\n{out}\nstderr:\n{err}");
    out + &err
}

/// `fakeDocker`.
const FAKE_DOCKER: &str = r#"#!/bin/sh
log="$FAKE_DOCKER_LOG"
host_path=$PATH
echo "$*" >> "$log"
# what the dynamic loader of this machine would load into the client
if [ -n "${LD_PRELOAD+x}" ]; then printf 'CLIENT LD_PRELOAD=%s\n' "$LD_PRELOAD" >> "$log"; fi
cmd=$1; shift
case "$cmd" in
  version) echo 29.0.0 ;;
  build) echo sha256:abc ;;
  image)
    if [ "$1" = inspect ]; then
      case "$*" in
        *Architecture*) echo "$FAKE_IMAGE_PLATFORM" ;;
        *) echo '["PATH=/usr/local/bin:/usr/bin:/bin","LANG=C.UTF-8"]' ;;
      esac
    fi ;;
  inspect)
    fmt=""; while [ $# -gt 0 ]; do case "$1" in --format) fmt="$2"; shift 2 ;; *) shift ;; esac; done
    case "$fmt" in
      *Ports*) echo '{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"49153"}],"6379/tcp":[{"HostIp":"127.0.0.1","HostPort":"49154"}]}' ;;
      *"if .State.Health"*) echo yes ;;
      *Health.Status*) echo "${FAKE_HEALTH:-healthy}" ;;
    esac ;;
  run|create)
    # FAKE_CHOWN_HANG: the chown of the image hangs
    case "$*" in *"--entrypoint chown"*) if [ -n "$FAKE_CHOWN_HANG" ]; then exec sleep 30; fi ;; esac
    for a in "$@"; do
      case "$prev" in --env-file) echo "ENVFILE: $(cat "$a")" >> "$log"; cat "$a" >> "$log.cenv" ;; esac
      # the sudo shim the job mounts: a command of the container finds it, never the sudo of this machine
      # (made here, where PATH is the one of this machine, not the one of the image)
      case "$a" in *:/usr/local/bin/sudo:ro) mkdir -p "$log.bin"; ln -sf "${a%:/usr/local/bin/sudo:ro}" "$log.bin/sudo" || exit 1 ;; esac
      prev=$a
    done
    if [ "$cmd" = create ]; then echo 0123456789abcdef; else echo "docker-action-output"; fi ;;
  start)
    # FAKE_DOCKER_HANG: the container of a Docker action ignores SIGTERM and runs on
    if [ -n "$FAKE_DOCKER_HANG" ]; then trap '' TERM; sleep 30; fi
    echo "docker-action-output" ;;
  exec)
    # the kill after a step that timed out or was cancelled would kill every process of the user here, never run it;
    # FAKE_KILL_HANG: the kill of the image hangs
    case "$*" in *" kill -KILL -1") if [ -n "$FAKE_KILL_HANG" ]; then exec sleep 30; fi; exit 0 ;; esac
    if [ -n "$FAKE_DOCKER_NO_MOUNTS" ] && [ "$2" = test ]; then exit 1; fi
    # the environment of the container, as the engine keeps it for every exec
    if [ -f "$log.cenv" ]; then while IFS= read -r l; do [ -n "$l" ] && export "$l"; done < "$log.cenv"; fi
    while [ $# -gt 0 ]; do
      case "$1" in
        -i) shift ;;
        -w) cd "$2"; shift 2 ;;
        --env-file) while IFS= read -r l; do [ -n "$l" ] && export "$l"; done < "$2"; shift 2 ;;
        -e) shift 2 ;;
        *) break ;;
      esac
    done
    shift
    # the tools of this machine come after the ones of the image, which is where a system without /usr/bin has them
    PATH="$PATH:$host_path"; export PATH
    if [ -d "$log.bin" ]; then PATH="$log.bin:$PATH"; export PATH; fi
    exec "$@" ;;
esac
exit 0
"#;

/// `fakeEngine`: the fake engine and its log.
fn fake_engine(t: &mut T) -> (String, PathBuf) {
    let dir = t.temp_dir();
    let bin = dir.join("docker");
    write(&bin, FAKE_DOCKER, 0o755);
    let log = dir.join("log");
    t.setenv("FAKE_DOCKER_LOG", &log.to_string_lossy());
    // the platform of every image, unless a test says otherwise
    let host = arbitre_runner::platform::host_platform();
    t.setenv("FAKE_IMAGE_PLATFORM", &format!("linux/{}", host.arch));
    (bin.to_string_lossy().into_owned(), log)
}

fn read_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// `serveNodeBuilds`: serves a Node.js release with one build per os-arch. The node of a build is a script that
/// prints which build it is, so that a container job shows the build it was given even though the fake engine runs
/// it here. The server stops and the default dist comes back when the guard is dropped.
struct NodeDist {
    server: Arc<tiny_http::Server>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for NodeDist {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        arbitre_runner::node::set_node_dist(None);
    }
}

fn serve_node_builds(ver: &str, builds: &[&str]) -> NodeDist {
    use arbitre_runner::archive::{GzWriter, Header, TYPE_REG, TarWriter};
    use sha2::{Digest, Sha256};
    let mut tarballs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut sums = String::new();
    for b in builds {
        let file = format!("node-v{ver}-{b}.tar.gz");
        let script =
            format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo v{ver}; else echo \"node build {b}\"; fi\n");
        let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
        tw.write_header(&Header {
            typeflag: TYPE_REG,
            name: format!("{}/bin/node", file.trim_end_matches(".tar.gz")),
            mode: 0o755,
            size: script.len() as i64,
            ..Header::default()
        })
        .unwrap();
        tw.write_all(script.as_bytes()).unwrap();
        let tarball = tw.finish().unwrap().finish().unwrap();
        let sum: String = Sha256::digest(&tarball).iter().map(|b| format!("{b:02x}")).collect();
        sums.push_str(&format!("{sum}  {file}\n"));
        tarballs.insert(file, tarball);
    }
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    let ver = ver.to_string();
    let srv = server.clone();
    let thread = std::thread::spawn(move || {
        for req in srv.incoming_requests() {
            let path = req.url().to_string();
            let prefix = format!("/v{ver}/");
            let (code, data) = if path == "/index.json" {
                (200, format!(r#"[{{"version":"v{ver}"}}]"#).into_bytes())
            } else if path == format!("/v{ver}/SHASUMS256.txt") {
                (200, sums.clone().into_bytes())
            } else if let Some(t) = path.strip_prefix(&prefix).and_then(|f| tarballs.get(f)) {
                (200, t.clone())
            } else {
                (404, b"404 page not found\n".to_vec())
            };
            let _ = req.respond(tiny_http::Response::from_data(data).with_status_code(code));
        }
    });
    arbitre_runner::node::set_node_dist(Some(url));
    NodeDist { server, thread: Some(thread) }
}

type Test = (&'static str, fn());

fn main() {
    sandbox::maybe_helper();
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let selected: Vec<Test> = tests::TESTS
        .iter()
        .copied()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())))
        .collect();
    if cfg!(windows) {
        println!("\nrunning 0 tests: steps do not run on Windows\n");
        return;
    }
    std::panic::set_hook(Box::new(|info| {
        if info.payload().downcast_ref::<Skip>().is_none() {
            eprintln!("{info}");
        }
    }));
    println!("\nrunning {} tests", selected.len());
    let (mut passed, mut failed, mut skipped) = (0, Vec::new(), 0);
    for (name, f) in selected {
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(()) => {
                passed += 1;
                println!("test {name} ... ok");
            }
            Err(p) => match p.downcast_ref::<Skip>() {
                Some(Skip(why)) => {
                    skipped += 1;
                    println!("test {name} ... skipped: {why}");
                }
                None => {
                    failed.push(name);
                    println!("test {name} ... FAILED");
                }
            },
        }
    }
    let result = if failed.is_empty() { "ok" } else { "FAILED" };
    println!("\ntest result: {result}. {passed} passed; {} failed; {skipped} skipped\n", failed.len());
    if !failed.is_empty() {
        println!("failures: {}", failed.join(", "));
        std::process::exit(101);
    }
}
