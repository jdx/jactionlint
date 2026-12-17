//! The port of project.go: the repository a file belongs to, and its configuration.

use std::sync::Arc;

use jactionlint_config::{Config, ConfigError, gopath, load_repo_config};
use jactionlint_workflow::action::ACTION_FILE_NAMES;
use jactionlint_workflow::graph::REPOSITORY_MARKERS;

/// The names of the Dependabot configuration files in `.github` (`dependabotFileNames`).
pub const DEPENDABOT_FILE_NAMES: &[&str] = &["dependabot.yml", "dependabot.yaml"];

/// The path of the Actions lock file in a repository (`actionsLockPath`).
pub const ACTIONS_LOCK_PATH: &str = ".github/workflows/actions.lock";

/// One repository (`Project`): its root and the configuration read from its `.github` directory.
#[derive(Debug)]
pub struct Project {
    root: String,
    config: Option<Arc<Config>>,
}

/// `absPath`: the absolute form of the path, or the path as it is when the working directory is unknown.
pub fn abs_path(path: &str) -> String {
    gopath::abs(path)
}

fn is_dir(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

fn is_file(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| !m.is_dir())
}

/// `hasProjectContent`: the directory has workflows or actions to check.
fn has_project_content(d: &str) -> bool {
    if [".github/workflows", ".github/actions"].iter().any(|s| is_dir(&gopath::join(&[d, s]))) {
        return true;
    }
    ACTION_FILE_NAMES.iter().any(|n| is_file(&gopath::join(&[d, n])))
}

/// `findProject`: the repository of the path: the nearest directory, from the path up, which is a repository (a
/// `.git` directory or file, or the `.jj` directory of a Jujutsu workspace) with workflows, `.github/actions` or an
/// action.yml at its root.
pub fn find_project(path: &str) -> Result<Option<Project>, ConfigError> {
    let mut d = abs_path(path);
    loop {
        if has_project_content(&d) {
            for m in REPOSITORY_MARKERS {
                // .git may be a file
                if std::fs::metadata(gopath::join(&[&d, m])).is_ok() {
                    return Project::new(&d).map(Some);
                }
            }
        }
        let p = gopath::dir(&d);
        if p == d {
            return Ok(None);
        }
        d = p;
    }
}

impl Project {
    /// `NewProject`: the repository at the root, with its configuration file. A configuration which cannot be read
    /// is an error.
    pub fn new(root: &str) -> Result<Project, ConfigError> {
        let config = load_repo_config(root)?.map(Arc::new);
        Ok(Project { root: root.to_string(), config })
    }

    /// A repository with the configuration given, for tests and for callers which read the configuration themselves.
    pub fn with_config(root: &str, config: Option<Config>) -> Project {
        Project { root: root.to_string(), config: config.map(Arc::new) }
    }

    /// `RootDir`.
    pub fn root_dir(&self) -> &str {
        &self.root
    }

    /// `WorkflowsDir`: `.github/workflows` of the repository, which may not exist.
    pub fn workflows_dir(&self) -> String {
        gopath::join(&[&self.root, ".github", "workflows"])
    }

    /// `Knows`: the path is in the directory of the repository.
    pub fn knows(&self, path: &str) -> bool {
        gopath::is_path_in_dir(&self.root, &abs_path(path))
    }

    /// `Config`: the configuration file of the repository, if it has one.
    pub fn config(&self) -> Option<&Arc<Config>> {
        self.config.as_ref()
    }

    /// `DependabotFiles`: `.github/dependabot.yml` and `.github/dependabot.yaml` when they exist.
    pub fn dependabot_files(&self) -> Vec<String> {
        DEPENDABOT_FILE_NAMES.iter().map(|n| gopath::join(&[&self.root, ".github", n])).filter(|f| is_file(f)).collect()
    }

    /// `actionsLockFiles`: the Actions lock file of the repository when it has one.
    pub fn actions_lock_files(&self) -> Vec<String> {
        let f = gopath::join(&[&self.root, ACTIONS_LOCK_PATH]);
        if is_file(&f) { vec![f] } else { Vec::new() }
    }
}

/// The repositories found so far (`Projects`), so that each one is read once.
#[derive(Debug, Default)]
pub struct Projects {
    known: Vec<Arc<Project>>,
}

impl Projects {
    pub fn new() -> Projects {
        Projects::default()
    }

    /// `At`: the repository of the path, or `None` when the path is in none.
    pub fn at(&mut self, path: &str) -> Result<Option<Arc<Project>>, ConfigError> {
        if let Some(p) = self.known.iter().find(|p| p.knows(path)) {
            return Ok(Some(p.clone()));
        }
        let p = find_project(path)?.map(Arc::new);
        if let Some(p) = &p {
            self.known.push(p.clone());
        }
        Ok(p)
    }
}

/// `isDependabotPath`: the file is `dependabot.yml` or `dependabot.yaml` in `.github` or at the root.
pub fn is_dependabot_path(p: &str) -> bool {
    let p = p.replace('\\', "/");
    let base = p.rsplit('/').next().unwrap_or(&p);
    if base != "dependabot.yml" && base != "dependabot.yaml" {
        return false;
    }
    let dir = go_path_dir(&p);
    dir == "." || dir == "/" || dir.rsplit('/').next() == Some(".github")
}

/// `isActionsLockPath`.
pub fn is_actions_lock_path(p: &str) -> bool {
    let p = p.replace('\\', "/");
    p == ACTIONS_LOCK_PATH || p.ends_with(&format!("/{ACTIONS_LOCK_PATH}"))
}

/// `path.Dir` of Go, for slash-separated paths.
fn go_path_dir(p: &str) -> String {
    gopath::slash_dir(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependabot_and_lock_paths() {
        assert!(is_dependabot_path("/repo/.github/dependabot.yml"));
        assert!(is_dependabot_path("dependabot.yaml"));
        assert!(!is_dependabot_path("/repo/ci/dependabot.yml"));
        // path.Dir on the `/` form, on every platform (filepath.Dir would turn it back into `\` on Windows)
        assert!(is_dependabot_path(r"C:\repo\.github\dependabot.yml"));
        assert!(!is_dependabot_path(r"C:\repo\ci\dependabot.yml"));
        assert!(is_actions_lock_path("/r/.github/workflows/actions.lock"));
        assert!(!is_actions_lock_path("/r/workflows/actions.lock"));
    }
}
