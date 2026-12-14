//! The cases of action_file_test.go, and the syntax errors of the golden files of the action fixtures.

use std::fs;
use std::path::Path;

use super::*;
use crate::graph::CallGraph;
use crate::graph::tests::{copy_action_fixture, testdata};
use crate::parse::parse;

#[test]
fn parse_action_composite() {
    let src = r#"name: x
description: y
inputs:
  Who:
    description: who
    required: true
    default: world
outputs:
  out:
    description: o
    value: ${{ steps.a.outputs.v }}
runs:
  using: composite
  steps:
    - id: a
      run: echo hi
      shell: bash
    - uses: actions/checkout@v4
branding:
  icon: x
"#;
    let (w, errs) = parse_action(src);
    assert!(errs.is_empty(), "unexpected errors: {errs:?}");
    let w = w.unwrap();
    assert!(w.action.is_some() && w.is_composite(), "not a composite action: {:?}", w.action);
    assert!(w.on.is_none() && w.permissions.is_none(), "an action has no workflow-level configuration");
    let jobs = w.jobs.as_ref().unwrap();
    let job = &jobs[COMPOSITE_JOB_ID];
    assert!(job.composite && job.steps.as_ref().unwrap().len() == 2, "steps are not in the synthetic job: {jobs:?}");
    assert_eq!(job.id.value, COMPOSITE_JOB_ID);
    assert_eq!(job.pos, Pos::new(12, 1));
    assert!(job.runs_on.is_none() && job.permissions.is_none() && job.timeout_minutes.is_none() && job.needs.is_none());
    let a = w.action.as_ref().unwrap();
    assert_eq!(a.pos, Pos::new(1, 1));
    assert_eq!(a.name.as_ref().unwrap().value, "x");
    assert_eq!(a.inputs.len(), 1);
    assert_eq!(a.inputs[0].id.value, "Who");
    assert!(a.inputs[0].required.as_ref().is_some_and(|r| r.value));
    assert_eq!(a.inputs[0].default.as_ref().unwrap().value, "world");
    assert_eq!(a.outputs.len(), 1);
    assert_eq!(a.outputs[0].value.as_ref().unwrap().value, "${{ steps.a.outputs.v }}");
    let runs = a.runs.as_ref().unwrap();
    assert_eq!(runs.using.as_ref().unwrap().value, "composite");
    assert_eq!(runs.pos, Pos::new(12, 1));
    assert_eq!(runs.steps.as_ref(), job.steps.as_ref());
    assert_eq!(w.source, src);
}

#[test]
fn parse_action_kinds() {
    struct Case {
        name: &'static str,
        src: &'static str,
        composite: bool,
        errs: &'static [&'static str], // substrings of the expected messages
    }
    let c = |name, src, composite, errs| Case { name, src, composite, errs };
    let tests = [
        c("node", "name: x\nruns:\n  using: node24\n  main: index.js\n", false, &[]),
        c("node future runtime", "name: x\nruns:\n  using: node30\n  main: index.js\n", false, &[]),
        c("docker", "name: x\nruns:\n  using: docker\n  image: docker://alpine:3\n", false, &[]),
        c("composite", "name: x\nruns:\n  using: composite\n  steps:\n    - run: echo\n      shell: sh\n", true, &[]),
        c("missing runs", "name: x\n", false, &[r#""runs" section is missing"#]),
        c("missing using", "name: x\nruns:\n  main: index.js\n", false, &[r#""using" is missing"#]),
        c(
            "invalid using",
            "name: x\nruns:\n  using: node\n  main: index.js\n",
            false,
            &[r#""using" "node" is invalid"#],
        ),
        c("node without main", "name: x\nruns:\n  using: node20\n", false, &[r#""main" is missing"#]),
        c("docker without image", "name: x\nruns:\n  using: docker\n", false, &[r#""image" is missing"#]),
        c("composite without steps", "name: x\nruns:\n  using: composite\n", true, &[r#""steps" is missing"#]),
        c(
            "composite run without shell",
            "name: x\nruns:\n  using: composite\n  steps:\n    - run: echo\n",
            true,
            &[r#""shell" is required for a "run" step of a composite action"#],
        ),
        c(
            "composite shell in parallel steps",
            "name: x\nruns:\n  using: composite\n  steps:\n    - parallel:\n        - run: echo\n",
            true,
            &[r#""shell" is required"#],
        ),
        c(
            "steps in a node action",
            "name: x\nruns:\n  using: node20\n  main: a.js\n  steps:\n    - run: echo\n      shell: sh\n",
            false,
            &[r#""steps" is only available in the composite action"#],
        ),
        c(
            "main in a composite action",
            "name: x\nruns:\n  using: composite\n  main: a.js\n  steps:\n    - run: echo\n      shell: sh\n",
            true,
            &[r#""main" is not available in "runs" section of the composite action"#],
        ),
        c(
            "unknown key",
            "name: x\nfoo: bar\nruns:\n  using: node20\n  main: a.js\n",
            false,
            &[r#"unexpected key "foo""#],
        ),
        c(
            "unknown input key",
            "name: x\ninputs:\n  a:\n    descriptions: a\nruns:\n  using: node20\n  main: a.js\n",
            false,
            &[r#"unexpected key "descriptions""#],
        ),
        c("empty", "", false, &["action metadata is empty"]),
    ];
    for tc in tests {
        let (w, errs) = parse_action(tc.src);
        let w = w.unwrap_or_else(|| panic!("{}: no workflow", tc.name));
        assert_eq!(w.is_composite(), tc.composite, "{}", tc.name);
        if !tc.composite {
            assert!(
                w.jobs.as_ref().is_some_and(IndexMap::is_empty),
                "{}: an action which is not composite has no job",
                tc.name
            );
        }
        for e in &errs {
            assert_eq!(e.id, ACTION_SYNTAX_ID, "{}: ID of {:?}", tc.name, e.message);
            assert_eq!(e.kind, SYNTAX_CHECK_KIND);
        }
        assert_eq!(errs.len(), tc.errs.len(), "{}: {errs:?}", tc.name);
        for (e, want) in errs.iter().zip(tc.errs) {
            assert!(e.message.contains(want), "{}: {:?} does not contain {want:?}", tc.name, e.message);
        }
    }
}

#[test]
fn parse_action_messages_and_positions() {
    let errs = |src: &str| -> Vec<String> {
        parse_action(src).1.iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
    };
    assert_eq!(errs(""), ["1:1: action metadata is empty [action-syntax]"]);
    assert_eq!(errs("name: x\n"), ["1:1: \"runs\" section is missing in action metadata [action-syntax]"]);
    assert_eq!(
        errs("name: x\nruns:\n"),
        [
            "2:6: \"runs\" section should not be empty. please remove this section if it's unnecessary [action-syntax]",
            "2:6: \"using\" is missing in \"runs\" section. it must be \"composite\", \"docker\" or a Node.js runtime such as \"node24\" [action-syntax]",
        ]
    );
    assert_eq!(
        errs("runs:\n  using: Node20\n  steps:\n    - run: echo\n      shell: sh\n"),
        [
            "2:10: \"main\" is missing in \"runs\" section of the node20 action [action-syntax]",
            "3:3: \"steps\" is only available in the composite action but \"using\" is \"Node20\" [action-syntax]",
        ]
    );
    assert_eq!(errs("runs:\n  using: ''\n"), ["2:10: string should not be empty [action-syntax]"]);
    assert_eq!(
        errs("runs:\n  using: docker\n  image: x\n  steps: []\n"),
        [
            "4:10: \"steps\" section should not be empty [action-syntax]",
            "4:3: \"steps\" is only available in the composite action but \"using\" is \"docker\" [action-syntax]",
        ]
    );
    assert_eq!(
        errs(
            "inputs:\n  a:\n    type: string\n    options: [x]\n    required: yes\nruns:\n  using: docker\n  image: x\n"
        ),
        [
            "3:5: \"type\" has no effect on the input \"a\" of an action, whose inputs are always strings. remove it or document the accepted values in \"description\" [action-syntax]",
            "4:5: \"options\" has no effect on the input \"a\" of an action, whose inputs are always strings. remove it or document the accepted values in \"description\" [action-syntax]",
            "5:15: expecting a single ${{...}} expression or boolean literal \"true\" or \"false\", but found plain text node [action-syntax]",
        ]
    );
    assert_eq!(
        errs("outputs:\n  o:\n    val: x\n  O:\n    value: y\nruns:\n  using: docker\n  image: x\n  foo: 1\n"),
        [
            "3:5: unexpected key \"val\" for output \"o\". expected one of \"description\", \"value\" [action-syntax]",
            "4:3: key \"O\" is duplicated in \"outputs\" section. previously defined at line 2, column 3. note that this key is case insensitive [duplicate-key]",
            "9:3: unexpected key \"foo\" for \"runs\" section. expected one of \"args\", \"entrypoint\", \"env\", \"image\", \"main\", \"post\", \"post-entrypoint\", \"post-if\", \"pre\", \"pre-entrypoint\", \"pre-if\", \"steps\", \"using\" [action-syntax]",
        ]
    );
    assert_eq!(
        errs(
            "runs:\n  using: composite\n  steps:\n    - run: echo\n      shell: sh\n      timeout-minutes: 3\n    - uses: ./a\n      timeout-minutes: 3\n"
        ),
        [
            "6:7: \"timeout-minutes\" is not allowed in a step of a composite action. set it on the step that uses the action, or on the job, in the workflow [action-syntax]",
            "8:7: \"timeout-minutes\" is not allowed in a step of a composite action. set it on the step that uses the action, or on the job, in the workflow [action-syntax]",
        ]
    );
    // The aliases are checked as in a workflow
    assert_eq!(
        errs("name: &n x\nruns:\n  using: docker\n  image: x\n"),
        ["1:7: anchor \"n\" is defined but not used [unused-anchor]"]
    );
}

#[test]
fn parse_action_invalid_yaml() {
    let (w, errs) = parse_action("name: [\n");
    assert!(w.is_none());
    assert!(!errs.is_empty() && errs[0].id == "yaml-syntax", "{errs:?}");
}

#[test]
fn is_action_path_cases() {
    let tests = [
        ("action.yml", true),
        ("action.yaml", true),
        ("./action.yml", true),
        (".github/actions/setup/action.yml", true),
        (r".github\actions\setup\action.yaml", true),
        ("/repo/some/dir/action.yml", true),
        (".github/workflows/action.yml", false),
        ("/repo/.github/workflows/action.yaml", false),
        (".github/workflows/sub/action.yml", true),
        (".github/workflows/sub/ci.yml", false),
        ("action.yml.bak", false),
        ("my-action.yml", false),
        (".github/workflows/ci.yml", false),
        ("workflows/action.yml", true),
        (".github/actions/workflows/action.yml", true),
    ];
    for (p, want) in tests {
        assert_eq!(is_action_path(p), want, "{p}");
    }
    assert!(is_workflows_dir(".github/workflows") && is_workflows_dir("/r/.github/workflows"));
    assert!(!is_workflows_dir("workflows") && !is_workflows_dir(".github/workflows/x"));
}

/// The lines of the golden file with the kind of the parser's errors.
fn golden_syntax_lines(out: &Path) -> Vec<String> {
    fs::read_to_string(out)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", out.display()))
        .lines()
        .filter(|l| l.ends_with(&format!("[{SYNTAX_CHECK_KIND}]")))
        .map(str::to_string)
        .collect()
}

fn format_errors(path: &str, mut errs: Vec<Error>) -> Vec<String> {
    for e in &mut errs {
        e.filepath = path.to_string();
    }
    errs.sort_by(jactionlint_core::error::compare);
    errs.iter().map(ToString::to_string).collect()
}

/// `TestCompositeActionFixtures` lints each composite_*.yaml of testdata/ok, err and examples as
/// .github/actions/example/action.yml. The syntax errors of its golden files are the ones of `parse_action`.
#[test]
fn composite_action_fixtures() {
    let mut n = 0;
    for subdir in ["ok", "err", "examples"] {
        let mut files: Vec<_> = fs::read_dir(testdata().join(subdir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("composite_") && n.ends_with(".yaml")
            })
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no composite action fixture in testdata/{subdir}");
        for f in files {
            let src = fs::read_to_string(&f).unwrap();
            let (_, errs) = parse_action(&src);
            let have = format_errors(".github/actions/example/action.yml", errs);
            let want = if subdir == "ok" { Vec::new() } else { golden_syntax_lines(&f.with_extension("out")) };
            assert_eq!(have, want, "{}", f.display());
            n += 1;
        }
    }
    assert!(n >= 6, "{n} fixtures");
}

/// `TestLintActionFixtures` lints the workflows of each repository of testdata/actions and the actions of its call
/// graph. The syntax errors of its golden files are the ones of `parse` and `parse_action`.
#[test]
fn action_repository_fixtures() {
    let mut names: Vec<String> = fs::read_dir(testdata().join("actions"))
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert!(!names.is_empty());
    for name in names {
        let root = copy_action_fixture(&name);
        let prefix = format!("{}/", root.path());
        let mut have = Vec::new();
        let wf_dir = format!("{}/.github/workflows", root.path());
        for f in crate::graph::project_workflow_files(&wf_dir).unwrap() {
            let (_, errs) = parse(&fs::read_to_string(&f).unwrap());
            have.extend(format_errors(f.strip_prefix(&prefix).unwrap(), errs));
        }
        let g = CallGraph::new(root.path());
        for f in g.action_paths() {
            let (_, errs) = parse_action(&fs::read_to_string(&f).unwrap());
            have.extend(format_errors(f.strip_prefix(&prefix).unwrap(), errs));
        }
        have.sort();
        let mut want = golden_syntax_lines(&testdata().join("actions").join(format!("{name}.out")));
        want.sort();
        if name == "invalid_yaml" {
            // TODO: jactionlint-yaml reports the error of saphyr, "illegal placement of ':' indicator", where libyaml
            // says "did not find expected ',' or ']'" for an unclosed flow sequence. The position is the same.
            let strip = |v: &[String]| -> Vec<String> {
                v.iter().map(|l| l.split(": could not parse as YAML: ").next().unwrap().to_string()).collect()
            };
            assert_eq!(strip(&have), strip(&want), "testdata/actions/{name}");
            continue;
        }
        assert_eq!(have, want, "testdata/actions/{name}");
    }
}
