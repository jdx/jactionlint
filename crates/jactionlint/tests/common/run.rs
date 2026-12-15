//! What the tests of `jactionlint run` share (the helpers of the tests of internal/runner): the repositories they run
//! in, and `jactionlint run` itself. What only parses flags or plans runs in this process (`run_main`); what runs steps
//! runs the binary (`HomeRepo::run_in`), because the sandbox starts the program again as its helper, and the test
//! binary of libtest cannot be that helper.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint::Output;
use jactionlint_runner::sandbox::{self, Net};

/// A name no other test of any process uses.
fn unique(prefix: &str) -> String {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{prefix}{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos()
    )
}

/// A directory that is removed with its content when dropped (`t.TempDir`).
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        let p = std::env::temp_dir().join(unique("jactionlint-run-test-"));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `repoWith`: a repository (a `.git` directory) with the given workflows in `.github/workflows`.
pub fn repo_with(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    for (name, src) in files {
        let p = dir.path().join(".github/workflows").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, src).unwrap();
    }
    dir
}

/// `runMain`: runs `jactionlint run -C dir args...` in this process and returns the exit status, stdout and stderr.
/// It goes through the command line of jactionlint, so the workflow is linted as with the binary.
pub fn run_main(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let (stdout, out) = Output::buffer();
    let (stderr, err) = Output::buffer();
    let mut all = vec!["jactionlint".to_string(), "run".to_string(), "-C".to_string()];
    all.push(dir.to_string_lossy().into_owned());
    all.extend(args.iter().map(|s| s.to_string()));
    let mut stdin = std::io::empty();
    let mut cmd = jactionlint::cli::Command {
        stdin: &mut stdin,
        stdout,
        stderr,
        working_dir: String::new(),
        on_rules_created: None,
    };
    let code = cmd.main(&all);
    (code, out.text(), err.text())
}

/// Runs the jactionlint binary with the arguments in the directory, with the variables set, and returns the exit
/// status, stdout and stderr.
pub fn run_bin(cwd: Option<&Path>, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jactionlint"));
    cmd.args(args);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Why steps cannot run here, if they cannot: on Windows (`needSteps`), or where the sandbox is not available.
pub fn cannot_run_steps() -> Option<String> {
    if cfg!(windows) {
        return Some("steps do not run on Windows".into());
    }
    sandbox::available(Net::Open).err().map(|e| e.to_string())
}

/// A repository under the home directory (not /tmp, which the sandbox lets steps write), removed at the end
/// (`homeRepo`), with the state directory of jactionlint next to it. It has the workflow `w.yml` and a file
/// `tracked.txt`.
pub struct HomeRepo {
    pub base: PathBuf,
    pub dir: PathBuf,
    /// `JACTIONLINT_CACHE_DIR` of the runs.
    pub state: PathBuf,
    /// Other variables of the runs (`t.Setenv`).
    pub env: Vec<(String, String)>,
}

impl Drop for HomeRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

impl HomeRepo {
    pub fn set_workflow(&self, wf: &str) {
        std::fs::write(self.dir.join(".github/workflows/w.yml"), wf).unwrap();
    }

    /// `runIn`: runs `jactionlint run -C <dir> <args>` and returns the exit status, stdout and stderr.
    pub fn run_in(&self, args: &[&str]) -> (i32, String, String) {
        let dir = self.dir.to_string_lossy();
        let mut all = vec!["run", "-C", &dir];
        all.extend_from_slice(args);
        let state = self.state.to_string_lossy();
        let mut env: Vec<(&str, &str)> = vec![("JACTIONLINT_CACHE_DIR", &state)];
        env.extend(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        run_bin(None, &all, &env)
    }

    /// `mustRun`: runs `jactionlint run -C <dir> w --no-lint <args>` and returns stdout and stderr.
    pub fn must_run(&self, want_code: i32, args: &[&str]) -> String {
        let mut all = vec!["w", "--no-lint"];
        all.extend_from_slice(args);
        let (code, stdout, stderr) = self.run_in(&all);
        assert_eq!(code, want_code, "stdout:\n{stdout}\nstderr:\n{stderr}");
        format!("{stdout}{stderr}")
    }
}

/// `homeRepo`: None (the test is skipped) when steps do not run here (`needSteps`) or the home directory cannot hold
/// the repository.
pub fn home_repo(workflow: &str) -> Option<HomeRepo> {
    if cfg!(windows) {
        eprintln!("skipped: steps do not run on Windows");
        return None;
    }
    let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) else {
        eprintln!("skipped: no home directory");
        return None;
    };
    let base = Path::new(&home).join(unique(".jactionlint-test-"));
    let dir = base.join("repo");
    if std::fs::create_dir_all(dir.join(".github/workflows")).is_err() {
        eprintln!("skipped: cannot create a directory under the home directory");
        return None;
    }
    let r = HomeRepo { state: base.join("state"), base, dir, env: Vec::new() };
    std::fs::create_dir(r.dir.join(".git")).unwrap();
    r.set_workflow(workflow);
    std::fs::write(r.dir.join("tracked.txt"), "original\n").unwrap();
    Some(r)
}

/// `actionRepo`: `homeRepo` with the given files, the ones named `*.sh` executable. None (the test is skipped) when the
/// sandbox cannot run steps here.
pub fn action_repo(workflow: &str, files: &[(&str, &str)]) -> Option<HomeRepo> {
    if let Some(why) = cannot_run_steps() {
        eprintln!("skipped: {why}");
        return None;
    }
    let r = home_repo(workflow)?;
    for (name, body) in files {
        let p = r.dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        #[cfg(unix)]
        if name.ends_with(".sh") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    Some(r)
}

pub fn assert_has(out: &str, wants: &[&str], what: &str) {
    for w in wants {
        assert!(out.contains(w), "{what} lacks {w:?}\n{out}");
    }
}
