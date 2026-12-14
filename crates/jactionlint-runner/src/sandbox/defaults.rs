//! The default policy of a step (defaults.go and the lists of each OS in defaults_*.go).

use super::{Net, POLICY_VERSION, Policy};

/// `Options`: what [`default_policy`] builds a policy from.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The copy of the repository that the step works in; home, temp and tool cache are writable too.
    pub workspace: String,
    pub home: String,
    pub temp: String,
    pub tool_cache: String,
    /// Directories that the caller allows in addition (--allow-write, --allow-read).
    pub extra_write: Vec<String>,
    pub extra_read: Vec<String>,
    /// The directories of the PATH of the step; they are readable and executable.
    pub path_dirs: Vec<String>,
    /// The home directory of the user; it is used to find tool installs that are safe to read.
    pub real_home: String,
    pub net: Net,
    /// The loopback ports that a step may reach with [`Net::Proxy`] (the proxy and the cache service).
    pub connect_ports: Vec<u16>,
}

#[cfg(target_os = "linux")]
mod os {
    /// Read-and-run directories of a Linux system.
    pub const SYSTEM_EXEC: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/opt",
        "/nix",
        "/snap",
        "/etc",
        "/run/systemd/resolve", // where /etc/resolv.conf often points
    ];

    /// Single files and small directories that tools read. /proc is not here as a whole: reading /proc/<pid>/environ
    /// of the user's other processes would defeat the home directory rule.
    pub const SYSTEM_READ: &[&str] = &[
        "/proc/cpuinfo",
        "/proc/meminfo",
        "/proc/stat",
        "/proc/uptime",
        "/proc/loadavg",
        "/proc/version",
        "/proc/filesystems",
        "/proc/sys",
        "/sys/devices/system/cpu",
        "/sys/fs/cgroup",
        "/var/lib/ca-certificates",
        "/var/lib/dpkg/status",
    ];

    /// The character devices every program uses.
    pub const DEVICE_FILES: &[&str] = &[
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/random",
        "/dev/urandom",
        "/dev/tty",
        "/dev/ptmx",
        "/dev/pts",
        "/dev/shm",
    ];

    /// Shared with the host: Landlock cannot give a step a private /tmp (the namespace backend will).
    pub const SHARED_TMP: &[&str] = &["/tmp", "/var/tmp"];
}

#[cfg(target_os = "macos")]
mod os {
    pub const SYSTEM_EXEC: &[&str] = &[
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/Library",
        "/opt",
        "/private/etc",
        "/etc",
        "/private/var/db/timezone",
        "/private/var/db/dyld",
        "/Applications/Xcode.app",
        "/Library/Developer",
    ];

    pub const SYSTEM_READ: &[&str] = &["/private/var/db/mds", "/private/var/db/DetachedSignatures"];

    pub const DEVICE_FILES: &[&str] = &["/dev/null", "/dev/zero", "/dev/tty", "/dev/dtracehelper"];

    /// Shared with the host.
    pub const SHARED_TMP: &[&str] = &["/private/tmp", "/private/var/tmp", "/private/var/folders"];
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod os {
    pub const SYSTEM_EXEC: &[&str] = &[];
    pub const SYSTEM_READ: &[&str] = &[];
    pub const DEVICE_FILES: &[&str] = &[];
    pub const SHARED_TMP: &[&str] = &[];
}

/// `toolRoots`: directories under the real home where version managers keep the tools they install. They hold
/// distributions, not credentials, and the PATH of a step usually points into them.
const TOOL_ROOTS: &[&str] = &[
    ".local/share/mise/installs",
    ".local/share/mise/shims",
    ".local/share/aquaproj-aqua",
    ".asdf/installs",
    ".asdf/shims",
    ".rustup/toolchains",
    ".nvm/versions",
    ".pyenv/versions",
    ".sdkman/candidates",
    ".volta/tools",
];

fn strings(v: &[&str]) -> impl Iterator<Item = String> {
    v.iter().map(|s| s.to_string())
}

/// `filepath.Join` of two parts of a path.
fn join(a: &str, b: &str) -> String {
    super::go_clean(&format!("{a}/{b}"))
}

/// `DefaultPolicy`: the policy of a step. The system directories and the tools on the PATH can be read and run;
/// the workspace, the fake home, the temp directories and the tool cache can be written; the real home and everything
/// else cannot be touched.
pub fn default_policy(o: &Options) -> Policy {
    let mut p =
        Policy { version: POLICY_VERSION, net: o.net, connect_ports: o.connect_ports.clone(), ..Policy::default() };
    p.exec.extend(strings(os::SYSTEM_EXEC));
    p.read.extend(strings(os::SYSTEM_READ));
    p.exec.extend(o.path_dirs.iter().cloned());
    if !o.real_home.is_empty() {
        p.exec.extend(TOOL_ROOTS.iter().map(|rel| join(&o.real_home, rel)));
    }
    p.exec.extend(o.extra_read.iter().cloned());
    p.write.extend(strings(os::DEVICE_FILES));
    p.write.extend([o.workspace.clone(), o.home.clone(), o.temp.clone(), o.tool_cache.clone()]);
    p.write.extend(strings(os::SHARED_TMP));
    p.write.extend(o.extra_write.iter().cloned());
    for list in [&mut p.exec, &mut p.read, &mut p.write] {
        list.retain(|s| !s.is_empty());
    }
    p
}

/// `PathDirs`: the absolute directories of a PATH variable.
pub fn path_dirs(path: &str) -> Vec<String> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    path.split(sep).filter(|d| !d.is_empty() && std::path::Path::new(d).is_absolute()).map(str::to_string).collect()
}
