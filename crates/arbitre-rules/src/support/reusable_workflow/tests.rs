//! The tests of reusable_workflow_test.go.

use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn testdir() -> String {
    gopath::clean(&format!("{}/../../testdata/reusable_workflow_metadata", env!("CARGO_MANIFEST_DIR")))
}

/// A directory of its own for a test (`t.TempDir`), removed when it is dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "arbitre-reusable-workflow-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }

    fn write(&self, name: &str, body: &str) {
        let p = self.0.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn input(name: &str, required: bool, ty: ExprType) -> ReusableWorkflowMetadataInput {
    ReusableWorkflowMetadataInput { name: name.into(), required, ty }
}

fn secret(name: &str, required: bool) -> ReusableWorkflowMetadataSecret {
    ReusableWorkflowMetadataSecret { name: name.into(), required }
}

fn output(name: &str) -> ReusableWorkflowMetadataOutput {
    ReusableWorkflowMetadataOutput { name: name.into() }
}

fn meta(
    inputs: &[ReusableWorkflowMetadataInput],
    outputs: &[&str],
    secrets: &[ReusableWorkflowMetadataSecret],
) -> ReusableWorkflowMetadata {
    ReusableWorkflowMetadata {
        inputs: inputs.iter().map(|i| (go_to_lower(&i.name), i.clone())).collect(),
        outputs: outputs.iter().map(|o| (go_to_lower(o), output(o))).collect(),
        secrets: secrets.iter().map(|s| (go_to_lower(&s.name), s.clone())).collect(),
        job_permissions: IndexMap::new(),
        has_concurrency: false,
    }
}

/// `testReusableWorkflowWantedMetadata`.
fn wanted() -> ReusableWorkflowMetadata {
    let mut m = meta(
        &[input("input1", false, ExprType::String), input("input2", true, ExprType::Bool)],
        &["output1"],
        &[secret("secret1", false), secret("secret2", true)],
    );
    m.job_permissions.insert("test".into(), None);
    m
}

fn parse(src: &str) -> Result<ReusableWorkflowMetadata, String> {
    parse_reusable_workflow_metadata(src.as_bytes())
}

#[test]
fn unmarshal_ok() {
    let (s, n, b, a) = (ExprType::String, ExprType::Number, ExprType::Bool, ExprType::Any);
    let cases: Vec<(&str, ReusableWorkflowMetadata)> = vec![
        (
            "on:\n  workflow_call:\n    inputs:\n      i:\n        type: string\n    outputs:\n      o:\n        value: foo\n    secrets:\n      x:\n",
            meta(&[input("i", false, s.clone())], &["o"], &[secret("x", false)]),
        ),
        ("on:\n  workflow_call:\n", meta(&[], &[], &[])),
        ("on:\n  workflow_call:\n    inputs:\n    outputs:\n    secrets:\n", meta(&[], &[], &[])),
        (
            "on:\n  workflow_call:\n    inputs:\n      a:\n        type: string\n      b:\n        type: number\n      c:\n        type: boolean\n      d:\n      e:\n        type: string\n        required: false\n      f:\n        type: string\n        required: true\n      g:\n        type: string\n        default: abc\n      h:\n        type: string\n        default: abc\n        required: true\n      i:\n        required: true\n",
            meta(
                &[
                    input("a", false, s.clone()),
                    input("b", false, n.clone()),
                    input("c", false, b.clone()),
                    input("d", false, a.clone()),
                    input("e", false, s.clone()),
                    input("f", true, s.clone()),
                    input("g", false, s.clone()),
                    input("h", false, s.clone()),
                    input("i", true, a.clone()),
                ],
                &[],
                &[],
            ),
        ),
        (
            "on:\n  workflow_call:\n    secrets:\n      x:\n      y:\n        required: false\n      z:\n        required: true\n",
            meta(&[], &[], &[secret("x", false), secret("y", false), secret("z", true)]),
        ),
        ("on: workflow_call\n", meta(&[], &[], &[])),
        ("on: [workflow_call]\n", meta(&[], &[], &[])),
        ("on: [pull_request, workflow_call, push]\n", meta(&[], &[], &[])),
        (
            "on:\n  workflow_call:\n    inputs:\n      MY_INPUT1:\n        type: string\n      MY_INPUT2:\n        type: number\n    outputs:\n      MY_OUTPUT1:\n        value: foo\n      MY_OUTPUT2:\n        value: foo\n    secrets:\n      MY_SECRET1:\n      MY_SECRET2:\n        required: true\n",
            meta(
                &[input("MY_INPUT1", false, s.clone()), input("MY_INPUT2", false, n.clone())],
                &["MY_OUTPUT1", "MY_OUTPUT2"],
                &[secret("MY_SECRET1", false), secret("MY_SECRET2", true)],
            ),
        ),
        // Found with the Go code: what yaml.v4 accepts
        (
            "on: {WORKFLOW_CALL: {secrets: {a: {required: yes}}, outputs: {X: {value: 1}}}}\n",
            meta(&[], &["X"], &[secret("a", true)]),
        ),
        ("on: {workflow_call: {inputs: {a: {default: 1, type: number}}}}\n", meta(&[input("a", false, n)], &[], &[])),
    ];
    for (src, want) in cases {
        assert_eq!(parse(src).unwrap(), want, "{src}");
    }
}

#[test]
fn unmarshal_errors() {
    for (src, want) in [
        ("hello: world", "\"on:\" is not found"),
        ("", "\"on:\" is not found"),
        ("on: push\n", "\"workflow_call\" event trigger is not found in \"on:\" at line 1, column 5"),
        ("on: [push, pull_request]\n", "\"workflow_call\" event trigger is not found in \"on:\" at line 1, column 5"),
        ("on: []\n", "\"workflow_call\" event trigger is not found in \"on:\" at line 1, column 5"),
        (
            "on:\n  push:\n  pull_request:\n",
            "\"workflow_call\" event trigger is not found in \"on:\" at line 2, column 3",
        ),
        ("on: {}\n", "\"workflow_call\" event trigger is not found in \"on:\" at line 1, column 5"),
        ("on:\n", "\"workflow_call\" event trigger is not found in \"on:\" at line 1, column 4"),
        // The messages of the Go code
        (
            "on:\n  workflow_call: foo\n",
            "yaml: construct errors: line 2: cannot construct !!str `foo` into arbitre.ReusableWorkflowMetadata",
        ),
        (
            "on:\n  workflow_call:\n    inputs:\n      a: {required: x, type: [1]}\n      b: {required: y}\n",
            "yaml: construct errors: line 4: cannot construct !!str `x` into bool; line 4: cannot construct !!seq into string",
        ),
        (
            "on:\n  workflow_call: []\n",
            "yaml: construct errors: line 2: cannot construct !!seq into arbitre.ReusableWorkflowMetadata",
        ),
        (
            "on:\n  workflow_call:\n    secrets: [a]\n    outputs: x\n",
            "yaml: construct errors: line 3: yaml: on.workflow_call.secrets must be mapping node but sequence node was found at line 3, column 14; line 4: yaml: on.workflow_call.outputs must be mapping node but scalar node was found at line 4, column 14",
        ),
        (
            "on: {workflow_call: {inputs: {a: {required: true, required: false}}}}\n",
            "yaml: construct errors: line 1: mapping key \"required\" already defined at line 1",
        ),
        (
            "on: {workflow_call: {}}\non: push\n",
            "yaml: construct errors: line 2: mapping key \"on\" already defined at line 1",
        ),
        ("- a\n", "yaml: construct errors: line 1: cannot construct !!seq into arbitre.workflow"),
        (
            "on: {workflow_call: {inputs: {a: {type: 2021-01-01}}}}\n",
            "yaml: construct errors: line 1: cannot construct !!timestamp `2021-01-01` into string",
        ),
        (
            "on: {workflow_call: {secrets: {a: {name: [1]}}}}\n",
            "yaml: construct errors: line 1: cannot construct !!seq into string",
        ),
        (
            "on: {workflow_call: {inputs: {a: [1]}}}\n",
            "yaml: construct errors: line 1: cannot construct !!seq into arbitre.metadata",
        ),
    ] {
        assert_eq!(parse(src).unwrap_err(), want, "{src}");
    }
}

/// A merge (`<<`) which is not a mapping stops the decode it is in: the whole file, or the `Decode` of an input or
/// of the secrets, whose error yaml.v4 reports at their node with the other errors. The messages are taken from v2.
#[test]
fn unmarshal_merge_errors() {
    let merge = |l: usize, c: usize| {
        format!(
            "go-yaml load error in constructor at L{l}.C{c}: map merge requires map or sequence of maps as the value"
        )
    };
    for (src, want) in [
        ("<<: 1\non:\n  workflow_call:\n", merge(1, 5)),
        ("on:\n  workflow_call:\n    <<: 9\n    inputs:\n      x:\n        <<: 1\n", merge(3, 9)),
        (
            "on:\n  workflow_call:\n    inputs:\n      x:\n        <<: 1\n        type: string\n",
            format!("yaml: construct errors: line 5: {}", merge(5, 13)),
        ),
        (
            "on:\n  workflow_call:\n    outputs: 3\n    inputs:\n      x:\n        <<: [{required: abc}, 3]\n",
            format!(
                "yaml: construct errors: line 3: yaml: on.workflow_call.outputs must be mapping node but scalar node \
                 was found at line 3, column 14; line 6: {}",
                merge(6, 31)
            ),
        ),
        (
            "on:\n  workflow_call:\n    inputs:\n      x:\n        required: abc\n    secrets:\n      s:\n        \
             required: [1]\n        <<: 2\n",
            format!("yaml: construct errors: line 5: cannot construct !!str `abc` into bool; line 7: {}", merge(9, 13)),
        ),
    ] {
        assert_eq!(parse(src).unwrap_err(), want, "{src}");
    }
}

#[test]
fn unmarshal_job_permissions() {
    let m = parse("on: {workflow_call: {}}\njobs: {a: {x: 1, x: 2}, b: [1]}\n").unwrap();
    assert_eq!(m.job_permissions, IndexMap::from([("a".to_string(), None)]));
    let m = parse("on: {workflow_call: {}}\npermissions: {a: [x], C: Write}\njobs:\n  A: {}\n  b: {permissions: }\n")
        .unwrap();
    let wp = ReusableWorkflowPermissions {
        scopes: IndexMap::from([("a".to_string(), String::new()), ("c".to_string(), "write".to_string())]),
        ..Default::default()
    };
    assert_eq!(m.job_permissions, IndexMap::from([("A".to_string(), Some(wp)), ("b".to_string(), None)]));
}

/// v2 reads the jobs from the nodes as they are written: an alias node, as `jobs:` or as a job, has no content, so its
/// jobs are not compared. The results are taken from v2.
#[test]
fn unmarshal_aliased_jobs() {
    let all = |a: &str| Some(ReusableWorkflowPermissions { all: a.into(), ..Default::default() });
    let scopes = |kv: &[(&str, &str)]| {
        Some(ReusableWorkflowPermissions {
            scopes: kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        })
    };
    let jobs = |src: &str| parse(src).unwrap().job_permissions.into_iter().collect::<Vec<_>>();
    assert_eq!(
        jobs(
            "on: workflow_call\npermissions: read-all\njobs:\n  a: &j\n    runs-on: x\n    permissions:\n      contents: write\n  b: *j\n  c:\n    runs-on: y\n"
        ),
        [("a".to_string(), scopes(&[("contents", "write")])), ("c".to_string(), all("read-all"))]
    );
    assert_eq!(
        jobs("x: &jobs\n  a:\n    runs-on: x\n    permissions: write-all\non: workflow_call\njobs: *jobs\n"),
        []
    );
    assert_eq!(
        jobs(
            "x: &b\n  a:\n    permissions: write-all\non: workflow_call\njobs:\n  <<: *b\n  c:\n    permissions: {}\n"
        ),
        [("c".to_string(), scopes(&[]))]
    );
    // A mapping written in place is read, under a merge key too
    assert_eq!(
        jobs(
            "on: workflow_call\njobs:\n  <<: &base\n    a:\n      permissions: write-all\n  b:\n    permissions: {}\n"
        ),
        [("<<".to_string(), None), ("b".to_string(), scopes(&[]))]
    );
    assert_eq!(
        jobs("x: &b\n  jobs:\n    a:\n      permissions: write-all\non: workflow_call\n<<: *b\n"),
        [("a".to_string(), all("write-all"))]
    );
    // A recursive alias is an alias node as well
    assert_eq!(
        jobs("on: workflow_call\njobs: &j\n  a: *j\n  b: {permissions: read-all}\n"),
        [("b".to_string(), all("read-all"))]
    );
}

/// v2 compares the trigger names under `on:` as they are written, where an alias is a node whose value is the name of
/// its anchor, not the value of the node it stands for. The results are taken from v2.
#[test]
fn unmarshal_aliased_triggers() {
    let not_found =
        |line: usize| format!("\"workflow_call\" event trigger is not found in \"on:\" at line {line}, column 5");
    let inputs = |src: &str| parse(src).map(|m| m.inputs.keys().cloned().collect::<Vec<_>>());
    assert_eq!(inputs("x: &ev workflow_call\non: [*ev]\n"), Err(not_found(2)));
    assert_eq!(inputs("x: &workflow_call push\non: [*workflow_call]\n"), Ok(vec![]));
    assert_eq!(inputs("x: &ev workflow_call\non: {*ev : {}}\n"), Err(not_found(2)));
    assert_eq!(
        inputs("x: &workflow_call push\non:\n  *workflow_call :\n    inputs:\n      a: {type: string}\n"),
        Ok(vec!["a".to_string()])
    );
    // The anchor is in an earlier item
    assert_eq!(inputs("on: [{a: &w workflow_call}, *w]\n"), Err(not_found(1)));
    // A recursive alias
    assert_eq!(inputs("on: &workflow_call [*workflow_call]\n"), Ok(vec![]));
    // The node with the anchor is read as written
    assert_eq!(inputs("on: [&w workflow_call, *w]\n"), Ok(vec![]));
    assert_eq!(inputs("on: [push, &w workflow_call]\n"), Ok(vec![]));
    assert_eq!(inputs("on: {&w workflow_call : {}, x: *w}\n"), Ok(vec![]));
}

/// v2 reads the names of the jobs, permission scopes, inputs, secrets and outputs from the keys as they are written:
/// an aliased key is the name of its anchor, and a key with an anchor is its own value, also as the first key of a
/// block mapping, which starts where the mapping does. The results are taken from v2.
#[test]
fn unmarshal_aliased_keys() {
    let inputs = |src: &str| parse(src).map(|m| m.inputs.keys().cloned().collect::<Vec<_>>());
    assert_eq!(inputs("on:\n  &w workflow_call:\n    inputs:\n      a: {type: string}\n"), Ok(vec!["a".to_string()]));
    let m = parse(
        "x: &k b\non:\n  workflow_call:\n    inputs:\n      &a x: {type: string}\n      *k : {}\n    secrets:\n      *k : {}\n      &s y: {}\n    outputs:\n      *k : {}\n      &o z: {}\npermissions:\n  &p contents: read\n  *k : write\njobs:\n  &j j1:\n    &pp permissions: read-all\n  *k :\n    *pp : write-all\n  j3:\n    runs-on: x\n",
    )
    .unwrap();
    let names = |v: Vec<(&String, &str)>| v.into_iter().map(|(k, n)| format!("{k}={n}")).collect::<Vec<_>>();
    assert_eq!(names(m.inputs.iter().map(|(k, v)| (k, v.name.as_str())).collect()), ["x=x", "k=k"]);
    assert_eq!(names(m.secrets.iter().map(|(k, v)| (k, v.name.as_str())).collect()), ["k=k", "y=y"]);
    assert_eq!(names(m.outputs.iter().map(|(k, v)| (k, v.name.as_str())).collect()), ["k=k", "z=z"]);
    let wp = Some(ReusableWorkflowPermissions {
        scopes: [("contents", "read"), ("k", "write")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    });
    let all = Some(ReusableWorkflowPermissions { all: "read-all".into(), ..Default::default() });
    assert_eq!(
        m.job_permissions.into_iter().collect::<Vec<_>>(),
        [("j1".to_string(), all), ("k".to_string(), wp.clone()), ("j3".to_string(), wp)]
    );
}

/// The definitions of the inputs follow a recursive alias as yaml.v4 does. The results are taken from v2.
#[test]
fn unmarshal_recursive_aliases() {
    let m = parse("on: &w\n  workflow_call:\n    inputs:\n      a: {<<: *w}\n").unwrap();
    assert_eq!(m.inputs.keys().collect::<Vec<_>>(), ["a"]);
    assert_eq!(
        parse("on:\n  workflow_call:\n    inputs: &i\n      a: {type: [*i]}\n").unwrap_err(),
        "yaml: construct errors: line 4: cannot construct !!seq into string"
    );
}

/// A recursive alias used as the inputs, secrets, outputs or permissions is followed to the node of its anchor, which
/// contains it, as yaml.v4 and the permissions decoding of v2 do. The results are taken from v2.
#[test]
fn unmarshal_recursive_alias_sections() {
    let names = |v: Vec<String>| v;
    let m = parse("on:\n  workflow_call: &w\n    inputs: *w\n    secrets: {s: {required: true}}\n").unwrap();
    assert_eq!(names(m.inputs.keys().cloned().collect()), ["inputs", "secrets"]);
    assert!(m.inputs.values().all(|i| !i.required && i.ty == ExprType::Any));
    let m = parse(
        "on:\n  workflow_call: &w\n    inputs:\n      a: {type: string, required: true}\n    secrets: *w\n    outputs: *w\n",
    )
    .unwrap();
    assert_eq!(names(m.inputs.keys().cloned().collect()), ["a"]);
    assert!(m.inputs["a"].required);
    assert_eq!(names(m.secrets.keys().cloned().collect()), ["inputs", "secrets", "outputs"]);
    assert!(m.secrets.values().all(|s| !s.required));
    assert_eq!(names(m.outputs.keys().cloned().collect()), ["inputs", "secrets", "outputs"]);
    let m = parse("on: &o\n  workflow_call:\n    inputs: *o\n").unwrap();
    assert_eq!(names(m.inputs.keys().cloned().collect()), ["workflow_call"]);
    assert_eq!(
        parse("on:\n  workflow_call: &w\n    inputs:\n      x:\n        type: *w\n").unwrap_err(),
        "yaml: construct errors: line 2: cannot construct !!map into string"
    );

    let scopes = |kv: &[(&str, &str)]| {
        Some(ReusableWorkflowPermissions {
            scopes: kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        })
    };
    let perms = |src: &str| parse(src).unwrap().job_permissions.into_iter().collect::<Vec<_>>();
    assert_eq!(
        perms("&r\non: workflow_call\npermissions: *r\njobs:\n  j:\n    runs-on: x\n"),
        [("j".to_string(), scopes(&[("on", "workflow_call"), ("permissions", ""), ("jobs", "")]))]
    );
    assert_eq!(
        perms("on: workflow_call\njobs:\n  j: &j\n    runs-on: x\n    permissions: *j\n"),
        [("j".to_string(), scopes(&[("runs-on", "x"), ("permissions", "")]))]
    );
    assert_eq!(
        perms("on: workflow_call\npermissions: &p\n  contents: *p\n  *p : read\njobs:\n  j:\n    runs-on: x\n"),
        [("j".to_string(), scopes(&[("contents", ""), ("p", "read")]))]
    );
}

#[test]
fn metadata_permissions() {
    let c = LocalReusableWorkflowCache::new(&testdir(), "", None);
    let m = c.find_metadata("./permissions.yaml").unwrap().unwrap();
    let scopes = |kv: &[(&str, &str)]| ReusableWorkflowPermissions {
        scopes: kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    };
    let want: IndexMap<String, Option<ReusableWorkflowPermissions>> = [
        ("inherits", scopes(&[("contents", "read")])),
        ("override", scopes(&[("pull-requests", "write")])),
        ("empty", scopes(&[])),
        ("all-read", ReusableWorkflowPermissions { all: "read-all".into(), ..Default::default() }),
        ("anchor", scopes(&[("contents", "write")])),
        ("alias", scopes(&[("contents", "write")])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), Some(v)))
    .collect();
    assert_eq!(m.job_permissions, want);
}

#[test]
fn find_metadata_ok() {
    let c = LocalReusableWorkflowCache::new(&testdir(), "", None);
    let m = c.find_metadata("./ok.yaml").unwrap().unwrap();
    assert_eq!(*m, wanted());
    let m2 = c.find_metadata("./ok.yaml").unwrap().unwrap();
    assert!(Arc::ptr_eq(&m, &m2), "metadata is not cached");
}

#[test]
fn find_metadata_error() {
    let dir = testdir();
    for (spec, want) in [
        (
            "./broken.yaml",
            "error while parsing reusable workflow \"./broken.yaml\": yaml: construct errors: line 3: yaml: on.workflow_call.outputs must be mapping node but scalar node was found at line 3, column 14".to_string(),
        ),
        (
            "./no_hook.yaml",
            "error while parsing reusable workflow \"./no_hook.yaml\": \"workflow_call\" event trigger is not found in \"on:\" at line 1, column 5".to_string(),
        ),
        ("./no_on.yaml", "error while parsing reusable workflow \"./no_on.yaml\": \"on:\" is not found".to_string()),
        (
            "./this-workflow-does-not-exist.yaml",
            // The file is joined to the root with the separator of the platform (filepath.Join)
            format!(
                "could not read reusable workflow file for \"./this-workflow-does-not-exist.yaml\": open {}: no such file or directory",
                gopath::join(&[&dir, "this-workflow-does-not-exist.yaml"])
            ),
        ),
        (
            "./broken_inputs.yaml",
            "error while parsing reusable workflow \"./broken_inputs.yaml\": yaml: construct errors: line 4: cannot construct !!str `validat...` into arbitre.metadata".to_string(),
        ),
        (
            "./broken_secrets.yaml",
            "error while parsing reusable workflow \"./broken_secrets.yaml\": yaml: construct errors: line 4: cannot construct !!str `my secret` into arbitre.ReusableWorkflowMetadataSecret".to_string(),
        ),
    ] {
        let c = LocalReusableWorkflowCache::new(&dir, "", None);
        assert_eq!(c.find_metadata(spec).unwrap_err(), want, "{spec}");
        // Finding it again fails the same way: every call of the workflow reports it, and the linter keeps one
        assert_eq!(c.find_metadata(spec).unwrap_err(), want, "{spec}");
        assert_eq!(c.read_cache(&canon_local_uses_spec(spec).unwrap()), Some(None), "nil is cached");
    }
}

#[test]
fn find_metadata_skip_parsing() {
    for (c, spec) in [
        (LocalReusableWorkflowCache::null(None), "./ok.yaml"),
        (LocalReusableWorkflowCache::new(&testdir(), "", None), "repo/owner/workflow@main"),
        (LocalReusableWorkflowCache::new(&testdir(), "", None), "./${{ some_expression }}.yaml"),
    ] {
        for _ in 0..2 {
            assert_eq!(c.find_metadata(spec).unwrap(), None, "{spec}");
        }
    }
}

#[test]
fn conv_workflow_path_to_spec() {
    let p = "path/to/project";
    let cwd = "path/to/project/cwd";
    let abs = gopath::abs(p);
    for (root, path, want) in [
        (Some(p.to_string()), "workflow.yaml".to_string(), Some("./cwd/workflow.yaml")),
        (Some(p.to_string()), "dir/workflow.yaml".to_string(), Some("./cwd/dir/workflow.yaml")),
        (Some(p.to_string()), "../dir/workflow.yaml".to_string(), Some("./dir/workflow.yaml")),
        (None, String::new(), None),
        (Some(p.to_string()), "../../project-other/workflow.yaml".to_string(), None),
        (Some(abs.clone()), gopath::abs("path/to/project-other/workflow.yaml"), None),
        (Some("path/to/other-project".to_string()), String::new(), None),
    ] {
        let c = match &root {
            Some(r) => LocalReusableWorkflowCache::new(r, cwd, None),
            None => LocalReusableWorkflowCache::null(None),
        };
        assert_eq!(c.conv_workflow_path_to_spec(&path).as_deref(), want, "{root:?} {path}");
    }
    // the spec is matched with `uses: ./x`, so it has `/` also where Rel gives `\`
    if cfg!(windows) {
        let c = LocalReusableWorkflowCache::new(p, cwd, None);
        assert_eq!(c.conv_workflow_path_to_spec(r"dir\workflow.yaml").as_deref(), Some("./cwd/dir/workflow.yaml"));
    }
}

/// The workflow of the source. An input without a type is an error of the syntax, which the tree keeps.
fn workflow(src: &str) -> Workflow {
    arbitre_workflow::parse(src).0.unwrap()
}

fn write_event(src: &str) -> Arc<ReusableWorkflowMetadata> {
    let cwd = "path/to/project";
    let c = LocalReusableWorkflowCache::new(cwd, cwd, None);
    let w = workflow(src);
    c.write_workflow_call_event("foo/test.yaml", w.find_workflow_call_event().unwrap());
    c.read_cache("./foo/test.yaml").flatten().expect("the event was converted")
}

#[test]
fn metadata_from_ast_inputs() {
    let m = write_event(
        "on:\n  workflow_call:\n    inputs:\n      string_input: {type: string}\n      number_input: {type: number}\n      bool_input: {type: boolean}\n      unknown_input: {}\n      not_required: {type: string, required: false}\n      required: {type: string, required: true}\n      required_but_default: {type: string, required: true, default: x}\n      expression: {type: string, required: '${{ true }}'}\n      MY_INPUT: {type: string}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    let want = meta(
        &[
            input("string_input", false, ExprType::String),
            input("number_input", false, ExprType::Number),
            input("bool_input", false, ExprType::Bool),
            input("unknown_input", false, ExprType::Any),
            input("not_required", false, ExprType::String),
            input("required", true, ExprType::String),
            input("required_but_default", false, ExprType::String),
            input("expression", false, ExprType::String),
            input("MY_INPUT", false, ExprType::String),
        ],
        &[],
        &[],
    );
    assert_eq!(*m, want);
}

#[test]
fn metadata_from_ast_outputs_and_secrets() {
    let m = write_event(
        "on:\n  workflow_call:\n    outputs:\n      a: {value: x}\n      B: {value: x}\n    secrets:\n      a:\n      b: {required: false}\n      c: {required: true}\n      D: {required: '${{ true }}'}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    );
    let want = meta(&[], &["a", "B"], &[secret("a", false), secret("b", false), secret("c", true), secret("D", false)]);
    assert_eq!(*m, want);
}

#[test]
fn metadata_from_ast_permissions() {
    let cwd = "path/to/project";
    let c = LocalReusableWorkflowCache::new(cwd, cwd, None);
    let w = workflow(
        "on: workflow_call\npermissions: {contents: Read}\njobs:\n  Inherits:\n    runs-on: ubuntu-latest\n    steps: [{run: echo}]\n  own:\n    runs-on: ubuntu-latest\n    permissions: read-all\n    steps: [{run: echo}]\n",
    );
    c.write_workflow_call_event_from_workflow("w.yaml", w.find_workflow_call_event().unwrap(), Some(&w));
    let m = c.read_cache("./w.yaml").flatten().unwrap();
    let want: IndexMap<String, Option<ReusableWorkflowPermissions>> = IndexMap::from([
        (
            "Inherits".to_string(),
            Some(ReusableWorkflowPermissions {
                scopes: IndexMap::from([("contents".to_string(), "read".to_string())]),
                ..Default::default()
            }),
        ),
        ("own".to_string(), Some(ReusableWorkflowPermissions { all: "read-all".into(), ..Default::default() })),
    ]);
    assert_eq!(m.job_permissions, want);
}

#[test]
fn metadata_from_ast_do_nothing() {
    let cwd = "path/to/project";
    let w = workflow("on: workflow_call\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps: [{run: echo}]\n");
    let e = w.find_workflow_call_event().unwrap();

    let c = LocalReusableWorkflowCache::null(None);
    c.write_workflow_call_event("workflow.yaml", e);
    assert_eq!(c.read_cache("./workflow.yaml"), None);

    let c = LocalReusableWorkflowCache::new(cwd, "path/to/another-project", None);
    c.write_workflow_call_event("workflow.yaml", e);
    assert_eq!(c.read_cache("./workflow.yaml"), None);

    let c = LocalReusableWorkflowCache::new(cwd, cwd, None);
    let m1 = Arc::new(ReusableWorkflowMetadata::default());
    c.cache.lock().unwrap().insert("./dir/workflow.yaml".into(), Some(m1.clone()));
    c.write_workflow_call_event("dir/workflow.yaml", e);
    let m2 = c.read_cache("./dir/workflow.yaml").flatten().unwrap();
    assert!(Arc::ptr_eq(&m1, &m2));
}

#[test]
fn find_concurrently() {
    let dir = testdir();
    let c = LocalReusableWorkflowCache::new(&dir, &dir, None);
    let w = workflow("on: workflow_call\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps: [{run: echo}]\n");
    let e = w.find_workflow_call_event().unwrap();
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..10)
            .map(|i| {
                let c = &c;
                s.spawn(move || {
                    if i % 2 == 0 {
                        assert_eq!(*c.find_metadata("./ok.yaml").unwrap().unwrap(), wanted());
                    } else {
                        c.write_workflow_call_event("workflow.yaml", e);
                        assert!(c.read_cache("./workflow.yaml").is_some());
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
    });
    let cache = c.cache.lock().unwrap();
    assert_eq!(cache.len(), 2, "{:?}", cache.keys());
    assert!(cache.get("./ok.yaml").is_some_and(Option::is_some));
}

/// v2 checks the cache, converts the event of the workflow, then writes it: an entry which a search wrote in the
/// meantime is replaced by the metadata of the workflow being linted, while a failure of the search is still returned.
#[test]
fn written_event_replaces_entry_of_search() {
    let dir = testdir();
    let c = LocalReusableWorkflowCache::new(&dir, &dir, None);
    assert_eq!(*c.find_metadata("./ok.yaml").unwrap().unwrap(), wanted());
    // The write which checked the cache before the search wrote its entry
    c.write_converted("./ok.yaml".into(), ReusableWorkflowMetadata::default());
    assert_eq!(*c.find_metadata("./ok.yaml").unwrap().unwrap(), ReusableWorkflowMetadata::default());

    let want = c.find_metadata("./broken.yaml").unwrap_err();
    c.write_converted("./broken.yaml".into(), ReusableWorkflowMetadata::default());
    assert_eq!(c.find_metadata("./broken.yaml").unwrap_err(), want);
}

#[test]
fn null_cache() {
    let c = LocalReusableWorkflowCache::null(None);
    let w = workflow("on: workflow_call\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps: [{run: echo}]\n");
    c.write_workflow_call_event("foo/test.yaml", w.find_workflow_call_event().unwrap());
    assert_eq!(c.find_metadata("./foo/test.yaml").unwrap(), None);
}

#[test]
fn cache_factory() {
    let mut f = LocalReusableWorkflowCacheFactory::new("path/to/project1", None);
    let c1 = f.get_cache(Some("path/to/project1"));
    let c2 = f.get_cache(Some("path/to/project2"));
    assert!(!Arc::ptr_eq(&c1, &c2));
    let c3 = f.get_cache(Some("path/to/project1"));
    assert!(Arc::ptr_eq(&c1, &c3));
    assert_eq!(f.get_cache(None).root(), None);
}

#[test]
fn find_metadata_shares_entry_between_uses_forms() {
    for (writes, reads) in
        [("./ok.yaml", "./ok.yaml"), ("$/ok.yaml", "$/ok.yaml"), ("./ok.yaml", "$/ok.yaml"), ("$/ok.yaml", "./ok.yaml")]
    {
        let c = LocalReusableWorkflowCache::new(&testdir(), "", None);
        let written = c.find_metadata(writes).unwrap().unwrap();
        assert_eq!(*written, wanted());
        let read = c.find_metadata(reads).unwrap().unwrap();
        assert!(Arc::ptr_eq(&written, &read), "{reads} did not hit the entry written by {writes}");
    }
}

#[test]
fn secret_use() {
    let head = "on:\n  workflow_call:\npermissions: {}\n";
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<String>>();
    let unknown = CalleeSecretUse { unknown: true, ..Default::default() };
    for (jobs, want) in [
        (
            "jobs:\n  in-env:\n    runs-on: ubuntu-latest\n    environment: production\n    steps:\n      - run: echo\n        env:\n          A: ${{ secrets.a }}\n          B: ${{ secrets['B'] }}\n  no-env:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          B: ${{ secrets.b }}\n          C: ${{ secrets.C }}\n",
            Some(CalleeSecretUse { unknown: false, in_env: set(&["a", "b"]), outside_env: set(&["b", "c"]) }),
        ),
        (
            "env:\n  A: ${{ secrets.a }}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    environment: production\n    steps:\n      - run: echo\n",
            Some(CalleeSecretUse { unknown: false, in_env: set(&[]), outside_env: set(&["a"]) }),
        ),
        ("jobs:\n  call:\n    uses: ./.github/workflows/other.yaml\n    secrets: inherit\n", Some(unknown.clone())),
        (
            "jobs:\n  j:\n    runs-on: ubuntu-latest\n    environment: production\n    steps:\n      - run: echo\n        env:\n          ALL: ${{ toJSON(secrets) }}\n          ONE: ${{ secrets[format('{0}', 'x')] }}\n",
            Some(unknown.clone()),
        ),
        (
            "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          VALUE: ${{ format( }}-${{ secrets.a }}\n",
            Some(unknown.clone()),
        ),
        ("jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      run: echo ${{ secrets.a }}\n", None),
    ] {
        let root = TempDir::new();
        root.write(".github/workflows/callee.yaml", &format!("{head}{jobs}"));
        let c = LocalReusableWorkflowCache::new(root.path(), root.path(), None);
        for spec in ["./.github/workflows/callee.yaml", "$/.github/workflows/callee.yaml"] {
            assert_eq!(c.secret_use(spec).as_deref(), want.as_ref(), "{spec}: {jobs}");
        }
        assert_eq!(c.secret_uses.lock().unwrap().len(), 1, "both spellings should share one entry");
    }

    let root = TempDir::new();
    let c = LocalReusableWorkflowCache::new(root.path(), "", None);
    assert_eq!(c.secret_use("octo/repo/.github/workflows/w.yaml@v1"), None, "a remote workflow should be unknown");
}

/// The value of a key written with `?` and no `:` is placed where the next key starts, so a key with an anchor after
/// it starts no later than the content before it. It is still written in place, and is read as its value, not as the
/// name of its anchor. The results are taken from v2.
#[test]
fn unmarshal_anchored_key_after_empty_value() {
    let names = |v: Vec<(&String, &String)>| v.into_iter().map(|(k, n)| format!("{k}={n}")).collect::<Vec<_>>();
    let m = parse("on:\n  workflow_call:\n    inputs:\n      ? a\n      &x b:\n        type: string\n").unwrap();
    assert_eq!(names(m.inputs.iter().map(|(k, v)| (k, &v.name)).collect()), ["a=a", "b=b"]);
    let m = parse(
        "on:\n  workflow_call:\n    secrets:\n      ? a\n      &x b: {}\n    outputs:\n      ? a\n      &y c: {}\n",
    )
    .unwrap();
    assert_eq!(names(m.secrets.iter().map(|(k, v)| (k, &v.name)).collect()), ["a=a", "b=b"]);
    assert_eq!(names(m.outputs.iter().map(|(k, v)| (k, &v.name)).collect()), ["a=a", "c=c"]);
    let m = parse("on:\n  workflow_call:\n    inputs: {? a, &x b: {type: string}}\n").unwrap();
    assert_eq!(names(m.inputs.iter().map(|(k, v)| (k, &v.name)).collect()), ["a=a", "b=b"]);
    // the trigger
    let m = parse("on:\n  ? push\n  &w workflow_call:\n    inputs:\n      i: {type: string}\n").unwrap();
    assert_eq!(m.inputs.keys().collect::<Vec<_>>(), ["i"]);
    // the job IDs and the permission scopes
    let m = parse(
        "on: workflow_call\npermissions:\n  ? actions\n  &p contents: write\njobs:\n  ? j0\n  &j j1:\n    permissions:\n      ? actions\n      &q contents: read\n  ? j2\n  &k j3: {runs-on: x}\n",
    )
    .unwrap();
    let scopes = |v: &str| {
        Some(ReusableWorkflowPermissions {
            scopes: [("actions", ""), ("contents", v)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        })
    };
    assert_eq!(
        m.job_permissions.into_iter().collect::<Vec<_>>(),
        [("j1".to_string(), scopes("read")), ("j3".to_string(), scopes("write"))]
    );
    // an alias after it is still the name of its anchor
    let m =
        parse("on:\n  workflow_call:\n    inputs:\n      ? a\n      &x b: {type: string}\n      *x : {type: string}\n")
            .unwrap();
    assert_eq!(names(m.inputs.iter().map(|(k, v)| (k, &v.name)).collect()), ["a=a", "b=b", "x=x"]);
}

/// An aliased job whose anchor is written after the anchor of its key starts after the key, and is still an alias,
/// which v2 skips; so is an aliased `jobs:` under an aliased key. The results are taken from v2.
#[test]
fn unmarshal_aliased_job_after_its_key() {
    let jobs = |src: &str| parse(src).unwrap().job_permissions.into_keys().collect::<Vec<_>>();
    assert_eq!(jobs("x: &k j1\ny: &v {runs-on: x}\non: workflow_call\njobs:\n  *k : *v\n  j2: {runs-on: x}\n"), ["j2"]);
    assert_eq!(jobs("x: &k jobs\ny: &v {j1: {runs-on: x}}\non: workflow_call\n*k : *v\n"), [""; 0]);
}
