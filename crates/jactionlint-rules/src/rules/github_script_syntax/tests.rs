//! The tests of rule_github_script_syntax_test.go and rule_github_script_source_test.go.

use super::*;
use crate::external::look_path;
use crate::support::testing::lint;

/// `skipWithoutNode`: whether node 20 or later is there.
fn have_node() -> bool {
    match look_path("node") {
        Ok(p) if node_is_recent(&p) => true,
        Ok(_) => {
            eprintln!("skipped because \"node\" is older than version 20");
            false
        }
        Err(_) => {
            eprintln!("skipped because the \"node\" command does not exist in system");
            false
        }
    }
}

#[test]
fn arguments() {
    let common = ["context", "core", "github", "io", "require"];
    let with = |more: &[&'static str]| -> Vec<&'static str> { common.iter().chain(more).copied().collect() };
    let v4 = ["glob", "exec", "__original_require__"];
    let tests: Vec<(&str, Vec<&str>)> = vec![
        ("v1", with(&[])),
        ("v2.0.0", with(&[])),
        ("v3", with(&["glob"])),
        ("v4", with(&v4)),
        ("v7", with(&v4)),
        ("7.0.1", with(&v4)),
        ("v8", with(&["glob", "exec", "__original_require__", "octokit"])),
        ("v9.1", with(&["glob", "exec", "__original_require__", "octokit", "getOctokit"])),
        // What does not tell the version has what every version has
        ("60a0d83039c74a4aee543508d2ffcb1c3799cdea", with(&[])),
        ("main", with(&[])),
        ("v7-beta", with(&[])),
        ("", with(&[])),
        ("v٣", with(&[])), // \d of RE2 is ASCII
    ];
    for (r, want) in tests {
        assert_eq!(github_script_arguments(r), want, "{r:?}");
    }
}

#[test]
fn parse_node_output() {
    let out = "[stdin]:5\n  state: ,\n         ^\n\nSyntaxError: Unexpected token ','\n    at wrapSafe (node:internal/modules/cjs/loader:1861:18)\n\nNode.js v24.0.0\n";
    assert_eq!(
        parse_node_syntax_error(out),
        Some(NodeSyntaxError { msg: "Unexpected token ','".to_string(), line: 4, col: 9, n: 1 })
    );
    // A region of several characters and CRLF
    let out =
        "[stdin]:2\r\nconsole.log(title n)\r\n            ^^^^^\r\n\r\nSyntaxError: missing ) after argument list\r\n";
    assert_eq!(
        parse_node_syntax_error(out),
        Some(NodeSyntaxError { msg: "missing ) after argument list".to_string(), line: 1, col: 12, n: 5 })
    );
    for out in ["", "Error: Cannot find module\n", "[stdin]:2\nfoo\n^\n\nReferenceError: x is not defined\n"] {
        assert_eq!(parse_node_syntax_error(out), None, "{out:?} is not a syntax error");
    }
}

#[test]
fn script_source_replaces_expressions() {
    // An empty want is a script which is not checked
    let tests = [
        ("return 1", "return 1"),
        ("const s = '${{ a }}'", "const s = '________'"),
        ("const s = '${{a}}'; f(${{ b }})", "const s = '______'; f(________)"),
        ("obj.${{ k }}", "obj.________"),
        ("x = ${{ a }} + ${{ b }}", "x = ________ + ________"),
        // An expression that touches a name or a number: the value can continue it
        ("const n = 1${{ inputs.a }};", ""),
        ("const n = ${{ inputs.a }}2;", ""),
        ("const n = 0x${{ inputs.a }};", ""),
        ("const n = a${{ x }}b;", ""),
        ("const n = ${{ x }}b;", ""),
        ("const n = $${{ x }};", ""),
        // The end of the expression depends on a string
        ("const n = ${{ format('{{}}', 1) }};", ""),
        // A string with `{{` alone does not end the expression early and is replaced as a whole
        ("const n = ${{ format('{{', 1) }} + 1;", "const n = ______________________ + 1;"),
        // Not closed, and over several lines
        ("const n = ${{ x", ""),
        ("const n = ${{\n x }};", ""),
    ];
    for (src, want) in tests {
        assert_eq!(github_script_source(src), want, "{src:?}");
    }
}

fn lint_script(script: &str) -> Vec<Error> {
    let src = format!(
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: {script}\n"
    );
    lint(&FACTORY, &src, None).into_iter().filter(|e| e.id == "github-script-syntax").collect()
}

#[test]
fn with_node() {
    if !have_node() {
        return;
    }
    for s in [
        r#""await github.rest.users.getAuthenticated(); return 1""#,
        r#""const a = [1, 2, 3].map(x => x ** 2); return a // comment""#,
        "\"const s = `${1 + 1}`; return s\"",
        r#""/* a */ return await Promise.all([])""#,
        r#""label: for (;;) { break label }""#,
        r#"'"use strict"; return this === undefined'"#,
    ] {
        let errs = lint_script(s);
        assert!(errs.is_empty(), "{s}: unexpected {errs:?}");
    }

    // The column counts the characters of the line, not the bytes or the UTF-16 units. The error is the second +
    let errs = lint_script(r#""const s = '😀 ' + + ; return s""#);
    assert_eq!(errs.len(), 1, "{errs:?}");
    let line = "          script: \"const s = '😀 ' + + ; return s\"";
    let want = line[..line.find(';').unwrap()].chars().count() + 1;
    assert_eq!((errs[0].line, errs[0].column), (8, want), "{:?}", errs[0]);

    // An expression is not an error and keeps the places
    let errs = lint_script(r#""return '${{ github.run_id }}' +* 1""#);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].line, 8);
    let want = "          script: \"return '${{ github.run_id }}' +* 1\"".find('*').unwrap() + 1;
    assert_eq!(errs[0].column, want);
}

#[test]
fn region_end_counts_utf16_units() {
    if !have_node() {
        return;
    }
    // The error is at the string "😀": node marks 4 carets (UTF-16 units), the region is its 3 characters
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: |\n            let x = 1 \"😀\" + 2\n";
    let got: Vec<Error> = lint(&FACTORY, src, None).into_iter().filter(|e| e.id == "github-script-syntax").collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].end_line, got[0].line);
    assert_eq!(got[0].end_column - got[0].column, 3, "{:?}", got[0]);
}
