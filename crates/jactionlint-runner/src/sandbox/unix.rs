//! `Run` on Linux and macOS (run_unix.go).

use std::process::Command;

use super::plain::{Started, errno_text, exit_status};
use super::{Io, POLICY_VERSION, Policy, RunError};
use crate::ctx::Context;

#[cfg(target_os = "linux")]
use super::linux::prepare;

#[cfg(target_os = "macos")]
use super::darwin::prepare;

/// A prepared start of the command inside the sandbox (`launch`), made by `prepare` of each OS.
pub(super) struct Launch {
    pub(super) cmd: Command,
    /// What the parent keeps of the descriptors given to the child; dropped once it has started (`afterStart`).
    pub(super) after_start: Vec<Box<dyn std::any::Any>>,
    /// Blocks until the child has applied the sandbox and started the command, and says why it could not.
    pub(super) status: Box<dyn FnOnce() -> String>,
    /// A directory to remove at the end.
    pub(super) cleanup: Option<std::path::PathBuf>,
}

pub(super) fn run(ctx: &Context, p: &Policy, io: Io) -> Result<i32, RunError> {
    let mut p = p.clone();
    if p.version == 0 {
        p.version = POLICY_VERSION;
    }
    p.validate().map_err(RunError::Setup)?;
    let mut l = prepare(&p).map_err(RunError::Setup)?;
    std::os::unix::process::CommandExt::process_group(&mut l.cmd, 0);
    let started = Started::spawn(&mut l.cmd, io);
    drop(std::mem::take(&mut l.after_start));
    let result = match started {
        Err(e) => Err(RunError::Setup(format!("cannot start the command: {}", errno_text(&e)))),
        Ok(mut s) => {
            let status = std::mem::replace(&mut l.status, Box::new(String::new));
            match s.wait(ctx, status) {
                Ok((_, reason)) if !reason.is_empty() => Err(RunError::Setup(reason)),
                r => exit_status(r.map(|(st, _)| st)),
            }
        }
    };
    if let Some(dir) = l.cleanup.take() {
        let _ = std::fs::remove_dir_all(dir);
    }
    result
}
