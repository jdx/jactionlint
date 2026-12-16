//! The git commands which read a repository, as git_command.go.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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
pub fn git_read_command<I, S>(dir: impl AsRef<OsStr>, args: I) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.args(["--no-optional-locks", "-c", "core.quotepath=false", "-C"]).arg(dir).args(args);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_git_redirecting_env) {
            cmd.env_remove(name);
        }
    }
    cmd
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
        let cmd = git_read_command("/repo", ["ls-files", "-z"]);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["--no-optional-locks", "-c", "core.quotepath=false", "-C", "/repo", "ls-files", "-z"]);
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
