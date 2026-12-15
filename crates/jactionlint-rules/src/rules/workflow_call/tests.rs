//! The tests of rule_workflow_call_test.go. v2 builds the syntax trees by hand; the port writes them as YAML.

use indexmap::IndexMap;
use jactionlint_config::Config;
use jactionlint_config::gopath;
use jactionlint_core::Error;
use jactionlint_expr::ExprType;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;
use crate::rules::triggers_test::config;
use crate::support::reusable_workflow::{
    ReusableWorkflowMetadataInput, ReusableWorkflowMetadataOutput, ReusableWorkflowMetadataSecret,
};

fn testdata(dir: &str) -> String {
    gopath::clean(&format!("{}/../../testdata/{dir}", env!("CARGO_MANIFEST_DIR")))
}

/// Runs the rule alone on the workflow at the path with the cache and the configuration.
fn run(cache: &Arc<LocalReusableWorkflowCache>, path: &str, cfg: Option<Config>, src: &str) -> Vec<Error> {
    let (w, errs) = jactionlint_workflow::parse(src);
    let w = w.unwrap_or_else(|| panic!("{src}: {errs:?}"));
    // v2 runs the tests of the rules with the profile correctness (`implicitProfile`)
    let cfg = Some(Arc::new(cfg.unwrap_or_else(|| config("profile: correctness\n"))));
    let mut env = RuleEnv::new(path, src.as_bytes(), ".");
    env.config = cfg.clone();
    env.local_reusable_workflows = cache.clone();
    let mut rules = (FACTORY.new)(&mut env);
    if let Some(c) = cfg {
        rules[0].base_mut().set_config(c);
    }
    {
        let mut v = Visitor::new();
        v.add_pass(rules[0].as_mut());
        v.visit(&w).unwrap();
    }
    rules[0].base_mut().take_errs()
}

/// A workflow with one job which calls the workflow.
fn call(uses: &str, body: &str) -> String {
    format!("on: push\njobs:\n  a:\n    uses: {uses:?}\n{body}")
}

/// `TestRuleWorkflowCallCheckWorkflowCallUsesFormat`.
#[test]
fn uses_format() {
    for (uses, ok) in [
        ("owner/repo/x.yml@ref", true),
        ("owner/repo/x.yml@@", true),
        ("owner/repo/x.yml@release/v1", true),
        ("./path/to/x.yml", true),
        ("$/path/to/x.yml", true),
        ("${{ env.FOO }}", true),
        ("./path/to/x.yml@ref", false),
        ("$/path/to/x.yml@ref", false),
        ("$/", false),
        ("$", false),
        ("/path/to/x.yml@ref", false),
        ("./", false),
        (".", false),
        ("owner/x.yml@ref", false),
        ("owner/repo@ref", false),
        ("owner/repo/x.yml", false),
        ("/repo/x.yml@ref", false),
        ("owner//x.yml@ref", false),
        ("owner/repo/@ref", false),
        ("owner/repo/x.yml@", false),
    ] {
        let cache = Arc::new(LocalReusableWorkflowCache::null(None));
        let errs = run(&cache, "", None, &call(uses, ""));
        if ok {
            assert!(errs.is_empty(), "{uses}: {errs:?}");
        } else {
            assert!(!errs.is_empty() && errs.len() <= 2, "{uses}: {errs:?}");
        }
    }
}

/// `TestRuleWorkflowCallNestedWorkflowCalls`.
#[test]
fn nested_workflow_calls() {
    let cache = Arc::new(LocalReusableWorkflowCache::null(None));
    let src = "on: workflow_call\njobs:\n  a:\n    uses: o/r/w.yaml@r\n";
    assert_eq!(run(&cache, "", None, src), []);
}

/// `TestRuleWorkflowCallWriteEventNodeToMetadataCache`.
#[test]
fn write_event_node_to_metadata_cache() {
    let cwd = gopath::join(&["path", "to", "project"]);
    let cache = Arc::new(LocalReusableWorkflowCache::new(&cwd, &cwd, None));
    let src = "on:\n  workflow_call:\n    inputs:\n      input1:\n        type: string\n    outputs:\n      output1:\n        value: x\n    secrets:\n      secret1:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    assert_eq!(run(&cache, "test-workflow.yaml", None, src), []);
    let m = cache.read_cache("./test-workflow.yaml").expect("no metadata was created").unwrap();
    assert_eq!(
        m.inputs,
        IndexMap::from([(
            "input1".to_string(),
            ReusableWorkflowMetadataInput { name: "input1".into(), required: false, ty: ExprType::String }
        )])
    );
    assert_eq!(
        m.outputs,
        IndexMap::from([("output1".to_string(), ReusableWorkflowMetadataOutput { name: "output1".into() })])
    );
    assert_eq!(
        m.secrets,
        IndexMap::from([(
            "secret1".to_string(),
            ReusableWorkflowMetadataSecret { name: "secret1".into(), required: false }
        )])
    );
}

fn metadata(inputs: &[(&str, bool)], secrets: &[(&str, bool)]) -> Arc<ReusableWorkflowMetadata> {
    let mut m = ReusableWorkflowMetadata::default();
    for &(n, required) in inputs {
        m.inputs
            .insert(n.to_lowercase(), ReusableWorkflowMetadataInput { name: n.into(), required, ty: ExprType::String });
    }
    for &(n, required) in secrets {
        m.secrets.insert(n.to_lowercase(), ReusableWorkflowMetadataSecret { name: n.into(), required });
    }
    Arc::new(m)
}

/// `TestRuleWorkflowCallCheckReusableWorkflowCall`.
#[test]
fn check_reusable_workflow_call() {
    let cwd = testdata("reusable_workflow_metadata");
    let cache = Arc::new(LocalReusableWorkflowCache::new(&cwd, &cwd, None));
    // workflow0.yaml
    cache.write_cache(
        "./workflow0.yaml",
        Some(metadata(
            &[("optional_input", false), ("required_input", true)],
            &[("optional_secret", false), ("required_secret", true)],
        )),
    );
    // workflow1.yaml: inputs and outputs in upper case (#216)
    cache.write_cache(
        "./workflow1.yaml",
        Some(metadata(
            &[("OPTIONAL_INPUT", false), ("REQUIRED_INPUT", true)],
            &[("OPTIONAL_SECRET", false), ("REQUIRED_SECRET", true)],
        )),
    );
    // workflow2.yaml: no input and secret are defined
    cache.write_cache("./workflow2.yaml", Some(metadata(&[], &[])));

    struct Case {
        what: &'static str,
        uses: &'static str,
        inputs: &'static [&'static str],
        secrets: &'static [&'static str],
        inherit: bool,
        errs: &'static [&'static str],
    }
    const fn case(what: &'static str, uses: &'static str) -> Case {
        Case { what, uses, inputs: &[], secrets: &[], inherit: false, errs: &[] }
    }
    let tests = [
        Case {
            inputs: &["optional_input", "required_input"],
            secrets: &["optional_secret", "required_secret"],
            ..case("all", "./workflow0.yaml")
        },
        Case {
            inputs: &["required_input"],
            secrets: &["required_secret"],
            ..case("only required", "./workflow0.yaml")
        },
        // The cache was populated under "./workflow0.yaml": both spellings reach one entry
        Case {
            inputs: &["required_input"],
            secrets: &["required_secret"],
            ..case("self-repository spelling of a workflow cached as local", "$/workflow0.yaml")
        },
        Case {
            inputs: &["aaa", "bbb"],
            secrets: &["xxx", "yyy"],
            errs: &["could not read reusable workflow file for \"./unknown-workflow.yaml\":"],
            ..case("unknown workflow", "./unknown-workflow.yaml")
        },
        // The error quotes the spec as written rather than the canonical form it is looked up by
        Case {
            inputs: &["aaa", "bbb"],
            secrets: &["xxx", "yyy"],
            errs: &["could not read reusable workflow file for \"$/unknown-self-workflow.yaml\":"],
            ..case("unknown workflow in self-repository spelling", "$/unknown-self-workflow.yaml")
        },
        Case {
            inputs: &["optional_input"],
            secrets: &["optional_secret"],
            errs: &["input \"required_input\" is required", "secret \"required_secret\" is required"],
            ..case("missing required input and secret", "./workflow0.yaml")
        },
        Case {
            inputs: &["required_input", "unknown_input"],
            secrets: &["required_secret", "unknown_secret"],
            errs: &[
                "input \"unknown_input\" is not defined in \"./workflow0.yaml\" reusable workflow. defined inputs are \"optional_input\", \"required_input\"",
                "secret \"unknown_secret\" is not defined in \"./workflow0.yaml\" reusable workflow. defined secrets are \"optional_secret\", \"required_secret\"",
            ],
            ..case("undefined input and secret", "./workflow0.yaml")
        },
        Case {
            inputs: &["required_input"],
            secrets: &["unknown_secret", "optional_secret"],
            inherit: true,
            ..case("inherit secrets", "./workflow0.yaml")
        },
        // Defined in testdata/reusable_workflow_metadata/ok.yaml
        Case { inputs: &["input2"], secrets: &["secret2"], ..case("read workflow", "./ok.yaml") },
        Case {
            errs: &["error while parsing reusable workflow \"./broken.yaml\""],
            ..case("read broken workflow", "./broken.yaml")
        },
        case("external workflow call with no input and no secret", "owner/repo/path/to/workflow@main"),
        Case {
            inputs: &["aaa", "bbb"],
            secrets: &["xxx", "yyy"],
            ..case("external workflow call with inputs and secrets", "owner/repo/path/to/workflow@main")
        },
        Case {
            inputs: &["OPTIONAL_INPUT", "REQUIRED_INPUT"],
            secrets: &["OPTIONAL_SECRET", "REQUIRED_SECRET"],
            ..case("call in upper case and workflow in lower case", "./workflow0.yaml")
        },
        Case {
            inputs: &["optional_input", "required_input"],
            secrets: &["optional_secret", "required_secret"],
            ..case("call in lower case and workflow in upper case", "./workflow1.yaml")
        },
        Case {
            inputs: &["OPTIONAL_INPUT", "REQUIRED_INPUT"],
            secrets: &["OPTIONAL_SECRET", "REQUIRED_SECRET"],
            ..case("call in upper case and workflow in upper case", "./workflow1.yaml")
        },
        Case {
            inputs: &["required_input", "UNKNOWN_INPUT"],
            secrets: &["required_secret", "UNKNOWN_SECRET"],
            errs: &[
                "input \"UNKNOWN_INPUT\" is not defined in \"./workflow0.yaml\"",
                "secret \"UNKNOWN_SECRET\" is not defined in \"./workflow0.yaml\"",
            ],
            ..case("undefined upper input and secret", "./workflow0.yaml")
        },
        Case {
            inputs: &["unknown_input"],
            secrets: &["unknown_secret"],
            errs: &[
                "input \"unknown_input\" is not defined in \"./workflow2.yaml\" reusable workflow. no input is defined",
                "secret \"unknown_secret\" is not defined in \"./workflow2.yaml\" reusable workflow. no secret is defined",
            ],
            ..case("no input and secret defined", "./workflow2.yaml")
        },
    ];
    for tc in tests {
        let mut body = String::new();
        if !tc.inputs.is_empty() {
            body += "    with:\n";
            for i in tc.inputs {
                body += &format!("      {i}: x\n");
            }
        }
        if tc.inherit {
            body += "    secrets: inherit\n";
        } else if !tc.secrets.is_empty() {
            body += "    secrets:\n";
            for s in tc.secrets {
                body += &format!("      {s}: x\n");
            }
        }
        let src = format!("on: workflow_call\njobs:\n  a:\n    uses: {:?}\n{body}", tc.uses);
        let mut errs: Vec<String> =
            run(&cache, "this-workflow.yaml", None, &src).into_iter().map(|e| e.message).collect();
        errs.sort();
        assert_eq!(errs.len(), tc.errs.len(), "{}: {errs:?}", tc.what);
        for (have, want) in errs.iter().zip(tc.errs) {
            assert!(have.contains(want), "{}: {want:?} should be in {have:?}", tc.what);
        }
    }
}

/// `TestRuleWorkflowCallCheckPermissions`.
#[test]
fn check_permissions() {
    /// The permissions as the YAML of a flow mapping (`{a: write}`), a value (`read-all`) or `None`.
    struct Case {
        what: &'static str,
        caller_job: Option<&'static str>,
        caller_wf: Option<&'static str>,
        callee: Option<ReusableWorkflowPermissions>,
        if_cond: Option<&'static str>,
        mode: Option<&'static str>,
        want: Option<&'static str>,
        caller_reusable: bool,
    }
    fn scopes(kv: &[(&str, &str)]) -> Option<ReusableWorkflowPermissions> {
        Some(ReusableWorkflowPermissions {
            all: String::new(),
            scopes: kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        })
    }
    fn all(v: &str) -> Option<ReusableWorkflowPermissions> {
        Some(ReusableWorkflowPermissions { all: v.into(), scopes: IndexMap::new() })
    }
    let base = |what| Case {
        what,
        caller_job: None,
        caller_wf: None,
        callee: None,
        if_cond: None,
        mode: None,
        want: None,
        caller_reusable: false,
    };
    let tests = [
        Case {
            caller_job: Some("{pull-requests: write}"),
            callee: scopes(&[("pull-requests", "write")]),
            ..base("caller job grants required write")
        },
        Case {
            caller_job: Some("{pull-requests: read}"),
            callee: scopes(&[("pull-requests", "write")]),
            want: Some(r#"requires "pull-requests: write" but the calling job grants "pull-requests: read""#),
            ..base("caller job grants only read but write required")
        },
        Case {
            caller_wf: Some("{pull-requests: write}"),
            callee: scopes(&[("pull-requests", "write")]),
            ..base("caller job silent, workflow grants required")
        },
        Case {
            callee: scopes(&[("pull-requests", "write")]),
            mode: Some("restricted"),
            want: Some(r#"requires "pull-requests: write" but the calling job grants "pull-requests: none""#),
            ..base("caller silent, default restricted, required write")
        },
        Case {
            callee: scopes(&[("pull-requests", "write")]),
            mode: Some("permissive"),
            ..base("caller silent, default permissive grants pull-requests")
        },
        Case {
            callee: scopes(&[("id-token", "write")]),
            mode: Some("permissive"),
            ..base("caller silent, default permissive grants id-token")
        },
        Case {
            callee: scopes(&[("id-token", "write")]),
            mode: Some("restricted"),
            want: Some(r#"requires "id-token: write" but the calling job grants "id-token: none""#),
            ..base("caller silent, default restricted denies id-token")
        },
        Case {
            caller_job: Some("{}"),
            callee: scopes(&[("contents", "read")]),
            want: Some(r#"requires "contents: read" but the calling job grants "contents: none""#),
            ..base("caller declares empty, callee requires contents:read")
        },
        Case {
            caller_job: Some("read-all"),
            callee: scopes(&[("id-token", "write")]),
            want: Some(r#"requires "id-token: write" but the calling job grants "id-token: none""#),
            ..base("caller read-all, callee requires id-token: write")
        },
        Case {
            caller_job: Some("write-all"),
            callee: scopes(&[("contents", "write"), ("id-token", "write"), ("pull-requests", "write")]),
            ..base("caller write-all covers everything")
        },
        base("callee declares no permissions inherits caller"),
        // Nothing is assumed of the default token unless "assume-default-permissions" is set
        Case {
            callee: scopes(&[("pull-requests", "write"), ("contents", "write"), ("packages", "write")]),
            ..base("caller silent, default unknown, required write is not flagged")
        },
        Case {
            callee: scopes(&[("id-token", "write"), ("contents", "write")]),
            ..base("caller silent, default unknown, id-token is not flagged")
        },
        Case {
            callee: scopes(&[("pull-requests", "write")]),
            mode: Some("restricted"),
            want: Some(r#"which is assumed to be restricted by "assume-default-permissions""#),
            ..base("caller silent, restricted by the configuration, says so")
        },
        Case {
            caller_job: Some("{contents: read}"),
            callee: scopes(&[("pull-requests", "write")]),
            want: Some(r#"requires "pull-requests: write" but the calling job grants "pull-requests: none""#),
            ..base("caller that sets permissions is judged by them whatever the default is")
        },
        Case { callee: scopes(&[("contents", "read")]), ..base("contents:read under restricted default ok") },
        Case { callee: scopes(&[("packages", "read")]), ..base("packages:read under restricted default ok") },
        Case {
            callee: scopes(&[("packages", "write")]),
            mode: Some("restricted"),
            want: Some(r#"requires "packages: write" but the calling job grants "packages: read""#),
            ..base("packages:write under restricted default flagged")
        },
        // GitHub validates the permissions before the conditions are evaluated
        Case {
            callee: scopes(&[("pull-requests", "write")]),
            mode: Some("restricted"),
            if_cond: Some("github.event_name == 'pull_request'"),
            want: Some(r#"requires "pull-requests: write" but the calling job grants "pull-requests: none""#),
            ..base("caller if: does not suppress the check")
        },
        Case {
            caller_job: Some("{contents: write}"),
            callee: all("write-all"),
            want: Some(r#""pull-requests: write""#),
            ..base("callee write-all flagged when caller missing scopes")
        },
        // id-token: read is clamped to none
        Case { callee: scopes(&[("id-token", "read")]), ..base("callee id-token:read clamps to none and is ignored") },
        Case { callee: scopes(&[("not-a-scope", "write")]), ..base("callee declares unknown scope is ignored") },
        Case {
            caller_job: Some("{contents: read}"),
            callee: scopes(&[("contents", "write"), ("issues", "write")]),
            want: Some(
                r#"requires "contents: write", "issues: write" but the calling job grants "contents: read", "issues: none""#,
            ),
            ..base("multiple insufficient scopes are aggregated")
        },
        Case {
            caller_job: Some("{}"),
            callee: scopes(&[("contents", "read")]),
            want: Some(r#"requires "contents: read" but the calling job grants "contents: none""#),
            ..base("caller permissions {} grants nothing")
        },
        Case { caller_job: Some("{}"), callee: scopes(&[]), ..base("callee permissions {} requires nothing") },
        Case {
            caller_job: Some("{issues: write}"),
            callee: scopes(&[("issues", "read")]),
            ..base("caller write satisfies callee read")
        },
        // A reusable workflow without permissions gets the token of its unknown upstream caller
        Case {
            callee: scopes(&[("pull-requests", "write")]),
            caller_reusable: true,
            ..base("caller is a reusable workflow without permissions is not checked")
        },
        Case {
            caller_wf: Some("{contents: read}"),
            callee: scopes(&[("pull-requests", "write")]),
            caller_reusable: true,
            want: Some(r#"requires "pull-requests: write" but the calling job grants "pull-requests: none""#),
            ..base("caller is a reusable workflow with explicit permissions is checked")
        },
        Case {
            caller_wf: Some("write-all"),
            callee: all("write-all"),
            ..base("caller workflow-level grants required, callee write-all")
        },
    ];
    for tc in tests {
        let cache = Arc::new(LocalReusableWorkflowCache::new(&testdata(""), &testdata(""), None));
        let mut m = ReusableWorkflowMetadata::default();
        m.job_permissions.insert("needs-pr".into(), tc.callee);
        cache.write_cache("./callee.yaml", Some(Arc::new(m)));
        let cfg = tc.mode.map(|m| config(&format!("profile: correctness\nassume-default-permissions: {m}\n")));

        let mut src = format!("on: {}\n", if tc.caller_reusable { "workflow_call" } else { "push" });
        if let Some(p) = tc.caller_wf {
            src += &format!("permissions: {p}\n");
        }
        src += "jobs:\n  a:\n    uses: ./callee.yaml\n";
        if let Some(p) = tc.caller_job {
            src += &format!("    permissions: {p}\n");
        }
        if let Some(c) = tc.if_cond {
            src += &format!("    if: {c}\n");
        }
        let errs = run(&cache, "caller.yaml", cfg, &src);
        match tc.want {
            None => assert!(errs.is_empty(), "{}: {errs:?}", tc.what),
            Some(want) => assert!(errs.iter().any(|e| e.message.contains(want)), "{}: {want:?} in {errs:?}", tc.what),
        }
    }
}

/// The `uses:` of a job is checked against the policy of unpinned-uses.
#[test]
fn unpinned_uses_of_a_call() {
    let cache = Arc::new(LocalReusableWorkflowCache::null(None));
    let cfg = || Some(config("profile: correctness\nrules:\n  unpinned-uses: error\n"));
    let errs = run(&cache, "", cfg(), &call("o/r/.github/workflows/w.yaml@v1", ""));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].id, "unpinned-uses");
    let sha = "o/r/.github/workflows/w.yaml@0123456789abcdef0123456789abcdef01234567";
    assert_eq!(run(&cache, "", cfg(), &call(sha, "")), []);
}
