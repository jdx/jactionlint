use super::*;
use serde_json::Value;
use std::collections::BTreeSet;

const GOLDEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/facts/expected.json");

// The document of TestExportFactsGolden reads into the types and is written back byte for byte, so that the types
// have every field of v2, in its order, and marshal writes what Go writes.
#[test]
fn golden_document_round_trips() {
    let want = std::fs::read_to_string(GOLDEN).unwrap().replace("\r\n", "\n");
    let facts: Facts = serde_json::from_str(&want).unwrap();
    assert_eq!(facts.version, FACTS_VERSION);
    assert!(!facts.workflows.is_empty() && !facts.actions.is_empty() && !facts.calls.is_empty());
    let have = facts.marshal();
    if have != want {
        let line = have.lines().zip(want.lines()).position(|(a, b)| a != b).map_or(0, |i| i + 1);
        panic!("the facts differ from {GOLDEN} at line {line}");
    }
}

#[test]
fn marshal_escapes_as_go() {
    let facts = Facts { tool: "a<b>&c\u{8}\u{c}\n\r\t\u{1}\u{7f}\u{2028}\u{2029}é\"\\".into(), ..Facts::default() };
    let doc = facts.marshal();
    // The output of encoding/json for the same string
    let want = r#""tool": "a\u003cb\u003e\u0026c\b\f\n\r\t\u0001"#.to_string() + "\u{7f}" + r#"\u2028\u2029é\"\\","#;
    assert!(doc.contains(&want), "{doc}");
    assert!(doc.contains("\"workflows\": [],\n"), "{doc}");
    assert!(doc.ends_with("}\n"));
}

#[test]
fn floats_as_go() {
    // The output of encoding/json for the same numbers
    for (f, want) in [
        (0.0, "0"),
        (-0.0, "-0"),
        (30.0, "30"),
        (1.5, "1.5"),
        (1e21, "1e+21"),
        (-2e21, "-2e+21"),
        (1e20, "100000000000000000000"),
        (1.5e-7, "1.5e-7"),
        (-1.5e-7, "-1.5e-7"),
        (1e-6, "0.000001"),
        (123456789.125, "123456789.125"),
        (1e100, "1e+100"),
        (5e-324, "5e-324"),
        // Exactly halfway between two shortest decimals: strconv keeps the even digit, Rust would round up.
        (f64::from_bits(4834896754337641385), "1759488449117418.2"),
        (f64::from_bits(4820175442989259876), "182107541568739.12"),
        (-f64::from_bits(4816111108291878568), "-97917285315450.62"),
    ] {
        assert_eq!(go_json_float(f), want, "{f}");
    }
}

// A number reads back to the same f64 that Go wrote, so a document survives a round trip. Without the
// float_roundtrip feature serde_json rounds the significand before scaling and reads 1.8743385462724271.
#[test]
fn numbers_read_exactly() {
    for text in ["1.8743385462724274", "0.1", "30", "1.5e-7", "5e-324", "1759488449117418.2", "1e+21"] {
        let doc = format!(r#"{{"value": {text}}}"#);
        let n: NumberFact = serde_json::from_str(&doc).unwrap();
        assert_eq!(n.value, text.parse::<f64>().unwrap(), "{text}");
        assert_eq!(go_json_float(n.value), text, "{text}");
    }
}

#[test]
fn schema_is_the_one_of_v2() {
    let schema: Value = serde_json::from_str(FACTS_SCHEMA).unwrap();
    assert_eq!(schema["$id"], FACTS_SCHEMA_URL);
    assert!(FACTS_SCHEMA.ends_with("}\n"));
    // The committed copy in schema/ is the same document
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/jactionlint-facts.json"));
    assert_eq!(committed.unwrap().replace("\r\n", "\n"), FACTS_SCHEMA);
}

fn loc() -> Option<Location> {
    Some(Location { line: 1, column: 2 })
}

fn sf() -> StringFact {
    StringFact { value: "v".into(), dynamic: true, location: loc() }
}

fn strs() -> Vec<String> {
    vec!["x".into()]
}

fn map() -> BTreeMap<String, String> {
    BTreeMap::from([("contents".into(), "read".into())])
}

fn input() -> InputFact {
    InputFact { name: "n".into(), value: "v".into(), dynamic: true, location: loc() }
}

fn number() -> NumberFact {
    NumberFact { value: 1.0, dynamic: true, expression: "e".into(), location: loc() }
}

fn event() -> EventFacts {
    EventFacts {
        name: "push".into(),
        location: loc(),
        types: strs(),
        filters: BTreeMap::from([("branches".into(), strs())]),
        schedules: strs(),
        inputs: strs(),
    }
}

fn permissions() -> PermissionFacts {
    PermissionFacts { declared: true, scopes: map(), location: loc() }
}

fn effective() -> EffectivePermissions {
    EffectivePermissions { source: "job".into(), scopes: map() }
}

fn concurrency() -> ConcurrencyFacts {
    ConcurrencyFacts {
        form: "mapping".into(),
        group: Some(sf()),
        cancel_in_progress: "true".into(),
        queue: "q".into(),
        location: loc(),
    }
}

fn uses() -> UsesFacts {
    UsesFacts {
        raw: "o/r@v1".into(),
        kind: "action".into(),
        dynamic: true,
        repository: "o/r".into(),
        git_ref: "v1".into(),
        ref_kind: "semver-tag".into(),
        path: "./p".into(),
    }
}

fn step() -> StepFacts {
    StepFacts {
        index: 1,
        location: loc(),
        id: "s".into(),
        name: Some(sf()),
        kind: "action".into(),
        if_cond: Some("c".into()),
        shell: Some(sf()),
        uses: Some(uses()),
        inputs: vec![input()],
        inputs_dynamic: true,
    }
}

fn job() -> JobFacts {
    JobFacts {
        id: "j".into(),
        location: loc(),
        name: Some(sf()),
        needs: strs(),
        runs_on: strs(),
        runs_on_dynamic: true,
        permissions: permissions(),
        effective_permissions: effective(),
        concurrency: Some(concurrency()),
        environment: Some(sf()),
        timeout_minutes: Some(number()),
        cache_mode: Some(sf()),
        if_cond: Some("c".into()),
        uses: Some(JobUsesFacts { uses: uses(), secrets_inherit: true, secrets: strs(), inputs: vec![input()] }),
        steps: vec![step()],
    }
}

fn called_by() -> CalledByFacts {
    CalledByFacts { callers: strs(), events: strs(), known: true }
}

fn workflow() -> WorkflowFacts {
    WorkflowFacts {
        path: "w".into(),
        parsed: true,
        syntax_errors: 1,
        name: Some(sf()),
        events: vec![event()],
        callable: true,
        called_by: Some(called_by()),
        permissions: permissions(),
        concurrency: Some(concurrency()),
        cache_mode: Some(sf()),
        jobs: vec![job()],
    }
}

fn caller() -> ActionCallerFacts {
    ActionCallerFacts { workflow: "w".into(), via: strs(), events: strs(), inputs: vec![input()] }
}

fn action() -> ActionFacts {
    ActionFacts {
        path: "a".into(),
        parsed: true,
        syntax_errors: 1,
        name: Some(sf()),
        using: "node24".into(),
        inputs: strs(),
        called_by: Some(ActionCalledByFacts { known: true, callers: vec![caller()] }),
        steps: vec![step()],
    }
}

fn call() -> CallFacts {
    CallFacts {
        kind: "action".into(),
        from: "f".into(),
        job: "j".into(),
        step: Some(0),
        location: loc(),
        to: "t".into(),
        permissions: Some(effective()),
        events: strs(),
    }
}

fn keys(v: impl Serialize) -> BTreeSet<String> {
    match serde_json::to_value(v).unwrap() {
        Value::Object(m) => m.keys().cloned().collect(),
        v => panic!("not an object: {v}"),
    }
}

fn names(v: &Value) -> BTreeSet<String> {
    match v {
        Value::Object(m) => m.keys().cloned().collect(),
        Value::Array(a) => a.iter().map(|s| s.as_str().unwrap().to_string()).collect(),
        Value::Null => BTreeSet::new(),
        v => panic!("unexpected {v}"),
    }
}

// TestFactsSchemaMatchesTypes: every field is a property of the schema, and a field is required exactly when it is
// always written. A value with every field set has all the properties; the default value has the required ones.
#[test]
fn schema_matches_types() {
    let schema: Value = serde_json::from_str(FACTS_SCHEMA).unwrap();
    let check = |name: &str, def: &Value, full: BTreeSet<String>, empty: BTreeSet<String>| {
        assert_eq!(full, names(&def["properties"]), "{name}: the fields are not the properties of the schema");
        assert_eq!(empty, names(&def["required"]), "{name}: the fields always written are not the required ones");
    };
    let facts = Facts {
        version: 1,
        tool: "jactionlint".into(),
        tool_version: "test".into(),
        workflows: vec![workflow()],
        actions: vec![action()],
        calls: vec![call()],
    };
    check("facts", &schema, keys(facts), keys(Facts::default()));
    let defs = &schema["definitions"];
    let cases = [
        ("location", keys(loc()), keys(Location::default())),
        ("stringFact", keys(sf()), keys(StringFact::default())),
        ("numberFact", keys(number()), keys(NumberFact::default())),
        ("inputFact", keys(input()), keys(InputFact::default())),
        ("event", keys(event()), keys(EventFacts::default())),
        ("permissions", keys(permissions()), keys(PermissionFacts::default())),
        ("effectivePermissions", keys(effective()), keys(EffectivePermissions::default())),
        ("concurrency", keys(concurrency()), keys(ConcurrencyFacts::default())),
        ("uses", keys(uses()), keys(UsesFacts::default())),
        ("step", keys(step()), keys(StepFacts::default())),
        ("job", keys(job()), keys(JobFacts::default())),
        ("calledBy", keys(called_by()), keys(CalledByFacts::default())),
        ("workflow", keys(workflow()), keys(WorkflowFacts::default())),
        ("actionCaller", keys(caller()), keys(ActionCallerFacts::default())),
        ("call", keys(call()), keys(CallFacts::default())),
        ("action", keys(action()), keys(ActionFacts::default())),
    ];
    let mut seen = BTreeSet::new();
    for (name, full, empty) in cases {
        let def = &defs[name];
        assert!(def.is_object(), "no definition {name:?}");
        check(name, def, full, empty);
        seen.insert(name);
    }
    // jobUses is the properties of uses and its own (allOf)
    let job_uses = &defs["jobUses"]["allOf"][1];
    let mut own = keys(JobUsesFacts::default());
    own.retain(|k| !keys(UsesFacts::default()).contains(k));
    assert_eq!(names(&job_uses["required"]), own);
    let mut all = names(&defs["uses"]["properties"]);
    all.extend(names(&job_uses["properties"]));
    let full = JobUsesFacts { uses: uses(), secrets_inherit: true, secrets: strs(), inputs: vec![input()] };
    assert_eq!(keys(full), all);
    seen.insert("jobUses");
    assert_eq!(seen, names(defs).iter().map(String::as_str).collect(), "a definition has no type");
}
