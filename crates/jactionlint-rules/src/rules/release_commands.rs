//! The port of rule_release_commands.go: the commands of release tools, and the creation and the push of git tags,
//! which concurrency-cancels-release reads as signs that a job releases something. It is no rule of its own.

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_to_lower;
use jactionlint_shell::runscript::Command;
use regex::Regex;

use super::concurrency_cancels_release::LAUNCHERS;
use crate::support::helpers::git_command;

/// `releaseTools`: release tools that publish or push tags when run with one of the verbs. An empty verb list means
/// that every run of the tool releases.
const RELEASE_TOOLS: &[(&str, &[&str])] = &[
    ("semantic-release", &[]),
    ("release-it", &[]),
    ("release-plz", &["release"]),
    ("changeset", &["publish"]),
    ("changesets", &["publish"]),
    ("lerna", &["publish"]),
    ("mvn", &["deploy"]),
    ("mvnw", &["deploy"]),
    ("gradle", &["publish", "publishtomavencentral"]),
    ("gradlew", &["publish", "publishtomavencentral"]),
    ("vsce", &["publish"]),
    ("ovsx", &["publish"]),
    ("dotnet", &["push"]),
    ("nuget", &["push"]),
];

/// `path.Base` of Go.
fn path_base(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    t.rsplit('/').next().unwrap_or(t)
}

/// `releaseCommand`: the command runs a release tool that publishes or releases, and its description. A run that
/// only simulates (`--dry-run`) is not one.
pub(crate) fn release_command(c: &Command) -> Option<String> {
    let words: Vec<String> = c.words.iter().map(|w| go_to_lower(&w.value)).collect();
    let i = words.iter().position(|w| !LAUNCHERS.contains(&w.as_str()))?;
    // ./gradlew and ./mvnw are run with their path, and on Windows with an extension
    let base = path_base(&words[i]);
    let tool = base.split('@').next().unwrap_or(base);
    let tool = tool.strip_suffix(".cmd").unwrap_or(tool);
    let tool = tool.strip_suffix(".bat").unwrap_or(tool);
    let args = &words[i + 1..];
    let has = |a: &str| args.iter().any(|w| w == a);
    if has("--dry-run") || has("--noop") {
        return None;
    }
    if tool == "cargo" {
        // cargo-release only simulates until it is given --execute
        // the subcommand follows the toolchain (+nightly) and the options of cargo (--locked)
        let sub = args.iter().find(|a| !a.starts_with('+') && !a.starts_with('-'));
        if sub.is_some_and(|s| s == "release") && (has("--execute") || has("-x")) {
            return Some("cargo release".to_string());
        }
        return None;
    }
    let (_, verbs) = RELEASE_TOOLS.iter().find(|(t, _)| *t == tool)?;
    if tool == "dotnet" && !has("nuget") {
        return None;
    }
    if verbs.is_empty() {
        return Some(tool.to_string());
    }
    args.iter().find(|a| verbs.contains(&a.as_str())).map(|a| format!("{tool} {a}"))
}

static VERSION_LIKE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?\d+(\.\d+)*").unwrap());

/// `pushesTags`: the arguments of `git push` push tags: --tags, --follow-tags, --mirror, a refspec of refs/tags, or a
/// ref that is named like a tag or a version (`git push origin v1.2.3`, `git push origin "$TAG"`).
fn pushes_tags(args: &[&str]) -> bool {
    let mut positional = 0;
    for a in args {
        let l = go_to_lower(a);
        if l == "--tags" || l == "--follow-tags" || l == "--mirror" || l.starts_with("--follow-tags=") {
            return true;
        }
        if l.starts_with('-') {
            continue;
        }
        positional += 1;
        if positional == 1 {
            continue; // the remote
        }
        if l.contains("refs/tags/") || l.contains("tag") || VERSION_LIKE_RE.is_match(l.strip_prefix('+').unwrap_or(&l))
        {
            return true;
        }
    }
    false
}

/// `createsTag`: the arguments of `git tag` create a tag (and do not list or delete).
fn creates_tag(args: &[&str]) -> bool {
    if args.iter().any(|a| matches!(*a, "-l" | "--list" | "-d" | "--delete" | "-v" | "--verify")) {
        return false;
    }
    args.iter().any(|a| !a.starts_with('-'))
}

/// `tagState`: tracks, over the steps of one job, whether it creates a tag and whether it pushes. A job that does both
/// releases, however the tag is named.
#[derive(Default)]
pub(crate) struct TagState {
    created: bool,
    pushed: bool,
}

impl TagState {
    /// `observe`: looks at a command. It returns a description when the command pushes tags by itself.
    pub(crate) fn observe(&mut self, c: &Command) -> Option<&'static str> {
        let (sub, args) = git_command(c)?;
        match sub {
            "push" => {
                if pushes_tags(&args) {
                    return Some("git push of tags");
                }
                self.pushed = true;
            }
            "tag" if creates_tag(&args) => self.created = true,
            _ => {}
        }
        None
    }

    /// `pushesCreatedTag`.
    pub(crate) fn pushes_created_tag(&self) -> bool {
        self.created && self.pushed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(script: &str) -> Vec<Command> {
        jactionlint_shell::runscript::analyze(script, "bash").unwrap().commands
    }

    #[test]
    fn release_commands() {
        for (script, want) in [
            ("npx semantic-release", Some("semantic-release")),
            ("npx semantic-release --dry-run", None),
            ("./gradlew publish", Some("gradlew publish")),
            ("gradlew.bat publishToMavenCentral", Some("gradlew publishtomavencentral")),
            ("cargo +nightly --locked release --execute", Some("cargo release")),
            ("cargo release", None),
            ("dotnet nuget push x.nupkg", Some("dotnet push")),
            ("dotnet push", None),
            ("pnpm dlx release-plz@latest release", Some("release-plz release")),
            ("lerna version", None),
        ] {
            let c = &commands(script)[0];
            assert_eq!(release_command(c).as_deref(), want, "{script}");
        }
    }

    #[test]
    fn tags() {
        for (script, pushes, created) in [
            ("git push origin v1.2.3", Some("git push of tags"), false),
            ("git -C dir push --follow-tags", Some("git push of tags"), false),
            ("git push origin \"$TAG\"", Some("git push of tags"), false),
            ("git tag v1\ngit push origin main", None, true),
            ("git tag -d v1\ngit push origin main", None, false),
            ("git push origin main", None, false),
        ] {
            let mut t = TagState::default();
            let mut got = None;
            for c in commands(script) {
                if let Some(w) = t.observe(&c) {
                    got = Some(w);
                }
            }
            assert_eq!(got, pushes, "{script}");
            assert_eq!(t.pushes_created_tag(), created, "{script}");
        }
    }
}
