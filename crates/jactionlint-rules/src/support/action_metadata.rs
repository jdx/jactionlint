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
use jactionlint_config::construct::{Any, Ctor};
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
fn expected_mapping(what: &str, n: &Node) -> String {
    format!(
        "yaml: {what} must be mapping node but {} node was found at line {}, column {}",
        n.kind.name(),
        n.line,
        n.column
    )
}

/// The fields of a mapping decoded into a Go struct or a map with string keys (`mappingStruct` and `mapping` of
/// yaml.v4), in the order they are set: the keys of the mapping, then the keys of a merge (`<<`) which the mapping does
/// not set.
struct Fields<'a> {
    fields: Vec<(String, &'a Node)>,
    /// The error of a merge whose value is not a mapping (`failWantMap`). yaml.v4 meets it after it has decoded the
    /// values of the fields before it, and it stops the decoding: [`Fields::finish`] records it once the caller has
    /// decoded them, so that an earlier error which stops the decoding is the one returned.
    merge_error: Option<String>,
}

impl<'a> Fields<'a> {
    /// The fields, to be decoded in this order before [`Fields::finish`] is called.
    fn iter(&self) -> impl Iterator<Item = (&str, &'a Node)> + '_ {
        self.fields.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// Records the error of the merge, which stops the decoding, after the values of the fields were decoded.
    fn finish(self, c: &mut Ctor) {
        if let Some(e) = self.merge_error {
            c.failed.get_or_insert(e);
        }
    }
}

/// The [`Fields`] of a mapping. `None` for a null node or an error.
fn struct_fields<'a>(c: &mut Ctor, n: &'a Node, go_type: &str) -> Option<Fields<'a>> {
    let pairs = c.mapping(n, go_type)?;
    let mut f = Fields { fields: Vec::new(), merge_error: None };
    let mut merge = None;
    for (k, v) in &pairs {
        if k.kind == Kind::Scalar && k.tag == "!!merge" {
            merge = Some(*v);
            continue;
        }
        if let Some(name) = c.key(k) {
            f.fields.push((name, v));
        }
    }
    let Some(m) = merge else { return Some(f) };
    // The mappings of a sequence are merged one after the other, up to the first which is not a mapping
    let items: Vec<&Node> = match m.kind {
        Kind::Mapping => vec![m],
        Kind::Sequence => m.content.iter().map(|x| &**x).collect(),
        _ => {
            f.merge_error = Some(merge_error(m));
            return Some(f);
        }
    };
    for mm in items {
        if mm.kind != Kind::Mapping {
            f.merge_error = Some(merge_error(mm));
            break;
        }
        if let Some(more) = struct_fields(c, mm, go_type) {
            for (k, v) in more.fields {
                if !f.fields.iter().any(|(e, _)| *e == k) {
                    f.fields.push((k, v));
                }
            }
            if more.merge_error.is_some() {
                f.merge_error = more.merge_error;
                break;
            }
        }
    }
    Some(f)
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
    let items = c.sequence(n, "[]interface {}")?;
    Some(items.iter().map(|i| c.any(i)).collect())
}

/// Decodes into a `map[string]any`. Like yaml.v4, the keys of a merge (`<<`) which the mapping does not set are added
/// to the map, and a merge whose value is not a mapping (or a sequence of mappings) is an error.
fn any_map(c: &mut Ctor, n: &Node) -> Option<Vec<(String, Any)>> {
    let fields = struct_fields(c, n, "map[string]interface {}")?;
    let m = fields.iter().map(|(k, v)| (k.to_string(), c.any(v))).collect();
    fields.finish(c);
    Some(m)
}

/// `ActionMetadataInputs.UnmarshalYAML`. An error is added to the constructor; the inputs are returned with the
/// error about an unexpected key, which does not stop the decoding.
fn decode_inputs(c: &mut Ctor, n: &Node) -> Option<IndexMap<String, ActionMetadataInput>> {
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
        let mut d = Ctor::default();
        let (mut required, mut has_default, mut deprecation) = (false, false, String::new());
        if let Some(fields) = struct_fields(&mut d, v, "jactionlint.actionInputMetadata") {
            for (name, f) in fields.iter() {
                match name {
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
                    "deprecationMessage" => deprecation = string_field(&mut d, f),
                    _ => {}
                }
            }
            fields.finish(&mut d);
        }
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

        // The value of `deprecationMessage: ` is null, so whether the key exists is told from the keys
        let mut dep = false;
        if v.kind == Kind::Mapping {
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
    let Some(fields) = struct_fields(c, n, "jactionlint.ActionMetadataRuns") else { return };
    for (name, v) in fields.iter() {
        match name {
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
        }
    }
    fields.finish(c);
}

fn decode_branding(c: &mut Ctor, n: &Node, b: &mut ActionMetadataBranding) {
    let Some(fields) = struct_fields(c, n, "jactionlint.ActionMetadataBranding") else { return };
    for (name, v) in fields.iter() {
        match name {
            "icon" => b.icon = string_field(c, v),
            "color" => b.color = string_field(c, v),
            _ => {}
        }
    }
    fields.finish(c);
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
    let mut c = Ctor::default();
    if let Some(root) = doc.root.content.first()
        && let Some(fields) = struct_fields(&mut c, root, "jactionlint.ActionMetadata")
    {
        for (name, v) in fields.iter() {
            match name {
                "name" => meta.name = string_field(&mut c, v),
                "description" => meta.description = string_field(&mut c, v),
                "inputs" => meta.inputs = decode_inputs(&mut c, v),
                "outputs" => meta.outputs = decode_outputs(&mut c, v),
                "runs" => decode_runs(&mut c, v, &mut meta.runs),
                "branding" => decode_branding(&mut c, v, &mut meta.branding),
                _ => {}
            }
        }
        fields.finish(&mut c);
    }
    // A merge (`<<`) that is not a mapping stops the decode, and yaml.v4 returns that error alone: the first one met
    // in the order of yaml.v4, which decodes the values of a mapping before it merges the mappings of its `<<`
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
