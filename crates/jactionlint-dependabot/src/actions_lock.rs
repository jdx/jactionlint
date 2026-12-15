//! GitHub's Actions lock file, `.github/workflows/actions.lock` (a technical preview), as actions_lock.go. The format is
//! written by `gh actions-lock` and defined by github/actions-lockfile, which is pre-1.0 and may change without
//! notice:
//!
//! ```yaml
//! version: 'v0.0.3'
//! workflows:                               # the workflows which are locked, with the uses: they write
//!     '.github/workflows/ci.yml':
//!         - 'actions/checkout@v6.0.2'
//! dependencies:                            # the graph of every locked action, by "owner/repo@ref"
//!     'actions/checkout@v6.0.2':
//!         ref: 'v6.0.2'
//!         commit: 'sha1-de0fac2e4500dabe0009e67214ff5f5447ce83dd'
//!         owner_id: 44036562
//!         repo_id: 197814629
//!         uses: ['owner/repo@ref']             # only composite actions: their own direct uses
//! ```
//!
//! Keys which are not known are ignored, and the versions v0.0.2 and v0.0.3, whose shape is the one above, are the only
//! ones trusted: a lock file of another version is treated like a missing one, so a change of the format never makes
//! a finding disappear. v0.0.1 (which has tag and branch instead of ref and keys with a ":sha1-..." suffix) is not
//! read.
//!
//! The fixes of the rule actions-lock (actions_lock_fix.go, in jactionlint-rules) delete entries of the collections
//! which [`LockNode`] describes: `workflowsNode`, `depsNode`, their keys and the list of each workflow.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};
use jactionlint_yaml::{self as yaml, Kind, Node};
use regex::Regex;

/// Where the lock file is, relative to the root of the repository (`actionsLockPath`).
pub const ACTIONS_LOCK_PATH: &str = ".github/workflows/actions.lock";

/// The largest lock file which is read (`actionsLockMaxSize`). The tool which writes it refuses a larger one too.
pub const ACTIONS_LOCK_MAX_SIZE: u64 = 1 << 20;

/// The versions of the format whose shape is the one this module reads (`actionsLockVersions`).
pub const ACTIONS_LOCK_VERSIONS: &[&str] = &["v0.0.2", "v0.0.3"];

/// `reLockCommit`: a full commit digest.
static RE_LOCK_COMMIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:sha1-[0-9A-Fa-f]{40}|sha256-[0-9A-Fa-f]{64})$").unwrap());

/// `reLockPin`: the grammar of a pin as the format defines it: owner/repo@ref, with no slash, "@" or ":" in the owner
/// and the repo, and no ":" in the ref. `\s` of Go is ASCII.
static RE_LOCK_PIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^/@:\t\n\x0C\r ]+)/([^/@:\t\n\x0C\r ]+)@([^:\t\n\x0C\r ]+)$").unwrap());

/// Whether the commit is a full digest, `sha1-` and 40 hex digits or `sha256-` and 64.
pub fn is_lock_commit(commit: &str) -> bool {
    RE_LOCK_COMMIT.is_match(commit)
}

/// The "owner/repo@ref" which names a dependency in the lock file (`lockPin`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockPin {
    pub raw: String,
    /// As written.
    pub owner: String,
    /// As written.
    pub repo: String,
    pub reference: String,
    /// The canonical form: the owner and the repo in lower case, the ref as written, because git refs are case
    /// sensitive.
    pub key: String,
    pub line: usize,
    pub col: usize,
}

/// `parseLockPin`: the pin and whether it follows the grammar.
pub fn parse_lock_pin(raw: &str, line: usize, col: usize) -> (LockPin, bool) {
    let Some(m) = RE_LOCK_PIN.captures(raw) else {
        return (LockPin { raw: raw.to_string(), line, col, ..Default::default() }, false);
    };
    let (owner, repo, reference) = (&m[1], &m[2], &m[3]);
    let key = format!("{}@{reference}", go_to_lower(&format!("{owner}/{repo}")));
    let pin = LockPin {
        raw: raw.to_string(),
        owner: owner.to_string(),
        repo: repo.to_string(),
        reference: reference.to_string(),
        key,
        line,
        col,
    };
    (pin, true)
}

/// An item of "workflows": a locked workflow and the actions its file uses (`lockWorkflow`).
#[derive(Debug, Clone, Default)]
pub struct LockWorkflow {
    /// The path as written in the file, relative to the root of the repository.
    pub key: String,
    pub pins: Vec<LockPin>,
    pub line: usize,
    pub col: usize,
    /// The node of the list of the pins, which a fix deletes items of (`value`).
    pub value: Option<LockNode>,
}

/// A node of the lock file whose entries a fix deletes: what the fixes read of its `yaml.Node` in v2. The tree of
/// jactionlint-yaml is not shared between threads, so the lock file keeps this summary of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockNode {
    pub kind: Kind,
    /// A sequence or a mapping in the flow style (`[a]`, `{a: b}`).
    pub flow: bool,
    pub line: usize,
    pub column: usize,
    /// The keys of a mapping or the items of a sequence, in order. Empty for a scalar.
    pub entries: Vec<LockEntry>,
}

/// A key of a mapping or an item of a sequence of a [`LockNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockEntry {
    /// The value of a scalar, empty for another node.
    pub value: String,
    pub line: usize,
    pub column: usize,
}

impl LockNode {
    fn of(n: &Node) -> LockNode {
        let entry = |c: &Node| LockEntry { value: c.value.clone(), line: c.line, column: c.column };
        let entries = match n.kind {
            Kind::Mapping => n.content.as_chunks::<2>().0.iter().map(|p| entry(&p[0])).collect(),
            Kind::Sequence => n.content.iter().map(|c| entry(c)).collect(),
            _ => Vec::new(),
        };
        LockNode { kind: n.kind, flow: n.style == yaml::Style::Flow, line: n.line, column: n.column, entries }
    }

    /// The number of entries (`lockCollection.size`).
    pub fn size(&self) -> usize {
        self.entries.len()
    }
}

/// An item of "dependencies" (`lockDependency`).
#[derive(Debug, Clone, Default)]
pub struct LockDependency {
    pub pin: LockPin,
    /// The YAML of the entry, compared when a key is written twice (see [`same_yaml`]).
    raw: String,
    /// "ref:", the ref the commit was resolved from.
    pub reference: String,
    /// "commit:", "sha1-<hex>" or "sha256-<hex>".
    pub commit: String,
    /// 0 when missing or not a positive integer.
    pub owner_id: i64,
    pub repo_id: i64,
    pub hostname: String,
    pub uses: Vec<LockPin>,
    pub has_ref: bool,
    pub has_commit: bool,
    /// The positions of the values, 0 when the key is missing.
    pub ref_line: usize,
    pub ref_col: usize,
    pub commit_line: usize,
    pub commit_col: usize,
    pub owner_id_line: usize,
    pub owner_id_col: usize,
    pub repo_id_line: usize,
    pub repo_id_col: usize,
    pub owner_id_bad: bool,
    pub repo_id_bad: bool,
    pub line: usize,
    pub col: usize,
}

/// Something in the lock file which does not follow the format (`lockProblem`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockProblem {
    pub line: usize,
    pub col: usize,
    pub msg: String,
    /// Nothing in the file can be trusted: it is not YAML or has not the shape of the format.
    pub fatal: bool,
}

/// The content of an actions.lock file (`actionsLock`).
#[derive(Debug, Clone, Default)]
pub struct ActionsLock {
    /// The path of the file.
    pub path: String,
    pub version: String,
    /// The position of the value of "version:", 0 when it is missing.
    pub version_line: usize,
    pub version_col: usize,
    /// The locked workflows in the order of the file.
    pub workflows: Vec<LockWorkflow>,
    /// The locked actions in the order of the file.
    pub dependencies: Vec<LockDependency>,
    pub problems: Vec<LockProblem>,
    /// The mappings "workflows" and "dependencies" and the positions of their keys, which a fix deletes entries of.
    /// `None` when the file has no such key.
    pub workflows_node: Option<LockNode>,
    pub workflows_key: Option<(usize, usize)>,
    pub deps_node: Option<LockNode>,
    pub deps_key: Option<(usize, usize)>,
    /// The index in `workflows` by key.
    workflow_index: HashMap<String, usize>,
    /// The index in `dependencies` by canonical key.
    dep_index: HashMap<String, usize>,
    fatal: bool,
}

/// What the lock file has for an action which a workflow uses (`lockState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    /// The lock file lists no entry of the repository for the workflow.
    Missing,
    /// It lists the repository, but at another ref.
    OtherRef,
    /// It lists the pin (or, for a commit SHA, an entry which was resolved to that commit).
    Listed,
}

/// The string and whether it is a non-empty scalar (`scalarOf`).
fn scalar_of(n: &Node) -> (String, bool) {
    if n.kind != Kind::Scalar || n.tag == "!!null" || n.value.is_empty() {
        return (String::new(), false);
    }
    (n.value.clone(), true)
}

/// The value of a positive integer node, and whether the node is something else (`positiveInt`).
fn positive_int(n: &Node) -> (i64, bool) {
    if n.kind != Kind::Scalar {
        return (0, true);
    }
    match n.value.parse::<i64>() {
        Ok(v) if v > 0 => (v, false),
        _ => (0, true),
    }
}

/// The comparable form of a YAML node for `sameYAML`: its kind, tag and value and those of its children. The quoting
/// of a scalar is not part of it. The value is walked with a work list: a field the format does not know can nest
/// thousands of levels deep, which a recursive walk would follow down the stack of a worker thread.
fn same_yaml(n: &Node) -> String {
    enum Work<'a> {
        Open(&'a Node),
        Close,
    }
    let mut s = String::new();
    let mut work = vec![Work::Open(n)];
    while let Some(w) = work.pop() {
        let Work::Open(n) = w else {
            s.push(']');
            continue;
        };
        s.push_str(&format!("{}:{}:{}:{}:{}[", n.kind.name(), n.tag.len(), n.tag, n.value.len(), n.value));
        s.push_str(&n.content.len().to_string());
        work.push(Work::Close);
        work.extend(n.content.iter().rev().map(|c| Work::Open(c)));
    }
    s
}

/// `lockCommitHex`: the hex digits of a commit digest such as "sha1-ab12...", or "" when it is not one.
pub fn lock_commit_hex(commit: &str) -> &str {
    match commit.split_once('-') {
        Some((_, hex)) if is_lock_commit(commit) => hex,
        _ => "",
    }
}

/// The text of a YAML error as `firstLine(err.Error())` of yaml.v4. jactionlint-yaml does not keep the stage and the
/// context of an error of the scanner or the parser, nor the range of the context (docs/rust-port.md).
fn yaml_error_text(e: &yaml::YamlError) -> String {
    let s = if e.line == 0 {
        format!("go-yaml load error in reader at <unknown position>: {}", e.message)
    } else {
        format!("go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message)
    };
    match s.find('\n') {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

impl ActionsLock {
    fn new(path: &str) -> ActionsLock {
        ActionsLock { path: path.to_string(), ..Default::default() }
    }

    /// `readActionsLock`: the lock file at the path, `None` when there is no such file. A file which cannot be read or
    /// parsed gives a lock with a fatal problem, so that the caller can report it and trust nothing from it.
    pub fn read(path: &str) -> Option<ActionsLock> {
        let mut l = ActionsLock::new(path);
        let md = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                l.fail(0, 0, format!("the lock file cannot be read: {}", gopath::path_error("stat", path, &e)));
                return Some(l);
            }
        };
        if md.is_dir() {
            return None;
        }
        if md.len() > ACTIONS_LOCK_MAX_SIZE {
            l.fail(1, 1, "the lock file is larger than 1 MiB, which GitHub's tools do not read".to_string());
            return Some(l);
        }
        match gopath::read_file(path) {
            Ok(b) => l.parse(&b),
            Err((_, msg)) => l.fail(0, 0, format!("the lock file cannot be read: {msg}")),
        }
        Some(l)
    }

    /// `parseActionsLock`: the content of a lock file which was not read from the disk (the linter was given it).
    pub fn parse_content(path: &str, b: &[u8]) -> ActionsLock {
        let mut l = ActionsLock::new(path);
        if b.len() as u64 > ACTIONS_LOCK_MAX_SIZE {
            l.fail(1, 1, "the lock file is larger than 1 MiB, which GitHub's tools do not read".to_string());
            return l;
        }
        l.parse(b);
        l
    }

    /// `usable`: whether the lock file may be trusted to decide something about a workflow: it is YAML of the shape
    /// of the format and its version is one whose shape is known.
    pub fn usable(&self) -> bool {
        !self.fatal && ACTIONS_LOCK_VERSIONS.contains(&self.version.as_str())
    }

    /// Whether nothing in the file can be trusted (`fatal`).
    pub fn is_fatal(&self) -> bool {
        self.fatal
    }

    /// `listsWorkflow`: whether the workflow (a path relative to the root of the repository, with slashes) is locked:
    /// only the workflows which are listed are held to the lock file.
    pub fn lists_workflow(&self, key: &str) -> bool {
        self.usable() && self.workflow_index.contains_key(key)
    }

    /// The workflow of the key, if it is listed.
    pub fn workflow(&self, key: &str) -> Option<&LockWorkflow> {
        self.workflow_index.get(key).map(|&i| &self.workflows[i])
    }

    /// The dependency of the canonical key (`deps[key]`).
    pub fn dependency(&self, key: &str) -> Option<&LockDependency> {
        self.dep_index.get(key).map(|&i| &self.dependencies[i])
    }

    /// `pinsAction`: whether the lock file pins the repository action to a commit for the workflow: the workflow lists
    /// "owner/repo@ref" (a sub action such as actions/cache/save is pinned by its repository), and the dependency of
    /// that key has the same ref and a full commit digest. The owner and the repo are compared case insensitively,
    /// the ref is not. Reusable workflows and Docker images are not part of the lock file.
    pub fn pins_action(&self, workflow_key: &str, u: &UsesRef) -> bool {
        if !self.usable() || u.kind != UsesKind::Action || u.dynamic {
            return false;
        }
        let Some(w) = self.workflow(workflow_key) else { return false };
        let key = format!("{}@{}", go_to_lower(&format!("{}/{}", u.owner, u.repo)), u.reference);
        for p in &w.pins {
            if p.key != key {
                continue;
            }
            return self
                .dependency(&key)
                .is_some_and(|d| d.has_ref && d.reference == p.reference && is_lock_commit(&d.commit));
        }
        false
    }

    /// `lookup`: what the entry of the workflow has for the action, the way gh actions-lock decides it: the pin
    /// owner/repo@ref is listed, or, when the ref is a full commit SHA, an entry of the repository whose commit is
    /// that SHA is (the workflow was pinned by hand and the entry has the tag it was found by). It returns the
    /// dependency of the pin which was found, or the refs of the repository which are listed instead.
    pub fn lookup(&self, workflow_key: &str, u: &UsesRef) -> (LockState, Option<&LockDependency>, Vec<String>) {
        let Some(w) = self.workflow(workflow_key) else { return (LockState::Missing, None, Vec::new()) };
        let nwo = go_to_lower(&format!("{}/{}", u.owner, u.repo));
        let want = format!("{nwo}@{}", u.reference);
        let sha = if u.ref_kind == RefKind::FullSha { go_to_lower(&u.reference) } else { String::new() };
        let mut others = Vec::new();
        for p in &w.pins {
            if p.key == want {
                return (LockState::Listed, self.dependency(&p.key), Vec::new());
            }
            if go_to_lower(&format!("{}/{}", p.owner, p.repo)) != nwo {
                continue;
            }
            if let Some(d) = self.dependency(&p.key)
                && !sha.is_empty()
                && lock_commit_hex(&d.commit).eq_ignore_ascii_case(&sha)
            {
                return (LockState::Listed, Some(d), Vec::new());
            }
            others.push(p.reference.clone());
        }
        if !others.is_empty() {
            return (LockState::OtherRef, None, others);
        }
        (LockState::Missing, None, Vec::new())
    }

    fn fail(&mut self, line: usize, col: usize, msg: String) {
        self.fatal = true;
        self.problems.push(LockProblem { line, col, msg, fatal: true });
    }

    fn problem(&mut self, n: &Node, msg: String) {
        self.problems.push(LockProblem { line: n.line, col: n.column, msg, fatal: false });
    }

    fn parse(&mut self, b: &[u8]) {
        let doc = match yaml::decode_first_document(b).and_then(|src| yaml::load(&src)) {
            Ok(d) => d,
            Err(e) => {
                self.fail(1, 1, format!("the lock file is not valid YAML: {}", yaml_error_text(&e)));
                return;
            }
        };
        let mut root: &Node = &doc.root;
        if root.kind == Kind::Document && root.content.len() == 1 {
            root = &root.content[0];
        }
        if root.kind != Kind::Mapping {
            self.fail(
                1,
                1,
                "the lock file must be a mapping with the keys \"version\", \"workflows\" and \"dependencies\""
                    .to_string(),
            );
            return;
        }

        let (mut version, mut workflows, mut deps) = (None, None, None);
        let mut seen = HashSet::new();
        for pair in root.content.as_chunks::<2>().0 {
            let (k, v) = (&pair[0], &pair[1]);
            if !seen.insert(k.value.clone()) {
                let m = format!(
                    "the key {} is repeated, which the lock file does not allow: the file is not read",
                    go_quote(&k.value)
                );
                self.fail(k.line, k.column, m);
                return;
            }
            // Other keys are ignored: the format may add some
            match k.value.as_str() {
                "version" => version = Some(v),
                "workflows" => {
                    workflows = Some(v);
                    self.workflows_node = Some(LockNode::of(v));
                    self.workflows_key = Some((k.line, k.column));
                }
                "dependencies" => {
                    deps = Some(v);
                    self.deps_node = Some(LockNode::of(v));
                    self.deps_key = Some((k.line, k.column));
                }
                _ => {}
            }
        }

        let Some(version) = version else {
            self.fail(root.line, root.column, "the lock file has no \"version\"".to_string());
            return;
        };
        if version.kind != Kind::Scalar || version.value.is_empty() {
            self.fail(version.line, version.column, "\"version\" must be a string such as \"v0.0.3\"".to_string());
            return;
        }
        self.version = version.value.clone();
        (self.version_line, self.version_col) = (version.line, version.column);
        if !ACTIONS_LOCK_VERSIONS.contains(&self.version.as_str()) {
            // The shape of another version is not known, so nothing is read from it
            return;
        }

        if let Some(w) = workflows
            && !self.parse_workflows(w)
        {
            return;
        }
        if let Some(d) = deps {
            self.parse_dependencies(d);
        }
    }

    /// `parseWorkflows`: the "workflows" mapping. It returns false when the node is not a mapping, which makes the
    /// whole file unusable.
    fn parse_workflows(&mut self, n: &Node) -> bool {
        if n.is_null() {
            return true; // "workflows:" with nothing: no workflow is locked
        }
        if n.kind != Kind::Mapping {
            self.fail(
                n.line,
                n.column,
                "\"workflows\" must be a mapping from the path of a workflow to the list of the actions it uses"
                    .to_string(),
            );
            return false;
        }
        for pair in n.content.as_chunks::<2>().0 {
            let (k, v) = (&pair[0], &pair[1]);
            let mut w = LockWorkflow {
                key: k.value.clone(),
                line: k.line,
                col: k.column,
                pins: Vec::new(),
                value: Some(LockNode::of(v)),
            };
            if k.kind != Kind::Scalar || k.value.is_empty() {
                self.problem(k, "the path of a workflow must be a non-empty string".to_string());
                continue;
            }
            if self.workflow_index.contains_key(&w.key) {
                // The official parser rejects a repeated key: no entry is the effective one
                let m = format!(
                    "the workflow {} is listed twice, which the lock file does not allow: the file is not read",
                    go_quote(&w.key)
                );
                self.fail(k.line, k.column, m);
                return false;
            }
            if v.is_null() {
                // A workflow without dependencies is recorded with an empty list
            } else if v.kind != Kind::Sequence {
                let m =
                    format!("the actions of the workflow {} must be a list of \"owner/repo@ref\"", go_quote(&w.key));
                self.problem(v, m);
            } else {
                for item in &v.content {
                    if item.kind != Kind::Scalar {
                        let m = format!(
                            "an action of the workflow {} must be a string like \"owner/repo@ref\"",
                            go_quote(&w.key)
                        );
                        self.problem(item, m);
                        continue;
                    }
                    let (p, ok) = parse_lock_pin(&item.value, item.line, item.column);
                    if !ok {
                        let m = format!(
                            "{} is not a valid dependency, which must look like \"owner/repo@ref\"",
                            go_quote(&item.value)
                        );
                        self.problem(item, m);
                        continue;
                    }
                    w.pins.push(p);
                }
            }
            self.workflow_index.insert(w.key.clone(), self.workflows.len());
            self.workflows.push(w);
        }
        true
    }

    /// `parseDependencies`: the "dependencies" mapping.
    fn parse_dependencies(&mut self, n: &Node) -> bool {
        if n.is_null() {
            return true;
        }
        if n.kind != Kind::Mapping {
            self.fail(
                n.line,
                n.column,
                "\"dependencies\" must be a mapping from \"owner/repo@ref\" to what was resolved".to_string(),
            );
            return false;
        }
        let mut seen_deps = HashSet::new();
        for pair in n.content.as_chunks::<2>().0 {
            let (k, v) = (&pair[0], &pair[1]);
            let (pin, ok) = parse_lock_pin(&k.value, k.line, k.column);
            if k.kind != Kind::Scalar || !ok {
                let m = format!(
                    "{} is not a valid dependency, which must look like \"owner/repo@ref\"",
                    go_quote(&k.value)
                );
                self.problem(k, m);
                continue;
            }
            if !seen_deps.insert(pin.raw.clone()) {
                // The official parser rejects a repeated key: no entry is the effective one
                let m = format!(
                    "the dependency {} is listed twice, which the lock file does not allow: the file is not read",
                    go_quote(&pin.raw)
                );
                self.fail(k.line, k.column, m);
                return false;
            }
            let mut d = LockDependency { pin, line: k.line, col: k.column, raw: same_yaml(v), ..Default::default() };
            if v.kind != Kind::Mapping {
                let m = format!(
                    "the dependency {} must be a mapping with \"ref\", \"commit\", \"owner_id\" and \"repo_id\"",
                    go_quote(&d.pin.raw)
                );
                self.problem(v, m);
                self.add_dependency(d);
                continue;
            }
            let mut seen_field = HashSet::new();
            for f in v.content.as_chunks::<2>().0 {
                let (fk, fv) = (&f[0], &f[1]);
                if !seen_field.insert(fk.value.clone()) {
                    let m = format!(
                        "the key {} of the dependency {} is repeated, which the lock file does not allow: the file is not read",
                        go_quote(&fk.value),
                        go_quote(&d.pin.raw)
                    );
                    self.fail(fk.line, fk.column, m);
                    return false;
                }
                // Other keys are ignored
                match fk.value.as_str() {
                    "ref" => {
                        (d.reference, d.has_ref) = scalar_of(fv);
                        (d.ref_line, d.ref_col) = (fv.line, fv.column);
                    }
                    "commit" => {
                        (d.commit, d.has_commit) = scalar_of(fv);
                        (d.commit_line, d.commit_col) = (fv.line, fv.column);
                    }
                    "hostname" => d.hostname = scalar_of(fv).0,
                    "owner_id" => {
                        (d.owner_id, d.owner_id_bad) = positive_int(fv);
                        (d.owner_id_line, d.owner_id_col) = (fv.line, fv.column);
                    }
                    "repo_id" => {
                        (d.repo_id, d.repo_id_bad) = positive_int(fv);
                        (d.repo_id_line, d.repo_id_col) = (fv.line, fv.column);
                    }
                    "uses" => {
                        if fv.kind != Kind::Sequence {
                            let m = format!(
                                "\"uses\" of the dependency {} must be a list of \"owner/repo@ref\"",
                                go_quote(&d.pin.raw)
                            );
                            self.problem(fv, m);
                            continue;
                        }
                        for item in &fv.content {
                            let (p, ok) = parse_lock_pin(&item.value, item.line, item.column);
                            if item.kind != Kind::Scalar || !ok {
                                let m = format!(
                                    "{} is not a valid dependency, which must look like \"owner/repo@ref\"",
                                    go_quote(&item.value)
                                );
                                self.problem(item, m);
                                continue;
                            }
                            d.uses.push(p);
                        }
                    }
                    _ => {}
                }
            }
            if !self.add_dependency(d) {
                return false;
            }
        }
        true
    }

    /// `addDependency`: records the dependency. The key is canonical (the owner and the repository in lower case), so
    /// two spellings of one key are one entry: the official parser accepts them when they say the same and rejects
    /// the file when they do not. It returns false when the file is rejected.
    ///
    /// The entries are the same only when their YAML is equal (`sameLockDependency`): what was written, not what was
    /// understood, the order of the keys and the lists included and the quoting of a scalar ignored.
    fn add_dependency(&mut self, d: LockDependency) -> bool {
        if let Some(&i) = self.dep_index.get(&d.pin.key) {
            if self.dependencies[i].raw != d.raw {
                let m = format!(
                    "the dependency {} is listed twice with other contents, which the lock file does not allow: the file is not read",
                    go_quote(&d.pin.raw)
                );
                self.fail(d.line, d.col, m);
                return false;
            }
            return true;
        }
        self.dep_index.insert(d.pin.key.clone(), self.dependencies.len());
        self.dependencies.push(d);
        true
    }
}

#[cfg(test)]
mod tests;
