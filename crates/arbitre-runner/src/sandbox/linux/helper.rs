//! The helper that applies a policy and runs the command (helper_linux.go).

use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;

use super::super::parse_policy;
use super::super::plain::errno_text;
use super::landlock::{apply_landlock, landlock_abi};

/// The descriptors that the runner passes to the helper: the policy and the status.
const POLICY_FD: i32 = 3;
const STATUS_FD: i32 = 4;

/// The exit status of the helper when it could not apply the policy; the reason is written to the status descriptor.
const HELPER_FAILED: i32 = 125;

fn fail(msg: String) -> ! {
    // SAFETY: the runner gave the helper the status pipe as descriptor 4, which nothing else in this process owns
    let mut status = unsafe { File::from_raw_fd(STATUS_FD) };
    let _ = status.write_all(msg.as_bytes());
    std::process::exit(HELPER_FAILED);
}

fn errno() -> String {
    errno_text(&std::io::Error::last_os_error())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use super::seccomp::apply_seccomp;

/// `applySeccomp` on the other architectures.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn apply_seccomp(_net: super::super::Net) -> Result<(), String> {
    Err("the sandbox supports Linux on amd64 and arm64 only".to_string())
}

/// `lookPath`: the program in the PATH of `env` (not of this process). Only absolute directories count.
fn look_path(name: &str, env: &[String]) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    if name.contains('/') {
        return Ok(name.to_string());
    }
    let mut path_var = "";
    for kv in env {
        if let Some(v) = kv.strip_prefix("PATH=") {
            path_var = v;
        }
    }
    for dir in path_var.split(':') {
        if dir.is_empty() || !dir.starts_with('/') {
            continue;
        }
        let c = format!("{dir}/{name}");
        if let Ok(m) = std::fs::metadata(&c)
            && !m.is_dir()
            && m.permissions().mode() & 0o111 != 0
        {
            return Ok(c);
        }
    }
    Err(format!("{name}: command not found in PATH"))
}

/// `helperMain`: reads the policy, applies it and executes the command. It does not return.
pub(in crate::sandbox) fn helper_main() -> ! {
    // closing the status descriptor at exec tells the runner that the command started
    // SAFETY: fcntl on a descriptor number
    unsafe { libc::fcntl(STATUS_FD, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: the runner gave the helper the policy pipe as descriptor 3, which nothing else in this process owns
    let pol = unsafe { File::from_raw_fd(POLICY_FD) };
    let mut raw = Vec::new();
    if let Err(e) = pol.take(4 << 20).read_to_end(&mut raw) {
        fail(format!("could not read the sandbox policy: {e}"));
    }
    let mut p = parse_policy(&raw).unwrap_or_else(|e| fail(e));
    // SAFETY: prctl with integer arguments
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) } < 0 {
        fail(format!("prctl(PR_SET_PDEATHSIG): {}", errno()));
    }
    if !p.dir.is_empty()
        && let Err(e) = std::env::set_current_dir(&p.dir)
    {
        fail(format!("cannot enter the working directory: chdir {}: {}", p.dir, errno_text(&e)));
    }
    let path = look_path(&p.argv[0], &p.env).unwrap_or_else(|e| fail(e));

    let abi = landlock_abi().unwrap_or_else(|e| fail(e));
    // The process can read its own /proc entry; entries of other processes (their environ) stay closed.
    p.read.push(format!("/proc/{}", std::process::id()));
    // SAFETY: prctl with integer arguments
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } < 0 {
        fail(format!("prctl(PR_SET_NO_NEW_PRIVS): {}", errno()));
    }
    if let Err(e) = apply_landlock(&p, abi) {
        fail(e);
    }
    if let Err(e) = apply_seccomp(p.net) {
        fail(e);
    }
    let cstrings = |v: &[String]| v.iter().map(|s| CString::new(s.as_bytes())).collect::<Result<Vec<_>, _>>();
    let (Ok(cpath), Ok(argv), Ok(envp)) = (CString::new(path.as_bytes()), cstrings(&p.argv), cstrings(&p.env)) else {
        fail(format!("cannot execute {path}: invalid argument"));
    };
    let mut argv_p: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    argv_p.push(std::ptr::null());
    let mut envp_p: Vec<*const libc::c_char> = envp.iter().map(|s| s.as_ptr()).collect();
    envp_p.push(std::ptr::null());
    // SAFETY: NUL-terminated arrays of C strings that outlive the call
    unsafe { libc::execve(cpath.as_ptr(), argv_p.as_ptr(), envp_p.as_ptr()) };
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EACCES) {
        fail(format!(
            "cannot execute {path}: permission denied (the sandbox only lets a step run programs from the system directories, its PATH and the workspace)"
        ));
    }
    fail(format!("cannot execute {path}: {}", errno_text(&e)));
}
