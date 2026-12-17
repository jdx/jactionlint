//! The metadata of actions and reusable workflows of other repositories, read from GitHub with the online checks
//! (`RemoteAction` and `RemoteWorkflow` of online_remote_action.go, `remoteActionLookup` of rule_action.go and
//! `remoteWorkflowLookup` of rule_workflow_call.go), so that the checks of the inputs, secrets and outputs run on any
//! action and reusable workflow the way they run on a local one.
//!
//! The session of jactionlint-github reads the files; the metadata is decoded here, where its types are, and cached
//! for the run in an extension of the session ([`OnlineSession::ext`]).

use std::sync::Arc;

use jactionlint_github::memo::Memo;
use jactionlint_github::session::{FailureKind, RepoKey, normalize_file_ref};
use jactionlint_github::{GhError, GhResult, OnlineSession, Sentinel};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef, is_workflow_file_path};

use crate::support::action_metadata::{ActionMetadata, decode_action_metadata};
use crate::support::github::{valid_git_ref_name, valid_github_owner, valid_github_repo, valid_repo_file_path};
use crate::support::reusable_workflow::{ReusableWorkflowMetadata, parse_reusable_workflow_metadata};

/// `actionMetadataFiles`: the names of the file of an action, in the order the runner looks for them.
pub const ACTION_METADATA_FILES: &[&str] = &["action.yml", "action.yaml"];

/// The key of a remote file: the repository, the path (or subpath) and the ref.
type RemoteKey = (RepoKey, String, String);

/// The answers of a run about remote actions and workflows (`actions` and `workflows` of the session of v2).
#[derive(Default)]
struct RemoteMetadata {
    actions: Memo<RemoteKey, GhResult<Option<Arc<ActionMetadata>>>>,
    workflows: Memo<RemoteKey, GhResult<Option<Arc<ReusableWorkflowMetadata>>>>,
}

/// `RemoteAction`: the metadata of the action owner/repo[/subpath] at the ref, read from its action.yml (or
/// action.yaml) on GitHub. It is `None` when the action has no metadata file there. The error says why the metadata
/// could not be read: the lookup failed, or the file is not valid metadata. The lookup is made once for the run.
pub fn remote_action(
    s: &OnlineSession,
    owner: &str,
    repo: &str,
    subpath: &str,
    git_ref: &str,
) -> GhResult<Option<Arc<ActionMetadata>>> {
    if !s.allows(owner, repo) {
        return Err(GhError::sentinel(Sentinel::Excluded));
    }
    if !s.client().supports(jactionlint_github::Capability::Files) {
        return Err(GhError::sentinel(Sentinel::NoFiles));
    }
    let subpath = subpath.trim_matches('/');
    let git_ref = normalize_file_ref(git_ref);
    let cache = s.ext::<RemoteMetadata>();
    cache.actions.get((RepoKey::new(owner, repo), subpath.to_string(), git_ref.clone()), || {
        let mut spec = format!("{owner}/{repo}");
        if !subpath.is_empty() {
            spec = format!("{spec}/{subpath}");
        }
        spec = format!("{spec}@{git_ref}");
        for name in ACTION_METADATA_FILES {
            let path = if subpath.is_empty() { name.to_string() } else { format!("{subpath}/{name}") };
            let f = s.file(owner, repo, &git_ref, &path)?;
            if !f.found {
                continue;
            }
            return match decode_action_metadata(&f.content, true) {
                Ok(m) => Ok(Some(Arc::new(m))),
                Err(e) => {
                    // The file is there but jactionlint cannot use it: the checks which need it did not run
                    let err = GhError::msg(format!("the {name} of {spec} is not valid action metadata: {e}"));
                    s.failed(FailureKind::Other, &format!("the {name} of {spec}"), &err);
                    Err(err)
                }
            };
        }
        let missing = GhError::with(format!("{spec} has no action.yml or action.yaml"), Sentinel::NotFound);
        s.note_missing(&format!("the action.yml of {spec}"), &missing);
        Ok(None)
    })
}

/// `RemoteWorkflow`: what a reusable workflow of another repository declares under `on.workflow_call` and the
/// permissions of its jobs, read from the file at path at the ref on GitHub. It is `None` when GitHub has no such
/// file. Like [`remote_action`], it is looked up once per run.
pub fn remote_workflow(
    s: &OnlineSession,
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: &str,
) -> GhResult<Option<Arc<ReusableWorkflowMetadata>>> {
    if !s.allows(owner, repo) {
        return Err(GhError::sentinel(Sentinel::Excluded));
    }
    if !s.client().supports(jactionlint_github::Capability::Files) {
        return Err(GhError::sentinel(Sentinel::NoFiles));
    }
    let path = path.trim_matches('/');
    let git_ref = normalize_file_ref(git_ref);
    let cache = s.ext::<RemoteMetadata>();
    cache.workflows.get((RepoKey::new(owner, repo), path.to_string(), git_ref.clone()), || {
        let spec = format!("{owner}/{repo}/{path}@{git_ref}");
        let f = s.file(owner, repo, &git_ref, path)?;
        if !f.found {
            s.note_missing(&format!("the reusable workflow {spec}"), &GhError::with(spec.clone(), Sentinel::NotFound));
            return Ok(None);
        }
        match parse_reusable_workflow_metadata(&f.content) {
            Ok(m) => Ok(Some(Arc::new(m))),
            Err(e) => {
                // The file is there but jactionlint cannot use it: the checks which need it did not run
                let err = GhError::msg(format!(
                    "{spec} is not a reusable workflow jactionlint can read: {}",
                    e.replace('\n', " ")
                ));
                s.failed(FailureKind::Other, &format!("the reusable workflow {spec}"), &err);
                Err(err)
            }
        }
    })
}

/// `remoteActionLookup`: whether the metadata of the action can be read from GitHub. Only plain names are looked
/// up, so a value can never change the path of the request.
pub fn remote_action_lookup(r: &UsesRef) -> bool {
    if r.kind != UsesKind::Action || r.dynamic || !r.has_ref || r.ref_kind == RefKind::ShortSha {
        return false;
    }
    if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
        return false;
    }
    r.subpath.is_empty() || valid_repo_file_path(r.subpath.trim_matches('/'))
}

/// `remoteWorkflowLookup`: whether the reusable workflow of the call can be read from GitHub.
pub fn remote_workflow_lookup(r: &UsesRef) -> bool {
    if !r.is_repo_workflow_call() || r.dynamic || !r.has_ref || r.ref_kind == RefKind::ShortSha {
        return false;
    }
    if !valid_github_owner(&r.owner) || !valid_github_repo(&r.repo) || !valid_git_ref_name(&r.reference) {
        return false;
    }
    is_workflow_file_path(&r.subpath) && valid_repo_file_path(&r.subpath)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_github::FixtureGitHubClient;
    use jactionlint_github::session::SessionOptions;

    fn session() -> OnlineSession {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/online/github.json");
        let c = FixtureGitHubClient::new(&std::fs::read(p).unwrap()).unwrap();
        OnlineSession::new(Arc::new(c), SessionOptions::default())
    }

    #[test]
    fn remote_workflows_and_actions() {
        let s = session();
        let m = remote_workflow(&s, "example", "workflows", ".github/workflows/ci.yml", "v1").unwrap();
        assert!(m.is_some());
        assert!(remote_workflow(&s, "example", "workflows", ".github/workflows/gone.yml", "v1").unwrap().is_none());
        let e = remote_workflow(&s, "example", "workflows", ".github/workflows/not-reusable.yml", "v1").unwrap_err();
        assert!(e.to_string().contains("is not a reusable workflow jactionlint can read"), "{e}");
        let e = remote_action(&s, "example", "broken-metadata", "", "v1").unwrap_err();
        assert!(e.to_string().starts_with("the action.yml of example/broken-metadata@v1 is not valid action metadata"));
        // The not found and the two invalid files were counted
        assert_eq!(s.skipped_lookups(), 3);
        assert!(remote_action_lookup(&UsesRef::parse("o/r/sub@v1")));
        assert!(!remote_action_lookup(&UsesRef::parse("o/r@abc1234")));
        assert!(remote_workflow_lookup(&UsesRef::parse("o/r/.github/workflows/x.yml@v1")));
    }

    /// `TestRemoteActionLookupAcceptsOnlyPlainNames`.
    #[test]
    fn remote_action_lookup_accepts_only_plain_names() {
        let sha = format!("o/r@{}", "a".repeat(40));
        for (uses, want) in [
            ("o/r@v1", true),
            ("o/r/sub@v1", true),
            ("o/r/sub/dir/@main", true),
            ("o/r.x/.github/a@v1.2.3", true),
            (sha.as_str(), true),
            ("o/r@feature/x", true),
            ("o/r@abcdef1", false),
            ("o/r/a b@v1", false),
            ("o/r/..@v1", false),
            ("o/r/a/../b@v1", false),
            ("o/r@v1..2", false),
            ("o/r@${{ x }}", false),
            ("./o", false),
            ("docker://o:1", false),
            ("o/r/x.yml@v1", false), // a workflow, not an action
            ("-o/r@v1", false),
            ("o/r@", false),
        ] {
            assert_eq!(remote_action_lookup(&UsesRef::parse(uses)), want, "{uses}");
        }
    }

    /// The cases of `TestRemoteWorkflowIsNotLookedUpWhenThereIsNothingToCheckAgainst`, on the lookup itself.
    #[test]
    fn remote_workflow_lookup_accepts_only_plain_names() {
        for (uses, want) in [
            ("o/w/.github/workflows/ci.yml@v1", true),
            ("o/w/.github/workflows/ci.yaml@main", true),
            ("./.github/workflows/ci.yml", false),
            ("$/.github/workflows/ci.yml", false),
            ("o/w/.github/workflows/ci.yml@${{ vars.REF }}", false),
            ("o/w/.github/workflows/${{ vars.F }}.yml@v1", false),
            ("o/w/.github/workflows/ci.yml@abcdef1", false),
            ("o/w/.github/workflows/ci.txt@v1", false),
            ("o/w/sub@v1", false),
            ("o/w/.github/work flows/ci.yml@v1", false),
            ("o/w/.github/../ci.yml@v1", false),
            ("o/w/.github/workflows/ci.yml", false),
            ("-o/w/.github/workflows/ci.yml@v1", false),
        ] {
            assert_eq!(remote_workflow_lookup(&UsesRef::parse(uses)), want, "{uses}");
        }
    }

    /// `TestDecodeActionMetadataLenient`: many actions write `type: string` in an input, which GitHub does not
    /// document. The metadata of another repository is read as far as it goes; the file of the repository being
    /// linted is still reported.
    #[test]
    fn decode_action_metadata_lenient() {
        let with_type = b"name: x\ninputs:\n  a:\n    type: string\n    required: true\n  b:\n    description: d\nruns:\n  using: node20\n  main: i.js\n";
        let e = decode_action_metadata(with_type, false).unwrap_err();
        assert!(e.contains("unexpected key \"type\""), "{e}");
        let m = decode_action_metadata(with_type, true).unwrap();
        assert_eq!(m.inputs().count(), 2);
        assert!(m.input("a").unwrap().required);
        assert_eq!(m.runs.using, "node20");
        for bad in ["inputs: [a]\n", "a: [\n", "name: x\ninputs:\n  a: 1\n", "outputs: [x]\n"] {
            assert!(decode_action_metadata(bad.as_bytes(), true).is_err(), "{bad:?}");
        }
    }
}
