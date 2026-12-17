//! The port of rule_branch_filter.go: the entries of `branches` which name a branch that the repository does not
//! have.
//!
//! GitHub starts a workflow for a push or a pull request only when the branch matches the `branches` filter. A
//! workflow copied from a repository whose default branch is `master` into one whose default branch is `main` (or the
//! other way round), or a repository whose default branch was renamed, keeps `branches: [master]`: the workflow never
//! runs for the default branch, and nothing turns red. The rule reports that case. With the option pedantic it
//! reports every entry that is a plain branch name and names no branch, in `branches` and `branches-ignore`.
//!
//! With the online checks the branches are the ones of the repository on GitHub (GITHUB_REPOSITORY, or else the remote
//! origin), with its default branch, and the local branches of the clone, which may not be pushed yet. When GitHub
//! cannot be asked, and without the online checks, the branches are the ones of the git clone: the local branches and
//! the remote-tracking branches of every remote. The rule is careful about what it calls a branch that does not exist,
//! because the clone may not know every branch (see rule_branch_filter.go): it runs only for a workflow in
//! .github/workflows of the root of a git repository; without GitHub, the remote origin must fetch every branch and
//! have refs/remotes/origin/HEAD; and an entry with a wildcard, a negation or an expression is skipped.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use jactionlint_config::Config;
use jactionlint_config::gopath;
use jactionlint_config::goregex::GoRegexp;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::time::Instant;
use jactionlint_github::{GhError, GhResult, OnlineSession};
use jactionlint_workflow::ast::{Event, Str, WebhookEventFilter, Workflow, go_space};
use jactionlint_workflow::git::{git_read_command, output_until};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory, SkipLater};
use crate::rules::glob_pattern::validate_ref_glob;
use crate::rules::paths_filter::{REPO_PATHS_TTL, filter_glob_regexp};
use crate::rules::unreachable_required_check::check_workflow_rel;
use crate::support::generated::is_generated_source;

const ID: &str = "unmatched-branch-filter";

/// The time which the git commands that read the branches of a clone have together, as the context of v2.
const GIT_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// What the rule reads the branches with on the first workflow that has an entry to look at (the online checks ask
/// GitHub only then). It returns `None` when they cannot be read.
type LoadBranches = Box<dyn FnOnce() -> Option<Arc<RepoBranches>>>;

/// `RuleUnmatchedBranchFilter`.
pub struct RuleUnmatchedBranchFilter {
    base: RuleBase,
    branches: Option<Arc<RepoBranches>>,
    /// `load`: set when the branches are read during the visit.
    load: Option<LoadBranches>,
    /// `skip`: marks the rule as skipped for the file when a branch cannot be looked up, so that an ignore comment for
    /// the finding it may have is not unused. `None` when the branches are known from the start.
    skip: Option<SkipLater>,
}

impl RuleUnmatchedBranchFilter {
    /// `NewRuleUnmatchedBranchFilter`: the rule for the branches of a repository.
    pub fn new(branches: Option<Arc<RepoBranches>>) -> RuleUnmatchedBranchFilter {
        RuleUnmatchedBranchFilter {
            base: RuleBase::new(
                ID,
                "Checks that the plain branch names of \"branches:\" are branches of the repository",
            ),
            branches,
            load: None,
            skip: None,
        }
    }
}

/// `branchFilterEvents`: the events whose branch filters match a branch of the repository: the pushed branch, or the
/// base branch of a pull request or a merge queue. The branches of workflow_run are the head branches of other runs,
/// which can be the branch of a fork, so they are not looked at.
const BRANCH_FILTER_EVENTS: &[&str] = &["push", "pull_request", "pull_request_target", "merge_group"];

/// `swappedDefaultBranches`: the names that a default branch is renamed from and to.
fn is_swapped_default_branch(name: &str) -> bool {
    name == "main" || name == "master"
}

/// `otherDefaultBranch`: main for master and master for main.
fn other_default_branch(name: &str) -> &'static str {
    if name == "main" { "master" } else { "main" }
}

/// `branchFilterEntry`: an entry of a branch filter that the rule may report.
struct BranchFilterEntry<'a> {
    value: &'a Str,
    filter: &'a WebhookEventFilter,
    event: &'a str,
    where_: &'static str,
    ignore: bool,
}

impl Pass for RuleUnmatchedBranchFilter {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let pedantic = self.base.pedantic(ID);
        let mut entries = Vec::new();
        for e in n.on.iter().flatten() {
            let Event::Webhook(hook) = e else { continue };
            if !BRANCH_FILTER_EVENTS.contains(&hook.hook.value.as_str()) {
                continue;
            }
            for (filter, where_, ignore) in
                [(&hook.branches, "branches", false), (&hook.branches_ignore, "branches-ignore", true)]
            {
                let Some(filter) = filter else { continue };
                if ignore && !pedantic {
                    continue;
                }
                for v in &filter.values {
                    // Without the option pedantic only master and main of "branches" can be reported, and only when the
                    // filter cannot match the other one, which is then the default branch
                    if is_plain_branch_name(&v.value)
                        && (pedantic
                            || is_swapped_default_branch(&v.value)
                                && !branch_filter_may_match(filter, other_default_branch(&v.value)))
                    {
                        entries.push(BranchFilterEntry { value: v, filter, event: &hook.hook.value, where_, ignore });
                    }
                }
            }
        }
        if entries.is_empty() {
            return Ok(());
        }
        if self.branches.is_none()
            && let Some(load) = self.load.take()
        {
            self.branches = load();
        }
        let Some(branches) = self.branches.clone() else { return Ok(()) };
        for e in entries {
            let v = e.value;
            match branches.has(&v.value) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => {
                    // The branch may exist: nothing is reported, and the rule counts as skipped
                    if let Some(skip) = &self.skip {
                        skip(&format!("the branch {} was not looked up on GitHub: {err}", go_quote(&v.value)));
                    }
                    continue;
                }
            }
            let def = &branches.default_branch;
            if !e.ignore
                && is_swapped_default_branch(&v.value)
                && is_swapped_default_branch(def)
                && !branch_filter_may_match(e.filter, def)
            {
                self.base.report_id(
                    ID,
                    v.pos,
                    format!(
                        "the entry {} of {} names no branch of the repository, whose default branch is {}, so {} never starts the workflow for {}. replace {} with {}",
                        go_quote(&v.value),
                        go_quote(e.where_),
                        go_quote(def),
                        go_quote(e.event),
                        go_quote(def),
                        go_quote(&v.value),
                        go_quote(def)
                    ),
                );
                continue;
            }
            if !pedantic {
                continue;
            }
            let effect = if e.ignore { "ignores nothing" } else { "matches nothing" };
            self.base.report_id(
                ID,
                v.pos,
                format!(
                    "the entry {} of {} names no branch of the repository, so it {effect}. the branch may have been renamed or deleted, or the entry has a typo. {}",
                    go_quote(&v.value),
                    go_quote(e.where_),
                    branches.source()
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleUnmatchedBranchFilter {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `isPlainBranchName`: whether a filter entry is one branch name, without a wildcard, a negation or an expression.
fn is_plain_branch_name(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['*', '?', '+', '[', ']', '\\', '!'])
        && !s.contains("${{")
        && validate_ref_glob(s).is_empty()
}

/// `branchFilterMayMatch`: whether an entry of the filter can match the branch. An entry that cannot be evaluated (a
/// negation, an expression, a form that `filter_glob_regexp` does not translate) may match.
fn branch_filter_may_match(f: &WebhookEventFilter, branch: &str) -> bool {
    f.values.iter().any(|v| {
        if v.value == branch {
            return true;
        }
        if v.value.starts_with('!') || v.value.contains("${{") || !validate_ref_glob(&v.value).is_empty() {
            return true;
        }
        let Some((src, _, _)) = filter_glob_regexp(&v.value) else { return true };
        GoRegexp::compile(&src).map_or(true, |re| re.is_match(branch))
    })
}

/// Tells whether the repository on GitHub has a branch (`repoBranches.lookup`).
type LookupBranch = Box<dyn Fn(&str) -> GhResult<bool> + Send + Sync>;

/// `repoBranches`: the branches of a repository and its default branch: the ones that a git clone knows and the
/// default branch of its remote origin, or the ones of the repository on GitHub.
pub struct RepoBranches {
    names: HashSet<String>,
    default_branch: String,
    /// "owner/repo" when the branches are the ones of the repository on GitHub, empty when they are the ones of the
    /// clone.
    github: String,
    /// When set, tells whether a branch that `names` does not hold exists: the list of GitHub was cut short.
    lookup: Option<LookupBranch>,
}

impl RepoBranches {
    /// `has`: whether the repository has the branch. An error means that it is not known.
    fn has(&self, name: &str) -> GhResult<bool> {
        if self.names.contains(name) {
            return Ok(true);
        }
        match &self.lookup {
            Some(lookup) => lookup(name),
            None => Ok(false),
        }
    }

    /// `source`: where the branches come from, for the message of a finding.
    fn source(&self) -> String {
        if !self.github.is_empty() {
            return format!(
                "the branches are the ones of {} on GitHub and the local branches of the clone",
                self.github
            );
        }
        "the branches are the ones of the clone, which \"git fetch\" updates".to_string()
    }
}

/// `onlineBranchFilterLimit`: how many branches are listed (one page of the API). A name that the list of a repository
/// with more branches does not hold is looked up on its own.
const ONLINE_BRANCH_FILTER_LIMIT: usize = 100;

/// `onlineRepoBranches`: the branches of the repository on GitHub, with the local branches of the clone at the root,
/// which may not be pushed yet. It returns an error when GitHub does not answer or the local branches cannot be
/// listed, so that the caller falls back to the branches of the clone.
fn online_repo_branches(sess: &Arc<OnlineSession>, slug: &str, root: &str) -> GhResult<RepoBranches> {
    let (owner, repo) = slug.split_once('/').unwrap_or((slug, ""));
    let r = sess.repository(owner, repo)?;
    if r.default_branch.is_empty() {
        return Err(GhError::msg("GitHub did not name the default branch"));
    }
    let l = sess.branches(owner, repo, ONLINE_BRANCH_FILTER_LIMIT)?;
    let mut names: HashSet<String> = HashSet::from([r.default_branch.clone()]);
    names.extend(l.branches.iter().map(|b| b.name.clone()));
    names.extend(read_local_branches(root).map_err(GhError::msg)?);
    let lookup = l.truncated.then(|| {
        let (sess, owner, repo) = (sess.clone(), owner.to_string(), repo.to_string());
        Box::new(move |name: &str| sess.branch_commit(&owner, &repo, name).map(|(_, found)| found)) as LookupBranch
    });
    Ok(RepoBranches { names, default_branch: r.default_branch.clone(), github: slug.to_string(), lookup })
}

/// `localBranchCache`: the local branches of each root.
static LOCAL_BRANCH_CACHE: LazyLock<Mutex<LocalBranchCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

type LocalBranchCache = HashMap<String, (Instant, Vec<String>)>;

/// `readLocalBranches`: the local branches (refs/heads) of the git repository at the root, nothing when it is not the
/// root of one, and an error when git cannot list them. An answer is kept for `REPO_PATHS_TTL` like the one of
/// `read_repo_branches`; a failure is not.
fn read_local_branches(root: &str) -> Result<Vec<String>, String> {
    let mut cache = LOCAL_BRANCH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, names)) = cache.get(root)
        && at.elapsed() < REPO_PATHS_TTL
    {
        return Ok(names.clone());
    }
    let mut names = Vec::new();
    if std::fs::metadata(gopath::join(&[root, ".git"])).is_ok() {
        let deadline = std::time::Instant::now() + GIT_READ_TIMEOUT;
        let out = git_output(root, &["for-each-ref", "--format=%(refname)", "refs/heads/"], deadline)
            .map_err(|e| format!("the local branches of the clone could not be listed: {e}"))?;
        for r in out.split('\n') {
            if let Some(name) = r.trim_matches(go_space).strip_prefix("refs/heads/")
                && !name.is_empty()
            {
                names.push(name.to_string());
            }
        }
    }
    cache.insert(root.to_string(), (Instant::now(), names.clone()));
    Ok(names)
}

/// The standard output of `git <args>` in the root, or the error of the command as Go's `exec` prints it.
fn git_output(root: &str, args: &[&str], deadline: std::time::Instant) -> Result<String, String> {
    match git_read_command(root, args).and_then(|mut cmd| output_until(&mut cmd, deadline)) {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(out) => Err(match out.status.code() {
            Some(c) => format!("exit status {c}"),
            None => "signal: killed".to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("exec: \"git\": executable file not found in $PATH".to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err("context deadline exceeded".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

type RepoBranchesCache = HashMap<String, (Instant, Option<Arc<RepoBranches>>)>;

/// `repoBranchesCache`.
static REPO_BRANCHES_CACHE: LazyLock<Mutex<RepoBranchesCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// `readRepoBranches`: the branches of the git repository at the root, or `None` when the clone cannot say which
/// branches the repository has. The answer is kept for `REPO_PATHS_TTL`, because the workflows of a run are linted one
/// after another.
fn read_repo_branches(root: &str) -> Option<Arc<RepoBranches>> {
    let mut cache = REPO_BRANCHES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, b)) = cache.get(root)
        && at.elapsed() < REPO_PATHS_TTL
    {
        return b.clone();
    }
    let b = git_repo_branches(root).map(Arc::new);
    cache.insert(root.to_string(), (Instant::now(), b.clone()));
    b
}

/// `gitRepoBranches`.
fn git_repo_branches(root: &str) -> Option<RepoBranches> {
    if std::fs::metadata(gopath::join(&[root, ".git"])).is_err() {
        return None; // not the root of a git repository (or a jj workspace that is not colocated)
    }
    let deadline = std::time::Instant::now() + GIT_READ_TIMEOUT;
    let git = |args: &[&str]| git_output(root, args, deadline).ok();

    // A single-branch clone, a shallow clone and the checkout of a CI job do not have every branch
    let fetch = git(&["config", "--get-all", "remote.origin.fetch"])?;
    let mut all = false;
    for l in fetch.split('\n') {
        let l = l.trim_matches(go_space);
        if l.starts_with('^') {
            return None; // a negative refspec leaves out branches that the repository may have
        }
        if l.strip_prefix('+').unwrap_or(l) == "refs/heads/*:refs/remotes/origin/*" {
            all = true;
        }
    }
    if !all {
        return None;
    }
    let head = git(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])?;
    let def = head.trim_matches(go_space).strip_prefix("refs/remotes/origin/")?;
    if def.is_empty() {
        return None;
    }

    let out = git(&["remote"])?;
    let remotes: Vec<String> = out
        .split('\n')
        .map(|r| r.trim_matches(go_space))
        .filter(|r| !r.is_empty())
        .map(|r| format!("refs/remotes/{r}/"))
        .collect();
    let out = git(&["for-each-ref", "--format=%(refname)", "refs/heads/", "refs/remotes/"])?;
    let mut names = HashSet::new();
    let mut has_default = false;
    let default_ref = format!("refs/remotes/origin/{def}");
    for r in out.split('\n') {
        let r = r.trim_matches(go_space);
        if r == default_ref {
            has_default = true;
        }
        if let Some(name) = r.strip_prefix("refs/heads/") {
            names.insert(name.to_string());
            continue;
        }
        if let Some(name) = remotes.iter().filter_map(|p| r.strip_prefix(p.as_str())).find(|n| *n != "HEAD") {
            names.insert(name.to_string());
        }
    }
    if !has_default {
        // origin/HEAD names a branch that was pruned (git fetch does not update origin/HEAD): the clone is out of date,
        // even when a local branch has the old name
        return None;
    }
    Some(RepoBranches { names, default_branch: def.to_string(), github: String::new(), lookup: None })
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::NotApplicable, action_except: &[], new: new_rule };

fn new_rule(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let enabled = match &env.config {
        Some(c) => c.rule_enabled(ID),
        None => Config::default().rule_enabled(ID),
    };
    if !enabled {
        return Vec::new();
    }
    let Some(root) = env.project_root else {
        env.skip("the workflow does not belong to a project, so there are no branches to match");
        return Vec::new();
    };
    let p = if gopath::is_abs(env.path) { env.path.to_string() } else { gopath::join(&[env.cwd, env.path]) };
    if check_workflow_rel(root, &gopath::abs(&p)).is_none() {
        env.skip(
            "the file is not a workflow in .github/workflows of the repository, so its branch filters are not the ones of the repository",
        );
        return Vec::new();
    }
    let report_generated = env
        .config
        .as_ref()
        .and_then(|c| c.generated_files.as_deref())
        .is_some_and(|g| g == jactionlint_config::GENERATED_FILES_REPORT);
    if is_generated_source(env.src) && !report_generated {
        env.skip("the file is generated, its filters come from another file");
        return Vec::new();
    }
    const INCOMPLETE: &str = "the clone may not know every branch of the repository: origin does not fetch every branch, or refs/remotes/origin/HEAD is not set";
    if let Some(sess) = env.online.clone() {
        let slug = env.repository();
        if !slug.is_empty() {
            // GitHub is asked only for a workflow that has an entry to look at. When it cannot answer the clone is
            // read, and when the clone does not know every branch the rule is marked as skipped
            let (log, skip, root) = (env.verbose_log.clone(), env.skip_later(), root.to_string());
            let mut r = RuleUnmatchedBranchFilter::new(None);
            r.skip = Some(skip.clone());
            r.load = Some(Box::new(move || {
                let err = match online_repo_branches(&sess, &slug, &root) {
                    Ok(b) => return Some(Arc::new(b)),
                    Err(e) => e,
                };
                if let Some(log) = &log {
                    log(&format!(
                        "Rule \"{ID}\": the branches of {slug} were not read ({err}), so the ones of the clone are used"
                    ));
                }
                let b = read_repo_branches(&root);
                if b.is_none() {
                    skip(INCOMPLETE);
                }
                b
            }));
            return vec![Box::new(r)];
        }
    }
    // The branches are read here and not in the visit, so that the rule is marked as skipped when the clone does not
    // know them: an ignore comment for a finding of a full clone then is not unused in a CI checkout
    let Some(branches) = read_repo_branches(root) else {
        env.skip(INCOMPLETE);
        return Vec::new();
    };
    vec![Box::new(RuleUnmatchedBranchFilter::new(Some(branches)))]
}
