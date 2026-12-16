//! Parity with the Go tests which lint whole repositories: the golden files of testdata/projects
//! (`TestLinterLintProject`), the discovery of the repository of a file (testdata/find_project,
//! `TestLintFindProjectFromPath` and `TestProjects*`) and the configuration files of repositories (testdata/config,
//! `TestProjectsLoad*` and `TestLinterGenerateDefaultConfigAlreadyExists`).
//!
//! The repositories of testdata are copied to a temporary directory with a `.git` directory, where the Go tests
//! create the `.git` directory in testdata itself.

mod common;

use std::sync::Arc;

use common::{compare, copy_dir, temp_dir, testdata, with_fixture_rules, without_missing_timeout};
use jactionlint::project::{Project, Projects};
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::{Config, read_config_file};

const GAPS_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/projects_gaps.txt");

#[test]
fn projects_golden_parity() {
    let root = testdata().join("projects");
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| {
            let e = e.unwrap();
            e.file_type().unwrap().is_dir().then(|| e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    let mut diffs = Vec::new();
    for name in &names {
        let repo = root.join(name);
        let repo_s = repo.to_string_lossy().into_owned();
        // Both the name of this project and the name used by actionlint are accepted
        let mut cfg = Config::default();
        for n in ["jactionlint.yaml", "actionlint.yaml"] {
            let p = repo.join(n);
            if p.exists() {
                cfg = read_config_file(&p.to_string_lossy()).unwrap();
                break;
            }
        }
        let opts =
            LinterOptions { working_dir: repo_s.clone(), config: Some(with_fixture_rules(cfg)), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let proj = Arc::new(Project::with_config(&repo_s, None));
        let errs = l.lint_dir(&repo.join("workflows").to_string_lossy(), Some(proj)).unwrap();
        if let Some(d) = compare(&root.join(format!("{name}.out")), &errs) {
            diffs.push((name.clone(), d));
        }
    }
    common::check_gaps(
        GAPS_FILE,
        "# Projects of testdata/projects whose findings of the ported rules differ from the Go golden files.\n\
         # See tests/projects.rs. Regenerate with: UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint --test projects\n",
        diffs,
        names.len(),
    );
}

/// A copy of testdata/find_project which is a repository.
fn find_project_repo(name: &str) -> String {
    let d = temp_dir(name);
    copy_dir(&testdata().join("find_project"), &d);
    std::fs::create_dir_all(d.join(".git")).unwrap();
    d.to_string_lossy().into_owned()
}

#[test]
fn lint_finds_the_project_from_the_path() {
    let d = find_project_repo("find-project-lint");
    let f = format!("{d}/.github/workflows/test.yaml");
    let b = std::fs::read(&f).unwrap();
    let lint = |path: &str| {
        let opts = LinterOptions { config: Some(without_missing_timeout(Config::default())), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        l.lint(path, &b, None).unwrap()
    };
    // The finding which shows that the project was found is the one of invalid-local-workflow: the reusable workflow
    // is found in the repository. Until the rule is ported, there is no finding at all
    if common::ported_id("invalid-local-workflow") {
        assert!(!lint(&f).is_empty(), "no error was detected though the project was found from path parameter");
    } else {
        assert!(lint(&f).is_empty());
    }
    assert!(lint("<stdin>").is_empty(), "some error was detected though path parameter is stdin");
    assert!(lint("this-dir-doesnt-exist/not-found.yaml").is_empty());
}

#[test]
fn projects_find_the_project_of_a_path() {
    let d = find_project_repo("find-project-at");
    let mut ps = Projects::new();
    for p in [
        d.clone(),
        format!("{d}/.github/workflows"),
        format!("{d}/.github/workflows/test.yaml"),
        format!("{d}/.github/reusable/broken.yaml"),
        format!("{d}/foo"),
        format!("{d}/foo/test.txt"),
    ] {
        let proj = ps.at(&p).unwrap().unwrap_or_else(|| panic!("no project for {p}"));
        assert_eq!(proj.root_dir(), d, "{p}");
    }
    // Not from outside
    let outside = format!("{d}/..");
    if let Some(p) = Projects::new().at(&outside).unwrap() {
        assert_ne!(p.root_dir(), d);
    }
}

/// A copy of testdata/config/projects/<name> which is a repository.
fn config_repo(name: &str, test: &str) -> String {
    let d = temp_dir(&format!("config-{name}-{test}"));
    copy_dir(&testdata().join("config/projects").join(name), &d);
    std::fs::create_dir_all(d.join(".git")).unwrap();
    d.to_string_lossy().into_owned()
}

#[test]
fn projects_load_the_config_of_the_repository() {
    for n in ["ok", "yml"] {
        let d = config_repo(n, "load");
        let p = Projects::new().at(&d).unwrap().unwrap_or_else(|| panic!("project was not found at {d}"));
        assert!(p.config().is_some(), "config was not found for directory {d}");
    }
    let d = config_repo("none", "load");
    let p = Projects::new().at(&d).unwrap().unwrap();
    assert!(p.config().is_none());
    let d = config_repo("err", "load");
    let e = Projects::new().at(&d).unwrap_err();
    assert!(e.message.contains("could not parse config file"), "{}", e.message);
}

#[test]
fn generate_default_config_refuses_to_overwrite() {
    let l = Linter::new(
        Output::discard(),
        Output::discard(),
        LinterOptions { config: Some(Config::default()), ..Default::default() },
    )
    .unwrap();
    for n in ["ok", "yml"] {
        let d = config_repo(n, "exists");
        let e = l.generate_default_config(&d).unwrap_err();
        assert!(e.message.contains("config file already exists at"), "{}", e.message);
    }
}

#[test]
fn generate_default_config_writes_the_file() {
    let d = config_repo("none", "generate");
    let (out, buf) = Output::buffer();
    let l =
        Linter::new(out, Output::discard(), LinterOptions { config: Some(Config::default()), ..Default::default() })
            .unwrap();
    l.generate_default_config(&d).unwrap();
    // filepath.Join: the separator of the platform, which %q escapes on Windows
    let p = jactionlint_config::gopath::join(&[&d, ".github", "jactionlint.yaml"]);
    assert_eq!(buf.text(), format!("Config file was generated at {}\n", jactionlint_core::gofmt::go_quote(&p)));
    assert_eq!(std::fs::read_to_string(p).unwrap(), jactionlint_config::default_config_file());
}

/// The Dependabot configuration and the Actions lock file are linted with their project, like the workflows
/// (`checkDependabot` and `checkActionsLock` pass it to `finishCheck`): an entry of "ignores" for one of them is
/// unused when the run linted it and nothing was suppressed.
#[test]
fn dependabot_file_is_linted_with_its_project() {
    let d = temp_dir("dependabot-project");
    std::fs::create_dir_all(d.join(".git")).unwrap();
    std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
    std::fs::write(d.join(".github/dependabot.yml"), "version: 2\nupdates: []\n").unwrap();
    std::fs::write(
        d.join(".github/jactionlint.yaml"),
        "rules:\n  unused-ignore: error\nignores:\n  - rule: yaml-syntax\n    file: .github/dependabot.yml\n",
    )
    .unwrap();
    let d = d.to_string_lossy().into_owned();
    let opts = LinterOptions { working_dir: d.clone(), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let f = format!("{d}/.github/dependabot.yml");
    let errs = l.lint_files(&[f.clone(), f], None).unwrap();
    assert!(
        errs.iter().any(|e| e.id == "unused-ignore" && e.filepath.ends_with("jactionlint.yaml")),
        "the ignore of the linted file is reported as unused: {errs:?}"
    );
}

const VALID_WORKFLOW: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

/// A finding about an entry of "ignores", which these tests judge: the workflows may have findings of other rules.
fn is_ignore_finding(e: &jactionlint_core::Error) -> bool {
    e.id == "expired-ignore" || e.id == "unused-ignore"
}

/// A repository in a temporary directory with the workflows and the files, relative to its root.
fn repo_with(name: &str, files: &[(&str, &str)]) -> String {
    let d = temp_dir(name);
    std::fs::create_dir_all(d.join(".git")).unwrap();
    for (f, content) in files {
        let p = d.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    d.to_string_lossy().into_owned()
}

/// The state of the "ignores" of a run which failed does not reach the next run on the same linter.
#[test]
fn ignores_of_a_failed_run_are_not_reported_by_the_next() {
    let a = repo_with(
        "ignores-failed-a",
        &[
            (".github/workflows/ci.yml", VALID_WORKFLOW),
            (
                ".github/jactionlint.yaml",
                "rules:\n  expired-ignore: error\nignores:\n  - rule: yaml-syntax\n    file: x.yml\n    expires: 2000-01-01\n",
            ),
        ],
    );
    let b = repo_with("ignores-failed-b", &[(".github/workflows/ci.yml", VALID_WORKFLOW)]);
    let l = Linter::new(Output::discard(), Output::discard(), LinterOptions::default()).unwrap();
    let files = [format!("{a}/.github/workflows/ci.yml"), format!("{a}/.github/workflows/missing.yml")];
    let e = l.lint_files(&files, None).unwrap_err();
    assert!(e.message.contains("could not read"), "{}", e.message);
    let errs = l.lint_file(&format!("{b}/.github/workflows/ci.yml"), None).unwrap();
    assert!(!errs.iter().any(is_ignore_finding), "the expired ignore of the failed run is not reported: {errs:?}");
    // The run of A itself still reports it
    let errs = l.lint_file(&files[0], None).unwrap();
    assert!(errs.iter().any(|e| e.id == "expired-ignore"), "{errs:?}");
}

/// A configuration given to several repositories judges an entry of "ignores" with all of them: a file of one which
/// was not linted keeps the entry from being unused, whichever repository was linted last.
#[test]
fn shared_config_judges_ignores_with_every_repository() {
    let a = repo_with(
        "ignores-shared-a",
        &[(".github/workflows/ci.yml", VALID_WORKFLOW), (".github/workflows/extra.yml", VALID_WORKFLOW)],
    );
    let names = ["ci", "b1", "b2", "b3", "b4", "b5", "b6", "b7"];
    let files: Vec<(String, &str)> =
        names.iter().map(|n| (format!(".github/workflows/{n}.yml"), VALID_WORKFLOW)).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(f, c)| (f.as_str(), *c)).collect();
    let b = repo_with("ignores-shared-b", &files);
    let cfg_dir = temp_dir("ignores-shared-config");
    let cfg = cfg_dir.join("jactionlint.yaml");
    std::fs::write(
        &cfg,
        "rules:\n  unused-ignore: error\nignores:\n  - rule: yaml-syntax\n    file: .github/workflows/extra.yml\n",
    )
    .unwrap();
    let opts = LinterOptions { config_file: cfg.to_string_lossy().into_owned(), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let mut paths = vec![format!("{a}/.github/workflows/ci.yml")];
    paths.extend(names.iter().map(|n| format!("{b}/.github/workflows/{n}.yml")));
    for _ in 0..5 {
        let errs = l.lint_files(&paths, None).unwrap();
        assert!(
            !errs.iter().any(is_ignore_finding),
            "extra.yml of A was not linted, so the entry is not unused: {errs:?}"
        );
    }
    // With extra.yml linted too, it is
    paths.push(format!("{a}/.github/workflows/extra.yml"));
    let errs = l.lint_files(&paths, None).unwrap();
    assert!(errs.iter().any(|e| e.id == "unused-ignore"), "{errs:?}");
}

/// The Actions lock file is one of the files of a repository: an entry of "ignores" for it is not unused when a
/// library call lints only a workflow.
#[test]
fn ignores_of_the_actions_lock_file_wait_for_it() {
    let d = repo_with(
        "ignores-actions-lock",
        &[
            (".github/workflows/ci.yml", VALID_WORKFLOW),
            (".github/workflows/actions.lock", "version: 1\n"),
            (
                ".github/jactionlint.yaml",
                "rules:\n  unused-ignore: error\nignores:\n  - rule: yaml-syntax\n    file: .github/workflows/actions.lock\n",
            ),
        ],
    );
    let l = Linter::new(Output::discard(), Output::discard(), LinterOptions::default()).unwrap();
    let errs = l.lint_file(&format!("{d}/.github/workflows/ci.yml"), None).unwrap();
    assert!(!errs.iter().any(is_ignore_finding), "the lock file was not linted, so the entry is not unused: {errs:?}");
}

/// The path of a file in the facts is the one of the file read, resolved against the working directory of the process,
/// whatever the working directory of the linter is.
#[test]
fn facts_paths_are_those_of_the_files_read() {
    repo_with("facts-paths", &[(".github/workflows/ci.yml", VALID_WORKFLOW), ("sub/.keep", "")]);
    // The directory as Cargo names it: repo_with canonicalizes it, which on Windows makes a verbatim path
    // (`\\?\D:\...`) that no relative path from the working directory leads to
    let d = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("facts-paths-{}", std::process::id()))
        .to_string_lossy()
        .into_owned();
    let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
    let file = jactionlint_config::gopath::join(&[&d, ".github", "workflows", "ci.yml"]);
    let mut files = vec![file];
    // The target directory can still be on another volume than the working directory on Windows
    if let Some(rel) = jactionlint_config::gopath::rel(&cwd, &files[0]) {
        files.push(rel);
    }
    let opts = LinterOptions {
        working_dir: jactionlint_config::gopath::join(&[&d, "sub"]),
        config: Some(Config::default()),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    for f in files {
        let facts = l.export_facts(std::slice::from_ref(&f), None).unwrap();
        let paths: Vec<&str> = facts.workflows.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(paths, [".github/workflows/ci.yml"], "{f}");
    }
}
