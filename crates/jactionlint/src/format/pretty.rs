//! The printing parts of error.go: `PrettyPrint` (the text format), the indicator ^~~~ under the source, and the
//! fields of a finding which the `json` and `jsonl` formats and templates show (`ErrorTemplateFields`).

use std::collections::BTreeMap;
use std::io::{self, Write};

use jactionlint_core::{Error, Fix, NoFix, Severity};

use super::json::{Json, Object, sorted_map};
use super::source::{LineIndex, column_in_line, go_lossy, runes};
use super::width::{rune_width, string_width};

/// The colors of fatih/color which the text format uses.
#[derive(Clone, Copy)]
pub(crate) enum Color {
    Bold,
    Green,
    Yellow,
    Gray,
}

impl Color {
    fn code(self) -> &'static str {
        match self {
            Color::Bold => "1",
            Color::Green => "32",
            Color::Yellow => "33",
            Color::Gray => "90",
        }
    }
}

/// `Color.Fprint` (and `Fprintf`) of fatih/color: the text between the escape of the color and a reset.
pub(crate) fn paint(w: &mut dyn Write, on: bool, c: Color, text: &str) -> io::Result<()> {
    if on { write!(w, "\x1b[{}m{text}\x1b[0m", c.code()) } else { w.write_all(text.as_bytes()) }
}

/// The indicator under the column of the finding and the column of the last character it underlines
/// (`Error.indicator`). The column is counted in code points like `column`, while the indicator is padded by the
/// display width of the characters before the column so that it lines up in a terminal.
///
/// The region of the finding is underlined when the rule gave it. Without one, it is the token at the column. A
/// region over several lines is underlined to the end of its first line. The text is cut after the padding is
/// measured: a column in the trailing whitespace of the line leaves nothing to underline but keeps the caret.
pub fn indicator(e: &Error, line: &[u8]) -> (String, usize) {
    if e.column == 0 {
        return (String::new(), e.column);
    }
    let Some(start) = column_in_line(line, e.column) else {
        return (String::new(), e.column);
    };
    let mut limit: Option<usize> = None;
    let mut text = &line[start..];
    if e.end_line > e.line {
        while let Some((b' ' | b'\t', rest)) = text.split_last() {
            text = rest;
        }
    } else if (e.end_line == e.line || e.end_line == 0) && e.end_column > e.column {
        limit = Some(e.end_column - e.column);
    }
    let (mut uw, mut chars) = (0, 0);
    for (_, c) in runes(text) {
        if limit.is_some_and(|l| chars >= l) {
            break;
        }
        if (limit.is_none() && e.end_line <= e.line && (c == ' ' || c == '\t')) || c == '\n' || c == '\r' {
            break;
        }
        uw += rune_width(c);
        chars += 1;
    }
    uw = uw.saturating_sub(1); // the place of '^'
    let mut end = e.column;
    if chars > 0 {
        end += chars - 1;
    }
    let sw = string_width(&go_lossy(&line[..start]));
    (format!("{}^{}", " ".repeat(sw), "~".repeat(uw)), end)
}

/// `Error.prettyPrint`: the finding in the text format, with the line of the source and the indicator when the
/// index is given. A finding of error level looks as in the former versions; the other levels are prefixed with
/// their level so that they can be told apart.
pub fn pretty_print(w: &mut dyn Write, e: &Error, x: Option<&LineIndex>, color: bool) -> io::Result<()> {
    paint(w, color, Color::Yellow, &e.filepath)?;
    paint(w, color, Color::Gray, ":")?;
    write!(w, "{}", e.line)?;
    paint(w, color, Color::Gray, ":")?;
    write!(w, "{}", e.column)?;
    paint(w, color, Color::Gray, ": ")?;
    let prefix = match e.severity {
        Severity::Warn => "warning: ",
        Severity::Info => "info: ",
        _ => "",
    };
    paint(w, color, Color::Bold, &format!("{prefix}{}", e.message))?;
    paint(w, color, Color::Gray, &format!(" [{}]\n", e.label()))?;

    let Some(x) = x else { return Ok(()) };
    if x.src.is_empty() || e.line == 0 {
        return Ok(());
    }
    let Some(line) = x.line(e.line) else { return Ok(()) };
    if column_in_line(line, e.column).is_none() && e.column > 0 {
        return Ok(());
    }

    let lnum = format!("{} | ", e.line);
    let indent = " ".repeat(lnum.len() - 2);
    paint(w, color, Color::Gray, &format!("{indent}|\n"))?;
    paint(w, color, Color::Gray, &lnum)?;
    w.write_all(line)?;
    w.write_all(b"\n")?;
    paint(w, color, Color::Gray, &format!("{indent}| "))?;
    // `Color.Fprintln` wraps the text and puts the line feed after the reset
    paint(w, color, Color::Green, &indicator(e, line).0)?;
    w.write_all(b"\n")
}

/// `PrettyPrint`: [`pretty_print`] with the source of the finding, which may be empty.
pub fn pretty_print_source(w: &mut dyn Write, e: &Error, src: &[u8], color: bool) -> io::Result<()> {
    let x = (!src.is_empty()).then(|| LineIndex::new(src));
    pretty_print(w, e, x.as_ref(), color)
}

/// `fixStatusLine`: what the fix of the finding is and what applies it, or the reason there is none. Empty for a
/// finding which is advice only.
pub fn fix_status_line(e: &Error) -> String {
    if let Some(f) = &e.fix {
        let d = if f.description.is_empty() { "fix available" } else { &f.description };
        if f.unsafe_ {
            return format!("fix: {d} (may change behavior: apply it with --fix=unsafe)");
        }
        return format!("fix: {d} (apply it with --fix)");
    }
    if let Some(n) = &e.no_fix {
        return format!("no fix ({}): {}", n.code.as_str(), n.reason);
    }
    String::new()
}

/// The fields of a finding which the `json` and `jsonl` formats print and templates see (`ErrorTemplateFields`).
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateFields {
    pub message: String,
    pub filepath: String,
    pub line: usize,
    pub column: usize,
    pub kind: String,
    /// The line of the source and the indicator under it, separated by a line feed; empty without a line to show
    pub snippet: String,
    /// The column of the last character of the indicator, in code points, or `column` without an indicator. It is
    /// not `Error::end_column`, which is the exclusive end of the region.
    pub end_column: usize,
    pub id: String,
    pub severity: Severity,
    pub doc_url: String,
    pub end_line: usize,
    pub fix: Option<Fix>,
    pub no_fix: Option<NoFix>,
    pub events: Vec<String>,
    pub permissions: BTreeMap<String, String>,
}

/// `Error.templateFields`: the fields of the finding, with the line of the source found by the index.
pub fn template_fields(e: &Error, x: Option<&LineIndex>) -> TemplateFields {
    let mut snippet = String::new();
    let mut end = e.column;
    if let Some(x) = x
        && e.line > 0
        && let Some(l) = x.line(e.line)
    {
        snippet = go_lossy(l).into_owned();
        let (i, last) = indicator(e, l);
        if !i.is_empty() {
            snippet.push('\n');
            snippet.push_str(&i);
            end = last;
        }
    }
    TemplateFields {
        message: e.message.clone(),
        filepath: e.filepath.clone(),
        line: e.line,
        column: e.column,
        kind: e.kind.clone(),
        snippet,
        end_column: end,
        id: e.id.clone(),
        severity: e.severity,
        doc_url: e.doc_url.clone(),
        end_line: if e.end_line == 0 { e.line } else { e.end_line },
        fix: e.fix.clone(),
        no_fix: e.no_fix.clone(),
        events: e.events.clone(),
        permissions: e.permissions.clone(),
    }
}

/// `GetTemplateFields`: [`template_fields`] with the source of the finding, which may be empty.
pub fn template_fields_source(e: &Error, src: &[u8]) -> TemplateFields {
    let x = (!src.is_empty() && e.line > 0).then(|| LineIndex::new(src));
    template_fields(e, x.as_ref())
}

impl TemplateFields {
    /// The JSON object of the fields, with the names and the `omitempty` of their tags in error.go.
    pub fn to_json(&self) -> Json {
        Object::new()
            .field("message", &self.message)
            .field_unless(self.filepath.is_empty(), "filepath", &self.filepath)
            .field("line", self.line)
            .field("column", self.column)
            .field("kind", &self.kind)
            .field_unless(self.snippet.is_empty(), "snippet", &self.snippet)
            .field("end_column", self.end_column)
            .field("id", &self.id)
            .field("severity", self.severity.as_str())
            .field_unless(self.doc_url.is_empty(), "doc_url", &self.doc_url)
            .field("end_line", self.end_line)
            .field_opt("fix", self.fix.as_ref().map(fix_json))
            .field_opt("no_fix", self.no_fix.as_ref().map(no_fix_json))
            .field_unless(self.events.is_empty(), "events", Json::Array(self.events.iter().map(Json::from).collect()))
            .field_unless(
                self.permissions.is_empty(),
                "permissions",
                sorted_map(self.permissions.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            )
            .build()
    }
}

/// The JSON of a `Fix`.
pub fn fix_json(f: &Fix) -> Json {
    let edits = f
        .edits
        .iter()
        .map(|e| Object::new().field("start", e.start).field("end", e.end).field("new_text", &e.new_text).build())
        .collect::<Vec<_>>();
    // A nil slice of edits is `null` in Go; a fix without edits is only made by hand
    let edits = if edits.is_empty() { Json::Null } else { Json::Array(edits) };
    Object::new()
        .field("description", &f.description)
        .field_unless(!f.unsafe_, "unsafe", true)
        .field("edits", edits)
        .build()
}

/// The JSON of a `NoFix`.
pub fn no_fix_json(n: &NoFix) -> Json {
    Object::new()
        .field("code", n.code.as_str())
        .field("reason", &n.reason)
        .field_unless(n.option.is_empty(), "option", &n.option)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(line: usize, column: usize, message: &str) -> Error {
        let mut e = Error::new("kind", "id", line, column, message);
        e.filepath = "filename.txt".to_string();
        e
    }

    fn pretty(e: &Error, src: &str) -> String {
        let mut b = Vec::new();
        pretty_print_source(&mut b, e, src.as_bytes(), false).unwrap();
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn pretty_print_like_go() {
        // TestErrorPrettyPrint in error_test.go
        let cases: &[(&str, usize, usize, &str, &str)] = &[
            ("simple message", 1, 1, "", "filename.txt:1:1: simple message [id]"),
            (
                "simple message with source",
                1,
                1,
                "this is source",
                "filename.txt:1:1: simple message with source [id]\n  |\n1 | this is source\n  | ^~~~",
            ),
            (
                "error at middle of source",
                1,
                6,
                "this is source",
                "filename.txt:1:6: error at middle of source [id]\n  |\n1 | this is source\n  |      ^~",
            ),
            (
                "error at end of source",
                1,
                15,
                "this is source",
                "filename.txt:1:15: error at end of source [id]\n  |\n1 | this is source\n  |               ^",
            ),
            (
                "error at one character word in source",
                1,
                5,
                "foo . bar",
                "filename.txt:1:5: error at one character word in source [id]\n  |\n1 | foo . bar\n  |     ^",
            ),
            (
                "error at space in source",
                1,
                4,
                "foo bar",
                "filename.txt:1:4: error at space in source [id]\n  |\n1 | foo bar\n  |    ^",
            ),
            (
                "simple message with multi-line source",
                3,
                3,
                "this\nis\nsource",
                "filename.txt:3:3: simple message with multi-line source [id]\n  |\n3 | source\n  |   ^~~~",
            ),
            (
                "error at end of multi-line source",
                3,
                7,
                "this\nis\nsource",
                "filename.txt:3:7: error at end of multi-line source [id]\n  |\n3 | source\n  |       ^",
            ),
            (
                "error at newline of multi-line source",
                2,
                3,
                "this\nis\nsource",
                "filename.txt:2:3: error at newline of multi-line source [id]\n  |\n2 | is\n  |   ^",
            ),
            (
                "error at blank line of multi-line source",
                2,
                1,
                "this\n\nsource",
                "filename.txt:2:1: error at blank line of multi-line source [id]\n  |\n2 | \n  | ^",
            ),
            (
                "error at line more than 10",
                11,
                2,
                "\n\n\n\n\n\n\n\n\n\nfooo",
                "filename.txt:11:2: error at line more than 10 [id]\n   |\n11 | fooo\n   |  ^~~",
            ),
            ("error at out of source", 2, 6, "aaa\nbbb\nccc", "filename.txt:2:6: error at out of source [id]"),
            (
                "error at zero column",
                1,
                0,
                "this is source",
                "filename.txt:1:0: error at zero column [id]\n  |\n1 | this is source\n  | ",
            ),
            (
                "error at zero line and zero column",
                0,
                0,
                "this is source",
                "filename.txt:0:0: error at zero line and zero column [id]",
            ),
        ];
        for (msg, line, col, src, want) in cases {
            assert_eq!(pretty(&err(*line, *col, msg), src), format!("{want}\n"), "{msg}");
        }
    }

    #[test]
    fn pretty_print_colors_like_fatih_color() {
        let mut e = err(1, 6, "msg");
        e.severity = Severity::Warn;
        let mut b = Vec::new();
        pretty_print_source(&mut b, &e, b"this is source", true).unwrap();
        let want = "\x1b[33mfilename.txt\x1b[0m\x1b[90m:\x1b[0m1\x1b[90m:\x1b[0m6\x1b[90m: \x1b[0m\x1b[1mwarning: msg\x1b[0m\x1b[90m [id]\n\x1b[0m\x1b[90m  |\n\x1b[0m\x1b[90m1 | \x1b[0mthis is source\n\x1b[90m  | \x1b[0m\x1b[32m     ^~\x1b[0m\n";
        assert_eq!(String::from_utf8(b).unwrap(), want);
    }

    #[test]
    fn template_fields_like_go() {
        // TestErrorGetTemplateFieldsOK and TestErrorGetTemplateFieldsColumnIsOutOfBounds
        for (col, end, src, snippet) in [
            (1, 4, "this is source", "this is source\n^~~~"),
            (1, 1, "", ""),
            (0, 0, "this is source", "this is source"),
            (9999, 9999, "this is source", "this is source"),
        ] {
            let f = template_fields_source(&err(1, col, "m"), src.as_bytes());
            assert_eq!((f.end_column, f.snippet.as_str()), (end, snippet), "column {col}");
        }
    }

    #[test]
    fn end_column_counts_code_points() {
        // TestTemplateFieldsEndColumnCountsCodePoints: five wide characters from column 11 end at column 15
        let f = template_fields_source(&err(4, 11, "m"), "on: push\njobs:\n  a:\n    name: 日本語です\n".as_bytes());
        assert_eq!(f.end_column, 15);
        assert_eq!(f.snippet, "    name: 日本語です\n          ^~~~~~~~~~");
    }

    #[test]
    fn region_over_lines_is_underlined_to_the_end_of_the_line() {
        let mut e = err(1, 3, "m");
        e.end_line = 2;
        e.end_column = 2;
        assert_eq!(indicator(&e, b"a b c  ").0, "  ^~~");
    }
}
