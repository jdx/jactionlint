//! The fix assertions of Go tests which lint with the whole linter: TestBotConditionsReusableWorkflowCallers
//! (rule_bot_conditions_callers_test.go), TestActionBotFixDependsOnCallers (action_features_test.go),
//! TestUnusedTrailingIgnoreFix (inline_ignore_test.go), TestEveryRuleWhichSetsAFixIsMarkedFixable and
//! TestUnpinnedUsesIsFixableWithOnline (ux_test.go), the tests of rule_concurrency_release_tools_test.go,
//! TestMutableRunnerLabelFix (rule_pedantic_test.go), TestMissingTimeoutFixOnUbuntuSlim
//! (rule_ubuntu_slim_limits_test.go), TestRulePipelineWithoutPipefailAdviceForShTemplate
//! (rule_pipeline_without_pipefail_test.go), TestWholeValueExpressionsDoNotCrashRules
//! (whole_value_expressions_test.go) and TestImageFixInCacheModeSaysThatItNeedsTheNetwork
//! (registry_cache_mode_test.go).

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{online_fixture_client, temp_dir, with_test_profile, without_missing_timeout};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::registry::{Profile, lookup_rule};
use jactionlint_config::{Config, RuleConfig, parse_config};
use jactionlint_core::{NoFixCode, Severity};
use jactionlint_fix::engine::{FixMode, MAX_FIX_PASSES, apply_fixes};

/// `mustParseConfig`, with the correctness profile of the Go tests when the configuration sets none.
fn config(src: &str) -> Config {
    with_test_profile(parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}")))
}

/// `lintFileWithConfig`.
fn lint_path(cfg: Config, path: &str, src: &str) -> Vec<Error> {
    let opts = LinterOptions { config: Some(cfg), ..Default::default() };
    Linter::new(Output::discard(), Output::discard(), opts).unwrap().lint(path, src.as_bytes(), None).unwrap()
}

/// `lintWithConfig`.
fn lint(cfg: Config, src: &str) -> Vec<Error> {
    lint_path(without_missing_timeout(cfg), "test.yaml", src)
}

/// `errsWithID`.
fn with_id(errs: Vec<Error>, id: &str) -> Vec<Error> {
    errs.into_iter().filter(|e| e.id == id).collect()
}

fn apply(src: &str, errs: &[Error], mode: FixMode) -> (String, usize) {
    let (out, n) = apply_fixes(src.as_bytes(), errs, mode);
    (String::from_utf8(out).unwrap(), n)
}

/// `writeProject`: a repository with the files.
fn write_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let root = temp_dir(&format!("rule-fixes-{name}-{}", N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for (rel, body) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    root
}

/// `newActionLinter` and `LintFiles` of the file of the repository.
fn lint_in_repository(root: &Path, cfg: &str, rel: &str) -> Vec<Error> {
    let opts = LinterOptions {
        working_dir: root.to_string_lossy().into_owned(),
        config: Some(config(cfg)),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    l.lint_files(&[root.join(rel).to_string_lossy().into_owned()], None).unwrap()
}

// rule_bot_conditions_callers_test.go

/// The files of a repository of a test case, by path.
type Files = Vec<(&'static str, String)>;

const BOT_REUSABLE: &str = "on:\n  workflow_call:\njobs:\n  j:\n    runs-on: ubuntu-latest\n    if: github.event.sender.id == 29139614\n    steps:\n      - run: echo\n";

fn bot_caller(on: &str) -> String {
    format!("on: {on}\njobs:\n  c:\n    uses: ./.github/workflows/reusable.yml\n")
}

/// A reusable workflow is judged by the events of the workflows which call it (issue #115). The unsafe fix needs every
/// caller to run on a pull request event, as for an action.
#[test]
fn bot_conditions_reusable_workflow_callers() {
    let via_mid = "on: workflow_call\njobs:\n  c:\n    uses: ./.github/workflows/reusable.yml\n";
    let tests: Vec<(&str, Files, usize, &str, &str)> = vec![
        ("called only on push", vec![("a.yml", bot_caller("push"))], 0, "", ""),
        ("called on schedule and dispatch", vec![("a.yml", bot_caller("[schedule, workflow_dispatch]"))], 0, "", ""),
        (
            "called only on pull request",
            vec![("a.yml", bot_caller("pull_request"))],
            1,
            "github.event.pull_request.user.id",
            "does not exist",
        ),
        (
            "called on push and pull request",
            vec![("a.yml", bot_caller("push")), ("b.yml", bot_caller("pull_request"))],
            1,
            "does not exist on the other events",
            "",
        ),
        (
            "called on an event without a pull request",
            vec![("a.yml", bot_caller("issue_comment"))],
            1,
            "no event of this workflow has a pull request",
            "github.event.pull_request.user",
        ),
        (
            "called through another reusable workflow",
            vec![
                ("a.yml", "on: push\njobs:\n  c:\n    uses: ./.github/workflows/mid.yml\n".to_string()),
                ("mid.yml", via_mid.to_string()),
            ],
            0,
            "",
            "",
        ),
        (
            "a pull request reaches it through another reusable workflow",
            vec![
                ("a.yml", bot_caller("push")),
                ("b.yml", "on: pull_request\njobs:\n  c:\n    uses: ./.github/workflows/mid.yml\n".to_string()),
                ("mid.yml", via_mid.to_string()),
            ],
            1,
            "does not exist on the other events",
            "",
        ),
        ("no local caller", vec![], 1, "github.event.pull_request.user.id", "does not exist"),
        (
            "the only caller is itself only called",
            vec![("mid.yml", via_mid.to_string())],
            1,
            "github.event.pull_request.user.id",
            "does not exist",
        ),
    ];
    for (name, files, want, mention, absent) in tests {
        let paths: Vec<String> = files.iter().map(|(k, _)| format!(".github/workflows/{k}")).collect();
        let mut all: Vec<(&str, &str)> = vec![(".github/workflows/reusable.yml", BOT_REUSABLE)];
        all.extend(paths.iter().zip(&files).map(|(p, (_, v))| (p.as_str(), v.as_str())));
        let root = write_project("bot-callers", &all);
        let errs = with_id(
            lint_in_repository(&root, "rules:\n  bot-conditions: warn\n", ".github/workflows/reusable.yml"),
            "bot-conditions",
        );
        assert_eq!(errs.len(), want, "{name}: {errs:?}");
        if want == 0 {
            continue;
        }
        assert!(errs[0].message.contains(mention), "{name}: message lacks {mention:?}: {}", errs[0].message);
        assert!(absent.is_empty() || !errs[0].message.contains(absent), "{name}: message has {absent:?}");
        assert_eq!(errs[0].fix.is_some(), name == "called only on pull request", "{name}: fix = {:?}", errs[0].fix);
    }
}

// action_features_test.go

#[test]
fn action_bot_fix_depends_on_callers() {
    let action = "name: x\ndescription: y\nruns:\n  using: composite\n  steps:\n    - run: echo skip\n      if: github.actor == 'dependabot[bot]'\n      shell: bash\n";
    let wf = |on: &str| {
        format!("on: {on}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n")
    };
    let tests: [(&str, Files, bool); 3] = [
        ("pull request only", vec![(".github/workflows/a.yml", wf("pull_request"))], true),
        (
            "also push",
            vec![(".github/workflows/a.yml", wf("pull_request")), (".github/workflows/b.yml", wf("push"))],
            false,
        ),
        ("no caller", vec![], false),
    ];
    for (name, workflows, want_fix) in tests {
        let mut files: Vec<(&str, &str)> = vec![(".github/actions/x/action.yml", action)];
        files.extend(workflows.iter().map(|(k, v)| (*k, v.as_str())));
        let root = write_project("action-bot", &files);
        let errs = with_id(
            lint_in_repository(&root, "rules:\n  bot-conditions: warn\n", ".github/actions/x/action.yml"),
            "bot-conditions",
        );
        assert_eq!(errs.len(), 1, "{name}: {errs:?}");
        assert_eq!(errs[0].fix.is_some(), want_fix, "{name}: fix = {:?}", errs[0].fix);
    }
}

// inline_ignore_test.go

#[test]
fn unused_trailing_ignore_fix() {
    let head =
        "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n";
    let tests = [
        (
            "alone",
            "      - uses: actions/checkout@v4 # jactionlint ignore=missing-timeout",
            "      - uses: actions/checkout@v4",
        ),
        (
            "keeps the version comment",
            "      - uses: actions/checkout@v4 # v4 # jactionlint ignore=missing-timeout",
            "      - uses: actions/checkout@v4 # v4",
        ),
        (
            "keeps the used pattern",
            "      - uses: actions/checkout@v4 # jactionlint ignore=missing-timeout,unpinned-uses",
            "      - uses: actions/checkout@v4 # jactionlint ignore=unpinned-uses",
        ),
    ];
    for (name, line, want) in tests {
        let src = format!("{head}{line}\n");
        let errs = lint(config("profile: pedantic\n"), &src);
        let fixed = with_id(errs.clone(), "unused-ignore");
        assert!(fixed.len() == 1 && fixed[0].fix.is_some(), "{name}: want one fixable unused-ignore: {errs:?}");
        assert_eq!(apply(&src, &fixed, FixMode::Safe), (format!("{head}{want}\n"), 1), "{name}");
    }
}

// ux_test.go

/// Every rule which attaches a fix to a finding of the test data is marked fixable in the registry.
#[test]
fn every_rule_which_sets_a_fix_is_marked_fixable() {
    let cfg = parse_config(
        b"profile: pedantic\nrules:\n  missing-timeout:\n    default-minutes: 30\n  mutable-runner-label:\n    pin:\n      ubuntu-latest: ubuntu-24.04\n  unused-ignore: error\n  dependabot-cooldown:\n    default-days: 7\n",
    )
    .unwrap();
    let opts = LinterOptions { config: Some(cfg), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let mut seen = std::collections::BTreeMap::new();
    let mut files = Vec::new();
    walk(&common::testdata(), &mut files);
    files.sort();
    for path in files {
        let src = std::fs::read(&path).unwrap();
        let rel = path.strip_prefix(common::root()).unwrap().to_string_lossy().into_owned();
        // A fixture that is not meant to be linted
        let Ok(errs) = l.lint(&rel, &src, None) else { continue };
        for e in errs {
            if e.fix.is_some() {
                seen.entry(e.id.clone()).or_insert(rel.clone());
            }
        }
    }
    assert!(seen.len() >= 10, "the test data must show the fixers but only {} were found: {seen:?}", seen.len());
    for (id, path) in &seen {
        match lookup_rule(id) {
            None => panic!("{path}: {id:?} has a fix but is no registered rule"),
            Some(r) => assert!(r.fixable, "{path}: rule {id:?} sets a fix but is not marked fixable"),
        }
    }
}

/// The YAML files under the directory.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "yaml" || x == "yml") {
            out.push(p);
        }
    }
}

/// The online checks served by the client, in a fresh project directory (`lintOnline`).
fn lint_online(cfg: Config, src: &str) -> (Vec<Error>, Linter) {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = temp_dir(&format!("rule-fixes-online-{}", N.fetch_add(1, Ordering::SeqCst)));
    let opts = LinterOptions {
        online: true,
        github_client: Some(online_fixture_client()),
        config: Some(without_missing_timeout(cfg)),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let proj = Arc::new(Project::with_config(&d.to_string_lossy(), None));
    let errs = l.lint("test.yaml", src.as_bytes(), Some(proj)).unwrap();
    (errs, l)
}

#[test]
fn unpinned_uses_is_fixable_with_online() {
    let mut cfg = Config::default();
    cfg.rules.insert("unpinned-uses".into(), RuleConfig::with_level(Severity::Error));
    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let (errs, _) = lint_online(cfg, src);
    assert!(errs.iter().any(|e| e.id == "unpinned-uses" && e.fix.is_some()), "the online pin fix is gone: {errs:?}");
    assert!(lookup_rule("unpinned-uses").unwrap().fixable, "unpinned-uses is not marked fixable");
}

// registry_cache_mode_test.go

/// `--online=cache` never asks a registry, and the digest of an image is not stored in the cache, so the reason says
/// that the lookup needs the network.
#[test]
fn image_fix_in_cache_mode_says_that_it_needs_the_network() {
    let cfg = parse_config(b"online-options:\n  mode: cache,strict\nrules:\n  unpinned-images: error\n").unwrap();
    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    container: alpine:3.19\n    services:\n      a:\n        image: postgres:16\n      b:\n        image: ubuntu:22.04\n      c:\n        image: node:latest\n    steps:\n      - run: echo\n";
    let (errs, l) = lint_online(cfg, src);
    let images = with_id(errs, "unpinned-images");
    assert_eq!(images.len(), 4, "{images:?}");
    for e in &images {
        let nf = e.no_fix.as_ref();
        assert!(
            e.fix.is_none()
                && nf.is_some_and(|n| n.code == NoFixCode::OnlineRequired
                    && n.reason.contains("--online")
                    && !n.reason.contains("cache of GitHub")
                    && !n.reason.contains("not in the cache")),
            "the reason says that the lookup needs the network: {nf:?}"
        );
    }
    assert!(
        l.online_skipped() == 0 && !l.online_failed(),
        "a lookup which is not made is not a skipped one: {} skipped, failed={}",
        l.online_skipped(),
        l.online_failed()
    );
}

// rule_concurrency_release_tools_test.go

const RELEASE_TOOLS_CONFIG: &str = "profile: default\nrules:\n  missing-permissions: off\n  missing-timeout: off\n  unpinned-uses: off\n  excessive-permissions: off\n  artipacked: off\n  mutable-runner-label: off\n  unlocked-install: off\n  unpinned-tools: off\n";

/// Any job that runs a publish command or pushes tags is a release job, whatever tool does it: the advice is
/// cancel-in-progress false for it, and it has no fix (issue 113).
#[test]
fn concurrency_limits_advice_for_release_tools_is_not_keyed_on_one_tool() {
    let tests = [
        ("release-plz release", "release-plz release", true),
        ("release-plz through a launcher", "npx release-plz release", true),
        ("release-plz release-pr only opens a pull request", "release-plz release-pr", false),
        ("semantic-release", "npx semantic-release", true),
        ("semantic-release dry run", "npx semantic-release --dry-run", false),
        ("changesets publish", "pnpm changeset publish", true),
        ("changesets version only edits files", "pnpm changeset version", false),
        ("cargo publish", "cargo publish", true),
        ("cargo release executes", "cargo release patch --execute", true),
        ("cargo release is a dry run without --execute", "cargo release patch", false),
        ("cargo release with a toolchain", "cargo +nightly release patch --execute", true),
        ("cargo release with an option of cargo", "cargo --locked release patch -x", true),
        ("cargo release with a toolchain is a dry run without --execute", "cargo +nightly release patch", false),
        ("gradle wrapper", "./gradlew publish", true),
        ("maven wrapper", "./mvnw -B deploy", true),
        ("lerna publish", "npx lerna publish from-package", true),
        ("maven deploy", "mvn -B deploy", true),
        ("nuget push", "dotnet nuget push pkg.nupkg", true),
        ("git push --tags", "git push --tags", true),
        ("git push --follow-tags", "git push --follow-tags origin main", true),
        ("git push of a tag name", "git push origin v1.2.3", true),
        ("git push of a tag variable", "git push origin \"$TAG\"", true),
        ("git push of a tag refspec", "git push origin refs/tags/v1", true),
        ("git global option before push", "git -C sub push origin --tags", true),
        ("creating a tag and pushing the branch", "git tag \"$VERSION\"\ngit push origin HEAD", true),
        ("git push of a branch", "git push origin main", false),
        ("listing tags", "git tag -l\ngit push origin main", false),
        ("build", "make build", false),
    ];
    for (what, run, release) in tests {
        let src = format!(
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          {}\n",
            run.replace('\n', "\n          ")
        );
        let errs = with_id(lint(config(RELEASE_TOOLS_CONFIG), &src), "concurrency-limits");
        assert_eq!(errs.len(), 1, "{what}: want one finding: {errs:?}");
        let e = &errs[0];
        let cancelling = src.replacen("jobs:\n", "concurrency:\n  group: g\n  cancel-in-progress: true\njobs:\n", 1);
        let got = with_id(lint(config(RELEASE_TOOLS_CONFIG), &cancelling), "concurrency-cancels-release");
        if release {
            assert!(
                e.message.contains("cancel-in-progress: false")
                    && !e.message.contains("cancel-in-progress: true")
                    && e.fix.is_none(),
                "{what}: a release job must be advised cancel-in-progress false and get no fix: {e:?}"
            );
            assert_eq!(got.len(), 1, "{what}: cancel-in-progress true on a release job: {got:?}");
        } else {
            assert!(e.message.contains("cancel-in-progress: true"), "{what}: advised to cancel: {e:?}");
            assert!(got.is_empty(), "{what}: cancelling is fine for a job that releases nothing: {got:?}");
        }
    }
}

#[test]
fn concurrency_limits_advice_for_release_actions() {
    for action in ["release-plz/action@v0.5", "changesets/action@v1", "cycjimmy/semantic-release-action@v4"] {
        let src = format!(
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {action}\n"
        );
        let errs = with_id(lint(config(RELEASE_TOOLS_CONFIG), &src), "concurrency-limits");
        assert!(
            errs.len() == 1 && errs[0].message.contains("cancel-in-progress: false") && errs[0].fix.is_none(),
            "{action}: {errs:?}"
        );
    }
}

#[test]
fn concurrency_limits_group_of_a_caller_differs_from_its_callee() {
    let cfg = || without_missing_timeout(config("rules:\n  concurrency-limits: error\n"));
    let caller_group = "${{ github.workflow }}-caller-${{ github.event.pull_request.number || github.ref }}";
    let call = "jobs:\n  ci:\n    uses: ./.github/workflows/ci-impl.yml\n";

    let pr = format!("on: pull_request\n{call}");
    let errs = with_id(lint_path(cfg(), "ci.yaml", &pr), "concurrency-limits");
    assert!(
        errs.len() == 1 && errs[0].message.contains(caller_group) && errs[0].fix.is_some(),
        "a pull request caller: {errs:?}"
    );
    let want = format!("on: pull_request\n\nconcurrency:\n  group: {caller_group}\n  cancel-in-progress: true\n{call}");
    assert_eq!(apply(&pr, &errs, FixMode::Safe), (want, 1));

    // A push workflow gets the same hint without a fix
    let push = format!("on: push\n{call}");
    let errs = with_id(lint_path(cfg(), "ci.yaml", &push), "concurrency-limits");
    assert!(
        errs.len() == 1 && errs[0].message.contains("-caller") && errs[0].message.contains("called workflow"),
        "a push caller: {errs:?}"
    );

    // A workflow without uses: jobs keeps the plain group and says nothing about callees
    let plain = "on: pull_request\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n";
    let errs = with_id(lint_path(cfg(), "ci.yaml", plain), "concurrency-limits");
    assert!(
        errs.len() == 1 && !errs[0].message.contains("-caller") && !errs[0].message.contains("called workflow"),
        "a workflow without reusable calls: {errs:?}"
    );
}

// rule_pedantic_test.go

#[test]
fn mutable_runner_label_fix() {
    let cfg =
        || config("profile: pedantic\nrules:\n  mutable-runner-label:\n    pin:\n      ubuntu-latest: ubuntu-24.04\n");
    for nl in ["\n", "\r\n"] {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: [\"ubuntu-latest\", linux]\n    steps:\n      - run: echo\n  c:\n    runs-on: macos-latest\n    steps:\n      - run: echo\n  d:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    steps:\n      - run: echo\n".replace('\n', nl);
        let errs = with_id(lint(cfg(), &src), "mutable-runner-label");
        assert_eq!(errs.len(), 4, "{errs:?}");
        let fixes: Vec<_> = errs.iter().filter_map(|e| e.fix.as_ref()).collect();
        assert_eq!(fixes.len(), 2, "want 2 fixes (the label of a and b)");
        assert!(fixes.iter().all(|f| !f.unsafe_), "a fix of a configured pin is safe: {fixes:?}");
        let (out, n) = apply(&src, &errs, FixMode::Safe);
        assert_eq!(n, 2);
        let want = src.replacen("runs-on: ubuntu-latest", "runs-on: ubuntu-24.04", 1).replacen(
            r#"["ubuntu-latest""#,
            r#"["ubuntu-24.04""#,
            1,
        );
        assert_eq!(out, want);
        // macos-latest and the matrix entry have no pin
        assert_eq!(with_id(lint(cfg(), &out), "mutable-runner-label").len(), 2);
    }

    // Without the option there is no fix
    let errs = with_id(
        lint(
            config("profile: pedantic\n"),
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        ),
        "mutable-runner-label",
    );
    assert!(errs.len() == 1 && errs[0].fix.is_none(), "want one error without a fix: {errs:?}");

    // A pin must be a fixed label
    assert!(
        parse_config(b"rules:\n  mutable-runner-label:\n    pin:\n      ubuntu-latest: macos-latest\n").is_err(),
        "a pin to another moving label must be refused"
    );
}

// rule_ubuntu_slim_limits_test.go

#[test]
fn missing_timeout_fix_on_ubuntu_slim() {
    // `lintSlimRaw`: missing-timeout stays on
    let lint_slim_raw = |cfg: &str, src: &str| lint_path(config(cfg), "test.yaml", src);
    let fixed = |cfg: &str, runs_on: &str| -> Option<String> {
        let src = format!("on: push\njobs:\n  j:\n    runs-on: {runs_on}\n    steps:\n      - run: echo\n");
        let e = lint_slim_raw(cfg, &src)
            .into_iter()
            .find(|e| e.id == "missing-timeout")
            .expect("missing-timeout is not reported");
        e.fix.as_ref()?;
        let (out, n) = apply(&src, &[e], FixMode::Safe);
        assert_eq!(n, 1, "applied fixes");
        Some(out)
    };
    let opt = |m: u32| format!("profile: default\nrules:\n  missing-timeout:\n    default-minutes: {m}\n");
    for (what, cfg, runs_on, want) in [
        ("a long default is capped at 15 on ubuntu-slim", opt(60), "ubuntu-slim", "timeout-minutes: 15\n"),
        ("a short default is kept on ubuntu-slim", opt(10), "ubuntu-slim", "timeout-minutes: 10\n"),
        ("15 is kept on ubuntu-slim", opt(15), "[ubuntu-slim]", "timeout-minutes: 15\n"),
        ("a long default is kept on other runners", opt(60), "ubuntu-latest", "timeout-minutes: 60\n"),
        (
            "a long default is kept when the job can run elsewhere",
            opt(60),
            "[ubuntu-slim, ubuntu-latest]",
            "timeout-minutes: 60\n",
        ),
    ] {
        let out = fixed(&cfg, runs_on);
        assert!(out.as_ref().is_some_and(|o| o.contains(want)), "{what}: want {want:?} in {out:?}");
    }

    // A long default is capped when exclude removes the other runners
    let src = "on: push\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude:\n          - os: ubuntu-latest\n    steps:\n      - run: echo\n";
    let e = lint_slim_raw(&opt(60), src)
        .into_iter()
        .find(|e| e.id == "missing-timeout" && e.fix.is_some())
        .expect("no fix");
    let (out, n) = apply(src, &[e], FixMode::Safe);
    assert!(n == 1 && out.contains("timeout-minutes: 15\n"), "want 15 but got {n} fixes: {out:?}");

    // No value is invented without the option
    assert_eq!(fixed("profile: default\n", "ubuntu-slim"), None);

    // The fixed workflow has no finding of the slim rule
    let out = fixed(&opt(60), "ubuntu-slim").unwrap();
    let slim = with_id(lint(config("profile: default\n"), &out), "ubuntu-slim-limits");
    assert!(slim.is_empty(), "{slim:?}");
}

// rule_pipeline_without_pipefail_test.go

#[test]
fn pipeline_without_pipefail_advice_for_sh_template() {
    // `lintPipefail`
    let lint_pipefail = |run: &str| {
        let src = format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - {run}");
        let errs = lint_path(common::fixture_config(&["pipeline-without-pipefail"]), "test.yaml", &src);
        with_id(errs, "pipeline-without-pipefail")
    };
    let errs = lint_pipefail("shell: sh -e {0}\n        run: make | tee out\n");
    assert_eq!(errs.len(), 1, "{errs:?}");
    let m = &errs[0].message;
    assert!(
        !m.contains("-o pipefail") && m.contains(r#"use "shell: bash""#) && errs[0].fix.is_none(),
        "unexpected message or fix: {m:?} {:?}",
        errs[0].fix
    );
    let bash = lint_pipefail("shell: bash -e {0}\n        run: make | tee out\n");
    assert!(bash.len() == 1 && bash[0].message.contains("-o pipefail"), "bash template: {bash:?}");
}

// whole_value_expressions_test.go

/// Expressions in place of the values the parser expects (a mapping, a sequence, a scalar) do not crash a rule, nor
/// the fixes of missing-permissions, missing-timeout and unused-ignore applied until nothing changes.
#[test]
fn whole_value_expressions_do_not_crash_rules() {
    const BASE: &str = "on:\n  pull_request_target:\nenv:\n  ${{ insert }}: ${{ fromJSON(vars.WORKFLOW_ENV) }}\nconcurrency: ${{ fromJSON(vars.CONCURRENCY) }}\njobs:\n  a:\n    runs-on: ${{ fromJSON(vars.RUNNER) }}\n    strategy: ${{ fromJSON(vars.STRATEGY) }}\n    defaults:\n      run: ${{ fromJSON(vars.RUN) }}\n    container: ${{ fromJSON(vars.CONTAINER) }}\n    services:\n      s: ${{ fromJSON(vars.S) }}\n      t:\n        image: redis\n        ports: ${{ fromJSON(vars.PORTS) }}\n        volumes: ${{ fromJSON(vars.VOLUMES) }}\n        env:\n          ${{ insert }}: ${{ fromJSON(vars.SERVICE_ENV) }}\n    environment: ${{ fromJSON(vars.ENVIRONMENT) }}\n    concurrency: ${{ fromJSON(vars.JOB_CONCURRENCY) }}\n    env:\n      ${{ insert }}: ${{ fromJSON(vars.JOB_ENV) }}\n    steps:\n      - uses: actions/checkout@v4\n        with: ${{ fromJSON(vars.CHECKOUT) }}\n      - uses: actions/checkout@v4\n        with:\n          ${{ insert }}: ${{ fromJSON(vars.CHECKOUT) }}\n          ref: ${{ github.event.pull_request.head.sha }}\n      - uses: actions/cache@v4\n        with: ${{ fromJSON(vars.CACHE) }}\n      - uses: actions/setup-node@v4\n        with: ${{ fromJSON(vars.NODE) }}\n      - uses: actions/create-github-app-token@v2\n        with: ${{ fromJSON(vars.APP) }}\n      - uses: anthropics/claude-code-action@v1\n        with: ${{ fromJSON(vars.AGENT) }}\n      - uses: actions/github-script@v7\n        with: ${{ fromJSON(vars.SCRIPT) }}\n      - uses: docker://alpine:3.20\n        with: ${{ fromJSON(vars.DOCKER) }}\n      - run: echo ${{ github.event.pull_request.title }}\n        env:\n          ${{ insert }}: ${{ fromJSON(vars.STEP_ENV) }}\n      - run: echo ${{ github.event.pull_request.title }}\n        env: ${{ fromJSON(vars.STEP_ENV) }}\n  b:\n    uses: ./.github/workflows/none.yaml\n    with:\n      x: ${{ fromJSON(vars.X) }}\n";
    let mut srcs = vec![BASE.to_string()];
    // Replace the value of each expression by a shape which is not the one the parser expects
    for repl in ["1", "[a, b]", "{a: b}", "", "plain", "''"] {
        let lines: Vec<&str> = BASE.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            // The last expression of the line is the value of the key, also after a "${{ insert }}" key
            let Some(k) = line.rfind("${{") else { continue };
            if !line[..k].trim().ends_with(':') {
                continue;
            }
            let mut l = lines.clone();
            let replaced = format!("{}{repl}", &line[..k]);
            l[i] = &replaced;
            srcs.push(l.join("\n"));
        }
    }
    for profile in [Profile::Correctness, Profile::Default, Profile::Pedantic] {
        for src in &srcs {
            // `lintWholeValue`
            let mut plain = Config::default();
            plain.profile = Some(profile);
            lint_path(plain, "test.yaml", src);
            // `fixWith`, with the fixers of fix_rules_test.go
            let cfg = config(&format!(
                "profile: {}\nrules:\n  missing-permissions: error\n  missing-timeout:\n    default-minutes: 30\n  unused-ignore: error\n",
                profile.as_str()
            ));
            let mut src = src.clone();
            for _ in 0..=MAX_FIX_PASSES {
                let mine: Vec<Error> = lint_path(cfg.clone(), "test.yaml", &src)
                    .into_iter()
                    .filter(|e| ["missing-timeout", "missing-permissions", "unused-ignore"].contains(&e.id.as_str()))
                    .collect();
                let (out, n) = apply(&src, &mine, FixMode::Unsafe);
                if n == 0 {
                    break;
                }
                src = out;
            }
        }
    }
}
