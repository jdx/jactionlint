//! The Go tests of `jactionlint update`: update_test.go and update_relock_test.go. The releases come from a fixture
//! client built by each test (`updateFixtureClient`), never from the network. The tag patterns of
//! `TestTagPatterns` and the parsing of `TestUpdateConfig` are tested next to `jactionlint_config::update`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use common::temp_dir;
use jactionlint::cli::Command;
#[cfg(unix)]
use jactionlint::linter::update::run_gh_actions_lock_relock;
use jactionlint::linter::update::{UpdateMode, UpdateOptions, UpdateResult, relock_roots};
use jactionlint::{ColorOption, LintError, Linter, LinterOptions, Output};
use jactionlint_core::Severity;
use jactionlint_github::time::{format_rfc3339_utc, parse_rfc3339};
use jactionlint_github::{FixtureGitHubClient, GitHubClient};
use serde_json::{Value, json};

const SHA_V130: &str = "1111111111111111111111111111111111111111";
const SHA_V140: &str = "2222222222222222222222222222222222222222";
const SHA_V150: &str = "3333333333333333333333333333333333333333";
const SHA_V200: &str = "4444444444444444444444444444444444444444";
const SHA_OLD: &str = "5555555555555555555555555555555555555555";

/// `updateNow`.
fn update_now() -> SystemTime {
    parse_rfc3339("2026-06-10T12:00:00Z").unwrap()
}

/// `fixtureRel`.
#[derive(Clone, Default)]
struct Rel {
    tag: String,
    sha: String,
    /// The age at `update_now`.
    days: u64,
    immutable: bool,
    prerelease: bool,
    no_release: bool,
}

fn rel(tag: &str, sha: &str, days: u64, immutable: bool) -> Rel {
    Rel { tag: tag.into(), sha: sha.into(), days, immutable, ..Default::default() }
}

fn days_ago(days: u64) -> String {
    format_rfc3339_utc(update_now() - Duration::from_secs(days * 86400))
}

/// `updateFixtureClient`: the data of example/action, to change before [`client`] serves it.
fn fixture_data(rels: &[Rel], aliases: &[(&str, &str)]) -> Value {
    let mut tags = Vec::new();
    let mut releases = serde_json::Map::new();
    let mut dates = serde_json::Map::new();
    for r in rels {
        tags.push(json!({"name": r.tag, "sha": r.sha}));
        if r.no_release {
            releases.insert(r.tag.clone(), json!({}));
            dates.insert(format!("tags/{}", r.tag), json!({"committed_at": days_ago(r.days)}));
            continue;
        }
        releases.insert(r.tag.clone(), json!({"found": true, "immutable": r.immutable, "prerelease": r.prerelease}));
        dates.insert(format!("tags/{}", r.tag), json!({"published_at": days_ago(r.days)}));
    }
    for (a, sha) in aliases {
        tags.push(json!({"name": a, "sha": sha}));
    }
    json!({"repos": {"example/action": {"tags": {"tags": tags}, "releases": releases, "release_dates": dates}}})
}

fn client(data: &Value) -> Arc<dyn GitHubClient> {
    Arc::new(FixtureGitHubClient::new(data.to_string().as_bytes()).unwrap())
}

fn fixture_client(rels: &[Rel], aliases: &[(&str, &str)]) -> Arc<dyn GitHubClient> {
    client(&fixture_data(rels, aliases))
}

fn standard_releases() -> Vec<Rel> {
    vec![rel("v1.3.0", SHA_V130, 90, true), rel("v1.4.0", SHA_V140, 30, true), rel("v1.5.0", SHA_V150, 10, false)]
}

const STANDARD_ALIASES: &[(&str, &str)] = &[("v1", SHA_V150)];

fn standard_client() -> Arc<dyn GitHubClient> {
    fixture_client(&standard_releases(), STANDARD_ALIASES)
}

/// A new repository (a `.git` and a `.github/workflows` directory) for one run.
fn repository(cfg: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = temp_dir(&format!("update-{}", N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(d.join(".github").join("workflows")).unwrap();
    std::fs::create_dir_all(d.join(".git")).unwrap();
    if !cfg.is_empty() {
        std::fs::write(d.join(".github").join("jactionlint.yaml"), cfg).unwrap();
    }
    d
}

fn linter_in(dir: &Path, client: Arc<dyn GitHubClient>, format: &str, out: Output, log: Output) -> Linter {
    let opts = LinterOptions {
        github_client: Some(client),
        online: true,
        working_dir: dir.to_string_lossy().into_owned(),
        format: format.to_string(),
        color: ColorOption::Never,
        ..Default::default()
    };
    Linter::new(out, log, opts).unwrap()
}

fn opts(mode: UpdateMode) -> UpdateOptions {
    UpdateOptions { mode, now: Some(update_now()), ..Default::default() }
}

/// `runUpdate`: writes the workflow to a repository, runs the update and returns the result, the workflow afterwards
/// and the output with the log.
fn run_update(
    client: Arc<dyn GitHubClient>,
    workflow: &str,
    mut uo: UpdateOptions,
    cfg: &str,
) -> (UpdateResult, String, String) {
    let dir = repository(cfg);
    let path = dir.join(".github").join("workflows").join("ci.yaml");
    std::fs::write(&path, workflow).unwrap();
    let (out, ob) = Output::buffer();
    let (log, lb) = Output::buffer();
    let l = linter_in(&dir, client, "oneline", out, log);
    uo.now = Some(update_now());
    let res = l.update(&[], uo).unwrap_or_else(|e| panic!("update failed: {e}"));
    let after = std::fs::read_to_string(&path).unwrap();
    (res, after, ob.text() + &lb.text())
}

fn wf(uses: &str) -> String {
    format!("on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n")
}

#[test]
fn freeze_pins_the_latest_release() {
    let uo = UpdateOptions { freeze: Some(true), ..opts(UpdateMode::Apply) };
    let (res, after, _) = run_update(
        standard_client(),
        &wf("example/action@v1.3.0"),
        uo,
        "update:\n  require-immutable-releases: true\n",
    );
    assert_eq!(after, wf(&format!("example/action@{SHA_V140} # v1.4.0")));
    assert_eq!((res.updates, res.files.len()), (1, 1));
}

#[test]
fn sha_keeps_the_rest_of_the_comment() {
    let src = wf(&format!("example/action@{SHA_V130} # v1.3.0 (see #12)"));
    let (_, after, _) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V150} # v1.5.0 (see #12)")));
}

#[test]
fn diff_and_report_write_nothing() {
    for mode in [UpdateMode::Report, UpdateMode::Check, UpdateMode::Diff] {
        let src = wf("example/action@v1.3.0");
        let (res, after, out) = run_update(standard_client(), &src, opts(mode), "");
        assert_eq!(after, src, "{mode:?} changed the file");
        assert_eq!(res.updates, 1, "{mode:?}");
        assert!(out.contains("example/action can be updated from v1.3.0 to v1.5.0"), "{mode:?}: {out}");
        assert!(res.diff.contains("+      - uses: example/action@v1.5.0"), "{mode:?}: {}", res.diff);
    }
}

#[test]
fn cooldown_never_downgrades_and_reports_the_held_release() {
    let src = wf("example/action@v1.4.0");
    let uo = UpdateOptions { min_age: Some(30), ..opts(UpdateMode::Apply) };
    let (res, after, out) = run_update(standard_client(), &src, uo, "");
    assert_eq!((after.as_str(), res.updates), (src.as_str(), 0));
    assert!(out.contains("v1.5.0 was released 10 days ago (cooldown 30 days)"), "{out}");
    // v1.4.0 is itself 30 days old; a 60 day cooldown makes the reference a violation but it is not downgraded
    let uo = UpdateOptions { min_age: Some(60), ..opts(UpdateMode::Apply) };
    let (res, after, out) = run_update(standard_client(), &src, uo, "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("was released 30 days ago (cooldown 60 days)"), "{out}");
}

#[test]
fn cooldown_from_config_picks_the_newest_old_enough_release() {
    let (_, after, _) = run_update(
        standard_client(),
        &wf("example/action@v1.3.0"),
        opts(UpdateMode::Apply),
        "update:\n  cooldown-days: 14\n",
    );
    assert_eq!(after, wf("example/action@v1.4.0"));
}

#[test]
fn release_metadata() {
    let rels = vec![
        rel("v1.3.0", SHA_V130, 90, true),
        rel("v1.4.0", SHA_V140, 30, true),
        Rel { prerelease: true, ..rel("v1.5.0", SHA_V150, 20, true) },
        rel("v1.6.0", SHA_OLD, 15, false),
        Rel { no_release: true, ..rel("v2.0.0", SHA_V200, 10, false) },
    ];
    for (name, cfg, want) in [
        (
            "prereleases excluded by metadata, mutable and tag-only releases accepted",
            "update:\n  exclude-prereleases: true\n",
            "v2.0.0",
        ),
        ("immutable releases only", "update:\n  require-immutable-releases: true\n", "v1.5.0"),
        ("both", "update:\n  require-immutable-releases: true\n  exclude-prereleases: true\n", "v1.4.0"),
        ("tag filter", "update:\n  exclude-tags: \"v{2,1.6}*\"\n  exclude-prereleases: true\n", "v1.4.0"),
        ("include", "update:\n  include-tags: [\"v1.[0-4].*\"]\n", "v1.4.0"),
        ("exclusion wins", "update:\n  include-tags: v1*\n  exclude-tags: v1.6.0\n", "v1.5.0"),
    ] {
        let (_, after, _) =
            run_update(fixture_client(&rels, &[]), &wf("example/action@v1.3.0"), opts(UpdateMode::Apply), cfg);
        assert_eq!(after, wf(&format!("example/action@{want}")), "{name}");
    }
}

#[test]
fn moving_tags_are_not_releases() {
    // v1.5.0 is held by the cooldown; the moving tag v1 points at the same commit and must not be a way around it
    let uo = UpdateOptions { min_age: Some(14), ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &wf("example/action@v1.3.0"), uo, "");
    assert_eq!(after, wf("example/action@v1.4.0"));
}

fn releases_with_v2() -> Vec<Rel> {
    let mut rels = standard_releases();
    rels.push(rel("v2.0.0", SHA_V200, 40, true));
    rels
}

#[test]
fn keeps_the_granularity_of_a_moving_tag() {
    let c = fixture_client(&releases_with_v2(), &[("v1", SHA_V150), ("v2", SHA_V200)]);
    let (_, after, _) = run_update(c, &wf("example/action@v1"), opts(UpdateMode::Apply), "");
    assert_eq!(after, wf("example/action@v2"));
    // v1 is current within its major version
    let src = wf("example/action@v1");
    let (res, after, _) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.updates), (src.as_str(), 0));
}

#[test]
fn verifies_the_version_comment() {
    let src = wf(&format!("example/action@{SHA_V130} # v1.4.0"));
    let (res, after, out) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("is not the commit of the version in its comment (v1.4.0)"), "{out}");
    // A commit that no tag points at has no known version
    let src = wf(&format!("example/action@{SHA_OLD}"));
    let (res, after, out) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("no release tag points at the commit"), "{out}");
}

#[test]
fn accepts_a_less_specific_comment() {
    // "# v1" is true for v1.3.0's major, and stays true when the pin moves to v1.4.0
    let src = wf(&format!("example/action@{SHA_V130} # v1"));
    let uo = UpdateOptions { freeze: Some(true), min_age: Some(14), ..opts(UpdateMode::Apply) };
    let (res, after, _) = run_update(standard_client(), &src, uo, "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V140} # v1")));
    assert_eq!(res.updates, 1);
}

#[test]
fn pin_only_keeps_the_version() {
    let pin_only = || UpdateOptions { pin_only: true, ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &wf("example/action@v1.3.0"), pin_only(), "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V130} # v1.3.0")));
    // Already pinned with a version comment: nothing to do
    let src = wf(&format!("example/action@{SHA_V130} # v1.3.0"));
    let (res, after, _) = run_update(standard_client(), &src, pin_only(), "");
    assert_eq!((after.as_str(), res.updates), (src.as_str(), 0));
    // Pinned without a comment: the comment is added
    let (_, after, _) = run_update(standard_client(), &wf(&format!("example/action@{SHA_V130}")), pin_only(), "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V130} # v1.3.0")));
}

#[test]
fn keeps_a_pin_pinned_and_quotes() {
    let src = wf(&format!("\"example/action@{SHA_V130}\" # v1.3.0"));
    let (_, after, _) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, wf(&format!("\"example/action@{SHA_V150}\" # v1.5.0")));
}

#[test]
fn branch_to_tag() {
    let src = wf("example/action@main");
    let (_, after, _) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, src, "a branch was converted without --branch-to-tag");
    let uo = UpdateOptions { branch_to_tag: vec!["^(main|master)$".into()], ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &src, uo, "");
    assert_eq!(after, wf("example/action@v1.5.0"));
    let uo = UpdateOptions { branch_to_tag: vec!["^main$".into()], freeze: Some(true), ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &src, uo, "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V150} # v1.5.0")));
}

#[test]
fn action_filters() {
    let src = wf("example/action@v1.3.0");
    let by_comment = wf(&format!("example/action@{SHA_V130} # v1.3.0"));
    for (name, uo, s) in [
        ("excluded", UpdateOptions { exclude_actions: vec!["^example/".into()], ..opts(UpdateMode::Apply) }, &src),
        ("not included", UpdateOptions { include_actions: vec!["^other/".into()], ..opts(UpdateMode::Apply) }, &src),
        (
            "ignore rule",
            UpdateOptions { action_rules: vec![r"^example/action@v1\.3=ignore".into()], ..opts(UpdateMode::Apply) },
            &src,
        ),
        (
            "ignore by comment",
            UpdateOptions { action_rules: vec!["# v1.3.0$=ignore".into()], ..opts(UpdateMode::Apply) },
            &by_comment,
        ),
    ] {
        let (_, after, _) = run_update(standard_client(), s, uo, "");
        assert_eq!(&after, s, "{name}: the reference was changed");
    }
    let uo = UpdateOptions { include_actions: vec!["^example/action$".into()], ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &src, uo, "");
    assert_eq!(after, wf("example/action@v1.5.0"));
    // A cooldown rule applies to the actions it matches only
    let uo = UpdateOptions { action_rules: vec!["^example/action@=cooldown:14".into()], ..opts(UpdateMode::Apply) };
    let (_, after, _) = run_update(standard_client(), &src, uo, "");
    assert_eq!(after, wf("example/action@v1.4.0"));
}

#[test]
fn skips_what_it_cannot_update() {
    let src = "on: push\njobs:\n  a:\n    uses: ./.github/workflows/other.yaml\n  b:\n    runs-on: x\n    steps:\n      - uses: ./local\n      - uses: docker://alpine:3\n      - run: |\n          echo uses: example/action@v1.3.0\n      - uses: example/action@${{ matrix.ref }}\n";
    let (res, after, _) = run_update(standard_client(), src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.updates, res.violations), (src, 0, 0));
}

#[test]
fn reports_an_unreachable_repository() {
    let src = wf("unknown/thing@v1.0.0");
    let (res, after, out) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("unknown/thing"), "{out}");
}

#[test]
fn refuses_a_line_it_cannot_edit_safely() {
    let src = wf("example/action@v1.3.0 # pinned on purpose");
    let uo = UpdateOptions { freeze: Some(true), ..opts(UpdateMode::Apply) };
    let (res, after, out) = run_update(standard_client(), &src, uo, "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("does not name a version"), "{out}");
    // Without freeze the comment is left alone and the tag is updated
    let (_, after, _) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, wf("example/action@v1.5.0 # pinned on purpose"));
}

#[test]
fn reusable_workflows_and_action_files() {
    let src = "on: push\njobs:\n  call:\n    uses: example/action/.github/workflows/build.yaml@v1.3.0\n";
    let (_, after, _) = run_update(standard_client(), src, opts(UpdateMode::Apply), "");
    assert_eq!(after, src.replacen("v1.3.0", "v1.5.0", 1));
}

#[test]
fn findings_have_every_output_format() {
    for format in ["sarif", "json", "github", "text"] {
        let dir = repository("");
        std::fs::write(dir.join(".github/workflows/ci.yaml"), wf("example/action@v1.3.0")).unwrap();
        let (out, ob) = Output::buffer();
        let l = linter_in(&dir, standard_client(), format, out, Output::discard());
        l.update(&[], opts(UpdateMode::Report)).unwrap();
        assert!(ob.text().contains("update-available"), "{format} output lacks the finding:\n{}", ob.text());
    }
}

#[test]
fn ignores_uses_inside_with() {
    let src = "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: example/action@v1.5.0\n        with:\n          uses: example/action@v1.3.0\n          other: { uses: example/action@v1.3.0 }\n";
    let (res, after, _) = run_update(standard_client(), src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.updates, res.violations), (src, 0, 0));
}

#[test]
fn reports_references_it_cannot_edit() {
    for uses in [
        ">-\n          example/action@v1.3.0",
        "|\n          example/action@v1.3.0",
        "\"example/action\\\n            @v1.3.0\"",
    ] {
        let src = format!("on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: {uses}\n");
        let (res, after, out) = run_update(standard_client(), &src, opts(UpdateMode::Apply), "");
        assert_eq!((after.as_str(), res.violations), (src.as_str(), 1), "{uses:?}");
        assert!(out.contains("not a plain or quoted scalar on one line"), "{uses:?}: {out}");
    }
}

/// A `uses:` whose value is an alias of an `env:` entry cannot be edited without changing the variable too, so it is
/// reported as not checked, where v2 skips it and `--check` passes.
#[test]
fn reports_an_alias_it_cannot_edit() {
    let src = "on: push\nenv:\n  REF: &ref example/action@v1.3.0\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: *ref\n";
    let (res, after, out) = run_update(standard_client(), src, opts(UpdateMode::Apply), "");
    assert_eq!((after.as_str(), res.violations), (src, 1));
    assert!(out.contains("ci.yaml:8:15:"), "{out}");
    assert!(out.contains("the value is an alias of a value which is not a uses:"), "{out}");
}

/// A `uses:` value or a step reached again through an alias is updated once, where it is written. A value with an
/// anchor is reported once as one which cannot be edited, as in v2.
#[test]
fn updates_an_aliased_reference_once() {
    let src = "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - &step\n        uses: &ref example/action@v1.3.0\n      - uses: *ref\n  b:\n    runs-on: x\n    steps:\n      - *step\n  c:\n    runs-on: x\n    steps: &steps\n      - uses: example/action@v1.3.0\n  d:\n    runs-on: x\n    steps: *steps\n";
    let (res, after, out) = run_update(standard_client(), src, opts(UpdateMode::Apply), "");
    assert_eq!(after, src.replacen("@v1.3.0\n  d", "@v1.5.0\n  d", 1), "{out}");
    assert_eq!((res.updates, res.violations), (1, 1), "{out}");
    assert_eq!(out.matches("[update-unverified]").count(), 1, "{out}");
    assert!(out.contains("ci.yaml:7:15:"), "{out}");
}

#[test]
fn stops_on_an_unusable_changed_since() {
    let dir = repository("");
    std::fs::remove_dir_all(dir.join(".git")).unwrap();
    let path = dir.join(".github/workflows/ci.yaml");
    let src = wf("example/action@v1.3.0");
    std::fs::write(&path, &src).unwrap();
    let ok = std::process::Command::new("git").args(["init", "-q"]).current_dir(&dir).status();
    if !ok.is_ok_and(|s| s.success()) {
        eprintln!("git is not usable");
        return;
    }
    let lopts = LinterOptions {
        github_client: Some(standard_client()),
        online: true,
        working_dir: dir.to_string_lossy().into_owned(),
        changed_since: "no-such-revision".into(),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), lopts).unwrap();
    let err = l.update(&[path.to_string_lossy().into_owned()], opts(UpdateMode::Apply)).unwrap_err();
    assert!(err.message.contains("no-such-revision"), "an unknown revision must stop the update and be named: {err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), src, "the file was written");
}

#[test]
fn reports_lookups_that_fail_for_the_current_release() {
    // v1.5.0 is the latest, so no candidate is looked at; its own release must still be checked
    let mut data = fixture_data(&standard_releases(), STANDARD_ALIASES);
    data["repos"]["example/action"]["release_dates"].as_object_mut().unwrap().remove("tags/v1.5.0");
    let src = wf("example/action@v1.5.0");
    let uo = UpdateOptions { min_age: Some(7), ..opts(UpdateMode::Check) };
    let (res, after, out) = run_update(client(&data), &src, uo, "");
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 1));
    assert!(out.contains("update-unverified"), "{out}");
}

#[test]
fn with_a_truncated_tag_list() {
    let mut data = fixture_data(&standard_releases(), STANDARD_ALIASES);
    let repo = &mut data["repos"]["example/action"];
    let tags: Vec<Value> =
        repo["tags"]["tags"].as_array().unwrap().iter().filter(|t| t["name"] != "v1.3.0").cloned().collect();
    repo["tags"] = json!({"tags": tags, "truncated": true});
    repo["refs"] = json!({"tags/v1.3.0": {"sha": SHA_V130, "found": true}});
    repo["branches"] = json!({"branches": []});
    let src = wf(&format!("example/action@{SHA_V130} # v1.3.0"));
    let (_, after, _) = run_update(client(&data), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, wf(&format!("example/action@{SHA_V150} # v1.5.0")));
}

#[test]
fn rewrites_a_version_comment_that_stops_being_true() {
    let c = fixture_client(&releases_with_v2(), &[("v1", SHA_V150), ("v2", SHA_V200)]);
    let (_, after, _) = run_update(c, &wf("example/action@v1 # v1.5.0"), opts(UpdateMode::Apply), "");
    assert_eq!(after, wf("example/action@v2 # v2"));
}

#[test]
fn never_writes_a_moving_tag_the_policy_rejects() {
    let c = || fixture_client(&releases_with_v2(), &[("v1", SHA_V150), ("v2", SHA_V200)]);
    let (_, after, _) = run_update(
        c(),
        &wf("example/action@v1"),
        opts(UpdateMode::Apply),
        "update:\n  require-immutable-releases: true\n",
    );
    assert_eq!(after, wf("example/action@v2.0.0"), "immutable only");
    let (_, after, _) =
        run_update(c(), &wf("example/action@v1"), opts(UpdateMode::Apply), "update:\n  exclude-tags: v2\n");
    assert_eq!(after, wf("example/action@v2.0.0"), "excluded alias");
}

#[test]
fn action_rule_ignores_an_uneditable_reference() {
    let src = "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: >-\n          example/action@v1.3.0\n";
    let uo = UpdateOptions { action_rules: vec!["^example/action@=ignore".into()], ..opts(UpdateMode::Check) };
    let (res, _, _) = run_update(standard_client(), src, uo, "");
    assert_eq!((res.violations, res.updates), (0, 0), "an ignored reference was reported");
}

#[test]
fn edits_each_file_once() {
    let dir = repository("");
    let path = dir.join(".github/workflows/ci.yaml");
    std::fs::write(&path, wf("example/action@v1.3.0")).unwrap();
    let l = linter_in(&dir, standard_client(), "", Output::discard(), Output::discard());
    let p = path.to_string_lossy().into_owned();
    let dotted = dir.join(".github/workflows/./ci.yaml").to_string_lossy().into_owned();
    let res = l.update(&[p.clone(), p, dotted], opts(UpdateMode::Apply)).unwrap();
    assert_eq!(res.updates, 1);
}

#[test]
fn finds_composite_actions() {
    let dir = repository("");
    std::fs::write(dir.join(".github/workflows/ci.yaml"), "on: push\njobs: {}\n").unwrap();
    let action = "name: x\ndescription: y\nruns:\n  using: composite\n  steps:\n    - uses: example/action@v1.3.0\n      shell: bash\n";
    std::fs::create_dir_all(dir.join("tools/x")).unwrap();
    let path = dir.join("tools/x/action.yml");
    std::fs::write(&path, action).unwrap();
    let l = linter_in(&dir, standard_client(), "", Output::discard(), Output::discard());
    l.update(&[], opts(UpdateMode::Apply)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), action.replacen("v1.3.0", "v1.5.0", 1));
}

#[test]
fn fixed_releases_are_not_aliases() {
    let c = fixture_client(&[rel("v1.2", SHA_V130, 90, true), rel("v1.2.1", SHA_V140, 30, true)], &[]);
    let (_, after, _) = run_update(c, &wf("example/action@v1.2"), opts(UpdateMode::Apply), "");
    assert_eq!(after, wf("example/action@v1.2.1"));
}

#[test]
fn current_alias_is_checked_against_its_release() {
    let src = wf("example/action@v1");
    let (res, after, out) = run_update(
        standard_client(),
        &src,
        opts(UpdateMode::Check),
        "update:\n  require-immutable-releases: false\n  exclude-prereleases: true\n",
    );
    assert_eq!((after.as_str(), res.violations), (src.as_str(), 0), "{out}");
    let c = fixture_client(&[rel("v1.5.0", SHA_V150, 10, true)], &[("v1", SHA_V150)]);
    let (res, _, out) = run_update(c, &src, opts(UpdateMode::Check), "update:\n  require-immutable-releases: true\n");
    assert_eq!(res.violations, 0, "v1 was checked as a release of its own:\n{out}");
}

#[test]
fn current_prerelease_breaks_the_policy() {
    let c = fixture_client(&[Rel { prerelease: true, ..rel("v2.0.0-rc.1", SHA_V200, 10, false) }], &[]);
    let (res, _, out) = run_update(
        c,
        &wf("example/action@v2.0.0-rc.1"),
        opts(UpdateMode::Check),
        "update:\n  exclude-prereleases: true\n",
    );
    assert_eq!(res.violations, 1, "{out}");
    assert!(out.contains("is a prerelease"), "{out}");
}

#[test]
fn says_when_the_search_was_cut_short() {
    let mut rels = vec![rel("v1.0.0", SHA_V130, 400, true)];
    for i in 1..=31 {
        rels.push(rel(&format!("v2.{i}.0"), &(i % 10).to_string().repeat(40), 1, true));
    }
    let uo = UpdateOptions { min_age: Some(30), ..opts(UpdateMode::Check) };
    let (res, _, out) = run_update(fixture_client(&rels, &[]), &wf("example/action@v1.0.0"), uo, "");
    assert_eq!(res.violations, 1, "{out}");
    assert!(out.contains("whether an update exists is unknown"), "{out}");
}

#[test]
fn refuses_an_overflowing_cooldown() {
    let dir = repository("");
    std::fs::write(dir.join(".github/workflows/ci.yaml"), wf("example/action@v1.3.0")).unwrap();
    let l = linter_in(&dir, fixture_client(&standard_releases(), &[]), "", Output::discard(), Output::discard());
    let uo = UpdateOptions { min_age: Some(106752), ..Default::default() };
    assert!(l.update(&[], uo).is_err(), "a cooldown that overflows must be refused");
}

#[test]
fn min_severity_hides_output_only() {
    let dir = repository("");
    let path = dir.join(".github/workflows/ci.yaml");
    std::fs::write(&path, wf("example/action@v1.3.0")).unwrap();
    let (out, ob) = Output::buffer();
    let lopts = LinterOptions {
        github_client: Some(standard_client()),
        online: true,
        working_dir: dir.to_string_lossy().into_owned(),
        min_severity: Severity::Error,
        format: "oneline".into(),
        ..Default::default()
    };
    let l = Linter::new(out, Output::discard(), lopts).unwrap();
    let res = l.update(&[], opts(UpdateMode::Apply)).unwrap();
    assert_eq!(res.updates, 1);
    assert!(!ob.text().contains("update-available"), "{}", ob.text());
    assert!(std::fs::read_to_string(&path).unwrap().contains("v1.5.0"), "the edit was lost");
}

#[test]
fn checks_the_named_release_when_two_tags_share_a_commit() {
    // v1.4.0 is old enough; v1.5.0 is at the same commit but inside the cooldown. The workflow names v1.4.0.
    let c = fixture_client(&[rel("v1.4.0", SHA_V140, 30, true), rel("v1.5.0", SHA_V140, 2, true)], &[]);
    let uo = UpdateOptions { min_age: Some(14), ..opts(UpdateMode::Check) };
    let (res, _, out) = run_update(c, &wf("example/action@v1.4.0"), uo, "");
    assert_eq!(res.violations, 0, "the named release was judged by another tag:\n{out}");
}

#[test]
fn moves_a_current_prerelease_to_the_stable_release() {
    let rels = || {
        fixture_client(
            &[Rel { prerelease: true, ..rel("v2.0.0-rc.1", SHA_V200, 30, false) }, rel("v2.0.0", SHA_V150, 20, false)],
            &[],
        )
    };
    let cfg = "update:\n  exclude-prereleases: true\n";
    let (_, after, _) = run_update(rels(), &wf("example/action@v2.0.0-rc.1"), opts(UpdateMode::Apply), cfg);
    assert_eq!(after, wf("example/action@v2.0.0"));
    // Without the policy a prerelease is the author's choice and stays
    let src = wf("example/action@v2.0.0-rc.1");
    let (_, after, _) = run_update(rels(), &src, opts(UpdateMode::Apply), "");
    assert_eq!(after, src, "a prerelease was changed without the policy");
    // A prerelease that is not in the tag list cannot be verified
    let (res, _, _) = run_update(rels(), &wf("example/action@v3.0.0-rc.1"), opts(UpdateMode::Check), cfg);
    assert_eq!(res.violations, 1);
}

/// Runs the command with the arguments after the program name.
fn command(args: &[&str], dir: &str) -> (i32, String, String) {
    let (out, ob) = Output::buffer();
    let (err, eb) = Output::buffer();
    let mut stdin = std::io::empty();
    let mut cmd =
        Command { stdin: &mut stdin, stdout: out, stderr: err, working_dir: dir.to_string(), on_rules_created: None };
    let mut a = vec!["jactionlint".to_string()];
    a.extend(args.iter().map(|s| s.to_string()));
    let code = cmd.main(&a);
    (code, ob.text(), eb.text())
}

#[test]
fn command_usage() {
    for (args, want) in [
        (&["update", "--check", "--apply"][..], "cannot be combined"),
        (&["update", "--no-online"], "--no-online"),
        (&["update", "--min-age=x"], "--min-age"),
        // The options of the linter that update has no use for are not options of update
        (&["update", "--fix"], "unexpected argument '--fix'"),
        (&["update", "--pin-only", "--min-age=3"], "--pin-only"),
        (&["update", "--action-rule=x"], "--action-rule"),
        (&["update", "--include-tag=v{1"], "--include-tag"),
        (&["update", "--exclude-action=("], "--exclude-action"),
    ] {
        let dir = repository("");
        std::fs::write(dir.join(".github/workflows/ci.yaml"), wf("example/action@v1.3.0")).unwrap();
        // The errors of the policy come before any lookup: an unreachable API is never asked
        let (code, _, err) = with_env(&[("GITHUB_API_URL", "http://127.0.0.1:9"), ("JACTIONLINT_ONLINE", "")], || {
            command(args, &dir.to_string_lossy())
        });
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: stderr {err:?} lacks {want:?}");
    }
    let (code, out, _) = command(&["update", "--help"], "");
    assert_eq!(code, 0);
    assert!(out.contains("jactionlint update"), "{out}");
}

/// Serializes the tests which change the environment.
static ENV: Mutex<()> = Mutex::new(());

fn with_env<T>(vars: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let old: Vec<(String, Option<String>)> = vars.iter().map(|(k, _)| (k.to_string(), std::env::var(k).ok())).collect();
    for (k, v) in vars {
        // SAFETY: the tests which read or change the environment hold ENV
        unsafe { std::env::set_var(k, v) };
    }
    let r = f();
    for (k, v) in old {
        // SAFETY: as above
        unsafe {
            match v {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
    }
    r
}

#[test]
fn command_refuses_what_it_cannot_do() {
    for (args, want) in
        [(&["update"][..], "JACTIONLINT_ONLINE=0"), (&["update", "--online-report=r.json"], "--online-report")]
    {
        let (code, _, err) = with_env(&[("JACTIONLINT_ONLINE", "0")], || command(args, ""));
        assert_eq!(code, 2, "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
}

/// `runRelock`: runs the update in a repository with a fake `gh actions-lock --relock`, and returns the directories it
/// ran in and the error of the update.
fn run_relock(
    mode: UpdateMode,
    lock: bool,
    workflow: &str,
    fail: Option<&str>,
) -> (Vec<String>, Result<UpdateResult, LintError>) {
    let dir = repository("");
    std::fs::write(dir.join(".github/workflows/ci.yaml"), workflow).unwrap();
    if lock {
        std::fs::write(dir.join(".github/workflows/actions.lock"), "{}\n").unwrap();
    }
    let l = linter_in(&dir, standard_client(), "oneline", Output::discard(), Output::discard());
    let ran = Arc::new(Mutex::new(Vec::new()));
    let r2 = ran.clone();
    let fail = fail.map(str::to_string);
    let uo = UpdateOptions {
        relock: Some(Box::new(move |d: &str| {
            r2.lock().unwrap().push(d.to_string());
            fail.clone().map_or(Ok(()), Err)
        })),
        ..opts(mode)
    };
    let res = l.update(&[], uo);
    let ran = ran.lock().unwrap().clone();
    (ran, res)
}

#[test]
fn apply_relocks_when_the_lock_file_exists() {
    let (ran, res) = run_relock(UpdateMode::Apply, true, &wf("example/action@v1.3.0"), None);
    res.unwrap();
    assert_eq!(ran.len(), 1, "{ran:?}");
}

#[test]
fn apply_relocks_without_changes() {
    let (ran, res) = run_relock(UpdateMode::Apply, true, &wf("./local"), None);
    res.unwrap();
    assert_eq!(ran.len(), 1, "want a relock although nothing changed: {ran:?}");
}

#[test]
fn apply_skips_relock_without_lock_file() {
    let (ran, res) = run_relock(UpdateMode::Apply, false, &wf("example/action@v1.3.0"), None);
    res.unwrap();
    assert!(ran.is_empty(), "{ran:?}");
}

#[test]
fn read_only_modes_never_relock() {
    for mode in [UpdateMode::Report, UpdateMode::Check, UpdateMode::Diff] {
        let (ran, res) = run_relock(mode, true, &wf("example/action@v1.3.0"), None);
        res.unwrap();
        assert!(ran.is_empty(), "{mode:?} relocked: {ran:?}");
    }
}

#[test]
fn apply_reports_a_relock_failure() {
    let (ran, res) = run_relock(UpdateMode::Apply, true, &wf("example/action@v1.3.0"), Some("boom"));
    let err = res.unwrap_err();
    assert!(err.message.contains("boom"), "{err}");
    assert!(err.message.contains(&ran[0]), "the failing root is named: {err}");
}

fn lock_root() -> PathBuf {
    let dir = repository("");
    std::fs::write(dir.join(".github/workflows/actions.lock"), "").unwrap();
    dir
}

#[test]
fn relock_roots_dedupes() {
    let dir = lock_root().to_string_lossy().into_owned();
    let other = repository("").to_string_lossy().into_owned();
    let got = relock_roots(&[dir.clone(), dir.clone(), String::new(), other]).unwrap();
    assert_eq!(got, vec![dir]);
}

#[cfg(unix)]
#[test]
fn relock_roots_dedupes_symlinks() {
    let dir = lock_root();
    let link = repository("").join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let got = relock_roots(&[dir.to_string_lossy().into_owned(), link.to_string_lossy().into_owned()]).unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
}

/// The default runner calls `gh actions-lock --relock` in the root.
#[cfg(unix)]
#[test]
fn run_gh_actions_lock_relock_arguments() {
    use std::os::unix::fs::PermissionsExt;
    let bin = repository("").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let root = repository("");
    let rec = repository("").join("args");
    let script = format!("#!/bin/sh\necho \"$@\" > {}\npwd >> {}\n", rec.display(), rec.display());
    std::fs::write(bin.join("gh"), script).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    with_env(&[("PATH", &path)], || run_gh_actions_lock_relock(&root.to_string_lossy())).unwrap();
    let b = std::fs::read_to_string(&rec).unwrap();
    let lines: Vec<&str> = b.trim().split('\n').collect();
    assert_eq!(lines[0], "actions-lock --relock");
    assert_eq!(lines.get(1).copied(), Some(root.to_string_lossy().as_ref()));
    // A failure names the command and its output
    std::fs::write(bin.join("gh"), "#!/bin/sh\necho '  bad  ' >&2\nexit 3\n").unwrap();
    let err = with_env(&[("PATH", &path)], || run_gh_actions_lock_relock(&root.to_string_lossy())).unwrap_err();
    assert_eq!(err, "`gh actions-lock --relock` failed, so .github/workflows/actions.lock was not relocked: bad");
    std::fs::write(bin.join("gh"), "#!/bin/sh\nexit 3\n").unwrap();
    let err = with_env(&[("PATH", &path)], || run_gh_actions_lock_relock(&root.to_string_lossy())).unwrap_err();
    assert!(err.ends_with("was not relocked: exit status 3"), "{err}");
}
