//! The git commands which read a repository, as git_command.go.

use std::ffi::OsStr;
use std::process::Command;

/// The variables of the environment which point git to a repository, an index or a configuration other than the one
/// of the directory it runs in (`gitRedirectingEnv`). A hook of git sets some of them (GIT_DIR, GIT_INDEX_FILE), and
/// `git -C` does not override an absolute GIT_DIR.
const GIT_REDIRECTING_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// Whether the variable redirects git: one of `GIT_REDIRECTING_ENV`, or `GIT_CONFIG_KEY_n` and `GIT_CONFIG_VALUE_n`.
pub fn is_git_redirecting_env(name: &str) -> bool {
    GIT_REDIRECTING_ENV.contains(&name) || name.starts_with("GIT_CONFIG_KEY_") || name.starts_with("GIT_CONFIG_VALUE_")
}

/// The environment without the variables that redirect git (`cleanGitEnv`): `env` and the result are `NAME=value`
/// entries. The other variables are kept: GIT_CEILING_DIRECTORIES, GIT_TERMINAL_PROMPT.
pub fn clean_git_env<S: AsRef<str>>(env: &[S]) -> Vec<String> {
    env.iter()
        .map(AsRef::as_ref)
        .filter(|e| !is_git_redirecting_env(e.split_once('=').map_or(*e, |(n, _)| n)))
        .map(str::to_string)
        .collect()
}

/// The command `git <args>` run in the directory `dir`, for reading a repository (`gitReadCommand`): it does not take
/// the repository from the environment, does not write the index or take its lock (`--no-optional-locks`), and does
/// not quote the names of the files (`core.quotepath`).
///
/// Unlike v2, the command has no timeout of its own (v2 gives the reads of the call graph 30 seconds).
pub fn git_read_command<I, S>(dir: impl AsRef<OsStr>, args: I) -> Command
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.args(["--no-optional-locks", "-c", "core.quotepath=false", "-C"]).arg(dir).args(args);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_git_redirecting_env) {
            cmd.env_remove(name);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_env() {
        let env = [
            "PATH=/bin",
            "GIT_DIR=/x/.git",
            "GIT_CONFIG_KEY_0=a",
            "GIT_CONFIG_VALUE_0=b",
            "GIT_CEILING_DIRECTORIES=/",
            "GIT_TERMINAL_PROMPT=0",
            "GIT_INDEX_FILE=i",
        ];
        assert_eq!(clean_git_env(&env), ["PATH=/bin", "GIT_CEILING_DIRECTORIES=/", "GIT_TERMINAL_PROMPT=0"]);
    }

    #[test]
    fn read_command_args() {
        let cmd = git_read_command("/repo", ["ls-files", "-z"]);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["--no-optional-locks", "-c", "core.quotepath=false", "-C", "/repo", "ls-files", "-z"]);
    }
}
