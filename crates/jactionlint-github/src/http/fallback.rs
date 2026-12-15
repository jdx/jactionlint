//! `fallbackGitHubClient` (github_fallback*.go): the client of a GitHub Enterprise Server whose actions come from
//! github.com. It asks the Server about a repository first and, only when the answer is "not found", api.github.com.
//! The host which has a repository answers every later question about it.

use std::sync::{Arc, Mutex};

use crate::client::{
    Capability, CompareStatus, Ctx, GitHubAdvisory, GitHubBranchList, GitHubBranchScan, GitHubClient,
    GitHubEnvironment, GitHubRelease, GitHubReleaseDate, GitHubRepo, GitHubRunJobs, GitHubTagList, GitHubWorkflowRun,
    OnlineAnswers, RefNamespace,
};
use crate::error::{Cause, GhError, GhResult, Sentinel};
use crate::memo::Memo;
use crate::session::{FailureKind, MAX_CONSECUTIVE_GITHUB_FAILURES, RepoKey, classify_failure};

/// `gitHubComHost`: the host of the secondary client.
pub(crate) const GITHUB_COM_HOST: &str = "api.github.com";

/// `fallbackRoute`: which host has a repository.
#[derive(Clone)]
struct Route {
    /// The answer about the repository, which is not asked for again.
    repo: Option<GitHubRepo>,
    /// Why the repository cannot be asked about.
    err: Option<GhError>,
    /// github.com is the host (the client of the route).
    secondary: bool,
}

#[derive(Default)]
struct Health {
    /// Why github.com cannot be asked any more in this run.
    down: Option<GhError>,
    /// Failures in a row which suggest an outage.
    transient: u32,
}

/// `fallbackGitHubClient`.
pub struct FallbackGitHubClient {
    pub(crate) primary: Arc<dyn GitHubClient>,
    pub(crate) secondary: Arc<dyn GitHubClient>,
    routes: Memo<RepoKey, Route>,
    health: Mutex<Health>,
}

/// `OnlineAnswers.add`: the answers of another host counted in.
pub(crate) fn add_answers(a: &mut OnlineAnswers, b: &OnlineAnswers) {
    a.network += b.network;
    a.cache += b.cache;
    a.stale += b.stale;
    a.immutable += b.immutable;
    if !b.oldest_fetched.is_empty() && (a.oldest_fetched.is_empty() || b.oldest_fetched < a.oldest_fetched) {
        a.oldest_fetched = b.oldest_fetched.clone();
    }
    a.cache_ttl_seconds = a.cache_ttl_seconds.max(b.cache_ttl_seconds);
}

impl FallbackGitHubClient {
    /// `newFallbackGitHubClient`.
    pub fn new(primary: Arc<dyn GitHubClient>, secondary: Arc<dyn GitHubClient>) -> FallbackGitHubClient {
        FallbackGitHubClient { primary, secondary, routes: Memo::default(), health: Mutex::new(Health::default()) }
    }

    /// `fromSecondary` for an error: remembers a failure which asking again cannot fix, and several in a row which
    /// suggest an outage; any answer of the host ends the streak. The error becomes the one of the host.
    pub(crate) fn after_secondary_err(&self, err: GhError) -> GhError {
        if err.is(Sentinel::NotFound) {
            self.answered();
            return err;
        }
        if err.is(Sentinel::BranchScanUnavailable) || !err.host().is_empty() {
            return err; // nothing was asked, or the host is known already
        }
        let kind = classify_failure(&err);
        match kind {
            FailureKind::RateLimit | FailureKind::Unauthorized | FailureKind::Network => {
                let mut h = self.health.lock().unwrap();
                if h.down.is_none() {
                    h.down = Some(err.clone());
                }
            }
            FailureKind::Timeout | FailureKind::Server => self.count_transient(&err),
            FailureKind::Other if err.status_code().is_none() => self.count_transient(&err),
            _ => self.answered(), // a refusal or a rejected request: the host answered
        }
        err.with_cause(Cause::HostScoped(GITHUB_COM_HOST.to_string()))
    }

    fn count_transient(&self, err: &GhError) {
        let mut h = self.health.lock().unwrap();
        h.transient += 1;
        if h.transient >= MAX_CONSECUTIVE_GITHUB_FAILURES && h.down.is_none() {
            h.down = Some(err.clone().wrap(format!("skipped after {} failed lookups in a row", h.transient)));
        }
    }

    /// `fromSecondary`.
    pub(crate) fn after_secondary<T>(&self, r: GhResult<T>) -> GhResult<T> {
        match r {
            Ok(v) => {
                self.answered();
                Ok(v)
            }
            Err(e) => Err(self.after_secondary_err(e)),
        }
    }

    /// `answered`: ends the streak of failures of github.com.
    fn answered(&self) {
        self.health.lock().unwrap().transient = 0;
    }

    /// `secondaryDown`: the failure which stops the lookups on github.com.
    pub(crate) fn secondary_down(&self) -> Option<GhError> {
        let h = self.health.lock().unwrap();
        h.down.clone().map(|e| e.with_cause(Cause::HostScoped(GITHUB_COM_HOST.to_string())))
    }

    /// `route`: asks the primary host about the repository, and github.com only when it is not found there.
    fn route(&self, ctx: &Ctx, owner: &str, repo: &str) -> Route {
        self.routes.get(RepoKey::new(owner, repo), || {
            let err = match self.primary.repository(ctx, owner, repo) {
                Ok(info) => return Route { repo: Some(info), err: None, secondary: false },
                Err(e) => e,
            };
            if !err.is(Sentinel::NotFound) {
                return Route { repo: None, err: Some(err), secondary: false };
            }
            if let Some(down) = self.secondary_down() {
                return Route { repo: None, err: Some(down), secondary: true };
            }
            // also the answers which are no failure end the streak of failures
            match self.after_secondary(self.secondary.repository(ctx, owner, repo)) {
                Ok(info) => Route { repo: Some(info), err: None, secondary: true },
                // on neither: the answer of the Server
                Err(e2) if e2.is(Sentinel::NotFound) => Route { repo: None, err: Some(err), secondary: false },
                Err(e2) => Route { repo: None, err: Some(e2), secondary: true },
            }
        })
    }

    fn client(&self, r: &Route) -> &Arc<dyn GitHubClient> {
        if r.secondary { &self.secondary } else { &self.primary }
    }

    /// `fromHost`: the error of the host of the route, which is the one of github.com when it is the host.
    fn after_host<T>(&self, r: &Route, res: GhResult<T>) -> GhResult<T> {
        if r.secondary { self.after_secondary(res) } else { res }
    }

    /// Calls the client of the route of the repository. `need` is the optional interface the call needs, and the
    /// error of a client without it, which is no failure of the host.
    fn routed<T>(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        need: Option<(Capability, Sentinel)>,
        f: impl FnOnce(&Arc<dyn GitHubClient>) -> GhResult<T>,
    ) -> GhResult<T> {
        let r = self.route(ctx, owner, repo);
        if let Some(e) = &r.err {
            return Err(e.clone());
        }
        let c = self.client(&r);
        if let Some((cap, s)) = need
            && !c.supports(cap)
        {
            return Err(GhError::sentinel(s));
        }
        let res = f(c);
        self.after_host(&r, res)
    }
}

impl GitHubClient for FallbackGitHubClient {
    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        let r = self.route(ctx, owner, repo);
        match (r.err, r.repo) {
            (Some(e), _) => Err(e),
            (None, Some(info)) => Ok(info),
            (None, None) => Err(GhError::sentinel(Sentinel::NotFound)),
        }
    }

    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        self.routed(ctx, owner, repo, None, |c| c.tags(ctx, owner, repo))
    }

    fn resolve_ref(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        ns: RefNamespace,
        name: &str,
    ) -> GhResult<(String, bool)> {
        self.routed(ctx, owner, repo, None, |c| c.resolve_ref(ctx, owner, repo, ns, name))
    }

    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        self.routed(ctx, owner, repo, None, |c| c.branches(ctx, owner, repo, limit))
    }

    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        self.routed(ctx, owner, repo, None, |c| c.compare(ctx, owner, repo, base, head))
    }

    /// The advisories of the actions are the ones of github.com, whichever host has the repository.
    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        if let Some(down) = self.secondary_down() {
            return Err(down);
        }
        self.after_secondary(self.secondary.advisories(ctx, owner, repo))
    }

    fn supports(&self, cap: Capability) -> bool {
        // Not the owners: the answer "no such owner" of github.com says nothing about an organization of the Server,
        // and the repojacking rule skips instead
        !matches!(cap, Capability::Owners | Capability::Images)
    }

    fn advisories_for_packages(&self, ctx: &Ctx, packages: &[String]) -> GhResult<Vec<GitHubAdvisory>> {
        if let Some(down) = self.secondary_down() {
            return Err(down);
        }
        if self.secondary.supports(Capability::PackageAdvisories) {
            return self.after_secondary(self.secondary.advisories_for_packages(ctx, packages));
        }
        let Some(first) = packages.first() else { return Ok(Vec::new()) };
        let (owner, rest) = first.split_once('/').unwrap_or((first, ""));
        let repo = rest.split('/').next().unwrap_or("");
        self.after_secondary(self.secondary.advisories(ctx, owner, repo))
    }

    fn action_advisories(&self, ctx: &Ctx) -> GhResult<Vec<GitHubAdvisory>> {
        if let Some(down) = self.secondary_down() {
            return Err(down);
        }
        if !self.secondary.supports(Capability::AdvisoryList) {
            return Err(GhError::sentinel(Sentinel::AdvisoryListUnavailable));
        }
        match self.secondary.action_advisories(ctx) {
            Err(e) if e.is(Sentinel::ListTruncated) => {
                self.answered(); // github.com answered; the list is only longer than is read
                Err(e)
            }
            r => self.after_secondary(r),
        }
    }

    fn file_content(&self, ctx: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
        self.routed(ctx, owner, repo, Some((Capability::Files, Sentinel::NoFiles)), |c| {
            c.file_content(ctx, owner, repo, git_ref, path)
        })
    }

    fn commit_on_any_branch(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        sha: &str,
        limit: usize,
    ) -> GhResult<GitHubBranchScan> {
        let r = self.route(ctx, owner, repo);
        if r.err.is_some() {
            return Err(GhError::sentinel(Sentinel::BranchScanUnavailable));
        }
        let c = self.client(&r);
        if !c.supports(Capability::BranchScan) {
            return Err(GhError::sentinel(Sentinel::BranchScanUnavailable));
        }
        let res = c.commit_on_any_branch(ctx, owner, repo, sha, limit);
        self.after_host(&r, res)
    }

    fn release(&self, ctx: &Ctx, owner: &str, repo: &str, tag: &str) -> GhResult<GitHubRelease> {
        self.routed(ctx, owner, repo, Some((Capability::Releases, Sentinel::NoReleaseLookup)), |c| {
            c.release(ctx, owner, repo, tag)
        })
    }

    fn release_date(&self, ctx: &Ctx, owner: &str, repo: &str, tag: &str, sha: &str) -> GhResult<GitHubReleaseDate> {
        self.routed(ctx, owner, repo, Some((Capability::ReleaseDates, Sentinel::ReleaseDatesUnsupported)), |c| {
            c.release_date(ctx, owner, repo, tag, sha)
        })
    }

    /// The environments are the ones of the repository of the workflow, which is on the Server: github.com never
    /// learns the name of the repository.
    fn environment(&self, ctx: &Ctx, owner: &str, repo: &str, name: &str) -> GhResult<GitHubEnvironment> {
        if !self.primary.supports(Capability::Environments) {
            return Err(GhError::sentinel(Sentinel::NoEnvironmentLookup));
        }
        self.primary.environment(ctx, owner, repo, name)
    }

    /// The runs are the ones of the repository of the workflow, which is on the Server whatever the actions are: only
    /// the Server is asked.
    fn workflow_runs(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        workflow_file: &str,
        limit: usize,
    ) -> GhResult<Vec<GitHubWorkflowRun>> {
        if !self.primary.supports(Capability::Runs) {
            return Err(GhError::sentinel(Sentinel::NoRunsLookup));
        }
        self.primary.workflow_runs(ctx, owner, repo, workflow_file, limit)
    }

    /// The jobs of a run, on the Server like [`GitHubClient::workflow_runs`].
    fn run_jobs(&self, ctx: &Ctx, owner: &str, repo: &str, run_id: i64) -> GhResult<GitHubRunJobs> {
        if !self.primary.supports(Capability::Runs) {
            return Err(GhError::sentinel(Sentinel::NoRunsLookup));
        }
        self.primary.run_jobs(ctx, owner, repo, run_id)
    }

    fn answer_stats(&self) -> OnlineAnswers {
        let mut total = OnlineAnswers::default();
        for c in [&self.primary, &self.secondary] {
            if c.supports(Capability::AnswerStats) {
                add_answers(&mut total, &c.answer_stats());
            }
        }
        total
    }
}
