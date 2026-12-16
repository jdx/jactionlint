use super::*;

/// `TestVersionCovers` (rule_actions_lock_usage_test.go): a version comment names the locked version or its series,
/// by whole numbers: "v1" does not cover "v10.2.0".
#[test]
fn version_covers_like_go() {
    for (comment, locked, want) in [
        ("v1", "v10.2.0", false),
        ("v2", "v20.1.0", false),
        ("v1", "v1.2.3", true),
        ("v1.2", "v1.20.0", false),
        ("v1.2", "v1.2.9", true),
        ("v1", "v1", true),
        ("1", "v1.2.3", true),
        ("v4.2", "v4.2.0", true),
        ("v1.2.3", "v1.2.3", true),
        ("v1.2.3", "v1.2", false),
        ("v1", "v1.2.3-rc.1", true),
        ("V1", "v1.0.0", true),
        ("v1", "v2.0.0", false),
        ("v1", "main", false),
    ] {
        assert_eq!(version_covers(comment, locked), want, "versionCovers({comment:?}, {locked:?})");
    }
}

/// `checkLockWorkflowPath`.
#[test]
fn lock_workflow_paths() {
    for (p, want) in [
        (".github/workflows/ci.yml", ""),
        ("/abs/ci.yml", "must be relative to the root of the repository"),
        (".github\\workflows\\ci.yml", "must not contain a backslash or a colon"),
        ("c:/ci.yml", "must not contain a backslash or a colon"),
        ("../ci.yml", "must not go up to a parent directory"),
        (".github/../../ci.yml", "must not go up to a parent directory"),
        (".github/workflows/c\ti.yml", "must not contain control characters"),
        (".github/workflows/c\u{7f}i.yml", "must not contain control characters"),
        (".github/workflows/..ci.yml", ""),
    ] {
        assert_eq!(check_lock_workflow_path(p), want, "{p:?}");
    }
}

#[test]
fn full_sha_refs() {
    assert!(is_full_sha_ref(&"a".repeat(40)));
    assert!(is_full_sha_ref(&"A".repeat(64)));
    assert!(!is_full_sha_ref(&"a".repeat(39)));
    assert!(!is_full_sha_ref("v1.2.3"));
}

#[test]
fn workflow_keys_use_slashes() {
    // The keys of the lock file use `/`, also where Rel gives `\`
    let root = if cfg!(windows) { r"C:\repo" } else { "/repo" };
    let wf = gopath::join(&[root, ".github", "workflows", "ci.yml"]);
    assert_eq!(workflow_key_of(root, &wf), ".github/workflows/ci.yml");
    assert_eq!(workflow_key_of(root, &gopath::join(&[root, "..", "x.yml"])), "");
}
