//! The git commands which read a repository, as git_command.go.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use jactionlint_core::gofmt::go_quote;

/// The time which the reads of git for the call graph have together (`gitActionFiles`).
pub const GRAPH_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The variables of the environment which point git to a repository, an index or a configuration other than the one
/// of the directory it runs in (`gitRedirectingEnv`). A hook of git sets some of them (GIT_DIR, GIT_INDEX_FILE), and
/// `git -C` does not override an absolute GIT_DIR.
const GIT_REDIRECTING_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Whether the variable redirects git: one of `GIT_REDIRECTING_ENV`, or `GIT_CONFIG_KEY_n` and `GIT_CONFIG_VALUE_n`.
pub fn is_git_redirecting_env(name: &str) -> bool {
    GIT_REDIRECTING_ENV.contains(&name) || name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_")
}

/// The environment without the variables that redirect git (`cleanGitEnv`): `env` and the result are `NAME=value`
/// entries. The other variables are kept: GIT_CEILING_DIRECTORIES, GIT_TERMINAL_PROMPT.
pub fn clean_git_env<S: AsRef<str>>(env: &[S]) -> Vec<String> {
    env.iter()
        .map(AsRef::as_ref)
        .filter(|e| !is_git_redirecting_env(e.split_once('=').map_or(*e, |(n, _)| n)))
        .map(str::to_string)
        .collect()
}

/// The command `git <args>` run in the directory `dir`, for reading a repository (`gitReadCommand`): it does not take
/// the repository from the environment, does not write the index or take its lock (`--no-optional-locks`), and does
/// not quote the names of the files (`core.quotepath`). Run it with [`output_until`] to bound it in time, as v2 does
/// with the context of `exec.CommandContext`.
///
/// git is looked up as `exec.Command` of v2 looks it up ([`look_path`]): a git found relative to the current directory
/// is an error of kind `NotFound`, as a missing git is, so that reading a checkout never runs a git of the checkout.
pub fn git_read_command<I, S>(dir: impl AsRef<OsStr>, args: I) -> io::Result<Command>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new(look_path("git")?);
    cmd.args(["--no-optional-locks", "-c", "core.quotepath=false", "-C"]).arg(dir).args(args);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_git_redirecting_env) {
            cmd.env_remove(name);
        }
    }
    Ok(cmd)
}

/// `exec.LookPath` of v2, which `exec.Command` runs: the path of the executable named `file` in the directories of
/// `PATH`. A file found relative to the current directory (through `.`, an empty or a relative directory of `PATH`, or
/// on Windows the current directory itself) is `exec.ErrDot`, which `exec.Command` does not run. Both errors are of
/// kind `NotFound`, with the text of Go's `*exec.Error`.
///
/// The lookups of the external tools are `jactionlint_rules::external::look_path`; this one lives here because git is
/// read below the crates which have them.
pub fn look_path(file: &str) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        look_path_windows(file)
    }
    #[cfg(not(windows))]
    {
        look_path_in(file, &std::env::var_os("PATH").unwrap_or_default())
    }
}

fn exec_error(file: &str, why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("exec: {}: {why}", go_quote(file)))
}

/// `exec.ErrDot`.
fn err_dot(file: &str) -> io::Error {
    exec_error(file, "cannot run executable found relative to current directory")
}

/// [`look_path`] of Unix with the directories of `PATH` given.
#[cfg(not(windows))]
fn look_path_in(file: &str, path: &OsStr) -> io::Result<PathBuf> {
    // `findExecutable`: a file which is not a directory and has a permission to execute
    let executable = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| {
            #[cfg(unix)]
            let x = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let x = true;
            !m.is_dir() && x
        })
    };
    // An empty directory of PATH is the current directory; the path joined to it is relative as "./file" is
    for dir in std::env::split_paths(path) {
        let p = dir.join(file);
        if executable(&p) {
            return if p.is_absolute() { Ok(p) } else { Err(err_dot(file)) };
        }
    }
    Err(exec_error(file, "executable file not found in $PATH"))
}

/// [`look_path`] of Windows (`lookPath` of os/exec): the current directory is looked at before `PATH` unless
/// `NoDefaultCurrentDirectoryInExePath` is set, and a file found there or through a relative directory of `PATH` is
/// `exec.ErrDot` unless `PATH` has the same file at an absolute path. `jactionlint_config::golookpath` has the same
/// lookup for the external tools.
#[cfg(windows)]
fn look_path_windows(file: &str) -> io::Result<PathBuf> {
    let exts: Vec<String> = match std::env::var("PATHEXT") {
        Ok(v) if !v.is_empty() => v
            .to_lowercase()
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| if e.starts_with('.') { e.to_string() } else { format!(".{e}") })
            .collect(),
        _ => [".com", ".exe", ".bat", ".cmd"].map(String::from).to_vec(),
    };
    let is_file = |p: &Path| std::fs::metadata(p).is_ok_and(|m| !m.is_dir());
    // `findExecutable` for a name without an extension
    let find = |f: PathBuf| -> Option<PathBuf> {
        if exts.is_empty() {
            return is_file(&f).then_some(f);
        }
        exts.iter()
            .map(|e| {
                let mut s = f.clone().into_os_string();
                s.push(e);
                PathBuf::from(s)
            })
            .find(|c| is_file(c))
    };
    let same_file = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let mut dot =
        if std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_none() { find(PathBuf::from(file)) } else { None };
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if dir.as_os_str().is_empty() {
            continue; // as PowerShell does
        }
        let Some(f) = find(dir.join(file)) else { continue };
        if let Some(d) = &dot
            && !same_file(d, &f)
        {
            return Err(err_dot(file));
        }
        if !f.is_absolute() {
            dot.get_or_insert(f);
            continue;
        }
        return Ok(f);
    }
    match dot {
        Some(_) => Err(err_dot(file)),
        None => Err(exec_error(file, "executable file not found in %PATH%")),
    }
}

/// `Output` of a command made by `exec.CommandContext` with a deadline: runs the command with its standard output and
/// error captured and no standard input, and kills it when it has not exited by the deadline, which is then an error
/// of kind `TimedOut`. Commands which share a context in v2 share the deadline: one which starts after the deadline
/// does not run.
///
/// The deadline also bounds the reading of the output: a process the command started (a hook, an fsmonitor) can keep
/// the pipes open after the command exits. v2 reads them until they close, without a deadline; this returns `TimedOut`
/// at the deadline instead and leaves the threads which read the pipes to end when the last process closes them.
pub fn output_until(cmd: &mut Command, deadline: Instant) -> io::Result<Output> {
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "the command did not finish in time");
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (tx, rx) = mpsc::channel();
    fn read<R: Read + Send + 'static>(pipe: Option<R>, which: usize, tx: mpsc::Sender<(usize, Vec<u8>)>) {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut b);
            }
            let _ = tx.send((which, b));
        });
    }
    read(child.stdout.take(), 0, tx.clone());
    read(child.stderr.take(), 1, tx);
    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(timed_out());
        }
        std::thread::sleep(pause.min(deadline - now));
        pause = (pause * 2).min(Duration::from_millis(50));
    };
    let mut out = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok((which, b)) => out[which] = b,
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(timed_out()),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let [stdout, stderr] = out;
    Ok(Output { status, stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_env() {
        let env = [
            "PATH=/bin",
            "GIT_DIR=/x/.git",
            "GIT_CONFIG_KEY_0=a",
            "GIT_CONFIG_VALUE_0=b",
            "GIT_CEILING_DIRECTORIES=/",
            "GIT_TERMINAL_PROMPT=0",
            "GIT_INDEX_FILE=i",
        ];
        assert_eq!(clean_git_env(&env), ["PATH=/bin", "GIT_CEILING_DIRECTORIES=/", "GIT_TERMINAL_PROMPT=0"]);
    }

    #[test]
    fn read_command_args() {
        let Ok(cmd) = git_read_command("/repo", ["ls-files", "-z"]) else { return };
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["--no-optional-locks", "-c", "core.quotepath=false", "-C", "/repo", "ls-files", "-z"]);
    }

    /// v2's `exec.Command` does not run a git found through a relative directory of PATH (`exec.ErrDot`).
    #[cfg(unix)]
    #[test]
    fn look_path_refuses_relative_path_entries() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("jactionlint-git-lookpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bin")).unwrap();
        let d = d.canonicalize().unwrap();
        let exe = d.join("bin/git");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = std::env::current_dir().unwrap();
        // The directory relative to the current one: "../../tmp/.../bin"
        let up = cwd.components().count() - 1;
        let rel = Path::new(&"../".repeat(up)).join(d.join("bin").strip_prefix("/").unwrap());
        let abs = d.join("bin");
        let path = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap();
        assert_eq!(look_path_in("git", &path(&[&abs])).unwrap(), exe);
        // Also when an absolute directory later in PATH has the file
        let e = look_path_in("git", &path(&[&rel, &abs])).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(e.to_string(), "exec: \"git\": cannot run executable found relative to current directory");
        let e = look_path_in("git", &path(&[&d])).unwrap_err();
        assert_eq!(
            (e.kind(), e.to_string()),
            (io::ErrorKind::NotFound, "exec: \"git\": executable file not found in $PATH".to_string())
        );
        // A directory named git is not the executable
        assert!(look_path_in("bin", &path(&[&d])).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn output_until_the_deadline() {
        let far = Instant::now() + Duration::from_secs(30);
        let out = output_until(Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]), far).unwrap();
        assert_eq!((out.status.code(), &out.stdout[..], &out.stderr[..]), (Some(3), &b"out\n"[..], &b"err\n"[..]));

        let start = Instant::now();
        let err = output_until(Command::new("sleep").arg("30"), start + Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10), "killed at the deadline: {:?}", start.elapsed());

        let err = output_until(Command::new("true").arg("x"), Instant::now()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "a command after the deadline does not start");
    }

    #[cfg(unix)]
    #[test]
    fn output_until_a_descendant_keeps_the_pipes_open() {
        // The command exits at once, but the process it starts in the background keeps its standard output and error.
        let start = Instant::now();
        let err =
            output_until(Command::new("sh").args(["-c", "sleep 5 &"]), start + Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(4), "returned at the deadline: {:?}", start.elapsed());

        // The same while the command still runs: killed at the deadline, without waiting for the pipes.
        let start = Instant::now();
        let err =
            output_until(Command::new("sh").args(["-c", "sleep 5 & sleep 5"]), start + Duration::from_millis(200))
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(4), "returned at the deadline: {:?}", start.elapsed());
    }
}
