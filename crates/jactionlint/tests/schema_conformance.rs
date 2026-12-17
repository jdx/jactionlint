//! `TestSchemaConformance` of v2 (schema_conformance_test.go): compares the tables of the parser and of the rules with
//! the schemas which the runner of GitHub Actions reads workflows and actions with,
//! src/Sdk/WorkflowParser/workflow-v1.0.json and src/Runner.Worker/action_yaml.json of actions/runner. The schemas
//! are vendored in testdata/schema/runner at the commit in testdata/schema/runner/COMMIT, so the test runs offline.
//! Refresh the pin on demand with scripts/update-schema-pin.bash (`mise run schema-pin`), or dispatch
//! .github/workflows/schema-pin.yaml to open a pull request. The test fails on a difference until the parser follows
//! it or the difference is explained.
//!
//! It compares:
//! - the keys which each mapping accepts (what the parser lists in its "unexpected key" error, and which filters of
//!   an event the rules accept);
//! - the names of the events and their activity types;
//! - the scopes and the levels of permissions;
//! - the contexts and the special functions that are available at each key (`jactionlint_data::availability`), and
//!   where a whole value may be an expression.
//!
//! Every difference has to be in [`ALLOWED`] with the reason, or the test fails. An entry which is not needed any
//! more fails the test too, so the list only shrinks when a difference is fixed.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{fixture_config, root, with_fixture_rules};
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::Config;
use jactionlint_core::gofmt::go_quote;
use serde_json::Value;

/// A schema file of the runner: `{"definitions": {name: definition}}`.
struct Schema {
    defs: serde_json::Map<String, Value>,
}

fn load_schema(name: &str) -> Schema {
    let p = root().join("testdata/schema/runner").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|e| panic!("{name}: {e}"));
    let Some(Value::Object(defs)) = v.get("definitions") else { panic!("{name} has no definitions") };
    Schema { defs: defs.clone() }
}

/// The names of the alternatives of a definition.
fn one_of(d: Option<&Value>) -> Vec<String> {
    d.and_then(|d| d.get("one-of"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(str::to_string))
        .collect()
}

/// The name of the definition which a property or an item refers to.
fn type_name(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o.get("type").and_then(Value::as_str).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

impl Schema {
    fn def(&self, name: &str) -> Option<&Value> {
        self.defs.get(name)
    }

    /// The keys of the mappings of a definition, following the alternatives of one-of. `loose` tells that one of the
    /// mappings accepts any other key. `found` is false when the definition has no mapping.
    fn keys(&self, name: &str) -> (BTreeSet<String>, bool, bool) {
        let (mut keys, mut loose, mut found) = (BTreeSet::new(), false, false);
        let mut visited = BTreeSet::new();
        let mut stack = vec![name.to_string()];
        while let Some(n) = stack.pop() {
            if !visited.insert(n.clone()) {
                continue;
            }
            let Some(d) = self.def(&n) else { continue };
            if let Some(m) = d.get("mapping").and_then(Value::as_object) {
                found = true;
                if let Some(props) = m.get("properties").and_then(Value::as_object) {
                    keys.extend(props.keys().cloned());
                }
                if m.contains_key("loose-key-type") {
                    loose = true;
                }
            }
            stack.extend(one_of(Some(d)).into_iter().rev());
        }
        (keys, loose, found)
    }

    /// The values of the definitions with allowed-values, following one-of, sorted.
    fn allowed_values(&self, name: &str) -> Vec<String> {
        let mut ret = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut stack = vec![name.to_string()];
        while let Some(n) = stack.pop() {
            if !visited.insert(n.clone()) {
                continue;
            }
            let Some(d) = self.def(&n) else { continue };
            if let Some(l) = d.get("allowed-values").and_then(Value::as_array) {
                ret.extend(l.iter().filter_map(|v| v.as_str().map(str::to_string)));
            }
            if let Some(c) = d.get("string").and_then(|s| s.get("constant")).and_then(Value::as_str) {
                ret.insert(c.to_string());
            }
            if let Some(item) = d.get("sequence").and_then(|q| q.get("item-type")).and_then(Value::as_str) {
                stack.push(item.to_string());
            }
            stack.extend(one_of(Some(d)));
        }
        ret.into_iter().collect()
    }

    /// The type of the property of the mapping of a definition (or of its alternatives). "*" is a key which the
    /// mapping accepts through loose-value-type and "[]" an item of a sequence.
    fn property(&self, name: &str, key: &str) -> Option<String> {
        fn walk(s: &Schema, n: &str, key: &str, visited: &mut BTreeSet<String>) -> Option<String> {
            if !visited.insert(n.to_string()) {
                return None;
            }
            let d = s.def(n)?;
            if key != "[]"
                && let Some(m) = d.get("mapping").and_then(Value::as_object)
            {
                if key == "*" {
                    if let Some(t) = m.get("loose-value-type").and_then(Value::as_str) {
                        return Some(t.to_string());
                    }
                } else if let Some(v) = m.get("properties").and_then(Value::as_object).and_then(|p| p.get(key)) {
                    return Some(type_name(v));
                }
            }
            if key == "[]"
                && let Some(t) = d.get("sequence").and_then(|q| q.get("item-type")).and_then(Value::as_str)
            {
                return Some(t.to_string());
            }
            one_of(Some(d)).iter().find_map(|c| walk(s, c, key, visited))
        }
        walk(self, name, key, &mut BTreeSet::new())
    }

    /// The contexts and the special functions that are available at the path: those of the definitions on the way
    /// from the root (the contexts of a definition are available in everything below it). The names are lower case;
    /// a function is its name without the arity. `None` when the path does not exist.
    fn contexts(&self, root: &str, path: &[&str]) -> Option<(Vec<String>, Vec<String>)> {
        let mut set = BTreeSet::new();
        let mut add_def = |n: &str| {
            for v in self.def(n).and_then(|d| d.get("context")).and_then(Value::as_array).into_iter().flatten() {
                if let Some(s) = v.as_str() {
                    set.insert(s.to_lowercase());
                }
            }
        };
        let mut cur = root.to_string();
        add_def(&cur);
        for seg in path {
            cur = self.property(&cur, seg)?;
            add_def(&cur);
        }
        let (mut ctxs, mut funcs) = (vec![], vec![]);
        for c in set {
            match c.find('(') {
                Some(i) => funcs.push(c[..i].to_string()),
                None => ctxs.push(c),
            }
        }
        funcs.sort();
        funcs.dedup();
        Some((ctxs, funcs))
    }

    /// The name of the first definition below `name` (or `name` itself) which has a mapping.
    fn first_mapping(&self, name: &str) -> String {
        fn walk(s: &Schema, n: &str, visited: &mut BTreeSet<String>) -> Option<String> {
            if !visited.insert(n.to_string()) {
                return None;
            }
            let d = s.def(n);
            if d.is_some_and(|d| d.get("mapping").is_some()) {
                return Some(n.to_string());
            }
            one_of(d).iter().find_map(|c| walk(s, c, visited))
        }
        walk(self, name, &mut BTreeSet::new()).unwrap_or_default()
    }
}

/// The differences found, as "area: text".
#[derive(Default)]
struct Diffs(Vec<String>);

impl Diffs {
    fn add(&mut self, area: &str, text: impl AsRef<str>) {
        self.0.push(format!("{area}: {}", text.as_ref()));
    }
}

/// `%v` of a list of strings in Go.
fn go_list(v: &[String]) -> String {
    format!("[{}]", v.join(" "))
}

// ---------------------------------------------------------------------------------------------------------------
// Keys of the mappings

fn parse_workflow_errors(src: &str) -> Vec<Error> {
    jactionlint_workflow::parse(src).1
}

fn parse_action_errors(src: &str) -> Vec<Error> {
    jactionlint_workflow::parse_action(src).1
}

/// Parses the source, which has the key zz_probe in the mapping to look at, and returns the keys that the parser
/// lists as expected for it, or `None` when the parser does not report the key.
fn probe_keys(errs: &[Error]) -> Option<BTreeSet<String>> {
    let quoted = regex::Regex::new(r#""([^"]*)""#).unwrap();
    let e = errs.iter().find(|e| e.message.contains(r#"unexpected key "zz_probe""#))?;
    let (_, list) = e.message.split_once("expected one of ")?;
    Some(quoted.captures_iter(list).map(|c| c[1].to_string()).collect())
}

const PROBE_JOBS: &str = "jobs:\n  a:\n    runs-on: x\n    steps:\n      - run: x\n";

/// A mapping of the schema and the source with which the keys of the parser are read: the name, the definitions of
/// the schema whose keys are united, the source, and whether it is an action.yml (whose definitions are in
/// action_yaml.json).
fn key_probes() -> Vec<(&'static str, &'static [&'static str], String, bool)> {
    let j = PROBE_JOBS;
    vec![
        ("workflow", &["workflow-root-strict"], format!("zz_probe: 1\non: push\n{j}"), false),
        ("job", &["job-factory", "workflow-job"], "on: push\njobs:\n  a:\n    zz_probe: 1\n    runs-on: x\n    steps:\n      - run: x\n".into(), false),
        ("run step", &["run-step"], "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: x\n        zz_probe: 1\n".into(), false),
        ("uses step", &["regular-step"], "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        zz_probe: 1\n".into(), false),
        ("snapshot", &["snapshot-mapping"], "on: push\njobs:\n  a:\n    runs-on: x\n    snapshot:\n      image-name: i\n      zz_probe: 1\n    steps:\n      - run: x\n".into(), false),
        ("container", &["container-mapping"], "on: push\njobs:\n  a:\n    runs-on: x\n    container:\n      image: i\n      zz_probe: 1\n    steps:\n      - run: x\n".into(), false),
        ("service container", &["service-container-mapping"], "on: push\njobs:\n  a:\n    runs-on: x\n    services:\n      s:\n        image: i\n        zz_probe: 1\n    steps:\n      - run: x\n".into(), false),
        ("strategy", &["strategy"], "on: push\njobs:\n  a:\n    runs-on: x\n    strategy:\n      zz_probe: 1\n      matrix:\n        a: [1]\n    steps:\n      - run: x\n".into(), false),
        ("environment", &["job-environment-mapping"], "on: push\njobs:\n  a:\n    runs-on: x\n    environment:\n      name: n\n      zz_probe: 1\n    steps:\n      - run: x\n".into(), false),
        ("concurrency", &["concurrency-mapping"], format!("on: push\nconcurrency:\n  group: g\n  zz_probe: 1\n{j}"), false),
        ("defaults.run", &["workflow-defaults-run"], format!("on: push\ndefaults:\n  run:\n    shell: bash\n    zz_probe: 1\n{j}"), false),
        ("runs-on", &["runs-on-mapping"], "on: push\njobs:\n  a:\n    runs-on:\n      group: g\n      zz_probe: 1\n    steps:\n      - run: x\n".into(), false),
        ("workflow_dispatch input", &["workflow-dispatch-input"], format!("on:\n  workflow_dispatch:\n    inputs:\n      i:\n        type: string\n        zz_probe: 1\n{j}"), false),
        ("workflow_call input", &["workflow-call-input-definition"], format!("on:\n  workflow_call:\n    inputs:\n      i:\n        type: string\n        zz_probe: 1\n{j}"), false),
        ("workflow_call secret", &["workflow-call-secret-mapping-definition"], format!("on:\n  workflow_call:\n    secrets:\n      s:\n        zz_probe: 1\n{j}"), false),
        ("workflow_call output", &["workflow-call-output-definition"], format!("on:\n  workflow_call:\n    outputs:\n      o:\n        value: v\n        zz_probe: 1\n{j}"), false),
        ("schedule entry", &["cron-mapping"], format!("on:\n  schedule:\n    - cron: '0 0 * * *'\n      zz_probe: 1\n{j}"), false),
        ("action", &["action-root"], "zz_probe: 1\nname: n\ndescription: d\nruns:\n  using: node24\n  main: m\n".into(), true),
        // The parser has one list of keys for the three kinds of actions, and reports the keys of another kind with
        // another finding
        ("action runs", &["node-runs", "container-runs", "composite-runs", "plugin-runs"], "name: n\ndescription: d\nruns:\n  using: node24\n  main: m\n  zz_probe: 1\n".into(), true),
        ("action input", &["input"], "name: n\ndescription: d\ninputs:\n  i:\n    zz_probe: 1\nruns:\n  using: node24\n  main: m\n".into(), true),
        ("action output", &["output-definition"], "name: n\ndescription: d\noutputs:\n  o:\n    zz_probe: 1\nruns:\n  using: node24\n  main: m\n".into(), true),
        ("action composite run step", &["run-step"], "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: x\n      shell: bash\n      zz_probe: 1\n".into(), true),
        ("action composite uses step", &["uses-step"], "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - uses: a/b@v1\n      zz_probe: 1\n".into(), true),
    ]
}

fn check_mapping_keys(wf: &Schema, act: &Schema, d: &mut Diffs) {
    for (name, defs, src, action) in key_probes() {
        let (s, errs) = if action { (act, parse_action_errors(&src)) } else { (wf, parse_workflow_errors(&src)) };
        let mut want = BTreeSet::new();
        let mut loose = false;
        for def in defs {
            let (ks, l, found) = s.keys(def);
            assert!(found, "keys {name:?}: the definition {def:?} has no mapping in the schema");
            loose |= l;
            want.extend(ks);
        }
        let area = format!("keys of {name}");
        let Some(have) = probe_keys(&errs) else {
            d.add(&area, "the parser does not report an unknown key");
            continue;
        };
        for k in &want {
            if !have.contains(k) {
                d.add(&area, format!("{} is only in the schema", go_quote(k)));
            }
        }
        // A mapping which accepts any key is not wrong for knowing more
        if !loose {
            for k in &have {
                if !want.contains(k) {
                    d.add(&area, format!("{} is only in the parser", go_quote(k)));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Events and their activity types

/// The keys which the mapping of a webhook event of the schema can have and which the rules decide on.
const WEBHOOK_KEYS: &[&str] =
    &["types", "branches", "branches-ignore", "tags", "tags-ignore", "paths", "paths-ignore", "workflows"];

fn lint(cfg: Config, path: &str, src: &str) -> Vec<Error> {
    let opts = LinterOptions { config: Some(cfg), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    l.lint(path, src.as_bytes(), None).unwrap()
}

/// Whether the rules report the key as not available for the event.
fn webhook_key_rejected(event: &str, key: &str) -> bool {
    let val = if key == "workflows" { "[w]" } else { "[x]" };
    let src = format!("on:\n  {event}:\n    {key}: {val}\n{PROBE_JOBS}");
    lint(fixture_config(&[]), "test.yaml", &src).iter().any(|e| match e.id.as_str() {
        "invalid-event-filter" => e.message.contains(&format!("\"{key}\" filter is not available")),
        "invalid-event-config" => e.message.contains(&format!("\"{key}\" cannot be")),
        _ => false,
    })
}

fn check_events(wf: &Schema, d: &mut Diffs) {
    let on = wf.property("workflow-root-strict", "on").expect("the schema has no on");
    let (events, _, found) = wf.keys(&on);
    assert!(found && events.len() >= 20, "the schema has no events: {events:?}");

    let webhooks: BTreeMap<&str, Option<&[&str]>> =
        jactionlint_data::webhooks::all_webhooks().iter().map(|w| (w.name, w.types)).collect();
    let mut ours: BTreeSet<&str> = ["schedule", "workflow_dispatch", "workflow_call"].into();
    ours.extend(webhooks.keys());
    for e in &events {
        if !ours.contains(e.as_str()) {
            d.add("events", format!("{} is only in the schema", go_quote(e)));
        }
    }
    for e in &ours {
        if !events.contains(*e) {
            d.add("events", format!("{} is only in jactionlint", go_quote(e)));
        }
    }

    for e in &events {
        let typ = wf.property("on-mapping-strict", e).unwrap_or_default();
        let Some(types) = webhooks.get(e.as_str()) else { continue };
        // These have a mapping of their own, which the keys probes above look at; the types of repository_dispatch
        // are chosen by the sender
        if matches!(e.as_str(), "schedule" | "workflow_call" | "workflow_dispatch" | "repository_dispatch") {
            continue;
        }
        let (keys, _, _) = wf.keys(&typ);

        // The activity types
        let schema_types =
            wf.property(&wf.first_mapping(&typ), "types").map(|tt| wf.allowed_values(&tt)).unwrap_or_default();
        let mut our_types: Vec<&str> = types.unwrap_or(&[]).to_vec();
        our_types.sort();
        let area = format!("activity types of {e}");
        for ty in &schema_types {
            if !our_types.contains(&ty.as_str()) {
                d.add(&area, format!("{} is only in the schema", go_quote(ty)));
            }
        }
        for ty in &our_types {
            if !schema_types.iter().any(|s| s == ty) {
                d.add(&area, format!("{} is only in jactionlint", go_quote(ty)));
            }
        }

        // The keys that the rules accept for the event
        if e == "image_version" {
            continue; // names, versions and types are its own keys
        }
        let area = format!("keys of the event {e}");
        for k in WEBHOOK_KEYS.iter().filter(|k| **k != "types") {
            let rejected = webhook_key_rejected(e, k);
            if keys.contains(*k) && rejected {
                d.add(&area, format!("{} is only in the schema", go_quote(k)));
            }
            if !keys.contains(*k) && !rejected {
                d.add(&area, format!("{} is only in the parser", go_quote(k)));
            }
        }
        let has_types = keys.contains("types");
        if has_types != !our_types.is_empty() {
            d.add(
                &area,
                if has_types { r#""types" is only in the schema"# } else { r#""types" is only in the parser"# },
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Permissions

fn check_permissions(wf: &Schema, d: &mut Diffs) {
    let m = wf.property("workflow-root-strict", "permissions").expect("the schema has no permissions");
    let mut mapping = String::new();
    for c in std::iter::once(m.clone()).chain(one_of(wf.def(&m))) {
        if c.contains("mapping") {
            mapping = c;
        }
    }
    assert!(!mapping.is_empty(), "the schema has no mapping of permissions in {m:?}");
    let (scopes, _, _) = wf.keys(&mapping);
    let ours: BTreeMap<&str, &[&str]> =
        jactionlint_rules::rules::permissions::ALL_PERMISSION_SCOPES.iter().copied().collect();
    for s in &scopes {
        let typ = wf.property(&mapping, s).unwrap_or_default();
        let levels = wf.allowed_values(&typ);
        let Some(have) = ours.get(s.as_str()) else {
            d.add("permissions", format!("the scope {} is only in the schema", go_quote(s)));
            continue;
        };
        let mut have: Vec<String> = have.iter().map(|s| s.to_string()).collect();
        have.sort();
        if have != levels {
            d.add(
                "permissions",
                format!(
                    "the levels of {} are {} in the schema and {} in jactionlint",
                    go_quote(s),
                    go_list(&levels),
                    go_list(&have)
                ),
            );
        }
    }
    for s in ours.keys() {
        if !scopes.contains(*s) {
            d.add("permissions", format!("the scope {} is only in jactionlint", go_quote(s)));
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Contexts and functions

/// The paths in the schema of the keys of the availability table.
const AVAILABILITY_PATHS: &[(&str, &str)] = &[
    ("concurrency", "concurrency"),
    ("env", "env"),
    ("run-name", "run-name"),
    ("jobs.<job_id>.concurrency", "jobs.*.concurrency"),
    ("jobs.<job_id>.container", "jobs.*.container"),
    ("jobs.<job_id>.container.credentials", "jobs.*.container.credentials"),
    ("jobs.<job_id>.container.env.<env_id>", "jobs.*.container.env.*"),
    ("jobs.<job_id>.container.image", "jobs.*.container.image"),
    ("jobs.<job_id>.continue-on-error", "jobs.*.continue-on-error"),
    ("jobs.<job_id>.defaults.run", "jobs.*.defaults.run"),
    ("jobs.<job_id>.env", "jobs.*.env"),
    ("jobs.<job_id>.environment", "jobs.*.environment"),
    ("jobs.<job_id>.environment.url", "jobs.*.environment.url"),
    ("jobs.<job_id>.if", "jobs.*.if"),
    ("jobs.<job_id>.name", "jobs.*.name"),
    ("jobs.<job_id>.outputs.<output_id>", "jobs.*.outputs.*"),
    ("jobs.<job_id>.runs-on", "jobs.*.runs-on"),
    ("jobs.<job_id>.secrets.<secret_id>", "jobs.*.secrets.*"),
    ("jobs.<job_id>.services", "jobs.*.services"),
    ("jobs.<job_id>.services.<service_id>.credentials", "jobs.*.services.*.credentials"),
    ("jobs.<job_id>.services.<service_id>.env.<env_id>", "jobs.*.services.*.env.*"),
    ("jobs.<job_id>.snapshot.if", "jobs.*.snapshot.if"),
    ("jobs.<job_id>.steps.continue-on-error", "jobs.*.steps.[].continue-on-error"),
    ("jobs.<job_id>.steps.env", "jobs.*.steps.[].env"),
    ("jobs.<job_id>.steps.if", "jobs.*.steps.[].if"),
    ("jobs.<job_id>.steps.name", "jobs.*.steps.[].name"),
    ("jobs.<job_id>.steps.run", "jobs.*.steps.[].run"),
    ("jobs.<job_id>.steps.timeout-minutes", "jobs.*.steps.[].timeout-minutes"),
    ("jobs.<job_id>.steps.with", "jobs.*.steps.[].with"),
    ("jobs.<job_id>.steps.working-directory", "jobs.*.steps.[].working-directory"),
    ("jobs.<job_id>.strategy", "jobs.*.strategy"),
    ("jobs.<job_id>.timeout-minutes", "jobs.*.timeout-minutes"),
    ("jobs.<job_id>.with.<input_id>", "jobs.*.with.*"),
    ("on.workflow_call.inputs.<inputs_id>.default", "on.workflow_call.inputs.*.default"),
    ("on.workflow_call.outputs.<output_id>.value", "on.workflow_call.outputs.*.value"),
];

/// The places of an action.yml where an expression is evaluated: the path in action_yaml.json, and the source of an
/// action with the placeholder @@ in the expression there.
const ACTION_AVAILABILITY: &[(&str, &str)] = &[
    (
        "inputs.*.default",
        "name: n\ndescription: d\ninputs:\n  i:\n    default: ${{ @@ }}\nruns:\n  using: node24\n  main: m\n",
    ),
    (
        "outputs.*.value",
        "name: n\ndescription: d\noutputs:\n  o:\n    value: ${{ @@ }}\nruns:\n  using: composite\n  steps:\n    - run: x\n      shell: bash\n",
    ),
    (
        "runs.steps.[].run",
        "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: echo ${{ @@ }}\n      shell: bash\n",
    ),
    (
        "runs.steps.[].if",
        "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: x\n      shell: bash\n      if: ${{ @@ }}\n",
    ),
    (
        "runs.steps.[].env",
        "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - run: x\n      shell: bash\n      env:\n        V: ${{ @@ }}\n",
    ),
    (
        "runs.steps.[].with",
        "name: n\ndescription: d\nruns:\n  using: composite\n  steps:\n    - uses: a/b@v1\n      with:\n        v: ${{ @@ }}\n",
    ),
];

/// What is tried in an action.yml, where the tables of the rules are not read directly but through the findings.
const ACTION_PROBE_CONTEXTS: &[&str] =
    &["github", "env", "vars", "secrets", "needs", "inputs", "steps", "job", "runner", "strategy", "matrix"];
const ACTION_PROBE_FUNCTIONS: &[(&str, &str)] = &[
    ("always", "always()"),
    ("cancelled", "cancelled()"),
    ("failure", "failure()"),
    ("hashfiles", "hashFiles('a')"),
    ("success", "success()"),
];

/// Whether the action with the expression in place of @@ has a finding with the text.
fn expression_rejected(src: &str, expr: &str, text: &str) -> bool {
    let errs = lint(with_fixture_rules(Config::default()), ".github/actions/x/action.yml", &src.replace("@@", expr));
    let text = text.to_lowercase();
    errs.iter().any(|e| e.message.to_lowercase().contains(&text))
}

fn compare_availability(
    d: &mut Diffs,
    key: &str,
    ctx: &[String],
    func: &[String],
    have_ctx: &[&str],
    have_fn: &[&str],
) {
    let area = format!("contexts at {key}");
    let mut have_ctx = have_ctx.to_vec();
    let mut have_fn = have_fn.to_vec();
    have_ctx.sort();
    have_fn.sort();
    for c in ctx {
        if !have_ctx.contains(&c.as_str()) {
            d.add(&area, format!("the context {} is only in the schema", go_quote(c)));
        }
    }
    for c in &have_ctx {
        if !ctx.iter().any(|x| x == c) {
            d.add(&area, format!("the context {} is only in jactionlint", go_quote(c)));
        }
    }
    for f in func {
        if !have_fn.contains(&f.as_str()) {
            d.add(&area, format!("the function {} is only in the schema", go_quote(f)));
        }
    }
    for f in &have_fn {
        if !func.iter().any(|x| x == f) {
            d.add(&area, format!("the function {} is only in jactionlint", go_quote(f)));
        }
    }
}

fn check_availability(wf: &Schema, act: &Schema, d: &mut Diffs) {
    let mut paths: Vec<(&str, &str)> = AVAILABILITY_PATHS.to_vec();
    paths.sort();
    for (key, path) in &paths {
        let segs: Vec<&str> = path.split('.').collect();
        let Some((ctx, func)) = wf.contexts("workflow-root-strict", &segs) else {
            d.add(&format!("contexts at {key}"), format!("the path {} does not exist in the schema", go_quote(path)));
            continue;
        };
        let (have_ctx, have_fn) = jactionlint_data::availability::workflow_key_availability(key).unwrap_or((&[], &[]));
        compare_availability(d, key, &ctx, &func, have_ctx, have_fn);
    }
    for k in jactionlint_data::availability::all_workflow_keys() {
        assert!(
            AVAILABILITY_PATHS.iter().any(|(key, _)| key == k),
            "the key {k:?} of the availability table has no path in AVAILABILITY_PATHS"
        );
    }
    for (path, src) in ACTION_AVAILABILITY {
        let segs: Vec<&str> = path.split('.').collect();
        let key = format!("{path} of an action");
        let Some((ctx, func)) = act.contexts("action-root", &segs) else {
            d.add(&format!("contexts at {key}"), "the path does not exist in the schema");
            continue;
        };
        let have_ctx: Vec<&str> = ACTION_PROBE_CONTEXTS
            .iter()
            .copied()
            .filter(|c| !expression_rejected(src, &format!("{c}.x"), &format!("context \"{c}\" is not allowed")))
            .collect();
        let have_fn: Vec<&str> = ACTION_PROBE_FUNCTIONS
            .iter()
            .filter(|(f, call)| !expression_rejected(src, call, &format!("calling function \"{f}")))
            .map(|(f, _)| *f)
            .collect();
        compare_availability(d, &key, &ctx, &func, &have_ctx, &have_fn);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Whole values which are expressions

/// A place where the value is a mapping or a sequence: the path of the definition in the schema and the source
/// which has the placeholder @@ at the place.
fn whole_values() -> Vec<(&'static str, String)> {
    let j = PROBE_JOBS;
    vec![
        (
            "jobs.*.strategy",
            "on: push\njobs:\n  a:\n    runs-on: x\n    strategy: @@\n    steps:\n      - run: x\n".into(),
        ),
        (
            "jobs.*.container",
            "on: push\njobs:\n  a:\n    runs-on: x\n    container: @@\n    steps:\n      - run: x\n".into(),
        ),
        (
            "jobs.*.services",
            "on: push\njobs:\n  a:\n    runs-on: x\n    services: @@\n    steps:\n      - run: x\n".into(),
        ),
        (
            "jobs.*.environment",
            "on: push\njobs:\n  a:\n    runs-on: x\n    environment: @@\n    steps:\n      - run: x\n".into(),
        ),
        (
            "jobs.*.concurrency",
            "on: push\njobs:\n  a:\n    runs-on: x\n    concurrency: @@\n    steps:\n      - run: x\n".into(),
        ),
        ("concurrency", format!("on: push\nconcurrency: @@\n{j}")),
        ("jobs.*.env", "on: push\njobs:\n  a:\n    runs-on: x\n    env: @@\n    steps:\n      - run: x\n".into()),
        ("env", format!("on: push\nenv: @@\n{j}")),
        (
            "jobs.*.defaults.run",
            "on: push\njobs:\n  a:\n    runs-on: x\n    defaults:\n      run: @@\n    steps:\n      - run: x\n".into(),
        ),
        (
            "jobs.*.snapshot",
            "on: push\njobs:\n  a:\n    runs-on: x\n    snapshot: @@\n    steps:\n      - run: x\n".into(),
        ),
        ("jobs.*.runs-on", "on: push\njobs:\n  a:\n    runs-on: @@\n    steps:\n      - run: x\n".into()),
        (
            "jobs.*.steps.[].with",
            "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: a/b@v1\n        with: @@\n".into(),
        ),
        (
            "jobs.*.steps.[].env",
            "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: x\n        env: @@\n".into(),
        ),
    ]
}

fn check_whole_value_expressions(wf: &Schema, d: &mut Diffs) {
    for (path, src) in whole_values() {
        let area = format!("whole value expression at {path}");
        let segs: Vec<&str> = path.split('.').collect();
        let Some((ctx, _)) = wf.contexts("workflow-root-strict", &segs) else {
            d.add(&area, "the path does not exist in the schema");
            continue;
        };
        let schema_accepts = !ctx.is_empty();
        // Only the errors of the parser say that the value is not accepted
        let errs = parse_workflow_errors(&src.replace("@@", "${{ fromJSON('{}') }}"));
        let have_accepts = errs.is_empty();
        if schema_accepts && !have_accepts {
            d.add(&area, format!("the schema accepts an expression and the parser does not: {}", errs[0].message));
        } else if !schema_accepts && have_accepts {
            d.add(&area, "the parser accepts an expression and the schema does not");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The allowed differences

/// Marks the entries which a pull request that is not merged yet adds or removes. They are not required to exist, so
/// the pull requests can be merged in any order. Remove the prefix, or the entry, when they are in.
const PENDING_PREFIX: &str = "pending: ";

const NEWER_THAN_PIN: &str = "the schema of the runner at the pinned commit is older than the documentation and the schema of the language service (actions/languageservices), which have it";
const NOT_GENERATED: &str = "The table is generated from the docs, which do not list steps there. The runner schema allows it, but nothing says it is available at run time, so it is not added";
const PROJECTS: &str = "Classic Projects is sunset and pull_request_comment is an alias which the docs replace with issue_comment. They are reported as unknown events on purpose";
const PARALLEL_COMPOSITE: &str = "Parallel steps (changelog 2026-06-25) are newer than the pinned schema. It is not known whether a composite action accepts them";
const PARALLEL: &str = "Parallel steps (changelog 2026-06-25) are newer than the pinned schema";
const COMPOSITE_TIMEOUT: &str = "The steps of workflows and of composite actions are read with one list of keys. timeout-minutes in a composite step is reported by its own finding (#186)";
const MERGE_GROUP_BRANCHES: &str = "The docs of the workflow syntax have on.merge_group.branches and branches-ignore. The runner schema has only types";
const INPUT_DEFAULT: &str = "pending: #186 restricts the default of an input to the contexts of input-default-context";

/// The differences between the parser and the schema which are on purpose or known, each with the reason. The key is
/// the text of the difference which the test prints.
const ALLOWED: &[(&str, &str)] = &[
    (r#"activity types of issues: "field_added" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of issues: "field_removed" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of issues: "status_changed" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of issues: "typed" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of issues: "untyped" is only in jactionlint"#, NEWER_THAN_PIN),
    (
        r#"activity types of merge_group: "destroyed" is only in jactionlint"#,
        "pending: #186 removes it. The docs of the workflow trigger and both schemas list only checks_requested; 23f9662c added destroyed from the docs of the webhook",
    ),
    (r#"activity types of pull_request: "demilestoned" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request: "dequeued" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request: "enqueued" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request: "milestoned" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request: "stacked" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request_target: "demilestoned" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request_target: "dequeued" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request_target: "enqueued" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request_target: "milestoned" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"activity types of pull_request_target: "stacked" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"contexts at inputs.*.default of an action: the context "env" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at inputs.*.default of an action: the context "inputs" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at inputs.*.default of an action: the context "needs" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at inputs.*.default of an action: the context "secrets" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at inputs.*.default of an action: the context "steps" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at inputs.*.default of an action: the context "vars" is only in jactionlint"#, INPUT_DEFAULT),
    (r#"contexts at jobs.<job_id>.container.env.<env_id>: the context "steps" is only in the schema"#, NOT_GENERATED),
    (
        r#"contexts at jobs.<job_id>.services.<service_id>.env.<env_id>: the context "steps" is only in the schema"#,
        NOT_GENERATED,
    ),
    (
        r#"contexts at outputs.*.value of an action: the function "hashfiles" is only in jactionlint"#,
        "A composite action is checked with the table of the steps of a workflow, which has more contexts than the schema of the runner. It is not documented what the runner passes on, so the findings would be guesses (compositeContexts)",
    ),
    (r#"events: "project" is only in the schema"#, PROJECTS),
    (r#"events: "project_card" is only in the schema"#, PROJECTS),
    (r#"events: "project_column" is only in the schema"#, PROJECTS),
    (r#"events: "pull_request_comment" is only in the schema"#, PROJECTS),
    (r#"keys of action composite run step: "background" is only in the parser"#, PARALLEL_COMPOSITE),
    (r#"keys of action composite run step: "timeout-minutes" is only in the parser"#, COMPOSITE_TIMEOUT),
    (r#"keys of action composite uses step: "background" is only in the parser"#, PARALLEL_COMPOSITE),
    (r#"keys of action composite uses step: "timeout-minutes" is only in the parser"#, COMPOSITE_TIMEOUT),
    (r#"keys of action runs: "plugin" is only in the schema"#, "plugin-runs is for the internal actions of GitHub"),
    (r#"keys of concurrency: "queue" is only in the parser"#, NEWER_THAN_PIN),
    (r#"keys of environment: "deployment" is only in the parser"#, NEWER_THAN_PIN),
    (r#"keys of job: "cache-mode" is only in the parser"#, NEWER_THAN_PIN),
    (r#"keys of run step: "background" is only in the parser"#, PARALLEL),
    (r#"keys of schedule entry: "timezone" is only in the parser"#, NEWER_THAN_PIN),
    (r#"keys of the event merge_group: "branches" is only in the parser"#, MERGE_GROUP_BRANCHES),
    (r#"keys of the event merge_group: "branches-ignore" is only in the parser"#, MERGE_GROUP_BRANCHES),
    (r#"keys of uses step: "background" is only in the parser"#, PARALLEL),
    (r#"keys of workflow: "cache-mode" is only in the parser"#, NEWER_THAN_PIN),
    (r#"permissions: the scope "drives" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"permissions: the scope "code-quality" is only in jactionlint"#, NEWER_THAN_PIN),
    (r#"permissions: the scope "copilot-requests" is only in jactionlint"#, NEWER_THAN_PIN),
];

#[test]
fn schema_conformance() {
    let wf = load_schema("workflow-v1.0.json");
    let act = load_schema("action_yaml.json");
    assert!(
        wf.defs.len() >= 100 && act.defs.len() >= 10,
        "the schemas are too small: {} and {} definitions",
        wf.defs.len(),
        act.defs.len()
    );

    let mut d = Diffs::default();
    check_mapping_keys(&wf, &act, &mut d);
    check_events(&wf, &mut d);
    check_permissions(&wf, &mut d);
    check_availability(&wf, &act, &mut d);
    check_whole_value_expressions(&wf, &mut d);

    let diffs: BTreeSet<String> = d.0.into_iter().collect();
    let allowed: BTreeMap<&str, &str> = ALLOWED.iter().copied().collect();
    let mut errors = vec![];
    for diff in &diffs {
        if !allowed.contains_key(diff.as_str()) {
            errors.push(format!(
                "the parser and the schema of the runner differ:\n\t{diff}\nFix the parser, or explain the difference in ALLOWED (crates/jactionlint/tests/schema_conformance.rs)"
            ));
        }
    }
    for (diff, reason) in &allowed {
        if reason.is_empty() {
            errors.push(format!("the allowed difference needs a reason: {diff}"));
        }
        if !diffs.contains(*diff) && !reason.starts_with(PENDING_PREFIX) {
            errors.push(format!("the allowed difference does not exist any more, remove it from ALLOWED:\n\t{diff}"));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

/// `TestSchemaPinIsConsistent`: testdata/schema/runner/COMMIT holds one full commit hash.
#[test]
fn schema_pin_is_consistent() {
    let b = std::fs::read_to_string(root().join("testdata/schema/runner/COMMIT")).unwrap();
    assert!(
        regex::Regex::new(r"^[0-9a-f]{40}\n$").unwrap().is_match(&b),
        "testdata/schema/runner/COMMIT must hold one full commit hash: {b:?}"
    );
}
