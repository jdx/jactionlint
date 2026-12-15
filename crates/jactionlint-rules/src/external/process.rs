//! The port of process.go: runs the external commands of the rules (shellcheck, pyflakes, ruff, node) concurrently,
//! with a bound on how many run at once, and collects their fatal errors.
//!
//! Go starts a goroutine for each run, which waits for the semaphore. The port waits for the semaphore before it
//! starts the thread, so that a file with many scripts does not make a thread for each: the order and the content of
//! the findings are the same, since the linter sorts them.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::{go_quote, go_quote_bytes};

use super::shellwords;

/// What a command gives its callback: its output, or why it could not run.
pub type Outcome = Result<Vec<u8>, String>;

/// `cmdExecution`: one run of a command line.
struct CmdExecution {
    cmd: String,
    args: Vec<String>,
    stdin: String,
    combine_output: bool,
}

/// The stderr which Go keeps of a failed command (`prefixSuffixSaver` of os/exec): the first and the last 32 KiB,
/// kept as it is read, so that a command which prints much on stderr does not fill the memory.
#[derive(Default)]
struct StderrSaver {
    prefix: Vec<u8>,
    suffix: std::collections::VecDeque<u8>,
    len: usize,
}

impl StderrSaver {
    const N: usize = 32 << 10;

    fn write(&mut self, mut b: &[u8]) {
        self.len += b.len();
        let n = b.len().min(Self::N - self.prefix.len());
        self.prefix.extend_from_slice(&b[..n]);
        b = &b[n..];
        if b.len() >= Self::N {
            b = &b[b.len() - Self::N..];
            self.suffix.clear();
        }
        let over = (self.suffix.len() + b.len()).saturating_sub(Self::N);
        self.suffix.drain(..over);
        self.suffix.extend(b);
    }

    /// Reads `r` to its end, or to its first error.
    fn read_from(mut r: impl Read) -> StderrSaver {
        let mut s = StderrSaver::default();
        let mut buf = [0; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => s.write(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        s
    }

    fn bytes(self) -> Vec<u8> {
        let mut out = self.prefix;
        let omitted = self.len - out.len() - self.suffix.len();
        if omitted > 0 {
            out.extend_from_slice(format!("\n... omitting {omitted} bytes ...\n").as_bytes());
        }
        out.extend(self.suffix);
        out
    }
}

/// The error of Go when a command cannot be started.
fn start_error(cmd: &str, e: &std::io::Error) -> String {
    if !cmd.contains(std::path::MAIN_SEPARATOR) && !cmd.contains('/') && e.kind() == std::io::ErrorKind::NotFound {
        return format!("exec: {}: executable file not found in $PATH", go_quote(cmd));
    }
    format!("fork/exec {cmd}: {}", gopath::errno_text(e))
}

impl CmdExecution {
    /// `run`: the stdout of the command. A command which exits with a non-zero status but prints something on stdout
    /// succeeds: shellcheck does so when it finds problems.
    fn run(&self) -> Outcome {
        let mut cmd = Command::new(&self.cmd);
        cmd.args(&self.args).stdin(Stdio::piped());
        // Combined, stdout and stderr are one pipe, as in Go when both are the same writer
        let mut combined = None;
        if self.combine_output {
            let (r, w) = std::io::pipe().map_err(|e| gopath::errno_text(&e))?;
            let w2 = w.try_clone().map_err(|e| gopath::errno_text(&e))?;
            cmd.stdout(w).stderr(w2);
            combined = Some(r);
        } else {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|e| start_error(&self.cmd, &e))?;
        drop(cmd); // closes the ends of the pipe which the child got

        // The script is written by a thread of its own, after the child started, so that a script larger than the
        // buffer of the pipe cannot block (issue #650). A child which exits before it read everything is no error.
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input = self.stdin.clone();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });

        let (status, stdout, stderr) = match combined {
            Some(mut r) => {
                let mut out = Vec::new();
                let read = r.read_to_end(&mut out);
                let status = child.wait();
                (status, read.map(|_| out), Vec::new())
            }
            None => {
                // stderr is read by a thread of its own, as `wait_with_output` would, but only its ends are kept
                let err = child.stderr.take().expect("stderr is piped");
                let saver = std::thread::spawn(move || StderrSaver::read_from(err));
                let mut out = Vec::new();
                let read = child.stdout.take().expect("stdout is piped").read_to_end(&mut out);
                let stderr = saver.join().map(StderrSaver::bytes).unwrap_or_default();
                let status = child.wait();
                (status, read.map(|_| out), stderr)
            }
        };
        let _ = writer.join();
        let status = status.map_err(|e| gopath::errno_text(&e))?;
        let stdout = stdout.map_err(|e| gopath::errno_text(&e))?;
        if status.success() {
            return Ok(stdout);
        }
        let stderr = if self.combine_output { stdout.clone() } else { stderr };
        let Some(code) = status.code() else {
            return Err(format!("{} was terminated. stderr: {}", self.cmd, go_quote_bytes(&stderr)));
        };
        if stdout.is_empty() {
            return Err(format!(
                "{} exited with status {code} but stdout was empty. stderr: {}",
                self.cmd,
                go_quote_bytes(&stderr)
            ));
        }
        // A non-zero status with something on stdout: shellcheck found problems
        Ok(stdout)
    }
}

/// The permits of the semaphore and the runs which did not finish.
struct ProcState {
    free: usize,
    running: usize,
}

/// `concurrentProcess`: bounds how many external commands run at once. Too many processes at once make the parent
/// hang on macOS (actionlint#3) or run out of file descriptors.
pub struct ConcurrentProcess {
    state: Mutex<ProcState>,
    cond: Condvar,
}

impl ConcurrentProcess {
    /// `newConcurrentProcess`: `par` commands at most run in parallel; the number of CPUs is the usual value.
    pub fn new(par: usize) -> ConcurrentProcess {
        ConcurrentProcess { state: Mutex::new(ProcState { free: par.max(1), running: 0 }), cond: Condvar::new() }
    }

    /// A process manager with one permit per CPU.
    pub fn per_cpu() -> ConcurrentProcess {
        ConcurrentProcess::new(std::thread::available_parallelism().map_or(1, |n| n.get()))
    }

    fn acquire(&self) {
        let mut s = self.state.lock().unwrap();
        while s.free == 0 {
            s = self.cond.wait(s).unwrap();
        }
        s.free -= 1;
        s.running += 1;
    }

    fn release(&self) {
        self.state.lock().unwrap().free += 1;
        self.cond.notify_all();
    }

    fn done(&self) {
        self.state.lock().unwrap().running -= 1;
        self.cond.notify_all();
    }

    /// `wait`: waits until every command started through this manager finished, with its callback.
    pub fn wait(&self) {
        let mut s = self.state.lock().unwrap();
        while s.running > 0 {
            s = self.cond.wait(s).unwrap();
        }
    }

    /// `newCommandRunner`: the runner of the executable, which is resolved here.
    pub fn new_command_runner(self: &Arc<Self>, exe: &str, combine_output: bool) -> Result<ExternalCommand, String> {
        let (exe, args) = resolve_external_command(exe)?;
        Ok(ExternalCommand { proc: self.clone(), exe, args, combine_output, group: Arc::new(Group::default()) })
    }
}

/// `errgroup.Group`: the threads of one command and the first error they returned.
#[derive(Default)]
struct Group {
    handles: Mutex<Vec<JoinHandle<()>>>,
    err: Mutex<Option<String>>,
}

/// `resolveExternalCommand`: the path of the executable and the arguments before those of each run. The value is the
/// name or the path of an executable, or else a command line whose first word is one. The error is the one of the
/// value as an executable.
pub fn resolve_external_command(exe: &str) -> Result<(String, Vec<String>), String> {
    let err = match look_path(exe) {
        Ok(c) => return Ok((c, Vec::new())),
        Err(e) => e,
    };
    // The value may be a command line instead of the path of a file
    if let Ok(a) = shellwords::parse(exe)
        && let Some((first, rest)) = a.split_first()
        && let Ok(c) = look_path(first)
    {
        return Ok((c, rest.to_vec()));
    }
    Err(err)
}

/// `externalCommand`: runs one command concurrently with the others of a [`ConcurrentProcess`], and keeps the first
/// fatal error of its runs, which [`ExternalCommand::wait`] returns.
pub struct ExternalCommand {
    proc: Arc<ConcurrentProcess>,
    /// The resolved path of the executable.
    pub exe: String,
    /// The arguments of the command line which named it, put before the arguments of each run.
    pub args: Vec<String>,
    pub combine_output: bool,
    group: Arc<Group>,
}

impl ExternalCommand {
    /// A runner of the executable as it is, without resolving it.
    pub fn unresolved(proc: Arc<ConcurrentProcess>, exe: &str, combine_output: bool) -> ExternalCommand {
        ExternalCommand {
            proc,
            exe: exe.to_string(),
            args: Vec::new(),
            combine_output,
            group: Arc::new(Group::default()),
        }
    }

    /// `run`: runs the command with the arguments and the input, then calls the callback with its stdout or the error
    /// of the run. An error which the callback returns is a fatal error of the command.
    pub fn run<F>(&self, args: &[String], stdin: String, callback: F)
    where
        F: FnOnce(Outcome) -> Result<(), String> + Send + 'static,
    {
        let mut all = self.args.clone();
        all.extend_from_slice(args);
        let exec = CmdExecution { cmd: self.exe.clone(), args: all, stdin, combine_output: self.combine_output };
        let proc = self.proc.clone();
        let group = self.group.clone();
        proc.acquire();
        let h = std::thread::spawn(move || {
            /// Marks the run as finished even when the callback panics.
            struct Done(Arc<ConcurrentProcess>);
            impl Drop for Done {
                fn drop(&mut self) {
                    self.0.done();
                }
            }
            let done = Done(proc);
            let out = exec.run();
            done.0.release();
            if let Err(e) = callback(out) {
                let mut first = group.err.lock().unwrap();
                if first.is_none() {
                    *first = Some(e);
                }
            }
            drop(done);
        });
        self.group.handles.lock().unwrap().push(h);
    }

    /// `wait`: waits for the runs of this command (not of the other commands) and returns the first fatal error.
    pub fn wait(&self) -> Result<(), String> {
        let handles = std::mem::take(&mut *self.group.handles.lock().unwrap());
        for h in handles {
            if let Err(p) = h.join() {
                std::panic::resume_unwind(p);
            }
        }
        match self.group.err.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// `exec.LookPath` (with execabs): the path of the executable. A name with a separator is the path of a file;
/// another is looked up in the directories of `PATH`. The error is the text of Go's `*exec.Error`.
pub fn look_path(file: &str) -> Result<String, String> {
    let err = |why: String| format!("exec: {}: {why}", go_quote(file));
    #[cfg(windows)]
    {
        return look_path_windows(file).map_err(err);
    }
    #[cfg(not(windows))]
    {
        if file.contains('/') {
            return find_executable(file).map(|_| file.to_string()).map_err(err);
        }
        let path = std::env::var("PATH").unwrap_or_default();
        for dir in path.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let p = gopath::join(&[dir, file]);
            if find_executable(&p).is_ok() {
                if !gopath::is_abs(&p) {
                    return Err(err("cannot run executable found relative to current directory".to_string()));
                }
                return Ok(p);
            }
        }
        Err(err("executable file not found in $PATH".to_string()))
    }
}

/// `findExecutable` of os/exec: the file exists, is not a directory and may be executed.
#[cfg(not(windows))]
fn find_executable(file: &str) -> Result<(), String> {
    let m = std::fs::metadata(file).map_err(|e| format!("stat {file}: {}", gopath::errno_text(&e)))?;
    if m.is_dir() {
        return Err("is a directory".to_string());
    }
    #[cfg(unix)]
    {
        let c = std::ffi::CString::new(file).map_err(|_| "invalid argument".to_string())?;
        // SAFETY: c is a valid C string, and faccessat only reads it.
        let r = unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::X_OK, libc::AT_EACCESS) };
        if r != 0 {
            return Err(gopath::errno_text(&std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// `exec.LookPath` of Windows: the extensions of `PATHEXT` are tried, in the working directory first.
#[cfg(windows)]
fn look_path_windows(file: &str) -> Result<String, String> {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".com;.exe;.bat;.cmd".to_string())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| if e.starts_with('.') { e.to_lowercase() } else { format!(".{}", e.to_lowercase()) })
        .collect();
    let find = |p: &str| -> Option<String> {
        let has_ext = std::path::Path::new(p)
            .extension()
            .is_some_and(|e| exts.contains(&format!(".{}", e.to_string_lossy().to_lowercase())));
        if has_ext && std::fs::metadata(p).is_ok_and(|m| !m.is_dir()) {
            return Some(p.to_string());
        }
        exts.iter().map(|e| format!("{p}{e}")).find(|c| std::fs::metadata(c).is_ok_and(|m| !m.is_dir()))
    };
    if file.contains(['/', '\\', ':']) {
        return find(file).ok_or_else(|| "file does not exist".to_string());
    }
    for dir in std::env::var("PATH").unwrap_or_default().split(';').filter(|d| !d.is_empty()) {
        if let Some(p) = find(&std::path::Path::new(dir).join(file).to_string_lossy()) {
            return Ok(p);
        }
    }
    Err("executable file not found in %PATH%".to_string())
}

#[cfg(test)]
mod tests;
