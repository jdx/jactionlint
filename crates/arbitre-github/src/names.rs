//! The names of GitHub which the online checks put in the path of a request (github_names.go). A name which is not
//! valid is never looked up, so a value of a workflow can never change the path of a request.

const MAX_GITHUB_OWNER_LEN: usize = 39;
const MAX_GITHUB_REPO_LEN: usize = 100;
const MAX_GITHUB_REF_LEN: usize = 255;
const MAX_GITHUB_FILE_PATH_LEN: usize = 255;

/// `validGitHubOwner`: a GitHub user or organization name: letters, digits and hyphens, at most 39 characters, no
/// leading or trailing hyphen.
pub fn valid_github_owner(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_GITHUB_OWNER_LEN || s.starts_with('-') || s.ends_with('-') {
        return false;
    }
    s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// `validGitHubRepo`: a GitHub repository name: letters, digits, '.', '_' and '-', at most 100 characters. "." and
/// every name starting with ".." are refused.
pub fn valid_github_repo(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_GITHUB_REPO_LEN || s == "." || s.starts_with("..") {
        return false;
    }
    s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

/// `validGitRefName`: a branch or tag name by the rules of `git check-ref-format`, without '%' and control
/// characters.
pub fn valid_git_ref_name(s: &str) -> bool {
    if s.is_empty()
        || s.len() > MAX_GITHUB_REF_LEN
        || s == "@"
        || s.starts_with('/')
        || s.ends_with('/')
        || s.ends_with('.')
        || s.contains("..")
        || s.contains("//")
        || s.contains("@{")
    {
        return false;
    }
    if s.chars().any(|r| r == ' ' || r == '\u{7f}' || r.is_control() || "~^:?*[\\%".contains(r)) {
        return false;
    }
    s.split('/').all(|c| !c.starts_with('.') && !c.ends_with(".lock"))
}

/// `validGitSHA`: a full commit SHA (SHA-1 or SHA-256), in either case.
pub fn valid_git_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// `validRepoFilePath`: the path of a file of a repository as the online checks look it up: slash separated
/// segments of letters, digits, '.', '_' and '-', none of them empty, "." or "..".
pub fn valid_repo_file_path(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_GITHUB_FILE_PATH_LEN {
        return false;
    }
    s.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    })
}
