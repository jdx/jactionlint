//! Runs a command with its access to the machine restricted by the operating system (internal/sandbox): Landlock and
//! seccomp on Linux, Seatbelt on macOS. Everything else is refused. A policy is plain data; the restrictions are
//! applied by a helper process just before the command starts, so the command cannot undo them.
//!
//! On Linux the helper is the program itself, started again as `/proc/self/exe __sandbox-exec`. Go runs it from an
//! `init` function; in Rust the `main` of every program that calls [`run`] must call [`maybe_helper`] first.

mod defaults;
mod env;
mod plain;
mod policy;
// Built everywhere so that its text is tested everywhere; only macOS runs it
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod seatbelt;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use defaults::{Options, default_policy, path_dirs};
pub use env::{DEFAULT_PASS_ENV, is_dangerous_env, scrub_env};
pub use plain::run_unrestricted;
pub use policy::{Net, POLICY_VERSION, Policy, parse_policy};

use crate::ctx::Context;

/// The first argument of the program started again to apply a policy and run the command (`HelperArg`).
pub const HELPER_ARG: &str = "__sandbox-exec";

/// Where the output of a command goes. Stdout and stderr that are the same writer share one pipe, so that their
/// lines keep their order.
pub type Output = Arc<Mutex<dyn Write + Send>>;

/// `IO`: what connects the command to the caller. `None` is the null device.
#[derive(Default)]
pub struct Io {
    pub stdin: Option<Box<dyn Read + Send>>,
    pub stdout: Option<Output>,
    pub stderr: Option<Output>,
}

/// An error of [`run`] or [`run_unrestricted`].
#[derive(Debug)]
pub enum RunError {
    /// `SetupError`: the policy could not be applied, so the command did not run.
    Setup(String),
    /// The command ran, but waiting for it failed.
    Io(std::io::Error),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Setup(reason) => write!(f, "sandbox: {reason}"),
            RunError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for RunError {}

/// `killGrace`: how long a command gets between SIGTERM and SIGKILL when its context ends, in milliseconds.
static KILL_GRACE_MS: AtomicU64 = AtomicU64::new(3000);

fn kill_grace() -> Duration {
    Duration::from_millis(KILL_GRACE_MS.load(Ordering::Relaxed))
}

/// Changes the time between SIGTERM and SIGKILL, for tests.
#[doc(hidden)]
pub fn set_kill_grace(d: Duration) {
    KILL_GRACE_MS.store(d.as_millis() as u64, Ordering::Relaxed);
}

/// `Run`: starts the command of the policy inside the sandbox and waits for it. It returns the exit status of the
/// command (128+n when a signal n ended it). A [`RunError::Setup`] means that the sandbox could not be applied and
/// nothing ran. When the context ends, the process group of the command gets SIGTERM, then SIGKILL.
pub fn run(ctx: &Context, p: &Policy, io: Io) -> Result<i32, RunError> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        unix::run(ctx, p, io)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (ctx, p, io);
        Err(RunError::Setup(available(Net::Open).unwrap_err()))
    }
}

/// `Available`: whether this machine can apply the sandbox for the network mode, and if not, why.
pub fn available(net: Net) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        linux::available(net)
    }
    #[cfg(target_os = "macos")]
    {
        darwin::available(net)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = net;
        Err(format!(
            "the sandbox is not implemented for {}; run in WSL2, use --container, or pass --sandbox=off",
            std::env::consts::OS
        ))
    }
}

/// `Describe`: which restrictions are in force on this machine, for diagnostics.
pub fn describe() -> String {
    #[cfg(target_os = "linux")]
    {
        linux::describe()
    }
    #[cfg(target_os = "macos")]
    {
        darwin::describe()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        format!("{}: {}", std::env::consts::OS, available(Net::Open).unwrap_err())
    }
}

/// Applies the policy and runs its command when this process was started as the helper of [`run`], and returns
/// otherwise. Call it first in `main`, before any thread starts: the restrictions must be applied by the thread that
/// execs the command. It only acts when the process has exactly the argument [`HELPER_ARG`].
pub fn maybe_helper() {
    let mut args = std::env::args_os();
    if args.len() == 2 && args.nth(1).is_some_and(|a| a == HELPER_ARG) {
        #[cfg(target_os = "linux")]
        linux::helper_main();
    }
}

/// `filepath.Clean` of a slash-separated path: the shortest path with the same meaning, by lexical processing only.
pub(crate) fn go_clean(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// `cleanPaths`: the paths cleaned, with symlinks resolved when the path exists, because the kernel rules attach to
/// the real location, without duplicates and without empty ones.
pub(crate) fn clean_paths(input: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in input {
        if s.is_empty() {
            continue;
        }
        let mut c = go_clean(s);
        if let Ok(r) = std::fs::canonicalize(&c)
            && let Some(r) = r.to_str()
        {
            c = r.to_string();
        }
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}
