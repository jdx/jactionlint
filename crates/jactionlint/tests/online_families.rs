//! The Go unit tests of the online parts of the rule families, which lint whole files with the online checks: the
//! environment gates of untrusted-checkout and agentic-actions (online_environment_test.go,
//! online_environment_needs_test.go), the metadata of remote actions and reusable workflows
//! (online_remote_action_test.go, online_remote_workflow_test.go and the parts of online_remote_action_command_test.go
//! which do not need the command line) and the tags of immutable releases (online_immutable_test.go).
//!
//! v2 serves most of them from a fake HTTP server of the GitHub API; the HTTP client is not what they test, so here a
//! fake [`GitHubClient`] answers instead and counts the requests by the path v2 would ask for. What only the HTTP
//! client does (a 403 asked again without the token, the repository asked for to decide about the token, the cache of
//! the answers across runs) is left to the tests of the client.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{online_fixture_client, temp_dir, without_missing_timeout};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::online::OnlineOptions;
use jactionlint_config::{Config, RuleConfig, parse_config};
use jactionlint_core::Severity;
use jactionlint_github::client::{
    CompareStatus, GitHubAdvisory, GitHubBranchList, GitHubEnvironment, GitHubRelease, GitHubRepo, GitHubTagList,
    RefNamespace,
};
use jactionlint_github::session::{EnvironmentGate, SessionOptions};
use jactionlint_github::{Capability, Ctx, GhError, GhResult, GitHubClient, OnlineSession, Sentinel};
use jactionlint_rules::support::online::remote_action;

/// A fake of the GitHub API (`fakeGitHub`, `filesClient`, `countingClient` and `failingClient` of v2): the files,
/// environments, repositories, releases and branches it is given, everything else not found. The core methods are
/// answered by the fixture client of testdata/online/github.json when it has one. It counts every request by the path
/// of the API v2 would ask for.
#[derive(Default)]
struct Fake {
    inner: Option<Arc<dyn GitHubClient>>,
    /// The optional interfaces it implements.
    caps: Vec<Capability>,
    /// "owner/repo@ref:path" in lower case owner and repo.
    files: HashMap<String, String>,
    /// Fails every request when set.
    err: Option<GhError>,
    /// Fails the lookups of the files ("o/r@ref:path").
    err_for: HashMap<String, GhError>,
    /// "o/r/name": whether the environment has required reviewers, or the error of the request.
    environments: HashMap<String, Result<bool, GhError>>,
    repos: HashMap<String, GitHubRepo>,
    /// "o/r/tag": whether the release is immutable, or the error of the request.
    releases: HashMap<String, Result<bool, GhError>>,
    /// "o/r/name" of the branches.
    branches: Vec<String>,
    hits: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

impl Fake {
    fn new() -> Fake {
        Fake::default()
    }

    /// `newFilesClient`: the files, over the fixture client.
    fn files(files: &[(&str, &str)]) -> Fake {
        Fake {
            inner: Some(online_fixture_client()),
            caps: vec![Capability::Files],
            files: files.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Fake::default()
        }
    }

    /// `failingFilesClient`.
    fn failing_files(err: GhError) -> Fake {
        Fake { err: Some(err), ..Fake::files(&[]) }
    }

    /// The fake API of the environments and releases of v2's command tests.
    fn api() -> Fake {
        Fake { caps: vec![Capability::Environments, Capability::Releases], ..Fake::default() }
    }

    fn hit(&self, path: String) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.hits.lock().unwrap().push(path);
    }

    /// `count`: the requests for the path.
    fn count(&self, path: &str) -> usize {
        self.hits.lock().unwrap().iter().filter(|p| *p == path).count()
    }

    /// `total`: every request.
    fn total(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn asked(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }

    fn fail(&self) -> GhResult<()> {
        self.err.clone().map_or(Ok(()), Err)
    }

    fn not_found(path: &str) -> GhError {
        GhError::with(path, Sentinel::NotFound)
    }
}

fn forbidden() -> GhError {
    GhError::status(403, "no")
}

impl GitHubClient for Fake {
    fn supports(&self, cap: Capability) -> bool {
        self.caps.contains(&cap)
    }

    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        let path = format!("/repos/{owner}/{repo}");
        self.hit(path.clone());
        self.fail()?;
        if let Some(r) = self.repos.get(&format!("{owner}/{repo}")) {
            return Ok(r.clone());
        }
        match &self.inner {
            Some(c) => c.repository(ctx, owner, repo),
            None => Err(Fake::not_found(&path)),
        }
    }

    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        let path = format!("/repos/{owner}/{repo}/tags");
        self.hit(path.clone());
        self.fail()?;
        match &self.inner {
            Some(c) => c.tags(ctx, owner, repo),
            None => Err(Fake::not_found(&path)),
        }
    }

    fn resolve_ref(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        ns: RefNamespace,
        name: &str,
    ) -> GhResult<(String, bool)> {
        self.hit(format!("/repos/{owner}/{repo}/git/ref/{}/{name}", ns.as_str()));
        self.fail()?;
        if ns == RefNamespace::Heads && self.branches.contains(&format!("{owner}/{repo}/{name}")) {
            return Ok(("a".repeat(40), true));
        }
        match &self.inner {
            Some(c) => c.resolve_ref(ctx, owner, repo, ns, name),
            None => Ok((String::new(), false)),
        }
    }

    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        let path = format!("/repos/{owner}/{repo}/branches");
        self.hit(path.clone());
        self.fail()?;
        match &self.inner {
            Some(c) => c.branches(ctx, owner, repo, limit),
            None => Err(Fake::not_found(&path)),
        }
    }

    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        let path = format!("/repos/{owner}/{repo}/compare/{base}...{head}");
        self.hit(path.clone());
        self.fail()?;
        match &self.inner {
            Some(c) => c.compare(ctx, owner, repo, base, head),
            None => Err(Fake::not_found(&path)),
        }
    }

    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        self.hit(format!("/advisories/{owner}/{repo}"));
        self.fail()?;
        match &self.inner {
            Some(c) => c.advisories(ctx, owner, repo),
            None => Ok(Vec::new()),
        }
    }

    fn file_content(&self, _: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
        let key = format!("{}@{git_ref}:{path}", format!("{owner}/{repo}").to_lowercase());
        self.hit(key.clone());
        self.fail()?;
        if let Some(e) = self.err_for.get(&key) {
            return Err(e.clone());
        }
        match self.files.get(&key) {
            Some(s) => Ok(s.clone().into_bytes()),
            None => Err(Fake::not_found(&key)),
        }
    }

    fn environment(&self, _: &Ctx, owner: &str, repo: &str, name: &str) -> GhResult<GitHubEnvironment> {
        let path = format!("/repos/{owner}/{repo}/environments/{name}");
        self.hit(path.clone());
        self.fail()?;
        match self.environments.get(&format!("{owner}/{repo}/{name}")) {
            Some(Ok(r)) => Ok(GitHubEnvironment { name: name.to_string(), required_reviewers: *r }),
            Some(Err(e)) => Err(e.clone()),
            None => Err(Fake::not_found(&path)),
        }
    }

    fn release(&self, _: &Ctx, owner: &str, repo: &str, tag: &str) -> GhResult<GitHubRelease> {
        let path = format!("/repos/{owner}/{repo}/releases/tags/{tag}");
        self.hit(path.clone());
        self.fail()?;
        match self.releases.get(&format!("{owner}/{repo}/{tag}")) {
            Some(Ok(immutable)) => Ok(GitHubRelease { tag: tag.to_string(), immutable: *immutable, prerelease: false }),
            Some(Err(e)) => Err(e.clone()),
            None => Err(Fake::not_found(&path)),
        }
    }
}

/// The tests of this binary run one at a time, each holding the guard of [`serial`] for its whole run: some set
/// GITHUB_REPOSITORY, which the environment gates of every file linted with the online checks read, and the
/// environment must not change while another thread may read it (to run git, or in a library).
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sets GITHUB_REPOSITORY (removes it for ""). The test calling it holds the guard of [`serial`].
fn set_repository(v: &str) {
    assert!(SERIAL.try_lock().is_err(), "set_repository outside of a test that holds serial()");
    // SAFETY: every test of this binary holds the guard of `serial`, so no other thread reads the environment
    unsafe {
        if v.is_empty() {
            std::env::remove_var("GITHUB_REPOSITORY");
        } else {
            std::env::set_var("GITHUB_REPOSITORY", v);
        }
    }
}

fn parse(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}"))
}

/// `remoteMetadataConfig`: the other online rules are quiet.
fn remote_metadata_config() -> Config {
    let mut c = Config::default();
    for id in [
        "archived-uses",
        "known-vulnerable-actions",
        "ref-confusion",
        "stale-action-refs",
        "impostor-commit",
        "ref-version-mismatch",
        "repojacking",
    ] {
        c.rules.insert(id.to_string(), RuleConfig::with_level(Severity::Off));
    }
    c
}

/// The linter with the online checks served by the client.
fn online_linter(client: Arc<Fake>, cfg: Option<Config>, online_options: OnlineOptions, log: Output) -> Linter {
    let opts = LinterOptions {
        online: true,
        github_client: Some(client),
        online_options,
        config: cfg.map(without_missing_timeout),
        ..Default::default()
    };
    Linter::new(Output::discard(), log, opts).unwrap()
}

/// `lintOnline`: test.yaml in an empty repository with the online checks.
fn lint_online(client: &Arc<Fake>, cfg: Config, src: &str) -> (Vec<Error>, Linter) {
    let l = online_linter(client.clone(), Some(cfg), OnlineOptions::default(), Output::discard());
    let dir = fresh("lint");
    let proj = Arc::new(Project::with_config(&dir.root.to_string_lossy(), None));
    let errs = l.lint("test.yaml", src.as_bytes(), Some(proj)).unwrap();
    (errs, l)
}

/// `lintRemote`.
fn lint_remote(client: &Arc<Fake>, src: &str) -> (Vec<Error>, Linter) {
    lint_online(client, remote_metadata_config(), src)
}

/// `workflowWith`.
fn workflow_with(steps: &[&str]) -> String {
    let mut s = String::from("on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n");
    for st in steps {
        s.push_str(&format!("      - {st}\n"));
    }
    s
}

/// `jobsWith`.
fn jobs_with(jobs: &[&str]) -> String {
    format!("on: push\njobs:\n{}", jobs.concat())
}

/// `lineIDsOf`.
fn line_ids(errs: &[Error]) -> Vec<String> {
    errs.iter().map(|e| format!("{}:{}", e.line, e.id)).collect()
}

/// A repository for one test, removed when it is dropped.
struct Repo {
    root: PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Repo {
    fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
}

/// A new empty directory, unique in the run (the tests run in parallel), removed when it is dropped.
fn fresh(name: &str) -> Repo {
    static N: AtomicUsize = AtomicUsize::new(0);
    Repo { root: temp_dir(&format!("online-{name}-{}", N.fetch_add(1, Ordering::SeqCst))) }
}

/// `onlineProject`: a repository with the workflow at .github/workflows/ci.yaml and the configuration, in which
/// missing-timeout is off and the profile is correctness unless it says otherwise.
fn online_project(name: &str, workflow: &str, config: &str) -> Repo {
    let r = fresh(name);
    std::fs::create_dir_all(r.root.join(".git")).unwrap();
    r.write(".github/workflows/ci.yaml", workflow);
    let config = if config.is_empty() {
        "rules:\n  missing-timeout: off\n".to_string()
    } else if let Some(rest) = config.strip_prefix("rules:\n") {
        format!("rules:\n  missing-timeout: off\n{rest}")
    } else {
        config.to_string()
    };
    // The Go tests run with the correctness profile for a configuration which sets none (`implicitProfile`)
    let config = if config.contains("profile:") { config } else { format!("profile: correctness\n{config}") };
    r.write(".github/jactionlint.yaml", &config);
    r
}

/// The findings of the file of the repository, linted as the command does with or without `--online`, and the
/// linter.
fn run_in(repo: &Repo, rel: &str, client: &Arc<Fake>, online: bool, opts: OnlineOptions) -> (Vec<Error>, Linter) {
    let lopts = LinterOptions {
        online,
        github_client: Some(client.clone()),
        online_options: opts,
        working_dir: repo.root.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), lopts).unwrap();
    let errs = l.lint_files(&[repo.path(rel)], None).unwrap();
    (errs, l)
}

/// [`run_in`] for the workflow of [`online_project`].
fn run(repo: &Repo, client: &Arc<Fake>, online: bool) -> (Vec<Error>, Linter) {
    run_in(repo, ".github/workflows/ci.yaml", client, online, OnlineOptions::default())
}

fn has_id(errs: &[Error], id: &str) -> bool {
    errs.iter().any(|e| e.id == id)
}

fn messages(errs: &[Error]) -> String {
    errs.iter().map(|e| format!("{}:{}: {} [{}]\n", e.line, e.column, e.message, e.id)).collect()
}

// online_environment_test.go

const ENVIRONMENT_WORKFLOW: &str = "on: pull_request_target
jobs:
  deploy:
    runs-on: ubuntu-latest
    environment: ENVIRONMENT
    steps:
      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2
        with:
          ref: ${{ github.event.pull_request.head.sha }}
      - run: npm ci && npm test
";

/// `environmentConfig`: the online rules are off, so that the requests of the tests are the ones for the
/// environments.
const ENVIRONMENT_CONFIG: &str = "profile: default\nrules:\n  missing-timeout: off\n  impostor-commit: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  stale-action-refs: off\n  archived-uses: off\n  ref-version-mismatch: off\n  unpinned-uses: off\n  repojacking: off\n";

fn environment_fake(envs: &[(&str, Result<bool, GhError>)], repos: &[(&str, GitHubRepo)]) -> Arc<Fake> {
    Arc::new(Fake {
        environments: envs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        repos: repos.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        ..Fake::api()
    })
}

fn public() -> GitHubRepo {
    GitHubRepo { default_branch: "main".into(), ..Default::default() }
}

fn private() -> GitHubRepo {
    GitHubRepo { default_branch: "main".into(), private: true, ..Default::default() }
}

/// The environment of the job decides when it has required reviewers, and is only a name when it has none.
#[test]
fn environment_gate_requests() {
    let _serial = serial();
    struct Case {
        name: &'static str,
        env: &'static str,
        envs: Vec<(&'static str, Result<bool, GhError>)>,
        repos: Vec<(&'static str, GitHubRepo)>,
        finding: bool,
        skipped: usize,
        requests: Vec<(&'static str, usize)>,
    }
    let cases = vec![
        Case {
            name: "required reviewers",
            env: "release",
            envs: vec![("o/r/release", Ok(true))],
            repos: vec![],
            finding: false,
            skipped: 0,
            requests: vec![("/repos/o/r/environments/release", 1)],
        },
        Case {
            name: "no required reviewers",
            env: "release",
            envs: vec![("o/r/release", Ok(false))],
            repos: vec![],
            finding: true,
            skipped: 0,
            requests: vec![("/repos/o/r/environments/release", 1)],
        },
        Case {
            // The environment does not exist in a public repository: GitHub creates it empty
            name: "missing in a public repository",
            env: "relase",
            envs: vec![],
            repos: vec![("o/r", public())],
            finding: true,
            skipped: 0,
            requests: vec![("/repos/o/r/environments/relase", 1), ("/repos/o/r", 1)],
        },
        Case {
            // The token may not see the environment of a private repository: nothing is known
            name: "not found in a private repository",
            env: "release",
            envs: vec![],
            repos: vec![("o/r", private())],
            finding: false,
            skipped: 1,
            requests: vec![("/repos/o/r/environments/release", 1), ("/repos/o/r", 1)],
        },
        Case {
            name: "forbidden",
            env: "release",
            envs: vec![("o/r/release", Err(GhError::status(403, "Resource not accessible by integration")))],
            repos: vec![],
            finding: false,
            skipped: 1,
            requests: vec![("/repos/o/r/environments/release", 1)],
        },
        Case {
            // A name that is computed is not looked up
            name: "expression",
            env: "${{ github.event.pull_request.base.ref }}",
            envs: vec![],
            repos: vec![],
            finding: false,
            skipped: 0,
            requests: vec![],
        },
    ];
    set_repository("o/r");
    for tc in cases {
        let f = environment_fake(&tc.envs, &tc.repos);
        let repo = online_project("env", &ENVIRONMENT_WORKFLOW.replace("ENVIRONMENT", tc.env), ENVIRONMENT_CONFIG);
        let (errs, l) = run(&repo, &f, true);
        assert_eq!(has_id(&errs, "untrusted-checkout"), tc.finding, "{}: {}", tc.name, messages(&errs));
        if tc.finding {
            assert!(messages(&errs).contains("no one has to approve the run"), "{}: {}", tc.name, messages(&errs));
        }
        assert_eq!(l.online_skipped(), tc.skipped, "{}: skipped lookups", tc.name);
        for (path, n) in &tc.requests {
            assert_eq!(f.count(path), *n, "{}: requests for {path}: {:?}", tc.name, f.asked());
        }
        let sum: usize = tc.requests.iter().map(|(_, n)| n).sum();
        assert_eq!(f.total(), sum, "{}: requests in all: {:?}", tc.name, f.asked());
    }
}

/// Without the online checks nothing is asked, and the environment is trusted.
#[test]
fn environment_is_trusted_without_online() {
    let _serial = serial();
    set_repository("o/r");
    let f = environment_fake(&[("o/r/release", Ok(false))], &[]);
    let repo =
        online_project("env-offline", &ENVIRONMENT_WORKFLOW.replace("ENVIRONMENT", "release"), ENVIRONMENT_CONFIG);
    let (errs, _) = run(&repo, &f, false);
    assert!(!has_id(&errs, "untrusted-checkout") && f.total() == 0, "{} requests\n{}", f.total(), messages(&errs));
}

/// The repository comes from the remote "origin" of the clone when GITHUB_REPOSITORY is not set.
#[test]
fn environment_repository_from_the_remote() {
    let _serial = serial();
    set_repository("");
    let f = environment_fake(&[("acme/widgets/release", Ok(false))], &[]);
    let repo =
        online_project("env-remote", &ENVIRONMENT_WORKFLOW.replace("ENVIRONMENT", "release"), ENVIRONMENT_CONFIG);
    repo.write(".git/config", "[remote \"origin\"]\n\turl = git@github.com:acme/widgets.git\n");
    let (errs, _) = run(&repo, &f, true);
    assert!(
        has_id(&errs, "untrusted-checkout") && f.count("/repos/acme/widgets/environments/release") == 1,
        "{:?}\n{}",
        f.asked(),
        messages(&errs)
    );
}

/// Without a known repository the environment is trusted and nothing is asked.
#[test]
fn environment_without_repository_is_trusted() {
    let _serial = serial();
    set_repository("");
    let f = environment_fake(&[], &[]);
    let repo =
        online_project("env-norepo", &ENVIRONMENT_WORKFLOW.replace("ENVIRONMENT", "release"), ENVIRONMENT_CONFIG);
    let (errs, _) = run(&repo, &f, true);
    assert!(!has_id(&errs, "untrusted-checkout") && f.total() == 0, "{:?}\n{}", f.asked(), messages(&errs));
}

/// A client which cannot look up environments leaves them trusted without counting a skipped lookup.
#[test]
fn environment_gate_client_without_lookup() {
    let _serial = serial();
    let c = Arc::new(Fake { err: Some(GhError::msg("x")), ..Fake::new() });
    let sess = OnlineSession::new(c, SessionOptions::default());
    let r = sess.environment_gate("o", "r", "release");
    assert!(r.as_ref().is_err_and(|e| e.is(Sentinel::NoEnvironmentLookup)), "{r:?}");
    assert_eq!(sess.skipped_lookups(), 0);
    // With the lookup, the answers of the session
    let c = environment_fake(&[("o/r/release", Ok(true)), ("o/r/plain", Ok(false))], &[("o/r", public())]);
    let sess = OnlineSession::new(c, SessionOptions::default());
    assert_eq!(sess.environment_gate("o", "r", "release").unwrap(), EnvironmentGate::Reviewers);
    assert_eq!(sess.environment_gate("o", "r", "plain").unwrap(), EnvironmentGate::None);
    assert_eq!(sess.environment_gate("o", "r", "gone").unwrap(), EnvironmentGate::Missing);
}

/// A job which a condition guards is not looked up: nothing is asked when the environment would not decide.
#[test]
fn environment_is_not_looked_up_for_a_guarded_agent() {
    let _serial = serial();
    set_repository("o/r");
    let f = environment_fake(&[("o/r/release", Err(forbidden()))], &[]);
    let wf = "on: issue_comment
jobs:
  guarded:
    runs-on: ubuntu-latest
    environment: release
    if: github.event.comment.author_association == 'OWNER'
    steps:
      - uses: google-github-actions/run-gemini-cli@v0
        with:
          prompt: Answer the comment
";
    let repo = online_project("env-agent", wf, &format!("{ENVIRONMENT_CONFIG}  agentic-actions: error\n"));
    let (errs, _) = run(&repo, &f, true);
    assert!(
        f.count("/repos/o/r/environments/release") == 0 && !has_id(&errs, "agentic-actions"),
        "{:?}\n{}",
        f.asked(),
        messages(&errs)
    );
}

const OPT_OUT_WORKFLOW: &str = "on: pull_request_target
jobs:
  deploy:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ github.event.pull_request.head.sha }}
          allow-unsafe-pr-checkout: true
";

const CALLEE_OPT_OUT_WORKFLOW: &str = "on:
  workflow_call:
    inputs:
      ref:
        type: string
        required: true
jobs:
  deploy:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ inputs.ref }}
          allow-unsafe-pr-checkout: true
";

/// The step which turns off the protection of actions/checkout goes through the same decision about the environment as
/// the checkout which runs the code, in a workflow and in a reusable workflow whose callers are not known: the
/// reviewers decide, and only an environment which is no gate brings the finding back.
#[test]
fn environment_gate_for_the_opt_out_of_the_checkout_protection() {
    let _serial = serial();
    set_repository("o/r");
    for wf in [OPT_OUT_WORKFLOW, CALLEE_OPT_OUT_WORKFLOW] {
        for (name, answer, online, finding, skipped) in [
            ("required reviewers", Some(Ok(true)), true, false, 0),
            ("no required reviewers", Some(Ok(false)), true, true, 0),
            ("the lookup fails", Some(Err(forbidden())), true, false, 1),
            ("without --online", None, false, false, 0),
        ] {
            let envs: Vec<(&str, Result<bool, GhError>)> = answer.into_iter().map(|a| ("o/r/release", a)).collect();
            let f = environment_fake(&envs, &[]);
            let repo = online_project("env-optout", wf, ENVIRONMENT_CONFIG);
            let (errs, l) = run(&repo, &f, online);
            let out = messages(&errs);
            assert_eq!(out.contains("\"allow-unsafe-pr-checkout\""), finding, "{name}:\n{out}");
            if finding {
                assert!(out.contains("no required reviewers"), "{name}:\n{out}");
            }
            if !online {
                assert_eq!(f.total(), 0, "{name}: requests without --online");
                continue;
            }
            assert_eq!(l.online_skipped(), skipped, "{name}: skipped lookups");
        }
    }
}

/// The environment of a job is looked up only for a finding that depends on the answer: a reusable workflow whose
/// callers are not known and that has no step with the input makes no request, so a token that cannot read the
/// environment does not fail --online=strict there.
#[test]
fn environment_gate_of_a_callee_without_the_opt_out_is_not_looked_up() {
    let _serial = serial();
    set_repository("o/r");
    let f = environment_fake(&[("o/r/release", Err(forbidden()))], &[]);
    let wf = CALLEE_OPT_OUT_WORKFLOW.replacen("          allow-unsafe-pr-checkout: true\n", "", 1);
    assert_ne!(wf, CALLEE_OPT_OUT_WORKFLOW);
    let repo = online_project("env-callee", &wf, ENVIRONMENT_CONFIG);
    let (errs, _) = run(&repo, &f, true);
    assert_eq!(f.count("/repos/o/r/environments/release"), 0, "{}", messages(&errs));
}

/// A needed job that holds the job back decides before the environment of the job is asked about, as in a workflow.
#[test]
fn environment_gate_of_a_callee_behind_a_needed_job_is_not_looked_up() {
    let _serial = serial();
    set_repository("o/r");
    let f = environment_fake(&[("o/r/release", Err(forbidden()))], &[]);
    let wf = CALLEE_OPT_OUT_WORKFLOW.replacen(
        "  deploy:\n",
        "  gate:\n    if: github.actor == 'trusted'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  deploy:\n    needs: gate\n",
        1,
    );
    assert_ne!(wf, CALLEE_OPT_OUT_WORKFLOW);
    let repo = online_project("env-needed", &wf, ENVIRONMENT_CONFIG);
    let (errs, _) = run(&repo, &f, true);
    let out = messages(&errs);
    assert_eq!(f.count("/repos/o/r/environments/release"), 0, "{out}");
    assert!(!out.contains("\"allow-unsafe-pr-checkout\""), "the needed job holds the job back:\n{out}");
}

// online_environment_needs_test.go

const ENVIRONMENT_NEEDS_WORKFLOW: &str = "on: pull_request_target
jobs:
  approval:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - run: echo approved
  deploy:
    needs: approval
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2
        with:
          ref: ${{ github.event.pull_request.head.sha }}
      - run: npm ci && npm test
";

/// A job that needs a job with an environment is held back with it, unless the online checks find that the
/// environment has no required reviewers: the same answer as for the environment of the job itself.
#[test]
fn environment_of_needed_job() {
    let _serial = serial();
    set_repository("o/r");
    for (name, reviewers, online, finding) in
        [("reviewers", true, true, false), ("no reviewers", false, true, true), ("offline", false, false, false)]
    {
        let f = environment_fake(&[("o/r/release", Ok(reviewers))], &[]);
        let repo = online_project("env-needs", ENVIRONMENT_NEEDS_WORKFLOW, ENVIRONMENT_CONFIG);
        let (errs, _) = run(&repo, &f, online);
        assert_eq!(has_id(&errs, "untrusted-checkout"), finding, "{name}:\n{}", messages(&errs));
    }
}

const ENVIRONMENT_CALLER_WORKFLOW: &str = "on: pull_request_target
jobs:
  build:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - uses: ./.github/actions/build
        with:
          ref: ${{ github.event.pull_request.head.sha }}
";

const ENVIRONMENT_CALLEE_ACTION: &str = "name: build
description: checks out a ref and builds
inputs:
  ref:
    description: the ref
runs:
  using: composite
  steps:
    - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683 # v4.2.2
      with:
        ref: ${{ inputs.ref }}
    - run: make
      shell: bash
";

/// A composite action is judged for the calls that reach it, and a call in a job with an environment is held back like
/// the job would be: only when the online checks do not find that the environment has no required reviewers.
#[test]
fn environment_of_calling_job() {
    let _serial = serial();
    set_repository("o/r");
    for (name, reviewers, finding) in [("reviewers", true, false), ("no reviewers", false, true)] {
        let f = environment_fake(&[("o/r/release", Ok(reviewers))], &[]);
        let repo = online_project("env-caller", ENVIRONMENT_CALLER_WORKFLOW, ENVIRONMENT_CONFIG);
        repo.write(".github/actions/build/action.yml", ENVIRONMENT_CALLEE_ACTION);
        let (errs, _) = run_in(&repo, ".github/actions/build/action.yml", &f, true, OnlineOptions::default());
        assert_eq!(has_id(&errs, "untrusted-checkout"), finding, "{name}:\n{}", messages(&errs));
    }
}

// online_remote_action_test.go

const REMOTE_COMPOSITE: &str = "name: tool
description: d
inputs:
  name:
    description: n
    required: true
  old:
    description: o
    deprecationMessage: use name
outputs:
  result:
    description: r
    value: ${{ steps.x.outputs.r }}
runs:
  using: composite
  steps:
    - run: echo
      shell: bash
";

#[test]
fn remote_action_inputs_are_checked_at_the_pinned_ref() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("o/tool@v1:action.yml", REMOTE_COMPOSITE)]));
    let (errs, l) = lint_remote(
        &c,
        &workflow_with(&[
            "uses: o/tool@v1",
            "uses: o/tool@v1\n        with:\n          name: x\n          old: y\n          typo: z",
            "uses: o/tool@v1\n        with:\n          name: x",
        ]),
    );
    assert_eq!(line_ids(&errs), ["6:missing-action-input", "10:deprecated-action-input", "11:unknown-action-input"]);
    assert_eq!(c.total(), 1, "one action at one ref is read once: {:?}", c.asked());
    assert_eq!(l.online_skipped(), 0);
    for e in &errs {
        assert!(e.message.contains("\"o/tool@v1\"") && e.message.contains("read from GitHub"), "{}", e.message);
    }
}

#[test]
fn remote_action_lookup_tries_action_yaml_and_subdirectories() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[
        ("o/tool@v1:sub/dir/action.yaml", REMOTE_COMPOSITE),
        ("o/tool@v1:action.yaml", REMOTE_COMPOSITE),
    ]));
    let (errs, _) =
        lint_remote(&c, &workflow_with(&["uses: o/tool/sub/dir@v1", "uses: o/tool/sub/dir/@v1", "uses: o/tool@v1"]));
    assert_eq!(errs.len(), 3, "{}", messages(&errs));
    assert_eq!(
        c.asked(),
        [
            "o/tool@v1:sub/dir/action.yml",
            "o/tool@v1:sub/dir/action.yaml",
            "o/tool@v1:action.yml",
            "o/tool@v1:action.yaml"
        ]
    );
}

#[test]
fn remote_action_is_not_looked_up_when_there_is_nothing_to_check_against() {
    let _serial = serial();
    let sha = "a".repeat(40);
    let popular_pinned = format!("uses: actions/checkout@{sha} # v4.2.2");
    for uses in [
        "uses: actions/checkout@v4",
        popular_pinned.as_str(),
        "uses: ./local",
        "uses: docker://alpine:3",
        "uses: o/tool@${{ vars.REF }}",
        "uses: o/${{ vars.NAME }}@v1",
        "uses: o/tool@abcdef1",
        "uses: o/tool/a b@v1",
        "uses: o/tool/../x@v1",
        "uses: o/tool/a%2fb@v1",
        "uses: o/tool",
        "uses: o_x/tool@v1",
    ] {
        let c = Arc::new(Fake::files(&[]));
        lint_remote(&c, &workflow_with(&[uses]));
        assert_eq!(c.total(), 0, "lookups for {uses:?}: {:?}", c.asked());
    }
}

/// Nothing is reported when the metadata cannot be read, whatever the reason, and the other findings stay.
#[test]
fn remote_action_reports_nothing_when_the_metadata_is_unknown() {
    let _serial = serial();
    let steps = [
        "uses: o/tool@v1\n        with:\n          typo: z",
        "uses: actions/checkout@v4\n        with:\n          typo: z",
    ];
    let rate_limit = GhError::rate_limit(
        jactionlint_github::error::RateLimitError { reset: None, authenticated: true, token_hint: String::new() },
        "API rate limit exceeded",
    );
    for (name, c) in [
        ("not found", Fake::files(&[])),
        ("rate limit", Fake::failing_files(rate_limit)),
        ("server error", Fake::failing_files(GhError::status(502, ""))),
        ("forbidden", Fake::failing_files(GhError::status(403, ""))),
        ("invalid", Fake::files(&[("o/tool@v1:action.yml", "inputs: [a, b]\n")])),
        ("not even yaml", Fake::files(&[("o/tool@v1:action.yml", "a: [\n")])),
    ] {
        let c = Arc::new(c);
        let (errs, l) = lint_remote(&c, &workflow_with(&steps));
        // The popular action is still checked against the data set, the other one is not checked
        assert!(!messages(&errs).contains("o/tool"), "{name}: nothing is known about o/tool: {}", messages(&errs));
        assert_eq!(errs.len(), 1, "{name}: want the finding about the popular action: {}", messages(&errs));
        assert!(l.online_skipped() > 0, "{name}: a lookup which cannot be used is skipped");
    }
}

#[test]
fn remote_action_honors_the_allow_and_deny_lists() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("corp/tool@v1:action.yml", REMOTE_COMPOSITE)]));
    let opts = OnlineOptions { deny: Some(vec!["corp/*".to_string()]), ..Default::default() };
    let l = online_linter(c.clone(), Some(remote_metadata_config()), opts, Output::discard());
    let dir = fresh("lint");
    let proj = Arc::new(Project::with_config(&dir.root.to_string_lossy(), None));
    let errs = l.lint("test.yaml", workflow_with(&["uses: corp/tool@v1"]).as_bytes(), Some(proj)).unwrap();
    assert!(errs.is_empty(), "{}", messages(&errs));
    assert_eq!((c.total(), l.online_skipped()), (0, 0), "an excluded repository is not asked and is not a failure");
    let cov = l.online_coverage().unwrap();
    assert_eq!((cov.excluded_repositories, cov.status.as_str()), (1, "complete"), "{cov:?}");
}

/// A client which cannot read files makes the lookup unavailable, which is neither a finding nor a skipped lookup.
#[test]
fn remote_action_needs_a_client_which_reads_files() {
    let _serial = serial();
    let c = Arc::new(Fake { inner: Some(online_fixture_client()), ..Fake::new() });
    let (errs, l) = lint_remote(&c, &workflow_with(&["uses: o/tool@v1\n        with:\n          typo: z"]));
    assert!(errs.is_empty() && l.online_skipped() == 0 && c.total() == 0, "{} {}", messages(&errs), c.total());
    let (errs, l) = lint_remote(&c, &jobs_with(&["  a:\n    uses: o/w/.github/workflows/ci.yml@v1\n"]));
    assert!(errs.is_empty() && l.online_skipped() == 0 && c.total() == 0, "{} {}", messages(&errs), c.total());
}

/// A repository whose files fail to be read is asked once however many refs the workflow uses, so that the failures
/// of one repository do not add up to what the session takes for an outage of the API.
#[test]
fn remote_action_failure_of_a_repository_is_not_repeated() {
    let _serial = serial();
    let c = Arc::new(Fake::failing_files(GhError::status(500, "")));
    let (_, l) = lint_remote(
        &c,
        &workflow_with(&[
            "uses: o/tool@v1",
            "uses: o/tool@v2",
            "uses: o/tool@v3",
            "uses: o/tool/sub@v1",
            "uses: p/other@v1",
        ]),
    );
    assert_eq!(c.total(), 2, "one failed lookup per repository: {:?}", c.asked());
    assert_eq!(l.online_skipped(), 5, "every action which could not be checked counts");
}

#[test]
fn remote_action_outputs_are_typed_only_when_they_are_known() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[
        ("o/composite@v1:action.yml", REMOTE_COMPOSITE),
        (
            "o/bare@v1:action.yml",
            "name: b\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n",
        ),
        (
            "o/node@v1:action.yml",
            "name: n\ndescription: d\noutputs:\n  a:\n    description: a\nruns:\n  using: node20\n  main: i.js\n",
        ),
        ("o/dynamic@v1:action.yml", "name: n\ndescription: d\nruns:\n  using: node20\n  main: i.js\n"),
        ("o/docker@v1:action.yml", "name: n\ndescription: d\nruns:\n  using: docker\n  image: Dockerfile\n"),
    ]));
    let src = workflow_with(&[
        "id: composite\n        uses: o/composite@v1\n        with:\n          name: x",
        "id: bare\n        uses: o/bare@v1",
        "id: node\n        uses: o/node@v1",
        "id: dynamic\n        uses: o/dynamic@v1",
        "id: docker\n        uses: o/docker@v1",
        "id: script\n        uses: actions/github-script@v7\n        with:\n          script: ''",
        "run: echo ${{ steps.composite.outputs.result }} ${{ steps.composite.outputs.other }}",
        "run: echo ${{ steps.bare.outputs.x }}",
        "run: echo ${{ steps.node.outputs.a }} ${{ steps.node.outputs.b }}",
        "run: echo ${{ steps.dynamic.outputs.x }}",
        "run: echo ${{ steps.docker.outputs.x }}",
        "run: echo ${{ steps.script.outputs.x }}",
    ]);
    let (errs, _) = lint_remote(&c, &src);
    // A composite action has only the outputs it declares. A JavaScript or Docker action may set any, declared or not.
    let got: Vec<String> = errs.iter().map(|e| format!("{}:{}", e.line, e.kind)).collect();
    assert_eq!(got, ["22:expression", "23:expression"], "{}", messages(&errs));
    for e in &errs {
        assert!(e.message.contains("not defined"), "{}", e.message);
    }
}

/// Every rule which needs the metadata shares one lookup, and the same commit in another case is the same lookup.
#[test]
fn remote_action_lookup_is_shared_by_the_rules() {
    let _serial = serial();
    let sha = "ab".repeat(20);
    let c = Arc::new(Fake::files(&[(&format!("o/tool@{sha}:action.yml"), REMOTE_COMPOSITE)]));
    let src = workflow_with(&[
        &format!("id: a\n        uses: o/tool@{sha}\n        with:\n          name: x"),
        &format!("id: b\n        uses: O/Tool@{}\n        with:\n          name: x", sha.to_uppercase()),
        "run: echo ${{ steps.a.outputs.result }} ${{ steps.b.outputs.result }}",
    ]);
    let (errs, _) = lint_remote(&c, &src);
    assert!(errs.is_empty(), "{}", messages(&errs));
    assert_eq!(c.total(), 1, "one lookup for the rules and both spellings: {:?}", c.asked());
}

#[test]
fn session_remote_action_is_concurrency_safe() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("o/tool@v1:action.yml", REMOTE_COMPOSITE)]));
    let s = Arc::new(OnlineSession::new(c.clone(), SessionOptions::default()));
    std::thread::scope(|sc| {
        for _ in 0..20 {
            sc.spawn(|| {
                let m = remote_action(&s, "o", "tool", "", "v1").unwrap().unwrap();
                assert!(m.input("name").is_some());
            });
        }
    });
    assert_eq!(c.total(), 1);
    assert!(remote_action(&s, "o", "missing", "", "v1").unwrap().is_none(), "no metadata is not an error");
    assert_eq!(s.skipped_lookups(), 1, "but it is a lookup that could not be used");
}

/// In the cache mode a ref which is not in the cache says nothing about the other refs of the repository.
#[test]
fn remote_action_not_cached_does_not_skip_the_other_refs() {
    let _serial = serial();
    let mut f = Fake::files(&[("o/tool@v2:action.yml", REMOTE_COMPOSITE)]);
    f.err_for.insert("o/tool@v1:action.yml".into(), GhError::with("o/tool", Sentinel::NotCached));
    let s = OnlineSession::new(Arc::new(f), SessionOptions::default());
    let e = remote_action(&s, "o", "tool", "", "v1").unwrap_err();
    assert!(e.is(Sentinel::NotCached), "{e}");
    assert!(remote_action(&s, "o", "tool", "", "v2").unwrap().is_some(), "v2 is cached and must be read");
}

/// The files of a repository which fails are asked for once, also when many refs are looked up at the same time, so
/// that the failures of one repository do not add up to an outage of the API.
#[test]
fn remote_action_failure_of_a_repository_is_known_to_concurrent_lookups() {
    let _serial = serial();
    let mut f = Fake::failing_files(GhError::status(500, ""));
    f.err = None;
    for i in 0..16 {
        f.err_for.insert(format!("o/tool@v{i}:action.yml"), GhError::status(500, ""));
    }
    f.files.insert("p/other@v1:action.yml".into(), REMOTE_COMPOSITE.into());
    let c = Arc::new(f);
    let s = OnlineSession::new(c.clone(), SessionOptions::default());
    std::thread::scope(|sc| {
        for i in 0..16 {
            let s = &s;
            sc.spawn(move || assert!(remote_action(s, "o", "tool", "", &format!("v{i}")).is_err()));
        }
    });
    assert_eq!(c.total(), 1, "lookups for a repository which fails: {:?}", c.asked());
    assert_eq!(s.skipped_lookups(), 16, "every action which could not be checked counts");
    // One repository must not look like an outage: another one is still asked
    assert!(remote_action(&s, "p", "other", "", "v1").unwrap().is_some());
}

/// An action of the data set is not read from GitHub, however it is pinned: the version comment of a commit names the
/// entry of the data set, as the action rule reads it. The outputs of the step must not ask either.
#[test]
fn popular_action_pinned_to_a_commit_is_not_read() {
    let _serial = serial();
    let sha = "a".repeat(40);
    for (uses, want) in [
        ("actions/checkout@v4".to_string(), 0),
        ("actions/checkout@v4.2.2".to_string(), 0),
        (format!("actions/checkout@{sha} # v4.2.2"), 0),
        (format!("actions/checkout@{sha} # v4"), 0),
        (format!("actions/checkout@{sha}"), 2),
    ] {
        let c = Arc::new(Fake::files(&[]));
        lint_remote(
            &c,
            &workflow_with(&[&format!("id: co\n        uses: {uses}"), "run: echo ${{ steps.co.outputs.ref }}"]),
        );
        assert_eq!(c.total(), want, "{uses}: {:?}", c.asked());
    }
}

// online_remote_action_command_test.go, without the command line and the HTTP cache

/// `onlyMetadataConfig`.
const ONLY_METADATA_CONFIG: &str = "rules:\n  archived-uses: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  stale-action-refs: off\n  impostor-commit: off\n  ref-version-mismatch: off\n  repojacking: off\n";

const REMOTE_TEST_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn command_remote_action_is_checked() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[
        ("corp/tool@v1:action.yml", REMOTE_COMPOSITE),
        (&format!("corp/tool@{REMOTE_TEST_SHA}:action.yml"), REMOTE_COMPOSITE),
    ]));
    let wf = workflow_with(&[
        "uses: corp/tool@v1\n        with:\n          typo: x",
        "uses: corp/tool@v1\n        with:\n          name: x",
        &format!("uses: corp/tool@{REMOTE_TEST_SHA} # v1.0.0\n        with:\n          name: x\n          typo: y"),
    ]);
    let repo = online_project("cmd-action", &wf, ONLY_METADATA_CONFIG);
    let (errs, l) = run(&repo, &c, true);
    let out = messages(&errs);
    for want in [
        "[missing-action-input]",
        "[unknown-action-input]",
        "input \"typo\" is not defined in action \"corp/tool@v1\"",
        &format!("\"corp/tool@{REMOTE_TEST_SHA}\""),
    ] {
        assert!(out.contains(want), "{want:?} is missing in\n{out}");
    }
    assert_eq!(out.matches("[unknown-action-input]").count(), 2, "one finding for each use:\n{out}");
    // One request for the tag and one for the commit: the same file is not asked for twice
    assert_eq!(c.asked().iter().filter(|p| p.ends_with(":action.yml")).count(), 2, "{:?}", c.asked());
    assert_eq!(l.online_skipped(), 0);

    // Without --online nothing is asked
    let c = Arc::new(Fake::files(&[("corp/tool@v1:action.yml", REMOTE_COMPOSITE)]));
    let (errs, _) = run(&repo, &c, false);
    assert!(c.total() == 0 && !messages(&errs).contains("typo"), "{}", messages(&errs));
}

/// An action which cannot be read is not an error of the run: one warning, no finding, an incomplete coverage which
/// strict turns into a failure, and a deny list which leaves it alone.
#[test]
fn command_remote_action_which_cannot_be_read_is_skipped() {
    let _serial = serial();
    let wf = workflow_with(&["uses: corp/tool@v1\n        with:\n          typo: x", "run: echo hi"]);
    for (name, f) in [
        ("not found", Fake::files(&[])),
        (
            "forbidden",
            Fake {
                err_for: HashMap::from([("corp/tool@v1:action.yml".into(), GhError::status(403, ""))]),
                ..Fake::files(&[])
            },
        ),
        ("invalid", Fake::files(&[("corp/tool@v1:action.yml", "inputs: [a]\n")])),
    ] {
        let c = Arc::new(f);
        let repo = online_project("cmd-skip", &wf, ONLY_METADATA_CONFIG);
        let (log, buf) = Output::buffer();
        let lopts = LinterOptions {
            online: true,
            github_client: Some(c.clone()),
            working_dir: repo.root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let l = Linter::new(Output::discard(), log, lopts).unwrap();
        let errs = l.lint_files(&[repo.path(".github/workflows/ci.yaml")], None).unwrap();
        let stderr = buf.text();
        assert!(errs.is_empty(), "{name}: {}", messages(&errs));
        assert!(stderr.matches("warning:").count() == 1 && stderr.contains("corp/tool"), "{name}: {stderr}");
        let cov = l.online_coverage().unwrap();
        assert_eq!((cov.status.as_str(), cov.skipped_lookups), ("incomplete", 1), "{name}: {cov:?}");
        assert!(!l.online_failed(), "{name}");

        let strict = OnlineOptions { mode_raw: "strict".to_string(), mode_set: true, ..Default::default() };
        let (_, l) = run_in(&repo, ".github/workflows/ci.yaml", &c, true, strict.clone());
        assert!(l.online_failed(), "{name}: strict must fail on a skipped lookup");

        let before = c.total();
        let deny = OnlineOptions { deny: Some(vec!["corp/*".into()]), ..strict };
        let (_, l) = run_in(&repo, ".github/workflows/ci.yaml", &c, true, deny);
        assert!(
            !l.online_failed() && c.total() == before,
            "{name}: a denied repository is not asked and is not a failure"
        );
    }
}

#[test]
fn command_remote_reusable_workflow_is_checked() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[
        ("corp/w@v1:.github/workflows/ci.yml", REMOTE_CALLEE),
        (&format!("corp/w@{REMOTE_TEST_SHA}:.github/workflows/ci.yml"), REMOTE_CALLEE),
    ]));
    let wf = jobs_with(&[
        "  a:\n    uses: corp/w/.github/workflows/ci.yml@v1\n    with:\n      nmae: x\n",
        &format!(
            "  b:\n    uses: corp/w/.github/workflows/ci.yml@{REMOTE_TEST_SHA}\n    with:\n      name: x\n    secrets: inherit\n"
        ),
        "  c:\n    needs: b\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ needs.b.outputs.reslt }}\n",
    ]);
    let repo = online_project("cmd-workflow", &wf, ONLY_METADATA_CONFIG);
    let (errs, _) = run(&repo, &c, true);
    let out = messages(&errs);
    for want in
        ["[missing-workflow-input]", "[missing-workflow-secret]", "[unknown-workflow-input]", "[undefined-property]"]
    {
        assert!(out.contains(want), "{want:?} is missing in\n{out}");
    }
    assert_eq!(c.total(), 2, "one request for each ref: {:?}", c.asked());
    let (errs, _) = run(&repo, &c, false);
    assert!(c.total() == 2 && !messages(&errs).contains("workflow-input"), "{}", messages(&errs));
}

// online_remote_workflow_test.go

const REMOTE_CALLEE: &str = "on:
  workflow_call:
    inputs:
      name:
        type: string
        required: true
      count:
        type: number
      flag:
        type: boolean
        default: true
      anything:
    secrets:
      token:
        required: true
      extra: {}
    outputs:
      result:
        value: ${{ jobs.a.outputs.r }}
permissions:
  contents: read
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";

#[test]
fn remote_workflow_call_is_checked_at_the_pinned_ref() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("o/w@v1:.github/workflows/ci.yml", REMOTE_CALLEE)]));
    let src = jobs_with(&[
        "  a:\n    uses: o/w/.github/workflows/ci.yml@v1\n",
        "  b:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      name: x\n      cuont: 1\n    secrets:\n      token: x\n      tokn: x\n",
        "  c:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      name: x\n      count: one\n      flag: ${{ fromJSON('1') }}\n    secrets: inherit\n",
        "  d:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      name: x\n      count: 1\n      flag: false\n      anything: x\n    secrets:\n      token: x\n      extra: y\n",
    ]);
    let (errs, l) = lint_remote(&c, &src);
    assert_eq!(
        line_ids(&errs),
        [
            "4:missing-workflow-input",
            "4:missing-workflow-secret",
            "9:unknown-workflow-input",
            "12:unknown-workflow-secret",
            "17:workflow-input-type"
        ],
        "{}",
        messages(&errs)
    );
    assert_eq!(c.total(), 1, "one workflow at one ref is read once: {:?}", c.asked());
    assert_eq!(l.online_skipped(), 0);
    for e in &errs {
        assert!(e.message.contains("read from GitHub"), "{}", e.message);
    }
}

#[test]
fn remote_workflow_outputs_of_needs_are_typed() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("o/w@v1:.github/workflows/ci.yml", REMOTE_CALLEE)]));
    let src = jobs_with(&[
        "  call:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      name: x\n    secrets: inherit\n",
        "  use:\n    needs: call\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ needs.call.outputs.result }} ${{ needs.call.outputs.RESULT }}\n      - run: echo ${{ needs.call.outputs.other }}\n",
    ]);
    let (errs, _) = lint_remote(&c, &src);
    assert!(
        errs.len() == 1
            && errs[0].message.contains("property \"other\" is not defined in object type {result: string}"),
        "{}",
        messages(&errs)
    );
}

#[test]
fn remote_workflow_is_not_looked_up_when_there_is_nothing_to_check_against() {
    let _serial = serial();
    for uses in [
        "./.github/workflows/ci.yml",
        "$/.github/workflows/ci.yml",
        "o/w/.github/workflows/ci.yml@${{ vars.REF }}",
        "o/w/.github/workflows/${{ vars.F }}.yml@v1",
        "o/w/.github/workflows/ci.yml@abcdef1",
        "o/w/.github/workflows/ci.txt@v1",
        "o/w/sub@v1",
        "o/w/.github/work flows/ci.yml@v1",
        "o/w/.github/../ci.yml@v1",
        "o/w/.github/workflows/ci.yml",
        "-o/w/.github/workflows/ci.yml@v1",
    ] {
        let c = Arc::new(Fake::files(&[]));
        lint_remote(&c, &jobs_with(&[&format!("  a:\n    uses: {uses}\n")]));
        assert_eq!(c.total(), 0, "lookups for {uses:?}: {:?}", c.asked());
    }
}

/// Nothing is reported when the workflow is not known, whatever the reason.
#[test]
fn remote_workflow_reports_nothing_when_it_is_unknown() {
    let _serial = serial();
    let src = jobs_with(&[
        "  a:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      typo: x\n    secrets:\n      typo: x\n",
        "  b:\n    needs: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ needs.a.outputs.anything }}\n",
    ]);
    const P: &str = "o/w@v1:.github/workflows/ci.yml";
    for (name, c) in [
        ("not found", Fake::files(&[])),
        ("server error", Fake::failing_files(GhError::status(502, ""))),
        ("forbidden", Fake::failing_files(GhError::status(403, ""))),
        ("no workflow_call", Fake::files(&[(P, "on: push\njobs: {}\n")])),
        ("not even yaml", Fake::files(&[(P, "on: [\n")])),
        ("inputs not a map", Fake::files(&[(P, "on:\n  workflow_call:\n    inputs: [a]\n")])),
        ("secrets not a map", Fake::files(&[(P, "on:\n  workflow_call:\n    secrets: [a]\n")])),
    ] {
        let (errs, l) = lint_remote(&Arc::new(c), &src);
        assert!(errs.is_empty(), "{name}: {}", messages(&errs));
        assert!(l.online_skipped() > 0, "{name}: a lookup which cannot be used is skipped");
    }
}

#[test]
fn remote_workflow_honors_the_allow_and_deny_lists() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[("corp/w@v1:.github/workflows/ci.yml", REMOTE_CALLEE)]));
    let opts = OnlineOptions { deny: Some(vec!["corp/*".to_string()]), ..Default::default() };
    let l = online_linter(c.clone(), Some(remote_metadata_config()), opts, Output::discard());
    let dir = fresh("lint");
    let proj = Arc::new(Project::with_config(&dir.root.to_string_lossy(), None));
    let src = jobs_with(&["  a:\n    uses: corp/w/.github/workflows/ci.yml@v1\n"]);
    let errs = l.lint("test.yaml", src.as_bytes(), Some(proj)).unwrap();
    assert!(errs.is_empty(), "{}", messages(&errs));
    assert_eq!((c.total(), l.online_skipped()), (0, 0));
}

/// The same workflow at two refs are two files: a commit can add an input which the tag lacks.
#[test]
fn remote_workflow_is_read_per_ref() {
    let _serial = serial();
    let c = Arc::new(Fake::files(&[
        ("o/w@v1:.github/workflows/ci.yml", "on:\n  workflow_call:\n    inputs:\n      a: {}\n"),
        ("o/w@v2:.github/workflows/ci.yml", "on:\n  workflow_call:\n    inputs:\n      b:\n        required: true\n"),
    ]));
    let (errs, _) = lint_remote(
        &c,
        &jobs_with(&[
            "  one:\n    uses: o/w/.github/workflows/ci.yml@v1\n    with:\n      a: x\n",
            "  two:\n    uses: o/w/.github/workflows/ci.yml@v2\n    with:\n      a: x\n",
        ]),
    );
    let got = line_ids(&errs);
    assert!(
        got.len() == 2 && got[0].ends_with("missing-workflow-input") && got[1].ends_with("unknown-workflow-input"),
        "{}",
        messages(&errs)
    );
    assert_eq!(c.total(), 2, "{:?}", c.asked());
}

// online_immutable_test.go

/// `immutableConfig`: the other online rules are off, so that the requests are the ones for the releases.
const IMMUTABLE_CONFIG: &str = "rules:\n  impostor-commit: off\n  known-vulnerable-actions: off\n  ref-confusion: off\n  stale-action-refs: off\n  archived-uses: off\n  ref-version-mismatch: off\n  repojacking: off\n  unpinned-uses:\n    level: error\n    policies:\n      o/*: immutable-release\n";

/// The `uses:` values of the unpinned-uses findings.
fn unpinned(errs: &[Error]) -> Vec<String> {
    errs.iter()
        .filter(|e| e.id == "unpinned-uses")
        .filter_map(|e| e.message.split('"').nth(1).map(str::to_string))
        .collect()
}

#[test]
fn immutable_release_requests() {
    let _serial = serial();
    let f = Arc::new(Fake {
        releases: HashMap::from([
            ("o/r/v1.2.3".into(), Ok(true)),
            ("o/r/v1.2.2".into(), Ok(false)),
            // v2.0.0 is an immutable release, but a branch has the name too
            ("o/r/v2.0.0".into(), Ok(true)),
            // A release which the API refuses to show
            ("o/r/v3.0.0".into(), Err(forbidden())),
        ]),
        branches: vec!["o/r/v2.0.0".into()],
        ..Fake::api()
    });
    let sha = "b".repeat(40);
    let commit = format!("uses: o/r@{sha}");
    let steps = [
        "uses: o/r@v1.2.3", // accepted
        "uses: o/r@v1.2.2", // the release is not immutable
        "uses: o/r@v1",     // no release: a moving tag
        "uses: o/r@v2.0.0", // a branch has the name
        "uses: o/r@v3.0.0", // the lookup fails
        &commit,
        "uses: other/r@v1.2.3", // the policy is hash-pin, no lookup
        "uses: o/r@v1.2.3",     // the same again: no new request
    ];
    let repo = online_project("immutable", &workflow_with(&steps), IMMUTABLE_CONFIG);
    let (errs, _) = run(&repo, &f, true);
    assert_eq!(
        unpinned(&errs),
        ["o/r@v1.2.2", "o/r@v1", "o/r@v2.0.0", "o/r@v3.0.0", "other/r@v1.2.3"],
        "{}",
        messages(&errs)
    );
    // One request for each tag which the policy leaves open, one for the branch of the immutable ones
    for (path, n) in [
        ("/repos/o/r/releases/tags/v1.2.3", 1),
        ("/repos/o/r/releases/tags/v1.2.2", 1),
        ("/repos/o/r/releases/tags/v1", 1),
        ("/repos/o/r/releases/tags/v2.0.0", 1),
        ("/repos/o/r/releases/tags/v3.0.0", 1),
        ("/repos/o/r/git/ref/heads/v1.2.3", 1),
        ("/repos/o/r/git/ref/heads/v2.0.0", 1),
        ("/repos/other/r/releases/tags/v1.2.3", 0),
    ] {
        assert_eq!(f.count(path), n, "requests for {path}: {:?}", f.asked());
    }
    // A commit is never looked up
    assert!(!f.asked().iter().any(|p| p.contains(&sha)), "{:?}", f.asked());
}

/// Without --online the policy is hash-pin, and nothing is asked.
#[test]
fn immutable_release_policy_offline_is_hash_pin() {
    let _serial = serial();
    let f = Arc::new(Fake { releases: HashMap::from([("o/r/v1.2.3".into(), Ok(true))]), ..Fake::api() });
    let repo = online_project("immutable-offline", &workflow_with(&["uses: o/r@v1.2.3"]), IMMUTABLE_CONFIG);
    let (errs, _) = run(&repo, &f, false);
    let out = messages(&errs);
    assert!(out.contains("[unpinned-uses]") && out.contains("immutable release") && f.total() == 0, "{out}");
}

/// A failed lookup keeps the finding and is counted as skipped.
#[test]
fn immutable_release_failed_lookup_is_skipped() {
    let _serial = serial();
    let f = Arc::new(Fake { releases: HashMap::from([("o/r/v1.2.3".into(), Err(forbidden()))]), ..Fake::api() });
    let repo = online_project("immutable-failed", &workflow_with(&["uses: o/r@v1.2.3"]), IMMUTABLE_CONFIG);
    let (errs, l) = run(&repo, &f, true);
    assert_eq!(unpinned(&errs), ["o/r@v1.2.3"], "a lookup which failed must not hide the finding");
    let cov = l.online_coverage().unwrap();
    assert_eq!(cov.skipped_by.get("forbidden"), Some(&1), "{cov:?}");
}

/// Other policies and other values are not affected.
#[test]
fn immutable_release_only_for_its_policy() {
    let _serial = serial();
    let f = Arc::new(Fake::api());
    let cfg = "rules:\n  unpinned-uses:\n    level: error\n    policies:\n      o/*: ref-pin\n";
    let repo = online_project("immutable-policy", &workflow_with(&["uses: o/r@v1.2.3", "uses: x/y@v1"]), cfg);
    let (errs, _) = run(&repo, &f, true);
    assert_eq!(unpinned(&errs), ["x/y@v1"], "{}", messages(&errs));
    assert_eq!(f.count("/repos/o/r/releases/tags/v1.2.3"), 0);
}

/// A client which cannot look up releases keeps the finding, and counts nothing.
#[test]
fn immutable_release_without_lookup() {
    let _serial = serial();
    let f = Arc::new(Fake { err: Some(GhError::with("x", Sentinel::NotFound)), ..Fake::new() });
    let (errs, l) = lint_online(&f, parse(IMMUTABLE_CONFIG), &workflow_with(&["uses: o/r@v1.2.3"]));
    assert!(has_id(&errs, "unpinned-uses"), "{:?}", line_ids(&errs));
    assert!(l.online_skipped() <= 1, "{} skipped lookups", l.online_skipped());
}

/// A quote written twice in a single-quoted value is part of the tag: `'o/r@v1.2.3''x'` asks for the tag v1.2.3'x,
/// which the immutable release v1.2.3 does not cover. v2 read the tag up to the first quote and accepted it.
#[test]
fn immutable_release_of_a_tag_with_a_quote() {
    let _serial = serial();
    let f = Arc::new(Fake { releases: HashMap::from([("o/r/v1.2.3".into(), Ok(true))]), ..Fake::api() });
    let repo = online_project("immutable-quote", &workflow_with(&["uses: 'o/r@v1.2.3''x'"]), IMMUTABLE_CONFIG);
    let (errs, _) = run(&repo, &f, true);
    assert_eq!(unpinned(&errs), ["o/r@v1.2.3'x"], "{}", messages(&errs));
    assert_eq!(f.count("/repos/o/r/releases/tags/v1.2.3"), 0, "{:?}", f.asked());
}
