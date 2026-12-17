use super::*;

/// `TestDependabotDirectoryGlobs`.
#[test]
fn directory_globs() {
    // the entry of "directory" is a path: a wildcard in it is not expanded
    for (entry, dir, want) in [
        ("/.github/actions/*", "/.github/actions/setup", false),
        ("/.github/actions/**/*", "/.github/actions/setup", false),
        ("/.github/actions/setup", "/.github/actions/setup", true),
        ("/.github/actions/setup/", "/.github/actions/setup", true),
        (".github/actions/setup", "/.github/actions/setup", true),
        ("/", "/", true),
        ("/.github/actions/*", "/.github/actions/*", true),
    ] {
        assert_eq!(directory_covers(entry, dir, false), want, "{entry:?} (directory) covers {dir:?}");
    }
    for (entry, dir, want) in [
        ("/", "/", true),
        ("/", "/.github/actions/setup", false),
        ("/.github/actions/setup", "/.github/actions/setup", true),
        ("/.github/actions/setup/", "/.github/actions/setup", true),
        (".github/actions/setup", "/.github/actions/setup", true),
        ("/.github/actions/**/*", "/.github/actions/setup", true),
        ("/.github/actions/**/*", "/.github/actions/a/b", true),
        ("/.github/actions/**/*", "/.github/actions", false),
        ("/.github/actions/**", "/.github/actions/setup", true),
        ("/.github/actions/*", "/.github/actions/setup", true),
        ("/.github/actions/*", "/.github/actions/a/b", false),
        ("/.github/actions/*-ci", "/.github/actions/build-ci", true),
        ("/.github/actions/*-ci", "/.github/actions/build", false),
        ("/**/*", "/tools/custom", true),
        ("/**/*", "/", true),
        ("/.github/**/setup", "/.github/actions/setup", true),
        ("/.github/**/setup", "/.github/setup", true),
        ("/.github/*", "/.github/actions/setup", false),
    ] {
        assert_eq!(directory_covers(entry, dir, true), want, "{entry:?} (directories) covers {dir:?}");
    }
}

#[test]
fn normalized_directories() {
    assert_eq!(normalize_directory(" /a/b/ "), "/a/b");
    assert_eq!(normalize_directory(""), "/");
    assert_eq!(normalize_directory("a/../b"), "/b");
}

#[test]
fn shown_directories() {
    let dirs: Vec<String> = ["/a", "/b", "/c", "/d", "/e"].iter().map(|s| s.to_string()).collect();
    assert_eq!(show_directories(&dirs[..2]), r#""/a", "/b""#);
    assert_eq!(show_directories(&dirs), r#""/a", "/b", "/c", and 2 more"#);
}

/// "no project": the factory creates no rule without a repository.
#[test]
fn no_project() {
    let ctx = crate::dependabot::DependabotRuleContext {
        path: ".github/dependabot.yml",
        project_root: None,
        graph: None,
        config: Some(std::sync::Arc::new(jactionlint_config::parse_config(b"profile: pedantic\n").unwrap())),
        src: b"",
    };
    assert!((FACTORY.new)(&ctx).is_none());
}

#[test]
fn local_action_directories_use_slashes() {
    // The directories are compared with the `/` ones of dependabot.yml, also on Windows
    let root = std::env::temp_dir().join(format!("jactionlint-dependabot-dirs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let a = root.join(".github").join("actions").join("a");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(
        a.join("action.yml"),
        "name: a\ndescription: a\nruns:\n  using: composite\n  steps:\n    - uses: actions/checkout@v4\n",
    )
    .unwrap();
    let root_s = root.to_string_lossy().into_owned();
    let file = a.join("action.yml").to_string_lossy().into_owned();
    assert_eq!(local_actions_with_external_uses(&root_s, &[file]), ["/.github/actions/a"]);
    std::fs::remove_dir_all(&root).unwrap();
}
