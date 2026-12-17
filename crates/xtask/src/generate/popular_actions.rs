//! `cargo xtask popular-actions [FLAGS] [FILE]`, the port of scripts/generate-popular-actions: writes
//! `popular_actions_data.rs` of jactionlint-data, the inputs, outputs and runtimes of popular actions, from the
//! registry scripts/generate-popular-actions/popular_actions.json and the action.yml files of the actions on GitHub.
//! With `-d` it detects new major releases of the registered actions instead, and with `-w` it registers them.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use jactionlint_config::construct::Any;
use jactionlint_core::gofmt::go_quote;
use jactionlint_rules::support::action_metadata::{ActionMetadata, decode_action_metadata};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::util;

/// The registry, relative to the root of the repository.
pub const REGISTRY: &str = "scripts/generate-popular-actions/popular_actions.json";

/// The table in the repository.
pub const DEFAULT_OUTPUT: &str = "crates/jactionlint-data/src/popular_actions_data.rs";

const RAW_BASE: &str = "https://raw.githubusercontent.com";

/// Known outdated actions which cannot be detected from `runs` in action.yml.
const OUTDATED_ACTIONS: &[&str] =
    &["actions/labeler@v1", "actions/checkout@v1", "actions/upload-artifact@v1", "actions/download-artifact@v1"];

/// A Node.js runtime older than this is outdated.
const MIN_NODE_RUNNER_VERSION: u32 = 20;

/// An entry of the registry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Registry {
    pub slug: String,
    pub path: String,
    pub tags: Vec<String>,
    pub next: String,
    pub file_ext: String,
    /// Not to check inputs: some actions allow inputs which are not defined in action.yml. jactionlint can no longer
    /// check their inputs, but it can still check their outputs. (#16)
    pub skip_inputs: bool,
    /// To allow any outputs: some actions set outputs "dynamically", which may or may not exist and are not listed
    /// in action.yml. jactionlint falls back to allowing any outputs. (#18)
    pub skip_outputs: bool,
}

impl Registry {
    fn raw_url(&self, base: &str, tag: &str) -> String {
        let ext = if self.file_ext.is_empty() { "yml" } else { &self.file_ext };
        format!("{base}/{}/{tag}{}/action.{ext}", self.slug, self.path)
    }

    fn github_url(&self, tag: &str) -> String {
        format!("https://github.com/{}/tree/{tag}{}", self.slug, self.path)
    }

    fn spec(&self, tag: &str) -> String {
        format!("{}{}@{tag}", self.slug, self.path)
    }
}

/// `ActionMetadataInput` as the JSONL of v2 writes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    pub name: String,
    pub required: bool,
    pub deprecated: bool,
    #[serde(rename = "deprecation-message")]
    pub deprecation_message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    pub name: String,
}

/// `ActionMetadataRuns` as the JSONL of v2 writes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Runs {
    pub using: String,
    pub main: String,
    pub pre: String,
    #[serde(rename = "pre-if")]
    pub pre_if: String,
    pub post: String,
    #[serde(rename = "post-if")]
    pub post_if: String,
    pub steps: Value,
    pub image: String,
    #[serde(rename = "pre-entrypoint")]
    pub pre_entrypoint: String,
    pub entrypoint: String,
    #[serde(rename = "post-entrypoint")]
    pub post_entrypoint: String,
    pub args: Value,
    pub env: Value,
}

/// What the generator keeps of an action.yml, in the shape of the JSON of `ActionMetadata` of v2.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub name: String,
    pub inputs: Option<BTreeMap<String, Input>>,
    pub outputs: Option<BTreeMap<String, Output>>,
    pub skip_inputs: bool,
    pub skip_outputs: bool,
    pub runs: Runs,
}

/// A line of the JSONL format (`actionOutput`).
#[derive(Debug, Serialize, Deserialize)]
struct ActionOutput {
    spec: String,
    metadata: Meta,
    #[serde(default)]
    outdated: bool,
}

fn any_to_json(a: &Any) -> Value {
    match a {
        Any::Null => Value::Null,
        Any::Bool(b) => Value::Bool(*b),
        Any::Int(i) => Value::from(*i),
        Any::Uint(u) => Value::from(*u),
        Any::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null),
        Any::Str(s) | Any::Timestamp(s) => Value::String(s.clone()),
        Any::Seq(v) => Value::Array(v.iter().map(any_to_json).collect()),
        Any::StrMap(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), any_to_json(v))).collect()),
        // encoding/json cannot write a map[any]any; its keys are written as text here
        Any::NonStrMap(m) => Value::Object(m.iter().map(|(k, v)| (format!("{k:?}"), any_to_json(v))).collect()),
    }
}

impl From<&ActionMetadata> for Meta {
    fn from(m: &ActionMetadata) -> Meta {
        let r = &m.runs;
        Meta {
            name: m.name.clone(),
            inputs: m.inputs.as_ref().map(|is| {
                is.iter()
                    .map(|(id, i)| {
                        let i = Input {
                            name: i.name.clone(),
                            required: i.required,
                            deprecated: i.deprecated,
                            deprecation_message: i.deprecation_message.clone(),
                        };
                        (id.clone(), i)
                    })
                    .collect()
            }),
            outputs: m
                .outputs
                .as_ref()
                .map(|os| os.iter().map(|(id, o)| (id.clone(), Output { name: o.name.clone() })).collect()),
            skip_inputs: m.skip_inputs,
            skip_outputs: m.skip_outputs,
            runs: Runs {
                using: r.using.clone(),
                main: r.main.clone(),
                pre: r.pre.clone(),
                pre_if: r.pre_if.clone(),
                post: r.post.clone(),
                post_if: r.post_if.clone(),
                steps: r.steps.as_ref().map_or(Value::Null, |s| Value::Array(s.iter().map(any_to_json).collect())),
                image: r.image.clone(),
                pre_entrypoint: r.pre_entrypoint.clone(),
                entrypoint: r.entrypoint.clone(),
                post_entrypoint: r.post_entrypoint.clone(),
                args: r.args.as_ref().map_or(Value::Null, |s| Value::Array(s.iter().map(any_to_json).collect())),
                env: r.env.as_ref().map_or(Value::Null, |m| {
                    Value::Object(m.iter().map(|(k, v)| (k.clone(), any_to_json(v))).collect())
                }),
            },
        }
    }
}

/// `isOutdated`: the action is known to be outdated, or runs on a Node.js older than `MIN_NODE_RUNNER_VERSION`.
fn is_outdated(spec: &str, runs: &str) -> bool {
    if OUTDATED_ACTIONS.contains(&spec) {
        return true;
    }
    // strconv.ParseUint(v, 10, 8): digits only, at most 255
    let Some(v) = runs.strip_prefix("node") else { return false };
    !v.is_empty()
        && v.bytes().all(|b| b.is_ascii_digit())
        && v.parse::<u8>().is_ok_and(|n| u32::from(n) < MIN_NODE_RUNNER_VERSION)
}

/// `isNodeRuntime`: the `runs.using` of an action is a Node.js runtime ("node20", "node24").
fn is_node_runtime(runs: &str) -> bool {
    let r = runs.to_lowercase();
    r.strip_prefix("node").is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

/// The metadata of the actions by spec.
pub type Actions = BTreeMap<String, Meta>;

/// The Rust table (`popular_actions_data.rs`): the actions which are not outdated, the outdated ones, and the
/// runtimes of the ones that run JavaScript, each sorted by spec.
pub fn render(actions: &Actions) -> String {
    let q = util::rust_quote;
    let mut b = util::header(
        "popular-actions",
        "scripts/generate-popular-actions/popular_actions.json and the action.yml files of the actions on GitHub",
    );
    b.push_str("use crate::popular_actions::{ActionInput as I, PopularAction as A};\n\n");
    b.push_str("/// `PopularActions`, sorted by spec.\npub(crate) static POPULAR_ACTIONS: &[(&str, A)] = &[\n");
    let mut outdated = vec![];
    let mut runtimes = vec![];
    for (spec, m) in actions {
        if is_outdated(spec, &m.runs.using) {
            outdated.push(spec);
            continue;
        }
        if is_node_runtime(&m.runs.using) {
            runtimes.push((spec, m.runs.using.to_lowercase()));
        }
        b.push_str(&format!("    ({}, A {{\n        name: {},\n", q(spec), q(&m.name)));
        match m.inputs.as_ref().filter(|i| !i.is_empty() && !m.skip_inputs) {
            None => b.push_str("        inputs: &[],\n"),
            Some(inputs) => {
                b.push_str("        inputs: &[\n");
                for (id, i) in inputs {
                    b.push_str(&format!(
                        "            ({}, I {{ name: {}, required: {}, deprecated: {}, deprecation_message: {} }}),\n",
                        q(id),
                        q(&i.name),
                        i.required,
                        i.deprecated,
                        q(&i.deprecation_message)
                    ));
                }
                b.push_str("        ],\n");
            }
        }
        match m.outputs.as_ref().filter(|o| !o.is_empty() && !m.skip_outputs) {
            None => b.push_str("        outputs: &[],\n"),
            Some(outputs) => {
                b.push_str("        outputs: &[\n");
                for (id, o) in outputs {
                    b.push_str(&format!("            ({}, {}),\n", q(id), q(&o.name)));
                }
                b.push_str("        ],\n");
            }
        }
        b.push_str(&format!(
            "        skip_inputs: {},\n        skip_outputs: {},\n    }}),\n",
            m.skip_inputs, m.skip_outputs
        ));
    }
    b.push_str(
        "];\n\n/// `OutdatedPopularActionSpecs`, sorted.\npub(crate) static OUTDATED_POPULAR_ACTION_SPECS: &[&str] = &[\n",
    );
    for s in outdated {
        b.push_str(&format!("    {},\n", q(s)));
    }
    b.push_str("];\n\n/// `PopularActionRuntimes`, sorted by spec.\npub(crate) static POPULAR_ACTION_RUNTIMES: &[(&str, &str)] = &[\n");
    for (s, r) in runtimes {
        b.push_str(&format!("    ({}, {}),\n", q(s), q(&r)));
    }
    b.push_str("];\n");
    b
}

/// The JSON of encoding/json: `<`, `>`, `&`, U+2028 and U+2029 are escaped. They only appear in strings.
fn go_json<T: Serialize>(v: &T) -> Result<String, String> {
    let s = serde_json::to_string(v).map_err(|e| e.to_string())?;
    Ok(s.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

/// `writeJSONL`: a line per action, sorted by spec.
pub fn render_jsonl(actions: &Actions) -> Result<String, String> {
    let mut out = String::new();
    for (spec, meta) in actions {
        let o =
            ActionOutput { spec: spec.clone(), metadata: meta.clone(), outdated: is_outdated(spec, &meta.runs.using) };
        let line =
            go_json(&o).map_err(|e| format!("could not encode action {} data into JSON: {e}", go_quote(spec)))?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// `readJSONL`: the actions of a JSONL file which the format `jsonl` wrote.
pub fn read_jsonl(file: &str) -> Result<Actions, String> {
    if !file.ends_with(".jsonl") {
        return Err(format!("JSONL file name must end with \".jsonl\": {file}"));
    }
    let text = std::fs::read_to_string(file).map_err(|e| format!("could not read file {file}: {e}"))?;
    let mut ret = Actions::new();
    for l in text.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
        let j: ActionOutput = serde_json::from_str(l)
            .map_err(|e| format!("could not parse line as JSON for action metadata in file {file}: {e}"))?;
        ret.insert(j.spec, j.metadata);
    }
    Ok(ret)
}

struct Gen<'a> {
    stdout: &'a mut dyn Write,
    stderr: &'a mut dyn Write,
    log: &'a mut dyn Write,
    quiet: bool,
    raw_registry: Vec<u8>,
    /// The host of the action.yml files; the tests replace it
    raw_base: String,
}

macro_rules! out {
    ($w:expr, $($arg:tt)*) => {{ let _ = writeln!($w, $($arg)*); }};
}

const USAGE: &str = "Usage: cargo xtask popular-actions [FLAGS] [FILE]

  This tool fetches action.yml files of popular actions and writes the table
  of jactionlint-data to the given file. When no file path is given in
  arguments, it writes the table to stdout.

  It can fetch data from remote GitHub repositories and from local JSONL file
  (-s option). And it can output the Rust table or JSONL serialized data (-f
  option).

  What actions to be included is defined in the popular actions registry,
  scripts/generate-popular-actions/popular_actions.json. To use another
  registry JSON file, use -r option.

  When -d flag is given, it tries to detect new release for popular actions.
  When detecting some new releases, it shows their URLs to stdout and returns
  non-zero exit status (2). When -w flag is also given, the detected releases
  are added to the registry file given by -r (as known tags, and the next tag is
  advanced), and the exit status is zero.

Flags:
  -d	detect new version of actions are released
  -f string
    	format of generated code output to stdout. \"rust\" or \"jsonl\" (default \"rust\")
  -q	disable log output to stderr
  -r string
    	registry of actions as local JSON file path. when this flag is not given, the registry of the repository will be used
  -s string
    	source of actions as local jsonl file path instead of fetching actions metadata from github.com
  -w	with -d, add the detected releases to the registry file given by -r instead of exiting with status 2";

/// The flags, as the flag package of Go reads them.
#[derive(Default)]
struct Flags {
    source: String,
    format: String,
    registry: String,
    detect: bool,
    write: bool,
    quiet: bool,
    help: bool,
    args: Vec<String>,
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags { format: "rust".into(), ..Default::default() };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.len() < 2 || !a.starts_with('-') {
            break;
        }
        i += 1;
        if a == "--" {
            break;
        }
        let name = a.strip_prefix("--").unwrap_or(&a[1..]);
        if name.is_empty() || name.starts_with('-') || name.starts_with('=') {
            return Err(format!("bad flag syntax: {a}"));
        }
        let (name, value) = match name.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (name, None),
        };
        match name {
            "s" | "f" | "r" => {
                let v = match value {
                    Some(v) => v,
                    None if i < args.len() => {
                        i += 1;
                        args[i - 1].clone()
                    }
                    None => return Err(format!("flag needs an argument: -{name}")),
                };
                match name {
                    "s" => f.source = v,
                    "f" => f.format = v,
                    _ => f.registry = v,
                }
            }
            "d" | "w" | "q" => {
                let b = match value {
                    None => true,
                    Some(v) => parse_bool(&v).ok_or_else(|| format!("invalid boolean value {v:?} for -{name}"))?,
                };
                match name {
                    "d" => f.detect = b,
                    "w" => f.write = b,
                    _ => f.quiet = b,
                }
            }
            "h" | "help" => {
                f.help = true;
                return Ok(f);
            }
            _ => return Err(format!("flag provided but not defined: -{name}")),
        }
    }
    f.args = args[i..].to_vec();
    Ok(f)
}

impl Gen<'_> {
    fn log(&mut self, msg: impl AsRef<str>) {
        if !self.quiet {
            out!(self.log, "{}", msg.as_ref());
        }
    }

    fn registry(&self) -> Result<Vec<Registry>, String> {
        serde_json::from_slice(&self.raw_registry)
            .map_err(|e| format!("could not parse the local action registry file as JSON: {e}"))
    }

    /// `fetchRemote`: the metadata of every tag of every action of the registry. The first request or file that fails
    /// stops the run.
    fn fetch_remote(&mut self) -> Result<Actions, String> {
        let actions = self.registry()?;
        let reqs: Vec<(&Registry, &String)> = actions.iter().flat_map(|a| a.tags.iter().map(move |t| (a, t))).collect();
        let next = Mutex::new(reqs.iter());
        let stop = AtomicBool::new(false);
        let results: Mutex<Vec<Result<(String, Meta), String>>> = Mutex::new(vec![]);
        let base = self.raw_base.clone();
        std::thread::scope(|s| {
            for _ in 0..5 {
                s.spawn(|| {
                    let c = util::client();
                    while !stop.load(Ordering::Relaxed) {
                        let Some((action, tag)) = next.lock().unwrap().next().copied() else { return };
                        let r = fetch_action(&c, &base, action, tag);
                        if r.is_err() {
                            stop.store(true, Ordering::Relaxed);
                        }
                        results.lock().unwrap().push(r);
                    }
                });
            }
        });
        let mut ret = Actions::new();
        for r in results.into_inner().unwrap() {
            let (spec, mut meta) = r?;
            // Workaround for #416: https://github.com/dorny/paths-filter/pull/236
            if spec == "dorny/paths-filter@v3" {
                meta.inputs.get_or_insert_with(BTreeMap::new).insert(
                    "predicate-quantifier".into(),
                    Input { name: "predicate-quantifier".into(), ..Default::default() },
                );
            }
            // Workaround for #442: https://github.com/actions/download-artifact/issues/355
            if spec == "actions/download-artifact@v3-node20" {
                meta.outputs
                    .get_or_insert_with(BTreeMap::new)
                    .insert("download-path".into(), Output { name: "download-path".into() });
            }
            ret.insert(spec, meta);
        }
        self.log(format!("Fetched {} action metadata", ret.len()));
        Ok(ret)
    }

    /// `detectNewReleases`: the entries of the registry whose next release tag exists on GitHub, sorted by the URL of
    /// the new release.
    fn detect_new_releases(&mut self) -> Result<Vec<Registry>, String> {
        let actions: Vec<Registry> = self.registry()?.into_iter().filter(|a| !a.next.is_empty()).collect();
        self.log(format!("Start detecting new versions in {} repositories", actions.len()));
        let next = Mutex::new(actions.iter());
        let stop = AtomicBool::new(false);
        let results: Mutex<Vec<Result<Option<Registry>, String>>> = Mutex::new(vec![]);
        let base = self.raw_base.clone();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let c = util::client();
                    while !stop.load(Ordering::Relaxed) {
                        let Some(r) = next.lock().unwrap().next() else { return };
                        let url = r.raw_url(&base, &r.next);
                        let res = match c.head(&url).send() {
                            Err(e) => Err(format!("could not send head request to {url}: {e}")),
                            Ok(res) if res.status() == 404 => Ok(None),
                            Ok(res) if !res.status().is_success() => Err(format!(
                                "head request for {url} was not successful: {}",
                                util::status_text(res.status())
                            )),
                            Ok(_) => Ok(Some(r.clone())),
                        };
                        if res.is_err() {
                            stop.store(true, Ordering::Relaxed);
                        }
                        results.lock().unwrap().push(res);
                    }
                });
            }
        });
        let mut us = vec![];
        for r in results.into_inner().unwrap() {
            if let Some(r) = r? {
                us.push(r);
            }
        }
        us.sort_by_key(|r| r.github_url(&r.next));
        self.log(format!("Done detecting new versions in {} repositories", actions.len()));
        Ok(us)
    }

    fn run(&mut self, args: &[String]) -> u8 {
        let f = match parse_flags(args) {
            Ok(f) => f,
            Err(e) => {
                out!(self.stderr, "{e}\n{USAGE}");
                return 1;
            }
        };
        if f.help {
            out!(self.stderr, "{USAGE}");
            return 0;
        }
        if f.args.len() > 1 {
            out!(self.stderr, "this command takes one or zero argument but given: [{}]", f.args.join(" "));
            return 1;
        }
        self.quiet = f.quiet;
        if f.write && (!f.detect || f.registry.is_empty()) {
            out!(self.stderr, "-w flag requires both -d and -r flags");
            return 1;
        }
        if !f.registry.is_empty() {
            match std::fs::read(&f.registry) {
                Ok(b) => self.raw_registry = b,
                Err(e) => {
                    out!(self.stderr, "could not read the file for actions registry: {e}");
                    return 1;
                }
            }
        }
        self.log("Start generate-popular-actions script");

        if f.detect {
            return self.detect(&f);
        }
        if f.format != "rust" && f.format != "jsonl" {
            out!(self.stderr, "invalid value for -f option: {}", f.format);
            return 1;
        }
        let actions = if f.source.is_empty() {
            self.log("Fetching data from https://github.com");
            self.fetch_remote()
        } else {
            self.log(format!("Fetching data from {}", f.source));
            read_jsonl(&f.source)
        };
        let actions = match actions {
            Ok(a) => a,
            Err(e) => {
                out!(self.stderr, "{e}");
                return 1;
            }
        };
        let out = if f.format == "rust" { Ok(render(&actions)) } else { render_jsonl(&actions) };
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                out!(self.stderr, "{e}");
                return 1;
            }
        };
        let written = match f.args.first() {
            Some(dst) => util::write_file(Path::new(dst), out.as_bytes())
                .map_err(|e| format!("could not open file to output: {e}")),
            None => self.stdout.write_all(out.as_bytes()).map_err(|e| format!("could not write the output: {e}")),
        };
        if let Err(e) = written {
            out!(self.stderr, "{e}");
            return 1;
        }
        self.log(format!("Wrote {} action metadata as {}", actions.len(), f.format));
        0
    }

    fn detect(&mut self, f: &Flags) -> u8 {
        let found = match self.detect_new_releases() {
            Ok(found) => found,
            Err(e) => {
                out!(self.stderr, "{e}");
                return 1;
            }
        };
        if found.is_empty() {
            out!(self.stdout, "No new release was found");
            return 0;
        }
        out!(self.stdout, "Detected some new releases");
        for r in &found {
            out!(self.stdout, "{}", r.github_url(&r.next));
        }
        if !f.write {
            return 2;
        }
        let (updated, added, manual) = match register_new_releases(&self.raw_registry, &found) {
            Ok(r) => r,
            Err(e) => {
                out!(self.stderr, "{e}");
                return 1;
            }
        };
        if let Err(e) = std::fs::write(&f.registry, updated) {
            out!(self.stderr, "could not write the file for actions registry: {e}");
            return 1;
        }
        for s in added {
            out!(self.stdout, "Added to {}: {s}", f.registry);
        }
        for s in manual {
            out!(self.stdout, "Not added automatically, update {} by hand: {s}", f.registry);
        }
        0
    }
}

fn fetch_action(
    c: &reqwest::blocking::Client,
    base: &str,
    action: &Registry,
    tag: &str,
) -> Result<(String, Meta), String> {
    let url = action.raw_url(base, tag);
    let res = c.get(&url).send().map_err(|e| format!("could not fetch {url}: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("request was not successful {url}: {}", util::status_text(res.status())));
    }
    let body = res.bytes().map_err(|e| format!("could not read body for {url}: {e}"))?;
    let spec = action.spec(tag);
    let meta = match decode_action_metadata(&body, false) {
        Ok(m) => m,
        // treosh/lighthouse-ci-action's metadata causes parse error due to typo. Ignore the error not to stop codegen
        // https://github.com/treosh/lighthouse-ci-action/pull/153
        Err(e) if spec.starts_with("treosh/lighthouse-ci-action@") && e.contains("unexpected key") => {
            decode_action_metadata(&body, true).map_err(|e| format!("could not parse metadata for {url}: {e}"))?
        }
        Err(e) => return Err(format!("could not parse metadata for {url}: {e}")),
    };
    let mut meta = Meta::from(&meta);
    meta.skip_inputs |= action.skip_inputs;
    meta.skip_outputs |= action.skip_outputs;
    Ok((spec, meta))
}

/// The updated text of a registry, the specs of the releases added to it, and the ones to add by hand.
pub type Registered = (Vec<u8>, Vec<String>, Vec<String>);

/// `registerNewReleases`: edits the text of a registry JSON file so that the detected releases become known releases.
/// The tag of each release is appended to "tags" and "next" is advanced to the following major version. The rest of
/// the text, its formatting included, is kept. Releases whose tag is not a plain major version such as "v7" cannot be
/// advanced automatically and are returned in the third list.
pub fn register_new_releases(raw: &[u8], found: &[Registry]) -> Result<Registered, String> {
    let block_re = regex::bytes::Regex::new(r"\{[^{}]*\}").expect("valid");
    let tags_re = regex::bytes::Regex::new(r#"("tags":\s*\[)([^\]]*)(\])"#).expect("valid");
    let next_re = regex::bytes::Regex::new(r#"("next":\s*)"[^"]*""#).expect("valid");
    let numeric_re = regex::Regex::new(r"^v(\d+)$").expect("valid");

    let want: BTreeMap<String, &Registry> = found.iter().map(|r| (format!("{}{}", r.slug, r.path), r)).collect();
    let mut done = std::collections::HashSet::new();
    let mut added = vec![];
    let mut manual = vec![];
    let mut err: Option<String> = None;
    let updated = block_re.replace_all(raw, |c: &regex::bytes::Captures| -> Vec<u8> {
        let block = c[0].to_vec();
        if err.is_some() {
            return block;
        }
        let Ok(cur) = serde_json::from_slice::<Registry>(&block) else { return block };
        let key = format!("{}{}", cur.slug, cur.path);
        let Some(r) = want.get(&key) else { return block };
        if cur.next != r.next || done.contains(&key) {
            return block;
        }
        done.insert(key.clone());
        let Some(m) = numeric_re.captures(&r.next) else {
            manual.push(r.spec(&r.next));
            return block;
        };
        let n: u64 = match m[1].parse() {
            Ok(n) => n,
            Err(e) => {
                err = Some(format!("could not parse the version {:?} of {key}: {e}", r.next));
                return block;
            }
        };
        if !tags_re.is_match(&block) || !next_re.is_match(&block) {
            err = Some(format!("could not find \"tags\" and \"next\" in the registry entry of {key}"));
            return block;
        }
        let block = tags_re.replace_all(&block, |t: &regex::bytes::Captures| -> Vec<u8> {
            let inner = &t[2];
            let trimmed_len = inner.iter().rposition(|b| !b" \t\r\n".contains(b)).map_or(0, |p| p + 1);
            let sep: &[u8] = if inner.iter().all(|b| b" \t\r\n\x0b\x0c".contains(b)) { b"" } else { b", " };
            [&t[1], &inner[..trimmed_len], sep, go_quote(&r.next).as_bytes(), &t[3]].concat()
        });
        let block = next_re.replace_all(&block, format!("${{1}}\"v{}\"", n + 1).as_bytes());
        added.push(r.spec(&r.next));
        block.into_owned()
    });
    if let Some(e) = err {
        return Err(e);
    }
    for k in want.keys() {
        if !done.contains(k) {
            return Err(format!("could not find the registry entry of {k} in the registry file"));
        }
    }
    // Never hand back a registry which cannot be read again
    if let Err(e) = serde_json::from_slice::<Vec<Registry>>(&updated) {
        return Err(format!("the updated registry is not valid JSON, the registry file was not modified: {e}"));
    }
    added.sort();
    manual.sort();
    Ok((updated.into_owned(), added, manual))
}

fn new_gen<'a>(stdout: &'a mut dyn Write, stderr: &'a mut dyn Write, log: &'a mut dyn Write) -> Gen<'a> {
    let raw_registry = std::fs::read(util::repo_root().join(REGISTRY)).unwrap_or_default();
    Gen { stdout, stderr, log, quiet: false, raw_registry, raw_base: RAW_BASE.into() }
}

pub fn main(args: &[String]) -> crate::Result {
    let (mut stdout, mut stderr, mut log) = (std::io::stdout(), std::io::stderr(), std::io::stderr());
    match new_gen(&mut stdout, &mut stderr, &mut log).run(args) {
        0 => Ok(()),
        s => Err(crate::Error::Status(s)),
    }
}

/// Writes the table to its file in the repository, as `go generate` did in v2.
pub fn generate_default() -> crate::Result {
    let dst = util::repo_root().join(DEFAULT_OUTPUT).to_string_lossy().into_owned();
    main(&["-q".into(), dst])
}

#[cfg(test)]
#[path = "popular_actions_tests.rs"]
mod tests;
