//! Parity with the Go implementation on the golden files of testdata/format, which the Go tests
//! `TestLinterFormatErrorMessageOK`, `TestLinterFormatErrorMessageInSARIF` and `TestNativeJSONFormatsAreTheSameAsTemplates`
//! read.
//!
//! Two checks, as the printers are ported before the rules which find the findings of test.yaml:
//!
//! - `printers_reproduce_the_goldens`: the findings of test.json, with the region that the linter fills in, printed
//!   in each format, give the golden bytes. The templates of v2 which made test.md and test.sarif are Go templates;
//!   their Tera versions (below and in tests/format/sarif_template.tera) must give the same text, and for the SARIF
//!   template the same JSON. This check must always pass.
//! - `native_sarif_reproduces_the_fixes_golden`: the findings of fixes.json (safe, unsafe, conflicting and invalid
//!   fixes, a reason without a fix and a baselined finding) printed in the native `sarif` format give fixes.sarif,
//!   which the SARIF printer of v2 wrote.
//! - `ported_findings_print_like_the_goldens`: test.yaml linted by the linter and printed in each format gives what
//!   the goldens give for the findings of the ported rules. This check must always pass.
//! - `lint_and_print`: test.yaml linted by the linter and printed must give the golden bytes. It needs every rule of
//!   the findings of test.yaml, so the files which differ are listed in tests/format_golden_gaps.txt, like
//!   tests/golden_gaps.txt. Run with `UPDATE_GOLDEN_GAPS=1` to rewrite the list.

use std::path::{Path, PathBuf};

mod common;

use std::sync::Arc;

use arbitre::diagnostic::{fill_region, source_lines};
use arbitre::format::{FileResult, Printer, PrinterOptions, RunInfo};
use arbitre::project::Project;
use arbitre::{Error, Linter, LinterOptions, Output};
use arbitre_config::Config;
use arbitre_core::{Fix, NoFix, NoFixCode, Severity, TextEdit};
use serde_json::Value;

const GAPS_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/format_golden_gaps.txt");

/// The path of test.yaml in the goldens, relative to the root of the repository.
const INPUT: &str = "testdata/format/test.yaml";

/// The Tera version of the v2 template which made test.md (testdata/format/README.md):
/// `{{range $ := .}}### Error at line {{$.Line}}, col {{$.Column}} of `{{$.Filepath}}`\n\n{{$.Message}}\n\n```\n{{$.Snippet}}\n```\n\n{{end}}`
const MARKDOWN_TEMPLATE: &str = "{% for f in findings %}### Error at line {{ f.line }}, col {{ f.column }} of `{{ f.filepath }}`\\n\\n{{ f.message }}\\n\\n```\\n{{ f.snippet }}\\n```\\n\\n{% endfor %}";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap()
}

/// The findings of test.json as the linter has them: the fields of the JSON, and the region filled in from the
/// token at the position, as the rules of these findings do not report one.
fn golden_findings(src: &[u8]) -> Vec<Error> {
    let v: Value = serde_json::from_str(&read("testdata/format/test.json")).unwrap();
    let lines = source_lines(src);
    v.as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let s = |k: &str| f[k].as_str().unwrap_or_default().to_string();
            let n = |k: &str| f[k].as_u64().unwrap() as usize;
            let mut e = Error::new(&s("kind"), &s("id"), n("line"), n("column"), s("message"));
            e.filepath = s("filepath");
            e.severity = Severity::parse(&s("severity")).unwrap();
            e.doc_url = s("doc_url");
            fill_region(&mut e, &lines);
            e
        })
        .collect()
}

/// The kinds of test.sarif with their descriptions, which the rules register for `allKinds()` in v2.
fn golden_kinds() -> Vec<(String, String)> {
    let v: Value = serde_json::from_str(&read("testdata/format/test.sarif")).unwrap();
    v["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_str().unwrap().to_string(), r["properties"]["description"].as_str().unwrap().to_string()))
        .collect()
}

fn print(format: &str, results: &[FileResult], kinds: &[(String, String)]) -> String {
    // The version of v2 under `go test`
    let opts = PrinterOptions { version: "(devel)".to_string(), ..Default::default() };
    let p = Printer::new(format, &opts).unwrap();
    if let Some(t) = p.template() {
        for (name, desc) in kinds {
            t.register_kind(name, desc);
        }
    }
    let mut b = Vec::new();
    p.print(&mut b, results, &RunInfo::default()).unwrap();
    String::from_utf8(b).unwrap()
}

/// The golden files and the formats which make them. The SARIF golden is compared as JSON, as the Go test does,
/// since v2 piped it through jq.
/// Each case has a name for the gaps list.
fn cases() -> Vec<(&'static str, &'static str, String)> {
    let sarif = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/format/sarif_template.tera");
    vec![
        ("json", "test.json", "json".to_string()),
        ("jsonl", "test.jsonl", "jsonl".to_string()),
        ("template-json", "test.json", "{{ findings | json }}".to_string()),
        ("template-jsonl", "test.jsonl", "{% for f in findings %}{{ f | json }}{% endfor %}".to_string()),
        ("template-markdown", "test.md", MARKDOWN_TEMPLATE.to_string()),
        ("template-sarif", "test.sarif", std::fs::read_to_string(sarif).unwrap()),
    ]
}

fn same(file: &str, want: &str, have: &str) -> bool {
    if file.ends_with(".sarif") {
        let w: Value = serde_json::from_str(want).unwrap();
        return serde_json::from_str::<Value>(have).is_ok_and(|h| h == w);
    }
    want == have
}

/// The text format of the findings of test.yaml, from `TestTextFormats` in format_test.go.
const TEXT: &str = r#"testdata/format/test.yaml:3:5: unexpected key "branch" for "push" section. expected one of "branches", "branches-ignore", "paths", "paths-ignore", "tags", "tags-ignore", "types", "workflows" [workflow-syntax]
  |
3 |     branch: main
  |     ^~~~~~~
testdata/format/test.yaml:9:23: property "msg" is not defined in object type {} [undefined-property]
  |
9 |       - run: echo ${{ matrix.msg }}
  |                       ^~~~~~~~~~
testdata/format/test.yaml:10:9: unexpected key "with" for step to run shell command. expected one of "background", "continue-on-error", "env", "id", "if", "name", "run", "shell", "timeout-minutes", "working-directory" [workflow-syntax]
   |
10 |         with:
   |         ^~~~~
"#;

#[test]
fn printers_reproduce_the_goldens() {
    let src = std::fs::read(root().join(INPUT)).unwrap();
    let results = [FileResult {
        file: INPUT.to_string(),
        path: INPUT.to_string(),
        errs: golden_findings(&src),
        src,
        ..Default::default()
    }];
    let kinds = golden_kinds();
    for (name, file, format) in cases() {
        let want = read(&format!("testdata/format/{file}"));
        let have = print(&format, &results, &kinds);
        assert!(same(file, &want, &have), "{name}:\n--- want\n{want}\n--- have\n{have}");
    }
    assert_eq!(print("text", &results, &[]), TEXT);
    // The oneline format is the first line of each finding
    let oneline: String = TEXT.lines().filter(|l| l.starts_with("testdata")).map(|l| format!("{l}\n")).collect();
    assert_eq!(print("oneline", &results, &[]), oneline);
}

/// A finding of fixes.json, which has the fields of `Error` in error.go as encoding/json reads them.
fn error_of(f: &Value, baselined: bool) -> Error {
    let s = |k: &str| f[k].as_str().unwrap_or_default().to_string();
    let n = |k: &str| f[k].as_u64().unwrap_or_default() as usize;
    let mut e = Error::new(&s("kind"), &s("id"), n("line"), n("column"), s("message"));
    e.filepath = s("filepath");
    e.severity = Severity::parse(&s("severity")).unwrap();
    e.end_line = n("endLine");
    e.end_column = n("endColumn");
    e.baselined = baselined;
    if let Some(fix) = f.get("fix") {
        let edits = fix["edits"].as_array().unwrap().iter().map(|x| TextEdit {
            start: x["start"].as_u64().unwrap() as usize,
            end: x["end"].as_u64().unwrap() as usize,
            new_text: x["new_text"].as_str().unwrap().to_string(),
        });
        e.fix = Some(Fix {
            description: fix["description"].as_str().unwrap().to_string(),
            unsafe_: fix["unsafe"].as_bool().unwrap_or_default(),
            edits: edits.collect(),
        });
    }
    if let Some(why) = f.get("noFix") {
        let codes = [
            NoFixCode::OptionRequired,
            NoFixCode::OptionInvalid,
            NoFixCode::OnlineRequired,
            NoFixCode::LookupFailed,
            NoFixCode::UnsupportedShape,
            NoFixCode::NeedsJudgment,
            NoFixCode::UnsafeEdit,
            NoFixCode::EditConflict,
            NoFixCode::InvalidEdit,
        ];
        e.no_fix = Some(NoFix {
            code: codes.into_iter().find(|c| c.as_str() == why["code"]).unwrap(),
            reason: why["reason"].as_str().unwrap().to_string(),
            option: why["option"].as_str().unwrap_or_default().to_string(),
        });
    }
    if let Some(events) = f["events"].as_array() {
        e.events = events.iter().map(|v| v.as_str().unwrap().to_string()).collect();
    }
    if let Some(perms) = f["permissions"].as_object() {
        e.permissions = perms.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
    }
    e
}

#[test]
fn native_sarif_reproduces_the_fixes_golden() {
    let path = "testdata/format/fixes.yaml";
    let v: Value = serde_json::from_str(&read("testdata/format/fixes.json")).unwrap();
    let findings = |k: &str, baselined: bool| -> Vec<Error> {
        v[k].as_array().unwrap().iter().map(|f| error_of(f, baselined)).collect()
    };
    let results = [FileResult {
        file: path.to_string(),
        path: path.to_string(),
        src: std::fs::read(root().join(path)).unwrap(),
        errs: findings("errs", false),
        baselined: findings("baselined", true),
        ..Default::default()
    }];
    let want = read("testdata/format/fixes.sarif").replace("\r\n", "\n");
    assert_eq!(print("sarif", &results, &[]), want);
}

/// test.yaml linted by the linter, as `TestLinterFormatErrorMessageOK` does, and printed in the format.
fn lint_and_print_with(format: &str) -> String {
    let (out, buf) = Output::buffer();
    let opts = LinterOptions {
        format: format.to_string(),
        working_dir: root().to_string_lossy().into_owned(),
        config: Some(common::without_missing_timeout(Config::default())),
        ..Default::default()
    };
    let l = Linter::new(out, Output::discard(), opts).unwrap();
    let dir = root().join("testdata/format").to_string_lossy().into_owned();
    let proj = Arc::new(Project::with_config(&dir, None));
    l.lint_file(&root().join(INPUT).to_string_lossy(), Some(proj)).unwrap();
    let out = buf.text();
    // The path shown is relative to the working directory, with the separator of the platform; the goldens have `/`,
    // as the Go tests make it on Windows (escaped in JSON, as it is in the text and Markdown formats)
    if cfg!(windows) {
        return out.replace(r"testdata\\format\\", "testdata/format/").replace(r"testdata\format\", "testdata/format/");
    }
    out
}

/// The findings of the ported rules: what the goldens have of them is what the linter must print now, in every
/// format but the SARIF template, whose rules are the kinds of every rule of v2.
#[test]
fn ported_findings_print_like_the_goldens() {
    let src = std::fs::read(root().join(INPUT)).unwrap();
    let errs: Vec<Error> = golden_findings(&src).into_iter().filter(|e| common::ported_id(&e.id)).collect();
    let results = [FileResult { file: INPUT.to_string(), path: INPUT.to_string(), errs, src, ..Default::default() }];
    let mut formats: Vec<String> = cases().into_iter().filter(|c| c.0 != "template-sarif").map(|c| c.2).collect();
    formats.extend(["text".to_string(), "oneline".to_string(), "sarif".to_string()]);
    for format in formats {
        let mut want = print(&format, &results, &[]);
        let mut have = lint_and_print_with(&format);
        if format == "sarif" {
            // The version of the command
            want = want.replace("\"version\": \"(devel)\"", &format!("\"version\": \"{}\"", arbitre::VERSION));
            have = have.lines().filter(|l| !l.contains("\"semanticVersion\"")).map(|l| format!("{l}\n")).collect();
            want = want.lines().filter(|l| !l.contains("\"semanticVersion\"")).map(|l| format!("{l}\n")).collect();
        }
        assert_eq!(want, have, "{format}");
    }
}

#[test]
fn lint_and_print() {
    let mut gaps = Vec::new();
    // The kinds of the SARIF template include github-script-syntax, which the linter registers only with node 20+
    let have_node = common::have_node();
    for (name, file, format) in cases() {
        if name == "template-sarif" && !have_node {
            continue;
        }
        let want = read(&format!("testdata/format/{file}"));
        let mut have = lint_and_print_with(&format);
        if file.ends_with(".sarif") {
            // The golden has the version of v2 under `go test`
            have = have.replace(&format!("\"version\": \"{}\"", arbitre::VERSION), "\"version\": \"(devel)\"");
        }
        if !same(file, &want, &have) {
            gaps.push(name.to_string());
        }
    }
    if lint_and_print_with("text") != TEXT {
        gaps.push("text".to_string());
    }
    if std::env::var_os("UPDATE_GOLDEN_GAPS").is_some() {
        let mut out = String::from(
            "# The goldens of testdata/format which the port cannot print yet from its own linting (see tests/format_golden.rs).\n",
        );
        for g in &gaps {
            out.push_str(g);
            out.push('\n');
        }
        std::fs::write(GAPS_FILE, out).unwrap();
        return;
    }
    let listed: Vec<String> = std::fs::read_to_string(GAPS_FILE)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let new: Vec<_> = gaps.iter().filter(|g| !listed.contains(g)).collect();
    let fixed: Vec<_> = listed.iter().filter(|g| !gaps.contains(g)).collect();
    assert!(new.is_empty(), "regressions (not in format_golden_gaps.txt): {new:?}");
    assert!(fixed.is_empty(), "fixed, remove them from format_golden_gaps.txt (UPDATE_GOLDEN_GAPS=1): {fixed:?}");
}
