//! The names of GitHub which the online checks would put in the path of a request (github_names.go), and the GitHub
//! repository of a clone (`githubRepositoryOf` of project.go). missing-version-comment, local-action-checkout and
//! environment-gate (untrusted) read them; the rule `action` and the online rules will.

use std::sync::LazyLock;

use jactionlint_config::gopath;
use regex::Regex;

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

/// `reGitHubRemote`, with Go's ASCII `\s`.
static GITHUB_REMOTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)github\.com[:/]+([^/\t\n\f\r ]+)/([^/\t\n\f\r ]+?)(?:\.git)?/?[\t\n\f\r ]*$").unwrap()
});

fn slug_of_remote(url: &str) -> Option<String> {
    let m = GITHUB_REMOTE_RE.captures(url)?;
    Some(format!("{}/{}", &m[1], &m[2]).to_lowercase())
}

/// `githubRepositoryFromGit`: [`github_repository_of`] for a clone whose .git is a file (a linked work tree, a
/// submodule), read with git itself. Unlike v2, the command has no timeout (v2 gives it 10 seconds).
fn github_repository_from_git(root: &str) -> String {
    match std::fs::metadata(gopath::join(&[root, ".git"])) {
        Ok(m) if !m.is_dir() => {}
        _ => return String::new(),
    }
    let Ok(out) = jactionlint_workflow::git::git_read_command(root, ["config", "--get", "remote.origin.url"])
        .and_then(|mut c| c.output())
    else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    slug_of_remote(String::from_utf8_lossy(&out.stdout).trim()).unwrap_or_default()
}

/// `githubRepositoryOf`: the "owner/repo" in lower case of the GitHub repository whose clone is at root, read from
/// the url of the remote "origin" in .git/config, and "" when there is none.
pub fn github_repository_of(root: &str) -> String {
    let Ok(b) = std::fs::read(gopath::join(&[root, ".git", "config"])) else {
        // A linked work tree and a submodule have a .git file, and the configuration is elsewhere: ask git
        return github_repository_from_git(root);
    };
    let mut in_origin = false;
    for line in String::from_utf8_lossy(&b).split('\n') {
        let line = line.trim();
        if line.starts_with('[') {
            in_origin = line.starts_with("[remote \"origin\"");
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && in_origin
            && k.trim() == "url"
            && let Some(s) = slug_of_remote(v.trim())
        {
            return s;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_github_owner("actions"));
        assert!(valid_github_owner("a-b-1"));
        assert!(!valid_github_owner("-a"));
        assert!(!valid_github_owner("a_b"));
        assert!(!valid_github_owner(&"a".repeat(40)));
        assert!(valid_github_repo("checkout.js_x-y"));
        assert!(!valid_github_repo(".."));
        assert!(!valid_github_repo("..x"));
        assert!(!valid_github_repo("."));
        assert!(valid_github_repo(".github"));
        assert!(valid_git_ref_name("v4.2.2"));
        assert!(valid_git_ref_name("release/1.x"));
        for bad in
            ["", "@", "/a", "a/", "a.", "a..b", "a//b", "a@{b", "a b", "a~b", "a%b", "a\u{1}b", ".a", "a/.b", "a.lock"]
        {
            assert!(!valid_git_ref_name(bad), "{bad:?}");
        }
        assert!(valid_git_sha("11bd71901bbe5b1630ceea73d27597364c9af683"));
        assert!(!valid_git_sha("11bd719"));
        assert!(valid_repo_file_path("a/b.yml"));
        assert!(!valid_repo_file_path("a//b"));
        assert!(!valid_repo_file_path("a/../b"));
    }

    #[test]
    fn repository_of_a_clone() {
        let dir = std::env::temp_dir().join(format!("jal-github-repo-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(
            dir.join(".git/config"),
            "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = https://github.com/x/y\n[remote \"origin\"]\n\turl = git@github.com:Owner/Repo.git\n",
        )
        .unwrap();
        assert_eq!(github_repository_of(&dir.to_string_lossy()), "owner/repo");
        std::fs::write(dir.join(".git/config"), "[remote \"origin\"]\n\turl = https://gitlab.com/a/b\n").unwrap();
        assert_eq!(github_repository_of(&dir.to_string_lossy()), "");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(github_repository_of(&dir.to_string_lossy()), "");
    }
}
