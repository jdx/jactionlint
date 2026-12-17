//! The names of GitHub which the online checks would put in the path of a request (github_names.go), and the GitHub
//! repository of a clone (`githubRepositoryOf` of project.go). missing-version-comment, local-action-checkout and
//! environment-gate (untrusted) read them; the rule `action` and the online rules will.

use std::sync::LazyLock;

use jactionlint_config::gopath;
use regex::Regex;

pub use jactionlint_github::names::{
    valid_git_ref_name, valid_git_sha, valid_github_owner, valid_github_repo, valid_repo_file_path,
};

/// `reGitHubRemote`, with Go's ASCII `\s`.
static GITHUB_REMOTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)github\.com[:/]+([^/\t\n\f\r ]+)/([^/\t\n\f\r ]+?)(?:\.git)?/?[\t\n\f\r ]*$").unwrap()
});

fn slug_of_remote(url: &str) -> Option<String> {
    let m = GITHUB_REMOTE_RE.captures(url)?;
    Some(format!("{}/{}", &m[1], &m[2]).to_lowercase())
}

/// `githubRepositoryFromGit`: [`github_repository_of`] for a clone whose .git is a file (a linked work tree, a
/// submodule), read with git itself. The command has 10 seconds, as in v2.
fn github_repository_from_git(root: &str) -> String {
    match std::fs::metadata(gopath::join(&[root, ".git"])) {
        Ok(m) if !m.is_dir() => {}
        _ => return String::new(),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let Ok(out) = jactionlint_workflow::git::git_read_command(root, ["config", "--get", "remote.origin.url"])
        .and_then(|mut cmd| jactionlint_workflow::git::output_until(&mut cmd, deadline))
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

/// `(*RuleEnv).repository`: "owner/repo" of the repository of a file: GITHUB_REPOSITORY, which GitHub Actions sets
/// for every job, or else the url of the remote "origin" of the clone at the root of its project. It is empty when
/// neither names a repository.
pub fn repository_of(project_root: Option<&str>) -> String {
    if let Ok(v) = std::env::var("GITHUB_REPOSITORY") {
        let v = v.trim();
        if valid_repository_slug(v) {
            return v.to_string();
        }
    }
    if let Some(root) = project_root {
        let v = github_repository_of(root);
        if valid_repository_slug(&v) {
            return v;
        }
    }
    String::new()
}

/// `validRepositorySlug`: "owner/repo" with valid names.
pub fn valid_repository_slug(s: &str) -> bool {
    s.split_once('/').is_some_and(|(owner, repo)| valid_github_owner(owner) && valid_github_repo(repo))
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
    fn repository_slugs() {
        assert!(valid_repository_slug("o/r"));
        assert!(valid_repository_slug("example/environments"));
        for bad in ["", "o", "o/", "/r", "o/r/x", "-o/r", "o/.."] {
            assert!(!valid_repository_slug(bad), "{bad:?}");
        }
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
