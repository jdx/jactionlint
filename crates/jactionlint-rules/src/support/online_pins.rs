//! online_pins.go: what an action pinned to a commit pulls in by a name which can move (`PinProblems`), for
//! unpinnable-action. The answers are cached for the run in an extension of the session ([`OnlineSession::ext`]), as
//! the `pins` memo of the session of v2.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use jactionlint_config::construct::Any;
use jactionlint_core::gofmt::go_quote;
use jactionlint_github::memo::Memo;
use jactionlint_github::session::{RepoKey, normalize_file_ref};
use jactionlint_github::{GhResult, OnlineSession};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};

use crate::support::online::{remote_action, remote_action_lookup};

/// `maxTransitivePinDepth`: how far pinned actions are followed: the steps of the action a workflow uses (depth 1)
/// and the steps of the commit-pinned actions those steps use (depth 2). A deeper chain is not read.
pub const MAX_TRANSITIVE_PIN_DEPTH: usize = 2;

/// `pinProblemKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PinProblemKind {
    /// `pinStepAction`: a composite step which uses an action by a ref which is not a commit SHA.
    StepAction,
    /// `pinStepImage`: a composite step which uses a Docker image without a digest.
    StepImage,
    /// `pinImage`: the Docker image without a digest which a Docker action runs.
    Image,
}

/// `pinProblem`: a dependency which a pinned action pulls in by a name that can move.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PinProblem {
    pub kind: PinProblemKind,
    /// The `uses:` value of the step, or the image of the action.
    pub target: String,
    /// The commit-pinned action which has the dependency, when it is not the pinned action itself but one that it
    /// uses.
    pub holder: String,
}

impl fmt::Display for PinProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NO_SHA: &str = "a ref which can move and not a commit SHA";
        const NO_DIGEST: &str = "a tag and not a digest";
        let target = go_quote(&self.target);
        if self.holder.is_empty() {
            return match self.kind {
                PinProblemKind::StepAction => write!(f, "a composite step uses {target}, {NO_SHA}"),
                PinProblemKind::StepImage => {
                    write!(f, "a composite step uses the Docker image {target}, {NO_DIGEST}")
                }
                PinProblemKind::Image => write!(f, "it runs the Docker image {target}, {NO_DIGEST}"),
            };
        }
        let holder = go_quote(&self.holder);
        match self.kind {
            PinProblemKind::StepAction => {
                write!(f, "{holder}, which it uses, has a composite step which uses {target}, {NO_SHA}")
            }
            PinProblemKind::StepImage => write!(
                f,
                "{holder}, which it uses, has a composite step which uses the Docker image {target}, {NO_DIGEST}"
            ),
            PinProblemKind::Image => write!(f, "{holder}, which it uses, runs the Docker image {target}, {NO_DIGEST}"),
        }
    }
}

/// `pinProblemsKey`: the repository, the subpath and the commit.
type PinKey = (RepoKey, String, String);

/// The `pins` memo of the session of v2.
#[derive(Default)]
struct PinCache {
    pins: Memo<PinKey, GhResult<Arc<Vec<PinProblem>>>>,
}

/// `PinProblems`: reads the action owner/repo[/subpath] at the commit and tells what it pulls in by a name that can
/// move: a composite step which uses an action by a tag or a branch, or a Docker image by a tag, and the image of a
/// Docker action. The commit-pinned actions which its steps use are read too, to the depth of
/// [`MAX_TRANSITIVE_PIN_DEPTH`], once each (an action which uses itself, directly or not, ends the walk). The result is
/// empty when the action pins everything it uses, or when its metadata is not known; the error says why the metadata
/// of the action could not be read. The metadata of a nested action which cannot be read is skipped, and counted as a
/// skipped lookup by the session.
///
/// The Dockerfile of a Docker action which builds its image is not read.
pub fn pin_problems(
    s: &OnlineSession,
    owner: &str,
    repo: &str,
    subpath: &str,
    sha: &str,
) -> GhResult<Arc<Vec<PinProblem>>> {
    let subpath = subpath.trim_matches('/');
    let sha = normalize_file_ref(sha);
    let cache = s.ext::<PinCache>();
    cache.pins.get((RepoKey::new(owner, repo), subpath.to_string(), sha.clone()), || {
        let mut w = PinWalk { s, max: MAX_TRANSITIVE_PIN_DEPTH, seen: HashSet::new() };
        let ps = w.walk(owner, repo, subpath, &sha, 1, "")?;
        Ok(Arc::new(unique_pin_problems(ps)))
    })
}

/// `uniquePinProblems`: drops the repeated problems. An action which several steps pin to the same commit is walked
/// for each of them, and a repeat must not use up the places of the dependencies a finding lists.
fn unique_pin_problems(ps: Vec<PinProblem>) -> Vec<PinProblem> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in ps {
        let k = PinProblem { kind: p.kind, target: p.target.clone(), holder: p.holder.to_lowercase() };
        if seen.insert(k) {
            out.push(p);
        }
    }
    out
}

/// `pinWalk`.
pub(crate) struct PinWalk<'a> {
    pub s: &'a OnlineSession,
    /// How many levels are read, see [`MAX_TRANSITIVE_PIN_DEPTH`].
    pub max: usize,
    /// The actions walked for the pinned action.
    pub seen: HashSet<String>,
}

/// `actionSpec`.
fn action_spec(owner: &str, repo: &str, subpath: &str, git_ref: &str) -> String {
    let mut spec = format!("{owner}/{repo}");
    if !subpath.is_empty() {
        spec.push('/');
        spec.push_str(subpath);
    }
    format!("{spec}@{git_ref}")
}

impl PinWalk<'_> {
    pub(crate) fn walk(
        &mut self,
        owner: &str,
        repo: &str,
        subpath: &str,
        sha: &str,
        depth: usize,
        holder: &str,
    ) -> GhResult<Vec<PinProblem>> {
        let key = action_spec(owner, repo, subpath, sha).to_lowercase();
        // An action is walked once for the pinned action, whichever way it is reached: its problems are listed once,
        // and a cycle ends
        if !self.seen.insert(key) {
            return Ok(Vec::new());
        }
        let Some(meta) = remote_action(self.s, owner, repo, subpath, sha)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let problem = |kind: PinProblemKind, target: &str| PinProblem {
            kind,
            target: target.to_string(),
            holder: holder.to_string(),
        };
        match meta.runs.using.as_str() {
            "docker" => {
                let img = &meta.runs.image;
                if !img.is_empty()
                    && let Some(r) = docker_image_ref(img)
                    && r.digest.is_empty()
                {
                    out.push(problem(PinProblemKind::Image, img));
                }
            }
            "composite" => {
                // steps_uses reads the steps of the parallel groups too
                let steps = meta.runs.steps.as_deref().unwrap_or_default();
                for spec in steps_uses(steps) {
                    if spec.is_empty() {
                        continue;
                    }
                    let u = UsesRef::parse(&spec);
                    if u.dynamic {
                        // Not known
                    } else if u.kind == UsesKind::Local {
                        // `./path` and `$/path` are looked up in the workspace of the job which runs the action, not in
                        // the repository of the action, so nothing about them can be read from it
                    } else if u.kind == UsesKind::Docker {
                        if u.digest.is_empty() {
                            out.push(problem(PinProblemKind::StepImage, &spec));
                        }
                    } else if u.kind == UsesKind::Action && u.ref_kind == RefKind::FullSha {
                        if depth >= self.max || !remote_action_lookup(&u) {
                            continue;
                        }
                        if let Ok(nested) = self.walk(&u.owner, &u.repo, &u.subpath, &u.reference, depth + 1, &u.raw) {
                            out.extend(nested);
                        }
                    } else if u.kind == UsesKind::Action {
                        out.push(problem(PinProblemKind::StepAction, &spec));
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

/// `stepsUses` (rule_ubuntu_slim_limits.go): the `uses` of the steps of a composite action as they were read from
/// action.yml, including the steps of `parallel:` groups, in the order they appear.
pub fn steps_uses(steps: &[Any]) -> Vec<String> {
    let mut ret = Vec::new();
    for raw in steps {
        let get = |key: &str| -> Option<&Any> {
            match raw {
                Any::StrMap(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                Any::NonStrMap(m) => m.iter().find(|(k, _)| matches!(k, Any::Str(k) if k == key)).map(|(_, v)| v),
                _ => None,
            }
        };
        if !matches!(raw, Any::StrMap(_) | Any::NonStrMap(_)) {
            continue;
        }
        if let Some(Any::Str(u)) = get("uses") {
            ret.push(u.clone());
        }
        if let Some(Any::Seq(group)) = get("parallel") {
            ret.extend(steps_uses(group));
        }
    }
    ret
}

/// `isImageOnDockerRegistry` (rule_action.go): the image is pulled from a registry, not built from a Dockerfile.
fn is_image_on_docker_registry(image: &str) -> bool {
    ["docker://", "gcr.io/", "pkg.dev/", "ghcr.io/", "docker.io/"].iter().any(|p| image.starts_with(p))
}

/// `dockerImageRef`: parses the value of `runs.image` of a Docker action which names an image of a registry:
/// "docker://img:tag", or a name which starts with a registry host the runner accepts without the scheme. A path (a
/// Dockerfile) is not one.
pub fn docker_image_ref(image: &str) -> Option<UsesRef> {
    if image.starts_with("docker://") {
        Some(UsesRef::parse(image))
    } else if is_image_on_docker_registry(image) {
        Some(UsesRef::parse(&format!("docker://{image}")))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use jactionlint_github::client::{
        CompareStatus, GitHubAdvisory, GitHubBranchList, GitHubRepo, GitHubTagList, RefNamespace,
    };
    use jactionlint_github::session::SessionOptions;
    use jactionlint_github::{Capability, Ctx, GhError, GitHubClient, Sentinel};

    use super::*;

    const SHA1: &str = "1111111111111111111111111111111111111111";

    /// `filesClient`: serves the action.yml files of the map and counts the lookups.
    struct Files {
        files: HashMap<String, String>,
        calls: AtomicUsize,
    }

    fn nothing<T>() -> GhResult<T> {
        Err(GhError::sentinel(Sentinel::NotFound))
    }

    impl GitHubClient for Files {
        fn repository(&self, _: &Ctx, _: &str, _: &str) -> GhResult<GitHubRepo> {
            nothing()
        }
        fn tags(&self, _: &Ctx, _: &str, _: &str) -> GhResult<GitHubTagList> {
            nothing()
        }
        fn resolve_ref(&self, _: &Ctx, _: &str, _: &str, _: RefNamespace, _: &str) -> GhResult<(String, bool)> {
            nothing()
        }
        fn branches(&self, _: &Ctx, _: &str, _: &str, _: usize) -> GhResult<GitHubBranchList> {
            nothing()
        }
        fn compare(&self, _: &Ctx, _: &str, _: &str, _: &str, _: &str) -> GhResult<CompareStatus> {
            nothing()
        }
        fn advisories(&self, _: &Ctx, _: &str, _: &str) -> GhResult<Vec<GitHubAdvisory>> {
            nothing()
        }
        fn supports(&self, cap: Capability) -> bool {
            cap == Capability::Files
        }
        fn file_content(&self, _: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let key = format!("{owner}/{repo}@{git_ref}:{path}");
            self.files.get(&key).map(|s| s.as_bytes().to_vec()).ok_or_else(|| GhError::with(key, Sentinel::NotFound))
        }
    }

    fn composite_of(steps: &[&str]) -> String {
        let steps: String = steps.iter().map(|s| format!("    - uses: {s}\n")).collect();
        format!(
            "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n{steps}    - run: echo\n      shell: bash\n"
        )
    }

    /// The second half of TestPinWalkIsDepthLimitedAndCycleSafe: without the depth limit a cycle still ends.
    #[test]
    fn a_cycle_ends() {
        let x = format!("o/x@{SHA1}");
        let y = format!("o/y@{SHA1}");
        let files = HashMap::from([
            (format!("{x}:action.yml"), composite_of(&[&y, "o/x@v1"])),
            (format!("{y}:action.yml"), composite_of(&[&x, "docker://alpine"])),
        ]);
        let c = Arc::new(Files { files, calls: AtomicUsize::new(0) });
        let s = OnlineSession::new(c.clone(), SessionOptions::default());
        let mut w = PinWalk { s: &s, max: 100, seen: HashSet::new() };
        let ps = w.walk("o", "x", "", SHA1, 1, "").unwrap();
        assert_eq!(ps.len(), 2, "{ps:?}");
        assert_eq!(c.calls.load(Ordering::SeqCst), 2, "lookups for a cycle of two");
    }

    #[test]
    fn steps_uses_reads_parallel_groups_and_maps_of_any_keys() {
        let steps = vec![
            Any::StrMap(vec![("uses".into(), Any::Str("a/b@v1".into()))]),
            Any::NonStrMap(vec![
                (Any::Int(1), Any::Str("ignored".into())),
                (
                    Any::Str("parallel".into()),
                    Any::Seq(vec![Any::StrMap(vec![("uses".into(), Any::Str("c/d@v2".into()))])]),
                ),
            ]),
            Any::Str("not a step".into()),
        ];
        assert_eq!(steps_uses(&steps), ["a/b@v1", "c/d@v2"]);
        assert!(docker_image_ref("Dockerfile").is_none());
        assert_eq!(docker_image_ref("ghcr.io/o/i:1").unwrap().tag, "1");
    }
}
