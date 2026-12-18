//! Landlock (landlock_linux.go).

use std::ffi::CString;
use std::io;

use super::super::plain::errno_text;
use super::super::{Net, Policy, clean_paths};

// Filesystem access rights of Landlock, by the ABI that introduced them.
const FS_EXECUTE: u64 = 1 << 0;
const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
const FS_REMOVE_DIR: u64 = 1 << 4;
const FS_REMOVE_FILE: u64 = 1 << 5;
const FS_MAKE_CHAR: u64 = 1 << 6;
const FS_MAKE_DIR: u64 = 1 << 7;
const FS_MAKE_REG: u64 = 1 << 8;
const FS_MAKE_SOCK: u64 = 1 << 9;
const FS_MAKE_FIFO: u64 = 1 << 10;
const FS_MAKE_BLOCK: u64 = 1 << 11;
const FS_MAKE_SYM: u64 = 1 << 12;
const FS_REFER: u64 = 1 << 13; // ABI 2
const FS_TRUNCATE: u64 = 1 << 14; // ABI 3
const FS_IOCTL_DEV: u64 = 1 << 15; // ABI 5
const FS_RESOLVE_UNIX: u64 = 1 << 16; // ABI 9: connect to a pathname unix socket

const NET_CONNECT_TCP: u64 = 1 << 1; // ABI 4

const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0; // ABI 6
const SCOPE_SIGNAL: u64 = 1 << 1; // ABI 6

const CREATE_RULESET_VERSION: libc::c_uint = 1 << 0;
const RULE_PATH_BENEATH: libc::c_int = 1;
const RULE_NET_PORT: libc::c_int = 2;

const FS_RIGHTS_READ_ONLY: u64 = FS_READ_FILE | FS_READ_DIR;
const FS_RIGHTS_FILE_ONLY: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE | FS_IOCTL_DEV;

/// `struct landlock_ruleset_attr`.
#[repr(C)]
struct RulesetAttr {
    handled_fs: u64,
    handled_net: u64,
    scoped: u64,
}

/// `struct landlock_path_beneath_attr`, which the kernel declares packed.
#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// `struct landlock_net_port_attr`.
#[repr(C, packed)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

fn errno() -> io::Error {
    io::Error::last_os_error()
}

/// `landlockABI`: the highest Landlock ABI that the kernel supports, or why there is none.
pub(in crate::sandbox) fn landlock_abi() -> Result<i64, String> {
    // SAFETY: the version query takes no attribute
    let v = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if v < 0 {
        let e = errno();
        return Err(match e.raw_os_error() {
            Some(libc::ENOSYS) => "the kernel has no Landlock (needs Linux 5.13 or newer)".to_string(),
            Some(libc::EOPNOTSUPP) => {
                "the kernel has Landlock built in but disabled (boot with lsm=landlock,...)".to_string()
            }
            _ => format!("landlock is unavailable: {}", errno_text(&e)),
        });
    }
    // A c_long, which is 32 bits wide on 32-bit targets
    #[allow(clippy::useless_conversion)]
    Ok(i64::from(v))
}

fn fs_handled(abi: i64) -> u64 {
    let mut h = FS_EXECUTE
        | FS_WRITE_FILE
        | FS_READ_FILE
        | FS_READ_DIR
        | FS_REMOVE_DIR
        | FS_REMOVE_FILE
        | FS_MAKE_CHAR
        | FS_MAKE_DIR
        | FS_MAKE_REG
        | FS_MAKE_SOCK
        | FS_MAKE_FIFO
        | FS_MAKE_BLOCK
        | FS_MAKE_SYM;
    if abi >= 2 {
        h |= FS_REFER;
    }
    if abi >= 3 {
        h |= FS_TRUNCATE;
    }
    if abi >= 5 {
        h |= FS_IOCTL_DEV;
    }
    if abi >= 9 {
        h |= FS_RESOLVE_UNIX;
    }
    h
}

/// Closes the descriptor when it goes out of scope.
struct Fd(libc::c_int);

impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned here
        unsafe { libc::close(self.0) };
    }
}

/// `applyLandlock`: restricts the calling thread (and so the process it execs) to the paths of the policy.
pub(super) fn apply_landlock(p: &Policy, abi: i64) -> Result<(), String> {
    if abi < 1 {
        return Err("no Landlock".to_string());
    }
    let mut attr = RulesetAttr { handled_fs: fs_handled(abi), handled_net: 0, scoped: 0 };
    let mut size = 8usize;
    if p.net == Net::Proxy {
        if abi < 4 {
            return Err(format!("--net=proxy needs Landlock ABI 4 (Linux 6.7), this kernel has ABI {abi}"));
        }
        attr.handled_net = NET_CONNECT_TCP;
    }
    if abi >= 4 {
        size = 16;
    }
    if abi >= 6 {
        attr.scoped = SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL;
        size = 24;
    }
    // SAFETY: the attribute lives for the call and `size` covers the fields that this ABI knows
    let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const RulesetAttr, size, 0u32) };
    if fd < 0 {
        return Err(format!("landlock_create_ruleset: {}", errno_text(&errno())));
    }
    let rs = Fd(fd as libc::c_int);

    let handled = attr.handled_fs;
    let add = |path: &str, rights: u64| -> Result<(), String> {
        let Ok(c) = CString::new(path) else { return Ok(()) };
        // SAFETY: a path open of a valid C string
        let pfd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if pfd < 0 {
            let e = errno();
            if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::EACCES | libc::ELOOP)) {
                return Ok(()); // nothing to allow
            }
            return Err(format!("open {path}: {}", errno_text(&e)));
        }
        let pfd = Fd(pfd);
        // SAFETY: fstat into a zeroed struct
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(pfd.0, &mut st) } < 0 {
            return Err(errno_text(&errno()));
        }
        let mut rights = rights & handled;
        if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
            rights &= FS_RIGHTS_FILE_ONLY;
        }
        if rights == 0 {
            return Ok(());
        }
        let pb = PathBeneathAttr { allowed_access: rights, parent_fd: pfd.0 };
        // SAFETY: the attribute lives for the call
        let r = unsafe {
            libc::syscall(libc::SYS_landlock_add_rule, rs.0, RULE_PATH_BENEATH, &pb as *const PathBeneathAttr, 0u32)
        };
        if r < 0 {
            return Err(format!("landlock_add_rule {path}: {}", errno_text(&errno())));
        }
        Ok(())
    };

    for s in clean_paths(&p.exec) {
        add(&s, FS_RIGHTS_READ_ONLY | FS_EXECUTE)?;
    }
    for s in clean_paths(&p.read) {
        add(&s, FS_RIGHTS_READ_ONLY)?;
    }
    for s in clean_paths(&p.write) {
        // everything the ABI handles, which includes executing, creating sockets and connecting to them
        add(&s, handled)?;
    }
    if p.net == Net::Proxy {
        for port in &p.connect_ports {
            let na = NetPortAttr { allowed_access: NET_CONNECT_TCP, port: u64::from(*port) };
            // SAFETY: the attribute lives for the call
            let r = unsafe {
                libc::syscall(libc::SYS_landlock_add_rule, rs.0, RULE_NET_PORT, &na as *const NetPortAttr, 0u32)
            };
            if r < 0 {
                return Err(format!("landlock_add_rule port {port}: {}", errno_text(&errno())));
            }
        }
    }
    // SAFETY: restricts this thread with the ruleset
    if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, rs.0, 0u32) } < 0 {
        return Err(format!("landlock_restrict_self: {}", errno_text(&errno())));
    }
    Ok(())
}
