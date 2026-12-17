//! `cargo xtask event-payloads [[OCTOKIT OPENAPI] DSTFILE]`, the port of scripts/generate-event-payloads: writes
//! `payload_data.rs` of jactionlint-expr, the shape of the payload of each webhook event (the first levels of
//! `github.event`). The sources are the JSON schemas of the webhook payloads of octokit/webhooks and the webhooks of
//! the OpenAPI description of the REST API of GitHub, both under the MIT licence. A property is known when any of them
//! has it, so that a property which one source lacks does not make a false report.
//!
//! Without the sources it fetches them. OCTOKIT is the directory payload-schemas/api.github.com of a checkout of
//! octokit/webhooks, or a tarball of the repository as codeload.github.com serves it. Without DSTFILE, or with `-`,
//! it writes to stdout.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::util;

const OCTOKIT_URL: &str = "https://codeload.github.com/octokit/webhooks/tar.gz/refs/heads/main";
const OPENAPI_URL: &str = "https://raw.githubusercontent.com/github/rest-api-description/main/descriptions/api.github.com/api.github.com.json";
const SCHEMA_DIR: &str = "payload-schemas/api.github.com";
const UNIVERSE_KEY: &str = "*";

/// The table in the repository.
pub const DEFAULT_OUTPUT: &str = "crates/jactionlint-expr/src/payload_data.rs";

/// The events of the "on:" section of a workflow and the names of their events in the sources. An event which is not
/// here is untyped. workflow_call, workflow_dispatch, repository_dispatch and schedule are not here on purpose: their
/// payload is the one of the caller, or it is arbitrary, or it has no schema.
pub const EVENTS: &[(&str, &str)] = &[
    ("branch_protection_rule", "branch_protection_rule"),
    ("check_run", "check_run"),
    ("check_suite", "check_suite"),
    ("create", "create"),
    ("delete", "delete"),
    ("deployment", "deployment"),
    ("deployment_status", "deployment_status"),
    ("discussion", "discussion"),
    ("discussion_comment", "discussion_comment"),
    ("fork", "fork"),
    ("gollum", "gollum"),
    ("issue_comment", "issue_comment"),
    ("issues", "issues"),
    ("label", "label"),
    ("merge_group", "merge_group"),
    ("milestone", "milestone"),
    ("page_build", "page_build"),
    ("public", "public"),
    ("pull_request", "pull_request"),
    ("pull_request_review", "pull_request_review"),
    ("pull_request_review_comment", "pull_request_review_comment"),
    ("pull_request_target", "pull_request"),
    ("push", "push"),
    ("registry_package", "registry_package"),
    ("release", "release"),
    ("status", "status"),
    ("watch", "watch"),
    ("workflow_run", "workflow_run"),
];

/// Properties of the payload of events which have no webhook: the properties which the universe, the payload of any
/// event, has besides the ones of the webhooks.
const UNIVERSE_EXTRA: &[&str] = &["inputs", "client_payload", "schedule"];

/// Properties of payloads which GitHub sends but the sources lack. The key is the event ("*" for all of them) and the
/// path of the object from the payload, separated by dots; an empty path is the payload itself.
pub const EXTRA_PROPS: &[(&str, &[&str])] = &[
    // The issue of the REST API has these, and the issue of a webhook may have them, too (the documentation of
    // GitHub does not say).
    ("*:issue", &["closed_by", "parent_issue_url"]),
    // The repository of the REST API has it when the token may see it
    ("*:repository", &["security_and_analysis"]),
];

/// The number of levels of objects of a payload which are typed. The payload is level 1, the objects in it
/// (pull_request) are level 2 and the objects in them (pull_request.head) are level 3. An object of a deeper level is
/// untyped, so that an unknown property of it is not reported. Keep it small: the schemas lag behind the payloads
/// GitHub sends, and the deeper an object is, the more likely a property of it is missing.
const MAX_LEVELS: usize = 3;

/// Properties which are untyped wherever they appear: their content is arbitrary or changes with the action
/// ("changes" holds the old values of what was edited).
const LOOSE_NAMES: &[&str] = &["changes", "client_payload", "inputs", "payload"];

/// Properties which hold an account, an app, an installation or a licence. They are known, but what is in them is
/// not: GitHub adds a property to these objects every now and then, in every payload at once, and a workflow which
/// reads a new one would be reported until the sources know it. Nobody mistypes what is in them often enough to make
/// up for it.
const ACCOUNT_NAMES: &[&str] = &[
    "actor",
    "app",
    "assignee",
    "assignees",
    "creator",
    "enterprise",
    "installation",
    "license",
    "merged_by",
    "organization",
    "owner",
    "performed_via_github_app",
    "pusher",
    "requested_reviewer",
    "requested_reviewers",
    "sender",
    "triggering_actor",
    "user",
];

/// What the tests change of the tables above.
pub struct Config<'a> {
    pub events: &'a [(&'a str, &'a str)],
    pub extra_props: &'a [(&'a str, &'a [&'a str])],
}

pub const CONFIG: Config<'static> = Config { events: EVENTS, extra_props: EXTRA_PROPS };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The schema only allows null
    Null,
    /// A scalar or something untyped
    Any,
    /// An object with known properties
    Object,
    Array,
}

/// `node`: the shape of a value.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub props: BTreeMap<String, Rc<Node>>,
    /// The element of an array; `None` for an array of anything
    pub elem: Option<Rc<Node>>,
    /// The name of the schema the node comes from, for naming shared objects
    pub src: String,
}

impl Node {
    fn new(kind: Kind) -> Node {
        Node { kind, props: BTreeMap::new(), elem: None, src: String::new() }
    }
}

fn any_node() -> Rc<Node> {
    Rc::new(Node::new(Kind::Any))
}

/// `merge`: the shape of a value which has the shape of a or of b. A property is known when it is in a or in b.
pub fn merge(a: Option<Rc<Node>>, b: Option<Rc<Node>>) -> Option<Rc<Node>> {
    let (a, b) = match (a, b) {
        (None, b) => return b,
        (a, None) => return a,
        (Some(a), Some(b)) => (a, b),
    };
    if a.kind == Kind::Null {
        return Some(b);
    }
    if b.kind == Kind::Null {
        return Some(a);
    }
    Some(match (a.kind, b.kind) {
        (Kind::Object, Kind::Object) => {
            let mut ret = Node::new(Kind::Object);
            if a.src == b.src {
                ret.src = a.src.clone();
            }
            ret.props = a.props.clone();
            for (k, v) in &b.props {
                let m = merge(ret.props.get(k).cloned(), Some(v.clone())).expect("a node");
                ret.props.insert(k.clone(), m);
            }
            Rc::new(ret)
        }
        (Kind::Array, Kind::Array) => {
            let mut ret = Node::new(Kind::Array);
            if a.elem.is_some() && b.elem.is_some() {
                ret.elem = merge(a.elem.clone(), b.elem.clone());
            }
            Rc::new(ret)
        }
        _ => any_node(),
    })
}

/// A source of schemas: finds the schema a reference points to from the schema named `base`, and its name.
trait Resolver {
    fn resolve(&self, base: &str, reference: &str) -> Result<(Cow<'_, Map<String, Value>>, String), String>;
}

struct Converter<'a> {
    res: &'a dyn Resolver,
    memo: HashMap<(String, usize), Rc<Node>>,
    stack: HashSet<(String, usize)>,
}

impl<'a> Converter<'a> {
    fn new(res: &'a dyn Resolver) -> Self {
        Converter { res, memo: HashMap::new(), stack: HashSet::new() }
    }

    fn convert_ref(&mut self, base: &str, reference: &str, level: usize) -> Result<Rc<Node>, String> {
        let (s, name) = self.res.resolve(base, reference)?;
        self.convert_named(&s, &name, level)
    }

    fn convert_named(&mut self, s: &Map<String, Value>, name: &str, level: usize) -> Result<Rc<Node>, String> {
        let key = (name.to_string(), level);
        if let Some(n) = self.memo.get(&key) {
            return Ok(n.clone());
        }
        if !self.stack.insert(key.clone()) {
            return Err(format!("the schema {name} refers to itself"));
        }
        let n = self.convert(s, name, level);
        self.stack.remove(&key);
        let n = n.map_err(|e| format!("{name}: {e}"))?;
        let mut cp = (*n).clone();
        let stem = name.rsplit('/').next().unwrap_or(name);
        cp.src = stem.strip_suffix(".schema.json").unwrap_or(stem).to_string();
        let cp = Rc::new(cp);
        self.memo.insert(key, cp.clone());
        Ok(cp)
    }

    /// `convert`: the shape of a schema. base is the name of the schema which holds it, level is the level of the
    /// object which the schema describes.
    fn convert(&mut self, s: &Map<String, Value>, base: &str, level: usize) -> Result<Rc<Node>, String> {
        if let Some(Value::String(r)) = s.get("$ref") {
            return self.convert_ref(base, r, level);
        }

        let mut ret: Option<Rc<Node>> = None;
        for k in ["allOf", "oneOf", "anyOf"] {
            let Some(Value::Array(l)) = s.get(k) else { continue };
            let mut m = None;
            for e in l {
                let Value::Object(es) = e else {
                    return Err(format!("{k} has an element which is not an object"));
                };
                let n = self.convert(es, base, level)?;
                m = merge(m, Some(n));
            }
            ret = merge(ret, m);
        }

        let mut types: HashSet<&str> = HashSet::new();
        match s.get("type") {
            Some(Value::String(t)) => {
                types.insert(t);
            }
            Some(Value::Array(l)) => types.extend(l.iter().filter_map(Value::as_str)),
            _ => {}
        }

        let has_props = !matches!(s.get("properties"), None | Some(Value::Null));
        let own = if types.contains("object") || has_props {
            let props = s.get("properties").and_then(Value::as_object);
            // An object which allows other properties (a map, or something arbitrary) has no known properties.
            let open = s.get("additionalProperties").is_some_and(|ap| ap != &Value::Bool(false));
            match props {
                Some(props) if !open && level <= MAX_LEVELS => {
                    let mut own = Node::new(Kind::Object);
                    for (k, v) in props {
                        let Value::Object(vs) = v else {
                            return Err(format!("property {} is not an object", go_quote(k)));
                        };
                        let n =
                            self.convert(vs, base, level + 1).map_err(|e| format!("property {}: {e}", go_quote(k)))?;
                        // Property names of expressions are case insensitive and the checker looks them up in lower
                        // case.
                        let k = go_to_lower(k);
                        let m = merge(own.props.get(&k).cloned(), Some(n)).expect("a node");
                        own.props.insert(k, m);
                    }
                    Some(Rc::new(own))
                }
                _ => Some(any_node()),
            }
        } else if types.contains("array") {
            let mut own = Node::new(Kind::Array);
            if let Some(Value::Object(items)) = s.get("items") {
                let n = self.convert(items, base, level).map_err(|e| format!("items: {e}"))?;
                if n.kind != Kind::Any && n.kind != Kind::Null {
                    own.elem = Some(n);
                }
            }
            Some(Rc::new(own))
        } else if types.len() == 1 && types.contains("null") {
            Some(Rc::new(Node::new(Kind::Null)))
        } else if !types.is_empty() {
            Some(any_node())
        } else {
            None
        };
        Ok(match (ret, own) {
            (None, None) => any_node(),
            (r, o) => merge(r, o).expect("a node"),
        })
    }
}

/// `isAccount`: the object is the account of a user, a bot or an organization, or an app. GitHub names such objects
/// differently in many places (author, dismisser, uploader, ...), and adds properties to all of them at once.
fn is_account(n: &Node) -> bool {
    let has = |k: &str| n.props.contains_key(k);
    has("login") && has("avatar_url") || has("slug") && has("owner") && has("permissions")
}

/// A pruned tree, which `add_extra` changes.
#[derive(Debug)]
pub struct Tree {
    kind: Kind,
    props: BTreeMap<String, Tree>,
    elem: Option<Box<Tree>>,
    src: String,
}

impl Tree {
    fn leaf(kind: Kind) -> Tree {
        Tree { kind, props: BTreeMap::new(), elem: None, src: String::new() }
    }
}

/// `prune`: makes the loose names and the accounts untyped. It returns a new tree.
fn prune(n: &Node) -> Tree {
    match n.kind {
        Kind::Object => {
            if is_account(n) {
                return Tree::leaf(Kind::Any);
            }
            let props = n
                .props
                .iter()
                .map(|(k, v)| {
                    let t = if LOOSE_NAMES.contains(&k.as_str()) || ACCOUNT_NAMES.contains(&k.as_str()) {
                        Tree::leaf(Kind::Any)
                    } else {
                        prune(v)
                    };
                    (k.clone(), t)
                })
                .collect();
            Tree { kind: Kind::Object, props, elem: None, src: n.src.clone() }
        }
        Kind::Array => {
            let elem = n.elem.as_ref().map(|e| prune(e)).filter(|e| e.kind != Kind::Any).map(Box::new);
            Tree { kind: Kind::Array, props: BTreeMap::new(), elem, src: String::new() }
        }
        k => Tree::leaf(k),
    }
}

/// `addExtra`: adds the properties of the extra table to the objects of the tree of an event.
fn add_extra(n: &mut Tree, event: &str, obj_path: &str, extra: &[(&str, &[&str])]) {
    match n.kind {
        Kind::Array => {
            if let Some(e) = n.elem.as_mut() {
                add_extra(e, event, obj_path, extra);
            }
        }
        Kind::Object => {
            for key in [format!("{event}:{obj_path}"), format!("*:{obj_path}")] {
                for (k, ps) in extra {
                    if *k == key {
                        for p in *ps {
                            n.props.entry(p.to_string()).or_insert_with(|| Tree::leaf(Kind::Any));
                        }
                    }
                }
            }
            for (k, v) in n.props.iter_mut() {
                let sub = if obj_path.is_empty() { k.clone() } else { format!("{obj_path}.{k}") };
                add_extra(v, event, &sub, extra);
            }
        }
        _ => {}
    }
}

/// The schemas of octokit/webhooks by their path in payload-schemas/api.github.com. The schema of an event is a file
/// in the directory of the event, and it refers to schemas in common/.
pub type OctokitFiles = BTreeMap<String, Vec<u8>>;

fn parse_object(b: &[u8]) -> Result<Map<String, Value>, String> {
    match serde_json::from_slice::<Value>(b).map_err(|e| e.to_string())? {
        Value::Object(m) => Ok(m),
        _ => Err("not a JSON object".into()),
    }
}

struct Octokit<'a>(&'a OctokitFiles);

impl Resolver for Octokit<'_> {
    fn resolve(&self, base: &str, reference: &str) -> Result<(Cow<'_, Map<String, Value>>, String), String> {
        let p = if reference.starts_with("common/") {
            reference.to_string()
        } else {
            // `path.Join(path.Dir(base), ref)`: the keys of the schemas are `/`-separated on every platform.
            gopath::slash_clean(&format!("{}/{reference}", gopath::slash_dir(base)))
        };
        let b = self.0.get(&p).ok_or_else(|| format!("the schema {p} does not exist"))?;
        let s = parse_object(b).map_err(|e| format!("could not parse {p}: {e}"))?;
        Ok((Cow::Owned(s), p))
    }
}

impl Octokit<'_> {
    /// The names of the directories of the events.
    fn events(&self) -> Vec<String> {
        let mut seen: Vec<String> = self
            .0
            .keys()
            .filter_map(|p| p.split_once('/').map(|(d, _)| d))
            .filter(|d| *d != "common")
            .map(String::from)
            .collect();
        seen.sort();
        seen.dedup();
        seen
    }

    /// The shape of the payload of an event: the union of the payloads of all its actions.
    fn payload(&self, c: &mut Converter, event: &str) -> Result<Rc<Node>, String> {
        let names: Vec<&String> = self
            .0
            .keys()
            .filter(|p| p.split_once('/').is_some_and(|(d, _)| d == event) && p.ends_with(".schema.json"))
            .collect();
        if names.is_empty() {
            return Err(format!("no schema was found for the event {event}"));
        }
        let mut ret = None;
        for p in names {
            let (s, name) = self.resolve("", p)?;
            let n = c.convert_named(&s, &name, 1)?;
            if n.kind != Kind::Object {
                return Err(format!("the schema {p} is not an object"));
            }
            ret = merge(ret, Some(n));
        }
        Ok(ret.expect("a payload"))
    }
}

/// The OpenAPI description of the REST API of GitHub, which has the webhooks as x-webhooks.
struct OpenApi<'a>(&'a Map<String, Value>);

impl Resolver for OpenApi<'_> {
    fn resolve(&self, _base: &str, reference: &str) -> Result<(Cow<'_, Map<String, Value>>, String), String> {
        let rest = reference
            .strip_prefix("#/")
            .ok_or_else(|| format!("the reference {} is not local", go_quote(reference)))?;
        let missing = || format!("the reference {} does not exist", go_quote(reference));
        let mut cur: Option<&Map<String, Value>> = Some(self.0);
        let mut val: Option<&Value> = None;
        for part in rest.split('/') {
            let m = cur.ok_or_else(missing)?;
            val = m.get(part);
            cur = val.and_then(Value::as_object);
        }
        let s = val.and_then(Value::as_object).ok_or_else(missing)?;
        Ok((Cow::Borrowed(s), reference.to_string()))
    }
}

impl OpenApi<'_> {
    /// The schemas of the payloads of the webhooks by the name of the event.
    fn webhooks(&self) -> Result<BTreeMap<String, Vec<Map<String, Value>>>, String> {
        let hooks = self.0.get("x-webhooks").and_then(Value::as_object).ok_or("the description has no x-webhooks")?;
        let mut ret: BTreeMap<String, Vec<Map<String, Value>>> = BTreeMap::new();
        let mut names: Vec<&String> = hooks.keys().collect();
        names.sort();
        for n in names {
            let get = |v: Option<&Value>, k: &str| v.and_then(|v| v.get(k)).cloned();
            let post = get(hooks.get(n), "post");
            let event = get(get(post.as_ref(), "x-github").as_ref(), "subcategory");
            let body = get(post.as_ref(), "requestBody");
            let schema = get(get(get(body.as_ref(), "content").as_ref(), "application/json").as_ref(), "schema");
            match (event.as_ref().and_then(Value::as_str), schema) {
                (Some(e), Some(Value::Object(s))) if !e.is_empty() => ret.entry(e.to_string()).or_default().push(s),
                _ => return Err(format!("the webhook {n} has no event or no schema")),
            }
        }
        Ok(ret)
    }
}

/// The sources of the shapes.
pub struct Inputs {
    pub octokit: OctokitFiles,
    pub api: Map<String, Value>,
    /// Where the sources come from, for the header of the output
    pub octokit_commit: String,
    /// The version and the start of the SHA-256 of the description, which has no commit
    pub api_version: String,
}

impl Inputs {
    /// `payloads`: the shape of the payload of every event of the table and of the universe, which is the payload of
    /// any event: the union of the ones of all the webhooks.
    fn payloads(&self, cfg: &Config) -> Result<BTreeMap<String, Rc<Node>>, String> {
        let octokit = Octokit(&self.octokit);
        let api = OpenApi(&self.api);
        let mut oc = Converter::new(&octokit);
        let mut ac = Converter::new(&api);
        let hooks = api.webhooks()?;
        let octokit_events: HashSet<String> = octokit.events().into_iter().collect();

        // The union of the payloads of an event in both of the sources
        let mut source = |event: &str| -> Result<Rc<Node>, String> {
            let mut ret = None;
            if octokit_events.contains(event) {
                ret = merge(ret, Some(octokit.payload(&mut oc, event)?));
            }
            for (i, s) in hooks.get(event).into_iter().flatten().enumerate() {
                let n = ac
                    .convert(s, &format!("#/x-webhooks/{event}/{i}"), 1)
                    .map_err(|e| format!("webhook {event}: {e}"))?;
                ret = merge(ret, Some(n));
            }
            ret.ok_or_else(|| format!("no source has the event {event}"))
        };

        let mut ret = BTreeMap::new();
        for (name, src) in cfg.events {
            ret.insert(name.to_string(), source(src)?);
        }

        // The universe has the properties of the payload of every event of the sources, also the ones which have no
        // entry in the table
        let mut all: Vec<String> = octokit_events.iter().cloned().chain(hooks.keys().cloned()).collect();
        all.sort();
        all.dedup();
        let mut universe = None;
        for e in &all {
            universe = merge(universe, Some(source(e)?));
        }
        let universe = universe.filter(|u| u.kind == Kind::Object).ok_or("the universe of payloads is empty")?;
        let mut universe = (*universe).clone();
        for p in UNIVERSE_EXTRA {
            universe.props.entry(p.to_string()).or_insert_with(any_node);
        }
        ret.insert(UNIVERSE_KEY.to_string(), Rc::new(universe));
        Ok(ret)
    }
}

/// `shape`: a node whose objects are shared when equal: equal objects are the same shape.
struct Shape {
    kind: Kind,
    /// The sorted names of the properties of an object
    names: Vec<String>,
    /// Their shapes, or the element of an array
    subs: Vec<usize>,
    /// The canonical text, which identifies the shape
    key: String,
    src: String,
    /// How many objects use it
    refs: usize,
    name: String,
}

#[derive(Default)]
struct Interner {
    shapes: Vec<Shape>,
    by_key: HashMap<String, usize>,
}

impl Interner {
    fn add(&mut self, s: Shape) -> usize {
        self.shapes.push(s);
        self.shapes.len() - 1
    }

    /// `intern`: the shape of a node. hint names the object when its schema does not: it is the name of the property
    /// which holds the object.
    fn intern(&mut self, n: &Tree, hint: &str) -> usize {
        match n.kind {
            Kind::Object => {
                let names: Vec<String> = n.props.keys().cloned().collect();
                let src = if n.src.is_empty() { hint.to_string() } else { n.src.clone() };
                let mut subs = vec![];
                let mut key = String::from("{");
                for (i, k) in names.iter().enumerate() {
                    let sub = self.intern(&n.props[k], k);
                    subs.push(sub);
                    if i > 0 {
                        key.push(',');
                    }
                    key.push_str(&go_quote(k));
                    if self.shapes[sub].kind != Kind::Any {
                        key.push(':');
                        key.push_str(&self.shapes[sub].key);
                    }
                }
                key.push('}');
                if let Some(&old) = self.by_key.get(&key) {
                    if self.shapes[old].src.is_empty() {
                        self.shapes[old].src = src;
                    }
                    return old;
                }
                let id = self.add(Shape {
                    kind: Kind::Object,
                    names,
                    subs,
                    key: key.clone(),
                    src,
                    refs: 0,
                    name: String::new(),
                });
                self.by_key.insert(key, id);
                id
            }
            Kind::Array => {
                let (subs, key) = match &n.elem {
                    Some(e) => {
                        let sub = self.intern(e, hint);
                        (vec![sub], format!("[{}]", self.shapes[sub].key))
                    }
                    None => (vec![], "[]".to_string()),
                };
                self.add(Shape {
                    kind: Kind::Array,
                    names: vec![],
                    subs,
                    key,
                    src: String::new(),
                    refs: 0,
                    name: String::new(),
                })
            }
            _ => self.add(Shape {
                kind: Kind::Any,
                names: vec![],
                subs: vec![],
                key: "*".into(),
                src: String::new(),
                refs: 0,
                name: String::new(),
            }),
        }
    }

    /// `countRefs`: counts the parents of every object shape once per distinct parent.
    fn count_refs(&mut self, s: usize, seen: &mut HashSet<usize>) {
        if self.shapes[s].kind == Kind::Object {
            self.shapes[s].refs += 1;
            if !seen.insert(s) {
                return;
            }
        }
        for sub in self.shapes[s].subs.clone() {
            self.count_refs(sub, seen);
        }
    }

    /// `nameShared`: names the objects which are used more than once and long enough to be worth a name. The name is
    /// the name of the schema of the object, and a number when several objects have the same name.
    fn name_shared(&mut self) -> Vec<usize> {
        let mut shared: Vec<usize> = self
            .by_key
            .values()
            .copied()
            .filter(|&s| self.shapes[s].refs > 1 && self.shapes[s].key.len() > 60)
            .collect();
        shared.sort_by(|a, b| self.shapes[*a].key.cmp(&self.shapes[*b].key));
        let mut used = HashSet::new();
        for &s in &shared {
            let mut base = self.shapes[s].src.replace(['-', '.'], "_");
            if base.is_empty() {
                let h = Sha256::digest(self.shapes[s].key.as_bytes());
                base = format!("x{:02x}{:02x}{:02x}", h[0], h[1], h[2]);
            }
            let mut name = base.clone();
            let mut i = 2;
            while used.contains(&name) {
                name = format!("{base}{i}");
                i += 1;
            }
            used.insert(name.clone());
            self.shapes[s].name = name;
        }
        shared.sort_by(|a, b| self.shapes[*a].name.cmp(&self.shapes[*b].name));
        shared
    }

    /// `emit`: the text of a shape. Shared objects are written as references.
    fn emit(&self, b: &mut String, s: usize, top: bool) -> Result<(), String> {
        let sh = &self.shapes[s];
        match sh.kind {
            Kind::Object => {
                if !top && !sh.name.is_empty() {
                    b.push('@');
                    b.push_str(&sh.name);
                    return Ok(());
                }
                b.push('{');
                for (i, k) in sh.names.iter().enumerate() {
                    check_name(k)?;
                    if i > 0 {
                        b.push(',');
                    }
                    b.push_str(k);
                    let sub = sh.subs[i];
                    if self.shapes[sub].kind != Kind::Any {
                        b.push(':');
                        self.emit(b, sub, false)?;
                    }
                }
                b.push('}');
            }
            Kind::Array => {
                b.push('[');
                if let Some(&sub) = sh.subs.first() {
                    self.emit(b, sub, false)?;
                }
                b.push(']');
            }
            _ => {}
        }
        Ok(())
    }
}

const RESERVED: &str = "{}[],:@=\"` \t\n";

/// `checkName`: the name can be written in the text of a shape, and in a Rust string literal without escapes.
fn check_name(k: &str) -> Result<(), String> {
    if k.is_empty() || k.contains(|c| RESERVED.contains(c) || c == '\\') {
        return Err(format!("the property name {} cannot be written in the output", go_quote(k)));
    }
    Ok(())
}

const LINE_WIDTH: usize = 110;

/// `wrap`: breaks a text after commas so that no line gets much longer than LINE_WIDTH. The text has no spaces, and
/// the parser of the output ignores white space.
pub fn wrap(s: &str, indent: &str) -> String {
    let mut b = String::with_capacity(s.len() + s.len() / LINE_WIDTH * (indent.len() + 1));
    let mut col = 0;
    for &c in s.as_bytes() {
        b.push(c as char);
        col += 1;
        if c == b',' && col >= LINE_WIDTH {
            b.push('\n');
            b.push_str(indent);
            col = 0;
        }
    }
    b
}

/// `generate`: the Rust table (`payload_data.rs`) for the sources.
pub fn generate(input: &Inputs, cfg: &Config) -> Result<String, String> {
    let payloads = input.payloads(cfg)?;
    let names: Vec<&String> = payloads.keys().collect();

    let mut interned = Interner::default();
    let mut roots = BTreeMap::new();
    for e in &names {
        let mut n = prune(&payloads[*e]);
        add_extra(&mut n, e, "", cfg.extra_props);
        roots.insert(e.as_str(), interned.intern(&n, e));
    }

    // Events with the same payload (pull_request and pull_request_target) are written once.
    let mut alias: HashMap<&str, &str> = HashMap::new();
    let mut first: HashMap<usize, &str> = HashMap::new();
    for e in &names {
        let r = roots[e.as_str()];
        if let Some(f) = first.get(&r) {
            alias.insert(e.as_str(), f);
            continue;
        }
        first.insert(r, e.as_str());
        interned.count_refs(r, &mut HashSet::new());
    }
    let shared = interned.name_shared();

    let mut out = String::new();
    out.push_str("//! The shapes of the payloads of the webhook events. Generated by `cargo xtask event-payloads`; do not edit:\n");
    out.push_str("//! run `cargo xtask generate event-payloads`.\n//!\n");
    out.push_str("//! The shapes of the payloads of the webhook events, which are the shapes of github.event. They are derived from\n");
    out.push_str(&format!(
        "//! the JSON schemas of the webhooks of octokit/webhooks (MIT licence) at the commit {} and of\n",
        input.octokit_commit
    ));
    out.push_str(&format!(
        "//! the OpenAPI description of github/rest-api-description (MIT licence), version {},\n",
        input.api_version
    ));
    out.push_str(&format!(
        "//! reduced to the first {MAX_LEVELS} levels of objects: an object of a deeper level is not written, and nothing is known of it.\n"
    ));
    out.push_str("//! A property of an object is known when the payload of any action of the event has it, in any of the sources.\n");
    out.push_str("//!\n");
    out.push_str("//! The text of a shape is an object: {name, name:shape, ...}. A name without a shape is a value which is not\n");
    out.push_str("//! looked into. A shape is an object {...}, an array [shape] (or [] of anything), or @name for an object of\n");
    out.push_str(
        "//! eventPayloadObjects. White space is ignored. The text =name is the payload of the event of that name.\n\n",
    );

    out.push_str("/// The objects which the shapes of the payloads refer to with `@name` (`eventPayloadObjects`).\n");
    out.push_str("#[rustfmt::skip]\npub(super) static EVENT_PAYLOAD_OBJECTS: &[(&str, &str)] = &[\n");
    for s in &shared {
        let mut b = String::new();
        interned.emit(&mut b, *s, true)?;
        out.push_str(&format!("    (\"{}\", \"{}\"),\n", interned.shapes[*s].name, wrap(&b, "\t\t")));
    }
    out.push_str("];\n\n");
    out.push_str("/// The shapes of the payloads of the events (`eventPayloads`). `=name` is the payload of the event of that name,\n");
    out.push_str("/// and `*` is the union of the payloads of all the events.\n");
    out.push_str("#[rustfmt::skip]\npub(super) static EVENT_PAYLOADS: &[(&str, &str)] = &[\n");
    for e in &names {
        if let Some(f) = alias.get(e.as_str()) {
            out.push_str(&format!("    (\"{e}\", \"={f}\"),\n"));
            continue;
        }
        let mut b = String::new();
        interned.emit(&mut b, roots[e.as_str()], true)?;
        out.push_str(&format!("    (\"{e}\", \"{}\"),\n", wrap(&b, "\t\t")));
    }
    out.push_str("];\n");
    Ok(out)
}

/// `readTarball`: the schemas of a tarball of octokit/webhooks, and the commit of the tarball.
pub fn read_tarball(tgz: &[u8]) -> Result<(OctokitFiles, String), String> {
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
    let mut fs = OctokitFiles::new();
    let mut commit = String::new();
    for entry in ar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let ty = entry.header().entry_type();
        // The tarball of GitHub has the commit in the comment of its global header
        if ty == tar::EntryType::XGlobalHeader {
            if let Some(exts) = entry.pax_extensions().map_err(|e| e.to_string())? {
                for ext in exts {
                    let ext = ext.map_err(|e| e.to_string())?;
                    if ext.key() == Ok("comment")
                        && let Ok(v) = ext.value()
                        && !v.is_empty()
                    {
                        commit = v.to_string();
                    }
                }
            }
            continue;
        }
        if !ty.is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        let Some((top, rest)) = path.split_once('/') else { continue };
        if commit.is_empty() {
            commit = top.strip_prefix("webhooks-").unwrap_or(top).to_string();
        }
        let Some(rel) = rest.strip_prefix(&format!("{SCHEMA_DIR}/")) else { continue };
        if !rel.ends_with(".json") {
            continue;
        }
        let rel = rel.to_string();
        let mut b = vec![];
        entry.read_to_end(&mut b).map_err(|e| e.to_string())?;
        fs.insert(rel, b);
    }
    if fs.is_empty() {
        return Err("the tarball has no payload schemas".into());
    }
    Ok((fs, commit))
}

/// `readDir`: the schemas of a local directory, which is payload-schemas/api.github.com of octokit/webhooks.
pub fn read_dir(dir: &Path) -> Result<OctokitFiles, String> {
    fn walk(root: &Path, d: &Path, fs: &mut OctokitFiles) -> std::io::Result<()> {
        for e in std::fs::read_dir(d)? {
            let p = e?.path();
            if p.is_dir() {
                walk(root, &p, fs)?;
            } else if p.extension().is_some_and(|x| x == "json") {
                let rel = p.strip_prefix(root).unwrap_or(&p);
                let rel: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                fs.insert(rel.join("/"), std::fs::read(&p)?);
            }
        }
        Ok(())
    }
    let mut fs = OctokitFiles::new();
    walk(dir, dir, &mut fs).map_err(|e| format!("could not read {}: {e}", dir.display()))?;
    if fs.is_empty() {
        return Err(format!("{} has no JSON schemas", dir.display()));
    }
    Ok(fs)
}

/// `parseOpenAPI`: the description, and its version with the start of its SHA-256.
pub fn parse_openapi(b: &[u8]) -> Result<(Map<String, Value>, String), String> {
    let d = parse_object(b).map_err(|e| format!("could not parse the OpenAPI description: {e}"))?;
    let version = d.get("info").and_then(|i| i.get("version")).and_then(Value::as_str).unwrap_or("").to_string();
    let sum = Sha256::digest(b);
    let hex: String = sum[..6].iter().map(|b| format!("{b:02x}")).collect();
    Ok((d, format!("{version} (SHA-256 {hex})")))
}

/// The sources: from the arguments, or fetched.
fn inputs(args: &[String]) -> Result<Inputs, String> {
    let (octokit, octokit_commit, api_text) = if args.len() == 3 {
        let src = Path::new(&args[0]);
        let (fs, commit) = if src.is_dir() {
            (read_dir(src)?, "(local)".to_string())
        } else {
            read_tarball(&std::fs::read(src).map_err(|e| format!("could not read {}: {e}", src.display()))?)?
        };
        let api = std::fs::read(&args[1]).map_err(|e| format!("could not read {}: {e}", args[1]))?;
        (fs, commit, api)
    } else {
        let (fs, commit) = read_tarball(&util::fetch(OCTOKIT_URL)?)?;
        (fs, commit, util::fetch(OPENAPI_URL)?)
    };
    let (api, api_version) = parse_openapi(&api_text)?;
    Ok(Inputs { octokit, api, octokit_commit, api_version })
}

/// `run`: the command line of the tool.
pub fn run(args: &[String], stdout: &mut dyn Write) -> Result<(), String> {
    if !matches!(args.len(), 0 | 1 | 3) {
        return Err(
            "usage: cargo xtask event-payloads [[octokit-schema-dir|octokit.tar.gz openapi.json] dstfile]".into()
        );
    }
    // Everything which can fail because of the input happens before the destination is touched, so that a failed
    // refresh never empties the existing output.
    let out = generate(&inputs(args)?, &CONFIG)?;
    match args.last() {
        Some(d) if d != "-" => util::write_file(Path::new(d), out.as_bytes()),
        _ => stdout.write_all(out.as_bytes()).map_err(|e| format!("could not write output: {e}")),
    }
}

pub fn main(args: &[String]) -> crate::Result {
    Ok(run(args, &mut std::io::stdout())?)
}

/// Writes the table to its file in the repository, as `go generate` did in v2.
pub fn generate_default() -> crate::Result {
    let out = generate(&inputs(&[])?, &CONFIG)?;
    Ok(util::write_file(&util::repo_root().join(DEFAULT_OUTPUT), out.as_bytes())?)
}

#[cfg(test)]
#[path = "event_payloads_tests.rs"]
mod tests;
