//! The shells of `run:` steps (shell.go) and the operating systems of `runs-on` labels (hostos.go).

/// `shellSpec`: a resolved `shell:` of a run step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShellSpec {
    /// With {0} still in place.
    pub argv: Vec<String>,
    /// The extension of the script file.
    pub ext: String,
    /// What wraps the script (PowerShell needs it to stop on errors and to return the exit code).
    pub prelude: String,
    pub postlude: String,
}

/// `resolveShell`: maps the `shell:` value of a step to the command that runs its script, like the hosted runner
/// does. An empty value is bash when the machine has it and sh otherwise. Any other value is a command line with
/// {0}. `look_path` finds a program on the PATH of the step.
pub fn resolve_shell(shell: &str, look_path: &dyn Fn(&str) -> bool) -> Result<ShellSpec, String> {
    let s = crate::util::trim_space(shell);
    let spec = |argv: &[&str], ext: &str| ShellSpec {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        ext: ext.to_string(),
        ..ShellSpec::default()
    };
    match s {
        "" => {
            if look_path("bash") {
                resolve_shell("bash", look_path)
            } else {
                resolve_shell("sh", look_path)
            }
        }
        "bash" => Ok(spec(&["bash", "--noprofile", "--norc", "-eo", "pipefail", "{0}"], ".sh")),
        "sh" => Ok(spec(&["sh", "-e", "{0}"], ".sh")),
        "python" => Ok(spec(&["python", "{0}"], ".py")),
        "pwsh" | "powershell" => Ok(ShellSpec {
            prelude: "$ErrorActionPreference = 'stop'\n".to_string(),
            postlude: "\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) { exit $LASTEXITCODE }\n".to_string(),
            ..spec(&[s, "-command", ". '{0}'"], ".ps1")
        }),
        "cmd" => {
            if !cfg!(windows) {
                return Err("shell cmd only exists on Windows".to_string());
            }
            Ok(spec(&["cmd", "/D", "/E:ON", "/V:OFF", "/S", "/C", "CALL \"{0}\""], ".cmd"))
        }
        _ => {
            let fields = crate::util::fields(s);
            if fields.len() < 2 || !s.contains("{0}") {
                return Err(format!(
                    "shell {} must be bash, sh, python, pwsh, powershell, cmd, or a command line with {{0}} for the script file",
                    jactionlint_core::gofmt::go_quote(s)
                ));
            }
            Ok(spec(&fields, ".sh"))
        }
    }
}

impl ShellSpec {
    /// `command`: the command line with the script in place of {0}.
    pub fn command(&self, script: &str) -> Vec<String> {
        self.argv.iter().map(|a| a.replace("{0}", script)).collect()
    }
}

/// `onPath`: whether a program is in one of the directories (`exec.LookPath` of `dir/name`).
pub fn on_path(path: &[String], name: &str) -> bool {
    path.iter().any(|d| is_executable(&format!("{d}/{name}")))
}

/// Whether the file exists and can be executed (`exec.LookPath` of a path with a slash).
pub(crate) fn is_executable(p: &str) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    if m.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `labelOS`: the operating system a runs-on label stands for ("linux", "darwin", "windows"), or "" when the label
/// says nothing about it (custom labels, self-hosted, groups).
pub fn label_os(label: &str) -> &'static str {
    let l = crate::util::lower(crate::util::trim_space(label));
    if ["ubuntu", "linux", "debian", "alpine", "fedora", "centos"].iter().any(|p| l.starts_with(p)) {
        "linux"
    } else if l.starts_with("macos") || l == "osx" {
        "darwin"
    } else if l.starts_with("windows") {
        "windows"
    } else {
        ""
    }
}

/// `targetOS`: the OS the job needs according to its labels ("" when they do not say).
pub fn target_os(labels: &[String]) -> &'static str {
    labels.iter().map(|l| label_os(l)).find(|o| !o.is_empty()).unwrap_or("")
}

/// `hostName`.
pub fn host_name(os: &str) -> &'static str {
    match os {
        "linux" => "Linux",
        "darwin" => "macOS",
        "windows" => "Windows",
        _ => "",
    }
}

/// `hostOS`: this machine's OS family as the labels use it.
pub fn host_os() -> String {
    crate::platform::host_platform().os
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TestResolveShell
    #[test]
    fn test_resolve_shell() {
        let cases: &[(&str, &[&str], &str, bool)] = &[
            ("", &["bash"], "bash --noprofile --norc -eo pipefail S", false),
            ("", &[], "sh -e S", false),
            ("bash", &[], "bash --noprofile --norc -eo pipefail S", false),
            ("sh", &[], "sh -e S", false),
            ("python", &[], "python S", false),
            ("pwsh", &[], "pwsh -command . 'S'", false),
            ("bash {0}", &[], "bash S", false),
            ("perl -w {0}", &[], "perl -w S", false),
            ("zsh", &[], "", true),
            ("bash -x", &[], "", true),
        ];
        for (shell, have, want, want_err) in cases {
            let look = |n: &str| have.contains(&n);
            match resolve_shell(shell, &look) {
                Err(e) => assert!(want_err, "{shell:?}: err = {e}"),
                Ok(spec) => {
                    assert!(!want_err, "{shell:?}: no error");
                    assert_eq!(spec.command("S").join(" "), *want, "{shell:?}");
                }
            }
        }
    }

    /// TestTargetOS
    #[test]
    fn test_target_os() {
        for (i, want) in [
            ("ubuntu-latest", "linux"),
            ("ubuntu-24.04-arm", "linux"),
            ("macos-14", "darwin"),
            ("macos-latest", "darwin"),
            ("windows-2022", "windows"),
            ("self-hosted", ""),
            ("my-runner", ""),
            ("", ""),
        ] {
            assert_eq!(label_os(i), want, "labelOS({i:?})");
        }
        let l: Vec<String> = ["self-hosted", "macOS", "ARM64"].iter().map(|s| s.to_string()).collect();
        assert_eq!(target_os(&l), "darwin");
    }
}
