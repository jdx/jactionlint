//! JSON text written the way Go's `encoding/json` writes it: `json.Marshal` and `json.Encoder` with
//! `SetEscapeHTML` and `SetIndent`. The JSON schemas, the baseline file and `--list-rules --format json` must match v2
//! byte for byte.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// A JSON value. An object keeps the order of its members: a Go struct is written in the order of its fields and a
/// Go map sorted by key ([`Json::map`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// An object with the members sorted by key, like a Go map.
    pub fn map(m: BTreeMap<String, Json>) -> Json {
        Json::Object(m.into_iter().collect())
    }

    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    pub fn strings<S: AsRef<str>>(ss: &[S]) -> Json {
        Json::Array(ss.iter().map(|s| Json::Str(s.as_ref().to_string())).collect())
    }
}

/// How the text is written.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    /// Escape `<`, `>` and `&` (the default of Go's encoder).
    pub escape_html: bool,
    /// The indentation of one level (`SetIndent("", indent)`), or `None` for compact output.
    pub indent: Option<&'a str>,
}

/// `json.Encoder.Encode`: the value and a newline.
pub fn encode(v: &Json, opts: Options<'_>) -> String {
    let mut out = String::new();
    write_value(&mut out, v, opts, 0);
    out.push('\n');
    out
}

fn newline(out: &mut String, opts: Options<'_>, depth: usize) {
    if let Some(ind) = opts.indent {
        out.push('\n');
        for _ in 0..depth {
            out.push_str(ind);
        }
    }
}

fn write_value(out: &mut String, v: &Json, opts: Options<'_>, depth: usize) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Json::Float(f) => out.push_str(&format_float(*f)),
        Json::Str(s) => write_string(out, s, opts.escape_html),
        Json::Array(items) => {
            out.push('[');
            if !items.is_empty() {
                for (i, it) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, opts, depth + 1);
                    write_value(out, it, opts, depth + 1);
                }
                newline(out, opts, depth);
            }
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            if !members.is_empty() {
                for (i, (k, it)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, opts, depth + 1);
                    write_string(out, k, opts.escape_html);
                    out.push(':');
                    if opts.indent.is_some() {
                        out.push(' ');
                    }
                    write_value(out, it, opts, depth + 1);
                }
                newline(out, opts, depth);
            }
            out.push('}');
        }
    }
}

/// A string as `encoding/json` quotes it.
pub fn write_string(out: &mut String, s: &str, escape_html: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '<' | '>' | '&' if escape_html => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A float64 as `encoding/json` writes it: the shortest representation, in exponent form below 1e-6 and from 1e21,
/// with a two-digit exponent written without padding (`1e-7`, `1e+21`).
pub fn format_float(f: f64) -> String {
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        // Rust writes 1e-7 and 1e21; Go writes 1e-07 then trims it to 1e-7, and 1e+21
        let s = format!("{f:e}");
        let (m, e) = s.split_once('e').expect("exponent form");
        let (sign, digits) = match e.strip_prefix('-') {
            Some(d) => ("-", d),
            None => ("+", e),
        };
        return format!("{m}e{sign}{digits}");
    }
    let s = format!("{f}");
    if s == "-0" { "-0".to_string() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_like_go() {
        let mut s = String::new();
        write_string(&mut s, "a<b>&\"\\\n\u{1}\u{8}\u{2028}é", true);
        assert_eq!(s, "\"a\\u003cb\\u003e\\u0026\\\"\\\\\\n\\u0001\\b\\u2028é\"");
        let mut s = String::new();
        write_string(&mut s, "<", false);
        assert_eq!(s, "\"<\"");
    }

    #[test]
    fn floats_like_go() {
        for (f, want) in
            [(0.5, "0.5"), (100.0, "100"), (1e21, "1e+21"), (1e-7, "1e-7"), (123456789.0, "123456789"), (0.0, "0")]
        {
            assert_eq!(format_float(f), want);
        }
    }

    #[test]
    fn indent_like_go() {
        let v = Json::Object(vec![
            ("a".to_string(), Json::Array(vec![])),
            ("b".to_string(), Json::Object(vec![])),
            ("c".to_string(), Json::Array(vec![Json::Int(1), Json::Null])),
        ]);
        assert_eq!(
            encode(&v, Options { escape_html: false, indent: Some("  ") }),
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    null\n  ]\n}\n"
        );
        assert_eq!(encode(&v, Options::default()), "{\"a\":[],\"b\":{},\"c\":[1,null]}\n");
    }
}
