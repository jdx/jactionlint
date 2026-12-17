//! Which local workflows run a composite action, as action_graph.go. The rules which depend on the context of a run
//! (the event which triggered the workflow) cannot tell it from the action.yml, so they ask the repository: every
//! `uses: ./path` of a workflow step (or of another local action, or of a reusable workflow called by a workflow) is
//! an edge of a graph, and the callers of an action are the workflows which reach it.
//!
//! Paths are strings with Go's semantics, as in v2: the paths relative to the root of the repository have "/" as
//! the separator, and the paths of files are the root joined with them and cleaned (`filepath.Join`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use jactionlint_core::gofmt::go_quote;

use crate::action::{ACTION_FILE_NAMES, is_action_path, parse_action};
use crate::ast::{Event, Exec, ExecAction, Job, Step, Workflow, walk_steps};
use crate::git::{GRAPH_READ_TIMEOUT, git_read_command, output_until};
use crate::gopath;
use crate::parse::parse;

/// One local workflow which (directly or through other local actions and reusable workflows) runs an action.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionCaller {
    /// The path of the workflow file, relative to the root of the repository with "/" as the separator.
    pub workflow: String,
    /// The local actions and reusable workflows between the workflow and the action, outermost first, as paths
    /// relative to the root of the repository. It is empty when the workflow runs the action in one of its own
    /// steps.
    pub via: Vec<String>,
    /// The events which trigger the workflow, without workflow_call. They are empty when the workflow is only called
    /// by other workflows, which is not known.
    pub events: Vec<Event>,
    /// The steps of the workflow that run the action, when the workflow runs it in one of its own steps (`via` is
    /// empty). They tell what the workflow passes to the action. They are empty for a call through another action or
    /// reusable workflow.
    pub calls: Vec<ExecAction>,
}

impl ActionCaller {
    /// The workflow, and the actions and workflows it runs the action through.
    pub fn describe(&self) -> String {
        if self.via.is_empty() {
            return self.workflow.clone();
        }
        format!("{} (through {})", self.workflow, self.via.join(" and "))
    }
}

/// The local workflows which run an action. It lets the rules which depend on the context of the run (the trigger)
/// judge the steps of a composite action.
///
/// The context is the most dangerous one among the callers: an action called by a "pull_request" workflow and by a
/// "pull_request_target" workflow is checked as if it ran in the second one. When no local workflow calls the action
/// (it is published for other repositories, or only used by workflows which are not in the repository), `callers` is
/// empty and the rules assume nothing about the trigger: they judge the action by its own steps.
///
/// Where v2 calls the methods on a nil `*ActionCallers` (an action linted without a repository), the port has
/// `Option<&ActionCallers>`: `None` is not known and has no events.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionCallers {
    /// The directory of the action relative to the root of the repository with "/" as the separator. It is "." for
    /// an action.yml in the root.
    pub dir: String,
    /// The callers, sorted by the path of the workflow.
    pub callers: Vec<ActionCaller>,
}

impl ActionCallers {
    /// Whether a local workflow runs the action.
    pub fn known(&self) -> bool {
        !self.callers.is_empty()
    }

    /// The events of all callers.
    pub fn events(&self) -> Vec<&Event> {
        self.callers.iter().flat_map(|c| &c.events).collect()
    }

    /// The caller whose trigger is the most dangerous, and the name of the trigger. `None` when no caller has an
    /// event.
    pub fn dangerous(&self) -> Option<(&ActionCaller, &str)> {
        let mut best = None;
        let mut best_rank = -1;
        for cl in &self.callers {
            for e in &cl.events {
                let r = trigger_danger(e.event_name());
                if r > best_rank {
                    best = Some((cl, e.event_name()));
                    best_rank = r;
                }
            }
        }
        best
    }

    /// The first caller which runs on the event, if any (`RunsOn`).
    pub fn runs_on(&self, event: &str) -> Option<&ActionCaller> {
        self.callers.iter().find(|cl| cl.events.iter().any(|e| e.event_name() == event))
    }

    /// Tells in a message where the context comes from, for example "called from .github/workflows/release.yml,
    /// which runs on pull_request_target". When no workflow calls the action it says so.
    pub fn describe(&self) -> String {
        if !self.known() {
            return "no local workflow calls this action, so only its own steps are considered".to_string();
        }
        match self.dangerous() {
            None => format!("called from {}", self.callers[0].describe()),
            Some((cl, trigger)) => format!("called from {}, which runs on {}", self.who(cl), go_quote(trigger)),
        }
    }

    /// Names the caller and counts the other callers.
    pub fn who(&self, cl: &ActionCaller) -> String {
        match self.callers.len().saturating_sub(1) {
            0 => cl.describe(),
            n => format!("{} and {n} other workflow(s)", cl.describe()),
        }
    }
}

/// Ranks the events by how much an attacker controls of a run and by the privileges of the run (`triggerDanger`). A
/// higher number is more dangerous.
pub fn trigger_danger(event: &str) -> i32 {
    match event {
        "pull_request_target" => 6,
        "workflow_run" | "issue_comment" => 5,
        "issues" | "pull_request_review_comment" | "pull_request_review" | "discussion" | "discussion_comment" => 4,
        "pull_request" => 3,
        "push" | "fork" | "watch" | "release" | "create" => 2,
        "workflow_dispatch" | "repository_dispatch" | "schedule" => 1,
        _ => 0,
    }
}

/// The concurrency group of a workflow or of one of its jobs, in the form which concurrency-deadlock compares
/// (`groupRef` of rule_concurrency_deadlock.go).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupRef {
    /// The group in canonical form: lower case (group names are case insensitive), the expressions without spaces.
    pub norm: String,
    /// The group as written.
    pub raw: String,
    pub line: usize,
    /// Where the group is set: "workflow" or `job "id"`.
    pub where_: String,
}

/// The groups of a workflow which can be compared (`workflowGroups`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkflowGroups {
    pub top: Option<GroupRef>,
    pub jobs: Vec<GroupRef>,
}

/// `groupsOfWorkflow`, which needs the expression parser: the rules give it to [`CallGraph::with_groups`].
pub type GroupsOf = fn(&Workflow) -> Option<WorkflowGroups>;

/// The events of the local workflows which run a reusable workflow. Unlike the callers of an action they are not
/// judged by the most dangerous one: a rule asks which events can reach the workflow.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkflowCallers {
    /// The events of the workflows which call it, directly or through other reusable workflows, without
    /// workflow_call.
    pub events: Vec<Event>,
    /// True when every chain of calls ends in a local workflow with its own events. It is false when the workflow
    /// has no local caller, or a caller which is itself only called (by workflows of other repositories, which are
    /// not known).
    pub known: bool,
}

/// What a node of the call graph is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    /// A workflow file (`'w'` in v2).
    Workflow,
    /// The directory of an action (`'a'` in v2).
    Action,
}

/// A workflow or an action in the call graph (`graphNode`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GraphNode {
    pub kind: NodeKind,
    /// The path relative to the root of the repository with "/".
    pub path: String,
}

impl GraphNode {
    pub fn workflow(path: impl Into<String>) -> GraphNode {
        GraphNode { kind: NodeKind::Workflow, path: path.into() }
    }

    pub fn action(path: impl Into<String>) -> GraphNode {
        GraphNode { kind: NodeKind::Action, path: path.into() }
    }
}

/// The prefix of the "self-repository" form of `uses:` (`selfRepositoryUsesPrefix` in uses.go). It resolves against
/// the repository running the workflow at the exact commit running it.
pub const SELF_REPOSITORY_USES_PREFIX: &str = "$/";

/// Converts a `uses:` value naming an action or a reusable workflow in the workflow's own repository into its
/// canonical `./{path}` form (`canonLocalUsesSpec` in uses.go). `None` when the value is no such reference.
pub fn canon_local_uses_spec(spec: &str) -> Option<String> {
    if spec.starts_with("./") {
        return Some(spec.to_string());
    }
    spec.strip_prefix(SELF_REPOSITORY_USES_PREFIX).map(|p| format!("./{p}"))
}

/// The node which the value of a `uses:` calls, if it is a local action or workflow of the repository
/// (`localTarget`).
pub fn local_target(value: &str) -> Option<GraphNode> {
    let spec = canon_local_uses_spec(value)?;
    if spec.contains("${{") {
        return None;
    }
    let p = gopath::clean(spec.strip_prefix("./").unwrap_or(&spec));
    if p == ".." || p.starts_with("../") {
        return None;
    }
    if p.ends_with(".yml") || p.ends_with(".yaml") {
        return Some(GraphNode::workflow(p));
    }
    Some(GraphNode::action(p))
}

/// The directories which the search for actions does not enter (`skippedActionSearchDirs`): dependencies and test
/// fixtures hold action.yml files which are not the actions of the repository.
pub const SKIPPED_ACTION_SEARCH_DIRS: &[&str] =
    &[".git", "node_modules", "vendor", "testdata", "fixtures", ".venv", "venv", "target", "dist"];

/// The files or directories which mark the root of a repository (`repositoryMarkers` in project.go).
pub const REPOSITORY_MARKERS: &[&str] = &[".git", ".jj"];

/// The paths of the YAML files which are located directly in the workflows directory of a project, in sorted order
/// (`projectWorkflowFiles` in linter.go). GitHub loads only these as workflows, so a YAML file in a subdirectory (test
/// data, scripts, configuration for tools) is not a workflow and is not linted as one by the repository mode. A
/// directory, and a dangling link or a link to a directory, is skipped.
///
/// The error is the one of reading the directory; v2 reports it as `could not read files in %q: open <dir>: <errno>`.
/// Paths are text in the port, so a YAML file whose name is not valid UTF-8 (on Unix), which v2 lints, is an error of
/// kind `InvalidData`, `"<path>": the path is not valid UTF-8`, as in the walk of a directory; other entries with such
/// names are skipped as in v2.
pub fn project_workflow_files(dir: &str) -> io::Result<Vec<String>> {
    workflow_files(dir, true)
}

fn workflow_files(dir: &str, strict: bool) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name();
        let b = name.as_encoded_bytes();
        if !b.ends_with(b".yml") && !b.ends_with(b".yaml") {
            continue;
        }
        let ft = e.file_type()?;
        if ft.is_dir() {
            continue;
        }
        if ft.is_symlink() && !fs::metadata(e.path()).is_ok_and(|m| !m.is_dir()) {
            continue; // a dangling link or a link to a directory is no workflow file
        }
        let Some(n) = name.to_str() else {
            if !strict {
                continue;
            }
            let shown = gopath::join(&[dir, &name.to_string_lossy()]);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: the path is not valid UTF-8", go_quote(&shown)),
            ));
        };
        files.push(gopath::join(&[dir, n]));
    }
    files.sort();
    Ok(files)
}

/// The action.yml and action.yaml files found in the tree of a repository, relative to its root with "/".
///
/// Paths are text in the port. On Unix a file name need not be valid UTF-8, and v2, whose strings are bytes, lints
/// the action of such a directory. The port cannot name it, so it is kept apart in `not_utf8`, shown with U+FFFD in
/// place of the bytes which are not UTF-8, and never opened by that name: the linter reports it rather than skip the
/// action or read another directory whose name is the changed one.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ActionFiles {
    /// The files whose paths are valid UTF-8.
    pub files: Vec<String>,
    /// The files whose paths are not, as shown.
    pub not_utf8: Vec<String>,
}

impl ActionFiles {
    fn sort(&mut self) {
        self.files.sort();
        self.not_utf8.sort();
    }
}

/// The directories of the actions of the repository (`standardActionDirs`): the root, any directory under
/// .github/actions and any other directory with an action.yml or action.yaml, such as the actions of a repository
/// that keeps several of them in its subdirectories (`hassfest/action.yml`), also below ".github/workflows".
/// Dependencies and test fixtures are skipped; an action in one of them is still linted when a `uses:` refers to it
/// or its file is given.
///
/// When the root is a git work tree, the files are the ones git lists, so an ignored tree (build output, a cache) and
/// a repository cloned inside the root are not read at all. Otherwise the tree is walked, which does not enter a
/// nested repository either.
///
/// The second list holds the action files in those places whose paths are not valid UTF-8, as [`ActionFiles`] shows
/// them.
pub fn standard_action_dirs(root: &str) -> (Vec<String>, Vec<String>) {
    let found = git_action_files(root).unwrap_or_else(|| walk_action_files(root));
    // An action.yml directly in .github/workflows is a workflow for GitHub, which is_action_path knows. The names
    // which are skipped are ASCII, which U+FFFD replaces no byte of, so the shown path of a file tells it as well.
    let searched = |rel: &str| {
        is_action_path(rel) && !gopath::dir(rel).split('/').any(|s| SKIPPED_ACTION_SEARCH_DIRS.contains(&s))
    };
    let mut dirs: Vec<String> = Vec::new();
    for rel in found.files.iter().filter(|rel| searched(rel)) {
        let d = gopath::dir(rel);
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let not_utf8 = found.not_utf8.into_iter().filter(|rel| searched(rel)).collect();
    (dirs, not_utf8)
}

/// The path of the file of git's listing `rel` (bytes, relative to root with "/") as the file system names it.
#[cfg(unix)]
fn listed_path(root: &str, rel: &[u8]) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::path::Path::new(root).join(std::ffi::OsStr::from_bytes(rel)))
}

/// The path of the file of git's listing `rel` (bytes, relative to root with "/") as the file system names it. Git
/// lists the paths of Windows as UTF-8, so a path which is not is not one of its files.
#[cfg(not(unix))]
fn listed_path(root: &str, rel: &[u8]) -> Option<std::path::PathBuf> {
    std::str::from_utf8(rel).ok().map(|r| std::path::Path::new(root).join(r))
}

/// The action.yml and action.yaml files which git lists in the work tree of root, relative to root with "/" in sorted
/// order (`gitActionFiles`): the tracked ones which exist and the untracked ones which are not ignored. The untracked
/// ones are left out when the repository says not to show them (status.showUntrackedFiles=no), as a repository of
/// dotfiles in a home directory does, since git would otherwise read the whole home directory. `None` when git cannot
/// list the files.
///
/// The listing is bytes (`-z` does not quote names), and a file is checked by the name git gives, so a path which is
/// not valid UTF-8 is one of [`ActionFiles::not_utf8`] when the file exists.
pub fn git_action_files(root: &str) -> Option<ActionFiles> {
    fs::metadata(gopath::join(&[root, ".git"])).ok()?;
    let deadline = std::time::Instant::now() + GRAPH_READ_TIMEOUT;
    let mut args = vec!["ls-files", "-z", "--cached"];
    let show = git_read_command(root, ["config", "--get", "status.showUntrackedFiles"])
        .and_then(|mut c| output_until(&mut c, deadline));
    if !show.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "no") {
        args.extend(["--others", "--exclude-standard"]);
    }
    args.extend(["--", ":(glob)**/action.yml", ":(glob)**/action.yaml"]);
    let out = output_until(&mut git_read_command(root, args).ok()?, deadline).ok()?;
    if !out.status.success() {
        return None;
    }
    let mut found = ActionFiles::default();
    let mut seen: HashSet<&[u8]> = HashSet::new();
    for f in out.stdout.split(|&b| b == 0) {
        if f.is_empty() || !seen.insert(f) {
            continue; // a file with a merge conflict is listed once for each stage
        }
        if let Ok(f) = std::str::from_utf8(f) {
            if !fs::metadata(gopath::join(&[root, f])).is_ok_and(|m| !m.is_dir()) {
                continue; // a tracked file which was deleted
            }
            found.files.push(f.to_string());
        } else {
            if listed_path(root, f).is_some_and(|p| !fs::metadata(p).is_ok_and(|m| !m.is_dir())) {
                continue; // likewise, checked by its real name rather than the one shown
            }
            found.not_utf8.push(String::from_utf8_lossy(f).into_owned());
        }
    }
    found.sort();
    Some(found)
}

/// Walks the tree of root for action.yml and action.yaml files when git cannot list them, and returns them relative
/// to root with "/" (`walkActionFiles`), in the lexical order of `filepath.WalkDir`. It does not enter the directories
/// which are never searched for actions nor another repository below root (a directory with .git or .jj), whose
/// actions are not the ones of this one. Links are not followed. The walk opens the directories by the names the file
/// system gives, so a file below a name which is not valid UTF-8 is one of [`ActionFiles::not_utf8`].
pub fn walk_action_files(root: &str) -> ActionFiles {
    use std::path::Path;

    /// Walks `dir`, whose path relative to root is shown as `rel`; `utf8` is whether that is its real path.
    fn walk(dir: &Path, rel: &str, utf8: bool, found: &mut ActionFiles) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<(std::ffi::OsString, fs::FileType)> =
            rd.filter_map(Result::ok).filter_map(|e| Some((e.file_name(), e.file_type().ok()?))).collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ft) in entries {
            let p = dir.join(&name);
            let text = name.to_str();
            let shown = name.to_string_lossy();
            let r = if rel.is_empty() { shown.to_string() } else { format!("{rel}/{shown}") };
            let r_utf8 = utf8 && text.is_some();
            if ft.is_dir() {
                if text.is_some_and(|n| SKIPPED_ACTION_SEARCH_DIRS.contains(&n)) {
                    continue;
                }
                if REPOSITORY_MARKERS.iter().any(|m| fs::symlink_metadata(p.join(m)).is_ok()) {
                    continue;
                }
                walk(&p, &r, r_utf8, found);
            } else if text.is_some_and(|n| ACTION_FILE_NAMES.contains(&n)) {
                if r_utf8 { found.files.push(r) } else { found.not_utf8.push(r) }
            }
        }
    }

    let mut found = ActionFiles::default();
    match fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() => walk(Path::new(root), "", true, &mut found),
        // filepath.WalkDir calls the function with the root itself when it is not a directory
        Ok(_) if ACTION_FILE_NAMES.contains(&gopath::base(root).as_str()) => found.files.push(".".to_string()),
        _ => {}
    }
    found
}

/// What the queries of the graph fill in as they go: the triggers of the workflows, read again when the first caller
/// of an action asks for them, and the memoized callers.
#[derive(Default)]
struct Memo {
    workflow_on: HashMap<String, Vec<Event>>,
    callers: HashMap<String, Arc<ActionCallers>>,
}

/// The call graph of the workflows and actions of one repository (`callGraph`). It is built by `new` and then
/// read-only, except for the memoized queries, which a mutex guards: the graph can be shared by the threads which lint
/// the files of the repository.
pub struct CallGraph {
    root: String,
    /// The nodes each node calls. An action which does not exist on disk has no entry.
    callees: HashMap<GraphNode, Vec<GraphNode>>,
    /// The files of the workflows by path relative to the root with "/". The parsed workflows are not kept: they hold
    /// the text of every file of the repository, and only the triggers of the callers of an action are read later.
    workflow_files: HashMap<String, String>,
    /// The parsed actions by directory, `None` for a directory which has none.
    actions: HashMap<String, Option<Workflow>>,
    /// The files the actions were read from, relative to the root with "/".
    action_files: HashMap<String, String>,
    /// The action files in the usual places whose paths are not valid UTF-8, as [`ActionFiles`] shows them.
    not_utf8_action_files: Vec<String>,
    /// The reverse of `callees`, each sorted by path.
    callers: HashMap<GraphNode, Vec<GraphNode>>,
    /// The steps of a node that run the local action of another node.
    calls: HashMap<(GraphNode, GraphNode), Vec<ExecAction>>,
    /// The concurrency groups of each workflow by path, for the workflows that have a group which can be compared.
    groups: HashMap<String, Arc<WorkflowGroups>>,
    /// The edges from a workflow to a reusable workflow that has a job calling it without "secrets: inherit".
    not_inheriting: HashSet<(GraphNode, GraphNode)>,
    /// The jobs of a workflow that call the local reusable workflow of another node, by the edge.
    job_calls: HashMap<(GraphNode, GraphNode), Vec<Job>>,
    memo: Mutex<Memo>,
}

/// Reads a YAML file as text, decoded like the linter and yaml.v4 decode it (UTF-8, or UTF-16 with a byte order
/// mark). A file which does not decode is not valid YAML for the parsers of the graph either.
fn read_text(path: &str) -> Option<String> {
    jactionlint_yaml::decode_first_document(&fs::read(path).ok()?).ok()
}

impl CallGraph {
    /// Builds the call graph of the repository in `root` (`newCallGraph`), without the concurrency groups.
    pub fn new(root: &str) -> CallGraph {
        CallGraph::with_groups(root, None)
    }

    /// Builds the call graph of the repository in `root` (`newCallGraph`), with the concurrency groups of the
    /// workflows when `groups_of` is given.
    pub fn with_groups(root: &str, groups_of: Option<GroupsOf>) -> CallGraph {
        let mut g = CallGraph {
            root: root.to_string(),
            callees: HashMap::new(),
            workflow_files: HashMap::new(),
            actions: HashMap::new(),
            action_files: HashMap::new(),
            not_utf8_action_files: Vec::new(),
            callers: HashMap::new(),
            calls: HashMap::new(),
            groups: HashMap::new(),
            not_inheriting: HashSet::new(),
            job_calls: HashMap::new(),
            memo: Mutex::new(Memo::default()),
        };
        let mut queue: VecDeque<GraphNode> = VecDeque::new();

        let wf_dir = gopath::join(&[root, ".github", "workflows"]);
        // A missing directory has no workflows; a file whose name is not UTF-8 is not in the graph
        let files = workflow_files(&wf_dir, false).unwrap_or_default();
        for f in files {
            // The file is in wf_dir, so its path relative to the root is the one of wf_dir and its name
            let rel = gopath::clean(&format!(".github/workflows/{}", gopath::base(&f)));
            let Some(src) = read_text(&f) else { continue };
            let Some(w) = parse(&src).0 else { continue };
            g.workflow_files.insert(rel.clone(), f);
            if let Some(gr) = groups_of.and_then(|f| f(&w)) {
                g.groups.insert(rel.clone(), Arc::new(gr));
            }
            let n = GraphNode::workflow(rel);
            for j in w.jobs.iter().flat_map(|m| m.values()) {
                if let Some(wc) = &j.workflow_call
                    && let Some(uses) = &wc.uses
                    && let Some(t) = local_target(&uses.value)
                {
                    g.add_edge(&n, &t, &mut queue);
                    let edge = (n.clone(), t);
                    if edge.1.kind == NodeKind::Workflow {
                        g.job_calls.entry(edge.clone()).or_default().push(j.clone());
                    }
                    if !wc.inherit_secrets {
                        g.not_inheriting.insert(edge);
                    }
                }
                g.add_step_edges(&n, j.steps.as_deref().unwrap_or_default(), &mut queue);
            }
        }

        // Actions in the usual places have no caller necessarily, but they are nodes of the graph.
        let (dirs, not_utf8) = standard_action_dirs(root);
        for d in dirs {
            g.add_node(&GraphNode::action(d), &mut queue);
        }
        g.not_utf8_action_files = not_utf8;

        // Load the actions the workflows call, and the ones those call, until nothing is new. This also terminates on
        // a cycle because every directory is loaded once.
        while let Some(n) = queue.pop_front() {
            if n.kind == NodeKind::Action {
                g.load_action(&n, &mut queue);
            }
        }

        for (from, tos) in &g.callees {
            for to in tos {
                g.callers.entry(to.clone()).or_default().push(from.clone());
            }
        }
        for froms in g.callers.values_mut() {
            // v2 sorts by path only; the kind orders a workflow and an action of the same path
            froms.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(&b.kind)));
        }
        g
    }

    fn add_node(&mut self, n: &GraphNode, queue: &mut VecDeque<GraphNode>) {
        if n.kind != NodeKind::Action || self.actions.contains_key(&n.path) {
            return;
        }
        self.actions.insert(n.path.clone(), None); // mark as seen
        queue.push_back(n.clone());
    }

    fn add_edge(&mut self, from: &GraphNode, to: &GraphNode, queue: &mut VecDeque<GraphNode>) {
        if from == to || self.callees.get(from).is_some_and(|c| c.contains(to)) {
            return;
        }
        self.callees.entry(from.clone()).or_default().push(to.clone());
        self.add_node(to, queue);
    }

    fn add_step_edges(&mut self, from: &GraphNode, steps: &[Step], queue: &mut VecDeque<GraphNode>) {
        let mut targets = Vec::new();
        walk_steps(steps, &mut |s| {
            if let Some(Exec::Action(a)) = &s.exec
                && let Some(uses) = &a.uses
                && let Some(t) = local_target(&uses.value)
            {
                targets.push((t, a));
            }
        });
        for (t, a) in targets {
            self.add_edge(from, &t, queue);
            self.calls.entry((from.clone(), t)).or_default().push(a.clone());
        }
    }

    /// Reads and parses the metadata of the action in the directory, if there is any.
    fn load_action(&mut self, n: &GraphNode, queue: &mut VecDeque<GraphNode>) {
        for name in ACTION_FILE_NAMES {
            let rel = gopath::join(&[&n.path, name]);
            if !is_action_path(&rel) {
                continue; // a file directly in the workflows directory is a workflow, which is linted as one
            }
            let Ok(src) = fs::read(gopath::join(&[&self.root, &rel])) else { continue };
            // A file that does not parse is still linted, which reports why, and has no steps to follow
            self.action_files.insert(n.path.clone(), rel);
            let Some(w) = jactionlint_yaml::decode_first_document(&src).ok().and_then(|s| parse_action(&s).0) else {
                return;
            };
            for j in w.jobs.iter().flat_map(|m| m.values()) {
                self.add_step_edges(n, j.steps.as_deref().unwrap_or_default(), queue);
            }
            self.actions.insert(n.path.clone(), Some(w));
            return;
        }
    }

    /// The root directory of the repository.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The parsed metadata of the action in the directory (relative to the root with "/"), if the graph has read it.
    pub fn action(&self, dir: &str) -> Option<&Workflow> {
        self.actions.get(dir)?.as_ref()
    }

    /// The file the metadata of the action in the directory was read from, relative to the root with "/".
    pub fn action_file(&self, dir: &str) -> Option<&str> {
        self.action_files.get(dir).map(String::as_str)
    }

    /// The nodes which call the node, sorted by path.
    pub fn callers(&self, n: &GraphNode) -> &[GraphNode] {
        self.callers.get(n).map(Vec::as_slice).unwrap_or_default()
    }

    /// The nodes which the node calls, in the order they were found.
    pub fn callees(&self, n: &GraphNode) -> &[GraphNode] {
        self.callees.get(n).map(Vec::as_slice).unwrap_or_default()
    }

    /// The metadata files of all actions of the repository (`actionPaths`): the ones in the usual places and the ones
    /// which a local `uses:` refers to. The paths are the root joined with their relative paths, sorted.
    pub fn action_paths(&self) -> Vec<String> {
        let mut ret: Vec<String> = self.action_files.values().map(|rel| gopath::join(&[&self.root, rel])).collect();
        ret.sort();
        ret
    }

    /// The metadata files of the actions in the usual places whose paths are not valid UTF-8 (on Unix), as
    /// [`ActionFiles`] shows them, joined to the root and sorted. v2 lints them; the port cannot name them, so they are
    /// not in [`CallGraph::action_paths`], and a run of the repository is an error rather than one which skips them.
    pub fn not_utf8_action_paths(&self) -> Vec<String> {
        let mut ret: Vec<String> =
            self.not_utf8_action_files.iter().map(|rel| gopath::join(&[&self.root, rel])).collect();
        ret.sort();
        ret
    }

    /// The events of the workflow, which is read again when the first caller of an action asks for them
    /// (`triggersOf`).
    fn triggers_of<'m>(&self, memo: &'m mut Memo, rel: &str) -> &'m [Event] {
        memo.workflow_on.entry(rel.to_string()).or_insert_with(|| {
            self.workflow_files
                .get(rel)
                .and_then(|f| read_text(f))
                .and_then(|src| parse(&src).0)
                .and_then(|w| w.on)
                .unwrap_or_default()
        })
    }

    fn lock_memo(&self) -> std::sync::MutexGuard<'_, Memo> {
        self.memo.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The workflows which run the action in the directory, relative to the root with "/" (`callersOf`). The result
    /// is memoized: the same directory gets the same `Arc`.
    pub fn callers_of(&self, dir: &str) -> Arc<ActionCallers> {
        let dir = gopath::clean(dir);
        let mut memo = self.lock_memo();
        if let Some(c) = memo.callers.get(&dir) {
            return Arc::clone(c);
        }

        // Breadth first search upwards. visited makes a cycle (an action which calls itself, directly or not)
        // harmless, and the first path found to a workflow is a shortest one.
        let start = GraphNode::action(dir.clone());
        let mut visited: HashSet<GraphNode> = HashSet::from([start.clone()]);
        // The nodes with the nodes between them and the action, outermost first
        let mut queue: VecDeque<(GraphNode, Vec<String>)> = VecDeque::from([(start.clone(), Vec::new())]);
        let mut found: HashMap<String, ActionCaller> = HashMap::new();
        while let Some((node, mut via)) = queue.pop_front() {
            if node != start {
                via.insert(0, node.path.clone());
            }
            for from in self.callers(&node) {
                if !visited.insert(from.clone()) {
                    continue;
                }
                if from.kind != NodeKind::Workflow {
                    queue.push_back((from.clone(), via.clone()));
                    continue;
                }
                let called = !self.callers(from).is_empty();
                let events: Vec<Event> = self
                    .triggers_of(&mut memo, &from.path)
                    .iter()
                    .filter(|e| !matches!(e, Event::WorkflowCall(_)))
                    .cloned()
                    .collect();
                if !events.is_empty() || !called {
                    let calls = if node == start {
                        self.calls.get(&(from.clone(), start.clone())).cloned().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let c = ActionCaller { workflow: from.path.clone(), via: via.clone(), events, calls };
                    found.insert(from.path.clone(), c);
                }
                // A reusable workflow runs in the context of the workflow calling it.
                if called {
                    queue.push_back((from.clone(), via.clone()));
                }
            }
        }

        let mut callers: Vec<ActionCaller> = found.into_values().collect();
        callers.sort_by(|a, b| a.workflow.cmp(&b.workflow));
        let ret = Arc::new(ActionCallers { dir: dir.clone(), callers });
        memo.callers.insert(dir, Arc::clone(&ret));
        ret
    }

    /// Whether the workflow at the path (relative to the root with "/") is called by at least one local workflow and
    /// every job that calls it passes "secrets: inherit" (`allCallersInheritSecrets`).
    pub fn all_callers_inherit_secrets(&self, rel: &str) -> bool {
        let to = GraphNode::workflow(rel);
        let froms = self.callers(&to);
        !froms.is_empty() && froms.iter().all(|from| !self.not_inheriting.contains(&(from.clone(), to.clone())))
    }

    /// The jobs of the local workflows that call the reusable workflow at the path (relative to the root with "/")
    /// directly, sorted by the path of their workflow (`callerJobsOf`). It does not look at the workflows that call
    /// those.
    pub fn caller_jobs_of(&self, rel: &str) -> Vec<Job> {
        let to = GraphNode::workflow(rel);
        let mut ret = Vec::new();
        for from in self.callers(&to) {
            if from.kind == NodeKind::Workflow
                && let Some(jobs) = self.job_calls.get(&(from.clone(), to.clone()))
            {
                ret.extend(jobs.iter().cloned());
            }
        }
        ret
    }

    /// The concurrency groups of the local reusable workflows which the workflow at the path (relative to the root
    /// with "/") calls, by their paths (`calleeGroupsOf`). `None` when there is none.
    pub fn callee_groups_of(&self, rel: &str) -> Option<HashMap<String, Arc<WorkflowGroups>>> {
        let mut ret: Option<HashMap<String, Arc<WorkflowGroups>>> = None;
        for to in self.callees(&GraphNode::workflow(rel)) {
            if to.kind != NodeKind::Workflow {
                continue;
            }
            if let Some(g) = self.groups.get(&to.path) {
                ret.get_or_insert_default().insert(to.path.clone(), Arc::clone(g));
            }
        }
        ret
    }

    /// The events of the workflows which call the reusable workflow at the path, relative to the root with "/"
    /// (`callerEventsOf`).
    pub fn caller_events_of(&self, rel: &str) -> WorkflowCallers {
        let mut memo = self.lock_memo();
        let mut ret = WorkflowCallers { events: Vec::new(), known: true };
        let start = GraphNode::workflow(rel);
        if self.callers(&start).is_empty() {
            ret.known = false;
            return ret;
        }
        let mut visited: HashSet<GraphNode> = HashSet::from([start.clone()]);
        let mut queue: VecDeque<GraphNode> = VecDeque::from([start]);
        while let Some(n) = queue.pop_front() {
            for from in self.callers(&n) {
                if !visited.insert(from.clone()) {
                    continue;
                }
                if from.kind != NodeKind::Workflow {
                    ret.known = false;
                    continue;
                }
                let mut own = 0;
                for e in self.triggers_of(&mut memo, &from.path) {
                    if !matches!(e, Event::WorkflowCall(_)) {
                        ret.events.push(e.clone());
                        own += 1;
                    }
                }
                if !self.callers(from).is_empty() {
                    queue.push_back(from.clone());
                } else if own == 0 {
                    // Only called, and nothing in the repository calls it
                    ret.known = false;
                }
            }
        }
        ret
    }
}

#[cfg(test)]
pub(crate) mod tests;
