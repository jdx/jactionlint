//! Tests of the printers, ported from format_test.go and error_test.go.

use super::*;
use jactionlint_core::{Fix, NoFix, NoFixCode, Severity, TextEdit};

fn print(format: &str, opts: &PrinterOptions, results: &[FileResult]) -> String {
    let p = Printer::new(format, opts).unwrap();
    let mut b = Vec::new();
    p.print(&mut b, results, &RunInfo::default()).unwrap();
    String::from_utf8(b).unwrap()
}

fn finding(line: usize, column: usize, id: &str, sev: Severity, msg: &str) -> Error {
    let mut e = Error::new("k", id, line, column, msg);
    e.filepath = "a.yaml".to_string();
    e.severity = sev;
    e
}

#[test]
fn github_escapes_data_and_properties() {
    // TestGitHubFormat in format_test.go
    let e = Error {
        filepath: "a,b:c%.yaml".into(),
        line: 1,
        column: 2,
        end_line: 1,
        end_column: 3,
        id: "x:y".into(),
        severity: Severity::Error,
        message: "100%\nnext\r".into(),
        ..Default::default()
    };
    let out = print("github", &PrinterOptions::default(), &[FileResult { errs: vec![e], ..Default::default() }]);
    assert_eq!(
        out,
        "::error file=a%2Cb%3Ac%25.yaml,line=1,endLine=1,col=2,endColumn=2,title=x%3Ay::100%25%0Anext%0D\n"
    );
}

#[test]
fn gcc() {
    let r = FileResult {
        errs: vec![finding(3, 5, "x", Severity::Warn, "m1"), finding(9, 23, "y", Severity::Info, "m2")],
        ..Default::default()
    };
    let out = print("gcc", &PrinterOptions::default(), &[r]);
    assert_eq!(out, "a.yaml:3:5: warning: m1 [x]\na.yaml:9:23: note: m2 [y]\n");
}

#[test]
fn invalid_formats() {
    // TestInvalidFormat in format_test.go
    for f in ["hello", "SARIF", "{{ .", "xml"] {
        assert!(Printer::new(f, &PrinterOptions::default()).is_err(), "{f}");
    }
    let e = Printer::new("hello", &PrinterOptions::default()).unwrap_err();
    assert_eq!(
        e.message,
        r#"invalid format "hello". available formats are "text", "oneline", "json", "jsonl", "sarif", "gcc", "github", "summary". a Tera template which has at least one {{ }} or {% %} placeholder can be also used"#
    );
    assert!(!e.go_template);
}

#[test]
fn json_empty_and_jsonl_empty() {
    assert_eq!(print("json", &PrinterOptions::default(), &[]), "[]\n");
    assert_eq!(print("jsonl", &PrinterOptions::default(), &[]), "");
}

#[test]
fn fix_status_and_doc_urls() {
    let mut e = finding(1, 1, "x", Severity::Error, "m");
    e.doc_url = "https://example.com/rules#x".into();
    e.fix = Some(Fix { description: "Add it".into(), unsafe_: false, edits: vec![] });
    let mut e2 = finding(1, 2, "y", Severity::Error, "m");
    e2.no_fix = Some(NoFix { code: NoFixCode::OptionRequired, reason: "set it".into(), option: "y.o".into() });
    let r = [FileResult { errs: vec![e, e2], ..Default::default() }];
    let opts = PrinterOptions { doc_urls: true, fix_status: true, ..Default::default() };
    assert_eq!(
        print("text", &opts, &r),
        "a.yaml:1:1: m [x]\n  = docs: https://example.com/rules#x\n  = fix: Add it (apply it with --fix)\na.yaml:1:2: m [y]\n  = no fix (option-required): set it\n"
    );
    // A line per finding stays one line
    assert_eq!(print("oneline", &opts, &r), "a.yaml:1:1: m [x]\na.yaml:1:2: m [y]\n");
    assert_eq!(
        print("github", &opts, &r),
        "::error file=a.yaml,line=1,col=1,title=x::m%0Adocs: https://example.com/rules#x%0Afix: Add it (apply it with --fix)\n::error file=a.yaml,line=1,col=2,title=y::m%0Ano fix (option-required): set it\n"
    );
}

#[test]
fn pascal_case() {
    // TestErrorFormatterPrintToPascalCase in error_test.go
    for (i, o) in [
        ("snake_case", "SnakeCase"),
        ("kebab-case", "KebabCase"),
        ("PascalCase", "PascalCase"),
        ("camelCase", "CamelCase"),
        ("space separated", "SpaceSeparated"),
        ("", ""),
        ("_", ""),
        ("foo-_-bar", "FooBar"),
        ("a", "A"),
        ("1-a", "1A"),
    ] {
        assert_eq!(to_pascal_case(i), o, "{i}");
    }
}

fn template(format: &str, results: &[FileResult]) -> Result<String, String> {
    let p = Printer::new(format, &PrinterOptions { version: "1.2.3".into(), ..Default::default() })
        .map_err(|e| e.message)?;
    let mut b = Vec::new();
    p.print(&mut b, results, &RunInfo::default()).map_err(|e| e.0)?;
    Ok(String::from_utf8(b).unwrap())
}

/// The error of printing two findings with a template which Tera parses but which fails while it runs
fn print_error(format: &str) -> PrintError {
    let p = Printer::new(format, &PrinterOptions::default()).unwrap();
    p.print(&mut Vec::new(), &two_findings(), &RunInfo::default()).unwrap_err()
}

fn two_findings() -> Vec<FileResult> {
    let mut a = finding(1, 2, "id1", Severity::Error, "message 1");
    a.kind = "kind1".into();
    let mut b = finding(3, 4, "id2", Severity::Warn, "message 2");
    b.kind = "kind2".into();
    b.filepath = "file2".into();
    b.fix = Some(Fix {
        description: "d".into(),
        unsafe_: true,
        edits: vec![TextEdit { start: 1, end: 2, new_text: "<x>".into() }],
    });
    vec![FileResult { errs: vec![a, b], ..Default::default() }]
}

#[test]
fn tera_templates() {
    // The templates of TestErrorPrintFormattedWithTemplateFields in error_test.go, in Tera
    let r = two_findings();
    for (t, want) in [
        ("{{ findings[0].message }} {{ findings[1].message }}", "message 1 message 2"),
        ("{% for f in findings %}({{ f.line }}, {{ f.column }}){% endfor %}", "(1, 2)(3, 4)"),
        ("{% for f in findings %}[{{ f.column }}..{{ f.end_column }}]{% endfor %}", "[2..2][4..4]"),
        ("{% for f in findings %}{{ f.message | json }}{% endfor %}", "\"message 1\"\n\"message 2\"\n"),
        ("{% for f in findings %}{{ f.kind | replace(from=\"kind\", to=\"king\") }}{% endfor %}", "king1king2"),
        ("{% for f in findings %}{{ f.id }}:{{ f.severity }}:{{ f.end_line }} {% endfor %}", "id1:error:1 id2:warn:3 "),
        (
            "{% for f in findings %}{{ f.filepath }}:{{ f.line }} {{ f.id }}{% if f.fix %} (fixable){% endif %}\\n{% endfor %}",
            "a.yaml:1 id1\nfile2:3 id2 (fixable)\n",
        ),
        ("{{ getVersion() }} {{ \"foo-bar\" | toPascalCase }}", "1.2.3 FooBar"),
        (
            "{% for k in allKinds() %}{{ k.name }}: {{ k.description }}\\n{% endfor %}",
            "syntax-check: Checks for GitHub Actions workflow syntax\n",
        ),
        (
            "{% for r in allRules() %}{% if r.id == \"unpinned-uses\" %}{{ r.id }} {{ r.group }} {{ r.default_level }} {{ r.profile }} {{ r.url }} {{ r.name }}{% endif %}{% endfor %}",
            "unpinned-uses policy error default https://jactionlint.jdx.dev/rules#unpinned-uses UnpinnedUses",
        ),
        ("{% if findings[1].fix.unsafe %}unsafe{% endif %}{% if findings[0].snippet %}snippet{% endif %}", "unsafe"),
        // Optional chaining and spreads, whose dots are not the dot of Go
        ("{% for f in findings %}[{{ f.fix?.description | default(value=\"-\") }}]{% endfor %}", "[-][d]"),
        ("{{ findings[1]?.fix?.edits[0]?.new_text }}", "<x>"),
        ("{{ [...findings, ...findings] | length }} {{ {...findings[0], \"line\": 9} | get(key=\"line\") }}", "4 9"),
        // A statement's strings, which hold text like a Go template
        ("{% set x = '{{.Message}}' %}{{ x }}", "{{.Message}}"),
        ("{% set x = \"a \\\" %} {{range .}}\" %}{{ x }}", "a \" %} {{range .}}"),
        ("{% set x = `{{ $e }}` -%} {{ x }}", "{{ $e }}"),
    ] {
        assert_eq!(template(t, &r).as_deref(), Ok(want), "{t}");
    }
}

#[test]
fn tera_json_is_the_json_format() {
    // {{json .}} and {{range $err := .}}{{json $err}}{{end}} of v2 print the same as --format json and jsonl
    let r = two_findings();
    assert_eq!(template("{{ findings | json }}", &r).unwrap(), print("json", &PrinterOptions::default(), &r));
    assert_eq!(
        template("{% for f in findings %}{{ f | json }}{% endfor %}", &r).unwrap(),
        print("jsonl", &PrinterOptions::default(), &r)
    );
    assert_eq!(template("{{ findings | json }}", &[]).unwrap(), "[]\n");
    assert!(print("json", &PrinterOptions::default(), &r).contains(r#""new_text":"\u003cx\u003e""#));
}

#[test]
fn register_kind() {
    let p = Printer::new("{% for k in allKinds() %}{{ k.name }} {% endfor %}", &PrinterOptions::default()).unwrap();
    let t = p.template().unwrap();
    std::thread::scope(|s| {
        for name in ["b", "a", "b"] {
            s.spawn(move || t.register_kind(name, "d"));
        }
    });
    let mut b = Vec::new();
    p.print(&mut b, &[], &RunInfo::default()).unwrap();
    assert_eq!(String::from_utf8(b).unwrap(), "a b syntax-check ");
}

#[test]
fn template_errors() {
    // A template which does not parse
    let e = template("{{ findings[ }}", &[]).unwrap_err();
    assert!(e.starts_with("template \"{{ findings[ }}\" to format error messages could not be parsed: "), "{e}");
    // A template which fails while it runs
    let e = template("{{ findings[0].nope }}", &two_findings()).unwrap_err();
    assert!(e.starts_with("could not format error messages: "), "{e}");
    let e = template("{{ nope | json }}", &[]).unwrap_err();
    assert!(e.starts_with("could not format error messages: "), "{e}");
}

#[test]
fn go_templates_are_recognized() {
    // The templates of v2 in docs/output.md, testdata/format and the Go tests
    for t in [
        "{{json .}}",
        "{{range $err := .}}{{json $err}}{{end}}",
        "{{range $ := .}}### Error at line {{$.Line}}, col {{$.Column}} of `{{$.Filepath}}`\\n\\n{{$.Message}}\\n\\n```\\n{{$.Snippet}}\\n```\\n\\n{{end}}",
        "line is {{(index . 0).Line}}, message is {{(index . 0).Message | printf \"%q\"}}\\n",
        "{{range $err := .}}{{replace $err.Filepath \"/\" \"\\\\\\\\\"}}|{{end}}\\n",
        "{{range $err := .}}{{$err.Filepath}}:{{$err.Line}} {{$err.ID}}{{if $err.Fix}} (fixable){{end}}\\n{{end}}",
        "{{range .}}{{.ID}}:{{.Severity}}:{{.EndLine}} {{end}}",
        "{{range $r := allRules}}{{$r.ID}} {{end}}",
        "{{toPascalCase \"foo\"}}",
        "{{/* a comment */}}",
        "{{- .Message -}}",
        "{{ printf \"%d\" 1 }}",
        "{{ json \"x\" }}",
        "{% raw %}{{ x }}{% endraw %}{{.Message}}",
        "{# a comment #}{{.Message}}",
        "{{ f?.x }}{{.Message}}",
        "{{ [...a] }}{{ . }}",
        "{{ .... }}",
        "{% if true %}{{.Message}}{% endif %}",
        "{% set x = '%}' %}{{.Message}}",
    ] {
        let p = Printer::new(t, &PrinterOptions::default());
        let e = p.expect_err(t);
        assert!(e.go_template, "{t}: {e}");
        assert!(e.message.contains("{% for f in findings %}"), "{}", e.message);
    }
    // Tera which looks a little like Go is not taken for it
    for t in [
        "{{ findings | length }}",
        "{{ \"$x.Field\" }}",
        "{{ 1.5 }}",
        "{% raw %}{{.Message}}{% endraw %}",
        "{% raw %}endraw {{.Message}}{% endraw %}",
        "{%- raw -%}{% endraw x %}{{range .}}{%- endraw -%}",
        "{# {{.Message}} #}{{ findings | length }}",
        "{#- {{range $e := .}} -#}",
        "{% for i in range(end=2) %}{{ i }}{% endfor %}",
        "{{ not findings }}",
        "{% for f in findings %}{{ f.message | replace(from=\".\", to=\"!\") }}{% endfor %}",
        "{% for json in findings %}{{ json and true }}{% endfor %}",
        "{{ findings[0].message if findings else \"none\" }}",
        "{% for f in findings %}{{ f.fix?.description }}{% endfor %}",
        "{{ findings[0]?.fix?.edits }}",
        "{{ [...findings] | length }}{{ {...findings[0], \"a\": 1} | json }}",
    ] {
        assert!(Printer::new(t, &PrinterOptions::default()).is_ok(), "{t}");
    }
}

#[test]
fn tera_names_like_go_actions() {
    // A Tera variable named like an action or a function of Go is not taken for one
    let r = two_findings();
    for (t, want) in [
        ("{% for block in findings %}{{ block.line }}{% endfor %}", "13"),
        ("{% set template = findings[0].line %}{{ template | json }}", "1\n"),
        ("{% set range = findings %}{{ range | length }}", "2"),
        ("{% set end = \"e\" %}{{ end }}", "e"),
        ("{% set if = 1 %}{{ if + 1 }}", "2"),
        ("{% set getVersion = \"v\" %}{{ getVersion | json }}", "\"v\"\n"),
        ("{% set allKinds = [] %}{{ allKinds | length }}", "0"),
    ] {
        assert_eq!(template(t, &r).as_deref(), Ok(want), "{t}");
    }
    // A template which Tera does not parse is told apart from a v2 one by the hint
    let e = Printer::new(
        "{% for block in findings %}{{ block.line }}{{ findings[ }}{% endfor %}",
        &PrinterOptions::default(),
    )
    .unwrap_err();
    assert!(!e.go_template, "{e}");
}

#[test]
fn go_templates_which_tera_parses() {
    // These parse as Tera but name what is not there; the error of the run says they may be v2 templates
    for t in [
        "{{ end }}",
        "{{ allKinds }}",
        "{{ getVersion | json }}",
        "{{if}}",
        "{{ else }}",
        "{{ allKinds[0].nope }}",
        "{% for f in findings %}{{ allKinds | first }}{% endfor %}",
        // The first failure is the v2 tag
        "{{ end }}{{ findings[0].nope }}",
    ] {
        let e = template(t, &two_findings()).unwrap_err();
        assert!(e.starts_with("could not format error messages: "), "{t}: {e}");
        assert!(e.contains("may be a Go template of jactionlint v2"), "{t}: {e}");
        assert!(e.contains("{% for f in findings %}"), "{t}: {e}");
        // It is a wrong --format, as a v2 template which Tera does not parse is, so the command exits with status 2
        assert!(print_error(t).go_template(), "{t}");
    }
    // A template which fails while it runs and does not look like v2 has no hint, and exits with status 3
    let e = template("{{ findings[0].nope }}", &two_findings()).unwrap_err();
    assert!(!e.contains("Go template"), "{e}");
    assert!(!print_error("{{ findings[0].nope }}").go_template());
    // Neither does one which looks like v2 but fails for another reason: elsewhere, or in a tag whose name the
    // template defines itself
    for t in [
        "{% set end = \"e\" %}{{ end }}{{ findings[0].nope }}",
        "{% set getVersion = \"v\" %}{{ getVersion | json }}{{ findings[0].nope }}",
        "{{ findings[0].nope }}{{ end }}",
        "{% set allKinds = allKinds() %}{{ allKinds[0].nope }}",
        "{% for getVersion in findings %}{{ getVersion.nope }}{% endfor %}",
        "{% set allRules = 1 %}{{ allRules | length }}",
    ] {
        let e = template(t, &two_findings()).unwrap_err();
        assert!(e.starts_with("could not format error messages: "), "{t}: {e}");
        assert!(!e.contains("Go template"), "{t}: {e}");
        assert!(!print_error(t).go_template(), "{t}");
    }
}

#[test]
fn json_filter_integers() {
    // encoding/json writes the digits of an integer of any size; Tera computes integers in i128
    for (t, want) in [
        ("{{ 9223372036854775807 | json }}", "9223372036854775807\n"),
        ("{{ (9223372036854775807 + 1) | json }}", "9223372036854775808\n"),
        ("{{ (9223372036854775807 * 4) | json }}", "36893488147419103228\n"),
        ("{{ (-9223372036854775807 - 2) | json }}", "-9223372036854775809\n"),
        ("{{ [1, 1.5] | json }}", "[1,1.5]\n"),
    ] {
        assert_eq!(template(t, &[]).as_deref(), Ok(want), "{t}");
    }
}

#[test]
fn unescape() {
    assert_eq!(template::unescape_backslash(r"a\nb\\n\tc\x\"), "a\nb\\n\tc\\x\\");
}

/// The templates of v2 in docs/output.md and the Go tests, each with its Tera version. On the findings of v2 for three
/// workflows (with fixes, reasons without a fix, wide characters and CRLF), each Tera version printed the same bytes
/// as the v2 template in v2; the v2 templates are refused with a hint.
const V2_TEMPLATES: &[(&str, &str)] = &[
    (r#"{{json .}}"#, r#"{{ findings | json }}"#),
    (r#"{{range $err := .}}{{json $err}}{{end}}"#, r#"{% for f in findings %}{{ f | json }}{% endfor %}"#),
    (
        r#"{{range $err := .}}{{replace $err.Filepath "/" "\\\\"}}|{{end}}\n"#,
        r#"{% for f in findings %}{{ f.filepath | replace(from="/", to="\\\\") }}|{% endfor %}\n"#,
    ),
    (
        r#"{{range $err := .}}### Finding at line {{$err.Line}}, column {{$err.Column}} of `{{$err.Filepath}}`\n\n{{$err.Message}}\n\n```\n{{$err.Snippet}}\n```\n\n{{end}}"#,
        r#"{% for f in findings %}### Finding at line {{ f.line }}, column {{ f.column }} of `{{ f.filepath }}`\n\n{{ f.message }}\n\n```\n{{ f.snippet }}\n```\n\n{% endfor %}"#,
    ),
    (
        r#"{{range $err := .}}{{$err.Filepath}}:{{$err.Line}} {{$err.ID}}{{if $err.Fix}} (fixable){{end}}\n{{end}}"#,
        r#"{% for f in findings %}{{ f.filepath }}:{{ f.line }} {{ f.id }}{% if f.fix %} (fixable){% endif %}\n{% endfor %}"#,
    ),
    (
        r#"{{range .}}{{.ID}}:{{.Severity}}:{{.EndLine}}:{{.EndColumn}}:{{.Kind}}:{{.DocURL}}:{{toPascalCase .ID}} {{end}}"#,
        r#"{% for f in findings %}{{ f.id }}:{{ f.severity }}:{{ f.end_line }}:{{ f.end_column }}:{{ f.kind }}:{{ f.doc_url }}:{{ f.id | toPascalCase }} {% endfor %}"#,
    ),
    (
        r#"{{range $r := allRules}}{{$r.ID}} {{$r.Name}} {{$r.Group}} {{$r.DefaultLevel}} {{$r.Profile}} {{$r.URL}} {{$r.Description}}\n{{end}}"#,
        r#"{% for r in allRules() %}{{ r.id }} {{ r.name }} {{ r.group }} {{ r.default_level }} {{ r.profile }} {{ r.url }} {{ r.description }}\n{% endfor %}"#,
    ),
    (
        r#"{{range $err := .}}{{if $err.NoFix}}{{$err.NoFix.Code}} {{$err.NoFix.Reason}} {{$err.NoFix.Option}}{{end}}{{if $err.Fix}}{{$err.Fix.Description}} {{range $e := $err.Fix.Edits}}{{$e.Start}}-{{$e.End}}{{json $e.NewText}}{{end}}{{end}}|{{end}}"#,
        r#"{% for f in findings %}{% if f.no_fix %}{{ f.no_fix.code }} {{ f.no_fix.reason }} {{ f.no_fix.option }}{% endif %}{% if f.fix %}{{ f.fix.description }} {% for e in f.fix.edits %}{{ e.start }}-{{ e.end }}{{ e.new_text | json }}{% endfor %}{% endif %}|{% endfor %}"#,
    ),
    (
        r#"{{range $err := .}}{{json $err.Fix}}{{json $err.Snippet}}{{end}}"#,
        r#"{% for f in findings %}{{ f.fix | json }}{{ f.snippet | json }}{% endfor %}"#,
    ),
];

#[test]
fn v2_templates_and_their_tera_versions() {
    for (v2, tera) in V2_TEMPLATES {
        let e = Printer::new(v2, &PrinterOptions::default()).expect_err(v2);
        assert!(e.go_template, "{v2}: {e}");
        assert!(Printer::new(tera, &PrinterOptions::default()).is_ok(), "{tera}");
    }
    // The fixable example of docs/output.md on two findings
    assert_eq!(template(V2_TEMPLATES[4].1, &two_findings()).unwrap(), "a.yaml:1 id1\nfile2:3 id2 (fixable)\n");
    assert_eq!(template(V2_TEMPLATES[2].1, &two_findings()).unwrap(), "a.yaml|file2|\n");
}
