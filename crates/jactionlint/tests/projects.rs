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
