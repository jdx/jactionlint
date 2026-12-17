//! `jactionlint::lint_bytes` checks with the default configuration only: neither a broken user-global configuration
//! nor a broken configuration of the repository of the path stops it or hides the findings of the content.

use std::path::PathBuf;

/// A new empty directory in the system temp dir (not the target directory, which can be inside a repository).
fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("jactionlint-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

// One test in this binary: it sets XDG_CONFIG_HOME, which no other thread reads.
#[test]
fn lint_bytes_ignores_the_configuration_files() {
    let home = temp_dir("lint-bytes-home");
    std::fs::create_dir_all(home.join("jactionlint")).unwrap();
    std::fs::write(home.join("jactionlint/jactionlint.yaml"), "rules: [\n").unwrap();
    // SAFETY: no other thread of this test binary reads the environment.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &home) };

    let repo = temp_dir("lint-bytes-repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/jactionlint.yaml"), "rules: [\n").unwrap();
    let wf = repo.join(".github/workflows/ci.yaml");
    let src = "on: [push\n";
    std::fs::write(&wf, src).unwrap();

    let errs = jactionlint::lint_bytes(wf.to_str().unwrap(), src.as_bytes());
    assert!(errs.iter().any(|e| e.id == "yaml-syntax"), "the content is checked: {errs:?}");

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&repo);
}
