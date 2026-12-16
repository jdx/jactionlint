//! The Actions lock file (actions_lock_test.go, rule_actions_lock_test.go and rule_actions_lock_usage_test.go): the
//! repositories of testdata/actions_lock compared with their golden files, the lock file as unpinned-uses reads it,
//! and the checks of the lock file itself.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{compare, fixture_config, temp_dir, testdata, with_fixture_rules};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use jactionlint_core::{NoFixCode, Severity};
use jactionlint_workflow::graph::{CallGraph, project_workflow_files};

fn parse(src: &str) -> Config {
    with_fixture_rules(parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}")))
}

fn linter(root: &str, cfg: Config) -> Linter {
    let opts = LinterOptions { working_dir: root.to_string(), config: Some(cfg), ..Default::default() };
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

/// A linter with the online checks served by testdata/online/github.json.
fn online_linter(root: &str, cfg: Config) -> Linter {
    let opts = LinterOptions {
        working_dir: root.to_string(),
        config: Some(cfg),
        online: true,
        github_client: Some(common::online_fixture_client()),
        ..Default::default()
    };
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

/// `lintLockProject`: the workflows of the repository.
fn lint_lock_project(root: &Path, cfg: Config) -> Vec<Error> {
    let root = root.to_string_lossy().into_owned();
    let l = linter(&root, cfg);
    let proj = Arc::new(Project::with_config(&root, None));
    l.lint_dir(&format!("{root}/.github/workflows"), Some(proj)).unwrap()
}

/// `lintLockRepository`: the files of the repository the way the repository mode lints them: the workflows, the lock
/// file and the actions.
fn lint_lock_repository(root: &Path, cfg: Config) -> Vec<Error> {
    lint_lock_repository_with(root, cfg, false)
}

fn lint_lock_repository_with(root: &Path, cfg: Config, online: bool) -> Vec<Error> {
    let root = root.to_string_lossy().into_owned();
    let l = if online { online_linter(&root, cfg) } else { linter(&root, cfg) };
    let proj = Arc::new(Project::with_config(&root, None));
    let mut files = project_workflow_files(&proj.workflows_dir()).unwrap();
    files.extend(proj.actions_lock_files());
    files.extend(CallGraph::new(&root).action_paths());
    l.lint_files(&files, Some(proj)).unwrap()
}

fn lock_dir() -> std::path::PathBuf {
    testdata().join("actions_lock")
}

/// `TestActionsLockUnpinnedUses`.
#[test]
fn unpinned_uses_reads_the_lock_file() {
    for (name, src, cfg) in [
        ("covered", "covered", fixture_config(&["unpinned-uses"])),
        // The option which switches the lock file off reports what a repository without it gets
        (
            "covered_option_off",
            "covered",
            parse("rules:\n  unpinned-uses:\n    level: error\n    actions-lock: false\n"),
        ),
    ] {
        let errs = lint_lock_project(&lock_dir().join(src), cfg);
        if let Some(d) = compare(&lock_dir().join(format!("{name}.out")), &errs) {
            panic!("{name}:\n{d}");
        }
    }
}

/// `TestActionsLockCheck`.
#[test]
fn lock_file_checks_match_golden_files() {
    let pedantic = "rules:\n  actions-lock:\n    level: error\n    pedantic: true\n";
    for (name, repo, cfg) in [
        ("check_ok", "check_ok", fixture_config(&["actions-lock", "unpinned-uses"])),
        ("check_ok_pedantic", "check_ok", parse(&format!("{pedantic}  unpinned-uses: error\n"))),
        ("check_err", "check_err", fixture_config(&["actions-lock"])),
        ("check_err_pedantic", "check_err", parse(pedantic)),
        ("check_gone", "check_gone", fixture_config(&["actions-lock"])),
        // A repeated key: the file is reported and not trusted, so the tag is reported by unpinned-uses as well
        ("check_dup", "check_dup", fixture_config(&["actions-lock", "unpinned-uses"])),
    ] {
        let errs = lint_lock_repository(&lock_dir().join(repo), cfg);
        if let Some(d) = compare(&lock_dir().join(format!("{name}.out")), &errs) {
            panic!("{name}:\n{d}");
        }
    }
}

/// The online rules which would report the `uses:` of the workflows too.
const DRIFT_ONLY: &str = "rules:\n  actions-lock-drift: error\n  impostor-commit: off\n  stale-action-refs: off\n  ref-version-mismatch: off\n  ref-confusion: off\n  archived-uses: off\n  known-vulnerable-actions: off\n";

/// `TestActionsLockDriftOnline`: the pins of the lock file compared with the fixtures of GitHub. Without the online
/// checks nothing is looked up, and so nothing is reported.
#[test]
fn drift_online() {
    let root = lock_dir().join("check_online");
    let errs = lint_lock_repository_with(&root, parse(DRIFT_ONLY), true);
    if let Some(d) = compare(&lock_dir().join("check_online.out"), &errs) {
        panic!("check_online:\n{d}");
    }
    let errs = lint_lock_repository(&root, parse(DRIFT_ONLY));
    assert!(errs.is_empty(), "offline: {errs:?}");
}

/// `TestActionsLockCheckNeverFiresWithoutLockFile`.
#[test]
fn no_finding_without_lock_file() {
    let root = temp_dir("lock-none");
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
    );
    let cfg = parse("rules:\n  actions-lock:\n    level: error\n    pedantic: true\n  actions-lock-drift: error\n");
    let errs = lint_lock_repository(&root, cfg);
    assert!(errs.is_empty(), "{errs:?}");
}

/// `TestActionsLockCheckGivenContent`.
#[test]
fn given_content() {
    let l = linter("", fixture_config(&["actions-lock"]));
    let errs = l.lint(".github/workflows/actions.lock", b"version: 'v0.0.3'\nworkflows: [\n", None).unwrap();
    assert!(errs.len() == 1 && errs[0].id == "actions-lock" && errs[0].message.contains("not valid YAML"), "{errs:?}");
    for src in ["", "- a\n", "version: 1\n", "version: 'v0.1.0'\nworkflows: 3\n", "version: 'v0.0.1'\nworkflows: {}\n"]
    {
        l.lint(".github/workflows/actions.lock", src.as_bytes(), None).unwrap();
    }
}

const ENTRY: &str = "    '.github/workflows/ci.yml':\n        - 'actions/checkout@v6.0.2'\n";
const DEP: &str = "dependencies:\n    'actions/checkout@v6.0.2':\n        ref: 'v6.0.2'\n        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: 1\n        repo_id: 2\n";

/// `TestActionsLockIgnoredWhenNotUsable`: a lock file which is missing, is not YAML, has no usable shape or has a
/// version whose shape is not known changes nothing: every tag is reported.
#[test]
fn lock_file_ignored_when_not_usable() {
    let wf =
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v6.0.2\n";
    let v3 = |rest: &str| format!("version: 'v0.0.3'\nworkflows:\n{rest}");
    let spelled =
        |fields: &str| format!("{}{DEP}    'Actions/Checkout@v6.0.2':\n        ref: 'v6.0.2'\n{fields}", v3(ENTRY));
    let tests: Vec<(&str, Option<String>, bool)> = vec![
        ("valid v0.0.3", Some(v3(&format!("{ENTRY}{DEP}"))), true),
        ("valid v0.0.2", Some(format!("version: 'v0.0.2'\nworkflows:\n{ENTRY}{DEP}")), true),
        (
            "unknown keys are ignored",
            Some(format!("version: 'v0.0.3'\nfuture: {{a: b}}\nworkflows:\n{ENTRY}{DEP}")),
            true,
        ),
        ("no lock file", None, false),
        ("future version", Some(format!("version: 'v0.1.0'\nworkflows:\n{ENTRY}{DEP}")), false),
        ("v0.0.1 is not read", Some(format!("version: 'v0.0.1'\nworkflows:\n{ENTRY}{DEP}")), false),
        ("no version", Some(format!("workflows:\n{ENTRY}{DEP}")), false),
        ("not YAML", Some("version: 'v0.0.3'\nworkflows: [\n".to_string()), false),
        ("not a mapping", Some("- a\n- b\n".to_string()), false),
        ("empty", Some(String::new()), false),
        (
            "workflows is a list",
            Some(format!("version: 'v0.0.3'\nworkflows:\n    - 'actions/checkout@v6.0.2'\n{DEP}")),
            false,
        ),
        ("dependencies is a list", Some(v3(&format!("{ENTRY}dependencies:\n    - a\n"))), false),
        (
            "commit is not a digest",
            Some(v3(&format!(
                "{ENTRY}{}",
                DEP.replace("sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd", "sha1-de0fac")
            ))),
            false,
        ),
        (
            "no commit",
            Some(v3(&format!(
                "{ENTRY}{}",
                DEP.replace("        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n", "")
            ))),
            false,
        ),
        (
            "ref of the dependency differs",
            Some(v3(&format!("{ENTRY}{}", DEP.replace("ref: 'v6.0.2'", "ref: 'v6'")))),
            false,
        ),
        ("no dependency entry", Some(v3(ENTRY)), false),
        (
            "workflow is not listed",
            Some(v3(&format!("    '.github/workflows/other.yml':\n        - 'actions/checkout@v6.0.2'\n{DEP}"))),
            false,
        ),
        (
            "path is not the one of the workflow",
            Some(v3(&format!("    'ci.yml':\n        - 'actions/checkout@v6.0.2'\n{DEP}"))),
            false,
        ),
        (
            "a workflow listed twice, the first pins",
            Some(v3(&format!("{ENTRY}    '.github/workflows/ci.yml':\n        - 'other/action@v1'\n{DEP}"))),
            false,
        ),
        (
            "a workflow listed twice, the last pins",
            Some(v3(&format!("    '.github/workflows/ci.yml':\n        - 'other/action@v1'\n{ENTRY}{DEP}"))),
            false,
        ),
        ("a dependency listed twice", Some(v3(&format!("{ENTRY}{DEP}{}", DEP.replace("dependencies:\n", "")))), false),
        (
            "a key twice in a dependency",
            Some(v3(&format!("{ENTRY}{DEP}        commit: 'sha1-0000000000000000000000000000000000000000'\n"))),
            false,
        ),
        ("version twice", Some(format!("version: 'v0.0.3'\nversion: 'v0.0.3'\nworkflows:\n{ENTRY}{DEP}")), false),
        (
            "a dependency under two spellings with other metadata",
            Some(spelled(
                "        commit: 'sha1-0000000000000000000000000000000000000000'\n        owner_id: 1\n        repo_id: 2\n",
            )),
            false,
        ),
        (
            "two spellings, an owner_id missing and 0",
            Some(spelled("        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        repo_id: 2\n")),
            false,
        ),
        (
            "two spellings, an extra invalid uses item",
            Some(spelled(
                "        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: 1\n        repo_id: 2\n        uses:\n            - 'not a pin'\n",
            )),
            false,
        ),
        (
            "two spellings, a quoted and a plain id",
            Some(spelled(
                "        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: '1'\n        repo_id: 2\n",
            )),
            false,
        ),
        (
            "a dependency under two spellings with the same metadata",
            Some(spelled(
                "        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: 1\n        repo_id: 2\n",
            )),
            true,
        ),
    ];
    for (i, (name, lock, want_pins)) in tests.into_iter().enumerate() {
        let root = temp_dir(&format!("lock-usable-{i}"));
        write(&root, ".github/workflows/ci.yml", wf);
        if let Some(lock) = lock {
            write(&root, ".github/workflows/actions.lock", &lock);
        }
        let errs = lint_lock_project(&root, fixture_config(&["unpinned-uses"]));
        let reported = errs.iter().filter(|e| e.id == "unpinned-uses").count();
        assert_eq!(reported, if want_pins { 0 } else { 1 }, "{name}: {errs:?}");
    }
}

/// `TestActionsLockFoundFromAPath`: the linter is not given the project of the file: it finds the repository.
#[test]
fn lock_file_found_from_a_path() {
    let root = temp_dir("lock-found");
    write(&root, ".git/HEAD", "ref: refs/heads/main\n");
    let lock = std::fs::read_to_string(lock_dir().join("covered/.github/workflows/actions.lock")).unwrap();
    write(&root, ".github/workflows/actions.lock", &lock);
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v6.0.2\n      - uses: actions/checkout@v6\n",
    );
    let r = root.to_string_lossy().into_owned();
    let l = linter(&r, fixture_config(&["unpinned-uses"]));
    let errs = l.lint_file(&format!("{r}/.github/workflows/ci.yml"), None).unwrap();
    assert!(errs.len() == 1 && errs[0].line == 7, "only the second step must be reported: {errs:?}");
}

/// `TestActionsLockDoesNotApplyToActionMetadata`: an action's metadata is not a workflow of the lock file, even when
/// the path is listed.
#[test]
fn lock_file_does_not_apply_to_action_metadata() {
    let root = temp_dir("lock-action-meta");
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./\n",
    );
    write(
        &root,
        "action.yml",
        "name: x\ndescription: x\nruns:\n  using: composite\n  steps:\n    - uses: actions/checkout@v6.0.2\n",
    );
    write(
        &root,
        ".github/workflows/actions.lock",
        &format!("version: 'v0.0.3'\nworkflows:\n    'action.yml':\n        - 'actions/checkout@v6.0.2'\n{DEP}"),
    );
    let r = root.to_string_lossy().into_owned();
    let l = linter(&r, fixture_config(&["unpinned-uses"]));
    let proj = Arc::new(Project::with_config(&r, None));
    let errs = l.lint_file(&format!("{r}/action.yml"), Some(proj)).unwrap();
    assert!(errs.len() == 1 && errs[0].id == "unpinned-uses", "{errs:?}");
}

const LOCK_PINNED: &str = "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v6.0.2'\n\
dependencies:\n    'actions/checkout@v6.0.2':\n        ref: 'v6.0.2'\n        commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'\n        owner_id: 1\n        repo_id: 2\n";

const BUILD_HEAD: &str = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n";

/// `TestActionsLockStaleOnlyFromCompleteUsage`: a stale pin is reported only from a complete picture of what the
/// workflow uses.
#[test]
fn stale_only_from_complete_usage() {
    for (i, (name, steps, stale)) in [
        ("a valid workflow without the action", "      - run: echo\n", true),
        ("a valid workflow with the action", "      - uses: actions/checkout@v6.0.2\n", false),
        ("a step with both uses and run", "      - uses: actions/checkout@v6.0.2\n        run: echo\n", false),
        ("a step which lost its uses to an error", "      - name: x\n        uses: [actions/checkout@v6.0.2]\n", false),
        ("an unknown key next to the step", "      - uses: actions/other@v1\n        bogus: 1\n", false),
        ("an expression in uses", "      - uses: ${{ matrix.action }}\n", false),
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp_dir(&format!("lock-stale-{i}"));
        write(&root, ".github/workflows/ci.yml", &format!("{BUILD_HEAD}{steps}"));
        write(&root, ".github/workflows/actions.lock", LOCK_PINNED);
        let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
        let got = errs.iter().any(|e| e.message.contains("does not use it"));
        assert_eq!(got, stale, "{name}: {errs:?}");
    }

    // The same for a local action: its metadata has an error, so what it uses is not known
    let root = temp_dir("lock-stale-action");
    write(&root, ".github/workflows/ci.yml", &format!("{BUILD_HEAD}      - uses: $/.github/actions/setup\n"));
    write(
        &root,
        ".github/actions/setup/action.yml",
        "name: setup\ndescription: setup\nruns:\n  using: composite\n  steps:\n    - name: x\n      uses: [actions/checkout@v6.0.2]\n",
    );
    write(&root, ".github/workflows/actions.lock", LOCK_PINNED);
    for e in lint_lock_repository(&root, fixture_config(&["actions-lock"])) {
        assert!(!e.message.contains("does not use it"), "a local action with a parse error is not fully read: {e:?}");
    }
}

const LOCK_DEPS_FOR_ACTIONS: &str = concat!(
    "dependencies:\n",
    "    'jdx/mise-action@v5.1.1':\n        ref: 'v5.1.1'\n        commit: 'sha1-1111111111111111111111111111111111111111'\n        owner_id: 1\n        repo_id: 2\n",
    "    'actions/cache@v6.1.0':\n        ref: 'v6.1.0'\n        commit: 'sha1-2222222222222222222222222222222222222222'\n        owner_id: 3\n        repo_id: 4\n",
);

const COMPOSITE_ACTION: &str = "name: setup\ndescription: setup\nruns:\n  using: composite\n  steps:\n    - uses: jdx/mise-action@v5.1.1\n    - uses: actions/cache@v6.1.0\n      with: {path: x, key: y}\n";

fn workflow_running_setup(job: &str) -> String {
    format!(
        "on: push\njobs:\n  {job}:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: $/.github/actions/setup\n"
    )
}

/// `TestActionsLockCoversLocalActions`: the steps of a local action are pinned when every workflow which runs it lists
/// them.
#[test]
fn lock_file_covers_local_actions() {
    let lock = |ci: &str, release: &str| {
        let mut s = String::from("version: 'v0.0.2'\nworkflows:\n");
        if !ci.is_empty() {
            s += &format!("    '.github/workflows/ci.yml':\n{ci}");
        }
        if !release.is_empty() {
            s += &format!("    '.github/workflows/release.yml':\n{release}");
        }
        s + LOCK_DEPS_FOR_ACTIONS
    };
    let both = "        - 'actions/cache@v6.1.0'\n        - 'jdx/mise-action@v5.1.1'\n";
    let only_mise = "        - 'jdx/mise-action@v5.1.1'\n";
    for (i, (name, lock, workflows, want)) in [
        ("the only caller lists both", lock(both, ""), vec!["ci"], 0),
        ("the caller lists one of them", lock(only_mise, ""), vec!["ci"], 1),
        ("two callers list both", lock(both, both), vec!["ci", "release"], 0),
        ("one of two callers lists one", lock(both, only_mise), vec!["ci", "release"], 1),
        ("one of two callers is not listed", lock(both, ""), vec!["ci", "release"], 2),
        ("no workflow runs the action", lock(both, ""), vec![], 2),
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp_dir(&format!("lock-local-{i}"));
        write(&root, ".github/workflows/actions.lock", &lock);
        write(&root, ".github/actions/setup/action.yml", COMPOSITE_ACTION);
        write(
            &root,
            ".github/workflows/other.yml",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        );
        for n in workflows {
            write(&root, &format!(".github/workflows/{n}.yml"), &workflow_running_setup("build"));
        }
        let r = root.to_string_lossy().into_owned();
        let l = linter(&r, fixture_config(&["unpinned-uses"]));
        let proj = Arc::new(Project::with_config(&r, None));
        let errs = l.lint_file(&format!("{r}/.github/actions/setup/action.yml"), Some(proj)).unwrap();
        let got = errs.iter().filter(|e| e.id == "unpinned-uses").count();
        assert_eq!(got, want, "{name}: {errs:?}");
    }
}

/// `TestActionsLockEveryCallerOfALocalAction`: a local action which several workflows run is judged for each of them,
/// and the message names the workflow. The version comment is one finding for the line.
#[test]
fn every_caller_of_a_local_action() {
    let sha = "49933ea5288caeca8642d1e84afbd3f7d6820020";
    let root = temp_dir("lock-every-caller");
    write(
        &root,
        ".github/actions/setup/action.yml",
        &format!(
            "name: setup\ndescription: setup\nruns:\n  using: composite\n  steps:\n    - uses: actions/setup-node@{sha} # v4.0.0\n"
        ),
    );
    for n in ["a", "b", "c", "d"] {
        write(&root, &format!(".github/workflows/{n}.yml"), &workflow_running_setup("build"));
    }
    let pin = |name: &str, key: &str| format!("    '.github/workflows/{name}.yml':\n        - '{key}'\n");
    let dep = |r: &str, c: &str| {
        format!("        ref: '{r}'\n        commit: '{c}'\n        owner_id: 44036562\n        repo_id: 178564337\n")
    };
    let lock = format!(
        "version: 'v0.0.3'\nworkflows:\n{}{}{}{}dependencies:\n    'actions/checkout@v4':\n{}    'actions/setup-node@v3':\n{}    'actions/setup-node@{sha}':\n{}",
        pin("a", &format!("actions/setup-node@{sha}")),
        pin("b", "actions/checkout@v4"),
        pin("c", "actions/setup-node@v3"),
        pin("d", &format!("actions/setup-node@{sha}")),
        dep("v4", "sha1-1111111111111111111111111111111111111111"),
        dep("v3", "sha1-2222222222222222222222222222222222222222"),
        dep("v4.0.2", &format!("sha1-{sha}")),
    );
    write(&root, ".github/workflows/actions.lock", &lock);
    let r = root.to_string_lossy().into_owned();
    let l = linter(&r, parse("rules:\n  actions-lock:\n    level: error\n    pedantic: true\n"));
    let proj = Arc::new(Project::with_config(&r, None));
    let errs = l.lint_file(&format!("{r}/.github/actions/setup/action.yml"), Some(proj)).unwrap();
    let (mut missing, mut other, mut comment) = (0, 0, 0);
    for e in &errs {
        if e.message.contains("workflow \".github/workflows/b.yml\"") && e.message.contains("is not in") {
            missing += 1;
        } else if e.message.contains("workflow \".github/workflows/c.yml\"") && e.message.contains("which pins") {
            other += 1;
        } else if e.message.contains("version comment") {
            comment += 1;
        }
    }
    assert!(missing == 1 && other == 1 && comment == 1 && errs.len() == 3, "{errs:?}");
}

/// `TestActionsLockSHA256`: a SHA-256 commit is a full commit hash, so a key which is one is compared with its commit,
/// and the identity of the repository is checked online for its pin.
#[test]
fn sha256_commits() {
    let h = "a".repeat(64);
    let root = temp_dir("lock-sha256");
    write(
        &root,
        ".github/workflows/ci.yml",
        &format!(
            "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@{h}\n"
        ),
    );
    let bad = format!(
        "    'actions/setup-node@{h}':\n        ref: 'v4.0.2'\n        commit: 'sha256-{}'\n        owner_id: 44036562\n        repo_id: 1\n",
        "b".repeat(64)
    );
    write(
        &root,
        ".github/workflows/actions.lock",
        &format!(
            "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/setup-node@{h}'\ndependencies:\n{bad}"
        ),
    );
    let cfg = parse("rules:\n  actions-lock: error\n  actions-lock-drift: error\n");
    let errs = lint_lock_repository(&root, cfg);
    assert!(errs.len() == 1 && errs[0].message.contains("is another commit"), "{errs:?}");

    let cfg = parse(&format!("{DRIFT_ONLY}  actions-lock: error\n"));
    let errs = lint_lock_repository_with(&root, cfg, true);
    let mismatch = errs.iter().filter(|e| e.message.contains("is another commit")).count();
    let replaced = errs.iter().filter(|e| e.message.contains("not the repository which was locked")).count();
    assert!(mismatch == 1 && replaced == 1 && errs.len() == 2, "{errs:?}");
}

/// `lockListsWorkflow`: a workflow which the lock file lists gets no pin fix, since a commit SHA in `uses:` can fail
/// the lock check; a workflow which it does not list gets the fix.
#[test]
fn no_pin_fix_for_a_locked_workflow() {
    let root = temp_dir("lock-pin-fix");
    // The lock file pins checkout, not setup-node, which unpinned-uses reports
    let wf = "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/setup-node@v4\n";
    write(&root, ".github/workflows/locked.yml", wf);
    write(&root, ".github/workflows/free.yml", wf);
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/locked.yml':\n        - 'actions/checkout@v4'\ndependencies:\n    'actions/checkout@v4':\n        ref: 'v4'\n        commit: 'sha1-1111111111111111111111111111111111111111'\n        owner_id: 44036562\n        repo_id: 197814629\n",
    );
    let r = root.to_string_lossy().into_owned();
    let lint = |name: &str, cfg: &str| {
        let l = online_linter(&r, parse(cfg));
        let proj = Arc::new(Project::with_config(&r, None));
        l.lint_file(&format!("{r}/.github/workflows/{name}"), Some(proj)).unwrap()
    };
    let reason = |errs: &[Error]| -> Vec<String> {
        errs.iter()
            .filter(|e| e.id == "unpinned-uses")
            .map(|e| e.no_fix.as_ref().map(|n| n.reason.clone()).unwrap_or_default())
            .collect()
    };
    let cfg = "rules:\n  unpinned-uses: error\n";
    let locked = reason(&lint("locked.yml", cfg));
    let free = reason(&lint("free.yml", cfg));
    assert!(!locked.is_empty() && locked.iter().all(|r| r.contains("which pins the version")), "{locked:?}");
    assert!(!free.is_empty() && free.iter().all(|r| !r.contains("which pins the version")), "{free:?}");
}

/// `TestActionsLockNoPinFixInLockedWorkflow` (actions_lock_fix_test.go): a commit SHA written in uses: is a ref the
/// lock file has no entry for, so for a workflow which the lock file lists the online fix which pins a tag to a SHA is
/// not offered, and the finding says why. It is offered for a workflow which is not listed.
#[test]
fn no_pin_fix_in_locked_workflow() {
    let root = temp_dir("lock-no-pin-fix");
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v4.2.2'\ndependencies:\n    'actions/checkout@v4.2.2':\n        ref: 'v4.2.2'\n        commit: 'sha1-11bd71901bbe5b1630ceea73d27597364c9af683'\n        owner_id: 1\n        repo_id: 2\n",
    );
    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4.2.2\n      - uses: actions/setup-node@v4\n";
    let r = root.to_string_lossy().into_owned();
    let lint = |name: &str| {
        // `unpinnedConfig`
        let mut cfg = common::without_missing_timeout(Config::default());
        cfg.rules.insert("unpinned-uses".into(), jactionlint_config::RuleConfig::with_level(Severity::Error));
        let l = online_linter(&r, cfg);
        let proj = Arc::new(Project::with_config(&r, None));
        l.lint(&format!("{r}/.github/workflows/{name}"), src.as_bytes(), Some(proj)).unwrap()
    };

    // The listed workflow: the pinned action is accepted, the other has no fix, and it says why
    let errs = lint("ci.yml");
    assert!(
        errs.len() == 1 && errs[0].id == "unpinned-uses" && errs[0].line == 7,
        "want one finding for setup-node: {errs:?}"
    );
    assert!(errs[0].fix.is_none(), "no fix for a workflow of the lock file: {:?}", errs[0].fix);
    let nf = errs[0].no_fix.as_ref();
    assert!(
        nf.is_some_and(|n| n.code == NoFixCode::NeedsJudgment && n.reason.contains("gh actions-lock")),
        "the reason must name the tool which adds the entry: {nf:?}"
    );

    // A workflow which the lock file does not list gets the fix of every tag
    let errs = lint("other.yml");
    let fixes = errs.iter().filter(|e| e.id == "unpinned-uses" && e.fix.is_some()).count();
    assert_eq!(fixes, 2, "want 2 fixes in the workflow which is not listed: {errs:?}");
}

/// `TestActionsLockIsScopedToTheLinter`: another Linter over the same project reads the lock file again.
#[test]
fn lock_file_is_scoped_to_the_linter() {
    let root = temp_dir("lock-scoped");
    write(&root, ".github/workflows/ci.yml", &format!("{BUILD_HEAD}      - uses: actions/checkout@v6.0.2\n"));
    write(&root, ".github/workflows/actions.lock", LOCK_PINNED);
    let r = root.to_string_lossy().into_owned();
    let proj = Arc::new(Project::with_config(&r, None)); // the same Project for both runs
    let lint = || {
        let l = linter(&r, fixture_config(&["unpinned-uses"]));
        l.lint_file(&format!("{r}/.github/workflows/ci.yml"), Some(proj.clone())).unwrap().len()
    };
    assert_eq!(lint(), 0, "the lock file pins the action");
    write(&root, ".github/workflows/actions.lock", "version: 'v0.0.3'\n");
    assert_eq!(lint(), 1, "the lock file changed and lists nothing now, a new run must read it again");
}

/// `TestActionsLockIsAFileOfTheRepository`: the repository mode lints the lock file with the workflows, and only when
/// there is one.
#[test]
fn lock_file_is_a_file_of_the_repository() {
    let root = temp_dir("lock-repo-file");
    write(&root, ".git/HEAD", "ref: refs/heads/main\n");
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    let r = root.to_string_lossy().into_owned();
    let cfg = fixture_config(&["actions-lock"]);
    let errs = linter(&r, cfg.clone()).lint_repository(&r).unwrap();
    assert!(errs.is_empty(), "{errs:?}");
    // A lock file which does not list the workflow has an unknown version: its finding shows that it was linted
    write(&root, ".github/workflows/actions.lock", "version: 'v9'\n");
    let errs = linter(&r, cfg).lint_repository(&r).unwrap();
    assert!(
        errs.len() == 1 && errs[0].filepath.replace('\\', "/").ends_with(".github/workflows/actions.lock"),
        "{errs:?}"
    );
}

/// `TestActionsLockDocsExample`: the example of "GitHub Actions lock file" in docs/checks.md is the output for
/// testdata/actions_lock/docs_example.
#[test]
fn docs_example() {
    let root = temp_dir("lock-docs-example");
    for rel in ["ci.yml", "actions.lock"] {
        let b = std::fs::read_to_string(lock_dir().join("docs_example/.github/workflows").join(rel)).unwrap();
        write(&root, &format!(".github/workflows/{rel}"), &b);
    }
    write(&root, ".git/HEAD", "ref: refs/heads/main\n");
    let r = root.to_string_lossy().into_owned();
    let (out, buf) = Output::buffer();
    let opts = LinterOptions {
        working_dir: r.clone(),
        color: jactionlint::ColorOption::Never,
        config: Some(fixture_config(&["actions-lock"])),
        ..Default::default()
    };
    let l = Linter::new(out, Output::discard(), opts).unwrap();
    l.lint_repository(&r).unwrap();

    let doc = std::fs::read_to_string(common::root().join("docs/checks.md")).unwrap().replace("\r\n", "\n");
    let sec = &doc[doc.find("<a id=\"check-actions-lock\"></a>").expect("no section for the lock file")..];
    let marker = "The output of `jactionlint` for this repository:\n\n```\n";
    let sec = &sec[sec.find(marker).expect("the section has no example output") + marker.len()..];
    let want = sec[..sec.find("\n```").expect("the output block is not closed")].trim();
    let got = buf.text().replace("\r\n", "\n").replace('\\', "/");
    assert_eq!(got.trim(), want, "the output of the example in docs/checks.md is stale");
}

/// A cycle found in a dependency which another one visits: like v2, the caller whose loop goes on reports its own edge
/// back too.
#[test]
fn every_edge_back_of_a_nested_cycle() {
    let root = temp_dir("lock-nested-cycle");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    let dep = |key: &str, sha: char, uses: &str| {
        format!(
            "    '{key}':\n        ref: 'v4'\n        commit: 'sha1-{}'\n        owner_id: 1\n        repo_id: 2\n        uses: [{uses}]\n",
            sha.to_string().repeat(40)
        )
    };
    let lock = format!(
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml': []\ndependencies:\n{}{}",
        dep("a/node@v4", '0', "'a/cache@v4', 'a/node@v4'"),
        dep("a/cache@v4", '1', "'a/node@v4'")
    );
    write(&root, ".github/workflows/actions.lock", &lock);
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    let got: Vec<String> = errs
        .iter()
        .filter(|e| e.message.contains("cycle"))
        .map(|e| format!("{}:{}: {}", e.line, e.column, e.message))
        .collect();
    assert_eq!(
        got,
        [
            "10:30: dependency \"a/node@v4\" uses \"a/node@v4\", which uses it back: the dependencies must not form a cycle",
            "16:16: dependency \"a/cache@v4\" uses \"a/node@v4\", which uses it back: the dependencies must not form a cycle",
        ]
    );
}

/// A chain of dependencies as long as a lock file under its size limit allows: the checks of cycles and of the
/// entries which no workflow reaches walk it without recursion, so that it cannot overflow the stack of a thread.
#[test]
fn long_dependency_chain() {
    let root = temp_dir("lock-long-chain");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: o/a0@v\n",
    );
    const N: usize = 8000;
    let sha = "0".repeat(40);
    let mut lock =
        String::from("version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml': ['o/a0@v']\ndependencies:\n");
    for i in 0..N {
        // the last one uses the first one back: one cycle, at the far end of the chain
        let next = (i + 1) % N;
        lock.push_str(&format!(
            "    'o/a{i}@v': {{ref: v, commit: sha1-{sha}, owner_id: 1, repo_id: 2, uses: ['o/a{next}@v']}}\n"
        ));
    }
    assert!(lock.len() < 1 << 20, "the lock file is {} bytes", lock.len());
    write(&root, ".github/workflows/actions.lock", &lock);
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    let cycles: Vec<&str> = errs.iter().filter(|e| e.message.contains("cycle")).map(|e| e.message.as_str()).collect();
    assert_eq!(
        cycles,
        [format!(
            "dependency \"o/a{}@v\" uses \"o/a0@v\", which uses it back: the dependencies must not form a cycle",
            N - 1
        )]
    );
    // every entry is reached from the workflow through the chain
    assert!(!errs.iter().any(|e| e.message.contains("no workflow")), "{errs:#?}");
}

/// The fix which prunes the entry of a deleted workflow walks the same long chain: what the pins reach, and what an
/// ignored entry keeps, without recursion. Entries without their other keys make the longest chain a lock file under
/// its size limit can hold: they are problems of their own, which do not stop the checks.
#[test]
fn fix_over_long_dependency_chain() {
    let root = temp_dir("lock-fix-long-chain");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: o/0@v\n",
    );
    const N: usize = 25_000;
    let mut lock = String::from(
        "version: 'v0.0.3'\nworkflows:\n  '.github/workflows/ci.yml': ['o/0@v']\n  '.github/workflows/gone.yml': ['o/0@v']\ndependencies:\n",
    );
    // a dependency which no workflow uses, whose finding is ignored: it stays with the chain it uses
    lock.push_str("  'o/x@v': {uses: ['o/0@v']} # jactionlint ignore=actions-lock\n");
    for i in 0..N {
        let uses = if i + 1 < N { format!("'o/{}@v'", i + 1) } else { String::new() };
        lock.push_str(&format!("  'o/{i}@v': {{uses: [{uses}]}}\n"));
    }
    assert!(lock.len() < 1 << 20, "the lock file is {} bytes", lock.len());
    write(&root, ".github/workflows/actions.lock", &lock);
    let (got, applied, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    assert_eq!(applied, 1);
    assert_eq!(got, lock.replace("  '.github/workflows/gone.yml': ['o/0@v']\n", ""));
}

/// Copies the directory `from` into `to`.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &p);
        } else {
            std::fs::copy(e.path(), p).unwrap();
        }
    }
}

/// `fixLockRoot`: `--fix` on the workflows and the lock file of the repository. It returns the lock file after the
/// fixes, the number of fixes applied and the findings which remain.
fn fix_lock_root(root: &Path, cfg: &Config) -> (String, usize, Vec<Error>) {
    let r = root.to_string_lossy().into_owned();
    let l = linter(&r, cfg.clone());
    let proj = Arc::new(Project::with_config(&r, None));
    let mut files = project_workflow_files(&proj.workflows_dir()).unwrap();
    files.extend(proj.actions_lock_files());
    let opts = jactionlint::linter::fix::FixOptions::new(jactionlint_fix::FixMode::Safe);
    let res = l.fix_files(&files, Some(proj), &opts).unwrap();
    assert!(res.failures.is_empty(), "fix refused: {:?}", res.failures);
    let lock = std::fs::read_to_string(root.join(".github/workflows/actions.lock")).unwrap();
    (lock, res.applied, res.errors)
}

fn is_stale(e: &Error) -> bool {
    e.message.contains("does not use it")
        || e.message.contains("is not used by any workflow")
        || e.message.contains("does not exist")
}

/// `TestActionsLockFixPrunes`: the entries which nothing uses are removed and the rest of the file is left as it was.
/// Fixing again changes nothing.
#[test]
fn fix_prunes() {
    for name in ["check_err", "check_gone", "docs_example"] {
        let root = temp_dir(&format!("lock-prune-{name}"));
        copy_dir(&lock_dir().join(name), &root);
        let (got, applied, errs) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
        let want = std::fs::read_to_string(lock_dir().join(format!("{name}.fixed"))).unwrap();
        assert_eq!(got, want, "{name}: the lock file after the fixes");
        assert!(applied > 0, "{name}: no fix of actions-lock was applied");
        assert!(!errs.iter().any(is_stale), "{name}: a stale entry remains: {errs:?}");
    }
}

/// `TestActionsLockFixOrNoFix`: every finding of the lock file which reports an entry nothing uses carries a fix or
/// says why it has none, and the findings which need GitHub say to run gh actions-lock.
#[test]
fn fix_or_no_fix() {
    let errs = lint_lock_repository(&lock_dir().join("check_err"), fixture_config(&["actions-lock"]));
    let mut fixes = 0;
    for e in &errs {
        assert!(e.fix.is_some() || e.no_fix.is_some(), "neither a fix nor a reason: {e:?}");
        if let Some(f) = &e.fix {
            fixes += 1;
            assert!(!f.unsafe_, "removing an entry nothing uses is safe: {e:?}");
        }
        if e.filepath.ends_with(".yml") {
            assert!(e.no_fix.as_ref().is_some_and(|n| n.reason.contains("gh actions-lock")), "{e:?}");
        }
    }
    assert!(fixes > 0, "no finding carries a fix");
}

const CHECKOUT_LOCK: &str = "    'actions/checkout@v4':\n        ref: 'v4'\n        commit: 'sha1-11d5960a326750d5838078e36cf38b85af677262'\n        owner_id: 44036562\n        repo_id: 197814629\n";
const CI_CHECKOUT: &str =
    "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";

/// `TestActionsLockFixUnknownVersion`: a lock file whose version jactionlint does not know is never trusted, so it is
/// never edited either.
#[test]
fn fix_unknown_version() {
    let root = temp_dir("lock-fix-version");
    let lock = "version: 'v9.9.9'\nworkflows:\n    '.github/workflows/gone.yml':\n        - 'actions/checkout@v4'\ndependencies: {}\n";
    write(&root, ".github/workflows/actions.lock", lock);
    write(
        &root,
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    let (got, applied, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    assert!(got == lock && applied == 0, "the lock file of an unknown version was changed ({applied} fixes):\n{got}");
}

/// `TestActionsLockFixCRLF`: CRLF line ends are kept, and the whole lines of the entries are removed.
#[test]
fn fix_crlf() {
    let root = temp_dir("lock-fix-crlf");
    let lf = format!(
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v4'\n    '.github/workflows/gone.yml':\n        - 'actions/checkout@v4'\ndependencies:\n{CHECKOUT_LOCK}"
    );
    write(&root, ".github/workflows/actions.lock", &lf.replace('\n', "\r\n"));
    write(&root, ".github/workflows/ci.yml", CI_CHECKOUT);
    let (got, _, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    let want = lf
        .replacen("    '.github/workflows/gone.yml':\n        - 'actions/checkout@v4'\n", "", 1)
        .replace('\n', "\r\n");
    assert_eq!(got, want);
}

/// `TestActionsLockFixFlowStyle`: an entry written in the flow style is not rewritten: the finding says why it has no
/// fix.
#[test]
fn fix_flow_style() {
    let root = temp_dir("lock-fix-flow");
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows: {'.github/workflows/gone.yml': ['actions/checkout@v4']}\ndependencies: {}\n",
    );
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    let gone: Vec<&Error> = errs.iter().filter(|e| e.message.contains("gone.yml\" does not exist")).collect();
    assert!(!gone.is_empty(), "the gone workflow is not reported: {errs:?}");
    for e in gone {
        assert!(
            e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::UnsupportedShape),
            "a flow collection must not be edited: {e:?}"
        );
    }
}

/// `TestActionsLockFixShapes`: shapes of YAML which gh actions-lock does not write but a person can: the fixes keep
/// the file what it was without the entries, or are not offered.
#[test]
fn fix_shapes() {
    let cache = "    'actions/cache@v4':\n        ref: 'v4'\n        commit: 'sha1-0057852bfaa89a56745cba8c7296529d2fc39830'\n        owner_id: 44036562\n        repo_id: 54212171\n";
    for (i, (name, lock, want)) in [
        (
            // The items of a list at the indentation of the key of the workflow belong to it
            "same indent list",
            format!(
                "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/gone.yml':\n    - 'actions/cache@v4'\n    '.github/workflows/ci.yml':\n    - 'actions/checkout@v4'\ndependencies:\n{CHECKOUT_LOCK}{cache}"
            ),
            format!(
                "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n    - 'actions/checkout@v4'\ndependencies:\n{CHECKOUT_LOCK}"
            ),
        ),
        (
            // The comments between the entries of a collection which is emptied stay, after the empty value
            "comments of an emptied collection",
            format!(
                "version: 'v0.0.3'\nworkflows:\n    # onboarded one by one\n    '.github/workflows/gone.yml':\n        - 'actions/cache@v4'\ndependencies:\n    # resolved by gh actions-lock\n{cache}"
            ),
            "version: 'v0.0.3'\nworkflows: {}\n    # onboarded one by one\ndependencies: {}\n    # resolved by gh actions-lock\n"
                .to_string(),
        ),
        (
            // The comment of the key line stays after the empty value
            "comment of the key",
            format!(
                "version: 'v0.0.3'\nworkflows: # one by one\n    '.github/workflows/gone.yml':\n        - 'actions/cache@v4'\ndependencies:   # resolved\n{cache}"
            ),
            "version: 'v0.0.3'\nworkflows: {} # one by one\ndependencies: {}   # resolved\n".to_string(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp_dir(&format!("lock-fix-shape-{i}"));
        write(&root, ".github/workflows/actions.lock", &lock);
        write(&root, ".github/workflows/ci.yml", CI_CHECKOUT);
        let (got, _, errs) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
        assert_eq!(got, want, "{name}");
        assert!(errs.is_empty(), "{name}: findings remain: {errs:?}");
    }
}

/// `TestActionsLockUnreadableWorkflowIsKept`: a workflow which exists but cannot be read is not reported as deleted,
/// so its entry is not removed.
#[test]
fn unreadable_workflow_is_kept() {
    let root = temp_dir("lock-fix-unreadable");
    write(
        &root,
        ".github/workflows/actions.lock",
        &format!(
            "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/odd.yml':\n        - 'actions/checkout@v4'\ndependencies:\n{CHECKOUT_LOCK}"
        ),
    );
    // A directory where the workflow is: it exists, and reading it fails
    std::fs::create_dir_all(root.join(".github/workflows/odd.yml")).unwrap();
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    for e in &errs {
        assert!(
            !e.message.contains("does not exist")
                && !e.message.contains("is not used by any workflow")
                && e.fix.is_none(),
            "the entry of a workflow which was not read must stay: {e:?}"
        );
    }
}

/// `TestActionsLockFixKeepsAnchors`: an anchor which an alias outside the deleted entry refers to: deleting its line
/// would break the file, so the result is read again and the fix is not offered.
#[test]
fn fix_keeps_anchors() {
    let root = temp_dir("lock-fix-anchor");
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/gone.yml': &saved []\ndependencies: {}\nmetadata: *saved\n",
    );
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    let gone: Vec<&Error> = errs.iter().filter(|e| e.message.contains("does not exist")).collect();
    assert!(!gone.is_empty(), "the gone workflow is not reported: {errs:?}");
    for e in gone {
        assert!(
            e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::UnsupportedShape),
            "the anchor must not be deleted: {e:?}"
        );
    }
}

/// `TestActionsLockFixRespectsIgnores`: a finding which an ignore comment drops keeps its entry, and the dependencies
/// the entry uses: the fixes of the others delete only their own entries.
#[test]
fn fix_respects_ignores() {
    let root = temp_dir("lock-fix-ignores");
    copy_dir(&lock_dir().join("docs_example"), &root);
    let path = root.join(".github/workflows/actions.lock");
    let src = std::fs::read_to_string(&path).unwrap().replacen(
        "        - 'actions/cache@v4'\n",
        "        - 'actions/cache@v4' # jactionlint ignore=actions-lock\n",
        1,
    );
    std::fs::write(&path, src).unwrap();
    let (got, _, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    assert!(
        got.contains("'actions/cache@v4' # jactionlint ignore=actions-lock")
            && got.contains("    'actions/cache@v4':\n"),
        "the ignored pin and its dependency must stay:\n{got}"
    );
    assert!(!got.contains("checkout"), "the pin which is not ignored and its dependency must be removed:\n{got}");
}

/// `TestActionsLockFixKeepsDependenciesOfUnreadWorkflows`: when a workflow which stays was not read, it may use what
/// a deleted entry pinned: the fix deletes the entry but keeps the dependencies.
#[test]
fn fix_keeps_dependencies_of_unread_workflows() {
    let root = temp_dir("lock-fix-unread");
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/gone.yml':\n        - 'actions/cache@v4'\n    '.github/workflows/odd.yml': []\ndependencies:\n    'actions/cache@v4':\n        ref: 'v4'\n        commit: 'sha1-0c45773b623bea8c8e75f6c82b208c3cf94ea4f9'\n        owner_id: 44036562\n        repo_id: 162133364\n",
    );
    std::fs::create_dir_all(root.join(".github/workflows/odd.yml")).unwrap();
    let (got, _, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    assert!(!got.contains("gone.yml"), "the entry of the deleted workflow must be removed:\n{got}");
    assert!(
        got.contains("    'actions/cache@v4':\n"),
        "the dependency which the unread workflow may use must stay:\n{got}"
    );
}

/// Findings whose fixes together empty a collection share one fix, on the first of them; the others say so.
#[test]
fn fixes_which_empty_a_collection_are_one() {
    let root = temp_dir("lock-fix-group");
    write(
        &root,
        ".github/workflows/actions.lock",
        &format!(
            "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/a.yml':\n        - 'actions/checkout@v4'\n    '.github/workflows/b.yml':\n        - 'actions/checkout@v4'\ndependencies:\n{CHECKOUT_LOCK}"
        ),
    );
    let errs = lint_lock_repository(&root, fixture_config(&["actions-lock"]));
    assert_eq!(errs.len(), 2, "{errs:?}");
    let f = errs[0].fix.as_ref().expect("the first finding carries the fix");
    assert_eq!(f.description, "Remove the entries of the lock file which nothing uses");
    let why = errs[1].no_fix.as_ref().unwrap();
    assert_eq!(why.code, NoFixCode::EditConflict);
    assert!(why.reason.starts_with("the fix of the finding at line 3 removes this entry too"), "{}", why.reason);
    let (got, _, _) = fix_lock_root(&root, &fixture_config(&["actions-lock"]));
    assert_eq!(got, "version: 'v0.0.3'\nworkflows: {}\ndependencies: {}\n");
}

/// `TestActionsLockOptionOffKeepsThePinFix`: with "actions-lock: false" the lock file is ignored, also by the pin
/// fix: the workflow is fixed as if it was not listed.
#[test]
fn option_off_keeps_the_pin_fix() {
    let root = temp_dir("lock-pin-off");
    write(
        &root,
        ".github/workflows/actions.lock",
        "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v4.2.2'\ndependencies:\n    'actions/checkout@v4.2.2':\n        ref: 'v4.2.2'\n        commit: 'sha1-11bd71901bbe5b1630ceea73d27597364c9af683'\n        owner_id: 1\n        repo_id: 2\n",
    );
    let wf = "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-node@v4\n";
    write(&root, ".github/workflows/ci.yml", wf);
    let r = root.to_string_lossy().into_owned();
    let l = online_linter(&r, parse("rules:\n  unpinned-uses:\n    level: error\n    actions-lock: false\n"));
    let proj = Arc::new(Project::with_config(&r, None));
    let errs = l.lint_file(&format!("{r}/.github/workflows/ci.yml"), Some(proj)).unwrap();
    assert!(errs.len() == 1 && errs[0].fix.is_some(), "the finding must carry the pin fix: {errs:?}");
}
