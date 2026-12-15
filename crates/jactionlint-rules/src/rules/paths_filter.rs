//! The port of rule_paths_filter.go: the entries of `paths` and `paths-ignore` which match no file of the repository.
//!
//! GitHub starts a workflow for a push or a pull request only when a changed file matches an entry of `paths`. An
//! entry whose path was renamed, moved or misspelled matches nothing, so the workflow does not start for the files
//! that it was written for, and nothing says so. In `paths-ignore` such an entry ignores nothing.
//!
//! The entries are matched against the files that git lists in the working tree (tracked, and untracked ones which
//! are not ignored), or, when git cannot say, a walk of the project root (`.git`, node_modules and virtual
//! environments excluded). The rule is conservative in what it calls a mismatch (see rule_paths_filter.go).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use jactionlint_config::Config;
use jactionlint_config::gopath;
use jactionlint_config::goregex::{GoRegexp, quote_meta};
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_core::time::Instant;
use jactionlint_workflow::ast::{Event, Workflow, go_space};
use jactionlint_workflow::git::{git_read_command, output_until};
use jactionlint_workflow::graph::REPOSITORY_MARKERS;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::glob_pattern::validate_path_glob;
use crate::support::generated::is_generated_source;

/// `pathsFilterMaxEntries`: the bound of the number of files and directories that the rule reads.
const PATHS_FILTER_MAX_ENTRIES: usize = 300_000;

/// `RuleUnmatchedPathsFilter`.
pub struct RuleUnmatchedPathsFilter {
    base: RuleBase,
    root: String,
}

impl RuleUnmatchedPathsFilter {
    pub fn new(root: &str) -> RuleUnmatchedPathsFilter {
        RuleUnmatchedPathsFilter {
            base: RuleBase::new(
                "unmatched-paths-filter",
                "Checks that the entries of \"paths:\" and \"paths-ignore:\" match a file of the repository",
            ),
            root: root.to_string(),
        }
    }
}

impl Pass for RuleUnmatchedPathsFilter {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let mut files: Option<Option<Arc<RepoPaths>>> = None;
        for e in n.on.iter().flatten() {
            let Event::Webhook(hook) = e else { continue };
            for (filter, where_, effect) in [
                (&hook.paths, "paths", "it never triggers the workflow"),
                (&hook.paths_ignore, "paths-ignore", "it ignores nothing"),
            ] {
                let Some(filter) = filter else { continue };
                for v in &filter.values {
                    let Some(m) = compile_path_filter(&v.value) else { continue };
                    let files = files.get_or_insert_with(|| read_repo_paths(&self.root));
                    let Some(files) = files else {
                        return Ok(()); // the repository cannot be read, or it has too many files
                    };
                    if files.cannot_decide(&m) {
                        continue; // this entry could match inside a submodule that is not checked out
                    }
                    if !files.matches(&m) {
                        self.base.report_id(
                            "unmatched-paths-filter",
                            v.pos,
                            format!(
                                "the entry {} of {} matches no file or directory of the repository, so {effect}. a path may have been renamed or moved, or have a typo",
                                go_quote(&v.value),
                                go_quote(where_)
                            ),
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleUnmatchedPathsFilter {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `pathFilter`: an entry of `paths` compiled to match the lower case paths of the repository.
struct PathFilter {
    re: GoRegexp,
    /// The text that every path which matches starts with, in lower case.
    prefix: String,
    /// Whether the filter can match a path in a directory below the one of its prefix: it has `**`, or a `/` after
    /// the prefix. A filter that is not deep (`*.md`) cannot reach into a submodule.
    deep: bool,
}

/// `compilePathFilter`: an entry of `paths` compiled, or `None` for an entry that is not looked at.
fn compile_path_filter(pat: &str) -> Option<PathFilter> {
    if pat.is_empty()
        || pat.starts_with('!')
        || pat.starts_with('/')
        || pat.starts_with("./")
        || pat.contains("${{")
        || !validate_path_glob(pat).is_empty()
    {
        return None;
    }
    // GitHub does not say whether `dir/` matches the files in the directory, so it is read as `dir`
    let pat = go_to_lower(pat.strip_suffix('/').unwrap_or(pat));
    if pat.is_empty() {
        return None;
    }
    let (src, prefix, deep) = filter_glob_regexp(&pat)?;
    let re = GoRegexp::compile(&src).ok()?;
    Some(PathFilter { re, prefix, deep })
}

/// `filterGlobRegexp`: translates a pattern of a trigger filter (`branches`, `branches-ignore`, `paths` and
/// `paths-ignore`) to the source of a Go regular expression which matches a whole path or ref, following GitHub's
/// filter pattern cheat sheet: `*` matches within one directory, `**` across directories, `?` and `+` make the
/// character in front optional or repeated, `[...]` is a class and a backslash escapes. It returns the source, the
/// literal text that every match starts with (prefix), and whether a match can be in a directory below the one of the
/// prefix (deep), or `None` for a form that it does not translate (a negated class, a `?` or `+` with nothing to
/// repeat). The caller has validated the pattern and handles a leading `!`.
pub fn filter_glob_regexp(pat: &str) -> Option<(String, String, bool)> {
    let mut b = String::from("^");
    let mut prefix = String::new();
    let mut deep = false;
    let rs: Vec<char> = pat.chars().collect();
    let mut atom = false; // the last thing written can be repeated by `?` and `+`
    let mut in_prefix = true;
    let mut i = 0;
    while i < rs.len() {
        let c = rs[i];
        match c {
            '*' => {
                let mut j = i;
                while j + 1 < rs.len() && rs[j + 1] == '*' {
                    j += 1;
                }
                if j > i {
                    deep = true;
                    // `**/` also matches nothing at all in front of the next name: `**/README.md` is README.md
                    if j + 1 < rs.len() && rs[j + 1] == '/' {
                        b.push_str("(?:.*/)?");
                        j += 1;
                    } else {
                        b.push_str(".*");
                    }
                } else {
                    b.push_str("[^/]*");
                }
                i = j;
                atom = false;
                in_prefix = false;
            }
            '?' | '+' => {
                if !atom {
                    return None;
                }
                b.push(c);
                atom = false;
                if in_prefix && !prefix.is_empty() {
                    prefix.pop(); // the character in front of it is optional or repeated
                }
                in_prefix = false;
            }
            '[' => {
                let end = (i + 1..rs.len()).find(|&k| rs[k] == ']')?;
                if end == i + 1 || rs[i + 1] == '!' || rs[i + 1] == '^' {
                    return None;
                }
                let class: String = rs[i + 1..end].iter().collect();
                if class.contains(['\\', '[']) {
                    return None;
                }
                b.push('[');
                b.push_str(&class);
                b.push(']');
                i = end;
                atom = true;
                in_prefix = false;
            }
            '\\' => {
                // A backslash escapes only [ ? * + \ and !, anywhere else it is a character of the path (glob.go)
                let mut lit = '\\';
                if i + 1 < rs.len() && "[?*+\\!".contains(rs[i + 1]) {
                    i += 1;
                    lit = rs[i];
                }
                b.push_str(&quote_meta(&lit.to_string()));
                atom = true;
                if in_prefix {
                    prefix.push(lit);
                }
            }
            _ => {
                b.push_str(&quote_meta(&c.to_string()));
                atom = true;
                if in_prefix {
                    prefix.push(c);
                } else if c == '/' {
                    deep = true;
                }
            }
        }
        i += 1;
    }
    b.push('$');
    Some((b, prefix, deep))
}

/// `repoPaths`: the files and directories of a repository, in lower case and sorted.
#[derive(Debug, Default)]
struct RepoPaths {
    paths: Vec<String>,
    /// The directories of the submodules that are not checked out, in lower case.
    opaque: Vec<String>,
}

impl RepoPaths {
    /// Whether a path of the repository matches the filter.
    fn matches(&self, m: &PathFilter) -> bool {
        let i = self.paths.partition_point(|p| p.as_str() < m.prefix.as_str());
        self.paths[i..].iter().take_while(|p| p.starts_with(&m.prefix)).any(|p| m.re.is_match(p))
    }

    /// Whether the filter could match something in a directory that is not available.
    fn cannot_decide(&self, m: &PathFilter) -> bool {
        self.opaque.iter().any(|o| {
            // The filter names a path inside the submodule, or its wildcard can reach into it from a shorter prefix
            // (`**/*.js`, `vendor/**`): then a file that it matches may be there. A filter like `*.md` cannot reach
            // below the top directory and is decided by the files of the repository itself.
            let dir = format!("{o}/");
            m.prefix == *o || m.prefix.starts_with(&dir) || (m.deep && dir.starts_with(&m.prefix))
        })
    }
}

/// `repoPathsTTL`: how long the files of a repository are kept: the workflows of a run are linted one after another.
/// unmatched-branch-filter keeps the branches of a clone as long.
pub(crate) const REPO_PATHS_TTL: Duration = Duration::from_secs(20);

type RepoPathsCache = HashMap<String, (Instant, Option<Arc<RepoPaths>>)>;

/// `repoPathsCache`.
static REPO_PATHS_CACHE: LazyLock<Mutex<RepoPathsCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// `readRepoPaths`: the files and directories under the root, or `None` when they cannot be read or the repository
/// has too many.
fn read_repo_paths(root: &str) -> Option<Arc<RepoPaths>> {
    let mut cache = REPO_PATHS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, p)) = cache.get(root)
        && at.elapsed() < REPO_PATHS_TTL
    {
        return p.clone();
    }
    let p = walk_repo_paths(root, PATHS_FILTER_MAX_ENTRIES).map(Arc::new);
    cache.insert(root.to_string(), (Instant::now(), p.clone()));
    p
}

/// `gitListing`: what the files of git are worth.
enum GitListing {
    /// git cannot say (it is not installed, the root is not a work tree, it failed), so the tree can be walked.
    Unavailable,
    /// The files are the ones of the repository.
    Listed(HashSet<String>),
    /// git answered, but there is nothing to match against or the repository has more files than the bound.
    Unusable,
}

/// The time `git ls-files` has to list the files of a repository, as in v2. A git that does not answer by then (a
/// stuck fsmonitor hook, a slow file system) is one that cannot say, and the tree is walked instead.
const GIT_LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// `gitListedPaths`: the files that git knows in the working tree of the root: the tracked ones, and the untracked
/// ones that are not ignored. A submodule is one path, its gitlink.
fn git_listed_paths(root: &str, max: usize) -> GitListing {
    git_listed_paths_within(root, max, GIT_LIST_TIMEOUT)
}

/// [`git_listed_paths`] with git killed once the limit has passed. The clock is std's, which `output_until` waits
/// on, and it is read only when there is a repository to list: the playground (WebAssembly) has no git, and std's
/// clock panics there.
fn git_listed_paths_within(root: &str, max: usize, limit: Duration) -> GitListing {
    if std::fs::metadata(gopath::join(&[root, ".git"])).is_err() {
        return GitListing::Unavailable;
    }
    let deadline = std::time::Instant::now() + limit;
    let out = match git_read_command(root, ["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .and_then(|mut c| output_until(&mut c, deadline))
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return GitListing::Unavailable,
    };
    let out = String::from_utf8_lossy(&out);
    let mut seen = HashSet::new();
    for f in out.split('\0') {
        if f.is_empty() || is_repository_internal(f) {
            continue;
        }
        // The directories of the file are paths of the repository too
        for (i, _) in f.match_indices('/') {
            seen.insert(go_to_lower(&f[..i]));
        }
        if seen.len() > max {
            return GitListing::Unusable;
        }
        seen.insert(go_to_lower(f));
    }
    if seen.is_empty() {
        return GitListing::Unusable;
    }
    GitListing::Listed(seen)
}

/// `isRepositoryInternal`: whether the path is inside the directory of the version control system (.git, .jj),
/// which is not a file of the repository.
fn is_repository_internal(p: &str) -> bool {
    REPOSITORY_MARKERS.iter().any(|m| p == *m || p.strip_prefix(m).is_some_and(|r| r.starts_with('/')))
}

/// `skippedInstallDirs`: the trees of installed packages, which are not part of the repository. The walk, used when
/// git cannot list the files, does not read them.
const SKIPPED_INSTALL_DIRS: &[&str] = &["node_modules", ".venv", "venv"];

/// `walkRepoPaths`.
fn walk_repo_paths(root: &str, max: usize) -> Option<RepoPaths> {
    match git_listed_paths(root, max) {
        GitListing::Listed(seen) => return Some(new_repo_paths(root, seen)),
        GitListing::Unusable => return None,
        GitListing::Unavailable => {}
    }
    // `filepath.WalkDir`: in lexical order, without following symbolic links. Something which cannot be read means
    // that the files are not all known: an entry could be about the ones that are not seen, so the rule says nothing.
    std::fs::symlink_metadata(root).ok()?;
    // A depth-first walk in lexical order: the directories are read when they are reached
    fn walk(dir: &str, rel: &str, seen: &mut HashSet<String>, n: &mut usize, max: usize) -> Result<bool, ()> {
        let mut entries: Vec<(String, bool)> = Vec::new();
        for e in std::fs::read_dir(dir).map_err(|_| ())? {
            let e = e.map_err(|_| ())?;
            let name = e.file_name().to_string_lossy().into_owned();
            let is_dir = e.file_type().map_err(|_| ())?.is_dir();
            entries.push((name, is_dir));
        }
        entries.sort();
        for (name, is_dir) in entries {
            if REPOSITORY_MARKERS.contains(&name.as_str()) || (is_dir && SKIPPED_INSTALL_DIRS.contains(&name.as_str()))
            {
                continue;
            }
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            *n += 1;
            if *n > max {
                return Ok(false);
            }
            seen.insert(go_to_lower(&r));
            if is_dir && !walk(&format!("{dir}/{name}"), &r, seen, n, max)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    let mut seen = HashSet::new();
    let mut n = 0;
    match walk(root, "", &mut seen, &mut n, max) {
        Ok(true) => Some(new_repo_paths(root, seen)),
        _ => None,
    }
}

/// `newRepoPaths`.
fn new_repo_paths(root: &str, seen: HashSet<String>) -> RepoPaths {
    let opaque = opaque_submodules(root, &seen);
    let mut paths: Vec<String> = seen.into_iter().collect();
    paths.sort();
    RepoPaths { paths, opaque }
}

/// `opaqueSubmodules`: the paths of the submodules in .gitmodules which have no file in the working tree.
fn opaque_submodules(root: &str, seen: &HashSet<String>) -> Vec<String> {
    let Ok(b) = std::fs::read(gopath::join(&[root, ".gitmodules"])) else { return Vec::new() };
    let b = String::from_utf8_lossy(&b);
    let mut ret = Vec::new();
    for l in b.split('\n') {
        let Some((k, v)) = l.trim_matches(go_space).split_once('=') else { continue };
        if k.trim_matches(go_space) != "path" {
            continue;
        }
        // path.Clean: the paths of .gitmodules and of the repository use `/` on every platform
        let p = go_to_lower(&gopath::slash_clean(v.trim_matches(go_space).trim_matches('"')));
        let dir = format!("{p}/");
        if !seen.iter().any(|s| s.starts_with(&dir)) {
            ret.push(p);
        }
    }
    ret
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unmatched-paths-filter",
    ids: &["unmatched-paths-filter"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: new_rule,
};

fn new_rule(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let enabled = match &env.config {
        Some(c) => c.rule_enabled("unmatched-paths-filter"),
        None => Config::default().rule_enabled("unmatched-paths-filter"),
    };
    if !enabled {
        return Vec::new(); // the pedantic rule is off: do not walk the repository for nothing
    }
    let Some(root) = env.project_root else {
        env.skip("the workflow does not belong to a project, so there are no files to match");
        return Vec::new();
    };
    let report_generated = env
        .config
        .as_ref()
        .and_then(|c| c.generated_files.as_deref())
        .is_some_and(|g| g == jactionlint_config::GENERATED_FILES_REPORT);
    if is_generated_source(env.src) && !report_generated {
        env.skip("the file is generated, its filters come from another file");
        return Vec::new();
    }
    vec![Box::new(RuleUnmatchedPathsFilter::new(root))]
}

#[cfg(test)]
mod tests;
