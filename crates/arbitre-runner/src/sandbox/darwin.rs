//! The macOS backend: Seatbelt through sandbox-exec (sandbox_darwin.go).

use std::process::Command;

use super::plain::set_env;
use super::seatbelt::seatbelt_profile;
use super::unix::{Launch, private_temp_dir};
use super::{Net, Policy};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// `Available`: whether this machine can apply the sandbox, and if not, why.
pub(super) fn available(_net: Net) -> Result<(), String> {
    if std::fs::metadata(SANDBOX_EXEC).is_err() {
        return Err(format!("{SANDBOX_EXEC} is missing; the macOS sandbox needs it"));
    }
    probe()
}

/// Whether `sandbox-exec` can apply a profile here. A process that is already sandboxed (a Nix build on macOS, say)
/// cannot nest another one: `sandbox_apply` fails with "Operation not permitted". The probe applies the same profile
/// `prepare` does, since a trivial `(allow default)` one is accepted where the real one is not. Cached.
fn probe() -> Result<(), String> {
    static PROBE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    PROBE
        .get_or_init(|| {
            let dir = private_temp_dir("arbitre-seatbelt-probe-")?;
            let result = (|| {
                let profile = dir.join("profile.sb");
                std::fs::write(&profile, seatbelt_profile(&Policy::default())).map_err(|e| e.to_string())?;
                let out = Command::new(SANDBOX_EXEC)
                    .arg("-f")
                    .arg(&profile)
                    .arg("/usr/bin/true")
                    .output()
                    .map_err(|e| format!("cannot run {SANDBOX_EXEC}: {e}"))?;
                if out.status.success() {
                    Ok(())
                } else {
                    let err = String::from_utf8_lossy(&out.stderr);
                    Err(format!(
                        "{SANDBOX_EXEC} cannot apply a profile here ({}): {}; is this process already sandboxed?",
                        out.status,
                        err.trim()
                    ))
                }
            })();
            let _ = std::fs::remove_dir_all(&dir);
            result
        })
        .clone()
}

/// `Describe`: which restrictions are in force on this machine, for diagnostics.
pub(super) fn describe() -> String {
    match available(Net::Open) {
        Err(e) => format!("macOS: {e}"),
        Ok(()) => "macOS: Seatbelt (sandbox-exec)".to_string(),
    }
}

/// `prepare`: sandbox-exec with the profile of the policy in a temporary file.
pub(super) fn prepare(p: &Policy) -> Result<Launch, String> {
    available(p.net)?;
    let dir = private_temp_dir("arbitre-seatbelt-")?;
    let profile = dir.join("profile.sb");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let written =
        opts.open(&profile).and_then(|mut f| std::io::Write::write_all(&mut f, seatbelt_profile(p).as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.to_string());
    }
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-f").arg(&profile).args(&p.argv);
    set_env(&mut cmd, &p.env);
    if !p.dir.is_empty() {
        cmd.current_dir(&p.dir);
    }
    Ok(Launch { cmd, after_start: Vec::new(), status: Box::new(String::new), cleanup: Some(dir) })
}
