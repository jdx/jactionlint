//! The part of the GitHub API which the online checks use (github_client.go and the optional interfaces of
//! github_*.go and registry_image.go), as a trait, so that tests and the WebAssembly playground can serve the data
//! from fixtures instead of the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::{GhError, GhResult, Sentinel};
use crate::time::opt_rfc3339;

/// `context.Context` of the lookups: the run can be interrupted, which stops the online checks.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    canceled: Arc<AtomicBool>,
}

impl Ctx {
    pub fn new() -> Ctx {
        Ctx::default()
    }

    /// `cancel()`.
    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::SeqCst);
    }

    /// `ctx.Err()`.
    pub fn err(&self) -> Option<GhError> {
        self.canceled.load(Ordering::SeqCst).then(|| GhError::sentinel(Sentinel::Canceled))
    }
}

/// `GitHubRepo`: the metadata of a repository.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRepo {
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub default_branch: String,
    /// The repository is private or internal, or the answer does not say that it is public.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// "owner/repo" as GitHub spells it now; empty when unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub full_name: String,
    /// The numeric ID of the repository, 0 when unknown.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<GitHubRepoOwner>,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// `GitHubRepoOwner`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRepoOwner {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id: i64,
}

/// `GitHubTag`: a tag and the commit it points to (an annotated tag is dereferenced).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubTag {
    pub name: String,
    pub sha: String,
}

/// `GitHubTagList`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubTagList {
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<GitHubTag>,
    /// The repository has more tags than the list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `GitHubBranch`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubBranch {
    pub name: String,
    pub sha: String,
}

/// `GitHubBranchList`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubBranchList {
    #[serde(default, deserialize_with = "null_as_default")]
    pub branches: Vec<GitHubBranch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `GitHubRefNamespace`: whether a ref name is a branch or a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefNamespace {
    /// `GitHubRefHeads`, "heads".
    Heads,
    /// `GitHubRefTags`, "tags".
    Tags,
}

impl RefNamespace {
    pub fn as_str(self) -> &'static str {
        match self {
            RefNamespace::Heads => "heads",
            RefNamespace::Tags => "tags",
        }
    }
}

/// `GitHubCompareStatus`: how the head commit of a comparison relates to the base commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareStatus {
    Identical,
    Ahead,
    Behind,
    Diverged,
}

impl CompareStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CompareStatus::Identical => "identical",
            CompareStatus::Ahead => "ahead",
            CompareStatus::Behind => "behind",
            CompareStatus::Diverged => "diverged",
        }
    }

    pub fn parse(s: &str) -> Option<CompareStatus> {
        Some(match s {
            "identical" => CompareStatus::Identical,
            "ahead" => CompareStatus::Ahead,
            "behind" => CompareStatus::Behind,
            "diverged" => CompareStatus::Diverged,
            _ => return None,
        })
    }
}

/// `GitHubAdvisory`: a published security advisory (GHSA).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubAdvisory {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cve: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub severity: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub vulnerabilities: Vec<GitHubVulnerability>,
}

/// `GitHubVulnerability`: one affected package of an advisory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubVulnerability {
    pub package: String,
    #[serde(rename = "range", default)]
    pub vulnerable_range: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub first_patched: String,
}

/// `GitHubBranchScan`: the result of [`GitHubClient::commit_on_any_branch`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GitHubBranchScan {
    /// The commit is the head of a branch or an ancestor of one.
    pub found: bool,
    /// Every branch was looked at.
    pub complete: bool,
}

/// `GitHubOwner`: a user or an organization.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubOwner {
    pub login: String,
    #[serde(rename = "type", default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
}

/// `GitHubRelease`: the release of a tag.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag: String,
    #[serde(default)]
    pub immutable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prerelease: bool,
}

/// `GitHubReleaseDate`: when a version of an action was released.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubReleaseDate {
    /// When the release of the tag was published; `None` when the tag has no release.
    #[serde(default, with = "opt_rfc3339", skip_serializing_if = "Option::is_none")]
    pub published_at: Option<SystemTime>,
    /// The committer date of the commit, set when the tag has no release.
    #[serde(default, with = "opt_rfc3339", skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<SystemTime>,
}

impl GitHubReleaseDate {
    /// `Time`: the publication of the release, else the date of the commit, with whether it is a release.
    pub fn time(&self) -> Option<(SystemTime, bool)> {
        match (self.published_at, self.committed_at) {
            (Some(t), _) => Some((t, true)),
            (None, Some(t)) => Some((t, false)),
            _ => None,
        }
    }
}

/// `GitHubEnvironment`: an environment of a repository.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubEnvironment {
    pub name: String,
    /// The environment has a "required_reviewers" protection rule.
    #[serde(default)]
    pub required_reviewers: bool,
}

/// `GitHubWorkflowRun`: a run of a workflow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubWorkflowRun {
    pub id: i64,
    #[serde(default, with = "opt_rfc3339")]
    pub created_at: Option<SystemTime>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub event: String,
}

/// `GitHubRunJob`: a job of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRunJob {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub conclusion: String,
    #[serde(default, with = "opt_rfc3339")]
    pub started_at: Option<SystemTime>,
    #[serde(default, with = "opt_rfc3339")]
    pub completed_at: Option<SystemTime>,
}

/// `GitHubRunJobs`: the jobs of the latest attempt of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubRunJobs {
    #[serde(default, deserialize_with = "null_as_default")]
    pub jobs: Vec<GitHubRunJob>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// `OnlineAnswers`: the answers the online checks used, by where they came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineAnswers {
    pub network: i64,
    pub cache: i64,
    pub stale: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub immutable: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub oldest_fetched: String,
    #[serde(rename = "cacheTtlSeconds", default, skip_serializing_if = "is_zero")]
    pub cache_ttl_seconds: i64,
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// The optional interfaces of a client in v2 (`GitHubContentClient`, `GitHubBranchScanner`, ...). The session asks
/// [`GitHubClient::supports`] where v2 makes a type assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    /// `GitHubPackageAdvisoryClient`: [`GitHubClient::advisories_for_packages`].
    PackageAdvisories,
    /// `GitHubAdvisoryListClient`: [`GitHubClient::action_advisories`].
    AdvisoryList,
    /// `GitHubContentClient`: [`GitHubClient::file_content`].
    Files,
    /// `GitHubBranchScanner`: [`GitHubClient::commit_on_any_branch`].
    BranchScan,
    /// `GitHubOwnerClient`: [`GitHubClient::owner`].
    Owners,
    /// `GitHubReleaseClient`: [`GitHubClient::release`].
    Releases,
    /// `GitHubReleaseDateClient`: [`GitHubClient::release_date`].
    ReleaseDates,
    /// `GitHubEnvironmentClient`: [`GitHubClient::environment`].
    Environments,
    /// `GitHubRunsClient`: [`GitHubClient::workflow_runs`] and [`GitHubClient::run_jobs`].
    Runs,
    /// `ImageDigestClient`: [`GitHubClient::image_digest`].
    Images,
    /// `answerStatsSource`: [`GitHubClient::answer_stats`].
    AnswerStats,
}

/// `GitHubClient`: the part of the GitHub API which the online rules use, with the optional interfaces of v2 as
/// methods whose default says that the client cannot do it. A client must be safe for concurrent use. Methods return
/// an error which [`GhError::is`] [`Sentinel::NotFound`] when the repository or object does not exist or is not
/// visible, and [`Sentinel::RateLimited`] when the API refused the request because of the rate limit. The owner and
/// the name of a repository are used as given.
pub trait GitHubClient: Send + Sync {
    /// The repository.
    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo>;
    /// The tags with the commit each points to (a bounded number: the list is marked truncated when there are more).
    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList>;
    /// The commit of the branch or tag, and whether the ref exists.
    fn resolve_ref(&self, ctx: &Ctx, owner: &str, repo: &str, ns: RefNamespace, name: &str)
    -> GhResult<(String, bool)>;
    /// Up to `limit` branches with their head commit.
    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList>;
    /// How the head commit relates to the base commit.
    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus>;
    /// The advisories of the GitHub Actions package "owner/repo".
    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>>;

    /// Whether the client implements an optional interface of v2.
    fn supports(&self, _cap: Capability) -> bool {
        false
    }

    /// `AdvisoriesForPackages`: the advisories of any of the packages ("owner/repo" or "owner/repo/subpath").
    fn advisories_for_packages(&self, _ctx: &Ctx, _packages: &[String]) -> GhResult<Vec<GitHubAdvisory>> {
        Err(GhError::msg("the GitHub client cannot look up advisories by package"))
    }

    /// `ActionAdvisories`: every advisory of the actions ecosystem; [`Sentinel::ListTruncated`] when the list is
    /// longer than the client reads.
    fn action_advisories(&self, _ctx: &Ctx) -> GhResult<Vec<GitHubAdvisory>> {
        Err(GhError::sentinel(Sentinel::AdvisoryListUnavailable))
    }

    /// `FileContent`: the file at path at the ref.
    fn file_content(&self, _ctx: &Ctx, _owner: &str, _repo: &str, _git_ref: &str, _path: &str) -> GhResult<Vec<u8>> {
        Err(GhError::sentinel(Sentinel::NoFiles))
    }

    /// `CommitOnAnyBranch`: [`Sentinel::BranchScanUnavailable`] when the client cannot do it now.
    fn commit_on_any_branch(
        &self,
        _ctx: &Ctx,
        _owner: &str,
        _repo: &str,
        _sha: &str,
        _limit: usize,
    ) -> GhResult<GitHubBranchScan> {
        Err(GhError::sentinel(Sentinel::BranchScanUnavailable))
    }

    /// `Owner`: the user or organization of the login.
    fn owner(&self, _ctx: &Ctx, _login: &str) -> GhResult<GitHubOwner> {
        Err(GhError::sentinel(Sentinel::NoOwnerLookup))
    }

    /// `Release`: the published release of the tag.
    fn release(&self, _ctx: &Ctx, _owner: &str, _repo: &str, _tag: &str) -> GhResult<GitHubRelease> {
        Err(GhError::sentinel(Sentinel::NoReleaseLookup))
    }

    /// `ReleaseDate`: when the tag (which can be empty) and the commit were released.
    fn release_date(
        &self,
        _ctx: &Ctx,
        _owner: &str,
        _repo: &str,
        _tag: &str,
        _sha: &str,
    ) -> GhResult<GitHubReleaseDate> {
        Err(GhError::sentinel(Sentinel::ReleaseDatesUnsupported))
    }

    /// `Environment`: the environment of the repository.
    fn environment(&self, _ctx: &Ctx, _owner: &str, _repo: &str, _name: &str) -> GhResult<GitHubEnvironment> {
        Err(GhError::sentinel(Sentinel::NoEnvironmentLookup))
    }

    /// `WorkflowRuns`: up to `limit` recent successful runs of the workflow file, newest first.
    fn workflow_runs(
        &self,
        _ctx: &Ctx,
        _owner: &str,
        _repo: &str,
        _workflow_file: &str,
        _limit: usize,
    ) -> GhResult<Vec<GitHubWorkflowRun>> {
        Err(GhError::sentinel(Sentinel::NoRunsLookup))
    }

    /// `RunJobs`: the jobs of the latest attempt of the run.
    fn run_jobs(&self, _ctx: &Ctx, _owner: &str, _repo: &str, _run_id: i64) -> GhResult<GitHubRunJobs> {
        Err(GhError::sentinel(Sentinel::NoRunsLookup))
    }

    /// `ImageDigest`: the digest of the manifest of the tag in the registry ("docker.io" or "ghcr.io").
    fn image_digest(&self, _ctx: &Ctx, _registry: &str, _repository: &str, _tag: &str) -> GhResult<String> {
        Err(GhError::sentinel(Sentinel::ImagesUnsupported))
    }

    /// `answerStats`: where the answers came from, for a client which tracks it.
    fn answer_stats(&self) -> OnlineAnswers {
        OnlineAnswers::default()
    }
}
