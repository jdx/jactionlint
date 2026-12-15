//! The tests of fix_source_test.go: the helpers which find where the fixes of missing-timeout and missing-permissions
//! insert lines (`jactionlint_fix::source`), checked by fixing files with the linter.
//!
//! `fix_with` is the one of tests/fix_rules.rs (v2's `fixWith`): it lints a source and applies the fixes in a loop.

mod common;

use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::{Config, parse_config};
use jactionlint_fix::SrcDoc;
use jactionlint_fix::engine::{FixMode, MAX_FIX_PASSES, apply_fixes};
use jactionlint_rules::rules::require_permissions::fix::fix_missing_permissions;
use jactionlint_rules::support::source::SourceIndex;
use jactionlint_workflow::ast::Workflow;

/// `fixerIDs`.
const FIXER_IDS: &[&str] = &["missing-timeout", "missing-permissions", "unused-ignore"];

/// `fixerConfig`, with the correctness profile of the Go tests.
fn fixer_config() -> Config {
    let src = "profile: default\nrules:\n  missing-permissions: error\n  missing-timeout:\n    default-minutes: 30\n  unused-ignore: error\n";
    common::with_test_profile(parse_config(src.as_bytes()).unwrap())
}

/// `fixWith`: lints the source and applies the fixes of [`FIXER_IDS`] until nothing changes. It returns the new source,
/// the number of the fixes applied and the findings left from [`FIXER_IDS`].
fn fix_with(src: &[u8], cfg: &Config, mode: FixMode) -> (Vec<u8>, usize, Vec<Error>) {
    let opts = LinterOptions { config: Some(cfg.clone()), ..Default::default() };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let mut src = src.to_vec();
    let mut total = 0;
    let mut pass = 0;
    loop {
        let mine: Vec<Error> = l
            .lint("test.yaml", &src, None)
            .unwrap()
            .into_iter()
            .filter(|e| FIXER_IDS.contains(&e.id.as_str()))
            .collect();
        let (out, n) = apply_fixes(&src, &mine, mode);
        if n == 0 || pass >= MAX_FIX_PASSES {
            return (src, total, mine);
        }
        total += n;
        src = out;
        pass += 1;
    }
}

/// `Parse`: the workflow, or None when it does not parse or has an error.
fn parse(src: &[u8]) -> Result<Workflow, String> {
    match jactionlint_workflow::parse(std::str::from_utf8(src).map_err(|e| e.to_string())?) {
        (Some(w), errs) if errs.is_empty() => Ok(w),
        (_, errs) => Err(format!("{errs:?}")),
    }
}

fn job_name(w: &Workflow) -> Option<String> {
    w.jobs.as_ref()?.get("a")?.name.as_ref().map(|n| n.value.clone())
}

fn events(w: &Workflow) -> usize {
    w.on.as_ref().map_or(0, Vec::len)
}

/// `TestFixesAroundMultiLineValues`: a fix never inserts a line inside a value which spans several lines, whatever the
/// continuation lines look like. The fixed file parses as the same workflow plus the new keys, and has no finding
/// left; or the file is left alone.
#[test]
fn fixes_around_multi_line_values() {
    const STEPS: &str = "    steps:\n      - run: echo\n";
    // The expected name of the job a, or "" when it has none
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "flow sequence closed at the indent of the key",
            format!("on: [push,\n  pull_request\n]\njobs:\n  a:\n    runs-on: ubuntu-latest\n{STEPS}"),
            "",
        ),
        (
            "flow mapping closed at the indent of the key",
            format!(
                "on: {{push: {{branches: [main]}},\n  pull_request: {{}}\n}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n{STEPS}"
            ),
            "",
        ),
        (
            "flow mapping with items at the indent of the key",
            format!("on: {{\npush: {{}},\npull_request: {{}}\n}}\njobs:\n  a:\n    runs-on: ubuntu-latest\n{STEPS}"),
            "",
        ),
        (
            "runs-on as a flow sequence closed at the indent of the key",
            format!("on: push\njobs:\n  a:\n    runs-on: [ubuntu-latest,\n      self-hosted\n    ]\n{STEPS}"),
            "",
        ),
        (
            "double-quoted name continued at the indent of the key",
            format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    name: \"first\n    second\"\n{STEPS}"),
            "first second",
        ),
        (
            "double-quoted name with an escaped quote",
            format!(
                "on: push\njobs:\n  a:\n    name: \"say \\\"hi\\\"\n      there\"\n    runs-on: ubuntu-latest\n{STEPS}"
            ),
            "say \"hi\" there",
        ),
        (
            "single-quoted name with a doubled quote",
            format!("on: push\njobs:\n  a:\n    name: 'it''s\n    fine'\n    runs-on: ubuntu-latest\n{STEPS}"),
            "it's fine",
        ),
        (
            "quoted continuation that looks like a key",
            format!(
                "on: push\njobs:\n  a:\n    name: \"first\n    runs-on: x\n    last\"\n    runs-on: ubuntu-latest\n{STEPS}"
            ),
            "first runs-on: x last",
        ),
        (
            "quoted continuation that looks like a comment",
            format!(
                "on: push\njobs:\n  a:\n    name: \"first\n    # not a comment\n    last\"\n    runs-on: ubuntu-latest\n{STEPS}"
            ),
            "first # not a comment last",
        ),
        (
            "double-quoted runs-on continued at the indent of the key",
            format!("on: push\njobs:\n  a:\n    runs-on: \"ubuntu-\n    latest\"\n{STEPS}"),
            "",
        ),
        (
            "double-quoted runs-on with escapes",
            format!("on: push\njobs:\n  a:\n    runs-on: \"ubuntu\\\"\n    -latest\"\n{STEPS}"),
            "",
        ),
        (
            "single-quoted runs-on with a doubled quote",
            format!("on: push\njobs:\n  a:\n    runs-on: 'ubuntu''\n    -latest'\n{STEPS}"),
            "",
        ),
        ("quoted on", format!("on: \"push\n\"\njobs:\n  a:\n    runs-on: ubuntu-latest\n{STEPS}"), ""),
        (
            "plain multi-line name",
            format!("on: push\njobs:\n  a:\n    name: first\n      second\n    runs-on: ubuntu-latest\n{STEPS}"),
            "first second",
        ),
        (
            "plain multi-line runs-on",
            format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n      # c\n{STEPS}"),
            "",
        ),
        (
            "on with a multi-line quoted event",
            format!("\"on\": \"push\"\njobs:\n  a:\n    runs-on: ubuntu-latest\n{STEPS}"),
            "",
        ),
    ];
    let cfg = fixer_config();
    for (what, src, want_name) in cases {
        // The Go test skips a fixture which the YAML parser or the workflow parser rejects; v2 accepts every one
        jactionlint_yaml::load_raw(&src)
            .unwrap_or_else(|e| panic!("{what}: the YAML parser rejects the fixture: {e:?}"));
        let before = parse(src.as_bytes()).unwrap_or_else(|e| panic!("{what}: not a valid workflow: {e}"));
        let (out, n, left) = fix_with(src.as_bytes(), &cfg, FixMode::Unsafe);
        let out_text = String::from_utf8_lossy(&out);
        let after = parse(&out)
            .unwrap_or_else(|e| panic!("{what}: the fixed file does not parse ({n} fixes): {e}\n{out_text}"));
        assert_eq!(events(&after), events(&before), "{what}: the events changed\n{out_text}");
        assert_eq!(job_name(&after), job_name(&before), "{what}: the job name changed\n{out_text}");
        if !want_name.is_empty() {
            assert_eq!(job_name(&after).as_deref(), Some(want_name), "{what}: job name\n{out_text}");
        }
        if n == 0 {
            assert_eq!(out_text, src, "{what}: no fix applied but the file changed");
            continue;
        }
        // What was fixed is fixed, and nothing else broke
        assert!(left.is_empty(), "{what}: findings left after the fixes: {left:?}\n{out_text}");
        let timeout = after.jobs.as_ref().and_then(|j| j.get("a")).and_then(|j| j.timeout_minutes.as_ref());
        assert!(
            after.permissions.is_some() && timeout.is_some(),
            "{what}: permissions or timeout-minutes missing after {n} fixes:\n{out_text}"
        );
    }
}

/// `TestFixesInAnIndentedRootMapping`: a workflow whose root mapping is indented gets its new keys at that
/// indentation.
#[test]
fn fixes_in_an_indented_root_mapping() {
    let src = "  on: push\n  jobs:\n    a:\n      runs-on: ubuntu-latest\n      steps:\n        - run: echo\n";
    parse(src.as_bytes()).unwrap_or_else(|e| panic!("the fixture does not parse: {e}"));
    let (out, n, left) = fix_with(src.as_bytes(), &fixer_config(), FixMode::Unsafe);
    let out_text = String::from_utf8_lossy(&out);
    let after = parse(&out).unwrap_or_else(|e| panic!("the fixed file does not parse: {e}\n{out_text}"));
    assert!(n == 2 && left.is_empty(), "{n} fixes, left {left:?}\n{out_text}");
    let jobs = after.jobs.as_ref().unwrap();
    assert!(
        after.permissions.is_some() && jobs.len() == 1 && jobs["a"].timeout_minutes.is_some(),
        "permissions or the job are wrong after the fixes:\n{out_text}"
    );
    let want = "  on: push\n\n  permissions:\n    contents: read\n  jobs:\n";
    assert!(out_text.starts_with(want), "want the file to start with {want:?} but got\n{out_text}");
}

/// `TestFixesInAnIndentedCRLFFile`: the fixes keep the CRLF line breaks and the indentation of a file whose root keys
/// are indented.
#[test]
fn fixes_in_an_indented_crlf_file() {
    let src = "# comment\r\n---\r\n  on: push\r\n  jobs:\r\n    a:\r\n      runs-on: ubuntu-latest\r\n      steps:\r\n        - run: echo\r\n";
    parse(src.as_bytes()).unwrap_or_else(|e| panic!("the fixture does not parse: {e}"));
    let (out, n, left) = fix_with(src.as_bytes(), &fixer_config(), FixMode::Unsafe);
    let out_text = String::from_utf8_lossy(&out);
    let after = parse(&out).unwrap_or_else(|e| panic!("the fixed file does not parse: {e}\n{out_text:?}"));
    let timeout = after.jobs.as_ref().and_then(|j| j.get("a")).and_then(|j| j.timeout_minutes.as_ref());
    assert!(
        n == 2 && left.is_empty() && after.permissions.is_some() && timeout.is_some() && events(&after) == 1,
        "{n} fixes, left {left:?}:\n{out_text:?}"
    );
    assert!(!out_text.replace("\r\n", "").contains('\n'), "a line break which is not CRLF was added: {out_text:?}");
}

/// `TestFixesLeaveUnicodeLineBreaksAlone`.
#[test]
fn fixes_leave_unicode_line_breaks_alone() {
    let cfg = fixer_config();
    for br in ["\u{85}", "\u{2028}", "\u{2029}"] {
        for (name, body) in [
            ("plain scalar", format!("    name: x{br}y\n")),
            ("comment", format!("    # a{br}b\n    name: x\n")),
            ("quoted string", format!("    name: \"x{br}y\"\n")),
        ] {
            let src =
                format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n{body}    steps:\n      - run: echo\n");
            assert!(
                SrcDoc::new(src.as_bytes()).is_none() && !SourceIndex::new(src.as_bytes()).valid,
                "{br:?} in a {name}: the helpers must refuse the document"
            );
            let (out, n, _) = fix_with(src.as_bytes(), &cfg, FixMode::Unsafe);
            assert!(n == 0 && out == src.as_bytes(), "{br:?} in a {name}: the file must not be changed: {n} fixes");
        }
    }
}

/// `TestPermissionsFixIsUnsafeWithContainers`.
#[test]
fn permissions_fix_is_unsafe_with_containers() {
    for extra in [
        "    container: ghcr.io/o/private:1\n",
        "    container: ubuntu:24.04\n",
        "    container:\n      image: example.com/o/i:1\n      credentials:\n        username: u\n        password: ${{ secrets.P }}\n",
        "    services:\n      db:\n        image: ghcr.io/o/db:1\n",
        "    services:\n      db:\n        image: postgres:16\n",
    ] {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n{extra}    steps:\n      - uses: actions/checkout@v4\n"
        );
        let (w, _) = jactionlint_workflow::parse(&src);
        let f = fix_missing_permissions(&w.unwrap(), src.as_bytes());
        assert!(f.as_ref().is_some_and(|f| f.unsafe_), "a workflow with {extra:?} must get an unsafe fix: {f:?}");
    }
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let (w, _) = jactionlint_workflow::parse(src);
    let f = fix_missing_permissions(&w.unwrap(), src.as_bytes());
    assert!(f.as_ref().is_some_and(|f| !f.unsafe_), "a plain read-only workflow keeps its safe fix: {f:?}");
}
