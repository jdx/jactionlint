//! The metadata of local reusable workflows (reusable_workflow.go): `ReusableWorkflowMetadata`, read from the
//! `on.workflow_call` section of a workflow as yaml.v4 decodes it into the Go structs of v2, or written from the syntax
//! tree of a workflow which the run lints, and `LocalReusableWorkflowCache`, which keeps it for all the files linted
//! with one repository.
//!
//! The linter creates one cache per repository for a run over several files (`LocalReusableWorkflowCacheFactory`) and
//! one for each file linted alone, and hands it to the factories of the rules in
//! [`crate::RuleEnv::local_reusable_workflows`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use arbitre_config::construct::Ctor;
use arbitre_config::gopath;
use arbitre_core::gofmt::{go_quote, go_to_lower};
use arbitre_expr::{ExprNode, ExprType, visit_expr_node};
use arbitre_workflow::ast::{
    Permissions, Workflow, WorkflowCallEvent, WorkflowCallEventInputType, contains_expression,
};
use arbitre_workflow::uses::{UsesRef, canon_local_uses_spec, self_repository_problem};
use arbitre_yaml::{Kind, Node};
use indexmap::IndexMap;

use crate::pass::DebugLog;
use crate::support::action_metadata::{expected_mapping, is_alias_value, struct_entries, struct_fields};
use crate::support::exprs::{cond_expr, template_exprs};
use crate::support::sites::{is_context_variable, secret_name_of, workflow_expr_sites};

/// `ReusableWorkflowMetadataInput`: an input of a reusable workflow.
#[derive(Debug, Clone, PartialEq)]
pub struct ReusableWorkflowMetadataInput {
    /// The name as it is written.
    pub name: String,
    /// `required: true` without a `default`.
    pub required: bool,
    /// The type of the input: `any` when it is not known.
    pub ty: ExprType,
}

/// `ReusableWorkflowMetadataSecret`: a secret of a reusable workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReusableWorkflowMetadataSecret {
    /// The name as it is written.
    pub name: String,
    /// The callers must set the secret unless they inherit the secrets.
    pub required: bool,
}

/// `ReusableWorkflowMetadataOutput`: an output of a reusable workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReusableWorkflowMetadataOutput {
    /// The name as it is written.
    pub name: String,
}

/// `ReusableWorkflowPermissions`: the effective `permissions:` of a job of a reusable workflow. Either `all` is set
/// (`read-all`, `write-all`) or `scopes` has the level of each scope; both empty is `permissions: {}`, every scope
/// `none`. The names and the levels are in lower case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReusableWorkflowPermissions {
    pub all: String,
    pub scopes: IndexMap<String, String>,
}

/// `ReusableWorkflowMetadata`: what arbitre reads of a reusable workflow. The inputs, outputs and secrets are keyed
/// by their names in lower case, since they are case-insensitive, and kept in the order of the file (v2 keeps them in
/// Go maps). An empty map is Go's nil map as well.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReusableWorkflowMetadata {
    pub inputs: IndexMap<String, ReusableWorkflowMetadataInput>,
    pub outputs: IndexMap<String, ReusableWorkflowMetadataOutput>,
    pub secrets: IndexMap<String, ReusableWorkflowMetadataSecret>,
    /// The effective permissions of each job by its ID as written: its own, or the ones of the workflow when it has
    /// none. `None` when neither declares any: the job gets what the caller grants, so there is nothing to compare.
    pub job_permissions: IndexMap<String, Option<ReusableWorkflowPermissions>>,
    /// The workflow declares a top-level `concurrency:`, so a caller that only delegates to it is limited already.
    pub has_concurrency: bool,
}

/// `calleeSecretUse`: the secrets which a local reusable workflow reads, by their names in lower case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CalleeSecretUse {
    /// The secrets cannot be told: a dynamic access, an invalid expression, or a nested call with `secrets: inherit`.
    pub unknown: bool,
    /// The secrets read in jobs with an environment.
    pub in_env: BTreeSet<String>,
    /// The secrets read elsewhere.
    pub outside_env: BTreeSet<String>,
}

/// `summarizeCalleeSecretUse`.
pub fn summarize_callee_secret_use(w: &Workflow) -> CalleeSecretUse {
    let mut u = CalleeSecretUse::default();
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        if j.workflow_call.as_ref().is_some_and(|c| c.inherit_secrets) {
            u.unknown = true;
            return u;
        }
    }
    workflow_expr_sites(w, &mut |site| {
        if u.unknown {
            return;
        }
        let roots: Vec<ExprNode> = if site.cond && !site.str.contains_expression() {
            match cond_expr(&site.str) {
                Ok(root) => vec![root],
                Err(_) => {
                    u.unknown = true;
                    return;
                }
            }
        } else {
            let (roots, ok) = template_exprs(&site.str);
            if !ok {
                u.unknown = true;
                return;
            }
            roots
        };
        let in_env = site.job.is_some_and(|j| j.environment.is_some());
        for root in &roots {
            visit_expr_node(root, |node, parent, entering| {
                if !entering {
                    return;
                }
                if let Some(name) = secret_name_of(node) {
                    let names = if in_env { &mut u.in_env } else { &mut u.outside_env };
                    names.insert(go_to_lower(name));
                }
                if is_context_variable(node, "secrets") && parent.and_then(secret_name_of).is_none() {
                    u.unknown = true;
                }
            });
        }
    });
    u
}

/// `reusableFailure`: why a reusable workflow could not be loaded.
#[derive(Debug, Clone)]
enum ReusableFailure {
    /// The file could not be read: the error of Go's `os.ReadFile`.
    Read(String),
    /// The file is invalid.
    Parse(String),
}

impl ReusableFailure {
    fn err(&self, spec: &str) -> String {
        match self {
            ReusableFailure::Read(e) => format!("could not read reusable workflow file for {}: {e}", go_quote(spec)),
            ReusableFailure::Parse(e) => format!("error while parsing reusable workflow {}: {e}", go_quote(spec)),
        }
    }
}

/// `LocalReusableWorkflowCache`: the metadata of the local reusable workflows of one repository, read once. A cache
/// without a repository (`newNullLocalReusableWorkflowCache`) finds nothing.
#[derive(Default)]
pub struct LocalReusableWorkflowCache {
    /// The root directory of the repository, `None` for the null cache.
    root: Option<String>,
    /// The metadata by the canonical `./path` form of `uses:`; `None` when the workflow could not be loaded.
    cache: Mutex<HashMap<String, Option<Arc<ReusableWorkflowMetadata>>>>,
    /// Why a workflow could not be loaded. Every search of it fails again, so every workflow which calls it reports it
    /// and the linter keeps the first finding in the order of the files.
    failures: Mutex<HashMap<String, ReusableFailure>>,
    /// The secrets which each workflow reads; `None` when the workflow cannot be inspected.
    secret_uses: Mutex<HashMap<String, Option<Arc<CalleeSecretUse>>>>,
    /// The working directory, which a relative path of a workflow is relative to.
    cwd: String,
    dbg: Option<DebugLog>,
}

impl LocalReusableWorkflowCache {
    /// `NewLocalReusableWorkflowCache`: the cache of the repository at the root directory. `cwd` is the working
    /// directory, an absolute path.
    pub fn new(root: &str, cwd: &str, dbg: Option<DebugLog>) -> LocalReusableWorkflowCache {
        LocalReusableWorkflowCache { root: Some(root.to_string()), cwd: cwd.to_string(), dbg, ..Default::default() }
    }

    /// `newNullLocalReusableWorkflowCache`: a cache which never finds a workflow, for a file outside of a repository.
    pub fn null(dbg: Option<DebugLog>) -> LocalReusableWorkflowCache {
        LocalReusableWorkflowCache { dbg, ..Default::default() }
    }

    /// Whether the local spec names a workflow file inside the repository, so that it may be read.
    pub fn local_spec_in_repository(&self, spec: &str) -> bool {
        let Some(root) = &self.root else { return false };
        let r = UsesRef::parse(spec);
        if !r.is_local_workflow_call() || !self_repository_problem(spec).is_empty() {
            return false;
        }
        let file = gopath::join(&[root, &r.path]);
        if !gopath::is_path_in_dir(root, &file) {
            return false;
        }
        // A link in the checkout can lead out of the repository: compare the resolved paths. A file that cannot be
        // resolved is left to the lookup, which reports it as unreadable.
        match (std::fs::canonicalize(root), std::fs::canonicalize(&file)) {
            (Ok(root), Ok(file)) => file.starts_with(root),
            _ => true,
        }
    }

    /// The root directory of the repository (`proj.RootDir()`), `None` for the null cache.
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    fn debug(&self, msg: &str) {
        if let Some(d) = &self.dbg {
            d(&format!("[LocalReusableWorkflowCache] {msg}\n"));
        }
    }

    /// `readCache`: the entry of the key, if there is one.
    pub fn read_cache(&self, key: &str) -> Option<Option<Arc<ReusableWorkflowMetadata>>> {
        self.cache.lock().unwrap().get(key).cloned()
    }

    /// `writeCache`: sets the entry of the key. The null cache of files outside a project remembers nothing.
    /// workflow-call writes `None` for a call which it reports already, so that the file is not reported as unreadable
    /// too.
    pub fn write_cache(&self, key: &str, val: Option<Arc<ReusableWorkflowMetadata>>) {
        if self.root.is_none() {
            return;
        }
        self.cache.lock().unwrap().insert(key.to_string(), val);
    }

    fn write_failure(&self, key: &str, f: ReusableFailure) {
        self.failures.lock().unwrap().insert(key.to_string(), f);
        self.cache.lock().unwrap().insert(key.to_string(), None);
    }

    /// `FindMetadata`: the metadata of the local reusable workflow of the spec (`./path` or `$/path`). `Ok(None)` for a
    /// cache without a repository, a spec with an expression or one which is not local. A workflow which cannot be
    /// read or is invalid is an error at every search: the linter keeps only the first of the findings which describe
    /// a workflow and not its call (see `sharedFindings`), so the finding is in the first file of the run which calls
    /// the workflow, whichever thread searched first.
    pub fn find_metadata(&self, spec: &str) -> Result<Option<Arc<ReusableWorkflowMetadata>>, String> {
        let Some(root) = &self.root else { return Ok(None) };
        if contains_expression(spec) {
            return Ok(None);
        }
        // Keyed by the canonical form so that both spellings share one entry, while errors quote the spec as written
        let Some(key) = canon_local_uses_spec(spec) else { return Ok(None) };

        if let Some(f) = self.failures.lock().unwrap().get(&key) {
            return Err(f.err(spec));
        }
        if let Some(m) = self.read_cache(&key) {
            if self.dbg.is_some() {
                let shown = m.as_ref().map_or_else(|| "<nil>".to_string(), |m| format!("&{m:?}"));
                self.debug(&format!("Cache hit for {spec}: {shown}"));
            }
            return Ok(m);
        }

        let file = gopath::join(&[root, &key]);
        let src = match gopath::read_file(&file) {
            Ok(b) => b,
            Err((_, msg)) => {
                let f = ReusableFailure::Read(msg);
                let e = f.err(spec);
                self.write_failure(&key, f); // Remember that the workflow file was not found
                return Err(e);
            }
        };

        let m = match parse_reusable_workflow_metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                let f = ReusableFailure::Parse(e.replace('\n', " "));
                let e = f.err(spec);
                self.write_failure(&key, f); // Remember that the workflow file was invalid
                return Err(e);
            }
        };

        self.debug(&format!("New reusable workflow metadata at {file}: &{m:?}"));
        let m = Arc::new(m);
        self.cache.lock().unwrap().insert(key, Some(m.clone()));
        Ok(Some(m))
    }

    /// `convWorkflowPathToSpec`: the `./path` spec of the workflow at the path, which is relative to the working
    /// directory or absolute. `None` without a repository or for a path outside of it.
    pub fn conv_workflow_path_to_spec(&self, p: &str) -> Option<String> {
        let root = self.root.as_deref()?;
        let p = if gopath::is_abs(p) { p.to_string() } else { gopath::join(&[&self.cwd, p]) };
        if !gopath::is_path_in_dir(root, &p) {
            return None;
        }
        let p = gopath::rel_slash(root, &p)?;
        Some(if p.starts_with("./") { p } else { format!("./{p}") })
    }

    /// `WriteWorkflowCallEvent`: writes the metadata of the workflow at the path (relative to the working directory or
    /// absolute) from its `workflow_call` event, so that the file need not be read again. It does nothing without a
    /// repository, for a path outside of it, or when the workflow is in the cache already.
    pub fn write_workflow_call_event(&self, wpath: &str, event: &WorkflowCallEvent) {
        self.write_workflow_call_event_from_workflow(wpath, event, None);
    }

    /// `WriteWorkflowCallEventFromWorkflow`: like [`Self::write_workflow_call_event`], and with the workflow it also
    /// records the effective permissions of each job, which the permission checks of the callers compare.
    pub fn write_workflow_call_event_from_workflow(
        &self,
        wpath: &str,
        event: &WorkflowCallEvent,
        w: Option<&Workflow>,
    ) {
        let Some(spec) = self.conv_workflow_path_to_spec(wpath) else { return };
        self.debug(&format!("Workflow call spec from workflow path {wpath}: {spec}"));

        if self.cache.lock().unwrap().contains_key(&spec) {
            return;
        }

        let mut m = ReusableWorkflowMetadata {
            // Read from the source by the reader of the files, so that both producers agree on YAML null and its tags
            has_concurrency: w.is_some_and(|w| {
                parse_reusable_workflow_metadata(w.source.as_bytes()).is_ok_and(|m| m.has_concurrency)
            }),
            ..Default::default()
        };
        for i in event.inputs.iter().flatten() {
            let ty = match i.ty {
                WorkflowCallEventInputType::Boolean => ExprType::Bool,
                WorkflowCallEventInputType::Number => ExprType::Number,
                WorkflowCallEventInputType::String => ExprType::String,
                WorkflowCallEventInputType::Invalid => ExprType::Any,
            };
            let required = i.required.as_ref().is_some_and(|r| r.value) && i.default.is_none();
            m.inputs.insert(i.id.clone(), ReusableWorkflowMetadataInput { name: i.name.value.clone(), required, ty });
        }
        for (n, o) in event.outputs.iter().flatten() {
            m.outputs.insert(n.clone(), ReusableWorkflowMetadataOutput { name: o.name.value.clone() });
        }
        for (n, s) in event.secrets.iter().flatten() {
            let required = s.required.as_ref().is_some_and(|r| r.value);
            m.secrets.insert(n.clone(), ReusableWorkflowMetadataSecret { name: s.name.value.clone(), required });
        }

        if let Some(w) = w
            && let Some(jobs) = w.jobs.as_ref().filter(|j| !j.is_empty())
        {
            let wp = convert_ast_permissions(w.permissions.as_ref());
            for j in jobs.values() {
                // The ID as written; the keys of the jobs are in lower case
                let p = match &j.permissions {
                    Some(p) => convert_ast_permissions(Some(p)),
                    None => wp.clone(),
                };
                m.job_permissions.insert(j.id.value.clone(), p);
            }
        }

        if self.dbg.is_some() {
            self.debug(&format!("Workflow call metadata from workflow {wpath}: &{m:?}"));
        }
        self.write_converted(spec, m);
    }

    /// The end of [`Self::write_workflow_call_event_from_workflow`]: like v2, the metadata of the workflow replaces an
    /// entry which a search wrote since it checked the cache, so that the callers compare what the run lints. A
    /// failure of the search stays recorded apart, and is still what the search of the workflow returns.
    fn write_converted(&self, spec: String, m: ReusableWorkflowMetadata) {
        self.cache.lock().unwrap().insert(spec, Some(Arc::new(m)));
    }

    /// `secretUse`: the secrets which the local reusable workflow of the spec reads. `None` when it cannot be
    /// inspected: no repository, an expression, a call which is not local, a file which cannot be read or has an
    /// error, or a workflow without a `workflow_call` trigger.
    pub fn secret_use(&self, spec: &str) -> Option<Arc<CalleeSecretUse>> {
        let root = self.root.as_deref()?;
        if contains_expression(spec) {
            return None;
        }
        let r = UsesRef::parse(spec);
        if !r.is_local_workflow_call() || !self_repository_problem(spec).is_empty() {
            return None;
        }
        let key = r.path;
        let file = gopath::join(&[root, &key]);
        if !gopath::is_path_in_dir(root, &file) {
            return None;
        }
        if let Some(u) = self.secret_uses.lock().unwrap().get(&key) {
            return u.clone();
        }
        let mut u = None;
        if let Ok(b) = std::fs::read(&file)
            && let Ok(text) = arbitre_yaml::decode_first_document(&b)
            && let (Some(w), errs) = arbitre_workflow::parse(&text)
            && errs.is_empty()
            && w.find_workflow_call_event().is_some()
        {
            // A partial tree could miss a job which reads the secret
            u = Some(Arc::new(summarize_callee_secret_use(&w)));
        }
        self.secret_uses.lock().unwrap().insert(key, u.clone());
        u
    }
}

/// `convertASTPermissions`: the permissions of the syntax tree, `None` when none are declared.
pub(crate) fn convert_ast_permissions(p: Option<&Permissions>) -> Option<ReusableWorkflowPermissions> {
    let p = p?;
    if let Some(all) = &p.all {
        return Some(ReusableWorkflowPermissions { all: go_to_lower(&all.value), ..Default::default() });
    }
    let scopes = p.scopes.iter().flatten().map(|(n, s)| (go_to_lower(n), go_to_lower(&s.value.value))).collect();
    Some(ReusableWorkflowPermissions { scopes, ..Default::default() })
}

/// `decodePermissionsNode`: the permissions of a `permissions:` node, `None` when it is absent or null. Like v2, a
/// recursive alias is read as the node of its anchor, which the constructor of the document finds. The value of a
/// scope which is a recursive alias is the empty value of that node, a mapping or a sequence, as in v2.
fn decode_permissions_node(c: &Ctor, n: Option<&Node>) -> Option<ReusableWorkflowPermissions> {
    let mut n = n?;
    let target;
    if n.kind == Kind::Alias {
        target = c.alias_target(n)?;
        n = &target;
    }
    match n.kind {
        Kind::Scalar => {
            let v = go_to_lower(&n.value);
            if v.is_empty() || v == "null" || v == "~" {
                return None;
            }
            // The read-all and write-all form
            Some(ReusableWorkflowPermissions { all: v, ..Default::default() })
        }
        Kind::Mapping => {
            let mut p = ReusableWorkflowPermissions::default();
            let written = written_values(n);
            for (i, kv) in n.content.chunks(2).enumerate().filter(|(_, kv)| kv.len() == 2) {
                p.scopes.insert(go_to_lower(written[i * 2]), go_to_lower(&kv[1].value));
            }
            Some(p)
        }
        _ => None,
    }
}

/// `ReusableWorkflowMetadataInput.UnmarshalYAML`: decodes one input, adding the errors to the constructor. A null
/// node is not decoded (yaml.v4 does not call `UnmarshalYAML` for it): its type is `any`.
fn decode_input(c: &mut Ctor, name: &str, v: &Node) -> Option<ReusableWorkflowMetadataInput> {
    let mut input = ReusableWorkflowMetadataInput { name: name.to_string(), required: false, ty: ExprType::Any };
    if v.is_null() {
        return Some(input);
    }
    // n.Decode(&md) into the struct `metadata`: a decode of its own, whose errors are returned as they are
    let mut d = c.nested();
    let (mut required, mut has_default, mut ty) = (false, false, String::new());
    struct_fields(&mut d, v, "arbitre.metadata", &mut |d, field, f| match field {
        "required" => {
            if let Some(b) = d.bool(f) {
                required = b;
            }
        }
        // A *string: null leaves it nil
        "default" => has_default = d.string(f, "string").is_some(),
        "type" => ty = d.string(f, "string").unwrap_or_default(),
        _ => {}
    });
    // `n.Decode` returns the error which stopped it alone (a merge which is not a mapping), which yaml.v4 reports at
    // the node of the input as an error of `UnmarshalYAML`
    if let Some(e) = d.failed {
        c.custom_error(v, e);
        return None;
    }
    if !d.errors.is_empty() {
        c.errors.extend(d.errors);
        return None;
    }
    input.required = required && !has_default;
    input.ty = match ty.as_str() {
        "boolean" => ExprType::Bool,
        "number" => ExprType::Number,
        "string" => ExprType::String,
        _ => ExprType::Any,
    };
    Some(input)
}

/// `ReusableWorkflowMetadataInputs.UnmarshalYAML`. `None` after an error, which is added to the constructor.
fn decode_inputs(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ReusableWorkflowMetadataInput>> {
    // yaml.v4 follows a recursive alias before it calls `UnmarshalYAML`
    if n.kind == Kind::Alias {
        return c.alias(n, decode_inputs).flatten();
    }
    if n.is_null() {
        return Some(IndexMap::new());
    }
    if n.kind != Kind::Mapping {
        c.custom_error(n, expected_mapping("on.workflow_call.inputs", n));
        return None;
    }
    let mut md = IndexMap::new();
    let written = written_values(n);
    for (i, kv) in n.content.chunks(2).enumerate().filter(|(_, kv)| kv.len() == 2) {
        let k = written[i * 2];
        let m = decode_input(c, k, &kv[1])?;
        md.insert(go_to_lower(k), m);
    }
    Some(md)
}

/// `ReusableWorkflowMetadataSecrets.UnmarshalYAML`.
fn decode_secrets(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ReusableWorkflowMetadataSecret>> {
    if n.kind == Kind::Alias {
        return c.alias(n, decode_secrets).flatten();
    }
    if n.is_null() {
        return Some(IndexMap::new());
    }
    if n.kind != Kind::Mapping {
        c.custom_error(n, expected_mapping("on.workflow_call.secrets", n));
        return None;
    }
    let mut md = IndexMap::new();
    let written = written_values(n);
    for (i, kv) in n.content.chunks(2).enumerate().filter(|(_, kv)| kv.len() == 2) {
        let k = written[i * 2];
        // v.Decode(&s) into the struct: `required`, and `Name`, which has no tag and so the key `name`
        let mut d = c.nested();
        let mut required = false;
        struct_fields(&mut d, &kv[1], "arbitre.ReusableWorkflowMetadataSecret", &mut |d, field, f| match field {
            "required" => {
                if let Some(b) = d.bool(f) {
                    required = b;
                }
            }
            "name" => {
                d.string(f, "string");
            }
            _ => {}
        });
        // The error which stopped `v.Decode` is reported at the node of the secrets, as an error of `UnmarshalYAML`
        if let Some(e) = d.failed {
            c.custom_error(n, e);
            return None;
        }
        if !d.errors.is_empty() {
            c.errors.extend(d.errors);
            return None;
        }
        md.insert(go_to_lower(k), ReusableWorkflowMetadataSecret { name: k.to_string(), required });
    }
    Some(md)
}

/// `ReusableWorkflowMetadataOutputs.UnmarshalYAML`.
fn decode_outputs(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ReusableWorkflowMetadataOutput>> {
    if n.kind == Kind::Alias {
        return c.alias(n, decode_outputs).flatten();
    }
    if n.is_null() {
        return Some(IndexMap::new());
    }
    if n.kind != Kind::Mapping {
        c.custom_error(n, expected_mapping("on.workflow_call.outputs", n));
        return None;
    }
    let mut md = IndexMap::new();
    for k in written_values(n).into_iter().step_by(2) {
        md.insert(go_to_lower(k), ReusableWorkflowMetadataOutput { name: k.to_string() });
    }
    Some(md)
}

/// `Decode` of the value of `workflow_call:` into a `ReusableWorkflowMetadata`.
fn decode_metadata(c: &mut Ctor, n: &Node) -> ReusableWorkflowMetadata {
    let mut m = ReusableWorkflowMetadata::default();
    struct_fields(c, n, "arbitre.ReusableWorkflowMetadata", &mut |c, field, v| match field {
        "inputs" => m.inputs = decode_inputs(c, v).unwrap_or_default(),
        "outputs" => m.outputs = decode_outputs(c, v).unwrap_or_default(),
        "secrets" => m.secrets = decode_secrets(c, v).unwrap_or_default(),
        _ => {}
    });
    m
}

/// The value of each node of the content of `parent` as v2 reads it from the nodes as they are written, where an
/// alias is a node of its own whose value is the name of its anchor (the keys of a mapping are read so: the names of
/// the triggers, jobs, permission scopes, inputs, secrets and outputs). See [`written_aliases`].
fn written_values(parent: &Node) -> Vec<&str> {
    parent
        .content
        .iter()
        .zip(written_aliases(parent))
        .map(|(n, alias)| match (n.kind, alias) {
            // A recursive alias stays an alias node
            (Kind::Alias, _) => n.alias.as_str(),
            (_, true) => n.anchor.as_str(),
            _ => n.value.as_str(),
        })
        .collect()
}

/// Whether each node of the content of `parent` is written as an alias. [`arbitre_yaml::load`] replaces an alias
/// by the node of its anchor, the same shared node, which is written before the alias: a node with an anchor is an
/// alias when it starts before `parent`, so its anchor is outside of it, or when it is a node of an earlier node of
/// the content, so its anchor is there. The first node of a block mapping starts where the mapping does. Positions do
/// not tell an alias inside `parent` from a node written in place: the empty value of a key written with `?` and no
/// `:` is placed where the next key starts, the anchor of that key included.
fn written_aliases(parent: &Node) -> Vec<bool> {
    let start = (parent.line, parent.column);
    let mut earlier: HashSet<*const Node> = HashSet::new();
    parent
        .content
        .iter()
        .map(|n| {
            if n.kind == Kind::Alias {
                return true;
            }
            if !n.anchor.is_empty() && ((n.line, n.column) < start || earlier.contains(&Rc::as_ptr(n))) {
                return true;
            }
            // The nodes of an alias are all written before it, so only the nodes written in place are added
            let mut stack = vec![n];
            while let Some(m) = stack.pop() {
                earlier.insert(Rc::as_ptr(m));
                stack.extend(m.content.iter());
            }
            false
        })
        .collect()
}

/// `parseReusableWorkflowMetadata`: the metadata of the content of a reusable workflow.
pub fn parse_reusable_workflow_metadata(src: &[u8]) -> Result<ReusableWorkflowMetadata, String> {
    let yaml_err = |e: arbitre_yaml::YamlError| {
        if e.line == 0 {
            format!("yaml: {}", e.message)
        } else {
            format!("go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message)
        }
    };
    let text = arbitre_yaml::decode_first_document(src).map_err(yaml_err)?;
    let doc = arbitre_yaml::load(&text).map_err(yaml_err)?;

    // yaml.Unmarshal into a struct of three yaml.Node fields, which keep the nodes as they are: an alias stays an
    // alias node, which has no content
    let (mut on, mut permissions, mut jobs): (Option<Node>, Option<Node>, Option<Node>) = (None, None, None);
    let mut has_concurrency = false;
    let mut c = Ctor::for_document(&doc.root);
    if let Some(root) = doc.root.content.first() {
        let root_aliases = written_aliases(root);
        // An entry of the root mapping is read from where it is written; an entry of a merged mapping is not in it
        let is_alias_value =
            |k: &Node, v: &Node| match root.content.chunks(2).position(|kv| {
                kv.len() == 2 && std::ptr::eq(Rc::as_ptr(&kv[0]), k) && std::ptr::eq(Rc::as_ptr(&kv[1]), v)
            }) {
                Some(i) => root_aliases[i * 2 + 1],
                None => is_alias_value(k, v),
            };
        struct_entries(&mut c, root, "arbitre.workflow", &mut |c, field, k, v| match field {
            "on" => on = Some(v.clone()),
            // A recursive alias is followed here: the constructor knows it by its address, which a copy does not have
            "permissions" => permissions = Some(c.alias_target(v).map_or_else(|| v.clone(), |t| (*t).clone())),
            "jobs" => jobs = (!is_alias_value(k, v)).then(|| v.clone()),
            "concurrency" => has_concurrency = !(v.kind == Kind::Scalar && v.tag == "!!null"),
            _ => {}
        });
    }
    // A merge which is not a mapping stops the decode, and yaml.v4 returns that error alone
    if let Some(e) = c.failed.take() {
        return Err(e);
    }
    let doc_ctor = c.nested();
    c.result()?;

    let Some(n) = on else { return Err("\"on:\" is not found".to_string()) };

    let mut m = None;
    match n.kind {
        // on:
        //   workflow_call:
        Kind::Mapping => {
            let written = written_values(&n);
            if let Some(i) = (0..n.content.len() / 2).find(|i| go_to_lower(written[i * 2]) == "workflow_call") {
                let mut c = doc_ctor.nested();
                let v = decode_metadata(&mut c, &n.content[i * 2 + 1]);
                if let Some(e) = c.failed {
                    return Err(e);
                }
                c.result()?;
                m = Some(v);
            }
        }
        // on: workflow_call
        Kind::Scalar if go_to_lower(&n.value) == "workflow_call" => m = Some(ReusableWorkflowMetadata::default()),
        // on: [workflow_call]
        Kind::Sequence if written_values(&n).iter().any(|e| go_to_lower(e) == "workflow_call") => {
            m = Some(ReusableWorkflowMetadata::default())
        }
        _ => {}
    }
    let Some(mut m) = m else {
        return Err(format!(
            "\"workflow_call\" event trigger is not found in \"on:\" at line {}, column {}",
            n.line, n.column
        ));
    };

    m.has_concurrency = has_concurrency;

    // The permissions of the workflow, and the effective ones of each job
    let wp = decode_permissions_node(&doc_ctor, permissions.as_ref());
    if let Some(jobs) = jobs.filter(|j| j.kind == Kind::Mapping && !j.content.is_empty()) {
        let (ids, aliases) = (written_values(&jobs), written_aliases(&jobs));
        for (i, kv) in jobs.content.chunks(2).enumerate().filter(|(_, kv)| kv.len() == 2) {
            let job = &kv[1];
            // An aliased job is skipped as v2 skips its alias node
            if job.kind != Kind::Mapping || aliases[i * 2 + 1] {
                continue;
            }
            let keys = written_values(job);
            let jp = match (0..job.content.len() / 2).find(|j| go_to_lower(keys[j * 2]) == "permissions") {
                Some(j) => decode_permissions_node(&doc_ctor, Some(&job.content[j * 2 + 1])),
                None => wp.clone(),
            };
            m.job_permissions.insert(ids[i * 2].to_string(), jp);
        }
    }

    Ok(m)
}

/// `LocalReusableWorkflowCacheFactory`: one cache per repository, by its root directory.
#[derive(Default)]
pub struct LocalReusableWorkflowCacheFactory {
    caches: HashMap<String, Arc<LocalReusableWorkflowCache>>,
    cwd: String,
    dbg: Option<DebugLog>,
}

impl LocalReusableWorkflowCacheFactory {
    pub fn new(cwd: &str, dbg: Option<DebugLog>) -> LocalReusableWorkflowCacheFactory {
        LocalReusableWorkflowCacheFactory { caches: HashMap::new(), cwd: cwd.to_string(), dbg }
    }

    /// `GetCache`: the cache of the repository at the root, or a null cache without one.
    pub fn get_cache(&mut self, root: Option<&str>) -> Arc<LocalReusableWorkflowCache> {
        let Some(root) = root else { return Arc::new(LocalReusableWorkflowCache::null(self.dbg.clone())) };
        self.caches
            .entry(root.to_string())
            .or_insert_with(|| Arc::new(LocalReusableWorkflowCache::new(root, &self.cwd, self.dbg.clone())))
            .clone()
    }
}

#[cfg(test)]
mod tests;
