//! Running a command without restrictions (run_plain.go, proc_unix.go, proc_other.go), and the plumbing of the
//! processes that [`super::run`] shares with it: the output pipes, the process group and the kill on cancel.

use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    #[cfg(windows)]
    let path = program_in_dir(path, &p.dir);
    let mut cmd = Command::new(&path);
    cmd.args(&p.argv[1..]);
    set_env(&mut cmd, &p.env);
    if !p.dir.is_empty() {
        cmd.current_dir(&p.dir);
    }
    set_process_group(&mut cmd);
    let mut started = match Started::spawn(&mut cmd, io) {
        Ok(s) => s,
        Err(SpawnError::NotStarted(e)) => {
            return Err(RunError::Setup(format!("cannot start {path}: fork/exec {path}: {}", errno_text(&e))));
        }
        Err(SpawnError::Aborted(e)) => return Err(RunError::Io(e)),
    };
    let status = started.wait(ctx, String::new);
    exit_status(status.map(|(s, _)| s))
}

/// `exec.Cmd.Env`: the environment of the policy is the whole environment of the command. An empty one is empty, as
/// the non-nil list of `ScrubEnv` is in Go; the command never inherits the environment of this process.
pub(super) fn set_env(cmd: &mut Command, env: &[String]) {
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

/// What the cancellation of a command signals: the process group that the command leads, by the ID of its leader.
#[cfg(unix)]
#[derive(Clone)]
struct KillTarget(u32);

/// What the cancellation of a command kills: the process of the command, through a handle of its own. A handle
/// cannot come to name another process once the command is reaped, as an ID can, and it needs no program to kill.
#[cfg(not(unix))]
#[derive(Clone)]
struct KillTarget(Arc<std::os::windows::io::OwnedHandle>);

impl KillTarget {
    #[cfg(unix)]
    fn of(child: &Child) -> io::Result<KillTarget> {
        Ok(KillTarget(child.id()))
    }

    #[cfg(not(unix))]
    fn of(child: &Child) -> io::Result<KillTarget> {
        use std::os::windows::io::AsHandle;
        Ok(KillTarget(Arc::new(child.as_handle().try_clone_to_owned()?)))
    }

    #[cfg(unix)]
    fn signal(&self, sig: i32) {
        signal_group(self.0, sig);
    }

    /// `signalGroup` without process groups: `Process.Kill` of the command, which is `TerminateProcess` of its
    /// handle. As in v2, a failure is not reported: it only fails for a process that has exited, whose wait ends.
    #[cfg(not(unix))]
    fn signal(&self, _sig: i32) {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateProcess(process: *mut std::ffi::c_void, exit_code: u32) -> i32;
        }
        // SAFETY: the handle is open as long as the target, and has the access of the handle of the child
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}

/// What the copying of the input ended with, once it has ended.
type InputResult = Arc<Mutex<Option<io::Result<()>>>>;

/// Why [`Started::spawn`] failed.
#[derive(Debug)]
pub(super) enum SpawnError {
    /// The command did not start.
    NotStarted(io::Error),
    /// The command started, and was killed because what waits for it could not be set up: it may have done something.
    Aborted(io::Error),
}

/// A started command, with the threads that copy its input and output.
pub(super) struct Started {
    child: Child,
    target: KillTarget,
    /// The threads that copy the output.
    copiers: Vec<JoinHandle<io::Result<()>>>,
    /// The result of the thread that copies the input, which is not joined: it can block for good in a read of an
    /// input that never ends (a pipe whose writer stays open), and once the command has exited nothing reads what it
    /// copies.
    input: Option<InputResult>,
}

/// Starts a thread of the plumbing of a command. Tests make the start of a named thread fail, as it does when the
/// machine has reached its limit of threads.
fn spawn_thread<T: Send + 'static>(
    name: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    #[cfg(all(test, unix))]
    if tests::FAIL_THREAD.with(|n| n.get() == Some(name)) {
        return Err(io::Error::from_raw_os_error(libc::EAGAIN));
    }
    #[cfg(all(test, unix))]
    let f = {
        let delay = tests::DELAY_THREADS.with(std::cell::Cell::get);
        move || {
            std::thread::sleep(delay);
            f()
        }
    };
    std::thread::Builder::new().name(name.to_string()).spawn(f)
}

/// Copies the output of the command to its writer, as `exec.Cmd` does with `io.Copy`: an error of the reading or of
/// the writing ends the copy, and the reader is closed so that the command no longer blocks on a full pipe.
fn copy_out(mut r: impl Read + Send + 'static, w: Output) -> io::Result<JoinHandle<io::Result<()>>> {
    spawn_thread("sandbox-output", move || {
        let mut buf = vec![0u8; 32 << 10];
        loop {
            match r.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    let mut w = w.lock().unwrap_or_else(|e| e.into_inner());
                    w.write_all(&buf[..n])?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    })
}

/// Copies the input to the command, as `exec.Cmd` does: an error of the reading is reported, and so is an error of
/// the writing, but a broken pipe, which only says that the command did not read all its input (`skipStdinCopyError`).
/// The result goes to `done` before the pipe is closed, so it is there when a command that read to the end exits.
fn copy_in(input: Box<dyn Read + Send>, mut pipe: io::PipeWriter, done: &InputResult) {
    let r = copy_input(input, &mut pipe);
    *done.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
}

fn copy_input(mut input: Box<dyn Read + Send>, pipe: &mut io::PipeWriter) -> io::Result<()> {
    let mut buf = vec![0u8; 32 << 10];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match pipe.write_all(&buf[..n]) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

/// Kills and reaps a command that started but cannot be waited for as it should, with what it started in its process
/// group, so that nothing keeps running when the caller is told that the command did not run.
fn abort(mut child: Child) {
    #[cfg(unix)]
    signal_group(child.id(), SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
}

/// Watches the context for a command: when it ends before `finished` says the command has, the process group gets SIGTERM, and
/// SIGKILL after the grace time.
fn watch(ctx: &Context, target: &KillTarget, mut finished: impl FnMut() -> bool) {
    while !finished() {
        if !ctx.wait(Duration::from_millis(25)) {
            continue;
        }
        if finished() {
            return;
        }
        target.signal(SIGTERM);
        let grace = kill_grace();
        let start = std::time::Instant::now();
        while start.elapsed() < grace {
            if finished() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !finished() {
            target.signal(SIGKILL);
        }
        return;
    }
}

impl Started {
    /// Starts the command with the input and output of `io`, as `exec.Cmd.Start` connects a reader and writers that
    /// are not files: through pipes and threads that copy. The threads start before the command, so that a thread
    /// that cannot start (the machine has reached its limit) means that the command did not run.
    pub(super) fn spawn(cmd: &mut Command, io: Io) -> Result<Started, SpawnError> {
        let pipe = || io::pipe().map_err(SpawnError::NotStarted);
        let mut readers = Vec::new();
        let mut stdin_pipe = None;
        match io.stdin {
            None => {
                cmd.stdin(Stdio::null());
            }
            Some(_) => {
                let (r, w) = pipe()?;
                cmd.stdin(r);
                stdin_pipe = Some(w);
            }
        }
        match (&io.stdout, &io.stderr) {
            (Some(o), Some(e)) if Arc::ptr_eq(o, e) => {
                let (r, w) = pipe()?;
                cmd.stdout(w.try_clone().map_err(SpawnError::NotStarted)?).stderr(w);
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
                            let (r, pw) = pipe()?;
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
        let mut copiers = Vec::new();
        let mut input = None;
        let start = || -> io::Result<()> {
            for (r, w) in readers {
                copiers.push(copy_out(r, w)?);
            }
            if let (Some(stdin), Some(pipe)) = (io.stdin, stdin_pipe) {
                let done = InputResult::default();
                spawn_thread("sandbox-input", {
                    let done = done.clone();
                    move || copy_in(stdin, pipe, &done)
                })?;
                input = Some(done);
            }
            Ok(())
        };
        let spawned = start().and_then(|()| cmd.spawn());
        // The command keeps the parent's ends of the pipes until its stdio is replaced; the readers must see the end
        // of the output when the child and its children are gone, or when it did not start.
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let child = match spawned {
            Ok(c) => c,
            Err(e) => {
                for c in copiers {
                    let _ = c.join();
                }
                return Err(SpawnError::NotStarted(e));
            }
        };
        let target = match KillTarget::of(&child) {
            Ok(t) => t,
            Err(e) => {
                // The command runs already: it must not go on while the caller hears that it failed, and neither may
                // the copying of what it wrote. Its process group is gone, so the copying reaches the end.
                abort(child);
                for c in copiers {
                    let _ = c.join();
                }
                return Err(SpawnError::Aborted(e));
            }
        };
        Ok(Started { child, target, copiers, input })
    }

    /// Waits for the command, as `Run` and `RunUnrestricted` do: when the context ends first, the process group gets
    /// SIGTERM, and SIGKILL after the grace time. `status` runs before the wait (it reports why the sandbox could not
    /// start the command). After the command, whatever it left in its process group is killed, and then the output is
    /// copied to its end. It returns the exit status and what `status` said, or, as `exec.Cmd.Wait` does, the first
    /// error of the copying when the command succeeded and the sandbox had nothing to say.
    pub(super) fn wait(&mut self, ctx: &Context, status: impl FnOnce() -> String) -> io::Result<(ExitStatus, String)> {
        let finished = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (ctx, finished, target) = (ctx.clone(), finished.clone(), self.target.clone());
            spawn_thread("sandbox-cancel", move || watch(&ctx, &target, || finished.load(Ordering::SeqCst)))
        };
        let (st, reason) = match watcher {
            Ok(_) => {
                let reason = status();
                (self.child.wait(), reason)
            }
            // Without a thread to watch the context, this one does it while it polls the command, and asks for the
            // status only once the command has ended: `status` can block until then (the Linux helper reports only
            // when it starts the command or exits), and a deadline must not wait for it. The status of a command
            // that has ended is all written, so it no longer blocks.
            Err(_) => {
                let child = &mut self.child;
                watch(ctx, &self.target, || !matches!(child.try_wait(), Ok(None)));
                let st = child.wait();
                (st, status())
            }
        };
        finished.store(true, Ordering::SeqCst);
        // Kill what the command left behind in its process group. Without process groups the command is gone already.
        // This comes before the wait for the output: a process left in the background can hold the pipes open, and
        // the copying would wait for it forever. v2 kills after `exec.Cmd.Wait`, which waits for the copying.
        #[cfg(unix)]
        self.target.signal(SIGKILL);
        // exec.Cmd.Wait waits for the copying of the output too
        let mut copy_err = None;
        for c in self.copiers.drain(..) {
            if let Ok(Err(e)) = c.join() {
                copy_err.get_or_insert(e);
            }
        }
        // ... and of the input, which this does not wait for: a read of an input that never ends would hold up the
        // step after its command exited, past any deadline. An error of the input that comes after the command has
        // exited is not reported.
        if let Some(done) = self.input.take()
            && let Some(Err(e)) = done.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            copy_err.get_or_insert(e);
        }
        let st = st?;
        // Go reports an error of the copying only when the command otherwise succeeded: after a failure, the error of
        // the copying may come from it.
        if let Some(e) = copy_err.filter(|_| st.success() && reason.is_empty()) {
            return Err(e);
        }
        Ok((st, reason))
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

/// `exec.LookPath` of a path with a separator: the file when this user may execute it (`findExecutable`, which asks
/// `eaccess(X_OK)` and looks at the mode bits only where the system cannot answer).
#[cfg(unix)]
fn find_executable(p: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let m = std::fs::metadata(p).ok()?;
    if m.is_dir() {
        return None;
    }
    let c = std::ffi::CString::new(p).ok()?;
    // SAFETY: a NUL-terminated path that outlives the call
    if unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::X_OK, libc::AT_EACCESS) } == 0 {
        return Some(p.to_string());
    }
    // ENOSYS: no eaccess; EPERM: a seccomp filter of a container refuses it
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOSYS | libc::EPERM) => (m.permissions().mode() & 0o111 != 0).then(|| p.to_string()),
        _ => None,
    }
}

/// On Windows, a relative program is relative to the directory of the command, as in Go: `exec.Cmd.Start` looks for
/// it there with the extensions of PATHEXT (`lookExtensions`), and `syscall.StartProcess` joins it to the directory
/// (`joinExeDirAndFName`). Rust's `Command` would make it absolute against the current directory of this process.
#[cfg(windows)]
fn program_in_dir(path: String, dir: &str) -> String {
    let path = if dir.is_empty() {
        path
    } else {
        let dir = std::path::absolute(dir).map_or_else(|_| dir.to_string(), |d| d.to_string_lossy().into_owned());
        join_exe_dir(&dir, &path)
    };
    find_executable(&path).unwrap_or(path)
}

/// `joinExeDirAndFName` of Go on Windows without its final `FullPath`: the program `p` for a command run in the
/// absolute directory `dir`. A path from the root of a drive (`\x`) takes the drive of the directory, and a path
/// relative to a drive (`C:x`) is relative to the directory when it is on that drive.
#[cfg_attr(not(windows), allow(dead_code))]
fn join_exe_dir(dir: &str, p: &str) -> String {
    let is_slash = |c: u8| c == b'/' || c == b'\\';
    let (b, d) = (p.as_bytes(), dir.as_bytes());
    let dir = dir.trim_end_matches(['/', '\\']);
    if b.is_empty() || (b.len() > 2 && is_slash(b[0]) && is_slash(b[1])) {
        return p.to_string();
    }
    let drive = (d.len() > 1 && d[1] == b':').then(|| &dir[..2]);
    if b.len() > 1 && b[1] == b':' {
        return match drive {
            Some(v) if b.len() > 2 && !is_slash(b[2]) && v.as_bytes()[0].eq_ignore_ascii_case(&b[0]) => {
                format!("{dir}\\{}", &p[2..])
            }
            _ => p.to_string(),
        };
    }
    if is_slash(b[0]) {
        return match drive {
            Some(v) => format!("{v}{p}"),
            None => p.to_string(),
        };
    }
    format!("{dir}\\{p}")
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

/// The resolution of Windows is plain text, checked on every host.
#[cfg(test)]
mod windows_tests {
    use super::join_exe_dir;

    #[test]
    fn relative_programs_are_relative_to_the_directory() {
        let d = r"C:\work\repo";
        assert_eq!(join_exe_dir(d, r"scripts\run.exe"), r"C:\work\repo\scripts\run.exe");
        assert_eq!(join_exe_dir(d, r".\run"), r"C:\work\repo\.\run");
        assert_eq!(join_exe_dir(r"C:\", "run.cmd"), r"C:\run.cmd");
        // from the root of the drive of the directory
        assert_eq!(join_exe_dir(d, r"\tools\run.exe"), r"C:\tools\run.exe");
        // relative to a drive: the directory on the same drive only
        assert_eq!(join_exe_dir(d, r"c:bin\run.exe"), r"C:\work\repo\bin\run.exe");
        assert_eq!(join_exe_dir(d, r"D:bin\run.exe"), r"D:bin\run.exe");
        // absolute paths stay
        assert_eq!(join_exe_dir(d, r"D:\bin\run.exe"), r"D:\bin\run.exe");
        assert_eq!(join_exe_dir(d, r"\\host\share\run.exe"), r"\\host\share\run.exe");
    }
}

/// The cancellation of Windows, which kills through the handle of the command.
#[cfg(all(test, windows))]
mod windows_kill_tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A deadline ends the command with `TerminateProcess` of its handle: exit status 1, as `Process.Kill` gives in
    /// v2. The command has an empty environment, so nothing it runs is found through a PATH.
    #[test]
    fn deadline_kills_through_the_handle() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let ping = format!(r"{root}\System32\PING.EXE");
        let p = Policy { argv: vec![ping, "-n".into(), "30".into(), "127.0.0.1".into()], ..Policy::default() };
        let ctx = Context::background().with_timeout(Duration::from_millis(200));
        let start = Instant::now();
        assert_eq!(run_unrestricted(&ctx, &p, Io::default()).unwrap(), 1);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;

    thread_local! {
        /// The name of the thread that [`spawn_thread`] fails to start on this thread.
        pub(super) static FAIL_THREAD: Cell<Option<&'static str>> = const { Cell::new(None) };
        /// How long the threads that [`spawn_thread`] starts on this thread wait before they run.
        pub(super) static DELAY_THREADS: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    fn sh(script: &str) -> Policy {
        Policy { argv: vec![bin("sh"), "-c".into(), script.into()], ..Policy::default() }
    }

    /// The `env` of this machine: it is not in `/usr/bin` everywhere (NixOS).
    fn env_binary() -> String {
        bin("env")
    }

    /// The path of a tool in the `PATH` of this process: the commands of these tests run without a `PATH`, and
    /// the default one of `/bin/sh` is not the one of a machine that has no FHS directories.
    fn bin(name: &str) -> String {
        // an unset PATH has no entry at all, unlike an empty one
        let path = std::env::var_os("PATH");
        path.iter()
            .flat_map(std::env::split_paths)
            // an empty entry of PATH is the current directory
            .map(|d| if d.as_os_str().is_empty() { std::path::PathBuf::from(".") } else { d })
            .chain(["/usr/bin", "/bin"].map(std::path::PathBuf::from))
            // absolute, so that a path of PATH which starts with `-` is no option of `exec`
            .filter_map(|d| std::path::absolute(d.join(name)).ok()?.to_str().map(str::to_string))
            .find_map(|p| find_executable(&p))
            .unwrap_or_else(|| panic!("the test needs {name}"))
    }

    /// A path as one word of a shell script.
    fn quoted(p: &str) -> String {
        format!("'{}'", p.replace('\'', r"'\''"))
    }

    fn sink() -> Output {
        Arc::new(Mutex::new(Vec::<u8>::new()))
    }

    fn marker(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("arbitre-plain-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disk full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("input gone"))
        }
    }

    /// A thread to copy the input or output that cannot start is a failure to start the command, which does not run:
    /// the threads start before it.
    #[test]
    fn failed_copier_start_does_not_run_the_command() {
        for thread in ["sandbox-output", "sandbox-input"] {
            let m = marker(thread);
            let p = sh(&format!("echo > '{}'", m.display()));
            let io = Io { stdin: Some(Box::new(io::empty())), stdout: Some(sink()), stderr: None };
            FAIL_THREAD.with(|n| n.set(Some(thread)));
            let r = run_unrestricted(&Context::background(), &p, io);
            FAIL_THREAD.with(|n| n.set(None));
            assert!(matches!(r, Err(RunError::Setup(_))), "{thread}: {r:?}");
            std::thread::sleep(Duration::from_millis(300));
            assert!(!m.exists(), "{thread}: the command ran");
        }
    }

    /// The same, at the level of [`Started::spawn`]: the child is not even created, so its error says that nothing
    /// ran. A hook that runs in the child before its program marks a child that was created.
    #[test]
    fn failed_copier_start_creates_no_child() {
        use std::os::unix::process::CommandExt;
        for thread in ["sandbox-output", "sandbox-input"] {
            let m = marker(&format!("child-{thread}"));
            let path = std::ffi::CString::new(m.to_str().unwrap()).unwrap();
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "exit 0"]);
            // SAFETY: open(2) is async-signal-safe, and the path was allocated before the fork
            unsafe {
                cmd.pre_exec(move || {
                    libc::open(path.as_ptr(), libc::O_CREAT | libc::O_WRONLY | libc::O_CLOEXEC, 0o600);
                    Ok(())
                });
            }
            let io = Io { stdin: Some(Box::new(io::empty())), stdout: Some(sink()), stderr: None };
            FAIL_THREAD.with(|n| n.set(Some(thread)));
            let r = Started::spawn(&mut cmd, io);
            FAIL_THREAD.with(|n| n.set(None));
            assert!(matches!(r, Err(SpawnError::NotStarted(_))), "{thread}");
            assert!(!m.exists(), "{thread}: a child was created");
        }
    }

    /// When the copying of the input cannot start, the copying of the output that started is over before the error
    /// returns: no thread of the run is left behind.
    #[test]
    fn failed_copier_start_joins_the_copiers_that_started() {
        let out = sink();
        let io = Io { stdin: Some(Box::new(io::empty())), stdout: Some(out.clone()), stderr: None };
        FAIL_THREAD.with(|n| n.set(Some("sandbox-input")));
        DELAY_THREADS.with(|n| n.set(Duration::from_millis(300)));
        let r = run_unrestricted(&Context::background(), &sh("echo hi"), io);
        FAIL_THREAD.with(|n| n.set(None));
        DELAY_THREADS.with(|n| n.set(Duration::ZERO));
        assert!(matches!(r, Err(RunError::Setup(_))), "{r:?}");
        assert_eq!(Arc::strong_count(&out), 1, "a thread that copies the output still runs");
    }

    /// An input that never ends, such as a pipe whose writer stays open, does not hold up the command once it has
    /// exited.
    #[test]
    fn idle_input_does_not_hold_up_the_wait() {
        let (r, w) = io::pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let io = Io { stdin: Some(Box::new(r)), ..Io::default() };
            let _ = tx.send(run_unrestricted(&Context::background(), &sh("exit 3"), io));
        });
        let got = rx.recv_timeout(Duration::from_secs(10));
        drop(w);
        assert_eq!(got.expect("the run waits for the input").unwrap(), 3);
    }

    /// Without the thread that watches the context, a deadline still ends the command.
    #[test]
    fn failed_watcher_start_still_cancels() {
        let ctx = Context::background().with_timeout(Duration::from_millis(100));
        FAIL_THREAD.with(|n| n.set(Some("sandbox-cancel")));
        let start = Instant::now();
        let r = run_unrestricted(&ctx, &sh(&format!("exec {} 30", quoted(&bin("sleep")))), Io::default());
        FAIL_THREAD.with(|n| n.set(None));
        assert_eq!(r.unwrap(), 128 + libc::SIGTERM);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    }

    /// Without the thread that watches the context, a deadline still ends a command whose sandbox has not reported
    /// its start: the status of the Linux helper only comes when the helper starts the command or exits, and a helper
    /// that hangs must not hold the run past its deadline.
    #[test]
    fn failed_watcher_start_cancels_before_the_status() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let (mut r, w) = io::pipe().unwrap();
        let fd = w.as_raw_fd();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exec sleep 5"]);
        set_process_group(&mut cmd);
        // SAFETY: fcntl is async-signal-safe; the child keeps the write end, as the helper keeps its status pipe
        unsafe {
            cmd.pre_exec(move || {
                libc::fcntl(fd, libc::F_SETFD, 0);
                Ok(())
            });
        }
        let mut started = Started::spawn(&mut cmd, Io::default()).unwrap();
        drop(w);
        let ctx = Context::background().with_timeout(Duration::from_millis(100));
        FAIL_THREAD.with(|n| n.set(Some("sandbox-cancel")));
        let start = Instant::now();
        let st = started.wait(&ctx, move || {
            let mut b = String::new();
            let _ = r.read_to_string(&mut b);
            b
        });
        FAIL_THREAD.with(|n| n.set(None));
        assert_eq!(exit_status(st.map(|(s, _)| s)).unwrap(), 128 + libc::SIGTERM);
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    }

    /// A policy's `env` is the whole environment of the command, even when it is empty: the command inherits nothing
    /// of this process, whose environment can hold tokens.
    #[test]
    fn empty_env_inherits_nothing() {
        assert!(std::env::vars_os().next().is_some(), "the test needs a variable to leak");
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let p = Policy { argv: vec![env_binary()], ..Policy::default() };
        let io = Io { stdout: Some(out.clone() as Output), ..Io::default() };
        assert_eq!(run_unrestricted(&Context::background(), &p, io).unwrap(), 0);
        let got = std::mem::take(&mut *out.lock().unwrap());
        assert_eq!(String::from_utf8_lossy(&got), "", "the command saw the environment of the caller");
    }

    /// As `exec.LookPath`, a file of `PATH` that has an execute bit, but not one for this user, is skipped.
    #[test]
    fn path_lookup_needs_execute_permission_for_this_user() {
        use std::os::unix::fs::PermissionsExt;
        // root may execute any file with an execute bit
        // SAFETY: geteuid has no preconditions
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let base = std::env::temp_dir().join(format!("arbitre-plain-lookpath-{}", std::process::id()));
        let (first, second) = (base.join("a"), base.join("b"));
        for (d, mode) in [(&first, 0o010), (&second, 0o700)] {
            std::fs::create_dir_all(d).unwrap();
            let f = d.join("tool");
            std::fs::write(&f, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let env = [format!("PATH={}:{}", first.display(), second.display())];
        let found = look_path_in("tool", &env);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(found.unwrap(), format!("{}/tool", second.display()));
    }

    /// As `exec.Cmd.Wait`, an error of the copying fails a command that succeeded, and only one that succeeded.
    #[test]
    fn copy_errors_are_reported() {
        let out = || -> Output { Arc::new(Mutex::new(FailingWriter)) };
        let io = Io { stdout: Some(out()), ..Io::default() };
        match run_unrestricted(&Context::background(), &sh("echo hi"), io) {
            Err(RunError::Io(e)) => assert_eq!(e.to_string(), "disk full"),
            r => panic!("{r:?}"),
        }
        let io = Io { stdout: Some(out()), ..Io::default() };
        assert_eq!(run_unrestricted(&Context::background(), &sh("echo hi; exit 3"), io).unwrap(), 3);

        let io = Io { stdin: Some(Box::new(FailingReader)), ..Io::default() };
        match run_unrestricted(&Context::background(), &sh(&format!("exec {}", quoted(&bin("cat")))), io) {
            Err(RunError::Io(e)) => assert_eq!(e.to_string(), "input gone"),
            r => panic!("{r:?}"),
        }
        // A command that does not read its input is no error (skipStdinCopyError)
        let input = io::repeat(b'x').take(4 << 20);
        let io = Io { stdin: Some(Box::new(input)), ..Io::default() };
        assert_eq!(run_unrestricted(&Context::background(), &sh("exit 0"), io).unwrap(), 0);
    }
}
