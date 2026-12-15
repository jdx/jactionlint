//! The fixes of missing-timeout, missing-permissions, anonymous-definition and concurrency-limits applied with the
//! linter (fix_rules_test.go, with the tests of rule_anonymous_definition_test.go, fix_concurrency_test.go and
//! rule_timeout_check_test.go which fix a file and lint it again).
//!
//! `fix_with` lints a source and applies the fixes in a loop, as v2's `fixWith` does; the engine of `--fix`
//! (`linter::fix`) is not used, so these tests check the fixes of the rules and the planning of jactionlint-fix only.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use jactionlint_fix::engine::{FixMode, MAX_FIX_PASSES, apply_fixes};
use jactionlint_yaml::{Kind, NodeRef};

/// `fixerIDs`: the rules whose fixes [`fixers`] applies. Fixes of other rules are ignored so that the goldens do not
/// change when another rule gets a fixer.
const FIXER_IDS: &[&str] = &["missing-timeout", "missing-permissions", "unused-ignore"];

/// `batchAJob`.
const JOB: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

/// `mustParseConfig`, with the correctness profile of the Go tests when the configuration sets none.
fn config(src: &str) -> Config {
    common::with_test_profile(
        parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}")),
    )
}

/// `fixerConfig`.
fn fixer_config(extra: &str) -> Config {
    config(&format!(
        "profile: default\nrules:\n  missing-permissions: error\n  missing-timeout:\n    default-minutes: 30\n  unused-ignore: error\n{extra}"
    ))
}

/// `lintFileWithConfig`.
fn lint_path(cfg: &Config, path: &str, src: &[u8]) -> Vec<Error> {
    let opts = LinterOptions { config: Some(cfg.clone()), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    l.lint(path, src, None).unwrap()
}

/// `fixWith`: lints the source and applies the fixes of [`FIXER_IDS`] until nothing changes. It returns the new source,
/// the number of the fixes applied and the findings left from [`FIXER_IDS`].
fn fix_with(src: &[u8], cfg: &Config, mode: FixMode) -> (Vec<u8>, usize, Vec<Error>) {
    let mut src = src.to_vec();
    let mut total = 0;
    let mut pass = 0;
    loop {
        let mine: Vec<Error> =
            lint_path(cfg, "test.yaml", &src).into_iter().filter(|e| FIXER_IDS.contains(&e.id.as_str())).collect();
        let (out, n) = apply_fixes(&src, &mine, mode);
        if n == 0 || pass >= MAX_FIX_PASSES {
            return (src, total, mine);
        }
        total += n;
        src = out;
        pass += 1;
    }
}

/// `fixAndLint`: the source with the fixes of its findings applied once, and the findings of the result.
fn fix_and_lint(cfg: &Config, path: &str, src: &str, mode: FixMode) -> (String, Vec<Error>) {
    let errs = lint_path(cfg, path, src.as_bytes());
    let (out, n) = apply_fixes(src.as_bytes(), &errs, mode);
    if n == 0 {
        return (src.to_string(), errs);
    }
    let out = String::from_utf8(out).unwrap();
    let after = lint_path(cfg, path, out.as_bytes());
    (out, after)
}

fn with_id<'a>(errs: &'a [Error], id: &str) -> Vec<&'a Error> {
    errs.iter().filter(|e| e.id == id).collect()
}

fn to_crlf(b: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(b).replace('\n', "\r\n").into_bytes()
}

/// A YAML document as the data it holds (what `yaml.Unmarshal` into `any` gives): the order of the keys of a mapping
/// does not matter, aliases are followed and merge keys merged.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Scalar(String, String),
    Seq(Vec<Value>),
    Map(BTreeMap<String, Value>),
}

fn value_of(n: &NodeRef, anchors: &mut BTreeMap<String, Value>) -> Value {
    let v = match n.kind {
        Kind::Document => {
            return n.content.first().map_or(Value::Scalar("!!null".into(), String::new()), |c| value_of(c, anchors));
        }
        Kind::Alias => {
            if let Some(c) = n.content.first() {
                value_of(c, anchors)
            } else {
                anchors.get(&n.alias).cloned().unwrap_or(Value::Scalar("!!null".into(), String::new()))
            }
        }
        Kind::Scalar => Value::Scalar(n.tag.clone(), n.value.clone()),
        Kind::Sequence => Value::Seq(n.content.iter().map(|c| value_of(c, anchors)).collect()),
        Kind::Mapping => {
            let mut m = BTreeMap::new();
            let mut merged = Vec::new();
            for kv in n.content.chunks(2) {
                let v = value_of(&kv[1], anchors);
                if kv[0].tag == "!!merge" {
                    merged.push(v);
                    continue;
                }
                m.insert(kv[0].value.clone(), v);
            }
            for v in merged {
                let maps = match v {
                    Value::Seq(s) => s,
                    v => vec![v],
                };
                for v in maps {
                    if let Value::Map(o) = v {
                        for (k, v) in o {
                            m.entry(k).or_insert(v);
                        }
                    }
                }
            }
            Value::Map(m)
        }
    };
    if !n.anchor.is_empty() {
        anchors.insert(n.anchor.clone(), v.clone());
    }
    v
}

fn unmarshal(src: &[u8]) -> Result<Value, String> {
    let s = std::str::from_utf8(src).map_err(|e| e.to_string())?;
    let doc = jactionlint_yaml::load(s).map_err(|e| e.message)?;
    Ok(value_of(&doc.root, &mut BTreeMap::new()))
}

/// `docWithoutAdditions`: the original and the fixed workflow as data, with what the fixers add removed from the fixed
/// one: the timeout-minutes of the jobs and the workflow-level and job-level permissions, when the original did not
/// have them.
fn doc_without_additions(fixed: &[u8], orig: &[u8]) -> (Value, Value) {
    let o = unmarshal(orig).expect("original");
    let mut f = unmarshal(fixed)
        .unwrap_or_else(|e| panic!("fixed workflow is not valid YAML: {e}\n{}", String::from_utf8_lossy(fixed)));
    let (Value::Map(om), Value::Map(fm)) = (&o, &mut f) else { return (o, f) };
    if !om.contains_key("permissions") {
        fm.remove("permissions");
    }
    let empty = BTreeMap::new();
    let ojobs = match om.get("jobs") {
        Some(Value::Map(m)) => m,
        _ => &empty,
    };
    if let Some(Value::Map(fjobs)) = fm.get_mut("jobs") {
        for (id, fj) in fjobs.iter_mut() {
            let Value::Map(fjm) = fj else { continue };
            let ojm = match ojobs.get(id) {
                Some(Value::Map(m)) => m,
                _ => &empty,
            };
            for key in ["timeout-minutes", "permissions"] {
                if !ojm.contains_key(key) {
                    fjm.remove(key);
                }
            }
        }
    }
    (o, f)
}

/// `unfixable`: the cases which keep findings after fixing, because the fixers skip shapes they do not understand
/// instead of guessing. The value is the number of findings left by ID.
fn unfixable(name: &str) -> BTreeMap<String, usize> {
    match name {
        "crafted_flow_style.yaml" => BTreeMap::from([("missing-timeout".to_string(), 3)]),
        _ => BTreeMap::new(),
    }
}

/// `TestFixers`: the fixes of missing-timeout, missing-permissions and unused-ignore applied to real workflows and to
/// crafted ones in testdata/fix. The expected files are NAME.fixed.yaml for the safe fixes, and NAME.unsafe.yaml when
/// applying the unsafe fixes too gives another result.
#[test]
fn fixers() {
    let dir = common::testdata().join("fix");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.ends_with(".yaml") && !n.ends_with(".fixed.yaml") && !n.ends_with(".unsafe.yaml")
        })
        .collect();
    files.sort();
    assert!(files.len() >= 30, "testdata/fix must have the workflows to fix but got {}", files.len());
    let cfg = fixer_config("");
    let mut failures = Vec::new();
    for f in &files {
        if let Err(e) = check_fixer_case(f, &cfg) {
            failures.push(format!("{}: {e}", f.file_name().unwrap().to_string_lossy()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

fn check_fixer_case(f: &Path, cfg: &Config) -> Result<(), String> {
    let name = f.file_name().unwrap().to_string_lossy().to_string();
    let base = f.with_extension("");
    let src = std::fs::read(f).unwrap();

    let (safe, n_safe, _) = fix_with(&src, cfg, FixMode::Safe);
    let (unsafe_, n_unsafe, left) = fix_with(&src, cfg, FixMode::Unsafe);

    let want_safe = std::fs::read(base.with_extension("fixed.yaml"))
        .map_err(|_| format!("{}.fixed.yaml is missing", base.display()))?;
    if want_safe != safe {
        return Err(format!("safe fixes:\n{}", jactionlint_fix::unified_diff("want", "got", &want_safe, &safe)));
    }
    let want_unsafe = std::fs::read(base.with_extension("unsafe.yaml")).unwrap_or(want_safe);
    if want_unsafe != unsafe_ {
        return Err(format!("unsafe fixes:\n{}", jactionlint_fix::unified_diff("want", "got", &want_unsafe, &unsafe_)));
    }
    if n_unsafe < n_safe {
        return Err(format!("unsafe mode applied {n_unsafe} fixes, less than {n_safe} of the safe mode"));
    }

    // What the fixers leave are the findings they cannot fix, and they have no fix at all
    let mut got_left = BTreeMap::new();
    for e in &left {
        if e.fix.is_some() {
            return Err(format!("a finding with a fix is left: {e:?}"));
        }
        *got_left.entry(e.id.clone()).or_insert(0) += 1;
    }
    if got_left != unfixable(&name) {
        return Err(format!("findings left after fixing: {got_left:?}"));
    }

    // Fixing is idempotent
    for (mode, out) in [(FixMode::Safe, &safe), (FixMode::Unsafe, &unsafe_)] {
        let (again, n, _) = fix_with(out, cfg, mode);
        if n != 0 || &again != out {
            return Err(format!("fixing again changed the file ({n} fixes):\n{}", String::from_utf8_lossy(&again)));
        }
    }

    // Only the lines of the fixes were added to the workflow: the rest means the same
    for out in [&safe, &unsafe_] {
        let (orig, fixed) = doc_without_additions(out, &src);
        if orig != fixed {
            return Err(format!("the fix changed more than it adds:\n{orig:?}\n{fixed:?}"));
        }
    }

    // A file with CRLF line endings is fixed with CRLF line endings
    let (got_crlf, _, _) = fix_with(&to_crlf(&src), cfg, FixMode::Unsafe);
    if to_crlf(&unsafe_) != got_crlf {
        return Err(format!("CRLF:\n{}", jactionlint_fix::unified_diff("want", "got", &to_crlf(&unsafe_), &got_crlf)));
    }
    if String::from_utf8_lossy(&got_crlf).replace("\r\n", "").contains('\n') {
        return Err("the CRLF file got a bare LF".into());
    }
    Ok(())
}

/// `TestFixTimeoutOptions`.
#[test]
fn fix_timeout_options() {
    let src = "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let tests = [
        ("default-minutes", "  missing-timeout:\n    default-minutes: 12\n", "    timeout-minutes: 12\n"),
        (
            "lowered to the maximum",
            "  missing-timeout:\n    default-minutes: 45\n  timeout-too-long:\n    max: 20\n",
            "    timeout-minutes: 20\n",
        ),
        (
            "the maximum is not a limit for a smaller default",
            "  missing-timeout:\n    default-minutes: 5\n  timeout-too-long:\n    max: 20\n",
            "    timeout-minutes: 5\n",
        ),
        (
            "a fractional maximum is rounded down",
            "  missing-timeout:\n    default-minutes: 45\n  timeout-too-long:\n    max: 20.5\n",
            "    timeout-minutes: 20\n",
        ),
    ];
    for (what, rules, want) in tests {
        let cfg = config(&format!("rules:\n{rules}  unused-ignore: error\n"));
        let (out, n, left) = fix_with(src.as_bytes(), &cfg, FixMode::Safe);
        assert!(n == 1 && left.is_empty(), "{what}: {n} fixes, left {left:?}");
        let want = src.replacen("    steps:", &format!("{want}    steps:"), 1);
        assert_eq!(String::from_utf8(out.clone()).unwrap(), want, "{what}");
        // The result does not trigger timeout-too-long
        let errs = lint_path(&cfg, "test.yaml", &out);
        assert!(errs.is_empty(), "{what}: the fixed workflow must be clean: {errs:?}");
    }

    for bad in ["-1", "1.5", "abc"] {
        let src = format!("rules:\n  missing-timeout:\n    default-minutes: {bad}\n");
        assert!(parse_config(src.as_bytes()).is_err(), "default-minutes: {bad} must be rejected");
    }
}

/// `TestNoFixForMissingTimeoutWithoutDefaultMinutes`.
#[test]
fn no_fix_for_missing_timeout_without_default_minutes() {
    let src = b"on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    for rules in ["", "  timeout-too-long:\n    max: 20\n"] {
        let cfg = config(&format!("rules:\n{rules}  missing-timeout: error\n  unused-ignore: error\n"));
        let (out, n, left) = fix_with(src, &cfg, FixMode::Unsafe);
        assert!(n == 0 && out == src, "{rules:?}: the file must not be changed without default-minutes: {n} fixes");
        assert!(
            left.len() == 1 && left[0].id == "missing-timeout" && left[0].fix.is_none(),
            "{rules:?}: want one missing-timeout finding without a fix, got {left:?}"
        );
        assert!(left[0].message.contains("timeout-minutes"), "{rules:?}: {:?}", left[0].message);
    }
}

/// `TestFixOnlyWhenTheRuleIsEnabled`.
#[test]
fn fix_only_when_the_rule_is_enabled() {
    let src = b"on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let cfg = config("rules:\n  missing-timeout: off\n");
    let (out, n, _) = fix_with(src, &cfg, FixMode::Unsafe);
    assert!(n == 0 && out == src, "no rule is enabled but {n} fixes were applied");
}

/// `TestFixerErrorsCarryTheFix`.
#[test]
fn fixer_errors_carry_the_fix() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: gh pr list\n";
    let errs = lint_path(&fixer_config(""), "test.yaml", src.as_bytes());
    let timeouts = with_id(&errs, "missing-timeout");
    let perms = with_id(&errs, "missing-permissions");
    assert!(timeouts.len() == 2 && perms.len() == 2, "want 2 findings of each rule: {errs:?}");
    for e in timeouts {
        let f = e.fix.as_ref().expect("missing-timeout fix");
        assert!(!f.unsafe_ && f.edits.len() == 1, "missing-timeout fix: {f:?}");
    }
    // Every job of the workflow reports the same fix, so applying one applies all
    let (a, b) = (perms[0].fix.as_ref().unwrap(), perms[1].fix.as_ref().unwrap());
    assert!(a.unsafe_ && a == b, "missing-permissions fixes: {a:?} {b:?}");
    assert_eq!(a.description, "Add permissions: contents: read");
}

/// `TestFixNoTrailingNewline`.
#[test]
fn fix_no_trailing_newline() {
    let src = b"on: push\njobs:\n  a:\n    runs-on: ubuntu-latest";
    let (out, n, _) = fix_with(src, &fixer_config(""), FixMode::Unsafe);
    let want =
        "on: push\n\npermissions:\n  contents: read\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 30";
    assert_eq!((n, String::from_utf8(out).unwrap().as_str()), (2, want));
}

/// `TestFixUnusedIgnoreKeepsTheUsedPatterns`.
#[test]
fn fix_unused_ignore_keeps_the_used_patterns() {
    let src = "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n"
        .to_string()
        + "      # jactionlint ignore=template-injection, no-match\n"
        + "      - run: echo ${{ github.event.issue.title }}\n";
    let (out, n, left) = fix_with(src.as_bytes(), &fixer_config(""), FixMode::Safe);
    let want = src.replacen("template-injection, no-match", "template-injection", 1);
    assert!(n == 1 && left.is_empty(), "{n} fixes, left {left:?}");
    assert_eq!(String::from_utf8(out).unwrap(), want);
}

/// `TestRequirePermissionsReusableMessage`: a workflow which is also reusable gets an unsafe fix, the others a fix and
/// the plain message.
#[test]
fn require_permissions_reusable_message() {
    const JOB: &str = "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let cfg = config("rules:\n  missing-permissions: error\n");
    let lint = |src: &str| lint_path(&cfg, "test.yaml", src.as_bytes());
    let errs = lint(&format!("on:\n  workflow_call:\n{JOB}"));
    assert!(errs.is_empty(), "workflow_call only: {errs:?}");
    let errs = lint(&format!("on:\n  workflow_call:\n  push:\n{JOB}"));
    assert_eq!(errs.len(), 1, "workflow_call and push: {errs:?}");
    assert!(errs[0].fix.as_ref().is_some_and(|f| f.unsafe_), "workflow_call and push: {:?}", errs[0].fix);
    assert!(errs[0].message.contains("fix is unsafe") && errs[0].message.contains("workflow_call"));
    let errs = lint(&format!("on: push\n{JOB}"));
    assert!(
        errs.len() == 1 && errs[0].fix.is_some() && !errs[0].message.contains("workflow_call"),
        "push only: {errs:?}"
    );
}

/// An action which is not known to only read the repository makes the fix unsafe also inside a `parallel:` group,
/// where v2 does not look and gives a safe fix.
#[test]
fn require_permissions_parallel_action_is_unsafe() {
    let cfg = config("rules:\n  missing-permissions: error\n");
    let lint = |inner: &str| {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - parallel:\n          - {inner}\n          - run: echo\n"
        );
        lint_path(&cfg, "test.yaml", src.as_bytes())
    };
    let errs = lint("uses: some/writer-action@v1");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].fix.as_ref().is_some_and(|f| f.unsafe_), "an unknown action in parallel: {:?}", errs[0].fix);
    let errs = lint("uses: actions/checkout@v4");
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].fix.as_ref().is_some_and(|f| !f.unsafe_), "a read-only action in parallel: {:?}", errs[0].fix);
}

/// `ruleConfig("anonymous-definition")`.
fn anonymous_config() -> Config {
    config("rules:\n  missing-timeout: off\n  anonymous-definition: error\n")
}

/// `TestAnonymousDefinition`, the cases with a fix: the fixed source is clean.
#[test]
fn anonymous_definition_fixes() {
    let cases: Vec<(&str, &str, String, String)> = vec![
        (
            "workflow and job",
            ".github/workflows/ci-build.yaml",
            format!("on: push\njobs:\n  build:\n{JOB}"),
            format!("name: ci-build\non: push\njobs:\n  build:\n    name: build\n{JOB}"),
        ),
        (
            "after a comment and a document start",
            "ci.yaml",
            format!("# comment\n---\n\non: push\njobs:\n  b:\n{JOB}"),
            format!("# comment\n---\n\nname: ci\non: push\njobs:\n  b:\n    name: b\n{JOB}"),
        ),
        (
            "the name of the file is quoted when it must be",
            "on.yaml",
            format!("on: push\njobs:\n  true:\n    name: x\n{JOB}"),
            format!("name: \"on\"\non: push\njobs:\n  true:\n    name: x\n{JOB}"),
        ),
        (
            "a name which looks like a number is quoted",
            "2024.yaml",
            format!("on: push\njobs:\n  a:\n    name: x\n{JOB}"),
            format!("name: \"2024\"\non: push\njobs:\n  a:\n    name: x\n{JOB}"),
        ),
        (
            "stdin uses the ID of the only job",
            "<stdin>",
            format!("on: push\njobs:\n  only-job:\n    name: x\n{JOB}"),
            format!("name: only-job\non: push\njobs:\n  only-job:\n    name: x\n{JOB}"),
        ),
        (
            "job with a comment after the key and a CRLF source",
            "ci.yaml",
            "name: x\r\non: push\r\njobs:\r\n  build: # the build\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: echo\r\n".into(),
            "name: x\r\non: push\r\njobs:\r\n  build: # the build\r\n    name: build\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: echo\r\n".into(),
        ),
    ];
    let cfg = anonymous_config();
    for (what, path, src, want) in cases {
        for e in with_id(&lint_path(&cfg, path, src.as_bytes()), "anonymous-definition") {
            assert!(e.fix.as_ref().is_none_or(|f| !f.unsafe_), "{what}: the fix must be safe: {:?}", e.fix);
        }
        let (got, after) = fix_and_lint(&cfg, path, &src, FixMode::Safe);
        assert_eq!(got, want, "{what}");
        assert!(after.is_empty(), "{what}: the fixed source is not clean: {after:?}");
    }
    // The cases without a fix
    for (what, path, src) in [
        ("named workflow and job", "ci.yaml", format!("name: CI\non: push\njobs:\n  build:\n    name: Build\n{JOB}")),
        (
            "stdin with several jobs has no workflow fix",
            "<stdin>",
            format!("on: push\njobs:\n  a:\n    name: x\n{JOB}  b:\n    name: y\n{JOB}"),
        ),
        (
            "job in the flow style has no fix",
            "ci.yaml",
            "name: x\non: push\njobs:\n  build: {runs-on: ubuntu-latest, steps: [{run: echo}]}\n".into(),
        ),
    ] {
        for e in with_id(&lint_path(&cfg, path, src.as_bytes()), "anonymous-definition") {
            assert!(e.fix.is_none(), "{what}: unexpected fix {:?}", e.fix);
        }
    }
}

/// `TestFixConcurrencyLimits`.
#[test]
fn fix_concurrency_limits() {
    const GROUP: &str = "${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}";
    let block = format!("\nconcurrency:\n  group: {GROUP}\n  cancel-in-progress: true\n");
    let tests: Vec<(&str, String, String)> = vec![
        (
            "pull request only",
            "name: CI\non:\n  pull_request:\n    branches: [main]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(),
            format!("name: CI\non:\n  pull_request:\n    branches: [main]\n{block}jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n"),
        ),
        (
            "flow list of events",
            "on: [pull_request]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(),
            format!("on: [pull_request]\n{block}jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n"),
        ),
        (
            "pull_request_target, after permissions, with four spaces",
            "on:\n    pull_request_target:\npermissions: {}\njobs:\n    test:\n        runs-on: ubuntu-latest\n        steps:\n            - run: make\n".into(),
            format!("on:\n    pull_request_target:\n\nconcurrency:\n    group: {GROUP}\n    cancel-in-progress: true\npermissions: {{}}\njobs:\n    test:\n        runs-on: ubuntu-latest\n        steps:\n            - run: make\n"),
        ),
        (
            "comment after the trigger stays with it",
            "on:\n  pull_request: # CI\n\n# jobs\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(),
            format!("on:\n  pull_request: # CI\n{block}\n# jobs\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n"),
        ),
        (
            "CRLF",
            "on: pull_request\r\njobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: make\r\n".into(),
            format!(
                "on: pull_request\r\n{}jobs:\r\n  test:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: make\r\n",
                block.replace('\n', "\r\n")
            ),
        ),
        // What must not get the block
        ("push too", "on: [push, pull_request]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
        ("manual run too", "on:\n  pull_request:\n  workflow_dispatch:\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
        ("tags too", "on:\n  pull_request:\n  push:\n    tags: ['v*']\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
        ("release too", "on:\n  pull_request:\n  release:\n    types: [published]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
        ("a job with an environment", "on: pull_request\njobs:\n  preview:\n    runs-on: ubuntu-latest\n    environment: preview\n    steps:\n      - run: make\n".into(), String::new()),
        ("a job that publishes", "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n".into(), String::new()),
        ("a job that deploys", "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: wrangler deploy\n".into(), String::new()),
        ("a job with its own concurrency", "on: pull_request\njobs:\n  a:\n    runs-on: ubuntu-latest\n    concurrency: x\n    steps:\n      - run: make\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
        ("an anchor", "on: pull_request\nx-steps: &steps\n  - run: make\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: *steps\n".into(), String::new()),
        ("a flow mapping for the whole file", "{on: pull_request, jobs: {test: {runs-on: ubuntu-latest, steps: [{run: make}]}}}\n".into(), String::new()),
        ("a multi-line flow mapping for the events", "on: {\n  pull_request: {}\n}\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n".into(), String::new()),
    ];
    let cfg = config("rules:\n  missing-timeout: off\n  concurrency-limits: error\n");
    let again_cfg =
        config("rules:\n  missing-timeout: off\n  concurrency-limits: error\n  concurrency-cancels-prs: error\n");
    for (what, src, want) in tests {
        let errs: Vec<Error> =
            lint_path(&cfg, "ci.yaml", src.as_bytes()).into_iter().filter(|e| e.id == "concurrency-limits").collect();
        assert_eq!(errs.len(), 1, "{what}: want one finding but got {errs:?}");
        let e = &errs[0];
        if want.is_empty() {
            assert!(e.fix.is_none(), "{what}: want no fix but got {:?}", e.fix);
            continue;
        }
        assert!(e.fix.as_ref().is_some_and(|f| !f.unsafe_), "{what}: want a safe fix but got {:?}", e.fix);
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
        assert_eq!((n, String::from_utf8(got.clone()).unwrap()), (1, want), "{what}");
        // The fixed file is clean for the rule, and for the rule that wants a group per pull request
        let left: Vec<Error> = lint_path(&again_cfg, "ci.yaml", &got)
            .into_iter()
            .filter(|e| e.id == "concurrency-limits" || e.id == "concurrency-cancels-prs")
            .collect();
        assert!(left.is_empty(), "{what}: the fixed file still has {left:?}");
    }
}

/// `TestRuleTimeoutCheckStepTimeoutsFix`.
#[test]
fn timeout_check_step_timeouts_fix() {
    let src = std::fs::read(common::testdata().join("timeout_check/step_timeouts.yaml")).unwrap();
    const RULES: &str = "profile: default\nrules:\n  missing-timeout:\n    default-minutes: 15\n";
    let lint = |cfg: &str| -> Vec<Error> {
        lint_path(&config(cfg), "test.yaml", &src).into_iter().filter(|e| e.kind == "timeout-check").collect()
    };
    // Without the option the job is still reported, and the fix adds a job-level timeout
    let errs = lint(RULES);
    assert_eq!(errs.len(), 4, "{errs:?}");
    for e in &errs {
        assert!(e.fix.is_some(), "wanted a fix for {e:?}");
    }
    // With the option the accepted jobs have neither a finding nor a fix
    let errs = lint(&format!("{RULES}    accept-step-timeouts: true\n"));
    assert_eq!(errs.len(), 2, "{errs:?}");
    for e in &errs {
        assert!(e.line != 3 && e.line != 10, "a job whose steps all set timeout-minutes must be accepted: {e:?}");
    }
}

/// The edits are offsets in the file as it was read: a byte order mark counts, as in v2 (`Workflow.Source`). The
/// first line then does not start with "on:", so the permissions have the reason of a shape the fix does not edit.
#[test]
fn fix_offsets_count_the_byte_order_mark() {
    let src = "\u{feff}on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let (out, n, left) = fix_with(src.as_bytes(), &fixer_config(""), FixMode::Unsafe);
    let want = "\u{feff}on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: 30\n    steps:\n      - run: echo\n";
    assert_eq!(String::from_utf8(out).unwrap(), want);
    assert!(n == 1 && left.len() == 1 && left[0].id == "missing-permissions", "{n} fixes, left {left:?}");
    assert_eq!(left[0].no_fix.as_ref().map(|n| n.code), Some(jactionlint_core::NoFixCode::UnsupportedShape));
}

// source_write_invariants_test.go

/// `ignoreDirectiveLine`: a line of a comment only which is an ignore directive: `# jactionlint ignore=`, its older
/// spelling `# actionlint ignore=`, or `# zizmor: ignore[`.
fn is_ignore_directive(trimmed: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^#\s*(j?actionlint\s+ignore=|zizmor:\s*ignore\[)").unwrap());
    RE.is_match(trimmed)
}

/// `keptLines`: the lines of the source which a fix leaves as they are: every `uses:` line (with its version comment)
/// and every line of a comment only but the ignore comments. The BOM is not part of the first line.
fn kept_lines(src: &str) -> Vec<String> {
    let mut kept = Vec::new();
    for line in src.replace("\r\n", "\n").split('\n') {
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        let trim = line.trim();
        // unused-ignore removes an ignore directive which suppresses nothing: that is its fix. Ordinary comments that
        // merely contain the word stay checked
        if is_ignore_directive(trim) {
            continue;
        }
        if trim.contains("uses:") || trim.starts_with('#') {
            kept.push(line.to_string());
        }
    }
    kept
}

/// `TestFixKeepsCommentsUsesAndLineEndingsForEveryFixture`: over every workflow of testdata/fix, in each variant of
/// line ends and BOM, applying the fixes keeps every `uses:` line with the comment after it and every comment line;
/// LF stays LF, CRLF stays CRLF and a BOM stays the first three bytes.
#[test]
fn fix_keeps_comments_uses_and_line_endings_for_every_fixture() {
    let cfg = fixer_config("");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(common::testdata().join("fix"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.ends_with(".yaml") && !n.ends_with(".fixed.yaml") && !n.ends_with(".unsafe.yaml")
        })
        .collect();
    files.sort();
    assert!(files.len() >= 30, "testdata/fix must have the workflows but got {}", files.len());
    let mut failures = Vec::new();
    for f in &files {
        let raw = std::fs::read_to_string(f).unwrap();
        let lf = raw.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        let variants = [
            ("lf", lf.clone()),
            ("crlf", crlf.clone()),
            ("bom-lf", format!("\u{feff}{lf}")),
            ("bom-crlf", format!("\u{feff}{crlf}")),
        ];
        for (vname, content) in &variants {
            for (mname, mode) in [("safe", FixMode::Safe), ("unsafe", FixMode::Unsafe)] {
                let name = format!("{}/{vname}/{mname}", f.file_name().unwrap().to_string_lossy());
                let (out, _, _) = fix_with(content.as_bytes(), &cfg, mode);
                let got = String::from_utf8(out).unwrap();
                let mut have: BTreeMap<String, usize> = BTreeMap::new();
                for l in got.replace("\r\n", "\n").split('\n') {
                    *have.entry(l.strip_prefix('\u{feff}').unwrap_or(l).to_string()).or_default() += 1;
                }
                for l in kept_lines(content) {
                    match have.get_mut(&l) {
                        Some(n) if *n > 0 => *n -= 1,
                        _ => failures.push(format!("{name}: the fix lost or edited this line: {l:?}")),
                    }
                }
                if content.starts_with('\u{feff}') != got.starts_with('\u{feff}') {
                    failures.push(format!("{name}: the BOM was added or removed"));
                }
                let (lfs, crlfs) = (got.matches('\n').count(), got.matches("\r\n").count());
                if content.contains("\r\n") && lfs != crlfs {
                    failures.push(format!("{name}: a CRLF file got {} bare LF line endings", lfs - crlfs));
                } else if !content.contains("\r\n") && crlfs != 0 {
                    failures.push(format!("{name}: an LF file got {crlfs} CRLF line endings"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
