//! The metadata of local actions (action_metadata.go): `ActionMetadata`, decoded from an action.yml as yaml.v4 decodes
//! it into the Go structs of v2, and `LocalActionsCache`, which reads the metadata of the actions of one repository
//! once for all the files linted with it.
//!
//! The linter creates one cache per repository for a run over several files (`LocalActionsCacheFactory`) and one
//! for each file linted alone, and hands it to the factories of the rules in [`crate::RuleEnv::local_actions`].

use std::any::Any as StdAny;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use jactionlint_config::construct::{Any, Ctor, Scalar, scalar};
use jactionlint_config::gopath;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::uses::canon_local_uses_spec;
use jactionlint_yaml::{Kind, Node};

use crate::pass::DebugLog;

/// `ActionMetadataInput`: an input of the `inputs` section of action.yml.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionMetadataInput {
    /// The name as it is written.
    pub name: String,
    /// The input is mandatory: `required: true` without a `default`.
    pub required: bool,
    /// The input has a `deprecationMessage` key.
    pub deprecated: bool,
    /// The deprecation message without the spaces around it.
    pub deprecation_message: String,
}

/// `ActionMetadataOutput`: an output of the `outputs` section of action.yml.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionMetadataOutput {
    pub name: String,
}

/// `ActionMetadataRuns`: the `runs` section of action.yml. A string which is not written is empty; a list or a
/// mapping which is not written (or is null) is `None`, as a nil slice or map of Go.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionMetadataRuns {
    pub using: String,
    pub main: String,
    pub pre: String,
    pub pre_if: String,
    pub post: String,
    pub post_if: String,
    /// The steps of a composite action, each decoded into Go's `any`.
    pub steps: Option<Vec<Any>>,
    pub image: String,
    pub pre_entrypoint: String,
    pub entrypoint: String,
    pub post_entrypoint: String,
    pub args: Option<Vec<Any>>,
    /// A `map[string]any`, in the order of the file.
    pub env: Option<Vec<(String, Any)>>,
}

/// `ActionMetadataBranding`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionMetadataBranding {
    pub icon: String,
    pub color: String,
}

/// `ActionMetadata`: what jactionlint reads of an action.yml. The inputs and outputs are keyed by their names in lower
/// case, since they are case-insensitive, and kept in the order of the file (v2 keeps them in a Go map).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActionMetadata {
    dir: String,
    file: String,
    pub name: String,
    pub description: String,
    /// `None` when the file has no `inputs` (a nil map of Go).
    pub inputs: Option<IndexMap<String, ActionMetadataInput>>,
    pub outputs: Option<IndexMap<String, ActionMetadataOutput>>,
    pub skip_inputs: bool,
    pub skip_outputs: bool,
    pub runs: ActionMetadataRuns,
    pub branding: ActionMetadataBranding,
}

impl ActionMetadata {
    /// `Dir`: the directory of the action.
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// `Path`: the path of the metadata file.
    pub fn path(&self) -> String {
        gopath::join(&[&self.dir, &self.file])
    }

    /// The inputs, in the order of the file.
    pub fn inputs(&self) -> impl Iterator<Item = (&String, &ActionMetadataInput)> {
        self.inputs.iter().flat_map(|m| m.iter())
    }

    /// The input with the ID in lower case.
    pub fn input(&self, id: &str) -> Option<&ActionMetadataInput> {
        self.inputs.as_ref().and_then(|m| m.get(id))
    }

    /// The outputs, in the order of the file.
    pub fn outputs(&self) -> impl Iterator<Item = (&String, &ActionMetadataOutput)> {
        self.outputs.iter().flat_map(|m| m.iter())
    }
}

/// `expectedMapping` (reusable_workflow.go).
pub(crate) fn expected_mapping(what: &str, n: &Node) -> String {
    format!(
        "yaml: {what} must be mapping node but {} node was found at line {}, column {}",
        n.kind.name(),
        n.line,
        n.column
    )
}

/// Decodes the value of a field: called with its name, its key node and its value node.
pub(crate) type FieldFn<'f> = dyn FnMut(&mut Ctor, &str, &Node, &Node) + 'f;

/// Decodes a mapping into a Go struct or a map with string keys (`mappingStruct` or `mapping`, and `merge`, of
/// yaml.v4): `field` decodes the value of each field, in the order yaml.v4 decodes them, so that the errors are collected
/// in its order. That is the key and then the value of each entry of the mapping, then the entries of its merge (`<<`)
/// which are not set yet, each merged mapping checked for keys written twice as yaml.v4 reaches it. A merge whose value
/// is not a mapping (or a sequence of mappings) stops the decode where yaml.v4 meets it. False for a null node or an
/// error.
pub(crate) fn struct_fields(
    c: &mut Ctor,
    n: &Node,
    go_type: &str,
    field: &mut dyn FnMut(&mut Ctor, &str, &Node),
) -> bool {
    struct_entries(c, n, go_type, &mut |c, name, _, v| field(c, name, v))
}

/// [`struct_fields`], which also gives `field` the key node of each field.
pub(crate) fn struct_entries(c: &mut Ctor, n: &Node, go_type: &str, field: &mut FieldFn) -> bool {
    if n.kind == Kind::Alias {
        return c.alias(n, |c, t| struct_entries(c, t, go_type, field)).unwrap_or(false);
    }
    let Some(pairs) = c.mapping(n, go_type) else { return false };
    mapping_fields(c, &pairs, go_type, None, field);
    true
}

/// The entries of a mapping whose keys are unique. `merged` are the names of the fields set already when the mapping
/// is merged into another (`mergedFields`): those are not set again, and the mapping adds its own.
fn mapping_fields(
    c: &mut Ctor,
    pairs: &[(&Node, &Node)],
    go_type: &str,
    mut merged: Option<&mut Vec<String>>,
    field: &mut FieldFn,
) {
    let mut merge = None;
    for &(k, v) in pairs {
        if c.failed.is_some() {
            return; // A `Fail` stops the decode
        }
        if k.kind == Kind::Scalar && k.tag == "!!merge" {
            merge = Some(v);
            continue;
        }
        let Some(name) = c.key(k) else { continue };
        if let Some(m) = merged.as_deref_mut() {
            if m.contains(&name) {
                continue;
            }
            m.push(name.clone());
        }
        field(c, &name, k, v);
    }
    let Some(m) = merge else { return };
    if c.failed.is_some() {
        return;
    }
    // The keys of the mapping which has the merge are set already; yaml.v4 decodes them into `any`, so only a string
    // can be the name of a field
    let mut own;
    let merged = match merged {
        Some(m) => m,
        None => {
            own = pairs
                .iter()
                .filter(|(k, _)| k.kind == Kind::Scalar && matches!(scalar(k), Scalar::Str(_)))
                .map(|(k, _)| k.value.clone())
                .collect();
            &mut own
        }
    };
    // The mappings of a sequence are merged one after the other, up to the first which is not a mapping
    let items: Vec<&Node> = match m.kind {
        Kind::Sequence => m.content.iter().map(|x| &**x).collect(),
        _ => vec![m],
    };
    for mm in items {
        if c.failed.is_some() {
            return;
        }
        merge_mapping(c, mm, go_type, merged, field);
    }
}

/// Merges one mapping of a merge key, or fails when the node is not a mapping.
fn merge_mapping(c: &mut Ctor, m: &Node, go_type: &str, merged: &mut Vec<String>, field: &mut FieldFn) {
    match m.kind {
        Kind::Mapping => {
            if let Some(pairs) = c.mapping(m, go_type) {
                mapping_fields(c, &pairs, go_type, Some(merged), field);
            }
        }
        // A recursive alias: its node is checked first, then decoded, which fails when it meets the alias again
        Kind::Alias => match c.alias_target(m) {
            Some(t) if t.kind != Kind::Mapping => fail(c, merge_error(&t)),
            _ => {
                c.alias(m, |c, t| merge_mapping(c, t, go_type, merged, field));
            }
        },
        _ => fail(c, merge_error(m)),
    }
}

/// `Fail`: stops the decode with the error, unless it stopped already.
fn fail(c: &mut Ctor, e: String) {
    c.failed.get_or_insert(e);
}

/// The value of an entry of a mapping is an alias. [`jactionlint_yaml::load`] replaces an alias by the node of its
/// anchor, which is written before the key, while a value written where it is starts after its key. v2 reads some
/// nodes as they are written, where an alias is a node of its own, without content.
pub(crate) fn is_alias_value(k: &Node, v: &Node) -> bool {
    (v.line, v.column) <= (k.line, k.column)
}

/// `failWantMap`: the error of a merge (`<<`) whose value is neither a mapping nor a sequence of mappings. It stops
/// the decoding (a `Fail` of yaml.v4), and is the only error returned.
fn merge_error(n: &Node) -> String {
    format!(
        "go-yaml load error in constructor at L{}.C{}: map merge requires map or sequence of maps as the value",
        n.line, n.column
    )
}

/// Decodes into a Go `string`, the empty string for null.
fn string_field(c: &mut Ctor, n: &Node) -> String {
    c.string(n, "string").unwrap_or_default()
}

/// Decodes into a `[]any`.
fn any_slice(c: &mut Ctor, n: &Node) -> Option<Vec<Any>> {
    if n.kind == Kind::Alias {
        return c.alias(n, any_slice).flatten();
    }
    let items = c.sequence(n, "[]interface {}")?;
    Some(items.iter().map(|i| c.any(i)).collect())
}

/// Decodes into a `map[string]any`. Like yaml.v4, the keys of a merge (`<<`) which the mapping does not set are added
/// to the map, and a merge whose value is not a mapping (or a sequence of mappings) is an error.
fn any_map(c: &mut Ctor, n: &Node) -> Option<Vec<(String, Any)>> {
    let mut m = Vec::new();
    struct_fields(c, n, "map[string]interface {}", &mut |c, k, v| {
        let v = c.any(v);
        m.push((k.to_string(), v));
    })
    .then_some(m)
}

/// `ActionMetadataInputs.UnmarshalYAML`. An error is added to the constructor; the inputs are returned with the
/// error about an unexpected key, which does not stop the decoding.
fn decode_inputs(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ActionMetadataInput>> {
    if n.kind == Kind::Alias {
        return c.alias(n, decode_inputs).flatten();
    }
    if n.is_null() {
        return None;
    }
    if n.kind != Kind::Mapping {
        c.custom_error(n, expected_mapping("inputs", n));
        return None;
    }
    let mut err = None;
    let mut md: IndexMap<String, ActionMetadataInput> = IndexMap::new();
    for p in n.content.chunks(2).filter(|p| p.len() == 2) {
        let (k, v) = (&p[0].value, &*p[1]);

        // v.Decode(&m) into `actionInputMetadata`: a decode of its own, whose errors are returned as they are
        let mut d = c.nested();
        let (mut required, mut has_default, mut deprecation) = (false, false, String::new());
        struct_fields(&mut d, v, "jactionlint.actionInputMetadata", &mut |d, name, f| match name {
            "required" => {
                if let Some(b) = d.bool(f) {
                    required = b;
                }
            }
            "default" => {
                if d.string(f, "string").is_some() {
                    has_default = true;
                }
            }
            "deprecationMessage" => deprecation = string_field(d, f),
            _ => {}
        });
        // `v.Decode` returns the error which stopped it alone, which yaml.v4 reports at the node of the inputs as an
        // error of `UnmarshalYAML`; the other errors are added as they are. Either way the inputs are not set.
        if let Some(e) = d.failed {
            c.custom_error(n, e);
            return None;
        }
        if !d.errors.is_empty() {
            c.errors.extend(d.errors);
            return None;
        }

        let id = go_to_lower(k);
        if md.contains_key(&id) {
            c.custom_error(n, format!("input {} is duplicated", go_quote(k)));
            return None;
        }

        // The value of `deprecationMessage: ` is null, so whether the key exists is told from the keys. v2 reads the
        // keys of the node as it is written: an alias has none
        let mut dep = false;
        if v.kind == Kind::Mapping && !is_alias_value(&p[0], v) {
            for kv in v.content.iter().step_by(2) {
                match kv.value.as_str() {
                    "deprecationMessage" => dep = true,
                    "description" | "required" | "default" => {}
                    // Not returned at once, so that the metadata is still returned with the error (lenient decoding)
                    other => {
                        err =
                            Some(format!("unexpected key {} for definition of input {}", go_quote(other), go_quote(k)))
                    }
                }
            }
        }

        md.insert(
            id,
            ActionMetadataInput {
                name: k.clone(),
                required: required && !has_default,
                deprecated: dep,
                deprecation_message: deprecation.trim().to_string(),
            },
        );
    }
    if let Some(e) = err {
        c.custom_error(n, e);
    }
    Some(md)
}

/// `ActionMetadataOutputs.UnmarshalYAML`.
fn decode_outputs(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ActionMetadataOutput>> {
    if n.kind == Kind::Alias {
        return c.alias(n, decode_outputs).flatten();
    }
    if n.is_null() {
        return None;
    }
    if n.kind != Kind::Mapping {
        c.custom_error(n, expected_mapping("outputs", n));
        return None;
    }
    let mut md = IndexMap::new();
    for k in n.content.iter().step_by(2) {
        let id = go_to_lower(&k.value);
        if md.contains_key(&id) {
            c.custom_error(n, format!("output {} is duplicated", go_quote(&k.value)));
            return None;
        }
        md.insert(id, ActionMetadataOutput { name: k.value.clone() });
    }
    Some(md)
}

fn decode_runs(c: &mut Ctor, n: &Node, r: &mut ActionMetadataRuns) {
    struct_fields(c, n, "jactionlint.ActionMetadataRuns", &mut |c, name, v| match name {
        "using" => r.using = string_field(c, v),
        "main" => r.main = string_field(c, v),
        "pre" => r.pre = string_field(c, v),
        "pre-if" => r.pre_if = string_field(c, v),
        "post" => r.post = string_field(c, v),
        "post-if" => r.post_if = string_field(c, v),
        "steps" => r.steps = any_slice(c, v),
        "image" => r.image = string_field(c, v),
        "pre-entrypoint" => r.pre_entrypoint = string_field(c, v),
        "entrypoint" => r.entrypoint = string_field(c, v),
        "post-entrypoint" => r.post_entrypoint = string_field(c, v),
        "args" => r.args = any_slice(c, v),
        "env" => r.env = any_map(c, v),
        _ => {}
    });
}

fn decode_branding(c: &mut Ctor, n: &Node, b: &mut ActionMetadataBranding) {
    struct_fields(c, n, "jactionlint.ActionMetadataBranding", &mut |c, name, v| match name {
        "icon" => b.icon = string_field(c, v),
        "color" => b.color = string_field(c, v),
        _ => {}
    });
}

/// `yaml.Unmarshal` of action.yml into an `ActionMetadata`: the metadata, with the errors of the constructor of
/// yaml.v4 (each `line N: message`), or the message of a YAML syntax error.
fn unmarshal(b: &[u8]) -> Result<(ActionMetadata, Vec<String>), String> {
    let yaml_err = |e: jactionlint_yaml::YamlError| {
        if e.line == 0 {
            format!("yaml: {}", e.message)
        } else {
            format!("go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message)
        }
    };
    let src = jactionlint_yaml::decode_first_document(b).map_err(yaml_err)?;
    let doc = jactionlint_yaml::load(&src).map_err(yaml_err)?;
    let mut meta = ActionMetadata::default();
    let mut c = Ctor::for_document(&doc.root);
    if let Some(root) = doc.root.content.first() {
        struct_fields(&mut c, root, "jactionlint.ActionMetadata", &mut |c, name, v| match name {
            "name" => meta.name = string_field(c, v),
            "description" => meta.description = string_field(c, v),
            "inputs" => meta.inputs = decode_inputs(c, v),
            "outputs" => meta.outputs = decode_outputs(c, v),
            "runs" => decode_runs(c, v, &mut meta.runs),
            "branding" => decode_branding(c, v, &mut meta.branding),
            _ => {}
        });
    }
    // A merge (`<<`) that is not a mapping, or an alias inside the node of its own anchor, stops the decode, and
    // yaml.v4 returns that error alone: the first one met in the order of yaml.v4, which decodes the values of a
    // mapping before it merges the mappings of its `<<`
    if let Some(e) = c.failed {
        return Ok((meta, vec![e]));
    }
    Ok((meta, c.errors))
}

/// `decodeActionMetadata`: parses the content of an action.yml. The error says what is wrong with the file in one
/// line, without the name of the file. With `lenient` the metadata of a file whose only problem is a key of an input
/// which GitHub does not document (many actions write `type: string` there) is returned.
pub fn decode_action_metadata(b: &[u8], lenient: bool) -> Result<ActionMetadata, String> {
    let (meta, errs) = unmarshal(b)?;
    if errs.is_empty() {
        return Ok(meta);
    }
    // onlyUnexpectedInputKeys: the messages without their `line N: `
    if lenient && errs.iter().all(|e| e.split_once(": ").is_some_and(|(_, m)| m.starts_with("unexpected key "))) {
        return Ok(meta);
    }
    // A single error is reported as `line N: message`, several as yaml.v4 joins them
    if errs.len() == 1 {
        return Err(errs.into_iter().next().unwrap_or_default());
    }
    Err(format!("yaml: construct errors: {}", errs.join("; ")).replace('\n', ""))
}

/// `LocalActionsCache`: the metadata of the local actions of one repository, read once. A cache without a
/// repository (`newNullLocalActionsCache`) finds nothing.
#[derive(Default)]
pub struct LocalActionsCache {
    /// The root directory of the repository, `None` for the null cache.
    root: Option<String>,
    /// The entries and their errors, under one lock (`mu`).
    entries: Mutex<Entries>,
    /// What the untrusted rules read once from the workflows of the repository (`siblings`).
    sib: Mutex<Option<Arc<dyn StdAny + Send + Sync>>>,
    dbg: Option<DebugLog>,
}

/// The entries of a [`LocalActionsCache`]. An invalid entry and its error are written together, so that a search
/// never sees the entry without the error and takes a broken action for a missing one.
#[derive(Default)]
struct Entries {
    /// The metadata by the canonical `./path` form of `uses:`; `None` when the action was not found or is invalid.
    cache: HashMap<String, Option<Arc<ActionMetadata>>>,
    /// The errors of the entries which are `None` because the metadata is invalid.
    errs: HashMap<String, String>,
}

impl LocalActionsCache {
    /// `NewLocalActionsCache`: the cache of the repository at the root directory.
    pub fn new(root: &str, dbg: Option<DebugLog>) -> LocalActionsCache {
        LocalActionsCache { root: Some(root.to_string()), dbg, ..Default::default() }
    }

    /// `newNullLocalActionsCache`: a cache which never finds an action, for a file outside of a repository.
    pub fn null(dbg: Option<DebugLog>) -> LocalActionsCache {
        LocalActionsCache { dbg, ..Default::default() }
    }

    /// The root directory of the repository (`proj.RootDir()`), `None` for the null cache.
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// `siblings`: the value which one run reads once from the workflows of the repository, for all the files linted
    /// with this cache. It is created empty at the first call; every call must ask for the same type.
    pub fn siblings<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let mut s = self.sib.lock().unwrap();
        if let Some(v) = s.as_ref()
            && let Ok(t) = v.clone().downcast::<T>()
        {
            return t;
        }
        let t = Arc::new(T::default());
        *s = Some(t.clone());
        t
    }

    fn debug(&self, msg: &str) {
        if let Some(d) = &self.dbg {
            d(&format!("[LocalActionsCache] {msg}\n"));
        }
    }

    /// `Lookup`: like [`LocalActionsCache::find_metadata`], but it returns the error every time the metadata is
    /// invalid instead of only at the first search. The rules use it so that every use of a broken action reports
    /// the same finding; the linter keeps the first one in the order of the files. `Ok(None)` when the action is
    /// not found.
    pub fn lookup(&self, spec: &str) -> Result<Option<Arc<ActionMetadata>>, String> {
        let (m, _) = self.find_metadata(spec)?;
        if m.is_some() {
            return Ok(m);
        }
        let Some(key) = canon_local_uses_spec(spec) else { return Ok(None) };
        match self.entries.lock().unwrap().errs.get(&key) {
            Some(e) => Err(e.clone()),
            None => Ok(None),
        }
    }

    /// `FindMetadata`: the metadata of the local action of the spec (`./path` or `$/path`), and whether it came from
    /// the cache. The metadata is `None` when the action is not found, which is not an error: the action may be
    /// put there by an earlier step (a submodule, a private repository). An invalid action is an error at the first
    /// search only, and `None` afterwards, so that the same error is not reported from several places.
    pub fn find_metadata(&self, spec: &str) -> Result<(Option<Arc<ActionMetadata>>, bool), String> {
        let Some(root) = &self.root else { return Ok((None, false)) };
        // Keyed by the canonical form so that both spellings share one entry, while `spec` stays as written for the log
        let Some(key) = canon_local_uses_spec(spec) else { return Ok((None, false)) };

        let hit = self.entries.lock().unwrap().cache.get(&key).cloned();
        if let Some(m) = hit {
            if self.dbg.is_some() {
                let shown = m.as_ref().map_or_else(|| "<nil>".to_string(), |m| format!("&{m:?}"));
                self.debug(&format!("Cache hit for {spec}: {shown}"));
            }
            return Ok((m, true));
        }

        let dir = gopath::join(&[root, &key]);
        let Some((b, file)) = read_local_action_metadata_file(&dir) else {
            self.debug(&format!("No action metadata found in {dir}"));
            // Remember that the action was not found. It is not reported (#25, #40): a local action is often cloned
            // at run time (a Git submodule, a private repository)
            self.entries.lock().unwrap().cache.insert(key, None);
            return Ok((None, false));
        };

        let mut meta = match decode_action_metadata(&b, false) {
            Ok(m) => m,
            Err(e) => {
                let e = format!(
                    "could not parse action metadata in {}: {e}",
                    go_quote(key.strip_suffix('/').unwrap_or(&key))
                );
                // Remember that the action is invalid, and why (`writeInvalid`)
                let mut entries = self.entries.lock().unwrap();
                entries.cache.insert(key.clone(), None);
                entries.errs.insert(key, e.clone());
                return Err(e);
            }
        };
        meta.file = file.to_string();
        meta.dir = dir;

        self.debug(&format!("New metadata parsed from action {}: &{meta:?}", meta.dir));
        let meta = Arc::new(meta);
        self.entries.lock().unwrap().cache.insert(key, Some(meta.clone()));
        Ok((Some(meta), false))
    }
}

/// `readLocalActionMetadataFile`: the content of action.yaml or action.yml in the directory, and its name.
fn read_local_action_metadata_file(dir: &str) -> Option<(Vec<u8>, &'static str)> {
    ["action.yaml", "action.yml"].into_iter().find_map(|f| std::fs::read(gopath::join(&[dir, f])).ok().map(|b| (b, f)))
}

/// `LocalActionsCacheFactory`: one cache per repository, by its root directory.
#[derive(Default)]
pub struct LocalActionsCacheFactory {
    caches: HashMap<String, Arc<LocalActionsCache>>,
    dbg: Option<DebugLog>,
}

impl LocalActionsCacheFactory {
    pub fn new(dbg: Option<DebugLog>) -> LocalActionsCacheFactory {
        LocalActionsCacheFactory { caches: HashMap::new(), dbg }
    }

    /// `GetCache`: the cache of the repository at the root, or a null cache without one.
    pub fn get_cache(&mut self, root: Option<&str>) -> Arc<LocalActionsCache> {
        let Some(root) = root else { return Arc::new(LocalActionsCache::null(self.dbg.clone())) };
        self.caches
            .entry(root.to_string())
            .or_insert_with(|| Arc::new(LocalActionsCache::new(root, self.dbg.clone())))
            .clone()
    }
}

#[cfg(test)]
mod tests;
