//! The Go tests of the fixes which the linter attaches with the online checks: online_pin_test.go,
//! online_pin_crlf_test.go, online_pin_truncated_test.go, the linting part of online_pin_command_test.go,
//! online_image_pin_test.go, online_image_reason_test.go, online_image_script_test.go, the fix tests of
//! rule_missing_version_comment_test.go and rule_missing_version_comment_lookup_test.go, and
//! TestPinFixCommentNamesTheMostSpecificTag of online_pin_version_test.go. The clients answer from
//! testdata/online/github.json or from the data of a test, never from the network.
//!
//! `apply_fixes` stands for `applyFixes` of fix.go (step 11): it applies the valid fixes of the mode whose edits do not
//! conflict with those of a fix applied before.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{online_fixture_client, temp_dir, with_fixture_rules, without_missing_timeout};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, RuleConfig, parse_config};
use jactionlint_core::{Fix, NoFixCode, Severity, TextEdit};
use jactionlint_github::client::{
    CompareStatus, GitHubAdvisory, GitHubBranchList, GitHubRepo, GitHubTagList, RefNamespace,
};
use jactionlint_github::time::parse_rfc3339;
use jactionlint_github::{Capability, Ctx, FixtureGitHubClient, GhError, GhResult, GitHubClient};

const PIN_CHECKOUT_V4: &str = "11d5960a326750d5838078e36cf38b85af677262";
const PIN_SETUP_NODE_V4: &str = "49933ea5288caeca8642d1e84afbd3f7d6820020";
const PIN_CHANGED_V45: &str = "48d8f15b2aaa3d255ca5af3eba4870f807ce6b3c";
const PIN_CHECKOUT_V422: &str = "11bd71901bbe5b1630ceea73d27597364c9af683";

const DIGEST_ALPINE: &str = "sha256:6baf43584bcb78f2e5847d1de515f23499913ac9f12bdf834811a3145eb11ca1";
const DIGEST_PG16: &str = "sha256:ca0bd484cb98bf4b24eb1010e73fb3fcbd6714d240fbc1a10eea5b7dbecb641d";
const DIGEST_UBUNTU: &str = "sha256:5ec03bb3441e8b0bf3b4f9cd4629a1ae763010dc3035bb8da3ae6cf026486401";
const DIGEST_NODE: &str = "sha256:32fa97f3363975684b08bf4e8a68a47c7905175cc20275b50b974bbd02aba731";
const DIGEST_UV050: &str = "sha256:0e0fb77970aceaa106c1fee7103ec3e4885f6c4289e32a596123af06d2e9db9d";
const IMAGE_TEST_HEAD: &str = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n";

const TAGS_SHA1: &str = "1111111111111111111111111111111111111111";
const TAGS_SHA2: &str = "2222222222222222222222222222222222222222";
const TAGS_SHA3: &str = "3333333333333333333333333333333333333333";

const MVC_CHECKOUT: &str = "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683"; // v4.2.2
const MVC_CHECKOUT_SHA: &str = "11bd71901bbe5b1630ceea73d27597364c9af683";
const MVC_NO_TAG: &str = "actions/checkout@2f547d07f23dec7f4a96fc091165260dcbe59529"; // no tag points to it
const MVC_ENABLED: &str = "rules:\n  missing-version-comment: warning\n";

fn parse(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}"))
}

fn fixture(json: &str) -> Arc<dyn GitHubClient> {
    Arc::new(FixtureGitHubClient::new(json.as_bytes()).unwrap())
}

/// A fresh project directory for each lint.
fn project() -> Arc<Project> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = temp_dir(&format!("online-pin-{}", N.fetch_add(1, Ordering::SeqCst)));
    Arc::new(Project::with_config(&d.to_string_lossy(), None))
}

fn linter(client: Option<Arc<dyn GitHubClient>>, cfg: Config, log: Output, debug: bool) -> Linter {
    let opts = LinterOptions {
        online: client.is_some(),
        github_client: client,
        config: Some(without_missing_timeout(cfg)),
        now: Some(parse_rfc3339("2026-10-13T12:00:00Z").unwrap()),
        debug,
        ..Default::default()
    };
    Linter::new(Output::discard(), log, opts).unwrap()
}

/// `lintOnline`: lints the workflow with the online checks served by the client.
fn lint_online(client: Arc<dyn GitHubClient>, cfg: Config, src: &str) -> (Vec<Error>, Linter) {
    let l = linter(Some(client), cfg, Output::discard(), false);
    let errs = l.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    (errs, l)
}

/// Lints the workflow without the online checks.
fn lint_offline(cfg: Config, src: &str) -> Vec<Error> {
    linter(None, cfg, Output::discard(), false).lint("test.yaml", src.as_bytes(), Some(project())).unwrap()
}

/// `workflowWith`.
fn workflow_with(steps: &[&str]) -> String {
    let mut b = String::from("on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n");
    for s in steps {
        b.push_str(&format!("      - {s}\n"));
    }
    b
}

fn line_ids(errs: &[Error]) -> Vec<String> {
    errs.iter().map(|e| format!("{}:{}", e.line, e.id)).collect()
}

fn last_with_id<'a>(errs: &'a [Error], id: &str) -> Option<&'a Error> {
    errs.iter().rfind(|e| e.id == id)
}

/// `unpinnedConfig`.
fn unpinned_config() -> Config {
    let mut c = Config::default();
    c.rules.insert("unpinned-uses".to_string(), RuleConfig::with_level(Severity::Error));
    c
}

/// `imagesConfig`.
fn images_config(extra: &str) -> Config {
    parse(&format!("rules:\n  unpinned-images: error\n  unpinned-uses: error\n{extra}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixMode {
    Safe,
    Unsafe,
}

/// `applyFixes`: the source with the fixes of the mode applied, and how many were.
fn apply_fixes(src: &str, errs: &[Error], mode: FixMode) -> (String, usize) {
    let src = src.as_bytes();
    let mut cands: Vec<(&Error, &Fix)> = errs
        .iter()
        .filter_map(|e| e.fix.as_ref().map(|f| (e, f)))
        .filter(|(_, f)| (!f.unsafe_ || mode == FixMode::Unsafe) && f.valid_for(src))
        .collect();
    cands.sort_by(|a, b| {
        let first = |f: &Fix| f.edits.iter().map(|e| e.start).min().unwrap_or(0);
        (a.1.unsafe_, &a.0.id, first(a.1), a.0.line, &a.0.message).cmp(&(
            b.1.unsafe_,
            &b.0.id,
            first(b.1),
            b.0.line,
            &b.0.message,
        ))
    });
    let mut edits: Vec<TextEdit> = Vec::new();
    let mut n = 0;
    for (_, f) in cands {
        let conflicts = |x: &TextEdit| {
            edits.iter().any(|y| (x.start < y.end && y.start < x.end) || (x.start == y.start && x.end == y.end))
        };
        if f.edits.iter().any(conflicts) {
            continue;
        }
        edits.extend(f.edits.iter().cloned());
        n += 1;
    }
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = Vec::with_capacity(src.len());
    let mut at = 0;
    for e in &edits {
        out.extend_from_slice(&src[at..e.start]);
        out.extend_from_slice(e.new_text.as_bytes());
        at = e.end;
    }
    out.extend_from_slice(&src[at..]);
    (String::from_utf8(out).unwrap(), n)
}

/// A client which serves the core calls of the client it wraps (a Go wrapper which embeds the `GitHubClient`
/// interface hides the optional ones) and the images of the test: `failingClient` with `fail`,
/// `failingImageClient` and `imageCountingClient` with `image`.
struct Wrap {
    inner: Arc<dyn GitHubClient>,
    fail: Option<GhError>,
    image: Option<GhResult<String>>,
    image_calls: AtomicUsize,
}

impl Wrap {
    fn new(inner: Arc<dyn GitHubClient>) -> Wrap {
        Wrap { inner, fail: None, image: None, image_calls: AtomicUsize::new(0) }
    }

    fn core<T>(&self, f: impl FnOnce() -> GhResult<T>) -> GhResult<T> {
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => f(),
        }
    }
}

impl GitHubClient for Wrap {
    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        self.core(|| self.inner.repository(ctx, owner, repo))
    }
    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        self.core(|| self.inner.tags(ctx, owner, repo))
    }
    fn resolve_ref(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        ns: RefNamespace,
        name: &str,
    ) -> GhResult<(String, bool)> {
        self.core(|| self.inner.resolve_ref(ctx, owner, repo, ns, name))
    }
    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        self.core(|| self.inner.branches(ctx, owner, repo, limit))
    }
    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        self.core(|| self.inner.compare(ctx, owner, repo, base, head))
    }
    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        self.core(|| self.inner.advisories(ctx, owner, repo))
    }
    fn supports(&self, cap: Capability) -> bool {
        cap == Capability::Images && self.image.is_some()
    }
    fn image_digest(&self, _: &Ctx, _: &str, _: &str, _: &str) -> GhResult<String> {
        self.image_calls.fetch_add(1, Ordering::SeqCst);
        self.image.clone().expect("the client serves no images")
    }
}

/// `failingClient{err: &GitHubStatusError{Status: 500}}`.
fn failing_client() -> Arc<dyn GitHubClient> {
    let mut c = Wrap::new(online_fixture_client());
    c.fail = Some(GhError::status(500, ""));
    Arc::new(c)
}

/// `tagsClient`: example/tags, where v1 is also v1.2 and v1.2.3, v2 is v2.0.1 and v2.0.2 (which version is meant is
/// not known), and "release" is a tag which is not a version.
fn tags_client() -> Arc<dyn GitHubClient> {
    let tags = format!(
        r#"{{"name":"v1","sha":"{TAGS_SHA1}"}},{{"name":"v1.2","sha":"{TAGS_SHA1}"}},{{"name":"v1.2.3","sha":"{TAGS_SHA1}"}},{{"name":"v2","sha":"{TAGS_SHA2}"}},{{"name":"v2.0.1","sha":"{TAGS_SHA2}"}},{{"name":"v2.0.2","sha":"{TAGS_SHA2}"}},{{"name":"release","sha":"{TAGS_SHA3}"}},{{"name":"v3","sha":"{TAGS_SHA3}"}},{{"name":"v3.0.0","sha":"{TAGS_SHA3}"}}"#
    );
    fixture(&format!(
        r#"{{"repos":{{"example/tags":{{"tags":{{"tags":[{tags}]}},"refs":{{"heads/v1":{{"found":false}},"heads/v1.2":{{"found":false}},"heads/v1.2.3":{{"found":false}},"heads/v2":{{"found":false}},"heads/release":{{"found":false}},"heads/v3":{{"found":false}}}}}}}}}}"#
    ))
}

// online_pin_test.go

/// `TestPinFixes`.
#[test]
fn pin_fixes() {
    let w = |s: String| s;
    let tests: Vec<(&str, String, String)> = vec![
        ("tag", w("uses: actions/checkout@v4".into()), format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4")),
        (
            "exact version tag",
            w("uses: actions/checkout@v4.2.2".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V422} # v4.2.2"),
        ),
        (
            "double quotes",
            w(r#"uses: "actions/checkout@v4""#.into()),
            format!(r#"uses: "actions/checkout@{PIN_CHECKOUT_V4}" # v4"#),
        ),
        (
            "single quotes",
            w("uses: 'actions/checkout@v4'".into()),
            format!("uses: 'actions/checkout@{PIN_CHECKOUT_V4}' # v4"),
        ),
        (
            "trailing white space",
            w("uses: actions/checkout@v4   ".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4"),
        ),
        (
            "comment naming the ref",
            w("uses: actions/checkout@v4 # v4".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4"),
        ),
        (
            "comment naming the ref among words",
            w("uses: actions/checkout@v4 # tag=v4 (see docs)".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # tag=v4 (see docs)"),
        ),
        (
            "comment of ratchet naming the ref",
            w("uses: actions/checkout@v4 # ratchet:actions/checkout@v4".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # ratchet:actions/checkout@v4"),
        ),
        (
            "comment of ratchet naming another action",
            w("uses: actions/checkout@v4 # ratchet:actions/cache@v4".into()),
            String::new(),
        ),
        (
            "another action",
            w("uses: actions/setup-node@v4".into()),
            format!("uses: actions/setup-node@{PIN_SETUP_NODE_V4} # v4"),
        ),
        (
            "a tag that is also a version of other tags",
            w("uses: tj-actions/changed-files@v45".into()),
            format!("uses: tj-actions/changed-files@{PIN_CHANGED_V45} # v45.0.2"),
        ),
        (
            "with other keys after",
            w("uses: actions/checkout@v4\n        with:\n          fetch-depth: 0".into()),
            format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4\n        with:\n          fetch-depth: 0"),
        ),
        ("a branch", w("uses: actions/upload-artifact@main".into()), String::new()),
        ("a ref which is a tag and a branch", w("uses: example/confusing@v1".into()), String::new()),
        ("an unknown tag", w("uses: actions/checkout@v99".into()), String::new()),
        ("a comment about something else", w("uses: actions/checkout@v4 # needed for the cache".into()), String::new()),
        ("an unknown repository", w("uses: example/forgotten@v1".into()), String::new()),
        (
            "a docker image of a registry which is not asked",
            w("uses: docker://quay.io/example/tool:1".into()),
            String::new(),
        ),
        ("an abbreviated sha", w("uses: actions/checkout@abc1234".into()), String::new()),
        ("a dynamic ref", w("uses: actions/checkout@${{ matrix.ref }}".into()), String::new()),
        ("a flow mapping", w("{uses: actions/checkout@v4, name: x}".into()), String::new()),
        // The tag is "v4#v4", which YAML reads as one plain value: it is not resolved as "v4" with a comment
        ("a tag with # in it", w("uses: actions/checkout@v4#v4".into()), String::new()),
    ];
    for (name, step, want) in tests {
        let src = workflow_with(&[&step]);
        let (errs, _) = lint_online(online_fixture_client(), unpinned_config(), &src);
        let Some(e) = last_with_id(&errs, "unpinned-uses") else {
            if want.is_empty() && step.contains('{') {
                continue; // Not reported at all
            }
            panic!("{name}: no unpinned-uses error: {:?}", line_ids(&errs));
        };
        if want.is_empty() {
            assert!(e.fix.is_none(), "{name}: an unfixable error must carry no fix: {:?}", e.fix);
            continue;
        }
        let fix = e.fix.as_ref().unwrap_or_else(|| panic!("{name}: no fix ({:?})", e.no_fix));
        assert!(!fix.unsafe_, "{name}: pinning an exact tag is safe");
        let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
        assert_eq!(n, 1, "{name}: fixes applied");
        assert_eq!(got, workflow_with(&[&want]), "{name}");

        // The result lints clean of the rule, and with the online checks too
        let (errs2, _) = lint_online(online_fixture_client(), unpinned_config(), &got);
        for x in &errs2 {
            assert!(
                !["unpinned-uses", "ref-version-mismatch", "impostor-commit", "stale-action-refs"]
                    .contains(&x.id.as_str()),
                "{name}: after the fix: {}: {}",
                x.id,
                x.message
            );
        }
    }
}

/// The reasons of the findings of `TestPinFixes` which have no fix, which the Go test does not check.
#[test]
fn pin_fix_reasons() {
    let tests: &[(&str, NoFixCode, &str)] = &[
        (
            "uses: actions/upload-artifact@main",
            NoFixCode::NeedsJudgment,
            "\"main\" is not a tag of actions/upload-artifact, so what it points to can change: choose the version to pin",
        ),
        (
            "uses: example/confusing@v1",
            NoFixCode::NeedsJudgment,
            "\"v1\" is both a branch and a tag of example/confusing: choose which one to pin",
        ),
        (
            "uses: actions/checkout@v4 # needed for the cache",
            NoFixCode::UnsupportedShape,
            "the line has other content after the value, or a comment which does not name the ref",
        ),
        (
            "uses: actions/checkout@abc1234",
            NoFixCode::UnsupportedShape,
            "\"actions/checkout@abc1234\" is not an action or workflow referenced by a symbolic ref, so there is no tag to resolve",
        ),
    ];
    for (step, code, reason) in tests {
        let (errs, _) = lint_online(online_fixture_client(), unpinned_config(), &workflow_with(&[step]));
        let e = last_with_id(&errs, "unpinned-uses").unwrap_or_else(|| panic!("{step}: {:?}", line_ids(&errs)));
        let n = e.no_fix.as_ref().unwrap_or_else(|| panic!("{step}: no reason"));
        assert_eq!((n.code, n.reason.as_str()), (*code, *reason), "{step}");
    }
}

/// `TestPinFixOfReusableWorkflow`.
#[test]
fn pin_fix_of_reusable_workflow() {
    let src = "on: push\njobs:\n  call:\n    uses: actions/checkout/.github/workflows/ci.yml@v4\n";
    let (errs, _) = lint_online(online_fixture_client(), unpinned_config(), src);
    let (got, n) = apply_fixes(src, &errs, FixMode::Safe);
    let want = format!(
        "on: push\njobs:\n  call:\n    uses: actions/checkout/.github/workflows/ci.yml@{PIN_CHECKOUT_V4} # v4\n"
    );
    assert_eq!((n, got), (1, want));
}

/// `TestPinFixesOnlyWithTheOnlineChecks`, with the reason of v2.
#[test]
fn pin_fixes_only_with_the_online_checks() {
    let errs = lint_offline(unpinned_config(), &workflow_with(&["uses: actions/checkout@v4"]));
    assert_eq!(errs.len(), 1, "{:?}", line_ids(&errs));
    assert!(errs[0].fix.is_none(), "offline there is no fix");
    let n = errs[0].no_fix.as_ref().expect("offline the finding says why it has no fix");
    assert_eq!(n.code, NoFixCode::OnlineRequired);
    assert_eq!(n.reason, "pinning needs GitHub to resolve the tag, run with --online to enable the fix");
}

/// `TestPinFixKeepsCRLFAndMultibyteLines`.
#[test]
fn pin_fix_keeps_crlf_and_multibyte_lines() {
    let src = "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - name: \"é日本\" \r\n        uses: actions/checkout@v4\r\n";
    let (errs, _) = lint_online(online_fixture_client(), unpinned_config(), src);
    let (got, n) = apply_fixes(src, &errs, FixMode::Safe);
    let want = src.replacen("@v4\r\n", &format!("@{PIN_CHECKOUT_V4} # v4\r\n"), 1);
    assert_eq!((n, got), (1, want));

    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - { name: \"é日本\", uses: actions/checkout@v4 }\n";
    let (errs, _) = lint_online(online_fixture_client(), unpinned_config(), src);
    for e in &errs {
        assert!(!(e.id == "unpinned-uses" && e.fix.is_some()), "a flow mapping is not edited: {:?}", e.fix);
    }
}

/// `TestPinFixNeedsResolvableTag`: a client that fails gives no fix and no crash, and the reason says the lookup
/// failed.
#[test]
fn pin_fix_needs_resolvable_tag() {
    let (errs, l) = lint_online(failing_client(), unpinned_config(), &workflow_with(&["uses: actions/checkout@v4"]));
    for e in &errs {
        assert!(e.fix.is_none(), "no fix is possible without GitHub: {:?}", e.fix);
    }
    let e = last_with_id(&errs, "unpinned-uses").expect("the finding");
    let n = e.no_fix.as_ref().expect("a reason");
    assert_eq!(n.code, NoFixCode::LookupFailed);
    assert!(n.reason.starts_with("pinning needs GitHub to resolve the ref and the lookup failed: "), "{}", n.reason);
    assert!(l.online_skipped() > 0, "the failed lookup of the fix is counted");
}

/// `FuzzPinFix` with its seeds: a fix is valid for the source and changes it.
#[test]
fn pin_fix_seeds() {
    use jactionlint_rules::support::scan::line_starts;
    let client = fixture(&format!(
        r#"{{"repos":{{"actions/checkout":{{"tags":{{"tags":[{{"name":"v4","sha":"{PIN_CHECKOUT_V4}"}}]}},"refs":{{"heads/v4":{{"found":false}}}}}}}}}}"#
    ));
    let seeds: &[&[u8]] = &[
        b"      - uses: actions/checkout@v4\n",
        b"      - uses: \"actions/checkout@v4\" # v4\n",
        b"      - {uses: actions/checkout@v4}\n",
        b"\xff\xfe uses: a/b@v1",
        b"",
    ];
    let mut fixed = 0;
    for src in seeds {
        for col in 0..40 {
            let starts = line_starts(src);
            let sess = jactionlint_github::OnlineSession::new(client.clone(), Default::default());
            let Ok(fix) = jactionlint::linter::pin::pin_fix(Some(&sess), src, starts[0], col, false, false) else {
                continue;
            };
            assert!(fix.valid_for(src), "an invalid fix {fix:?} for {src:?}");
            let errs = vec![Error { fix: Some(fix), ..Default::default() }];
            let (out, _) = apply_fixes(std::str::from_utf8(src).unwrap(), &errs, FixMode::Safe);
            assert_ne!(out.as_bytes(), *src, "a fix which changes nothing for {src:?}");
            fixed += 1;
        }
    }
    assert_eq!(fixed, 2, "the plain and the quoted value are fixed");
}

// online_pin_crlf_test.go, online_pin_truncated_test.go

/// `TestPinFixCommentKeepsCRLF`.
#[test]
fn pin_fix_comment_keeps_crlf() {
    let src =
        "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - uses: example/tags@v1\r\n";
    let (errs, _) = lint_online(tags_client(), unpinned_config(), src);
    let (got, n) = apply_fixes(src, &errs, FixMode::Safe);
    let want = format!(
        "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - uses: example/tags@{TAGS_SHA1} # v1.2.3\r\n"
    );
    assert_eq!((n, got), (1, want));
}

/// `TestPinFixCommentWithTruncatedTags`: with more tags than were read the comment names the tag as written.
#[test]
fn pin_fix_comment_with_truncated_tags() {
    let sha = "7".repeat(40);
    let c = fixture(&format!(
        r#"{{"repos":{{"example/many":{{"tags":{{"tags":[{{"name":"v4","sha":"{sha}"}},{{"name":"v4.2","sha":"{sha}"}}],"truncated":true}},"refs":{{"heads/v4":{{"found":false}}}}}}}}}}"#
    ));
    let src = workflow_with(&["uses: example/many@v4"]);
    let (errs, _) = lint_online(c, unpinned_config(), &src);
    let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
    assert_eq!((n, got), (1, workflow_with(&[&format!("uses: example/many@{sha} # v4")])));
}

// online_pin_command_test.go

/// The linting part of `TestCommandOnlineFixPinsTags`: offline the findings have no fix, online the fixes pin the
/// tags and the result lints clean. Running `--fix` is step 11.
#[test]
fn online_fix_pins_tags() {
    let src = workflow_with(&[
        "uses: actions/checkout@v4",
        r#"uses: "actions/checkout@v4"   "#,
        "uses: actions/checkout@v4 # v4",
    ]);
    let cfg = || parse("rules:\n  unpinned-uses: error\n");
    let errs = lint_offline(cfg(), &src);
    assert_eq!(errs.len(), 3, "{:?}", line_ids(&errs));
    assert_eq!(apply_fixes(&src, &errs, FixMode::Safe), (src.clone(), 0), "offline nothing can be resolved");

    let (errs, _) = lint_online(online_fixture_client(), cfg(), &src);
    let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
    let want = workflow_with(&[
        &format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4"),
        &format!(r#"uses: "actions/checkout@{PIN_CHECKOUT_V4}" # v4"#),
        &format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4"),
    ]);
    assert_eq!((n, got.as_str()), (3, want.as_str()));
    let (errs, _) = lint_online(online_fixture_client(), cfg(), &got);
    assert!(errs.is_empty(), "lint after the fix: {:?}", line_ids(&errs));
}

// online_pin_version_test.go

/// `TestPinFixCommentNamesTheMostSpecificTag`.
#[test]
fn pin_fix_comment_names_the_most_specific_tag() {
    let run = |cfg: Config, step: &str| {
        let src = workflow_with(&[step]);
        let (errs, _) = lint_online(tags_client(), cfg, &src);
        apply_fixes(&src, &errs, FixMode::Safe).0
    };
    let tests: &[(&str, &str, String)] = &[
        (
            "short tag gets the exact version",
            "uses: example/tags@v1",
            format!("uses: example/tags@{TAGS_SHA1} # v1.2.3"),
        ),
        ("a minor tag", "uses: example/tags@v1.2", format!("uses: example/tags@{TAGS_SHA1} # v1.2.3")),
        ("exact tag as written", "uses: example/tags@v1.2.3", format!("uses: example/tags@{TAGS_SHA1} # v1.2.3")),
        (
            "two versions on the commit: as written",
            "uses: example/tags@v2",
            format!("uses: example/tags@{TAGS_SHA2} # v2"),
        ),
        (
            "not a version: as written",
            "uses: example/tags@release",
            format!("uses: example/tags@{TAGS_SHA3} # release"),
        ),
        ("quoted", r#"uses: "example/tags@v1""#, format!(r#"uses: "example/tags@{TAGS_SHA1}" # v1.2.3"#)),
        (
            "an existing comment is left alone",
            "uses: example/tags@v1 # v1",
            format!("uses: example/tags@{TAGS_SHA1} # v1"),
        ),
    ];
    for (name, step, want) in tests {
        assert_eq!(run(unpinned_config(), step), workflow_with(&[want]), "{name}");
    }

    // short-pin-comment keeps the tag as written
    let cfg = parse("rules:\n  unpinned-uses:\n    level: error\n    short-pin-comment: true\n");
    assert_eq!(run(cfg, "uses: example/tags@v1"), workflow_with(&[&format!("uses: example/tags@{TAGS_SHA1} # v1")]));

    // the result passes the online checks
    let (errs, _) = lint_online(tags_client(), unpinned_config(), &run(unpinned_config(), "uses: example/tags@v1"));
    assert!(errs.is_empty(), "{:?}", errs.iter().map(|e| format!("{}: {}", e.id, e.message)).collect::<Vec<_>>());
}

// online_image_pin_test.go

/// `lintImages`.
fn lint_images(client: Arc<dyn GitHubClient>, cfg: Config, src: &str) -> Vec<Error> {
    lint_online(client, cfg, src).0
}

/// `TestImageFixes`.
#[test]
fn image_fixes() {
    let tests: Vec<(&str, &str, String)> = vec![
        (
            "container",
            "    container: alpine:3.19\n    steps:\n      - run: echo\n",
            format!("    container: alpine:3.19@{DIGEST_ALPINE}\n    steps:\n      - run: echo\n"),
        ),
        (
            "container with an image key",
            "    container:\n      image: postgres:16\n      options: --user root\n    steps:\n      - run: echo\n",
            format!(
                "    container:\n      image: postgres:16@{DIGEST_PG16}\n      options: --user root\n    steps:\n      - run: echo\n"
            ),
        ),
        (
            "quoted",
            "    container: \"ubuntu:22.04\"\n    steps:\n      - run: echo\n",
            format!("    container: \"ubuntu:22.04@{DIGEST_UBUNTU}\"\n    steps:\n      - run: echo\n"),
        ),
        (
            "single quoted with a comment",
            "    container: 'ubuntu:22.04' # the base\n    steps:\n      - run: echo\n",
            format!("    container: 'ubuntu:22.04@{DIGEST_UBUNTU}' # the base\n    steps:\n      - run: echo\n"),
        ),
        (
            "trailing white space",
            "    container: alpine:3.19  \n    steps:\n      - run: echo\n",
            format!("    container: alpine:3.19@{DIGEST_ALPINE}  \n    steps:\n      - run: echo\n"),
        ),
        (
            "service",
            "    services:\n      db:\n        image: postgres:16\n    steps:\n      - run: echo\n",
            format!(
                "    services:\n      db:\n        image: postgres:16@{DIGEST_PG16}\n    steps:\n      - run: echo\n"
            ),
        ),
        (
            "no tag is latest",
            "    container: node\n    steps:\n      - run: echo\n",
            format!("    container: node:latest@{DIGEST_NODE}\n    steps:\n      - run: echo\n"),
        ),
        (
            "the tag latest",
            "    container: node:latest\n    steps:\n      - run: echo\n",
            format!("    container: node:latest@{DIGEST_NODE}\n    steps:\n      - run: echo\n"),
        ),
        (
            "docker hub by name",
            "    container: docker.io/library/alpine:3.19\n    steps:\n      - run: echo\n",
            format!("    container: docker.io/library/alpine:3.19@{DIGEST_ALPINE}\n    steps:\n      - run: echo\n"),
        ),
        (
            "ghcr",
            "    container: ghcr.io/astral-sh/uv:0.5.0\n    steps:\n      - run: echo\n",
            format!("    container: ghcr.io/astral-sh/uv:0.5.0@{DIGEST_UV050}\n    steps:\n      - run: echo\n"),
        ),
        (
            "uses docker",
            "    steps:\n      - uses: docker://alpine:3.19\n",
            format!("    steps:\n      - uses: docker://alpine:3.19@{DIGEST_ALPINE}\n"),
        ),
        (
            "uses docker quoted",
            "    steps:\n      - uses: \"docker://alpine:3.19\"\n",
            format!("    steps:\n      - uses: \"docker://alpine:3.19@{DIGEST_ALPINE}\"\n"),
        ),
        (
            "matrix values",
            "    strategy:\n      matrix:\n        image: [alpine:3.19]\n    container: ${{ matrix.image }}\n    steps:\n      - run: echo\n",
            String::new(),
        ),
        (
            "matrix include values",
            "    strategy:\n      matrix:\n        include:\n          - image: alpine:3.19\n          - image: ubuntu:22.04\n    container: ${{ matrix.image }}\n    steps:\n      - run: echo\n",
            format!(
                "    strategy:\n      matrix:\n        include:\n          - image: alpine:3.19@{DIGEST_ALPINE}\n          - image: ubuntu:22.04@{DIGEST_UBUNTU}\n    container: ${{{{ matrix.image }}}}\n    steps:\n      - run: echo\n"
            ),
        ),
    ];
    for (name, job, want) in tests {
        let src = format!("{IMAGE_TEST_HEAD}{job}");
        let errs = lint_images(online_fixture_client(), images_config(""), &src);
        let (got, n) = apply_fixes(&src, &errs, FixMode::Unsafe);
        if want.is_empty() {
            // A flow sequence: not edited
            assert_eq!((n, got.as_str()), (0, src.as_str()), "{name}");
            continue;
        }
        assert!(n > 0, "{name}: no fix applied: {:?}", line_ids(&errs));
        assert_eq!(got, format!("{IMAGE_TEST_HEAD}{want}"), "{name}");
        // The plain mode leaves it
        assert_eq!(apply_fixes(&src, &errs, FixMode::Safe), (src.clone(), 0), "{name}: the fix is unsafe");
        // And what is left is clean
        for e in lint_images(online_fixture_client(), images_config(""), &got) {
            assert!(
                e.id != "unpinned-images" && e.id != "unpinned-uses",
                "{name}: after the fix: {}: {}",
                e.id,
                e.message
            );
        }
    }
}

/// `TestImageFixesAreUnsafeAndSaySo`.
#[test]
fn image_fixes_are_unsafe_and_say_so() {
    let src = format!("{IMAGE_TEST_HEAD}    container: alpine:3.19\n    steps:\n      - run: echo\n");
    let errs = lint_images(online_fixture_client(), images_config(""), &src);
    let fix = last_with_id(&errs, "unpinned-images").and_then(|e| e.fix.as_ref()).expect("a fix");
    assert!(fix.unsafe_, "{fix:?}");
    assert_eq!(
        fix.description,
        "Pin alpine:3.19 to sha256:6baf43584bcb, the digest the tag has in docker.io today. Unsafe: the image behind a tag moves, and the digest is the image of this moment"
    );
}

/// `TestImageFixesNoFix`.
#[test]
fn image_fixes_no_fix() {
    let tests: &[(&str, &str, NoFixCode, &str)] = &[
        (
            "another registry",
            "    container: quay.io/example/tool:1\n",
            NoFixCode::NeedsJudgment,
            "quay.io is not supported",
        ),
        ("a registry with a port", "    container: localhost:5000/tool:1\n", NoFixCode::NeedsJudgment, "not supported"),
        ("an image which is not there", "    container: example/gone:1\n", NoFixCode::NeedsJudgment, "has no image"),
        (
            "a name with capitals",
            "    container: ghcr.io/Example/Tool:1\n",
            NoFixCode::NeedsJudgment,
            "not a name of an image",
        ),
        ("an expression", "    container: ${{ vars.REGISTRY }}/tool:1.2\n", NoFixCode::UnsupportedShape, "expression"),
        (
            "an invalid digest",
            "    container: alpine:3.19@sha256:abc\n",
            NoFixCode::NeedsJudgment,
            "not a valid sha256 digest",
        ),
    ];
    for (name, job, code, reason) in tests {
        let src = format!("{IMAGE_TEST_HEAD}{job}    steps:\n      - run: echo\n");
        let errs = lint_images(online_fixture_client(), images_config(""), &src);
        let e = last_with_id(&errs, "unpinned-images").unwrap_or_else(|| panic!("{name}: {:?}", line_ids(&errs)));
        assert!(e.fix.is_none(), "{name}: no fix expected: {:?}", e.fix);
        let n = e.no_fix.as_ref().unwrap_or_else(|| panic!("{name}: no reason"));
        assert!(n.code == *code && n.reason.contains(reason), "{name}: {n:?}, want {code:?} containing {reason:?}");
    }
}

/// `TestImageFixNeedsTheOnlineChecks`.
#[test]
fn image_fix_needs_the_online_checks() {
    let src = format!("{IMAGE_TEST_HEAD}    container: alpine:3.19\n    steps:\n      - uses: docker://alpine:3.19\n");
    let errs = lint_offline(images_config(""), &src);
    let mut n = 0;
    for e in errs.iter().filter(|e| e.id == "unpinned-images" || e.id == "unpinned-uses") {
        n += 1;
        assert!(e.fix.is_none(), "{}: offline there is no fix", e.id);
        let nf = e.no_fix.as_ref().unwrap_or_else(|| panic!("{}: no reason", e.id));
        assert_eq!(nf.code, NoFixCode::OnlineRequired, "{}", e.id);
        assert_eq!(
            nf.reason, "pinning an image needs its registry to resolve the tag, run with --online to enable the fix",
            "{}",
            e.id
        );
    }
    assert_eq!(n, 2, "{:?}", line_ids(&errs));
}

/// `TestImageFixDoesNotTouchTheTagsOfActions`.
#[test]
fn image_fix_does_not_touch_the_tags_of_actions() {
    let src = workflow_with(&["uses: actions/checkout@v4", "uses: docker://alpine:3.19"]);
    let errs = lint_images(online_fixture_client(), images_config(""), &src);
    let (got, n) = apply_fixes(&src, &errs, FixMode::Unsafe);
    let want = workflow_with(&[
        &format!("uses: actions/checkout@{PIN_CHECKOUT_V4} # v4"),
        &format!("uses: docker://alpine:3.19@{DIGEST_ALPINE}"),
    ]);
    assert_eq!((n, got), (2, want));
}

/// `TestImageFixKeepsCRLF`.
#[test]
fn image_fix_keeps_crlf() {
    let src = "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    container: alpine:3.19\r\n    steps:\r\n      - name: \"é日本\"\r\n        uses: docker://alpine:3.19\r\n";
    let errs = lint_images(online_fixture_client(), images_config(""), src);
    let (got, n) = apply_fixes(src, &errs, FixMode::Unsafe);
    let want = src.replace("alpine:3.19\r\n", &format!("alpine:3.19@{DIGEST_ALPINE}\r\n"));
    assert_eq!((n, got), (2, want));
}

/// `TestImageFixOfDockerAction`.
#[test]
fn image_fix_of_docker_action() {
    let src = "name: x\ndescription: x\nruns:\n  using: docker\n  image: docker://alpine:3.19\n";
    let opts = LinterOptions {
        online: true,
        github_client: Some(online_fixture_client()),
        config: Some(with_fixture_rules(images_config(""))),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let errs = l.lint(".github/actions/x/action.yml", src.as_bytes(), None).unwrap();
    let (got, n) = apply_fixes(src, &errs, FixMode::Unsafe);
    let want = src.replacen("alpine:3.19", &format!("alpine:3.19@{DIGEST_ALPINE}"), 1);
    assert_eq!((n, got), (1, want), "{:?}", line_ids(&errs));
}

/// `TestImageFixRespectsTheDenyList`.
#[test]
fn image_fix_respects_the_deny_list() {
    let cfg = parse("online-options:\n  deny: [\"library/*\"]\nrules:\n  unpinned-images: error\n");
    let mut c = Wrap::new(online_fixture_client());
    c.image = Some(Ok(DIGEST_UV050.to_string()));
    let c = Arc::new(c);
    let src = format!(
        "{IMAGE_TEST_HEAD}    container: alpine:3.19\n    services:\n      cache:\n        image: ghcr.io/astral-sh/uv:0.5.0\n    steps:\n      - run: echo\n"
    );
    let (errs, l) = lint_online(c.clone(), cfg, &src);
    for e in errs.iter().filter(|e| e.id == "unpinned-images") {
        if e.message.contains("alpine") {
            assert!(e.fix.is_none() && e.no_fix.is_some(), "a denied image gets no fix: {:?} {:?}", e.fix, e.no_fix);
        }
        if e.message.contains("uv") {
            assert!(e.fix.is_some(), "an image which is not denied is pinned: {:?}", e.no_fix);
        }
    }
    assert_eq!(c.image_calls.load(Ordering::SeqCst), 1, "registry lookups, want 1 (the image of ghcr.io)");
    assert_eq!(l.online_coverage().unwrap().excluded_repositories, 1);
}

// online_image_reason_test.go

/// `TestImageFixReasonOfAFailedLookupIsAboutTheRegistry`.
#[test]
fn image_fix_reason_of_a_failed_lookup_is_about_the_registry() {
    let src = format!("{IMAGE_TEST_HEAD}    container: alpine:3.19\n    steps:\n      - run: echo\n");
    let mut c = Wrap::new(online_fixture_client());
    c.image = Some(Err(GhError::msg("boom")));
    let (errs, l) = lint_online(Arc::new(c), images_config(""), &src);
    let e = last_with_id(&errs, "unpinned-images").expect("a finding");
    let n = e.no_fix.as_ref().expect("a reason");
    assert_eq!(n.code, NoFixCode::LookupFailed);
    assert!(n.reason.contains("docker.io") && !n.reason.contains("GitHub") && !n.reason.contains("ref"), "{n:?}");
    // The lookup of the fix is a skipped lookup of the run, as in v2
    assert_eq!(l.online_skipped(), 1);

    // A denied image says so
    let cfg = parse("online-options:\n  deny: [\"library/*\"]\nrules:\n  unpinned-images: error\n");
    let (errs, _) = lint_online(online_fixture_client(), cfg, &src);
    for e in errs.iter().filter(|e| e.id == "unpinned-images") {
        assert!(e.no_fix.as_ref().is_some_and(|n| n.reason.contains("deny")), "a denied image: {:?}", e.no_fix);
    }
}

// online_image_script_test.go

/// `TestImageFixDoesNotEditScripts`.
#[test]
fn image_fix_does_not_edit_scripts() {
    let src = format!("{IMAGE_TEST_HEAD}    steps:\n      - run: docker run --rm alpine:3.19 echo hi\n");
    let errs = lint_images(online_fixture_client(), images_config(""), &src);
    let found: Vec<&Error> = errs.iter().filter(|e| e.id == "unpinned-images").collect();
    assert!(!found.is_empty(), "the image of a script is reported: {:?}", line_ids(&errs));
    for e in found {
        assert!(
            e.fix.is_none() && e.no_fix.as_ref().is_some_and(|n| n.reason.contains("script")),
            "a script image gets no fix and says why: {:?} {:?}",
            e.fix,
            e.no_fix
        );
    }
    assert_eq!(apply_fixes(&src, &errs, FixMode::Unsafe), (src.clone(), 0));
}

/// The debug lines of v2 for the findings without a fix.
#[test]
fn debug_lines_of_the_fixes() {
    let (log, buf) = Output::buffer();
    let l = linter(Some(online_fixture_client()), images_config(""), log, true);
    let src = format!(
        "{IMAGE_TEST_HEAD}    container: quay.io/example/tool:1\n    steps:\n      - uses: actions/upload-artifact@main\n"
    );
    l.lint("test.yaml", src.as_bytes(), Some(project())).unwrap();
    let log = buf.text();
    assert!(
        log.contains("[Linter] No fix for the image at line 5: the registry quay.io is not supported: only Docker Hub and ghcr.io are asked for a digest. pin the image with a digest from your registry, like \"image:tag@sha256:{digest}\"\n"),
        "{log}"
    );
    assert!(
        log.contains("[Linter] No fix for the error at line 7: \"main\" is not a tag of actions/upload-artifact, so what it points to can change: choose the version to pin\n"),
        "{log}"
    );
}

// rule_missing_version_comment_test.go

fn mvc_config() -> Config {
    parse(MVC_ENABLED)
}

/// `TestMissingVersionCommentFix`.
#[test]
fn missing_version_comment_fix() {
    let tests: Vec<(&str, String, String, Option<NoFixCode>)> = vec![
        ("no comment", format!("uses: {MVC_CHECKOUT}"), format!("uses: {MVC_CHECKOUT} # v4.2.2"), None),
        ("trailing white space", format!("uses: {MVC_CHECKOUT}   "), format!("uses: {MVC_CHECKOUT} # v4.2.2"), None),
        ("quoted", format!(r#"uses: "{MVC_CHECKOUT}""#), format!(r#"uses: "{MVC_CHECKOUT}" # v4.2.2"#), None),
        (
            "single quoted with other keys after",
            format!("uses: '{MVC_CHECKOUT}'\n        with:\n          fetch-depth: 0"),
            format!("uses: '{MVC_CHECKOUT}' # v4.2.2\n        with:\n          fetch-depth: 0"),
            None,
        ),
        (
            "upper case SHA",
            "uses: actions/checkout@11BD71901BBE5B1630CEEA73D27597364C9AF683".into(),
            "uses: actions/checkout@11BD71901BBE5B1630CEEA73D27597364C9AF683 # v4.2.2".into(),
            None,
        ),
        (
            "a comment without a version",
            format!("uses: {MVC_CHECKOUT} # needed"),
            String::new(),
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "a commit which no tag points to",
            format!("uses: {MVC_NO_TAG}"),
            String::new(),
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "a flow mapping",
            format!("{{uses: {MVC_CHECKOUT}, name: x}}"),
            String::new(),
            Some(NoFixCode::UnsupportedShape),
        ),
    ];
    for (name, step, want, code) in tests {
        let src = workflow_with(&[&step]);
        let (errs, _) = lint_online(online_fixture_client(), mvc_config(), &src);
        let e = last_with_id(&errs, "missing-version-comment")
            .unwrap_or_else(|| panic!("{name}: no finding: {:?}", line_ids(&errs)));
        if let Some(code) = code {
            assert!(e.fix.is_none(), "{name}: no fix expected: {:?}", e.fix);
            assert_eq!(e.no_fix.as_ref().map(|n| n.code), Some(code), "{name}: {:?}", e.no_fix);
            continue;
        }
        let fix = e.fix.as_ref().unwrap_or_else(|| panic!("{name}: a fix is expected ({:?})", e.no_fix));
        assert!(!fix.unsafe_, "{name}: the fix is safe");
        let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
        assert_eq!(n, 1, "{name}: fixes applied");
        assert_eq!(got, workflow_with(&[&want]), "{name}");
        // Linting the result: no finding of this rule, and the comment is the version of the commit
        let (errs2, _) = lint_online(online_fixture_client(), mvc_config(), &got);
        for x in &errs2 {
            assert!(
                x.id != "missing-version-comment" && x.id != "ref-version-mismatch",
                "{name}: after the fix: {}: {}",
                x.id,
                x.message
            );
        }
    }
}

/// The fix of `TestMissingVersionCommentFix` says what it adds.
#[test]
fn missing_version_comment_fix_description() {
    let (errs, _) =
        lint_online(online_fixture_client(), mvc_config(), &workflow_with(&[&format!("uses: {MVC_CHECKOUT}")]));
    let fix = last_with_id(&errs, "missing-version-comment").and_then(|e| e.fix.as_ref()).expect("a fix");
    assert_eq!(fix.description, "Add the comment \"# v4.2.2\", the tag of the pinned commit 11bd71901bbe");
}

/// `TestMissingVersionCommentNeedsOnlineForTheFix`.
#[test]
fn missing_version_comment_needs_online_for_the_fix() {
    let errs = lint_offline(mvc_config(), &workflow_with(&[&format!("uses: {MVC_CHECKOUT}")]));
    let e = last_with_id(&errs, "missing-version-comment").expect("a finding");
    assert!(e.fix.is_none());
    assert_eq!(e.no_fix.as_ref().map(|n| n.code), Some(NoFixCode::OnlineRequired));
}

/// `TestMissingVersionCommentAmbiguousVersion`.
#[test]
fn missing_version_comment_ambiguous_version() {
    // The commit is v2.0.1 and v2.0.2: nothing says which one to name
    let (errs, _) =
        lint_online(tags_client(), mvc_config(), &workflow_with(&[&format!("uses: example/tags@{TAGS_SHA2}")]));
    let e = last_with_id(&errs, "missing-version-comment").expect("a finding");
    assert!(e.fix.is_none());
    assert_eq!(
        e.no_fix.as_ref().map(|n| n.reason.as_str()),
        Some(
            "the commit has several versions of the same specificity (\"v2\", \"v2.0.1\", \"v2.0.2\"): choose the one to name"
        )
    );

    // A commit with a moving tag and an exact one gets the exact one
    let src = workflow_with(&[&format!("uses: example/tags@{TAGS_SHA1}")]);
    let (errs, _) = lint_online(tags_client(), mvc_config(), &src);
    let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
    assert_eq!((n, got), (1, workflow_with(&[&format!("uses: example/tags@{TAGS_SHA1} # v1.2.3")])));
}

/// `TestMissingVersionCommentFixKeepsCRLF`.
#[test]
fn missing_version_comment_fix_keeps_crlf() {
    let src = format!(
        "on: push\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - name: \"é日本\"\r\n        uses: {MVC_CHECKOUT}\r\n"
    );
    let (errs, _) = lint_online(online_fixture_client(), mvc_config(), &src);
    let (got, n) = apply_fixes(&src, &errs, FixMode::Safe);
    let want = src.replacen(&format!("{MVC_CHECKOUT_SHA}\r\n"), &format!("{MVC_CHECKOUT_SHA} # v4.2.2\r\n"), 1);
    assert_eq!((n, got), (1, want));
}

/// `TestMissingVersionCommentReasonOfAFailedLookup`.
#[test]
fn missing_version_comment_reason_of_a_failed_lookup() {
    let (errs, _) = lint_online(failing_client(), mvc_config(), &workflow_with(&[&format!("uses: {MVC_CHECKOUT}")]));
    let e = last_with_id(&errs, "missing-version-comment").expect("a finding");
    assert!(e.fix.is_none());
    let n = e.no_fix.as_ref().expect("a reason");
    assert_eq!(n.code, NoFixCode::LookupFailed);
    assert!(n.reason.contains("adding the version") && !n.reason.contains("pinning"), "{n:?}");
}
