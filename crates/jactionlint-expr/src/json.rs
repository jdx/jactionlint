//! The type of the value of `fromJSON('...')` with a literal, and the error of a broken JSON literal.
//!
//! The Go checker calls `json.Unmarshal` into `any` and reports the offset and the message of its `SyntaxError`
//! (`typeOfJSONValue` in expr_type.go). Go 1.27 builds encoding/json on encoding/json/v2 (goexperiment.jsonv2),
//! whose errors are those of jsontext translated to the old wording ("legacy semantics"). This module follows
//! that implementation: the whole value is validated first (`decoderState.CheckNextValue`), with the error
//! positions of jsontext/decode.go and internal/jsonwire/decode.go, then the type of the value is the type of the
//! JSON value. A number which overflows a float64 is an `UnmarshalTypeError`, which the checker does not report.

use std::collections::BTreeMap;

use super::types::{ArrayType, ExprType, ObjectType};
use jactionlint_core::gofmt::{go_is_print, go_quote, go_quote_rune};

/// The result of decoding a JSON literal.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum JsonResult {
    /// The type of the decoded value.
    Type(ExprType),
    /// A `json.SyntaxError`.
    SyntaxError { offset: usize, message: String },
    /// Another error, which the checker ignores.
    OtherError,
}

pub(crate) const MAX_NESTING_DEPTH: usize = 10000;

/// How deep the inferred type of a JSON value nests. A value inside more containers than this has the type any:
/// the reader accepts [`MAX_NESTING_DEPTH`] levels, as v2 does, but formatting, comparing or merging a type that
/// deep would exhaust the stack of a thread, where v2's growable goroutine stacks do not run out. The limit is
/// the one on the nesting of an expression ([`crate::parser::MAX_NESTING`]).
pub(crate) const MAX_JSON_TYPE_DEPTH: usize = crate::parser::MAX_NESTING;

/// An error of jsontext, before it is translated to a `SyntaxError`.
#[derive(Debug)]
pub(crate) enum JErr {
    /// `io.ErrUnexpectedEOF`.
    Eof,
    /// `jsonwire.InvalidTextError`: what is the raw invalid text.
    InvalidText {
        label: &'static str,
        what: Vec<u8>,
        place: String,
    },
    MaxDepth,
}

pub(crate) fn invalid_char(b: &[u8], place: impl Into<String>) -> JErr {
    let n = utf8_len_at(b, 0);
    JErr::InvalidText { label: "character", what: b[..n].to_vec(), place: place.into() }
}

fn invalid_escape(what: &[u8]) -> JErr {
    let label = if what.len() > 6 { "surrogate pair" } else { "escape sequence" };
    JErr::InvalidText { label, what: what.to_vec(), place: "in string".to_string() }
}

/// The length of the UTF-8 character at the offset, 1 for an invalid byte (as `utf8.DecodeRune`).
fn utf8_len_at(b: &[u8], i: usize) -> usize {
    if i >= b.len() {
        return 0;
    }
    let max = (b.len() - i).min(4);
    for w in 1..=max {
        if let Ok(s) = std::str::from_utf8(&b[i..i + w])
            && s.chars().count() == 1
        {
            return w;
        }
    }
    1
}

/// `jsonwire.QuoteRune`: an invalid byte is `'\xNN'`.
fn quote_rune_bytes(b: &[u8]) -> String {
    match std::str::from_utf8(b).ok().and_then(|s| s.chars().next()) {
        Some(c) => go_quote_rune(c),
        None => format!("'\\x{:x}'", b[0]),
    }
}

/// `strconv.Quote` of bytes which may be invalid UTF-8.
fn quote_bytes(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => go_quote(s),
        Err(_) => {
            let mut out = String::from("\"");
            let mut i = 0;
            while i < b.len() {
                let w = utf8_len_at(b, i);
                match std::str::from_utf8(&b[i..i + w]) {
                    Ok(s) => {
                        let q = go_quote(s);
                        out.push_str(&q[1..q.len() - 1]);
                    }
                    Err(_) => out.push_str(&format!("\\x{:02x}", b[i])),
                }
                i += w;
            }
            out.push('"');
            out
        }
    }
}

impl JErr {
    /// The message of the error (`InvalidTextError.Error`).
    pub(crate) fn text(&self) -> String {
        match self {
            JErr::Eof => "unexpected end of JSON input".to_string(),
            JErr::MaxDepth => "exceeded max depth".to_string(),
            JErr::InvalidText { label, what, place } => {
                let runes = String::from_utf8_lossy(what).chars().count();
                let lossy = std::str::from_utf8(what).is_err();
                let w = if runes == 1 && !lossy || what.len() == 1 {
                    quote_rune_bytes(what)
                } else if lossy
                    || String::from_utf8_lossy(what)
                        .chars()
                        .any(|r| r == '`' || r == '\u{fffd}' || r.is_whitespace() || !go_is_print(r))
                {
                    quote_bytes(what)
                } else {
                    format!("`{}`", String::from_utf8_lossy(what))
                };
                format!("invalid {label} {w} {place}").trim_end_matches(' ').to_string()
            }
        }
    }

    /// The `SyntaxError` which `wrapSyntacticError` and `transformSyntacticError` make of the error at the
    /// position.
    fn into_syntax_error(self, pos: usize) -> JsonResult {
        let offset = match &self {
            JErr::Eof => pos,
            JErr::InvalidText { what, .. } => pos + what.len(),
            JErr::MaxDepth => pos + 1,
        };
        let mut msg = self.text();
        if let Some(i) = msg.find(" (expecting")
            && !msg.contains(" in literal")
        {
            msg.truncate(i);
        }
        JsonResult::SyntaxError { offset, message: replace_legacy_words(&msg) }
    }
}

/// `syntaxErrorReplacer` of encoding/json: the words of v1.
pub(crate) fn replace_legacy_words(s: &str) -> String {
    const PAIRS: [(&str, &str); 5] = [
        ("object name", "object key"),
        ("at start of value", "looking for beginning of value"),
        ("at start of string", "looking for beginning of object key string"),
        ("after object value", "after object key:value pair"),
        ("in number", "in numeric literal"),
    ];
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        for (old, new) in PAIRS {
            if s[i..].starts_with(old) {
                out.push_str(new);
                i += old.len();
                continue 'outer;
            }
        }
        let c = s[i..].chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

pub(crate) struct Decoder<'a> {
    pub(crate) b: &'a [u8],
    /// A number did not fit in a float64.
    pub(crate) overflow: bool,
}

/// A container which is being decoded.
enum Frame {
    Array { elem: Option<ExprType> },
    Object { props: BTreeMap<String, ExprType>, key: String },
}

pub(crate) type Step<T> = Result<T, (usize, JErr)>;

impl Decoder<'_> {
    pub(crate) fn ws(&self, mut pos: usize) -> usize {
        while pos < self.b.len() && is_ws(self.b[pos]) {
            pos += 1;
        }
        pos
    }

    /// Skips white space and fails at the end of the input.
    pub(crate) fn ws_more(&self, pos: usize) -> Step<usize> {
        let pos = self.ws(pos);
        if pos >= self.b.len() { Err((pos, JErr::Eof)) } else { Ok(pos) }
    }

    /// `ConsumeLiteral`.
    pub(crate) fn literal(&self, pos: usize, lit: &str) -> Step<usize> {
        let rest = &self.b[pos..];
        let l = lit.as_bytes();
        for i in 0..rest.len().min(l.len()) {
            if rest[i] != l[i] {
                let place = format!("in literal {lit} (expecting {})", go_quote_rune(char::from(l[i])));
                return Err((pos + i, invalid_char(&rest[i..], place)));
            }
        }
        if rest.len() < l.len() {
            return Err((self.b.len(), JErr::Eof));
        }
        Ok(pos + l.len())
    }

    /// `ConsumeStringResumable` without the validation of UTF-8 (`AllowInvalidUTF8`). It returns the end of the
    /// string.
    pub(crate) fn string(&self, pos: usize) -> Step<usize> {
        let b = &self.b[pos..];
        if b.is_empty() {
            return Err((pos, JErr::Eof));
        }
        if b[0] != b'"' {
            return Err((pos, invalid_char(b, "at start of string (expecting '\"')")));
        }
        let mut n = 1;
        while n < b.len() {
            while n < b.len() && b[n] < 0x80 && b[n] >= b' ' && b[n] != b'\\' && b[n] != b'"' {
                n += 1;
            }
            if n >= b.len() {
                return Err((pos + n, JErr::Eof));
            }
            if b[n] == b'"' {
                return Ok(pos + n + 1);
            }
            let rn = utf8_len_at(b, n);
            if b[n] >= 0x80 {
                // The input is a Rust string, so this is valid UTF-8
                n += rn;
            } else if b[n] == b'\\' {
                let resume = n;
                if b.len() < n + 2 {
                    return Err((pos + resume, JErr::Eof));
                }
                match b[n + 1] {
                    b'/' | b'"' | b'\\' | b'b' | b'f' | b'n' | b'r' | b't' => n += 2,
                    b'u' => {
                        if b.len() < n + 6 {
                            if has_escaped_utf16_prefix(&b[n..]) {
                                return Err((pos + resume, JErr::Eof));
                            }
                            return Err((pos + n, invalid_escape(&b[n..])));
                        }
                        if parse_hex_u16(&b[n + 2..n + 6]).is_none() {
                            return Err((pos + n, invalid_escape(&b[n..n + 6])));
                        }
                        n += 6;
                    }
                    _ => {
                        // jsonwire takes b[n:n+2], so the escape keeps only the first byte of a character that
                        // is longer, as in v2: `"a\é"` is `invalid escape sequence "\\\xc3" in string`
                        let end = n + 1 + utf8_len_at(b, n + 1).min(1);
                        return Err((pos + n, invalid_escape(&b[n..end])));
                    }
                }
            } else {
                // A control character
                return Err((pos + n, invalid_char(&b[n..], "in string (expecting non-control character)")));
            }
        }
        Err((pos + n, JErr::Eof))
    }

    /// `ConsumeNumberResumable` and `decoderState.consumeNumber`, on the whole input.
    pub(crate) fn number(&self, pos: usize) -> Step<usize> {
        let b = &self.b[pos..];
        let digit = |i: usize| i < b.len() && b[i].is_ascii_digit();
        let mut n = 0;
        // The integer part, with an optional minus sign
        if !b.is_empty() && b[0] == b'-' {
            n += 1;
        }
        if n >= b.len() {
            return Err((pos, JErr::Eof));
        }
        if b[n] == b'0' {
            n += 1;
        } else if (b'1'..=b'9').contains(&b[n]) {
            n += 1;
            while digit(n) {
                n += 1;
            }
        } else {
            return Err((pos + n, invalid_char(&b[n..], "in number (expecting digit)")));
        }
        // The fraction part
        if n < b.len() && b[n] == b'.' {
            n += 1;
            if n >= b.len() {
                return Err((pos, JErr::Eof));
            }
            if !digit(n) {
                return Err((pos + n, invalid_char(&b[n..], "in number (expecting digit)")));
            }
            while digit(n) {
                n += 1;
            }
        }
        // The exponent part
        if n < b.len() && (b[n] == b'e' || b[n] == b'E') {
            n += 1;
            if n < b.len() && (b[n] == b'-' || b[n] == b'+') {
                n += 1;
            }
            if n >= b.len() {
                return Err((pos, JErr::Eof));
            }
            if !digit(n) {
                return Err((pos + n, invalid_char(&b[n..], "in number (expecting digit)")));
            }
            while digit(n) {
                n += 1;
            }
        }
        Ok(pos + n)
    }

    /// Decodes a scalar value at the position, which is not white space. It returns its type and its end.
    fn scalar(&mut self, pos: usize) -> Step<(ExprType, usize)> {
        let ty;
        let end = match self.b[pos] {
            b'n' => {
                ty = ExprType::Null;
                self.literal(pos, "null")?
            }
            b't' => {
                ty = ExprType::Bool;
                self.literal(pos, "true")?
            }
            b'f' => {
                ty = ExprType::Bool;
                self.literal(pos, "false")?
            }
            b'"' => {
                ty = ExprType::String;
                self.string(pos)?
            }
            b'-' | b'0'..=b'9' => {
                ty = ExprType::Number;
                let end = self.number(pos)?;
                let text = std::str::from_utf8(&self.b[pos..end]).unwrap_or("0");
                if text.parse::<f64>().map_or(true, f64::is_infinite) {
                    self.overflow = true;
                }
                end
            }
            _ => return Err((pos, invalid_char(&self.b[pos..], "at start of value"))),
        };
        Ok((ty, end))
    }

    /// Decodes the name of an object member at the position, and the ':' after it. It returns the name and the
    /// position of the value.
    pub(crate) fn object_name(&self, pos: usize) -> Step<(String, usize)> {
        let end = self.string(pos)?;
        let name = unquote(&self.b[pos..end]);
        let p = self.ws_more(end)?;
        if self.b[p] != b':' {
            return Err((p, invalid_char(&self.b[p..], "after object name (expecting ':')")));
        }
        let p = self.ws_more(p + 1)?;
        Ok((name, p))
    }

    /// Decodes the value at the position, which is not white space, and returns its type and its end.
    fn value(&mut self, mut pos: usize) -> Step<(ExprType, usize)> {
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            // Start a value at pos
            let mut done: Option<ExprType> = None;
            match self.b[pos] {
                c @ (b'{' | b'[') => {
                    if stack.len() + 1 == MAX_NESTING_DEPTH + 1 {
                        return Err((pos, JErr::MaxDepth));
                    }
                    let p = self.ws_more(pos + 1)?;
                    if c == b'{' {
                        if self.b[p] == b'}' {
                            pos = p + 1;
                            done = Some(ExprType::Object(ObjectType::new_strict(BTreeMap::new())));
                        } else {
                            let (key, p) = self.object_name(p)?;
                            stack.push(Frame::Object { props: BTreeMap::new(), key });
                            pos = p;
                        }
                    } else if self.b[p] == b']' {
                        pos = p + 1;
                        done = Some(ExprType::Array(ArrayType::new(ExprType::Any)));
                    } else {
                        stack.push(Frame::Array { elem: None });
                        pos = p;
                    }
                }
                _ => {
                    let (ty, end) = self.scalar(pos)?;
                    pos = end;
                    done = Some(ty);
                }
            }

            // Finish values and close containers until a new value starts
            while let Some(mut ty) = done.take() {
                // A value inside more than MAX_JSON_TYPE_DEPTH containers is any, so no deep type is ever built
                if stack.len() > MAX_JSON_TYPE_DEPTH {
                    ty = ExprType::Any;
                }
                let Some(top) = stack.last_mut() else {
                    return Ok((ty, pos));
                };
                match top {
                    Frame::Array { elem } => {
                        *elem = Some(match elem.take() {
                            None => ty,
                            Some(e) => e.merge(ty),
                        });
                    }
                    Frame::Object { props, key } => {
                        props.insert(std::mem::take(key), ty);
                    }
                }
                let p = self.ws_more(pos)?;
                let is_array = matches!(top, Frame::Array { .. });
                match (self.b[p], is_array) {
                    (b',', true) => pos = self.ws_more(p + 1)?,
                    (b',', false) => {
                        let p = self.ws_more(p + 1)?;
                        let (name, p) = self.object_name(p)?;
                        if let Some(Frame::Object { key, .. }) = stack.last_mut() {
                            *key = name;
                        }
                        pos = p;
                    }
                    (b']', true) | (b'}', false) => {
                        pos = p + 1;
                        done = Some(match stack.pop() {
                            Some(Frame::Array { elem }) => ExprType::array(elem.unwrap_or(ExprType::Any)),
                            Some(Frame::Object { props, .. }) => ExprType::Object(ObjectType::new_strict(props)),
                            None => unreachable!(),
                        });
                    }
                    (_, true) => {
                        return Err((p, invalid_char(&self.b[p..], "after array element (expecting ',' or ']')")));
                    }
                    (_, false) => {
                        return Err((p, invalid_char(&self.b[p..], "after object value (expecting ',' or '}')")));
                    }
                }
            }
        }
    }
}

fn has_escaped_utf16_prefix(b: &[u8]) -> bool {
    b.iter().enumerate().all(|(i, &c)| match i {
        0 => c == b'\\',
        1 => c == b'u',
        2..=5 => c.is_ascii_hexdigit(),
        _ => true,
    })
}

fn parse_hex_u16(b: &[u8]) -> Option<u16> {
    if b.len() != 4 || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(b).ok()?, 16).ok()
}

/// The value of a valid JSON string literal (`AppendUnquote`). A broken surrogate pair is U+FFFD.
pub(crate) fn unquote(b: &[u8]) -> String {
    let b = &b[1..b.len() - 1];
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut n = 0;
    while n < b.len() {
        if b[n] != b'\\' {
            out.push(b[n]);
            n += 1;
            continue;
        }
        match b[n + 1] {
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let v1 = parse_hex_u16(&b[n + 2..n + 6]).unwrap_or(0xfffd);
                n += 6;
                let mut r = char::from_u32(u32::from(v1));
                if (0xd800..0xe000).contains(&v1) {
                    r = None;
                    if (0xd800..0xdc00).contains(&v1)
                        && n + 6 <= b.len()
                        && b[n] == b'\\'
                        && b[n + 1] == b'u'
                        && let Some(v2) = parse_hex_u16(&b[n + 2..n + 6])
                        && (0xdc00..0xe000).contains(&v2)
                    {
                        r = char::from_u32(0x10000 + ((u32::from(v1) - 0xd800) << 10) + (u32::from(v2) - 0xdc00));
                        n += 6;
                    }
                }
                let mut buf = [0; 4];
                out.extend_from_slice(r.unwrap_or('\u{fffd}').encode_utf8(&mut buf).as_bytes());
                continue;
            }
            c => out.push(c), // '"', '\\' and '/'
        }
        n += 2;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes the JSON text as `json.Unmarshal` into `any` and returns the type of the value (`typeOfJSONValue`), or
/// the error.
pub(super) fn type_of_json(src: &str) -> JsonResult {
    let b = src.as_bytes();
    let mut d = Decoder { b, overflow: false };

    // decoderState.PeekKind at the top level
    let pos = d.ws(0);
    if pos >= b.len() {
        // io.EOF before any value: the offset is the length of the input
        return JErr::Eof.into_syntax_error(b.len());
    }
    if b[pos] == b',' || b[pos] == b':' {
        return invalid_char(&b[pos..], "at start of value").into_syntax_error(pos);
    }

    let (ty, end) = match d.value(pos) {
        Ok(v) => v,
        Err((p, e)) => return e.into_syntax_error(p),
    };

    // decoderState.checkEOF
    let p = d.ws(end);
    if p < b.len() {
        return invalid_char(&b[p..], "after top-level value").into_syntax_error(p);
    }

    if d.overflow {
        return JsonResult::OtherError;
    }
    JsonResult::Type(ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(src: &str) -> (usize, String) {
        match type_of_json(src) {
            JsonResult::SyntaxError { offset, message } => (offset, message),
            r => panic!("{src:?} did not fail: {r:?}"),
        }
    }

    #[test]
    fn syntax_errors_like_go() {
        // The offsets and messages of json.Unmarshal of Go 1.27
        let cases: &[(&str, usize, &str)] = &[
            (r#"{"a":}"#, 6, "invalid character '}' looking for beginning of value"),
            ("[1,2", 4, "unexpected end of JSON input"),
            ("", 0, "unexpected end of JSON input"),
            (" \n\r\t", 4, "unexpected end of JSON input"),
            ("tru", 3, "unexpected end of JSON input"),
            (r#"{"a" 1}"#, 6, "invalid character '1' after object key"),
            ("1 2", 3, "invalid character '2' after top-level value"),
            (r#""\x""#, 3, r"invalid escape sequence `\x` in string"),
            (r#"{"a":1,}"#, 8, "invalid character '}' looking for beginning of object key string"),
            ("\"a\x01\"", 3, r"invalid character '\x01' in string"),
            ("-", 0, "unexpected end of JSON input"),
            ("01", 2, "invalid character '1' after top-level value"),
            ("1.", 0, "unexpected end of JSON input"),
            ("[1.", 1, "unexpected end of JSON input"),
            ("1e", 0, "unexpected end of JSON input"),
            (r#""\u12g4""#, 7, r"invalid escape sequence `\u12g4` in string"),
            ("nul", 3, "unexpected end of JSON input"),
            ("{1:2}", 2, "invalid character '1' looking for beginning of object key string"),
            ("[1}", 3, "invalid character '}' after array element"),
            ("'a'", 1, r"invalid character '\'' looking for beginning of value"),
            ("é", 2, "invalid character 'é' looking for beginning of value"),
            ("nulx", 4, "invalid character 'x' in literal null (expecting 'l')"),
            ("-a", 2, "invalid character 'a' in numeric literal"),
            (r#"{"X":12x}"#, 8, "invalid character 'x' after object key:value pair"),
            (",", 1, "invalid character ',' looking for beginning of value"),
            (r#""foo"#, 4, "unexpected end of JSON input"),
            (r#"["foo""#, 6, "unexpected end of JSON input"),
            (r#"{"foo": true"#, 12, "unexpected end of JSON input"),
        ];
        for &(src, offset, msg) in cases {
            assert_eq!(err(src), (offset, msg.to_string()), "input {src:?}");
        }
    }

    #[test]
    fn types_of_values() {
        let ty = |s: &str| match type_of_json(s) {
            JsonResult::Type(t) => t.to_string(),
            r => panic!("{s:?}: {r:?}"),
        };
        assert_eq!(ty("null"), "null");
        assert_eq!(ty(" true "), "bool");
        assert_eq!(ty("-1.5e3"), "number");
        assert_eq!(ty(r#""s""#), "string");
        assert_eq!(ty("[]"), "array<any>");
        assert_eq!(ty(r#"["a", 1]"#), "array<string>");
        assert_eq!(ty(r#"[1, "a"]"#), "array<string>");
        assert_eq!(ty("[null, 1]"), "array<any>");
        assert_eq!(ty("{}"), "{}");
        assert_eq!(ty(r#"{"b": [true], "a": {"c": null}}"#), "{a: {c: null}; b: array<bool>}");
        assert_eq!(
            ty(r#"{"a\u0062": 1, "\ud83d\ude00": 2, "\ud800x": 3}"#),
            "{ab: number; \u{fffd}x: number; \u{1f600}: number}"
        );
        assert_eq!(type_of_json("[1e400]"), JsonResult::OtherError);
        assert_eq!(err("[1e400"), (6, "unexpected end of JSON input".to_string()));
    }
}
