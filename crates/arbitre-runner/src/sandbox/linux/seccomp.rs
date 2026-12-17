//! The seccomp filter (seccomp_linux.go, seccomp_amd64.go, seccomp_arm64.go). A classic BPF program that the kernel
//! runs on every system call of the step. It only denies: a call that no rule names is allowed, so a new kernel
//! feature is not broken, and Landlock carries the filesystem policy.

use std::collections::BTreeMap;

use super::super::Net;
use super::super::plain::errno_text;

/// `struct sock_filter`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SockFilter {
    pub(crate) code: u16,
    pub(crate) jt: u8,
    pub(crate) jf: u8,
    pub(crate) k: u32,
}

pub(crate) const BPF_LD: u16 = 0x00;
pub(crate) const BPF_W: u16 = 0x00;
pub(crate) const BPF_ABS: u16 = 0x20;
pub(crate) const BPF_ALU: u16 = 0x04;
pub(crate) const BPF_AND: u16 = 0x50;
pub(crate) const BPF_JMP: u16 = 0x05;
pub(crate) const BPF_JEQ: u16 = 0x10;
pub(crate) const BPF_JSET: u16 = 0x40;
pub(crate) const BPF_K: u16 = 0x00;
pub(crate) const BPF_RET: u16 = 0x06;

pub(crate) const SECCOMP_RET_ALLOW: u32 = 0x7fff0000;
pub(crate) const SECCOMP_RET_KILL: u32 = 0x80000000; // SECCOMP_RET_KILL_PROCESS
pub(crate) const SECCOMP_RET_ERRNO: u32 = 0x00050000;

const OFF_NR: u32 = 0; // struct seccomp_data: nr
const OFF_ARCH: u32 = 4; // arch
const OFF_ARG0: u32 = 16; // args[0], low 32 bits on little endian
const OFF_ARG1: u32 = 24; // args[1]
const OFF_ARG2: u32 = 32; // args[2]

const SOCK_STREAM: u32 = 1;

#[cfg(target_arch = "x86_64")]
pub(crate) const AUDIT_ARCH: u32 = 0xC000003E; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "x86_64")]
pub(crate) const X32_BIT: u32 = 0x40000000;
#[cfg(target_arch = "aarch64")]
pub(crate) const AUDIT_ARCH: u32 = 0xC00000B7; // AUDIT_ARCH_AARCH64
#[cfg(target_arch = "aarch64")]
pub(crate) const X32_BIT: u32 = 0;

/// `asm`: assembles a BPF program with labels, so that jump distances are computed and checked.
struct Asm {
    ins: Vec<SockFilter>,
    labels: BTreeMap<&'static str, usize>,
    fix: Vec<(usize, &'static str, &'static str)>,
}

impl Asm {
    fn label(&mut self, name: &'static str) {
        self.labels.insert(name, self.ins.len());
    }

    fn push(&mut self, code: u16, k: u32) {
        self.ins.push(SockFilter { code, jt: 0, jf: 0, k });
    }

    fn ld(&mut self, off: u32) {
        self.push(BPF_LD | BPF_W | BPF_ABS, off);
    }

    fn and(&mut self, mask: u32) {
        self.push(BPF_ALU | BPF_AND | BPF_K, mask);
    }

    fn ret(&mut self, v: u32) {
        self.push(BPF_RET | BPF_K, v);
    }

    /// Jumps to `jt` when the accumulator equals `k` and to `jf` otherwise; an empty label falls through.
    fn jeq(&mut self, k: u32, jt: &'static str, jf: &'static str) {
        self.fix.push((self.ins.len(), jt, jf));
        self.push(BPF_JMP | BPF_JEQ | BPF_K, k);
    }

    fn jset(&mut self, k: u32, jt: &'static str, jf: &'static str) {
        self.fix.push((self.ins.len(), jt, jf));
        self.push(BPF_JMP | BPF_JSET | BPF_K, k);
    }

    fn link(mut self) -> Result<Vec<SockFilter>, String> {
        let dist = |labels: &BTreeMap<&str, usize>, at: usize, label: &str| -> Result<u8, String> {
            if label.is_empty() {
                return Ok(0);
            }
            let Some(&to) = labels.get(label) else {
                return Err(format!("seccomp: unknown label {label:?}"));
            };
            let d = to as i64 - (at as i64 + 1);
            if !(0..=255).contains(&d) {
                return Err(format!("seccomp: jump to {label:?} out of range ({d})"));
            }
            Ok(d as u8)
        };
        for &(at, jt, jf) in &self.fix {
            self.ins[at].jt = dist(&self.labels, at, jt)?;
            self.ins[at].jf = dist(&self.labels, at, jf)?;
        }
        Ok(self.ins)
    }
}

/// `SYS_kexec_file_load`, which the libc crate does not have for musl on aarch64: 294, as for glibc.
#[cfg(all(target_arch = "aarch64", target_env = "musl"))]
const SYS_KEXEC_FILE_LOAD: libc::c_long = 294;
#[cfg(not(all(target_arch = "aarch64", target_env = "musl")))]
const SYS_KEXEC_FILE_LOAD: libc::c_long = libc::SYS_kexec_file_load;

/// `deniedSyscalls`: refused with EPERM for every step. They are the ways out of the sandbox that a step could
/// otherwise take, and the ways to read or write another process.
pub(crate) const DENIED_SYSCALLS: &[libc::c_long] = &[
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_pidfd_getfd,
    libc::SYS_kcmp,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_kexec_load,
    SYS_KEXEC_FILE_LOAD,
    libc::SYS_reboot,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_move_mount,
    libc::SYS_open_tree,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_fspick,
    libc::SYS_mount_setattr,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_acct,
    libc::SYS_syslog,
    libc::SYS_sethostname,
    libc::SYS_setdomainname,
];

/// `buildSeccomp`: the filter of a network mode.
pub(crate) fn build_seccomp(net: Net) -> Result<Vec<SockFilter>, String> {
    let mut a = Asm { ins: Vec::new(), labels: BTreeMap::new(), fix: Vec::new() };
    let errno_perm = SECCOMP_RET_ERRNO | libc::EPERM as u32;
    let errno_acces = SECCOMP_RET_ERRNO | libc::EACCES as u32;
    let (af_inet, af_inet6, af_packet) = (libc::AF_INET as u32, libc::AF_INET6 as u32, libc::AF_PACKET as u32);

    // A call made through another ABI would carry other numbers: kill the process.
    a.ld(OFF_ARCH);
    a.jeq(AUDIT_ARCH, "", "kill");
    a.ld(OFF_NR);
    if X32_BIT != 0 {
        a.jset(X32_BIT, "eperm", "");
    }
    for &nr in DENIED_SYSCALLS {
        a.jeq(nr as u32, "eperm", "");
    }
    a.jeq(libc::SYS_socket as u32, "socket", "allow");

    a.label("socket");
    a.ld(OFF_ARG0);
    match net {
        Net::None => {
            a.jeq(af_inet, "eacces", "");
            a.jeq(af_inet6, "eacces", "");
            a.jeq(af_packet, "eacces", "allow");
        }
        Net::Proxy => {
            a.jeq(af_packet, "eacces", "");
            a.jeq(af_inet, "inet", "");
            a.jeq(af_inet6, "inet", "allow");
            a.label("inet");
            // Only TCP: Landlock restricts the connections of TCP sockets and nothing else, so another protocol
            // (UDP, raw, or a stream or packet socket of SCTP, MPTCP or DCCP) would reach any host. The type is in
            // the low nibble of args[1], above it are flags; the protocol is args[2], 0 choosing TCP for a stream.
            a.ld(OFF_ARG1);
            a.and(0xf);
            a.jeq(SOCK_STREAM, "", "eacces");
            a.ld(OFF_ARG2);
            a.jeq(0, "allow", "");
            a.jeq(libc::IPPROTO_TCP as u32, "allow", "eacces");
        }
        Net::Open => a.jeq(af_packet, "eacces", "allow"),
    }

    a.label("allow");
    a.ret(SECCOMP_RET_ALLOW);
    a.label("eperm");
    a.ret(errno_perm);
    a.label("eacces");
    a.ret(errno_acces);
    a.label("kill");
    a.ret(SECCOMP_RET_KILL);
    a.link()
}

/// `struct sock_fprog`.
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

/// `applySeccomp`: installs the filter on the calling thread.
pub(in crate::sandbox) fn apply_seccomp(net: Net) -> Result<(), String> {
    let prog = build_seccomp(net)?;
    let fp = SockFprog { len: prog.len() as u16, filter: prog.as_ptr() };
    // SAFETY: prctl with integer arguments
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } < 0 {
        return Err(format!("prctl(PR_SET_NO_NEW_PRIVS): {}", errno_text(&std::io::Error::last_os_error())));
    }
    // SAFETY: the program lives for the call, and the kernel copies it
    if unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &fp as *const SockFprog) } < 0 {
        return Err(format!("seccomp filter: {}", errno_text(&std::io::Error::last_os_error())));
    }
    Ok(())
}
