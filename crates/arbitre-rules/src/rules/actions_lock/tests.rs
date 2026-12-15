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

/// A workflow listed in the lock file can reach a long chain of local actions, which the call graph loads without a
/// depth limit. Checking what the workflow uses walks the chain with a work list, so it does not overflow the stack
/// of a worker thread, and still reaches the end of the chain.
#[test]
fn a_long_chain_of_local_actions_does_not_overflow_the_stack() {
    const CHAIN: usize = 5_000;
    let dir = std::env::temp_dir().join(format!("jal-lock-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let write = |rel: &str, content: &str| {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    };
    write(
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./chain/0\n",
    );
    for i in 0..CHAIN {
        let step = if i + 1 < CHAIN { format!("./chain/{}", i + 1) } else { "actions/checkout@v4".to_string() };
        write(
            &format!("chain/{i}/action.yml"),
            &format!("name: a{i}\ndescription: a{i}\nruns:\n  using: composite\n  steps:\n    - uses: {step}\n"),
        );
    }
    let lock = "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v4'\n        - 'actions/setup-go@v5'\ndependencies:\n    'actions/checkout@v4':\n        ref: 'v4'\n        commit: 'sha1-11d5960a326750d5838078e36cf38b85af677262'\n        owner_id: 44036562\n        repo_id: 197814629\n    'actions/setup-go@v5':\n        ref: 'v5'\n        commit: 'sha1-40f1582b2485089dde7abd97c1529aa768e1baff'\n        owner_id: 44036562\n        repo_id: 192624594\n";
    let root = dir.to_string_lossy().into_owned();
    let graph = CallGraph::new(&root);
    let errs = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn_scoped(s, || {
                check_lock_file(
                    ".github/workflows/actions.lock",
                    lock.as_bytes(),
                    Some(&root),
                    Some(&graph),
                    None,
                    &|| Ok(None),
                )
                .expect("the lock file is checked")
                .0
            })
            .unwrap()
            .join()
            .unwrap()
    });
    let _ = std::fs::remove_dir_all(&dir);
    let have: Vec<String> = errs.iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
    // actions/checkout is used at the end of the chain; actions/setup-go is not used
    assert_eq!(
        have,
        [
            "5:11: \"actions/setup-go@v5\" is listed for the workflow \".github/workflows/ci.yml\" but the workflow does not use it. run `gh actions-lock` to prune the entry"
        ],
    );
}
