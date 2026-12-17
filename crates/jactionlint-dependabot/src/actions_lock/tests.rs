use super::*;

const LOCK: &str = "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v6.0.2'\n        - 'Actions/Cache@v4'\n\
dependencies:\n    'actions/checkout@v6.0.2':\n        ref: 'v6.0.2'\n        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: 1\n        repo_id: 2\n        hostname: github.com\n        uses: ['actions/cache@v4']\n";

#[test]
fn pins_like_the_format() {
    for (raw, ok, key) in [
        ("actions/checkout@v6", true, "actions/checkout@v6"),
        ("Actions/Checkout@V6", true, "actions/checkout@V6"),
        ("a/b@refs/heads/main", true, "a/b@refs/heads/main"),
        ("a/b/c@v1", false, ""),
        ("a/b", false, ""),
        ("a/b@v1:sha1-x", false, ""),
        ("a b/c@v1", false, ""),
        ("/b@v1", false, ""),
    ] {
        let (p, got) = parse_lock_pin(raw, 1, 2);
        assert_eq!((got, p.key.as_str()), (ok, key), "{raw:?}");
        assert_eq!((p.raw.as_str(), p.line, p.col), (raw, 1, 2));
    }
}

#[test]
fn commits() {
    let sha1 = format!("sha1-{}", "a".repeat(40));
    let sha256 = format!("sha256-{}", "B".repeat(64));
    assert!(is_lock_commit(&sha1) && is_lock_commit(&sha256));
    assert!(!is_lock_commit("sha1-abc") && !is_lock_commit(&format!("sha256-{}", "a".repeat(40))));
    assert_eq!(lock_commit_hex(&sha1), "a".repeat(40));
    assert_eq!(lock_commit_hex("sha1-abc"), "");
}

#[test]
fn parse_a_lock_file() {
    let l = ActionsLock::parse_content("actions.lock", LOCK.as_bytes());
    assert!(l.problems.is_empty(), "{:?}", l.problems);
    assert!(l.usable());
    assert_eq!((l.version.as_str(), l.version_line, l.version_col), ("v0.0.3", 1, 10));
    assert!(l.lists_workflow(".github/workflows/ci.yml"));
    assert!(!l.lists_workflow("ci.yml"));
    let w = l.workflow(".github/workflows/ci.yml").unwrap();
    assert_eq!(
        w.pins.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(),
        ["actions/checkout@v6.0.2", "actions/cache@v4"]
    );
    let d = l.dependency("actions/checkout@v6.0.2").unwrap();
    assert!(d.has_ref && d.has_commit && !d.owner_id_bad && !d.repo_id_bad);
    assert_eq!((d.owner_id, d.repo_id, d.hostname.as_str()), (1, 2, "github.com"));
    assert_eq!((d.commit_line, d.commit_col), (9, 17));
    assert_eq!(d.uses.len(), 1);

    let pinned = UsesRef::parse("actions/checkout@v6.0.2");
    assert!(l.pins_action(".github/workflows/ci.yml", &pinned));
    assert!(l.pins_action(".github/workflows/ci.yml", &UsesRef::parse("ACTIONS/checkout/sub@v6.0.2")));
    // listed, but the dependency is missing
    assert!(!l.pins_action(".github/workflows/ci.yml", &UsesRef::parse("actions/cache@v4")));
    assert!(!l.pins_action(".github/workflows/other.yml", &pinned));
    assert!(!l.pins_action(".github/workflows/ci.yml", &UsesRef::parse("actions/checkout@V6.0.2")));

    let (s, d, _) = l.lookup(".github/workflows/ci.yml", &pinned);
    assert!(s == LockState::Listed && d.is_some());
    let (s, _, others) = l.lookup(".github/workflows/ci.yml", &UsesRef::parse("actions/checkout@v5"));
    assert_eq!((s, others), (LockState::OtherRef, vec!["v6.0.2".to_string()]));
    let (s, _, _) = l.lookup(".github/workflows/ci.yml", &UsesRef::parse("actions/setup-go@v5"));
    assert_eq!(s, LockState::Missing);
    // A commit SHA pinned by hand is listed when the entry of the repository was resolved to it
    let by_sha = UsesRef::parse("actions/checkout@DE0FAC2E4500DABE0009E67214FF5F5447CE83DD");
    let (s, d, _) = l.lookup(".github/workflows/ci.yml", &by_sha);
    assert!(s == LockState::Listed && d.is_some());
}

#[test]
fn problems_of_the_format() {
    for (src, want, fatal) in [
        ("version: 'v0.0.3'\nworkflows: [\n", "the lock file is not valid YAML: go-yaml load error at L3.C1: ", true),
        (
            "- a\n",
            "the lock file must be a mapping with the keys \"version\", \"workflows\" and \"dependencies\"",
            true,
        ),
        ("workflows: {}\n", "the lock file has no \"version\"", true),
        ("version: [1]\n", "\"version\" must be a string such as \"v0.0.3\"", true),
        (
            "version: 'v0.0.3'\nversion: 'v0.0.3'\n",
            "the key \"version\" is repeated, which the lock file does not allow: the file is not read",
            true,
        ),
        (
            "version: 'v0.0.3'\nworkflows: 3\n",
            "\"workflows\" must be a mapping from the path of a workflow to the list of the actions it uses",
            true,
        ),
        (
            "version: 'v0.0.3'\ndependencies: []\n",
            "\"dependencies\" must be a mapping from \"owner/repo@ref\" to what was resolved",
            true,
        ),
        (
            "version: 'v0.0.3'\nworkflows:\n    'a.yml': 3\n",
            "the actions of the workflow \"a.yml\" must be a list of \"owner/repo@ref\"",
            false,
        ),
        (
            "version: 'v0.0.3'\nworkflows:\n    'a.yml': [[1]]\n",
            "an action of the workflow \"a.yml\" must be a string like \"owner/repo@ref\"",
            false,
        ),
        (
            "version: 'v0.0.3'\nworkflows:\n    'a.yml': ['x']\n",
            "\"x\" is not a valid dependency, which must look like \"owner/repo@ref\"",
            false,
        ),
        ("version: 'v0.0.3'\nworkflows:\n    '': []\n", "the path of a workflow must be a non-empty string", false),
        (
            "version: 'v0.0.3'\ndependencies:\n    'a/b@v1': 3\n",
            "the dependency \"a/b@v1\" must be a mapping with \"ref\", \"commit\", \"owner_id\" and \"repo_id\"",
            false,
        ),
        (
            "version: 'v0.0.3'\ndependencies:\n    'a/b@v1': {uses: 3}\n",
            "\"uses\" of the dependency \"a/b@v1\" must be a list of \"owner/repo@ref\"",
            false,
        ),
    ] {
        let l = ActionsLock::parse_content("actions.lock", src.as_bytes());
        assert!(!l.problems.is_empty(), "{src:?}");
        let p = &l.problems[0];
        assert!(p.msg.starts_with(want), "{src:?}: {:?}", p.msg);
        assert_eq!((p.fatal, l.is_fatal()), (fatal, fatal), "{src:?}");
    }
    // A version whose shape is not known is read no further, without a problem
    let l = ActionsLock::parse_content("actions.lock", b"version: 'v0.1.0'\nworkflows: 3\n");
    assert!(l.problems.is_empty() && !l.usable());
    // Bytes which are not UTF-8: the error of the reader of yaml.v4
    let l = ActionsLock::parse_content("actions.lock", b"version: '\xff'\n");
    assert_eq!(
        l.problems[0].msg,
        "the lock file is not valid YAML: go-yaml load error in reader at <unknown position>: invalid leading UTF-8 octet (value: 255)"
    );
    // Larger than 1 MiB
    let big = vec![b'#'; (ACTIONS_LOCK_MAX_SIZE + 1) as usize];
    let l = ActionsLock::parse_content("actions.lock", &big);
    assert_eq!((l.problems[0].line, l.problems[0].col), (1, 1));
    assert!(l.problems[0].msg.contains("larger than 1 MiB"));
}

#[test]
fn read_from_the_disk() {
    let dir = std::env::temp_dir().join(format!("jactionlint-lock-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("actions.lock");
    let ps = p.to_string_lossy().into_owned();
    assert!(ActionsLock::read(&ps).is_none(), "no file");
    std::fs::write(&p, LOCK).unwrap();
    assert!(ActionsLock::read(&ps).unwrap().usable());
    std::fs::remove_file(&p).unwrap();
    std::fs::create_dir(&p).unwrap();
    assert!(ActionsLock::read(&ps).is_none(), "a directory");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dependency can hold a deeply nested value in a field the format does not know, which the YAML reader accepts up
/// to 10,000 levels. The comparable form of the entry is made with a work list, and the YAML nodes are dropped with
/// one, so reading the file does not overflow the stack of a worker thread (2 MiB, the default of a spawned thread: a
/// recursive drop overflowed it in debug builds on Windows and macOS). The test runs on 256 KiB, an eighth of that, so
/// that a recursion fails here on every platform, Linux included.
#[test]
fn a_deep_value_of_a_dependency_does_not_overflow_the_stack() {
    const DEPTH: usize = 9_000;
    let nest = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    // two spellings of one key: the same value is one entry, a value one level less deep rejects the file
    for (other, want) in [(DEPTH, (0, 1, false)), (DEPTH - 1, (1, 1, true))] {
        let src = format!(
            "version: 'v0.0.3'\ndependencies:\n    'a/b@v1':\n        ref: 'v1'\n        x: {}\n    'A/B@v1':\n        ref: 'v1'\n        x: {}\n",
            nest(DEPTH),
            nest(other)
        );
        let got = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let l = ActionsLock::parse_content("actions.lock", src.as_bytes());
                (l.problems.len(), l.dependencies.len(), l.is_fatal())
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(got, want, "{other}");
    }
}
