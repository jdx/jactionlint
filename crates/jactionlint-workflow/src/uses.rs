//! The parsed form of a `uses:` value (uses.go), for the `uses:` of a step (an action) and of a job (a reusable
//! workflow). jactionlint-config re-exports it for the `uses` of `ignores`, and the rules read every `uses:` through
//! it.

use std::fmt;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};

use crate::gopath;

/// `selfRepositoryUsesPrefix`: `$/path` names a path in the repository which runs the workflow at the commit which
/// runs it, like `./path`. It carries no `@ref`.
pub const SELF_REPOSITORY_USES_PREFIX: &str = "$/";

/// `canonLocalUsesSpec`: the canonical `./{path}` form of a `uses:` value which names an action or a reusable workflow
/// of the repository of the workflow (`./x` or `$/x`), or `None` when it is not such a value. The metadata caches
/// are keyed by this form, so that both spellings find the same entry.
pub fn canon_local_uses_spec(spec: &str) -> Option<String> {
    if spec.starts_with("./") {
        return Some(spec.to_string());
    }
    spec.strip_prefix(SELF_REPOSITORY_USES_PREFIX).map(|p| format!("./{p}"))
}

/// `selfRepositoryProblem`: what is wrong with a self-repository reference (`$/path`) in a way that does not depend on
/// the files of the repository, or "" when the value is not such a reference or nothing is wrong.
pub fn self_repository_problem(spec: &str) -> String {
    let Some(rest) = spec.strip_prefix(SELF_REPOSITORY_USES_PREFIX) else { return String::new() };
    if rest.contains('@') {
        return format!(
            "{} has an \"@ref\" suffix, which a self-repository reference cannot have because \"$/\" always refers to the commit that runs the workflow. remove the suffix",
            go_quote(spec)
        );
    }
    let c = gopath::clean(rest);
    if c == ".." || c.starts_with("../") {
        return format!(
            "{} leaves the repository, but a self-repository reference names a path in the repository that runs the workflow",
            go_quote(spec)
        );
    }
    String::new()
}

/// What a `uses:` value refers to (`UsesKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsesKind {
    /// A value that follows none of the accepted formats. [`UsesRef::problem`] says why.
    #[default]
    Invalid,
    /// A repository action: `{owner}/{repo}[/{subpath}]@{ref}`.
    Action,
    /// A repository workflow: `{owner}/{repo}/{path}.yml@{ref}`.
    ReusableWorkflow,
    /// A container image: `docker://{image}[:{tag}][@{digest}]`.
    Docker,
    /// A path in the repository of the workflow: `./{path}` or `$/{path}`.
    Local,
}

impl fmt::Display for UsesKind {
    /// The name of the kind as used in messages (`String`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UsesKind::Action => "action",
            UsesKind::ReusableWorkflow => "reusable-workflow",
            UsesKind::Docker => "docker",
            UsesKind::Local => "local",
            UsesKind::Invalid => "invalid",
        })
    }
}

/// The kind of the `@{ref}` part of a repository `uses:` value (`RefKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefKind {
    /// No ref at all (local paths, a missing `@`, or a Docker image without a digest).
    #[default]
    None,
    /// A full-length commit SHA: 40 hex digits, or 64 for a repository with the SHA-256 object format.
    FullSha,
    /// An abbreviated commit SHA (7 to 39 hex digits). It is a heuristic: GitHub cannot tell it from a branch or a
    /// tag that happens to be spelled in hex.
    ShortSha,
    /// Looks like a version: v1, v1.2, 1.2.3, v1.2.3-rc.1.
    SemverTag,
    /// Any other tag or branch name, or a ref containing an expression.
    Other,
    /// A Docker content digest: `sha256:{64 hex digits}`.
    Digest,
}

impl fmt::Display for RefKind {
    /// The name of the ref kind as used in messages (`String`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RefKind::FullSha => "full-sha",
            RefKind::ShortSha => "short-sha",
            RefKind::SemverTag => "semver-tag",
            RefKind::Other => "other-tag-or-branch",
            RefKind::Digest => "digest",
            RefKind::None => "none",
        })
    }
}

/// `usesProblemRefMissing`. It is also what the "invalid-uses" rule reports.
pub const USES_PROBLEM_REF_MISSING: &str = "ref is missing";
/// `usesProblemOwnerMissing`. It is also what the "invalid-uses" rule reports.
pub const USES_PROBLEM_OWNER_MISSING: &str = "owner is missing";
/// `usesProblemEmptyPart`.
pub const USES_PROBLEM_EMPTY_PART: &str = "owner and repo and ref should not be empty";

/// The parsed form of a `uses:` value (`UsesRef`), from [`UsesRef::parse`]. The fields which do not apply to the kind
/// are empty.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsesRef {
    /// The value exactly as given.
    pub raw: String,
    pub kind: UsesKind,
    /// Why the kind is [`UsesKind::Invalid`]. Empty otherwise.
    pub problem: &'static str,
    /// The value contains a `${{ }}` expression. It is still split on a best-effort basis but cannot be judged.
    pub dynamic: bool,
    /// Set for actions and reusable workflows (and best effort for invalid values), in the case they were written in.
    pub owner: String,
    pub repo: String,
    /// Everything after `{owner}/{repo}/`, with its trailing slashes.
    pub subpath: String,
    /// What follows the first `@` (`Ref`). [`UsesRef::has_ref`] tells an absent ref from an empty one.
    pub reference: String,
    pub has_ref: bool,
    pub ref_kind: RefKind,
    /// The canonical `./{path}` form of a local value.
    pub path: String,
    /// The image of a Docker value, without the `docker://` scheme, the tag and the digest. It keeps a registry host
    /// and port (`localhost:5000/img`).
    pub image: String,
    pub tag: String,
    /// The part after `@` of a Docker value, such as `sha256:...`.
    pub digest: String,
    /// Tells an absent tag from an empty one (`docker://img:`).
    pub has_tag: bool,
}

impl UsesRef {
    /// `ParseUses`: parses the value of a `uses:` key. It never fails: a value that is not understood comes back as
    /// [`UsesKind::Invalid`] with [`UsesRef::problem`] set, and as much of it as could be split is filled in.
    pub fn parse(spec: &str) -> UsesRef {
        let mut u = UsesRef { raw: spec.to_string(), dynamic: spec.contains("${{"), ..Default::default() };
        if let Some(p) = canon_local_uses_spec(spec) {
            u.kind = UsesKind::Local;
            u.path = p;
            return u;
        }
        if let Some(rest) = spec.strip_prefix("docker://") {
            u.parse_docker(rest);
            return u;
        }
        let mut s = spec;
        if let Some(i) = s.find('@') {
            u.reference = s[i + 1..].to_string();
            u.has_ref = true;
            s = &s[..i];
        }
        u.ref_kind = classify_ref(&u.reference, u.has_ref, u.dynamic);
        let slash = s.find('/');
        if let Some(i) = slash {
            u.owner = s[..i].to_string();
            let rest = &s[i + 1..];
            match rest.find('/') {
                Some(j) => {
                    u.repo = rest[..j].to_string();
                    u.subpath = rest[j + 1..].to_string();
                }
                None => u.repo = rest.to_string(),
            }
        }
        if !u.has_ref {
            u.problem = USES_PROBLEM_REF_MISSING;
        } else if slash.is_none() {
            u.problem = USES_PROBLEM_OWNER_MISSING;
        } else if u.owner.is_empty() || u.repo.is_empty() || u.reference.is_empty() {
            u.problem = USES_PROBLEM_EMPTY_PART;
        } else if is_workflow_file_path(&u.subpath) {
            u.kind = UsesKind::ReusableWorkflow;
        } else {
            u.kind = UsesKind::Action;
        }
        u
    }

    fn parse_docker(&mut self, rest: &str) {
        self.kind = UsesKind::Docker;
        let mut name = rest;
        if let Some(i) = name.find('@') {
            self.digest = name[i + 1..].to_string();
            name = &name[..i];
        }
        // A ':' is a tag separator only after the last '/', otherwise it is a registry port.
        if let Some(i) = name.rfind(':')
            && name.rfind('/').is_none_or(|s| i > s)
        {
            self.tag = name[i + 1..].to_string();
            self.has_tag = true;
            name = &name[..i];
        }
        self.image = name.to_string();
        if is_sha256_digest(&self.digest) {
            self.ref_kind = RefKind::Digest;
        }
        if self.image.is_empty() {
            self.kind = UsesKind::Invalid;
            self.problem = "image is missing";
        }
    }

    /// `IsPinned`: the reference is immutable: a full commit SHA for repository actions and reusable workflows, a
    /// sha256 digest for Docker images. Local references are always pinned since they are resolved at the running
    /// commit. Invalid and dynamic values are not.
    pub fn is_pinned(&self) -> bool {
        if self.dynamic {
            return false;
        }
        match self.kind {
            UsesKind::Local => true,
            UsesKind::Action | UsesKind::ReusableWorkflow => self.ref_kind == RefKind::FullSha,
            UsesKind::Docker => self.ref_kind == RefKind::Digest,
            UsesKind::Invalid => false,
        }
    }

    /// `IsRepo`: the reference points into a GitHub repository (an action or a reusable workflow).
    pub fn is_repo(&self) -> bool {
        matches!(self.kind, UsesKind::Action | UsesKind::ReusableWorkflow)
    }

    /// `SameRepo`: both references point into the same GitHub repository. Owner and repository names are compared
    /// without regard to case, as GitHub does.
    pub fn same_repo(&self, other: Option<&UsesRef>) -> bool {
        other.is_some_and(|o| {
            self.is_repo() && o.is_repo() && go_equal_fold(&self.owner, &o.owner) && go_equal_fold(&self.repo, &o.repo)
        })
    }

    /// `CanonicalName`: the reference without its ref, normalized for comparison and lookup: `owner/repo[/subpath]`
    /// with owner and repo lowercased and trailing slashes dropped, the image of a Docker image, the `./{path}` form
    /// of a local path. "" for an invalid value.
    pub fn canonical_name(&self) -> String {
        match self.kind {
            UsesKind::Action | UsesKind::ReusableWorkflow => {
                let mut n = format!("{}/{}", go_to_lower(&self.owner), go_to_lower(&self.repo));
                let p = self.subpath.trim_end_matches('/');
                if !p.is_empty() {
                    n.push('/');
                    n.push_str(p);
                }
                n
            }
            UsesKind::Docker => self.image.clone(),
            UsesKind::Local => self.path.clone(),
            UsesKind::Invalid => String::new(),
        }
    }

    /// `isLocalWorkflowCall`: the value is a well-formed local reusable workflow call: a local path with no ref.
    pub fn is_local_workflow_call(&self) -> bool {
        if self.kind != UsesKind::Local {
            return false;
        }
        let p = self.path.strip_prefix("./").unwrap_or(&self.path);
        // strings.IndexByte(p, '@') <= 0: no '@', or one at the start
        p.find('@').is_none_or(|i| i == 0) && !p.is_empty()
    }

    /// `isRepoWorkflowCall`: the value is `{owner}/{repo}/{path}@{ref}`. Unlike the kind it does not insist that the
    /// path is a YAML file; the workflow call rule has always accepted any path.
    pub fn is_repo_workflow_call(&self) -> bool {
        self.is_repo() && !self.subpath.is_empty() && !self.owner.starts_with('.')
    }

    /// `isRepoAction` (rule_posture_helpers.go): the reference is the repository action with the canonical name
    /// `owner/repo[/subpath]` (lower case), whatever its ref.
    pub fn is_repo_action(&self, name: &str) -> bool {
        self.kind == UsesKind::Action && self.canonical_name() == name
    }
}

/// `isWorkflowFilePath`.
pub fn is_workflow_file_path(p: &str) -> bool {
    let p = go_to_lower(p);
    p.ends_with(".yml") || p.ends_with(".yaml")
}

/// `isSHA256Digest`.
pub fn is_sha256_digest(d: &str) -> bool {
    let d = go_to_lower(d);
    d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && is_hex(h))
}

/// `isHex`: every byte is a hexadecimal digit (true for "").
pub fn is_hex(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// `semverTagRegex`: `^v?[0-9]+(\.[0-9]+){0,2}([-+][0-9A-Za-z.+-]+)?$`.
pub fn is_semver_tag(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'v'));
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };
    if !digits(&mut i) {
        return false;
    }
    for _ in 0..2 {
        if i < b.len() && b[i] == b'.' {
            let save = i;
            i += 1;
            if !digits(&mut i) {
                i = save;
                break;
            }
        } else {
            break;
        }
    }
    if i == b.len() {
        return true;
    }
    if b[i] != b'-' && b[i] != b'+' {
        return false;
    }
    i += 1;
    i < b.len() && b[i..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
}

/// `classifyRef`.
pub fn classify_ref(r: &str, has: bool, dynamic: bool) -> RefKind {
    if !has {
        RefKind::None
    } else if dynamic {
        RefKind::Other
    } else if (r.len() == 40 || r.len() == 64) && is_hex(r) {
        RefKind::FullSha
    } else if r.len() >= 7 && r.len() < 40 && is_hex(r) {
        RefKind::ShortSha
    } else if is_semver_tag(r) {
        RefKind::SemverTag
    } else {
        RefKind::Other
    }
}

#[cfg(test)]
mod tests;
