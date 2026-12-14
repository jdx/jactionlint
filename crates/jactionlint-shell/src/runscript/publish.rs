//! publish.go: the commands which publish a package or a release.

use std::sync::Arc;

use super::install::aube_verb;
use super::{Command, Word};

/// A command which publishes a package or a release.
#[derive(Clone, Debug, Default)]
pub struct Publish {
    /// The command, an index of [`Script::commands`](super::Script::commands).
    pub cmd: usize,
    /// The tool of the command, such as twine, cargo, npm, gh.
    pub tool: String,
    /// The subcommand: upload, publish, push, release create, release upload.
    pub verb: String,
    /// "package" for registries (PyPI, crates.io, npm, rubygems) and "release" for GitHub releases.
    pub kind: &'static str,
    /// Whether the command only simulates the publish (`--dry-run`).
    pub dry_run: bool,
    /// The value of the option that selects a registry other than the default (`--repository-url`, `--registry`,
    /// `--index-url`), None if there is none.
    pub registry: Option<Arc<Word>>,
}

pub(super) fn publish_of(c: &Command) -> Option<Publish> {
    if c.tool.is_empty() || c.name_word.is_none() {
        return None;
    }
    let mut p = Publish { cmd: c.index, tool: c.tool.clone(), kind: "package", ..Default::default() };
    let registry: &[&str] = match c.tool.as_str() {
        "twine" => {
            if c.verb() != "upload" {
                return None;
            }
            p.verb = "upload".to_string();
            &["--repository-url", "-r", "--repository"]
        }
        "cargo" => {
            if c.verb() != "publish" {
                return None;
            }
            p.verb = "publish".to_string();
            &["--registry", "--index"]
        }
        "npm" | "pnpm" | "bun" | "aube" => {
            // `aube recursive publish`
            let verb = if c.tool == "aube" { aube_verb(c) } else { c.verb() };
            if verb != "publish" {
                return None;
            }
            p.verb = "publish".to_string();
            &["--registry"]
        }
        "yarn" => {
            if c.verb() == "npm" && c.sub(1) == "publish" {
                p.verb = "npm publish".to_string();
            } else if c.verb() == "publish" {
                p.verb = "publish".to_string();
            } else {
                return None;
            }
            &["--registry"]
        }
        "gem" => {
            if c.verb() != "push" {
                return None;
            }
            p.verb = "push".to_string();
            &["--host"]
        }
        "uv" => {
            if c.verb() != "publish" {
                return None;
            }
            p.verb = "publish".to_string();
            &["--publish-url", "--index"]
        }
        "poetry" | "flit" | "hatch" => {
            if c.verb() != "publish" {
                return None;
            }
            p.verb = "publish".to_string();
            &["-r", "--repository", "--repo"]
        }
        "gh" => {
            if c.verb() != "release" || (c.sub(1) != "create" && c.sub(1) != "upload") {
                return None;
            }
            p.kind = "release";
            p.verb = format!("release {}", c.sub(1));
            &[]
        }
        _ => return None,
    };
    // setRegistry
    if !registry.is_empty() {
        p.registry = c.flag_values(registry).pop();
    }
    // Only the long flag: `-n` is --notes for gh and --no-interaction for poetry, so it does not mean a dry run.
    p.dry_run = c.has_flag(&["--dry-run"]);
    Some(p)
}
