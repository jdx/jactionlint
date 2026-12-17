//! The tests of rule_paths_filter_test.go and rule_paths_filter_jj_test.go which test the rule alone.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::pass::Visitor;

#[test]
fn path_filter_matching() {
    let mut files = RepoPaths::default();
    for p in [
        "README.md",
        "main.go",
        "docs",
        "docs/index.md",
        "docs/guide/start.md",
        "src",
        "src/js",
        "src/js/app.js",
        "src/app.jsx",
        "my-src",
        "my-src/code",
        "my-src/code/a.js",
        "db",
        "db/migrate-v1.sql",
        "Dockerfile",
        "v1.10",
        r"back\slash.txt",
        "star*.md",
        "x+y",
        "ünï",
        "ünï/x.txt",
    ] {
        files.paths.push(go_to_lower(p));
    }
    files.paths.sort();

    let matches = [
        ("README.md", true),
        ("readme.md", true),
        ("docs", true),
        ("docs/", true),
        ("docs/*", true),
        ("docs/**", true),
        ("docs/**/*.md", true),
        ("docs/*/*.md", true),
        ("docs/*/*/*.md", false),
        ("docs/**/start.md", true),
        ("docs/missing/", false),
        ("docs/missing/**", false),
        ("documents/**", false),
        ("*.go", true),
        ("*.rs", false),
        ("**.js", true),
        ("**/*.js", true),
        ("**/README.md", true),
        ("**/app.js", true),
        ("*.js", false),
        ("**/*src/**", true),
        ("**/migrate-*.sql", true),
        ("src/*.jsx?", true),
        ("src/*.jsx+", true),
        ("src/*.js+x", true),
        ("src/*.j+sy", false),
        ("v1.1?", false),
        ("v1.1?0", true),
        ("v[0-9].1[0-9]", true),
        ("v[2-9].*", false),
        ("ünï/*", true),
        ("Docker*", true),
        ("\\*.md", false),
        ("main.g\\o", false),
        ("back\\slash.txt", true),
        ("star\\*.md", true),
        ("x\\+y", true),
        ("back\\\\slash.txt", true),
        (".github/workflows/ci.yml", false),
    ];
    for (pat, want) in matches {
        let m = compile_path_filter(pat).unwrap_or_else(|| panic!("{pat:?} was not compiled"));
        assert_eq!(files.matches(&m), want, "{pat:?}");
    }
    for pat in
        ["!docs/missing/**", "/docs/**", "./docs/**", "${{ inputs.path }}", "docs/[", "?docs", "docs/[!a]*.md", ""]
    {
        assert!(compile_path_filter(pat).is_none(), "{pat:?} should not be evaluated");
    }
}

/// A new empty directory for a test.
fn temp_dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "jactionlint-paths-filter-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_files(dir: &std::path::Path, files: &[(&str, &str)]) {
    for (name, content) in files {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
}

/// Writes the files into a new project with a `.git` directory and returns the lines of the findings of the rule
/// for the workflow (`lintPathsFilter`).
fn lint_paths_filter(files: &[(&str, &str)], workflow: &str) -> Vec<(usize, String)> {
    let dir = temp_dir();
    std::fs::create_dir(dir.join(".git")).unwrap();
    write_files(&dir, files);
    write_files(&dir, &[(".github/workflows/ci.yaml", workflow)]);
    let (w, errs) = jactionlint_workflow::parse(workflow);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleUnmatchedPathsFilter::new(dir.to_str().unwrap());
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    r.base.take_errs().into_iter().map(|e| (e.line, e.message)).collect()
}

const REPO: &[(&str, &str)] = &[("src/main.go", "package main"), ("docs/a.md", "a"), ("Makefile", "all:")];

fn lines(errs: &[(usize, String)]) -> Vec<usize> {
    errs.iter().map(|(l, _)| *l).collect()
}

#[test]
fn reports_the_entries_which_match_nothing() {
    let errs = lint_paths_filter(
        REPO,
        "on:\n  push:\n    paths:\n      - 'src/**'\n      - 'source/**'\n      - 'docs/*.md'\n      - '.github/workflows/ci.yaml'\n      - '.github/workflows/ci.yml'\n  pull_request:\n    paths-ignore:\n      - 'docs/**'\n      - 'doc/**'\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    assert_eq!(lines(&errs), [5, 8, 12]);
    assert!(errs[0].1.contains(r#"the entry "source/**" of "paths" matches no file or directory"#), "{}", errs[0].1);
    assert!(errs[2].1.contains(r#"of "paths-ignore""#), "{}", errs[2].1);
}

#[test]
fn does_not_report_what_it_cannot_decide() {
    let errs = lint_paths_filter(
        REPO,
        "on:\n  push:\n    paths:\n      - '!missing/**'\n      - '/missing/**'\n      - 'missing/[!a]'\n      - '${{ github.x }}'\n      - 'src'\n      - '**/main.go'\n      - '**/*.go'\n      - 'Makefile'\n      - 'makefile'\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    assert_eq!(lines(&errs), Vec::<usize>::new());
}

#[test]
fn an_empty_submodule_hides_the_entries_which_could_be_in_it() {
    let mut files = REPO.to_vec();
    files.push((
        ".gitmodules",
        "[submodule \"vendor/lib\"]\n\tpath = vendor/lib\n\turl = https://example.com/lib.git\n",
    ));
    files.push(("vendor/readme.txt", "x"));
    let errs = lint_paths_filter(
        &files,
        "on:\n  push:\n    paths:\n      - 'vendor/lib/**'\n      - '**/*.c'\n      - 'vendor/*.txt'\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    assert_eq!(lines(&errs), Vec::<usize>::new());
}

#[test]
fn an_entry_that_cannot_be_decided_does_not_stop_the_others() {
    let mut files = REPO.to_vec();
    files.push((
        ".gitmodules",
        "[submodule \"vendor/lib\"]\n\tpath = vendor/lib\n\turl = https://example.com/lib.git\n",
    ));
    let errs = lint_paths_filter(
        &files,
        "on:\n  push:\n    paths:\n      - '**/*.c'\n      - 'nothing/**'\n    paths-ignore:\n      - 'vendor/lib/**'\n      - 'missing.txt'\n  pull_request:\n    paths:\n      - 'also-nothing'\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    assert_eq!(lines(&errs), [5, 8, 11]);
}

fn factory_creates(src: &str, root: Option<&str>, config: &str) -> (usize, BTreeSetOfStrings) {
    let cfg = Arc::new(jactionlint_config::parse_config(config.as_bytes()).unwrap());
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), ".");
    env.project_root = root;
    env.config = Some(cfg);
    let n = crate::rule::new_builtin_rules(&mut env).iter().filter(|(f, _)| f.name == "unmatched-paths-filter").count();
    (n, env.skipped.clone())
}

type BTreeSetOfStrings = std::collections::BTreeSet<String>;

#[test]
fn factory() {
    let src = "on:\n  push:\n    paths: ['missing/**']\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let on = "profile: correctness\nrules:\n  unmatched-paths-filter: warn\n";
    // A generated file is not looked at
    let (n, skipped) = factory_creates(
        &format!("# This file was automatically generated by gh-aw. DO NOT EDIT.\n{src}"),
        Some("."),
        on,
    );
    assert_eq!(n, 0);
    assert!(skipped.contains("unmatched-paths-filter"));
    // A file which is not in a project is not looked at
    let (n, skipped) = factory_creates(src, None, on);
    assert_eq!(n, 0);
    assert!(skipped.contains("unmatched-paths-filter"));
    // The rule is off in the default profile, and on in the pedantic one
    assert_eq!(factory_creates(src, Some("."), "profile: default\n").0, 0);
    assert_eq!(factory_creates(src, Some("."), "profile: pedantic\n").0, 1);
    assert_eq!(factory_creates(src, Some("."), on).0, 1);
}

#[test]
fn walk_skips_jujutsu() {
    let dir = temp_dir();
    let mut files = vec!["src/a.go".to_string()];
    for i in 0..20u8 {
        files.push(format!(".jj/repo/store/obj{}", (b'a' + i) as char));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|f| (f.as_str(), "")).collect();
    write_files(&dir, &files);
    let paths = walk_repo_paths(dir.to_str().unwrap(), 5); // no .git: the walk
    let _ = std::fs::remove_dir_all(&dir);
    let paths = paths.expect("the files of .jj count toward the bound");
    assert!(!paths.matches(&compile_path_filter("**/store").unwrap()), "{:?}", paths.paths);
    assert!(paths.matches(&compile_path_filter("src/**").unwrap()), "{:?}", paths.paths);
}

#[test]
fn repository_internal() {
    for (p, want) in [
        (".git", true),
        (".git/config", true),
        (".jj/repo/store", true),
        (".jj", true),
        (".github/workflows/ci.yaml", false),
        (".gitignore", false),
        ("src/.git/x", false),
        ("a/.jj", false),
    ] {
        assert_eq!(is_repository_internal(p), want, "{p:?}");
    }
}

#[test]
fn filter_glob_regexp_parts() {
    assert_eq!(filter_glob_regexp("docs/*.md"), Some(("^docs/[^/]*\\.md$".to_string(), "docs/".to_string(), false)));
    assert_eq!(filter_glob_regexp("**/a"), Some(("^(?:.*/)?a$".to_string(), String::new(), true)));
    assert_eq!(filter_glob_regexp("ab?c"), Some(("^ab?c$".to_string(), "a".to_string(), false)));
    assert_eq!(filter_glob_regexp("*/x"), Some(("^[^/]*/x$".to_string(), String::new(), true)));
    assert_eq!(filter_glob_regexp("?a"), None);
    assert_eq!(filter_glob_regexp("[!a]"), None);
}

#[test]
fn opaque_submodule_paths_use_slashes() {
    // The paths are matched with the `/` paths of the repository, so they are cleaned as path.Clean does on every
    // platform
    let dir = temp_dir();
    write_files(
        &dir,
        &[(".gitmodules", "[submodule \"a\"]\n\tpath = ./vendor/Lib/\n[submodule \"b\"]\n\tpath = full\n")],
    );
    let seen = HashSet::from(["full/x.c".to_string()]);
    assert_eq!(opaque_submodules(dir.to_str().unwrap(), &seen), ["vendor/lib"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_listing_has_a_deadline() {
    // A git that does not answer is one that cannot say: v2 gives it 30 seconds, then walks the tree
    let dir = temp_dir();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git").arg("-C").arg(&dir).args(args).status().is_ok_and(|s| s.success());
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "."]);
    write_files(&dir, &[("a.txt", "a")]);
    git(&["add", "a.txt"]);
    // git ls-files asks the fsmonitor hook which files changed, and this one does not answer
    git(&["config", "core.fsmonitor", "sleep 20; false"]);
    let start = Instant::now();
    let listing = git_listed_paths_until(dir.to_str().unwrap(), 100, start + Duration::from_millis(500));
    let elapsed = start.elapsed();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(matches!(listing, GitListing::Unavailable), "the listing is not unavailable");
    assert!(elapsed < Duration::from_secs(10), "returned at the deadline: {elapsed:?}");
}
