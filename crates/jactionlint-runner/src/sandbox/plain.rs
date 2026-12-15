//! Running a command without restrictions (run_plain.go, proc_unix.go, proc_other.go), and the plumbing of the
//! processes that [`super::run`] shares with it: the output pipes, the process group and the kill on cancel.

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use super::{Io, Output, Policy, RunError, kill_grace};
use crate::ctx::Context;

/// `RunUnrestricted`: runs the command of the policy without any restriction (argv, env and dir only; the allow
/// lists and the network mode are ignored). It is what --sandbox=off does, with the same process-group handling as
/// [`super::run`]: when the context ends, the group gets SIGTERM and then SIGKILL.
pub fn run_unrestricted(ctx: &Context, p: &Policy, io: Io) -> Result<i32, RunError> {
    if p.argv.is_empty() {
        return Err(RunError::Setup("policy has no command".to_string()));
    }
    let path = look_path_in(&p.argv[0], &p.env).map_err(RunError::Setup)?;
    let mut cmd = Command::new(&path);
    cmd.args(&p.argv[1..]);
    set_env(&mut cmd, &p.env);
    if !p.dir.is_empty() {
        cmd.current_dir(&p.dir);
    }
    set_process_group(&mut cmd);
    let mut started = match Started::spawn(&mut cmd, io) {
        Ok(s) => s,
        Err(e) => return Err(RunError::Setup(format!("cannot start {path}: fork/exec {path}: {}", errno_text(&e)))),
    };
    let status = started.wait(ctx, String::new);
    exit_status(status.map(|(s, _)| s))
}

/// `exec.Cmd.Env`: an empty environment inherits the one of this process, as a nil `Env` does in Go.
pub(super) fn set_env(cmd: &mut Command, env: &[String]) {
    if env.is_empty() {
        return;
    }
    cmd.env_clear();
    for kv in env {
        if let Some((k, v)) = kv.split_once('=') {
            cmd.env(k, v);
        }
    }
}

/// The exit status of a command: 128+n when a signal n ended it (`exitStatus`).
pub(super) fn exit_status(r: io::Result<ExitStatus>) -> Result<i32, RunError> {
    let status = r.map_err(RunError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Ok(128 + sig);
        }
    }
    Ok(status.code().unwrap_or(0))
}

/// The text of an OS error, as Go prints a `syscall.Errno`: the text of the C library in lower case, without
/// "(os error N)".
pub(super) fn errno_text(e: &io::Error) -> String {
    let s = e.to_string();
    let s = match s.rfind(" (os error ") {
        Some(i) => &s[..i],
        None => &s,
    };
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(unix)]
fn set_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
fn set_process_group(_cmd: &mut Command) {}

/// `signalGroup`: sends the signal to the process group of the command (on Unix), or kills the command.
#[cfg(unix)]
pub(super) fn signal_group(pid: u32, sig: i32) {
    // SAFETY: kill(2) on the process group that the command leads
    unsafe { libc::kill(-(pid as i32), sig) };
}

#[cfg(unix)]
const SIGTERM: i32 = libc::SIGTERM;
#[cfg(unix)]
const SIGKILL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const SIGTERM: i32 = 15;
#[cfg(not(unix))]
const SIGKILL: i32 = 9;

/// `signalGroup` without process groups: `Process.Kill` of the command.
#[cfg(not(unix))]
pub(super) fn signal_group(pid: u32, _sig: i32) {
    let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
}

/// A started command, with the threads that copy its input and output.
pub(super) struct Started {
    child: Child,
    copiers: Vec<JoinHandle<()>>,
}

fn copy_out(mut r: impl Read + Send + 'static, w: Output) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("sandbox-output".to_string()).spawn(move || {
        let mut buf = vec![0u8; 32 << 10];
        loop {
            match r.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    let mut w = w.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = w.write_all(&buf[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    })
}

impl Started {
    /// Starts the command with the input and output of `io`, as `exec.Cmd.Start` connects a reader and writers that
    /// are not files: through pipes and threads that copy.
    pub(super) fn spawn(cmd: &mut Command, io: Io) -> io::Result<Started> {
        let mut readers = Vec::new();
        match io.stdin {
            None => {
                cmd.stdin(Stdio::null());
            }
            Some(_) => {
                cmd.stdin(Stdio::piped());
            }
        }
        match (&io.stdout, &io.stderr) {
            (Some(o), Some(e)) if Arc::ptr_eq(o, e) => {
                let (r, w) = io::pipe()?;
                cmd.stdout(w.try_clone()?).stderr(w);
                readers.push((r, o.clone()));
            }
            (o, e) => {
                for (out, is_stdout) in [(o, true), (e, false)] {
                    match out {
                        None if is_stdout => {
                            cmd.stdout(Stdio::null());
                        }
                        None => {
                            cmd.stderr(Stdio::null());
                        }
                        Some(w) => {
                            let (r, pw) = io::pipe()?;
                            if is_stdout {
                                cmd.stdout(pw);
                            } else {
                                cmd.stderr(pw);
                            }
                            readers.push((r, w.clone()));
                        }
                    }
                }
            }
        }
        let spawned = cmd.spawn();
        // The command keeps the parent's ends of the pipes until its stdio is replaced; the readers must see the end
        // of the output when the child and its children are gone.
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = spawned?;
        let mut copiers = Vec::new();
        for (r, w) in readers {
            copiers.push(copy_out(r, w)?);
        }
        if let (Some(mut input), Some(mut pipe)) = (io.stdin, child.stdin.take()) {
            copiers.push(std::thread::Builder::new().name("sandbox-input".to_string()).spawn(move || {
                let _ = io::copy(&mut input, &mut pipe);
            })?);
        }
        Ok(Started { child, copiers })
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Waits for the command, as `Run` and `RunUnrestricted` do: when the context ends first, the process group gets
    /// SIGTERM, and SIGKILL after the grace time. `status` runs before the wait (it reports why the sandbox could not
    /// start the command). After the command, whatever it left in its process group is killed, and then the output is
    /// copied to its end. It returns the exit status and what `status` said.
    pub(super) fn wait(&mut self, ctx: &Context, status: impl FnOnce() -> String) -> io::Result<(ExitStatus, String)> {
        let pid = self.pid();
        let finished = Arc::new(AtomicBool::new(false));
        {
            let (ctx, finished) = (ctx.clone(), finished.clone());
            let _ = std::thread::Builder::new().name("sandbox-cancel".to_string()).spawn(move || {
                while !finished.load(Ordering::SeqCst) {
                    if !ctx.wait(Duration::from_millis(25)) {
                        continue;
                    }
                    if finished.load(Ordering::SeqCst) {
                        return;
                    }
                    signal_group(pid, SIGTERM);
                    let grace = kill_grace();
                    let start = std::time::Instant::now();
                    while start.elapsed() < grace {
                        if finished.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if !finished.load(Ordering::SeqCst) {
                        signal_group(pid, SIGKILL);
                    }
                    return;
                }
            });
        }
        let reason = status();
        let st = self.child.wait();
        finished.store(true, Ordering::SeqCst);
        // Kill what the command left behind in its process group. Without process groups the command is gone already.
        // This comes before the wait for the output: a process left in the background can hold the pipes open, and
        // the copying would wait for it forever. v2 kills after `exec.Cmd.Wait`, which waits for the copying.
        #[cfg(unix)]
        signal_group(pid, SIGKILL);
        // exec.Cmd.Wait waits for the copying of the output too
        for c in self.copiers.drain(..) {
            let _ = c.join();
        }
        st.map(|s| (s, reason))
    }
}

/// `lookPathIn`: the program in the PATH of `env` (not of this process).
pub(super) fn look_path_in(name: &str, env: &[String]) -> Result<String, String> {
    if name.contains(['/', '\\']) {
        return Ok(name.to_string());
    }
    let mut path_var = "";
    for kv in env {
        if let Some(v) = kv.strip_prefix("PATH=") {
            path_var = v;
        }
    }
    let (list_sep, sep) = if cfg!(unix) { (':', "/") } else { (';', "\\") };
    for dir in path_var.split(list_sep) {
        if dir.is_empty() {
            continue;
        }
        if let Some(p) = find_executable(&format!("{dir}{sep}{name}")) {
            return Ok(p);
        }
    }
    Err(format!("{name}: command not found in PATH"))
}

/// `exec.LookPath` of a path with a separator: the file when it is executable.
#[cfg(unix)]
fn find_executable(p: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(p).ok()?;
    (!m.is_dir() && m.permissions().mode() & 0o111 != 0).then(|| p.to_string())
}

/// `exec.LookPath` of a path with a separator on Windows: the file, or the file with an extension of PATHEXT.
#[cfg(not(unix))]
fn find_executable(p: &str) -> Option<String> {
    let exts = std::env::var("PATHEXT").unwrap_or_default();
    let exts: Vec<String> = if exts.is_empty() {
        vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()]
    } else {
        exts.split(';').filter(|e| !e.is_empty()).map(|e| e.to_lowercase()).collect()
    };
    let is_file = |p: &str| std::fs::metadata(p).is_ok_and(|m| !m.is_dir());
    let lower = p.to_lowercase();
    if exts.iter().any(|e| lower.ends_with(e.as_str())) && is_file(p) {
        return Some(p.to_string());
    }
    exts.iter().map(|e| format!("{p}{e}")).find(|c| is_file(c))
}
