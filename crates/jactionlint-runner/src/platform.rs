//! Where a job's programs run (`internal/runner/platform.go`): this machine, or the operating system and architecture
//! of its container. It uses Go's names (linux, amd64), as `docker --platform` and `docker image inspect` do.
//!
//! `imagePlatform`, which asks the container engine, goes with the engine.

use std::fmt;

use jactionlint_core::gofmt::{go_quote, go_to_lower, go_to_upper};

/// `platform`: an operating system and an architecture, with Go's names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Platform {
    pub os: String,
    pub arch: String,
}

impl Platform {
    pub fn new(os: impl Into<String>, arch: impl Into<String>) -> Platform {
        Platform { os: os.into(), arch: arch.into() }
    }

    /// `runnerOS`: `runner.os` and `RUNNER_OS`: Linux, macOS, Windows.
    pub fn runner_os(&self) -> String {
        match self.os.as_str() {
            "linux" => "Linux".to_string(),
            "darwin" => "macOS".to_string(),
            "windows" => "Windows".to_string(),
            o => o.to_string(),
        }
    }

    /// `runnerArch`: `runner.arch` and `RUNNER_ARCH`: X64, ARM64, X86, ARM.
    pub fn runner_arch(&self) -> String {
        match self.arch.as_str() {
            "amd64" => "X64".to_string(),
            "arm64" => "ARM64".to_string(),
            "386" => "X86".to_string(),
            "arm" => "ARM".to_string(),
            a => go_to_upper(a),
        }
    }

    /// `nodeOS`: the name of the operating system in the file names of nodejs.org (node-v24.0.0-linux-x64.tar.gz).
    pub fn node_os(&self) -> String {
        self.os.clone()
    }

    /// `nodeArch`: the name of the architecture in the file names of nodejs.org.
    pub fn node_arch(&self) -> String {
        match self.arch.as_str() {
            "amd64" => "x64".to_string(),
            "386" => "x86".to_string(),
            "arm" => "armv7l".to_string(),
            a => a.to_string(),
        }
    }
}

/// `String`: the name of the platform's tool cache, as the host's is named: linux-amd64.
impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.os, self.arch)
    }
}

/// `hostPlatform`: this machine, with the names of Go's `runtime.GOOS` and `runtime.GOARCH`.
pub fn host_platform() -> Platform {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "powerpc" => "ppc",
        "powerpc64" if cfg!(target_endian = "little") => "ppc64le",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        "mips" if cfg!(target_endian = "little") => "mipsle",
        "mips64" if cfg!(target_endian = "little") => "mips64le",
        a => a,
    };
    Platform::new(os, arch)
}

/// The other names of architectures that docker normalizes (containerd's platforms package).
fn arch_alias(a: &str) -> Option<&'static str> {
    Some(match a {
        "x86_64" | "x86-64" => "amd64",
        "aarch64" => "arm64",
        "armhf" | "armel" => "arm",
        "i386" => "386",
        _ => return None,
    })
}

/// `parsePlatform` reads os/arch[/variant] (linux/amd64, linux/arm64/v8, linux/arm/v7), with the architecture
/// aliases that docker accepts (x86_64, aarch64). The variant is dropped: Node.js and the runner context only tell
/// architectures apart.
pub fn parse_platform(s: &str) -> Result<Platform, String> {
    let lower = go_to_lower(s.trim());
    let parts: Vec<&str> = lower.split('/').collect();
    if parts.len() < 2 || parts.len() > 3 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(format!("the platform {} is not os/arch[/variant], such as linux/amd64", go_quote(s)));
    }
    let arch = arch_alias(parts[1]).unwrap_or(parts[1]);
    Ok(Platform::new(parts[0], arch))
}

/// `runBoolFlags`: the options of docker run and podman run that take no value.
pub const RUN_BOOL_FLAGS: &[&str] = &[
    "--detach",
    "-d",
    "--init",
    "--interactive",
    "-i",
    "--tty",
    "-t",
    "--privileged",
    "--publish-all",
    "-P",
    "--read-only",
    "--rm",
    "--sig-proxy",
    "--no-healthcheck",
    "--oom-kill-disable",
    "--disable-content-trust",
    "--quiet",
    "-q",
    "--help",
    "--replace",
    "--http-proxy",
    "--read-only-tmpfs",
    "--rmi",
    "--env-host",
    "--no-hosts",
    "--passwd",
    "--unsetenv-all",
    "--rootfs",
    "--tls-verify",
];

/// `optionPlatform`: the value of the last `--platform` in container options, as docker run reads it, or "". The
/// value of another option, such as `--label --platform=x`, is skipped: every docker run option takes a value except
/// the boolean ones in [`RUN_BOOL_FLAGS`].
pub fn option_platform<S: AsRef<str>>(opts: &[S]) -> String {
    let mut p = String::new();
    let mut i = 0;
    while i < opts.len() {
        let w = opts[i].as_ref();
        i += 1;
        if !w.starts_with('-') || w == "-" || w == "--" {
            continue;
        }
        if let Some(v) = w.strip_prefix("--platform=") {
            p = v.to_string();
            continue;
        }
        if w.contains('=') || RUN_BOOL_FLAGS.contains(&w) {
            continue;
        }
        if !w.starts_with("--") && w.len() > 2 {
            // short flags put together (-it) or a short flag glued to its value (-eFOO=1): no separate value follows
            continue;
        }
        if i < opts.len() {
            if w == "--platform" {
                p = opts[i].as_ref().to_string();
            }
            i += 1; // the value of this option
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestOptionPlatform`.
    #[test]
    fn option_platform_cases() {
        for (opts, want) in [
            ("", ""),
            ("--cpus 2", ""),
            ("--platform linux/arm64", "linux/arm64"),
            ("--platform=linux/arm64", "linux/arm64"),
            ("--platform linux/amd64 --platform=linux/arm64", "linux/arm64"),
            ("--platform", ""),
            ("--label --platform=linux/arm64", ""),
            ("-l --platform linux/arm64", ""),
            ("--label=x --platform linux/arm64", "linux/arm64"),
            ("--init --platform linux/arm64", "linux/arm64"),
            ("-it --platform linux/arm64", "linux/arm64"),
            ("--label --platform --platform linux/arm64", "linux/arm64"),
            ("--passwd --platform=linux/arm64", "linux/arm64"),
            ("--unsetenv-all --platform linux/arm64", "linux/arm64"),
        ] {
            let words: Vec<&str> = opts.split_whitespace().collect();
            assert_eq!(option_platform(&words), want, "option_platform({opts:?})");
        }
    }

    /// `TestParsePlatform`.
    #[test]
    fn parse_platform_cases() {
        for (input, os, arch) in [
            ("linux/amd64", "linux", "amd64"),
            ("linux/arm64/v8", "linux", "arm64"),
            (" Linux/ARM/v7\n", "linux", "arm"),
            ("linux/x86_64", "linux", "amd64"),
            ("linux/aarch64", "linux", "arm64"),
            ("linux/i386", "linux", "386"),
        ] {
            assert_eq!(parse_platform(input), Ok(Platform::new(os, arch)), "parse_platform({input:?})");
        }
        for bad in ["", "linux", "linux/", "a/b/c/d"] {
            assert!(parse_platform(bad).is_err(), "parse_platform({bad:?}) accepted it");
        }
        assert_eq!(
            parse_platform("linux").unwrap_err(),
            r#"the platform "linux" is not os/arch[/variant], such as linux/amd64"#
        );
        for ((os, arch), want) in [
            (("linux", "amd64"), ["Linux", "X64", "x64"]),
            (("linux", "arm64"), ["Linux", "ARM64", "arm64"]),
            (("linux", "arm"), ["Linux", "ARM", "armv7l"]),
            (("darwin", "arm64"), ["macOS", "ARM64", "arm64"]),
            (("linux", "s390x"), ["Linux", "S390X", "s390x"]),
        ] {
            let p = Platform::new(os, arch);
            assert_eq!([p.runner_os(), p.runner_arch(), p.node_arch()], want, "{p}");
        }
        assert_eq!(Platform::new("linux", "amd64").to_string(), "linux-amd64");
    }

    #[test]
    fn host_platform_uses_go_names() {
        let h = host_platform();
        assert!(!h.os.is_empty() && !h.arch.is_empty());
        assert_ne!(h.os, "macos");
        assert!(!["x86_64", "aarch64"].contains(&h.arch.as_str()), "{h}");
    }
}
