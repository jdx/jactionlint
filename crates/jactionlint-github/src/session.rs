//! The session of the online checks (`onlineSession` of github_session.go, with the lookups of github_owner.go,
//! github_release.go, github_release_date.go, github_environment.go, github_runs.go, registry_image.go, the files
//! of online_remote_action.go and `commitOrigin` of rule_impostor_commit.go).
//!
//! It wraps a [`GitHubClient`] for one run of the linter and
//!
//! - remembers every answer, so the same repository, tag or commit is asked for once however many steps and files
//!   mention it,
//! - skips a lookup which failed and remembers the failure for the run, warns once per kind of failure and counts
//!   the skipped lookups,
//! - stops asking when asking again cannot work: the rate limit is reached (until it resets), the token was
//!   rejected, the API failed several lookups in a row, or the run was interrupted,
//! - does not look up the repositories outside its allow list or on its deny list.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use jactionlint_core::gofmt::go_quote;

use crate::client::{
    Capability, CompareStatus, Ctx, GitHubAdvisory, GitHubBranchList, GitHubClient, GitHubOwner, GitHubRelease,
    GitHubReleaseDate, GitHubRepo, GitHubRunJobs, GitHubTagList, GitHubWorkflowRun, RefNamespace,
};
use crate::error::{GhError, GhResult, NetFailure, Sentinel};
use crate::memo::Memo;
use crate::names::{valid_git_ref_name, valid_git_sha, valid_github_owner};

/// `maxConsecutiveGitHubFailures`: failed requests in a row which make the session skip the rest of the run.
pub const MAX_CONSECUTIVE_GITHUB_FAILURES: u32 = 3;

/// `maxConsecutiveRegistryFailures`.
pub const MAX_CONSECUTIVE_REGISTRY_FAILURES: u32 = 3;

/// `DefaultImpostorMaxBranches`: how many branches impostor-commit compares a pinned commit with.
pub const DEFAULT_IMPOSTOR_MAX_BRANCHES: usize = 1000;

/// `maxImpostorRESTBranches`: how many branches are compared one request at a time without a batch scan.
pub const MAX_IMPOSTOR_REST_BRANCHES: usize = 100;

/// `maxWorkflowRuns`: how many runs of a workflow are read.
pub const MAX_WORKFLOW_RUNS: usize = 100;

/// `failureKind`: how a lookup failed. The session warns once for each kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FailureKind {
    RateLimit,
    Unauthorized,
    Forbidden,
    NotFound,
    Server,
    Timeout,
    Network,
    NotCached,
    Other,
}

impl FailureKind {
    /// The name of the kind in `skippedBy` of the coverage.
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::RateLimit => "rate limit",
            FailureKind::Unauthorized => "unauthorized",
            FailureKind::Forbidden => "forbidden",
            FailureKind::NotFound => "not found",
            FailureKind::Server => "server error",
            FailureKind::Timeout => "timeout",
            FailureKind::Network => "network",
            FailureKind::NotCached => "not cached",
            FailureKind::Other => "other",
        }
    }
}

/// `classifyFailure`: the kind of failure of an error of a client.
pub fn classify_failure(err: &GhError) -> FailureKind {
    if err.is(Sentinel::RateLimited) {
        return FailureKind::RateLimit;
    }
    if err.is(Sentinel::NotCached) {
        return FailureKind::NotCached;
    }
    if err.is(Sentinel::NotFound) {
        return FailureKind::NotFound;
    }
    if let Some(status) = err.status_code() {
        return match status {
            401 => FailureKind::Unauthorized,
            403 => FailureKind::Forbidden,
            404 => FailureKind::NotFound,
            s if s >= 500 => FailureKind::Server,
            _ => FailureKind::Other,
        };
    }
    if err.is(Sentinel::DeadlineExceeded) {
        return FailureKind::Timeout;
    }
    match err.net_failure() {
        Some(NetFailure::Timeout) => FailureKind::Timeout,
        // Only a host that does not resolve or a refused connection will not work for the next lookup either
        Some(NetFailure::Dns) | Some(NetFailure::Refused) => FailureKind::Network,
        Some(NetFailure::Other) => FailureKind::Other,
        None => FailureKind::Other,
    }
}

/// `classifyRegistryFailure`: [`classify_failure`] for a registry, which knows the status of a registry.
pub fn classify_registry_failure(err: &GhError) -> FailureKind {
    if err.is(Sentinel::RegistryRateLimited) {
        return FailureKind::RateLimit;
    }
    if err.is(Sentinel::ImageNotFound) {
        return FailureKind::NotFound;
    }
    if let Some(status) = err.registry_status() {
        return match status {
            401 => FailureKind::Unauthorized,
            403 => FailureKind::Forbidden,
            404 => FailureKind::NotFound,
            s if s >= 500 => FailureKind::Server,
            _ => FailureKind::Other,
        };
    }
    classify_failure(err)
}

fn or_something(what: &str) -> &str {
    if what.is_empty() { "a repository" } else { what }
}

/// `failureMessage`: the one warning for the first failure of a kind.
pub fn failure_message(kind: FailureKind, what: &str, err: &GhError) -> String {
    let mut whr = String::new();
    let mut lookup = err.to_string();
    if !what.is_empty() {
        whr = format!(" for {what}");
        lookup = format!("could not look up {what}: {err}");
    }
    const TAIL: &str = " --verbose lists every skipped lookup.";
    let host = err.host();
    let m = match kind {
        FailureKind::RateLimit if !host.is_empty() => format!(
            "online: {err}. the lookups on {host} are skipped until then and the others go on, so some findings may be missing."
        ),
        FailureKind::RateLimit => format!(
            "online: {err}. the lookups which need GitHub are skipped until then, so some findings may be missing."
        ),
        FailureKind::Unauthorized if !host.is_empty() => format!(
            "online: {host} rejected the token ({err}). the remaining lookups on it are skipped and the others go on; fix the token or run without one for public repositories."
        ),
        FailureKind::Unauthorized => format!(
            "online: GitHub rejected the token ({err}). the remaining lookups are skipped; fix the token or run without one for public repositories."
        ),
        FailureKind::Forbidden => format!(
            "online: {lookup}. the lookup was skipped. a token with access to the repository, or listing it under online-options.deny, avoids this."
        ),
        FailureKind::NotFound => format!(
            "online: {} was not found on GitHub or is not visible to the token, so the checks which need it were skipped. list private actions under online-options.deny to silence this.",
            or_something(what)
        ),
        FailureKind::Server => format!("online: {lookup}. the lookup was skipped."),
        FailureKind::Timeout => {
            format!("online: the GitHub API did not answer in time{whr} ({err}). the lookup was skipped.")
        }
        FailureKind::Network => {
            format!("online: {err}. the lookup was skipped; --online=cache works from the cache without the network.")
        }
        FailureKind::NotCached => format!(
            "online: {} has no cached answer and --online=cache does not use the network. run once with --online to fill the cache.",
            or_something(what)
        ),
        FailureKind::Other => format!("online: {lookup}. the lookup was skipped."),
    };
    m + TAIL
}

/// `repoKey`: a repository, in lower case.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoKey {
    pub owner: String,
    pub repo: String,
}

impl RepoKey {
    pub fn new(owner: &str, repo: &str) -> RepoKey {
        RepoKey { owner: owner.to_lowercase(), repo: repo.to_lowercase() }
    }
}

/// `tagIndex`: the tags of a repository indexed both ways.
#[derive(Clone, Debug, Default)]
pub struct TagIndex {
    /// The commit (lower case) of each tag.
    pub by_name: HashMap<String, String>,
    /// The tags of each commit (lower case), sorted by name.
    pub by_sha: HashMap<String, Vec<String>>,
    /// The repository has more tags than were read.
    pub truncated: bool,
}

impl TagIndex {
    /// `newTagIndex`.
    pub fn new(l: &GitHubTagList) -> TagIndex {
        let mut idx = TagIndex { truncated: l.truncated, ..Default::default() };
        for t in &l.tags {
            let sha = t.sha.to_lowercase();
            idx.by_name.insert(t.name.clone(), sha.clone());
            idx.by_sha.entry(sha).or_default().push(t.name.clone());
        }
        for names in idx.by_sha.values_mut() {
            names.sort();
        }
        idx
    }

    /// The tags of the commit, sorted by name.
    pub fn tags_of(&self, sha: &str) -> &[String] {
        self.by_sha.get(sha).map_or(&[], |v| v.as_slice())
    }
}

/// `environmentGate`: what is known about the protection of an environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EnvironmentGate {
    /// The lookup did not work: the environment is trusted as before.
    #[default]
    Unknown,
    /// The environment has required reviewers.
    Reviewers,
    /// The environment exists and has no required reviewers.
    None,
    /// The environment does not exist in a public repository.
    Missing,
}

/// `commitOrigin`: whether a commit is part of the repository's own branches or tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CommitOrigin {
    /// No verdict: the commit is unknown, or too much would be needed to know.
    #[default]
    Unknown,
    Own,
    Impostor,
}

/// `remoteFile`: a file of a repository at a ref. `found` is false when GitHub has no such file.
#[derive(Clone, Debug, Default)]
pub struct RemoteFile {
    pub content: Arc<Vec<u8>>,
    pub found: bool,
}

/// `registryImage`: an image on a registry which can be asked.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RegistryImage {
    /// "docker.io" or "ghcr.io".
    pub registry: String,
    /// "library/ubuntu", "owner/image".
    pub repository: String,
}

impl RegistryImage {
    /// `slug`: "owner/image", the first two parts of the path, for the allow and deny lists.
    pub fn slug(&self) -> String {
        let parts: Vec<&str> = self.repository.splitn(3, '/').collect();
        if parts.len() < 2 { self.repository.clone() } else { format!("{}/{}", parts[0], parts[1]) }
    }
}

/// `parseRegistryImage`: the registry and the repository of the image of a `uses: docker://` or `image:` value
/// without the tag and the digest, or why the image cannot be asked.
pub fn parse_registry_image(image: &str) -> Result<RegistryImage, String> {
    use std::sync::LazyLock;
    static REPO_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*$")
            .unwrap()
    });
    let (mut host, mut rest) = match image.split_once('/') {
        Some((h, r)) => (h, r.to_string()),
        None => ("", image.to_string()),
    };
    // The first part is a registry when it has a dot or a port, or is localhost. Otherwise the image is on Docker Hub
    if !image.contains('/') || !(host.contains(['.', ':']) || host == "localhost") {
        host = REGISTRY_DOCKER_HUB;
        rest = image.to_string();
    }
    let registry = match host.to_lowercase().as_str() {
        "docker.io" | "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" => {
            if !rest.contains('/') {
                rest = format!("library/{rest}"); // An official image
            }
            REGISTRY_DOCKER_HUB
        }
        "ghcr.io" => REGISTRY_GHCR,
        _ => {
            return Err(format!(
                "the registry {host} is not supported: only Docker Hub and ghcr.io are asked for a digest"
            ));
        }
    };
    if !REPO_RE.is_match(&rest) || rest.len() > 255 {
        return Err(format!("{} is not a name of an image which can be asked for a digest", go_quote(image)));
    }
    Ok(RegistryImage { registry: registry.to_string(), repository: rest })
}

/// `registryDockerHub`.
pub const REGISTRY_DOCKER_HUB: &str = "docker.io";
/// `registryGHCR`.
pub const REGISTRY_GHCR: &str = "ghcr.io";

/// `imageTagRe`: a valid tag of an image.
pub fn valid_image_tag(tag: &str) -> bool {
    let b = tag.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// `ImageDigestClient` of a session which is not its GitHub client (the registry client of the built-in client).
pub trait ImageDigestClient: Send + Sync {
    fn image_digest(&self, ctx: &Ctx, registry: &str, repository: &str, tag: &str) -> GhResult<String>;
}

/// A callback which receives a line of text: a warning, or a line of the verbose log.
pub type Notify = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct State {
    stop_err: Option<GhError>,
    blocked: Option<GhError>,
    block_until: Option<SystemTime>,
    transient: u32,
    skipped: usize,
    advisory_list_noted: bool,
    skipped_by: BTreeMap<FailureKind, usize>,
    excluded: HashSet<String>,
    seen: HashSet<String>,
    file_failures: HashMap<RepoKey, GhError>,
    file_locks: HashMap<RepoKey, Arc<Mutex<()>>>,
    registry_down: HashMap<String, GhError>,
    registry_failures: HashMap<String, u32>,
}

type RunsMemo = Memo<(RepoKey, String, usize), GhResult<Arc<Vec<GitHubWorkflowRun>>>>;

/// `onlineSession`. It is safe for concurrent use.
pub struct OnlineSession {
    client: Arc<dyn GitHubClient>,
    ctx: Ctx,
    warn: Option<Notify>,
    /// One line for every skipped lookup (--verbose).
    detail: Option<Notify>,
    allow: Vec<String>,
    deny: Vec<String>,
    /// The registry client of the built-in client; `None` when the GitHub client answers the digests itself.
    images: Option<Arc<dyn ImageDigestClient>>,
    /// The cache mode: the registries are not asked.
    offline: bool,
    st: Mutex<State>,

    repos: Memo<RepoKey, GhResult<Arc<GitHubRepo>>>,
    tags: Memo<RepoKey, GhResult<Arc<TagIndex>>>,
    refs: Memo<(RepoKey, RefNamespace, String), GhResult<(String, bool)>>,
    branches: Memo<RepoKey, GhResult<Arc<GitHubBranchList>>>,
    compares: Memo<(RepoKey, String, String), GhResult<CompareStatus>>,
    advisories: Memo<String, GhResult<Arc<Vec<GitHubAdvisory>>>>,
    advisory_list: Memo<(), GhResult<Arc<Vec<GitHubAdvisory>>>>,
    origins: Memo<(RepoKey, String, usize), GhResult<CommitOrigin>>,
    image_digests: Memo<(String, String, String), GhResult<String>>,
    files: Memo<(RepoKey, String, String), GhResult<RemoteFile>>,
    owners: Memo<String, GhResult<Arc<GitHubOwner>>>,
    releases: Memo<(RepoKey, String), GhResult<Arc<GitHubRelease>>>,
    release_dates: Memo<(RepoKey, String, String), GhResult<Arc<GitHubReleaseDate>>>,
    environments: Memo<(RepoKey, String), GhResult<EnvironmentGate>>,
    runs: RunsMemo,
    run_jobs: Memo<(RepoKey, i64), GhResult<Arc<GitHubRunJobs>>>,
    exts: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

/// What a session is made of (`newOnlineSession` and the fields the linter sets).
#[derive(Default)]
pub struct SessionOptions {
    pub ctx: Ctx,
    /// Warnings about the run, once each.
    pub warn: Option<Notify>,
    /// The verbose log of the skipped lookups.
    pub detail: Option<Notify>,
    /// `online-options.allow` and `deny`.
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub images: Option<Arc<dyn ImageDigestClient>>,
    pub offline: bool,
}

impl OnlineSession {
    /// `newOnlineSession`.
    pub fn new(client: Arc<dyn GitHubClient>, opts: SessionOptions) -> OnlineSession {
        OnlineSession {
            client,
            ctx: opts.ctx,
            warn: opts.warn,
            detail: opts.detail,
            allow: opts.allow,
            deny: opts.deny,
            images: opts.images,
            offline: opts.offline,
            st: Mutex::new(State::default()),
            repos: Memo::default(),
            tags: Memo::default(),
            refs: Memo::default(),
            branches: Memo::default(),
            compares: Memo::default(),
            advisories: Memo::default(),
            advisory_list: Memo::default(),
            origins: Memo::default(),
            image_digests: Memo::default(),
            files: Memo::default(),
            owners: Memo::default(),
            releases: Memo::default(),
            release_dates: Memo::default(),
            environments: Memo::default(),
            runs: Memo::default(),
            run_jobs: Memo::default(),
            exts: Mutex::new(HashMap::new()),
        }
    }

    /// The client of the session.
    pub fn client(&self) -> &Arc<dyn GitHubClient> {
        &self.client
    }

    /// Whether the session is in the cache mode.
    pub fn offline(&self) -> bool {
        self.offline
    }

    /// A value of the type that lives as long as the session, created on first use: the caches of the callers
    /// (`actions`, `workflows` and `pins` of v2, whose types are in jactionlint-rules).
    pub fn ext<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let mut m = self.exts.lock().unwrap();
        let v = m.entry(TypeId::of::<T>()).or_insert_with(|| Arc::new(T::default()) as Arc<dyn Any + Send + Sync>);
        v.clone().downcast::<T>().expect("the value of a type id has that type")
    }

    fn log_detail(&self, what: &str, err: &GhError) {
        if let Some(d) = &self.detail {
            d(&format!("online: skipped {what}: {err}"));
        }
    }

    /// `skippedLookups`: how many lookups were skipped because they failed.
    pub fn skipped_lookups(&self) -> usize {
        self.st.lock().unwrap().skipped
    }

    /// `skippedByKind`.
    pub fn skipped_by_kind(&self) -> BTreeMap<String, usize> {
        self.st.lock().unwrap().skipped_by.iter().map(|(k, n)| (k.as_str().to_string(), *n)).collect()
    }

    /// `excludedRepos`.
    pub fn excluded_repos(&self) -> usize {
        self.st.lock().unwrap().excluded.len()
    }

    /// `allows`: whether the repository may be looked up.
    pub fn allows(&self, owner: &str, repo: &str) -> bool {
        let slug = format!("{owner}/{repo}");
        if self.matches_lists(&slug) {
            return true;
        }
        self.st.lock().unwrap().excluded.insert(slug.to_lowercase());
        false
    }

    fn matches_lists(&self, slug: &str) -> bool {
        use jactionlint_config::online::match_repo_pattern;
        if self.deny.iter().any(|p| match_repo_pattern(p, slug)) {
            return false;
        }
        self.allow.is_empty() || self.allow.iter().any(|p| match_repo_pattern(p, slug))
    }

    /// `stopped`: why the online rules stopped for the rest of the run (an interruption), or `None`.
    pub fn stopped(&self) -> Option<GhError> {
        let mut st = self.st.lock().unwrap();
        if st.stop_err.is_none()
            && let Some(e) = self.ctx.err()
        {
            self.stop_locked(&mut st, e.wrap("interrupted"));
        }
        st.stop_err.clone()
    }

    fn stop_locked(&self, st: &mut State, err: GhError) {
        if st.stop_err.is_some() {
            return;
        }
        if let Some(w) = &self.warn {
            w(&format!("the online checks were stopped and the findings which need GitHub are missing: {err}"));
        }
        st.stop_err = Some(err);
    }

    fn count_kind_locked(st: &mut State, kind: FailureKind) {
        *st.skipped_by.entry(kind).or_default() += 1;
    }

    /// `noteMissing`: a repository is not on GitHub (or not visible). It is counted and warned about once.
    pub fn note_missing(&self, what: &str, err: &GhError) {
        if !err.is(Sentinel::NotFound) {
            return;
        }
        let mut st = self.st.lock().unwrap();
        self.failed_locked(&mut st, FailureKind::NotFound, what, err);
    }

    /// `failedLocked`: counts a skipped lookup, logs it, and warns the first time its kind is seen.
    pub fn failed(&self, kind: FailureKind, what: &str, err: &GhError) {
        let mut st = self.st.lock().unwrap();
        self.failed_locked(&mut st, kind, what, err);
    }

    fn failed_locked(&self, st: &mut State, kind: FailureKind, what: &str, err: &GhError) {
        st.skipped += 1;
        Self::count_kind_locked(st, kind);
        self.log_detail(or_something(what), err);
        if st.seen.insert(kind.as_str().to_string())
            && let Some(w) = &self.warn
        {
            w(&failure_message(kind, what, err));
        }
    }

    /// `blockedErr`: the error to fail with when asking cannot work, or `None`.
    fn blocked_err(&self) -> Option<GhError> {
        let mut st = self.st.lock().unwrap();
        st.blocked.as_ref()?;
        if let Some(until) = st.block_until
            && SystemTime::now() > until
        {
            st.blocked = None;
            st.block_until = None;
            st.transient = 0;
            return None;
        }
        st.blocked.clone()
    }

    fn is_stop(&self, err: &GhError) -> bool {
        err.is(Sentinel::Canceled) || (err.is(Sentinel::DeadlineExceeded) && self.ctx.err().is_some())
    }

    /// `record`: looks at the result of a lookup of what and decides how to go on.
    fn record(&self, err: Option<&GhError>, what: &str) {
        let mut st = self.st.lock().unwrap();
        let Some(err) = err else {
            st.transient = 0;
            return;
        };
        if err.is(Sentinel::NotFound) {
            st.transient = 0;
            return;
        }
        if err.is(Sentinel::BranchScanUnavailable)
            || err.is(Sentinel::Excluded)
            || err.is(Sentinel::NoOwnerLookup)
            || err.is(Sentinel::NoFiles)
        {
            return; // Not a failure: the caller does it another way, or was asked not to
        }
        if self.is_stop(err) {
            self.stop_locked(&mut st, err.clone());
            return;
        }
        let kind = classify_failure(err);
        self.failed_locked(&mut st, kind, what, err);
        Self::streak_locked(&mut st, err, kind);
    }

    /// `recordList`: [`OnlineSession::record`] for the request of the list of advisories.
    fn record_list(&self, err: Option<&GhError>) {
        let err = match err {
            Some(e) if e.is(Sentinel::AdvisoryListUnavailable) => return, // nothing was asked
            Some(e) if e.is(Sentinel::ListTruncated) => None,             // the API answered
            e => e,
        };
        let mut st = self.st.lock().unwrap();
        let Some(err) = err else {
            st.transient = 0;
            return;
        };
        if err.is(Sentinel::NotFound) {
            st.transient = 0;
            return;
        }
        if self.is_stop(err) {
            self.stop_locked(&mut st, err.clone());
            return;
        }
        let kind = classify_failure(err);
        let was_blocked = st.blocked.is_some();
        Self::streak_locked(&mut st, err, kind);
        if st.blocked.is_some() && !was_blocked {
            // The list stopped the lookups of the run: the lookups which follow are skipped without a request, so
            // this is the one that is warned about
            self.failed_locked(&mut st, kind, "the advisories", err);
        }
    }

    /// `streakLocked`: counts the failure in the streak of failures in a row and blocks the run when asking again
    /// cannot work.
    fn streak_locked(st: &mut State, err: &GhError, kind: FailureKind) {
        if !err.host().is_empty() {
            return; // the failure of one host does not stop the lookups of the other one
        }
        match kind {
            FailureKind::RateLimit => {
                st.blocked = Some(err.clone());
                st.block_until = err.rate_limit_error().and_then(|r| r.reset);
            }
            FailureKind::Unauthorized | FailureKind::Network => {
                st.blocked = Some(err.clone());
                st.block_until = None;
            }
            FailureKind::Forbidden => st.transient = 0,
            FailureKind::Timeout | FailureKind::Server | FailureKind::Other => {
                st.transient += 1;
                if st.transient >= MAX_CONSECUTIVE_GITHUB_FAILURES {
                    st.blocked =
                        Some(err.clone().wrap(format!("skipped after {} failed lookups in a row", st.transient)));
                    st.block_until = None;
                }
            }
            FailureKind::NotFound | FailureKind::NotCached => {}
        }
    }

    /// `callFor`: runs one request unless the session is stopped or blocked, and records its outcome. `what` names
    /// the repository for messages and may be empty.
    pub fn call_for<T>(&self, what: &str, f: impl FnOnce(&Ctx) -> GhResult<T>) -> GhResult<T> {
        if let Some(e) = self.stopped() {
            return Err(e);
        }
        if let Some(e) = self.blocked_err() {
            let mut st = self.st.lock().unwrap();
            st.skipped += 1;
            Self::count_kind_locked(&mut st, classify_failure(&e));
            self.log_detail(or_something(what), &e);
            return Err(e);
        }
        let r = f(&self.ctx);
        self.record(r.as_ref().err(), what);
        r
    }

    /// `Repository`.
    pub fn repository(&self, owner: &str, repo: &str) -> GhResult<Arc<GitHubRepo>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        let what = format!("{owner}/{repo}");
        self.repos.get(RepoKey::new(owner, repo), || {
            let r = self.call_for(&what, |ctx| self.client.repository(ctx, owner, repo)).map(Arc::new);
            if let Err(e) = &r {
                self.note_missing(&what, e);
            }
            r
        })
    }

    /// `Tags`.
    pub fn tags(&self, owner: &str, repo: &str) -> GhResult<Arc<TagIndex>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        let what = format!("{owner}/{repo}");
        self.tags.get(RepoKey::new(owner, repo), || {
            match self.call_for(&what, |ctx| self.client.tags(ctx, owner, repo)) {
                Ok(l) => Ok(Arc::new(TagIndex::new(&l))),
                Err(e) => {
                    self.note_missing(&what, &e);
                    Err(e)
                }
            }
        })
    }

    fn resolve_ref(&self, owner: &str, repo: &str, ns: RefNamespace, name: &str) -> GhResult<(String, bool)> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        self.refs.get((RepoKey::new(owner, repo), ns, name.to_string()), || {
            self.call_for(&format!("{owner}/{repo}"), |ctx| {
                self.client.resolve_ref(ctx, owner, repo, ns, name).map(|(sha, found)| (sha.to_lowercase(), found))
            })
        })
    }

    /// `TagCommit`: the commit of the tag, and whether the repository has the tag.
    pub fn tag_commit(&self, owner: &str, repo: &str, name: &str) -> GhResult<(String, bool)> {
        let idx = self.tags(owner, repo)?;
        if let Some(sha) = idx.by_name.get(name) {
            return Ok((sha.clone(), true));
        }
        if !idx.truncated {
            return Ok((String::new(), false));
        }
        // The list is incomplete: ask for the tag itself
        self.resolve_ref(owner, repo, RefNamespace::Tags, name)
    }

    /// `BranchCommit`: the commit of the branch, and whether the repository has the branch.
    pub fn branch_commit(&self, owner: &str, repo: &str, name: &str) -> GhResult<(String, bool)> {
        self.resolve_ref(owner, repo, RefNamespace::Heads, name)
    }

    /// `Branches`: at most `limit` branches. The first call for a repository decides how many are read.
    pub fn branches(&self, owner: &str, repo: &str, limit: usize) -> GhResult<Arc<GitHubBranchList>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        self.branches.get(RepoKey::new(owner, repo), || {
            self.call_for(&format!("{owner}/{repo}"), |ctx| self.client.branches(ctx, owner, repo, limit)).map(Arc::new)
        })
    }

    /// `Compare`.
    pub fn compare(&self, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        self.compares.get((RepoKey::new(owner, repo), base.to_string(), head.to_string()), || {
            self.call_for(&format!("{owner}/{repo}"), |ctx| self.client.compare(ctx, owner, repo, base, head))
        })
    }

    /// `Advisories`: the advisories of the action, of the repository and, for an action in a subdirectory, of the
    /// full package name. The subpath may be empty.
    pub fn advisories(&self, owner: &str, repo: &str, subpath: &str) -> GhResult<Arc<Vec<GitHubAdvisory>>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        let mut packages = vec![format!("{owner}/{repo}").to_lowercase()];
        let sub = subpath.to_lowercase();
        let sub = sub.trim_matches('/');
        if !sub.is_empty() {
            packages.push(format!("{}/{sub}", packages[0]));
        }
        self.advisories.get(packages.join(","), || {
            if let Some(list) = self.action_advisories() {
                return Ok(Arc::new(advisories_of_packages(&list, &packages)));
            }
            self.call_for(&format!("{owner}/{repo}"), |ctx| {
                if self.client.supports(Capability::PackageAdvisories) {
                    self.client.advisories_for_packages(ctx, &packages)
                } else {
                    self.client.advisories(ctx, owner, repo)
                }
            })
            .map(Arc::new)
        })
    }

    /// `actionAdvisories`: every advisory of the actions ecosystem from one list request for the whole run, or
    /// `None` when the caller asks about its action.
    fn action_advisories(&self) -> Option<Arc<Vec<GitHubAdvisory>>> {
        if !self.client.supports(Capability::AdvisoryList) {
            return None;
        }
        let r = self.advisory_list.get((), || {
            if let Some(e) = self.stopped() {
                return Err(e);
            }
            if let Some(e) = self.blocked_err() {
                return Err(e);
            }
            let l = self.client.action_advisories(&self.ctx);
            self.record_list(l.as_ref().err());
            l.map(Arc::new)
        });
        match r {
            Ok(l) => Some(l),
            Err(e) => {
                self.advisory_list_failed(&e);
                None
            }
        }
    }

    fn advisory_list_failed(&self, err: &GhError) {
        let mut st = self.st.lock().unwrap();
        if st.advisory_list_noted || self.detail.is_none() {
            return;
        }
        st.advisory_list_noted = true;
        if let Some(d) = &self.detail {
            d(&format!("online: the list of advisories is not available ({err}); asking about each action instead"));
        }
    }

    /// `commitOrigin`: whether the commit is reachable from a tag or a branch of the repository itself.
    pub fn commit_origin(&self, owner: &str, repo: &str, sha: &str, limit: usize) -> GhResult<CommitOrigin> {
        self.origins.get((RepoKey::new(owner, repo), sha.to_string(), limit), || {
            self.find_commit_origin(owner, repo, sha, limit)
        })
    }

    fn find_commit_origin(&self, owner: &str, repo: &str, sha: &str, limit: usize) -> GhResult<CommitOrigin> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let idx = self.tags(owner, repo)?;
        if !idx.tags_of(sha).is_empty() {
            return Ok(CommitOrigin::Own);
        }
        // With more tags than were read, the commit may be a tagged release whose branch is deleted. That is not
        // an impostor, so only a branch can prove the commit is the repository's own then.
        let verdict = if idx.truncated { CommitOrigin::Unknown } else { CommitOrigin::Impostor };

        let info = self.repository(owner, repo)?;
        // A 404 of a comparison means the commit shares no history with the branch, or that GitHub does not know
        // the commit at all. Only a comparison which gave an answer shows that the commit exists.
        let exists = AtomicBool::new(false);
        let reachable = |head: &str| -> GhResult<bool> {
            let st = self.compare(owner, repo, head, sha)?;
            exists.store(true, Ordering::SeqCst);
            Ok(st == CompareStatus::Behind || st == CompareStatus::Identical)
        };

        let mut seen = HashSet::new();
        if !info.default_branch.is_empty() {
            let (head, found) = self.branch_commit(owner, repo, &info.default_branch)?;
            if found {
                seen.insert(head.clone());
                match reachable(&head) {
                    Err(e) if e.is(Sentinel::NotFound) => {} // the other branches can still have the commit
                    Err(e) => return Err(e),
                    Ok(true) => return Ok(CommitOrigin::Own),
                    Ok(false) => {}
                }
            }
        }

        // One batched request per 100 branches when the client can do it
        if self.client.supports(Capability::BranchScan) {
            let scan = self.call_for("", |ctx| self.client.commit_on_any_branch(ctx, owner, repo, sha, limit));
            match scan {
                Ok(s) if s.found => return Ok(CommitOrigin::Own),
                Ok(s) if s.complete && exists.load(Ordering::SeqCst) => return Ok(verdict),
                Ok(s) if s.complete => {} // on no branch, but nothing shows that it exists: compare the branches
                Ok(_) => return Ok(CommitOrigin::Unknown),
                Err(_) => {} // compare the branches one by one
            }
        }

        let limit = limit.min(MAX_IMPOSTOR_REST_BRANCHES);
        let branches = self.branches(owner, repo, limit)?;
        let mut heads = Vec::new();
        for b in &branches.branches {
            let head = b.sha.to_lowercase();
            if seen.insert(head.clone()) {
                heads.push(head);
            }
        }
        // Compare in small parallel batches and stop at the first branch that has the commit
        const BATCH: usize = 6;
        for chunk in heads.chunks(BATCH) {
            let results: Vec<GhResult<bool>> = std::thread::scope(|s| {
                let hs: Vec<_> = chunk.iter().map(|h| s.spawn(|| reachable(h))).collect();
                hs.into_iter().map(|h| h.join().expect("a comparison does not panic")).collect()
            });
            for r in results {
                match r {
                    Ok(true) => return Ok(CommitOrigin::Own),
                    // Not found: no common history, e.g. gh-pages
                    Err(e) if !e.is(Sentinel::NotFound) => return Err(e),
                    _ => {}
                }
            }
        }
        if branches.truncated || !exists.load(Ordering::SeqCst) {
            return Ok(CommitOrigin::Unknown);
        }
        Ok(verdict)
    }

    fn file_lock(&self, rk: &RepoKey) -> Arc<Mutex<()>> {
        self.st.lock().unwrap().file_locks.entry(rk.clone()).or_default().clone()
    }

    /// `file`: the file of the repository at the ref. A file which does not exist is not an error: `found` is
    /// false.
    pub fn file(&self, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<RemoteFile> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if !self.client.supports(Capability::Files) {
            return Err(GhError::sentinel(Sentinel::NoFiles));
        }
        let git_ref = normalize_file_ref(git_ref);
        let rk = RepoKey::new(owner, repo);
        self.files.get((rk.clone(), git_ref.clone(), path.to_string()), || {
            // The files of one repository are read one after the other, so that a failure is known to the lookups
            // which follow it
            let lock = self.file_lock(&rk);
            let _g = lock.lock().unwrap();

            // A repository whose files could not be read is not asked again
            {
                let mut st = self.st.lock().unwrap();
                if let Some(prev) = st.file_failures.get(&rk).cloned() {
                    st.skipped += 1;
                    Self::count_kind_locked(&mut st, classify_failure(&prev));
                    self.log_detail(&format!("{owner}/{repo}"), &prev);
                    return Err(prev);
                }
            }
            let r = self.call_for(&format!("{owner}/{repo}"), |ctx| {
                match self.client.file_content(ctx, owner, repo, &git_ref, path) {
                    Ok(b) => Ok(RemoteFile { content: Arc::new(b), found: true }),
                    Err(e) if e.is(Sentinel::NotFound) => Ok(RemoteFile::default()),
                    Err(e) => Err(e),
                }
            });
            if let Err(e) = &r
                && matches!(
                    classify_failure(e),
                    FailureKind::Forbidden | FailureKind::Server | FailureKind::Timeout | FailureKind::Other
                )
                && !e.is(Sentinel::Canceled)
            {
                self.st.lock().unwrap().file_failures.insert(rk.clone(), e.clone());
            }
            r
        })
    }

    /// `Owner`: the user or organization of the login, or not found when there is none.
    pub fn owner(&self, login: &str) -> GhResult<Arc<GitHubOwner>> {
        if !self.client.supports(Capability::Owners) {
            return Err(GhError::sentinel(Sentinel::NoOwnerLookup));
        }
        if !valid_github_owner(login) {
            return Err(GhError::with(format!("owner {}", go_quote(login)), Sentinel::InvalidOwnerName));
        }
        self.owners.get(login.to_lowercase(), || {
            self.call_for(&format!("the owner {login}"), |ctx| self.client.owner(ctx, login)).map(Arc::new)
        })
    }

    /// `Release`: the published release of the tag, or not found when the tag has none.
    pub fn release(&self, owner: &str, repo: &str, tag: &str) -> GhResult<Arc<GitHubRelease>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if !self.client.supports(Capability::Releases) {
            return Err(GhError::sentinel(Sentinel::NoReleaseLookup));
        }
        // A tag with a slash is more than one segment of the path, which this does not guess
        if !valid_git_ref_name(tag) || tag.contains('/') {
            return Err(GhError::with(go_quote(tag), Sentinel::InvalidReleaseName));
        }
        self.releases.get((RepoKey::new(owner, repo), tag.to_string()), || {
            self.call_for(&format!("{owner}/{repo}"), |ctx| self.client.release(ctx, owner, repo, tag)).map(Arc::new)
        })
    }

    /// `ReleaseDate`: when the tag (which can be empty) and the commit were released.
    pub fn release_date(&self, owner: &str, repo: &str, tag: &str, sha: &str) -> GhResult<Arc<GitHubReleaseDate>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        let ok = self.client.supports(Capability::ReleaseDates);
        let what = format!("{owner}/{repo}");
        self.release_dates.get((RepoKey::new(owner, repo), tag.to_string(), sha.to_lowercase()), || {
            if !ok {
                // Not silence: the rule which asked checked nothing for this version, which is a skipped lookup
                let err = GhError::sentinel(Sentinel::ReleaseDatesUnsupported);
                let mut st = self.st.lock().unwrap();
                self.registry_failed_locked(
                    &mut st,
                    FailureKind::Other,
                    "release-dates-unsupported",
                    &what,
                    &err,
                    "online: the client of GitHub cannot look up the date of a release, so action-release-cooldown checks nothing. --verbose lists every skipped lookup.",
                );
                return Err(err);
            }
            self.call_for(&what, |ctx| self.client.release_date(ctx, owner, repo, tag, sha)).map(Arc::new)
        })
    }

    /// `EnvironmentGate`: whether the environment of the repository has required reviewers.
    pub fn environment_gate(&self, owner: &str, repo: &str, name: &str) -> GhResult<EnvironmentGate> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if !self.client.supports(Capability::Environments) {
            return Err(GhError::sentinel(Sentinel::NoEnvironmentLookup));
        }
        if !valid_environment_name(name) {
            return Err(GhError::with(format!("environment {}", go_quote(name)), Sentinel::InvalidEnvironmentName));
        }
        let what = format!("environment {} of {owner}/{repo}", go_quote(name));
        self.environments.get((RepoKey::new(owner, repo), name.to_lowercase()), || {
            let err = match self.call_for(&what, |ctx| self.client.environment(ctx, owner, repo, name)) {
                Ok(env) if env.required_reviewers => return Ok(EnvironmentGate::Reviewers),
                Ok(_) => return Ok(EnvironmentGate::None),
                Err(e) if !e.is(Sentinel::NotFound) => return Err(e),
                Err(e) => e,
            };
            // Not found is also what a private repository answers a token that may not read its environments. A
            // public one shows them to everybody, so there the environment does not exist.
            match self.repository(owner, repo) {
                Err(_) => Err(err), // the lookup of the repository counted itself
                Ok(info) if info.private => {
                    self.failed(FailureKind::NotFound, &what, &err);
                    Err(err)
                }
                Ok(_) => Ok(EnvironmentGate::Missing),
            }
        })
    }

    /// `WorkflowRuns`: the recent successful runs of the workflow file.
    pub fn workflow_runs(
        &self,
        owner: &str,
        repo: &str,
        workflow_file: &str,
        limit: usize,
    ) -> GhResult<Arc<Vec<GitHubWorkflowRun>>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if !self.client.supports(Capability::Runs) {
            return Err(GhError::sentinel(Sentinel::NoRunsLookup));
        }
        let what = format!("the runs of {workflow_file} in {owner}/{repo}");
        self.runs.get((RepoKey::new(owner, repo), workflow_file.to_string(), limit), || {
            self.call_for(&what, |ctx| self.client.workflow_runs(ctx, owner, repo, workflow_file, limit)).map(Arc::new)
        })
    }

    /// `RunJobs`: the jobs of a run.
    pub fn run_jobs(&self, owner: &str, repo: &str, run_id: i64) -> GhResult<Arc<GitHubRunJobs>> {
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if !self.client.supports(Capability::Runs) {
            return Err(GhError::sentinel(Sentinel::NoRunsLookup));
        }
        let what = format!("the jobs of run {run_id} in {owner}/{repo}");
        self.run_jobs.get((RepoKey::new(owner, repo), run_id), || {
            self.call_for(&what, |ctx| self.client.run_jobs(ctx, owner, repo, run_id)).map(Arc::new)
        })
    }

    /// `ImageDigest`: the digest of the image the tag points to in the registry, asked once for every image and tag.
    pub fn image_digest(&self, img: &RegistryImage, tag: &str) -> GhResult<String> {
        let slug = img.slug();
        let (owner, repo) = slug.split_once('/').unwrap_or((slug.as_str(), ""));
        if !self.allows(owner, repo) {
            return Err(GhError::sentinel(Sentinel::Excluded));
        }
        if self.offline {
            return Err(GhError::sentinel(Sentinel::ImagesOffline));
        }
        if self.images.is_none() && !self.client.supports(Capability::Images) {
            return Err(GhError::sentinel(Sentinel::ImagesUnsupported));
        }
        let what = format!("{}/{}:{tag}", img.registry, img.repository);
        self.image_digests.get((img.registry.clone(), img.repository.clone(), tag.to_string()), || {
            if let Some(e) = self.stopped() {
                return Err(e);
            }
            {
                let mut st = self.st.lock().unwrap();
                if let Some(down) = st.registry_down.get(&img.registry).cloned() {
                    st.skipped += 1;
                    Self::count_kind_locked(&mut st, classify_registry_failure(&down));
                    return Err(down);
                }
            }
            let r = match &self.images {
                Some(ic) => ic.image_digest(&self.ctx, &img.registry, &img.repository, tag),
                None => self.client.image_digest(&self.ctx, &img.registry, &img.repository, tag),
            };
            match r {
                Err(e) => {
                    self.record_registry(&img.registry, &what, &e);
                    Err(e)
                }
                Ok(d) => {
                    self.st.lock().unwrap().registry_failures.remove(&img.registry);
                    Ok(d)
                }
            }
        })
    }

    /// `recordRegistry`: counts the failure of a lookup in a registry.
    fn record_registry(&self, registry: &str, what: &str, err: &GhError) {
        let mut st = self.st.lock().unwrap();
        if err.is(Sentinel::Excluded) || err.is(Sentinel::ImagesUnsupported) || err.is(Sentinel::ImagesOffline) {
            return;
        }
        if self.is_stop(err) {
            self.stop_locked(&mut st, err.clone());
            return;
        }
        if err.is(Sentinel::ImageNotFound) {
            st.registry_failures.remove(registry); // The registry answered
            self.registry_failed_locked(
                &mut st,
                FailureKind::NotFound,
                "image-not-found",
                what,
                err,
                &format!(
                    "online: the image {what} was not found in its registry or is private, so it is not pinned. --verbose lists every skipped lookup."
                ),
            );
            return;
        }
        self.registry_failed_locked(
            &mut st,
            classify_registry_failure(err),
            &format!("registry:{registry}"),
            what,
            err,
            &format!(
                "online: could not look up {what}: {err}. this image is not pinned; the other images are still tried. --verbose lists every skipped lookup."
            ),
        );
        let n = st.registry_failures.entry(registry.to_string()).or_default();
        *n += 1;
        if err.is(Sentinel::RegistryRateLimited) || *n >= MAX_CONSECUTIVE_REGISTRY_FAILURES {
            st.registry_down
                .insert(registry.to_string(), err.clone().wrap(format!("skipped after a failure of {registry}")));
            self.warn_once_locked(
                &mut st,
                &format!("registry-down:{registry}"),
                &format!(
                    "online: {registry} is not asked again in this run ({err}), so its other images are not pinned; the lookups of GitHub are not affected."
                ),
            );
        }
    }

    /// `registryFailedLocked`.
    fn registry_failed_locked(
        &self,
        st: &mut State,
        kind: FailureKind,
        key: &str,
        what: &str,
        err: &GhError,
        message: &str,
    ) {
        st.skipped += 1;
        Self::count_kind_locked(st, kind);
        self.log_detail(what, err);
        self.warn_once_locked(st, key, message);
    }

    /// `warnRegistryOnceLocked`.
    fn warn_once_locked(&self, st: &mut State, key: &str, message: &str) {
        if st.seen.insert(key.to_string())
            && let Some(w) = &self.warn
        {
            w(message);
        }
    }
}

/// `advisoriesOfPackages`: the advisories of the list which have a vulnerability in one of the packages.
pub fn advisories_of_packages(list: &[GitHubAdvisory], packages: &[String]) -> Vec<GitHubAdvisory> {
    list.iter()
        .filter(|a| a.vulnerabilities.iter().any(|v| packages.contains(&v.package.to_lowercase())))
        .cloned()
        .collect()
}

/// `normalizeFileRef`: a full SHA is case-insensitive, any other ref is not.
pub fn normalize_file_ref(r: &str) -> String {
    if valid_git_sha(r) { r.to_lowercase() } else { r.to_string() }
}

/// `maxGitHubEnvironmentLen`.
const MAX_GITHUB_ENVIRONMENT_LEN: usize = 255;

/// `validEnvironmentName`: the name of an environment can be put in the path of a request as it is.
pub fn valid_environment_name(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_GITHUB_ENVIRONMENT_LEN || s == "." || s == ".." || contains_expression(s) {
        return false;
    }
    !s.chars().any(|r| r.is_control() || "/\\%?#".contains(r))
}

/// `ContainsExpression` of ast.go.
fn contains_expression(s: &str) -> bool {
    match (s.find("${{"), s.find("}}")) {
        (Some(i), Some(j)) => i < j,
        _ => false,
    }
}

/// `validWorkflowFile`: the name of a file of .github/workflows that can be put in the path of a request.
pub fn valid_workflow_file(s: &str) -> bool {
    if s.is_empty() || s.len() > 255 || !(s.ends_with(".yml") || s.ends_with(".yaml")) {
        return false;
    }
    s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')) && !s.starts_with('.')
}

/// `shortSHA`: a commit SHA abbreviated for messages.
pub fn short_sha(sha: &str) -> &str {
    if sha.len() > 12 { &sha[..12] } else { sha }
}
