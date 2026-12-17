//! The Linux backend: Landlock and seccomp, applied by the program itself started again as a helper
//! (sandbox_linux.go, helper_linux.go, landlock_linux.go, seccomp_*.go).

mod helper;
mod landlock;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(super) mod seccomp;

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::Command;

pub(super) use helper::helper_main;
pub(super) use landlock::landlock_abi;

use super::unix::Launch;
use super::{HELPER_ARG, Net, Policy};

/// The architecture as Go names it (`GOARCH`).
fn goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        a => a,
    }
}

/// `Available`: whether this machine can apply the sandbox for the network mode, and if not, why.
pub(super) fn available(net: Net) -> Result<(), String> {
    if !matches!(std::env::consts::ARCH, "x86_64" | "aarch64") {
        return Err(format!("the sandbox supports Linux on amd64 and arm64 only, not {}", goarch()));
    }
    let abi = landlock_abi()?;
    if net == Net::Proxy && abi < 4 {
        return Err(format!(
            "--net=proxy needs Landlock ABI 4 (Linux 6.7 or newer); this kernel has ABI {abi}. Use --net=open or --net=none"
        ));
    }
    Ok(())
}

/// `Describe`: which restrictions are in force on this machine, for diagnostics.
pub(super) fn describe() -> String {
    let abi = match landlock_abi() {
        Ok(abi) => abi,
        Err(e) => return format!("Linux: {e}"),
    };
    let mut notes = Vec::new();
    if abi < 4 {
        notes.push("no --net=proxy (needs ABI 4)");
    }
    if abi < 9 {
        notes.push("connecting to unix sockets in allowed directories is not restricted (needs ABI 9)");
    }
    if abi < 6 {
        notes.push("signals to and abstract unix sockets of other processes are not restricted (needs ABI 6)");
    }
    let mut s = format!("Linux: Landlock ABI {abi}, seccomp-bpf");
    if !notes.is_empty() {
        s.push_str("; ");
        s.push_str(&notes.join("; "));
    }
    s
}

/// `prepare`: the helper started with the policy on descriptor 3 and the status pipe on descriptor 4.
pub(super) fn prepare(p: &Policy) -> Result<Launch, String> {
    available(p.net)?;
    let body = p.clone().marshal();
    let (pol_r, mut pol_w) = std::io::pipe().map_err(|e| e.to_string())?;
    let (mut st_r, st_w) = std::io::pipe().map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("sandbox-policy".to_string())
        .spawn(move || {
            let _ = pol_w.write_all(&body);
        })
        .map_err(|e| e.to_string())?;
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg(HELPER_ARG);
    // the helper needs no environment; the command gets the one of the policy
    cmd.env_clear();
    let (pol_fd, st_fd) = (pol_r.as_raw_fd(), st_w.as_raw_fd());
    // SAFETY: the closure runs in the child between fork and exec and only calls fcntl and dup2, which are
    // async-signal-safe. The descriptors are moved out of the way first, so that neither is overwritten by the other.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, move || {
            let a = libc::fcntl(pol_fd, libc::F_DUPFD_CLOEXEC, 10);
            let b = libc::fcntl(st_fd, libc::F_DUPFD_CLOEXEC, 10);
            if a < 0 || b < 0 || libc::dup2(a, 3) < 0 || libc::dup2(b, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(a);
            libc::close(b);
            Ok(())
        });
    }
    Ok(Launch {
        cmd,
        after_start: vec![Box::new(pol_r), Box::new(st_w)],
        status: Box::new(move || {
            let mut b = Vec::new();
            let _ = (&mut st_r).take(64 << 10).read_to_end(&mut b);
            String::from_utf8_lossy(&b).trim().to_string()
        }),
        cleanup: None,
    })
}
