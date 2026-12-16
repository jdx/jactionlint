//! The JSON of Go's encoding/json, which the `json`, `jsonl` and `sarif` formats and the `json` filter of templates
//! write.
//!
//! [`Json`] keeps the order in which Go writes the members: the fields of a struct in the order of their declaration,
//! the keys of a map sorted. The builders of the formats put the members in that order, so the encoder writes them as
//! they come.

use std::fmt::Write;

/// A JSON value, with its members in the order of the output.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl From<&str> for Json {
    fn from(s: &str) -> Json {
        Json::Str(s.to_string())
    }
}

impl From<String> for Json {
    fn from(s: String) -> Json {
        Json::Str(s)
    }
}

impl From<&String> for Json {
    fn from(s: &String) -> Json {
        Json::Str(s.clone())
    }
}

impl From<bool> for Json {
    fn from(b: bool) -> Json {
        Json::Bool(b)
    }
}

impl From<i64> for Json {
    fn from(n: i64) -> Json {
        Json::Int(n.into())
    }
}

impl From<usize> for Json {
    fn from(n: usize) -> Json {
        Json::Int(n as i128)
    }
}

impl From<Vec<Json>> for Json {
    fn from(v: Vec<Json>) -> Json {
        Json::Array(v)
    }
}

/// Builds a JSON object member by member, like the fields of a Go struct with their `json` tags.
#[derive(Default)]
pub struct Object(Vec<(String, Json)>);

impl Object {
    pub fn new() -> Object {
        Object::default()
    }

    /// Adds a member.
    pub fn field(mut self, key: &str, value: impl Into<Json>) -> Object {
        self.0.push((key.to_string(), value.into()));
        self
    }

    /// Adds a member unless `omit` is true, as `omitempty` does for an empty value.
    pub fn field_unless(self, omit: bool, key: &str, value: impl Into<Json>) -> Object {
        if omit { self } else { self.field(key, value) }
    }

    /// Adds a member when the value is `Some`, as `omitempty` does for a nil pointer.
    pub fn field_opt(self, key: &str, value: Option<impl Into<Json>>) -> Object {
        match value {
            Some(v) => self.field(key, v),
            None => self,
        }
    }

    pub fn build(self) -> Json {
        Json::Object(self.0)
    }
}

/// A JSON object of a Go map: the members sorted by key, as encoding/json writes a map.
pub fn sorted_map<'a, V: Into<Json>>(entries: impl IntoIterator<Item = (&'a str, V)>) -> Json {
    let mut v: Vec<(String, Json)> = entries.into_iter().map(|(k, v)| (k.to_string(), v.into())).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Json::Object(v)
}

/// How to encode, as the options of `json.Encoder`.
#[derive(Clone, Copy, Debug)]
pub struct Encoding {
    /// `SetEscapeHTML`: `<`, `>` and `&` are written as `<`, `>` and `&`. It is on by default in Go.
    pub escape_html: bool,
    /// `SetIndent("", "  ")`
    pub indent: bool,
}

impl Default for Encoding {
    fn default() -> Encoding {
        Encoding { escape_html: true, indent: false }
    }
}

/// `json.NewEncoder(w).Encode(v)` with the options: the value followed by a line feed.
pub fn encode(v: &Json, enc: Encoding) -> String {
    let mut s = String::new();
    write_value(&mut s, v, enc, 0);
    s.push('\n');
    s
}

fn newline(s: &mut String, enc: Encoding, depth: usize) {
    if enc.indent {
        s.push('\n');
        for _ in 0..depth {
            s.push_str("  ");
        }
    }
}

fn write_value(s: &mut String, v: &Json, enc: Encoding, depth: usize) {
    match v {
        Json::Null => s.push_str("null"),
        Json::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
        Json::Int(n) => {
            let _ = write!(s, "{n}");
        }
        Json::Float(f) => s.push_str(&go_float(*f)),
        Json::Str(t) => write_string(s, t, enc.escape_html),
        Json::Array(items) => {
            if items.is_empty() {
                s.push_str("[]");
                return;
            }
            s.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                newline(s, enc, depth + 1);
                write_value(s, item, enc, depth + 1);
            }
            newline(s, enc, depth);
            s.push(']');
        }
        Json::Object(members) => {
            if members.is_empty() {
                s.push_str("{}");
                return;
            }
            s.push('{');
            for (i, (k, item)) in members.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                newline(s, enc, depth + 1);
                write_string(s, k, enc.escape_html);
                s.push(':');
                if enc.indent {
                    s.push(' ');
                }
                write_value(s, item, enc, depth + 1);
            }
            newline(s, enc, depth);
            s.push('}');
        }
    }
}

/// A float as encoding/json writes it: the shortest decimal which reads back as the same number, with an exponent
/// below 1e-6 and from 1e21 on (`floatEncoder` in Go). NaN and infinities are not JSON; they are written as `null`,
/// where Go fails.
pub fn go_float(f: f64) -> String {
    if !f.is_finite() {
        return "null".to_string();
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        // Go writes "1e+21" and "1e-07", then cuts the zero of a one-digit negative exponent
        let e = format!("{f:e}");
        let (m, exp) = e.split_once('e').unwrap();
        return match exp.strip_prefix('-') {
            Some(d) => format!("{m}e-{d}"),
            None if exp.len() < 2 => format!("{m}e+0{exp}"),
            None => format!("{m}e+{exp}"),
        };
    }
    format!("{f}")
}

/// A JSON string as encoding/json writes it.
pub fn write_string(s: &mut String, t: &str, escape_html: bool) {
    s.push('"');
    for c in t.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\u{8}' => s.push_str("\\b"),
            '\u{c}' => s.push_str("\\f"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(s, "\\u{:04x}", c as u32);
            }
            '<' | '>' | '&' if escape_html => {
                let _ = write!(s, "\\u{:04x}", c as u32);
            }
            '\u{2028}' => s.push_str("\\u2028"),
            '\u{2029}' => s.push_str("\\u2029"),
            c => s.push(c),
        }
    }
    s.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_like_go() {
        // From Go 1.27: json.NewEncoder(w).Encode(s), with and without SetEscapeHTML(false)
        let s = "a<b>&c\u{2028}\u{2029}\x00\x01\x08\x0c\x1f\x7f\t\n\r\"\\é😀";
        let v = Json::from(s);
        assert_eq!(
            encode(&v, Encoding::default()),
            "\"a\\u003cb\\u003e\\u0026c\\u2028\\u2029\\u0000\\u0001\\b\\f\\u001f\x7f\\t\\n\\r\\\"\\\\é😀\"\n"
        );
        let raw = Encoding { escape_html: false, indent: false };
        assert_eq!(encode(&v, raw), "\"a<b>&c\\u2028\\u2029\\u0000\\u0001\\b\\f\\u001f\x7f\\t\\n\\r\\\"\\\\é😀\"\n");
    }

    #[test]
    fn indent_like_go() {
        let v = Object::new()
            .field("a", Json::Object(vec![]))
            .field("b", Json::Array(vec![]))
            .field("c", Json::Array(vec!["x".into()]))
            .field("e", Json::Float(1.5))
            .field("f", Json::Float(1e21))
            .field("g", Json::Float(1e-7))
            .field("h", Json::Float(123456789.0))
            .build();
        let want = "{\n  \"a\": {},\n  \"b\": [],\n  \"c\": [\n    \"x\"\n  ],\n  \"e\": 1.5,\n  \"f\": 1e+21,\n  \"g\": 1e-7,\n  \"h\": 123456789\n}\n";
        assert_eq!(encode(&v, Encoding { escape_html: false, indent: true }), want);
        assert_eq!(go_float(1.5e-10), "1.5e-10");
        assert_eq!(go_float(-0.0), "-0");
        assert_eq!(go_float(0.000001), "0.000001");
    }
}
