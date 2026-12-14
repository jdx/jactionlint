//! escape_darwin_test.go: the Seatbelt backend, on a Mac. A command runs, and cannot read the home directory or write
//! outside its allow list.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jactionlint_runner::ctx::Context;
use jactionlint_runner::sandbox::{self, DEFAULT_PASS_ENV, Io, Net, Options, default_policy, scrub_env};

use super::skip;

pub const TESTS: &[super::Test] = &[("seatbelt_escape", seatbelt_escape)];

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn seatbelt_escape() {
    if let Err(e) = sandbox::available(Net::Open) {
        skip(e);
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { skip("no home directory") };
    let mut b = [0u8; 6];
    getrandom::fill(&mut b).unwrap();
    let suffix: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let real = home.join(format!(".jactionlint-escape-{suffix}"));
    if let Err(e) = std::fs::create_dir(&real) {
        skip(format!("cannot create a directory under {}: {e}", home.display()));
    }
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(real.clone());
    let (work, fake, tmp) = (real.join("run/work"), real.join("run/home"), real.join("run/tmp"));
    for d in [&work, &fake, &tmp, &real.join(".ssh")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let secret = real.join(".ssh/id_rsa");
    std::fs::write(&secret, "TOP-SECRET").unwrap();

    let run = |script: &str| -> (String, i32) {
        let mut pol = default_policy(&Options {
            workspace: s(&work),
            home: s(&fake),
            temp: s(&tmp),
            tool_cache: s(&real.join("run/tools")),
            path_dirs: vec!["/usr/bin".into(), "/bin".into()],
            net: Net::Open,
            ..Options::default()
        });
        pol.argv = vec!["sh".into(), "-c".into(), script.into()];
        let parent: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
        let extra: BTreeMap<String, String> =
            [("HOME", s(&fake)), ("TMPDIR", s(&tmp)), ("PATH", "/usr/bin:/bin".into())]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
        pol.env = scrub_env(&parent, DEFAULT_PASS_ENV, &extra);
        pol.dir = s(&work);
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let w: sandbox::Output = out.clone();
        let ctx = Context::background().with_timeout(Duration::from_secs(30));
        let r = sandbox::run(&ctx, &pol, Io { stdin: None, stdout: Some(w.clone()), stderr: Some(w) });
        let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
        match r {
            Ok(code) => (text, code),
            Err(e) => panic!("{e}\n{text}"),
        }
    };
    let (out, code) = run(r#"echo hello > "$PWD/f.txt" && cat f.txt && echo ok > "$HOME/.x" && echo ok > "$TMPDIR/y""#);
    assert!(code == 0 && out.contains("hello"), "an allowed command failed ({code}): {out}");
    let (out, code) = run(&format!("cat {}", secret.display()));
    assert!(code != 0 && !out.contains("TOP-SECRET"), "the real home was readable ({code}): {out}");
    let (out, code) = run(&format!("echo x > {}", real.join("pwned").display()));
    assert_ne!(code, 0, "a write outside the allow list succeeded: {out}");
    assert!(std::fs::metadata(real.join("pwned")).is_err(), "the file was created");
    let (out, code) = run(&format!("ls {}", real.join(".ssh").display()));
    assert_ne!(code, 0, "the .ssh directory was listable: {out}");
}
