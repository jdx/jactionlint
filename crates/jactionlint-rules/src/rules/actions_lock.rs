//! The port of rule_actions_lock.go and of the part of actions_lock.go which applies the lock file to a workflow
//! (`lockScope`, `workflowLock`). The rule `actions-lock` holds the workflows of a repository which has the Actions
//! lock file of GitHub, `.github/workflows/actions.lock`, to it: every action of a workflow which the lock file lists
//! must be listed for it. The checks of the lock file itself ([`check_lock_file`]) run when the linter lints that
//! file. The fixes which prune the stale entries (actions_lock_fix.go) are in the module `fix`: the linter attaches
//! them after the ignores ([`LockPrunes::attach`]).
//! With --online, `checkOnline` (the rule `actions-lock-drift`) compares the pins of the lock file with GitHub.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use jactionlint_config::{Config, gopath};
use jactionlint_core::gofmt::{go_quote, go_to_lower, quotes};
use jactionlint_core::{Error, NoFix, NoFixCode};
use jactionlint_dependabot::actions_lock::{
    ACTIONS_LOCK_PATH, ACTIONS_LOCK_VERSIONS, ActionsLock, LockDependency, LockState, is_lock_commit, lock_commit_hex,
};
use jactionlint_workflow::ast::{Exec, ExecAction, Step, Workflow, walk_steps};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::graph::{CallGraph, NodeKind, local_target};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef, is_hex};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::support::github::{valid_github_owner, valid_github_repo};
use crate::support::helpers::rule_enabled;
use crate::support::popular::comment_version;
use fix::LockPrune;
pub use fix::{LockPrunes, lock_no_fix_shape};
use jactionlint_github::OnlineSession;
use jactionlint_github::session::{CommitOrigin, DEFAULT_IMPOSTOR_MAX_BRANCHES, short_sha};

/// The rule ID of the offline checks (`actionsLockID`).
pub const ID: &str = "actions-lock";

/// The rule ID of the online checks (`actionsLockDriftID`).
pub const DRIFT_ID: &str = "actions-lock-drift";

/// `lockNoFixWrite`: the reason a missing entry has no fix.
pub fn lock_no_fix_write() -> NoFix {
    NoFix {
        code: NoFixCode::NeedsJudgment,
        reason: "an entry of the lock file is resolved on GitHub, with the actions which a composite action runs, and jactionlint does not write one: run `gh actions-lock`".to_string(),
        option: String::new(),
    }
}

/// `lockNoFixEdit`: the reason an entry which does not follow the format has no fix.
pub fn lock_no_fix_edit() -> NoFix {
    NoFix {
        code: NoFixCode::NeedsJudgment,
        reason: "the entry does not follow the format and which value is right is not known: correct it by hand, or write the file again with `gh actions-lock --relock`".to_string(),
        option: String::new(),
    }
}

/// `workflowKeyOf`: the path of the file relative to the root of the repository with slashes, the key of the file in
/// the lock file. Empty when the file is not in the repository.
pub fn workflow_key_of(root: &str, file: &str) -> String {
    let root = gopath::abs(root);
    if !gopath::is_path_in_dir(&root, file) {
        return String::new();
    }
    gopath::rel_slash(&root, file).unwrap_or_default()
}

/// `lockScope`: the usable lock file of the repository and the workflows it has to say something about for the file
/// being linted: the file itself for a workflow, the workflows which run it for an action. `None` when there is none.
pub struct LockScope {
    pub lock: Arc<ActionsLock>,
    pub keys: Vec<String>,
}

/// `RuleEnv.lockScope`.
pub fn lock_scope(env: &RuleEnv<'_>) -> Option<LockScope> {
    let root = env.project_root?;
    let lock = env.actions_lock.as_ref().filter(|l| l.usable())?;
    let keys = if env.action {
        env.lock_workflows.clone()
    } else {
        let p = if gopath::is_abs(env.path) { env.path.to_string() } else { gopath::join(&[env.cwd, env.path]) };
        let k = workflow_key_of(root, &gopath::abs(&p));
        if k.is_empty() { Vec::new() } else { vec![k] }
    };
    if keys.is_empty() {
        return None;
    }
    Some(LockScope { lock: lock.clone(), keys })
}

/// `workflowLock`: the lock file as it holds the file being linted to itself: every workflow of the scope is listed.
pub struct WorkflowLock {
    lock: Arc<ActionsLock>,
    keys: Vec<String>,
}

impl WorkflowLock {
    /// `RuleEnv.workflowLock`: `None` when there is nothing to apply.
    pub fn of(env: &RuleEnv<'_>) -> Option<WorkflowLock> {
        let sc = lock_scope(env)?;
        if !sc.keys.iter().all(|k| sc.lock.lists_workflow(k)) {
            return None;
        }
        Some(WorkflowLock { lock: sc.lock, keys: sc.keys })
    }

    /// `pins`: whether the lock file pins the action for every workflow of the scope.
    pub fn pins(&self, u: &UsesRef) -> bool {
        self.keys.iter().all(|k| self.lock.pins_action(k, u))
    }
}

/// `RuleActionsLock`.
pub struct RuleActionsLock {
    base: RuleBase,
    scope: LockScope,
    /// The file is the metadata of an action.
    action: bool,
    comments: Option<CommentIndex>,
    /// The workflows already reported as not listed.
    unlisted: HashSet<String>,
}

impl RuleActionsLock {
    /// `NewRuleActionsLock`.
    pub fn new(scope: LockScope) -> RuleActionsLock {
        RuleActionsLock {
            base: RuleBase::new(
                ID,
                "Checks that the actions of a workflow are in the Actions lock file when the repository has one",
            ),
            scope,
            action: false,
            comments: None,
            unlisted: HashSet::new(),
        }
    }

    /// `subject`: the workflow as the messages name it.
    fn subject(&self, key: &str) -> String {
        if self.action {
            format!("workflow {}, which runs this action", go_quote(key))
        } else {
            "this workflow".to_string()
        }
    }

    /// `checkVersionComment`: with pedantic, the version comment of a `uses:` pinned to a commit names the version
    /// which the lock file resolved the commit from.
    fn check_version_comment(&mut self, e: &ExecAction, u: &UsesRef, dep: Option<&LockDependency>) {
        let Some(dep) = dep else { return };
        if !self.base.pedantic(ID) || u.ref_kind != RefKind::FullSha || !dep.has_ref {
            return;
        }
        let Some(uses) = &e.uses else { return };
        let Some(c) = self.comments.as_ref().and_then(|c| c.inline(uses.pos.line)) else { return };
        let Some(comment_v) = comment_version(&c.text) else { return };
        let text = c.text.clone();
        let Some(lock_v) = comment_version(&dep.reference) else { return };
        if version_covers(&comment_v, &lock_v) {
            return; // The lock file has a branch, or the comment names the version, or its major or minor release
        }
        let m = format!(
            "the version comment {} of {} names another version than the lock file, which resolved this commit from {}. update the comment, or run `gh actions-lock` if the commit changed",
            go_quote(&format!("# {text}")),
            go_quote(&u.raw),
            go_quote(&dep.reference)
        );
        self.base.report_id(ID, uses.pos, m);
        self.base.no_fix_last(NoFix {
            code: NoFixCode::NeedsJudgment,
            reason: "whether the comment or the commit is wrong is for a person to tell".to_string(),
            option: String::new(),
        });
    }
}

/// `versionCovers`: whether the version of the comment is the one of the lock file, or its major or minor release
/// ("v4" covers "v4.2.1").
pub fn version_covers(comment: &str, locked: &str) -> bool {
    let c = go_to_lower(comment.trim_start_matches(['v', 'V']));
    let l = go_to_lower(locked.trim_start_matches(['v', 'V']));
    l == c || l.starts_with(&format!("{c}."))
}

impl Pass for RuleActionsLock {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.action = n.action.is_some();
        self.comments = Some(n.comments.clone());
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Action(e)) = &n.exec else { return Ok(()) };
        let Some(uses) = &e.uses else { return Ok(()) };
        if uses.contains_expression() {
            return Ok(());
        }
        let u = UsesRef::parse(&uses.value);
        if u.kind != UsesKind::Action || u.dynamic {
            return Ok(()); // Local actions, Docker images and reusable workflows are not part of the lock file
        }
        let lock = self.scope.lock.clone();
        let mut comment_checked = false;
        for key in self.scope.keys.clone() {
            if !lock.lists_workflow(&key) {
                if self.base.pedantic(ID) && self.unlisted.insert(key.clone()) {
                    let m = format!(
                        "{} is not listed in {ACTIONS_LOCK_PATH}, which the repository has, so it is not held to the lock file: its actions can change without notice. run `gh actions-lock` to add it",
                        self.subject(&key)
                    );
                    self.base.report_id(ID, uses.pos, m);
                    self.base.no_fix_last(lock_no_fix_write());
                }
                continue;
            }
            let (state, dep, others) = lock.lookup(&key, &u);
            match state {
                LockState::Missing => {
                    let m = format!(
                        "action {} is not in {ACTIONS_LOCK_PATH} for {}. a workflow which the lock file lists must list every action it uses. run `gh actions-lock` to add it",
                        go_quote(&u.raw),
                        self.subject(&key)
                    );
                    self.base.report_id(ID, uses.pos, m);
                    self.base.no_fix_last(lock_no_fix_write());
                }
                LockState::OtherRef => {
                    let m = format!(
                        "action {} is not in {ACTIONS_LOCK_PATH} for {}, which pins {} at {}. the ref was changed after the lock file was written. run `gh actions-lock` to lock the new ref",
                        go_quote(&u.raw),
                        self.subject(&key),
                        go_to_lower(&format!("{}/{}", u.owner, u.repo)),
                        quotes(&others)
                    );
                    self.base.report_id(ID, uses.pos, m);
                    self.base.no_fix_last(lock_no_fix_write());
                }
                LockState::Listed => {
                    if !comment_checked {
                        comment_checked = true;
                        self.check_version_comment(e, &u, dep);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleActionsLock {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    // the actions the steps use, against the lock file of the workflows which run the action
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let Some(scope) = lock_scope(env) else { return Vec::new() };
        if !rule_enabled(env.config.as_deref(), ID) {
            return Vec::new();
        }
        vec![Box::new(RuleActionsLock::new(scope))]
    },
};

/// `reLockVersion`: a version of the format, which a lock file of an unknown version may still be.
static RE_LOCK_VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?[0-9]+\.[0-9]+\.[0-9]+$").unwrap());

/// `reLockHostname`: github.com or a tenant of GHE.com.
static RE_LOCK_HOSTNAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(github\.com|[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.ghe\.com)$").unwrap());

/// `isFullSHARef`: the ref is a full commit SHA.
fn is_full_sha_ref(r: &str) -> bool {
    (r.len() == 40 || r.len() == 64) && is_hex(r)
}

/// `checkLockWorkflowPath`: what is wrong with the path of a workflow in the lock file, empty when nothing is.
pub fn check_lock_workflow_path(p: &str) -> &'static str {
    if p.starts_with('/') {
        return "must be relative to the root of the repository";
    }
    if p.contains(['\\', ':']) {
        return "must not contain a backslash or a colon";
    }
    if p.split('/').any(|s| s == "..") {
        return "must not go up to a parent directory";
    }
    // Go ranges over the runes: an invalid byte is U+FFFD, which is not a control character
    if p.chars().any(|r| (r as u32) < 0x20 || r as u32 == 0x7f) {
        return "must not contain control characters";
    }
    ""
}

/// `lockUsage`: the actions which a workflow uses, with the ones of the local actions it runs.
struct LockUsage {
    /// The canonical keys "owner/repo@ref", and for a commit SHA the key with the SHA in lower case.
    keys: HashSet<String>,
    /// Every `uses:` which the workflow runs was read: none has an expression and every file parsed.
    complete: bool,
}

/// `lockFileChecks`: the checks of the lock file itself. They run for the file .github/workflows/actions.lock, which
/// the linter lints in repository mode.
struct LockFileChecks<'a> {
    base: RuleBase,
    lock: ActionsLock,
    /// The root of the repository, if the file is in one (`project`).
    root: Option<&'a str>,
    graph: Option<&'a CallGraph>,
    /// The findings of the entries which nothing uses. They get their fixes once the ignores have dropped what they
    /// drop: a fix must not delete an entry whose finding was ignored.
    prunes: Vec<LockPrune>,
    /// What a workflow which stays uses was not read: a fix then keeps the dependencies, which that workflow may use.
    unknown_usage: bool,
}

/// The online session of the linter for the lock file, asked for only when actions-lock-drift runs: `None` without
/// the online checks, an error when they cannot run.
pub type OnlineOf<'a> = &'a dyn Fn() -> Result<Option<Arc<OnlineSession>>, String>;

/// `checkActionsLock`: the findings of the lock file at the path with the content, and those of the entries which
/// nothing uses, whose fixes the linter attaches after it added what every file gets (the ignores).
pub fn check_lock_file(
    path: &str,
    content: &[u8],
    root: Option<&str>,
    graph: Option<&CallGraph>,
    cfg: Option<&Arc<Config>>,
    online: OnlineOf<'_>,
) -> Result<(Vec<Error>, LockPrunes), String> {
    let mut c = LockFileChecks {
        base: RuleBase::new(ID, "Checks the Actions lock file"),
        lock: ActionsLock::parse_content(path, content),
        root,
        graph,
        prunes: Vec::new(),
        unknown_usage: false,
    };
    if let Some(cfg) = cfg {
        c.base.set_config(cfg.clone());
    }
    if rule_enabled(cfg.map(|c| c.as_ref()), ID) {
        c.run();
    }
    if rule_enabled(cfg.map(|c| c.as_ref()), DRIFT_ID)
        && c.lock.usable()
        && let Some(sess) = online()?
    {
        c.check_online(&sess);
    }
    let errs = c.base.take_errs();
    Ok((errs, LockPrunes::new(c.lock, content, c.prunes, !c.unknown_usage)))
}

/// `reFullVersion`: a version with all three numbers, v4.2.1, which names one release for good.
static RE_FULL_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[vV]?[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$").unwrap());

impl LockFileChecks<'_> {
    /// `checkOnline`: compares the pins of the lock file with GitHub: the repository is the one which was locked (it
    /// was not deleted and created again under the same name), it was not renamed or transferred, the commit is part
    /// of the history of the repository, and a version tag still points at the locked commit.
    fn check_online(&mut self, sess: &OnlineSession) {
        let limit = match self.base.config().and_then(|c| c.rule_option_number("impostor-commit", "max-branches")) {
            Some(v) => usize::try_from(v as i64).unwrap_or(0),
            None => DEFAULT_IMPOSTOR_MAX_BRANCHES,
        };
        let mut deps = self.lock.dependencies.clone();
        deps.sort_by_key(|d| d.line);
        for d in &deps {
            if (!d.hostname.is_empty() && d.hostname != "github.com") || sess.stopped().is_some() {
                continue; // Another instance than the one the client talks to
            }
            let hex = lock_commit_hex(&d.commit);
            if hex.is_empty() || !valid_github_owner(&d.pin.owner) || !valid_github_repo(&d.pin.repo) {
                continue;
            }
            let sha = hex.to_lowercase();
            let (owner, repo) = (d.pin.owner.as_str(), d.pin.repo.as_str());
            let slug = format!("{owner}/{repo}");

            let Ok(info) = sess.repository(owner, repo) else {
                continue; // Not found can be a private repository: no verdict
            };
            let owner_id = info.owner.as_ref().map_or(0, |o| o.id);
            if info.id != 0 && d.repo_id > 0 && info.id != d.repo_id {
                // The ID stays when a repository is renamed or transferred, so another one means another repository
                let m = format!(
                    "{slug} is not the repository which was locked any more: the lock file has repo_id {}, GitHub has repo_id {} for the name. it was deleted and created again, or the name was taken over. do not run `gh actions-lock --relock` before you know why",
                    d.repo_id, info.id
                );
                self.report_drift(d, m);
                continue;
            }
            if (owner_id != 0 && d.owner_id > 0 && owner_id != d.owner_id)
                || (!info.full_name.is_empty() && !jactionlint_core::gofmt::go_equal_fold(&info.full_name, &slug))
            {
                let now = if info.full_name.is_empty() {
                    format!("{slug} (owner_id {owner_id} now, the lock file has {})", d.owner_id)
                } else {
                    info.full_name.clone()
                };
                let m = format!(
                    "{slug} was renamed or transferred to {now}. the lock file still has the old name, which the runner refuses. update `uses:` and run `gh actions-lock`"
                );
                self.report_drift(d, m);
                continue;
            }

            if sha.len() != 40 {
                continue; // The client looks commits up by SHA-1: the identity of the repository was checked above
            }
            if d.has_ref
                && RE_FULL_VERSION.is_match(&d.reference)
                && let Ok((tag_sha, true)) = sess.tag_commit(owner, repo, &d.reference)
                && !tag_sha.eq_ignore_ascii_case(&sha)
            {
                let m = format!(
                    "tag {} of {slug} points to commit {} now, but the lock file has {}. a version tag was moved, which is how a compromised release can look. check the tag before you run `gh actions-lock --relock`",
                    go_quote(&d.reference),
                    short_sha(&tag_sha),
                    short_sha(&sha)
                );
                self.report_drift(d, m);
                continue;
            }
            if let Ok(CommitOrigin::Impostor) = sess.commit_origin(owner, repo, &sha, limit) {
                let m = format!(
                    "the locked commit {} is on no branch or tag of {slug}. it can come from a fork of the repository, where anyone can create a commit that looks like part of it (an impostor commit), or the branch which had it was rewritten",
                    short_sha(&sha)
                );
                self.report_drift(d, m);
            }
        }
    }

    /// `reportDrift`.
    fn report_drift(&mut self, d: &LockDependency, msg: String) {
        let pos = jactionlint_workflow::ast::Pos::new(d.line.max(1), d.col.max(1));
        self.base.report_id(DRIFT_ID, pos, msg);
    }
}

impl LockFileChecks<'_> {
    /// `report`: a finding about an entry which does not follow the format.
    fn report(&mut self, line: usize, col: usize, msg: String) {
        self.report_fix(Some(lock_no_fix_edit()), line, col, msg);
    }

    /// `reportFix` without the fix: the position is at least 1:1.
    fn report_fix(&mut self, why: Option<NoFix>, line: usize, col: usize, msg: String) {
        let pos = jactionlint_workflow::ast::Pos::new(line.max(1), col.max(1));
        self.base.report_id(ID, pos, msg);
        if let Some(why) = why {
            self.base.no_fix_last(why);
        }
    }

    /// A finding of an entry which nothing uses (`reportFix` without a fix and a reason, and its `lockPrune`), whose
    /// fix the linter attaches after the ignores.
    fn report_prune(&mut self, line: usize, col: usize, msg: String, entry: impl FnOnce(&mut LockPrune)) {
        let mut p = LockPrune {
            line: line.max(1),
            col: col.max(1),
            message: msg.clone(),
            desc: String::new(),
            workflows: Vec::new(),
            pins: Vec::new(),
            deps: Vec::new(),
        };
        entry(&mut p);
        self.report_fix(None, line, col, msg);
        self.prunes.push(p);
    }

    fn run(&mut self) {
        for p in self.lock.problems.clone() {
            self.report(p.line, p.col, p.msg);
        }
        if self.lock.is_fatal() {
            return;
        }
        let version = self.lock.version.clone();
        if !version.is_empty() && !ACTIONS_LOCK_VERSIONS.contains(&version.as_str()) {
            if !RE_LOCK_VERSION.is_match(&version) {
                let m = format!(
                    "version {} is not a version of the lock file format (the current one is v0.0.3)",
                    go_quote(&version)
                );
                self.report(self.lock.version_line, self.lock.version_col, m);
            }
            return; // A version whose shape is not known: nothing else is read from it
        }
        self.check_dependencies();
        self.check_workflows();
        if self.root.is_some() {
            self.check_usage();
        }
    }

    fn check_dependencies(&mut self) {
        let deps = self.lock.dependencies.clone();
        for d in &deps {
            let name = go_quote(&d.pin.raw);
            if !d.has_ref {
                let m = format!("dependency {name} has no \"ref\", the ref which its commit was resolved from");
                self.report(d.line, d.col, m);
            } else if d.reference != d.pin.reference && !is_full_sha_ref(&d.pin.reference) {
                let m = format!(
                    "\"ref\" {} of dependency {name} differs from the ref of its key, so the file was edited by hand",
                    go_quote(&d.reference)
                );
                self.report(d.ref_line, d.ref_col, m);
            }
            if !d.has_commit {
                self.report(d.line, d.col, format!("dependency {name} has no \"commit\""));
            } else if !is_lock_commit(&d.commit) {
                let m = format!(
                    "\"commit\" {} of dependency {name} is not a digest: it must be \"sha1-\" and 40 hex digits (or \"sha256-\" and 64)",
                    go_quote(&d.commit)
                );
                self.report(d.commit_line, d.commit_col, m);
            } else if is_full_sha_ref(&d.pin.reference)
                && !lock_commit_hex(&d.commit).eq_ignore_ascii_case(&d.pin.reference)
            {
                let m = format!(
                    "the key of dependency {name} is a commit SHA but \"commit\" {} is another commit",
                    go_quote(&d.commit)
                );
                self.report(d.commit_line, d.commit_col, m);
            }
            if d.owner_id_line == 0 || d.owner_id_bad {
                let m = format!(
                    "\"owner_id\" of dependency {name} must be a positive integer, the ID of the owner of the repository"
                );
                self.report(d.owner_id_line.max(d.line), d.owner_id_col.max(d.col), m);
            }
            if d.repo_id_line == 0 || d.repo_id_bad {
                let m =
                    format!("\"repo_id\" of dependency {name} must be a positive integer, the ID of the repository");
                self.report(d.repo_id_line.max(d.line), d.repo_id_col.max(d.col), m);
            }
            if !d.hostname.is_empty() && !RE_LOCK_HOSTNAME.is_match(&d.hostname) {
                let m = format!(
                    "\"hostname\" {} of dependency {name} must be \"github.com\" or a lower case tenant such as \"octocorp.ghe.com\"",
                    go_quote(&d.hostname)
                );
                self.report(d.line, d.col, m);
            }
            for u in &d.uses {
                if self.lock.dependency(&u.key).is_none() {
                    let m = format!(
                        "{} is used by dependency {name} but has no entry under \"dependencies\"",
                        go_quote(&u.raw)
                    );
                    self.report(u.line, u.col, m);
                }
            }
        }
        self.check_cycles();
    }

    /// `checkCycles`: the first cycle of the dependencies, which the format does not allow. v2's depth-first search is
    /// recursive; here it keeps its own stack, so that a long chain of dependencies cannot overflow the stack of the
    /// thread.
    fn check_cycles(&mut self) {
        #[derive(PartialEq, Clone, Copy)]
        enum State {
            Visiting,
            Done,
        }
        let lock = &self.lock;
        let mut state: HashMap<&str, State> = HashMap::new();
        // Like v2, a caller whose loop goes on after the cycle was found in a dependency it visited reports its own
        // edges back as well: only the entry to a visit checks that a cycle was reported.
        let mut found = Vec::new();
        for root in &lock.dependencies {
            if !found.is_empty() || state.get(root.pin.key.as_str()) == Some(&State::Done) {
                continue;
            }
            state.insert(&root.pin.key, State::Visiting);
            // the dependencies being visited, with the index of the next of their uses
            let mut stack: Vec<(&LockDependency, usize)> = vec![(root, 0)];
            while let Some((d, i)) = stack.last_mut() {
                let d: &LockDependency = d;
                let Some(u) = d.uses.get(*i) else {
                    state.insert(&d.pin.key, State::Done);
                    stack.pop();
                    continue;
                };
                *i += 1;
                let Some(next) = lock.dependency(&u.key) else { continue };
                match state.get(next.pin.key.as_str()) {
                    Some(State::Visiting) => {
                        let m = format!(
                            "dependency {} uses {}, which uses it back: the dependencies must not form a cycle",
                            go_quote(&d.pin.raw),
                            go_quote(&u.raw)
                        );
                        found.push((u.line, u.col, m));
                        // the visit returns without marking the dependency done
                        stack.pop();
                    }
                    Some(State::Done) => {}
                    None if !found.is_empty() => {}
                    None => {
                        state.insert(&next.pin.key, State::Visiting);
                        stack.push((next, 0));
                    }
                }
            }
        }
        for (line, col, m) in found {
            self.report(line, col, m);
        }
    }

    fn check_workflows(&mut self) {
        let workflows = self.lock.workflows.clone();
        for w in &workflows {
            let err = check_lock_workflow_path(&w.key);
            if !err.is_empty() {
                self.report(w.line, w.col, format!("the path of the workflow {} {err}", go_quote(&w.key)));
            }
            for p in &w.pins {
                if self.lock.dependency(&p.key).is_none() {
                    let m = format!(
                        "{} is listed for the workflow {} but has no entry under \"dependencies\"",
                        go_quote(&p.raw),
                        go_quote(&w.key)
                    );
                    self.report(p.line, p.col, m);
                }
            }
        }
    }

    /// `workflowUsage`: the actions which the workflow of the key uses, `None` when the file does not exist.
    fn workflow_usage(&self, root: &str, key: &str) -> Option<LockUsage> {
        let file = gopath::join(&[root, key]);
        let src = match std::fs::read(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            r => r,
        };
        let mut u = LockUsage { keys: HashSet::new(), complete: true };
        let Ok(src) = src else {
            u.complete = false;
            return Some(u);
        };
        let (w, errs) = match jactionlint_yaml::decode_first_document(&src) {
            Ok(text) => jactionlint_workflow::parse(&text),
            Err(_) => (None, Vec::new()),
        };
        let Some(w) = w else {
            u.complete = false;
            return Some(u);
        };
        if !errs.is_empty() {
            u.complete = false;
        }
        self.scan(&w, &mut u);
        Some(u)
    }

    /// Adds to `u` the actions which the workflow uses, with the ones of each local action it reaches, read once. The
    /// local actions are followed with a work list rather than recursion, so that a long chain of them cannot
    /// overflow the stack. What is found is a set, so the order of the walk does not change it.
    fn scan(&self, w: &Workflow, u: &mut LockUsage) {
        fn add(u: &mut LockUsage, r: &UsesRef) {
            let nwo = go_to_lower(&format!("{}/{}", r.owner, r.repo));
            u.keys.insert(format!("{nwo}@{}", r.reference));
            if r.ref_kind == RefKind::FullSha {
                u.keys.insert(format!("{nwo}@{}", go_to_lower(&r.reference)));
            }
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut todo = vec![w];
        while let Some(w) = todo.pop() {
            for j in w.jobs.iter().flat_map(|m| m.values()) {
                if let Some(uses) = j.workflow_call.as_ref().and_then(|c| c.uses.as_ref()) {
                    if uses.contains_expression() {
                        u.complete = false;
                    }
                    let r = UsesRef::parse(&uses.value);
                    if r.kind == UsesKind::ReusableWorkflow && !r.dynamic {
                        add(u, &r);
                    }
                }
                let mut steps: Vec<&Step> = Vec::new();
                walk_steps(j.steps.as_deref().unwrap_or_default(), &mut |s| steps.push(s));
                for s in steps {
                    let Some(Exec::Action(e)) = &s.exec else { continue };
                    let Some(uses) = &e.uses else { continue };
                    if uses.contains_expression() {
                        u.complete = false;
                        continue;
                    }
                    if let Some(t) = local_target(&uses.value) {
                        if t.kind != NodeKind::Action || !seen.insert(t.path.clone()) {
                            continue;
                        }
                        match self.graph.and_then(|g| g.action(&t.path).map(|a| (g, a))) {
                            Some((g, act)) => {
                                if !action_reads_clean(g, &t.path) {
                                    u.complete = false;
                                }
                                todo.push(act);
                            }
                            None => u.complete = false,
                        }
                        continue;
                    }
                    let r = UsesRef::parse(&uses.value);
                    if r.kind != UsesKind::Action {
                        continue;
                    }
                    add(u, &r);
                }
            }
        }
    }

    /// `checkUsage`: the entries which no workflow uses any more.
    fn check_usage(&mut self) {
        let Some(root) = self.root else { return };
        let mut all_known = true;
        let mut reached: HashSet<String> = HashSet::new();
        // with a work list rather than recursion, so that a long chain of dependencies cannot overflow the stack
        fn reach(lock: &ActionsLock, key: &str, reached: &mut HashSet<String>) {
            let mut todo = vec![key.to_string()];
            while let Some(key) = todo.pop() {
                if !reached.insert(key.clone()) {
                    continue;
                }
                if let Some(d) = lock.dependency(&key) {
                    todo.extend(d.uses.iter().map(|u| u.key.clone()));
                }
            }
        }
        let workflows = self.lock.workflows.clone();
        for (wi, w) in workflows.iter().enumerate() {
            if !check_lock_workflow_path(&w.key).is_empty() {
                all_known = false;
                self.unknown_usage = true;
                continue;
            }
            let Some(usage) = self.workflow_usage(root, &w.key) else {
                let m = format!(
                    "the workflow {} does not exist, so its entry is stale. run `gh actions-lock` to prune it",
                    go_quote(&w.key)
                );
                self.report_prune(w.line, w.col, m, |p| {
                    p.desc = format!("Remove the entry of the workflow {}, which does not exist", w.key);
                    p.workflows = vec![wi];
                });
                all_known = false; // The dependencies it left are pruned with it: they are not reported one by one
                continue;
            };
            for p in &w.pins {
                reach(&self.lock, &p.key, &mut reached);
            }
            if !usage.complete {
                all_known = false;
                self.unknown_usage = true;
                continue;
            }
            for (i, p) in w.pins.iter().enumerate() {
                if usage.keys.contains(&p.key) {
                    continue;
                }
                if let Some(d) = self.lock.dependency(&p.key)
                    && usage.keys.contains(&format!(
                        "{}@{}",
                        go_to_lower(&format!("{}/{}", p.owner, p.repo)),
                        go_to_lower(lock_commit_hex(&d.commit))
                    ))
                {
                    continue; // The workflow was pinned by hand to the locked commit
                }
                let m = format!(
                    "{} is listed for the workflow {} but the workflow does not use it. run `gh actions-lock` to prune the entry",
                    go_quote(&p.raw),
                    go_quote(&w.key)
                );
                self.report_prune(p.line, p.col, m, |x| {
                    x.desc = format!("Remove {} from the actions of {}", p.raw, w.key);
                    x.pins = vec![(wi, i)];
                });
            }
        }
        if !all_known {
            return; // Something which a workflow runs was not read, and may use the dependencies
        }
        let deps = self.lock.dependencies.clone();
        for d in &deps {
            if !reached.contains(&d.pin.key) {
                let m = format!(
                    "dependency {} is not used by any workflow. run `gh actions-lock` to prune it",
                    go_quote(&d.pin.raw)
                );
                self.report_prune(d.line, d.col, m, |p| {
                    p.desc = format!("Remove the dependency {}, which no workflow uses", d.pin.raw);
                    p.deps = vec![d.pin.key.clone()];
                });
            }
        }
    }
}

/// `actionReadsClean`: the metadata of the local action parses without an error, so its steps are all known.
fn action_reads_clean(g: &CallGraph, dir: &str) -> bool {
    let Some(rel) = g.action_file(dir) else { return false };
    let Ok(src) = std::fs::read(gopath::join(&[g.root(), rel])) else { return false };
    match jactionlint_yaml::decode_first_document(&src) {
        Ok(text) => jactionlint_workflow::parse_action(&text).1.is_empty(),
        Err(_) => false,
    }
}

mod fix;

#[cfg(test)]
mod tests;
