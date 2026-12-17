//! The fixture client (github_fixture.go, registry_fixture.go and the fixture parts of github_environment_client.go,
//! github_owner.go, github_release.go, github_release_date.go and github_runs.go): a [`GitHubClient`] which serves
//! recorded data, so that the tests of the online rules need no network and see the same data every time
//! (testdata/online/github.json).
//!
//! `RecordingGitHubClient`, which wraps a real client to write such a file, is not ported: the fixtures of v2 are the
//! fixtures of the port.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint_core::gofmt::go_quote;
use serde::Deserialize;

use crate::client::{
    Capability, CompareStatus, Ctx, GitHubAdvisory, GitHubBranchList, GitHubClient, GitHubEnvironment, GitHubOwner,
    GitHubRelease, GitHubReleaseDate, GitHubRepo, GitHubRunJobs, GitHubTagList, GitHubWorkflowRun, RefNamespace,
};
use crate::error::{GhError, GhResult, Sentinel};

/// `gitHubFixtures`: the file format, plain JSON organized by repository.
#[derive(Debug, Default, Deserialize)]
struct Fixtures {
    /// "owner/repo" in lower case.
    #[serde(default)]
    repos: HashMap<String, FixtureRepo>,
    /// "registry/repository:tag" to the digest, or "not-found".
    #[serde(default)]
    images: HashMap<String, String>,
    /// The login in lower case to whether it exists.
    #[serde(default)]
    owners: HashMap<String, bool>,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureRepo {
    #[serde(default)]
    missing: bool,
    repo: Option<GitHubRepo>,
    tags: Option<GitHubTagList>,
    branches: Option<GitHubBranchList>,
    #[serde(default)]
    refs: HashMap<String, FixtureRef>,
    #[serde(default)]
    compare: HashMap<String, String>,
    advisories: Option<FixtureAdvisories>,
    #[serde(default)]
    files: HashMap<String, FixtureFile>,
    #[serde(default)]
    releases: HashMap<String, FixtureRelease>,
    #[serde(default)]
    release_dates: HashMap<String, GitHubReleaseDate>,
    #[serde(default)]
    environments: HashMap<String, FixtureEnvironment>,
    #[serde(default)]
    workflow_runs: BTreeMap<String, FixtureRuns>,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureFile {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    content: String,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureRef {
    #[serde(default)]
    sha: String,
    #[serde(default)]
    found: bool,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureAdvisories {
    #[serde(default)]
    list: Vec<GitHubAdvisory>,
    #[serde(default)]
    packages: HashMap<String, Vec<GitHubAdvisory>>,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureRelease {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    immutable: bool,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureEnvironment {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    required_reviewers: bool,
}

#[derive(Debug, Default, Deserialize)]
struct FixtureRuns {
    #[serde(default)]
    runs: Vec<GitHubWorkflowRun>,
    #[serde(default)]
    jobs: HashMap<String, GitHubRunJobs>,
}

/// `fixtureCompareNotFound`.
const COMPARE_NOT_FOUND: &str = "not-found";
/// `fixtureNoImage`.
const NO_IMAGE: &str = "not-found";

fn key(owner: &str, repo: &str) -> String {
    format!("{owner}/{repo}").to_lowercase()
}

/// `FixtureGitHubClient`: serves recorded data. A call for data which was not recorded fails, so a test notices when
/// a rule starts asking for something new.
pub struct FixtureGitHubClient {
    data: Fixtures,
    calls: AtomicUsize,
}

impl FixtureGitHubClient {
    /// `NewFixtureGitHubClient`: parses the fixtures.
    pub fn new(data: &[u8]) -> Result<FixtureGitHubClient, String> {
        let data: Fixtures = serde_json::from_slice(data).map_err(|e| format!("invalid GitHub fixtures: {e}"))?;
        Ok(FixtureGitHubClient { data, calls: AtomicUsize::new(0) })
    }

    /// `Calls`: how many calls the client served.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn count(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    fn repo(&self, owner: &str, repo: &str, what: &str) -> GhResult<&FixtureRepo> {
        self.count();
        let Some(r) = self.data.repos.get(&key(owner, repo)) else {
            return Err(GhError::msg(format!("the GitHub fixtures have no data for {owner}/{repo} ({what})")));
        };
        if r.missing {
            return Err(GhError::with(format!("{owner}/{repo}"), Sentinel::NotFound));
        }
        Ok(r)
    }
}

impl GitHubClient for FixtureGitHubClient {
    fn supports(&self, cap: Capability) -> bool {
        // Every optional interface of v2's fixture client but the list of advisories and the branch scan
        !matches!(cap, Capability::AdvisoryList | Capability::BranchScan | Capability::AnswerStats)
    }

    fn repository(&self, _: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        let r = self.repo(owner, repo, "repository")?;
        r.repo
            .clone()
            .ok_or_else(|| GhError::msg(format!("the GitHub fixtures have no repository data for {owner}/{repo}")))
    }

    fn tags(&self, _: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        let r = self.repo(owner, repo, "tags")?;
        r.tags.clone().ok_or_else(|| GhError::msg(format!("the GitHub fixtures have no tags for {owner}/{repo}")))
    }

    fn resolve_ref(&self, _: &Ctx, owner: &str, repo: &str, ns: RefNamespace, name: &str) -> GhResult<(String, bool)> {
        let r = self.repo(owner, repo, "ref")?;
        let Some(f) = r.refs.get(&format!("{}/{name}", ns.as_str())) else {
            return Err(GhError::msg(format!(
                "the GitHub fixtures have no ref {}/{name} for {owner}/{repo}",
                ns.as_str()
            )));
        };
        Ok((f.sha.clone(), f.found))
    }

    fn branches(&self, _: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        let r = self.repo(owner, repo, "branches")?;
        let Some(b) = &r.branches else {
            return Err(GhError::msg(format!("the GitHub fixtures have no branches for {owner}/{repo}")));
        };
        let mut cp = b.clone();
        if limit > 0 && cp.branches.len() > limit {
            cp.branches.truncate(limit);
            cp.truncated = true;
        }
        Ok(cp)
    }

    fn compare(&self, _: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        let r = self.repo(owner, repo, "compare")?;
        let Some(s) = r.compare.get(&format!("{base}...{head}")) else {
            return Err(GhError::msg(format!(
                "the GitHub fixtures have no comparison {base}...{head} for {owner}/{repo}"
            )));
        };
        if s == COMPARE_NOT_FOUND {
            return Err(GhError::with(format!("{base}...{head}"), Sentinel::NotFound));
        }
        // An unknown status is kept as it is by v2; no fixture has one
        CompareStatus::parse(s).ok_or_else(|| GhError::msg(format!("unknown comparison status {}", go_quote(s))))
    }

    fn file_content(&self, _: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
        self.count();
        let not_found = || GhError::with(format!("{owner}/{repo}: {path} at {git_ref}"), Sentinel::NotFound);
        let Some(r) = self.data.repos.get(&key(owner, repo)).filter(|r| !r.missing) else {
            return Err(not_found());
        };
        match r.files.get(&format!("{git_ref}:{path}")) {
            Some(f) if f.found => Ok(f.content.clone().into_bytes()),
            _ => Err(not_found()),
        }
    }

    fn advisories(&self, _: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        let r = self.repo(owner, repo, "advisories")?;
        let Some(a) = &r.advisories else {
            return Err(GhError::msg(format!("the GitHub fixtures have no advisories for {owner}/{repo}")));
        };
        Ok(a.list.clone())
    }

    fn advisories_for_packages(&self, ctx: &Ctx, packages: &[String]) -> GhResult<Vec<GitHubAdvisory>> {
        let mut ret = Vec::new();
        let mut seen = HashSet::new();
        for pkg in packages {
            let (owner, rest) = pkg.split_once('/').unwrap_or((pkg.as_str(), ""));
            let repo = rest.split_once('/').map_or(rest, |(r, _)| r);
            let mut list = self.advisories(ctx, owner, repo)?;
            if let Some(a) = self.data.repos.get(&key(owner, repo)).and_then(|r| r.advisories.as_ref())
                && let Some(l) = a.packages.get(&pkg.to_lowercase())
            {
                list = l.clone();
            }
            for a in list {
                if seen.insert(a.id.clone()) {
                    ret.push(a);
                }
            }
        }
        Ok(ret)
    }

    fn owner(&self, _: &Ctx, login: &str) -> GhResult<GitHubOwner> {
        self.count();
        match self.data.owners.get(&login.to_lowercase()) {
            None => Err(GhError::msg(format!("the GitHub fixtures have no owner {}", go_quote(login)))),
            Some(false) => Err(GhError::with(format!("owner {}", go_quote(login)), Sentinel::NotFound)),
            Some(true) => Ok(GitHubOwner { login: login.to_string(), kind: String::new() }),
        }
    }

    fn release(&self, _: &Ctx, owner: &str, repo: &str, tag: &str) -> GhResult<GitHubRelease> {
        let r = self.repo(owner, repo, "release")?;
        let Some(e) = r.releases.get(tag) else {
            return Err(GhError::msg(format!(
                "the GitHub fixtures have no release of the tag {} for {owner}/{repo}",
                go_quote(tag)
            )));
        };
        if !e.found {
            return Err(GhError::with(format!("release of {} of {owner}/{repo}", go_quote(tag)), Sentinel::NotFound));
        }
        Ok(GitHubRelease { tag: tag.to_string(), immutable: e.immutable, prerelease: e.prerelease })
    }

    fn release_date(&self, _: &Ctx, owner: &str, repo: &str, tag: &str, sha: &str) -> GhResult<GitHubReleaseDate> {
        let r = self.repo(owner, repo, "release date")?;
        let k = if tag.is_empty() { format!("commits/{}", sha.to_lowercase()) } else { format!("tags/{tag}") };
        r.release_dates
            .get(&k)
            .cloned()
            .ok_or_else(|| GhError::msg(format!("the GitHub fixtures have no release date for {owner}/{repo} {k}")))
    }

    fn environment(&self, _: &Ctx, owner: &str, repo: &str, name: &str) -> GhResult<GitHubEnvironment> {
        let r = self.repo(owner, repo, "environment")?;
        let Some(e) = r.environments.get(&name.to_lowercase()) else {
            return Err(GhError::msg(format!(
                "the GitHub fixtures have no environment {} for {owner}/{repo}",
                go_quote(name)
            )));
        };
        if !e.found {
            return Err(GhError::with(format!("environment {} of {owner}/{repo}", go_quote(name)), Sentinel::NotFound));
        }
        Ok(GitHubEnvironment { name: name.to_string(), required_reviewers: e.required_reviewers })
    }

    fn workflow_runs(
        &self,
        _: &Ctx,
        owner: &str,
        repo: &str,
        workflow_file: &str,
        limit: usize,
    ) -> GhResult<Vec<GitHubWorkflowRun>> {
        let r = self.repo(owner, repo, "workflow runs")?;
        let Some(fr) = r.workflow_runs.get(workflow_file) else {
            return Err(GhError::with(
                format!("workflow {} of {owner}/{repo}", go_quote(workflow_file)),
                Sentinel::NotFound,
            ));
        };
        let mut runs = fr.runs.clone();
        if limit > 0 && runs.len() > limit {
            runs.truncate(limit);
        }
        Ok(runs)
    }

    fn run_jobs(&self, _: &Ctx, owner: &str, repo: &str, run_id: i64) -> GhResult<GitHubRunJobs> {
        let r = self.repo(owner, repo, "jobs of a run")?;
        let id = run_id.to_string();
        for fr in r.workflow_runs.values() {
            if let Some(j) = fr.jobs.get(&id) {
                return Ok(j.clone());
            }
        }
        Err(GhError::with(format!("run {run_id} of {owner}/{repo}"), Sentinel::NotFound))
    }

    fn image_digest(&self, _: &Ctx, registry: &str, repository: &str, tag: &str) -> GhResult<String> {
        self.count();
        let k = format!("{registry}/{repository}:{tag}");
        match self.data.images.get(&k) {
            None => Err(GhError::msg(format!("the GitHub fixtures have no image {k}"))),
            Some(d) if d == NO_IMAGE => Err(GhError::with(k, Sentinel::ImageNotFound)),
            Some(d) => Ok(d.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> FixtureGitHubClient {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/online/github.json");
        FixtureGitHubClient::new(&std::fs::read(p).unwrap()).unwrap()
    }

    #[test]
    fn serves_the_testdata() {
        let c = fixture();
        let ctx = Ctx::new();
        let r = c.repository(&ctx, "actions", "checkout").unwrap();
        assert_eq!(r.default_branch, "main");
        assert!(c.tags(&ctx, "actions", "checkout").unwrap().tags.iter().any(|t| t.name == "v4"));
        let e = c.repository(&ctx, "example", "forgotten").unwrap_err();
        assert!(e.is_not_found(), "{e}");
        assert_eq!(e.to_string(), "example/forgotten: not found on GitHub");
        let e = c.repository(&ctx, "nobody", "nothing").unwrap_err();
        assert!(!e.is_not_found());
        assert!(c.calls() >= 4);
    }
}
