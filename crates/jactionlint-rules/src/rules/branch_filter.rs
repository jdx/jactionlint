//! The port of rule_branch_filter.go: the entries of `branches` which name a branch that the repository does not
//! have.
//!
//! GitHub starts a workflow for a push or a pull request only when the branch matches the `branches` filter. A
//! workflow copied from a repository whose default branch is `master` into one whose default branch is `main` (or the
//! other way round), or a repository whose default branch was renamed, keeps `branches: [master]`: the workflow never
//! runs for the default branch, and nothing turns red. The rule reports that case. With the option pedantic it
//! reports every entry that is a plain branch name and names no branch, in `branches` and `branches-ignore`.
//!
//! The branches are the ones of the git clone: the local branches and the remote-tracking branches of every remote.
//! The rule is careful about what it calls a branch that does not exist, because the clone may not know every branch
//! (see rule_branch_filter.go): it runs only for a workflow in .github/workflows of the root of a git repository whose
//! remote origin fetches every branch and has refs/remotes/origin/HEAD, and an entry with a wildcard, a negation or an
//! expression is skipped.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use jactionlint_config::Config;
use jactionlint_config::gopath;
use jactionlint_config::goregex::GoRegexp;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Event, Str, WebhookEventFilter, Workflow, go_space};
use jactionlint_workflow::git::{git_read_command, output_until};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::glob_pattern::validate_ref_glob;
use crate::rules::paths_filter::{REPO_PATHS_TTL, filter_glob_regexp};
use crate::rules::unreachable_required_check::check_workflow_rel;
use crate::support::generated::is_generated_source;

const ID: &str = "unmatched-branch-filter";

/// The time which the git commands that read the branches of a clone have together, as the context of v2.
const GIT_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// `RuleUnmatchedBranchFilter`.
pub struct RuleUnmatchedBranchFilter {
    base: RuleBase,
    branches: Arc<RepoBranches>,
}

impl RuleUnmatchedBranchFilter {
    /// `NewRuleUnmatchedBranchFilter`: the rule for the branches of a repository.
    pub fn new(branches: Arc<RepoBranches>) -> RuleUnmatchedBranchFilter {
        RuleUnmatchedBranchFilter {
            base: RuleBase::new(
                ID,
                "Checks that the plain branch names of \"branches:\" are branches of the repository",
            ),
            branches,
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
        let branches = self.branches.clone();
        for e in entries {
            let v = e.value;
            if branches.has(&v.value) {
                continue;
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

/// `repoBranches`: the branches that a git clone knows and the default branch of its remote origin.
#[derive(Debug)]
pub struct RepoBranches {
    names: HashSet<String>,
    default_branch: String,
}

impl RepoBranches {
    /// `has`: whether the repository has the branch.
    fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// `source`: where the branches come from, for the message of a finding.
    fn source(&self) -> String {
        "the branches are the ones of the clone, which \"git fetch\" updates".to_string()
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
    let deadline = Instant::now() + GIT_READ_TIMEOUT;
    let git = |args: &[&str]| -> Option<String> {
        let out = output_until(&mut git_read_command(root, args).ok()?, deadline).ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };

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
    Some(RepoBranches { names, default_branch: def.to_string() })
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
    // The branches are read here and not in the visit, so that the rule is marked as skipped when the clone does not
    // know them: an ignore comment for a finding of a full clone then is not unused in a CI checkout
    let Some(branches) = read_repo_branches(root) else {
        env.skip(
            "the clone may not know every branch of the repository: origin does not fetch every branch, or refs/remotes/origin/HEAD is not set",
        );
        return Vec::new();
    };
    vec![Box::new(RuleUnmatchedBranchFilter::new(branches))]
}
