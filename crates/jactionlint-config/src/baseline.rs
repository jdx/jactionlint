//! The baseline of accepted findings (baseline.go and the pure parts of linter_baseline.go): the file format, the
//! identity of a finding (fingerprint, context and occurrence) and how findings are matched against the entries.
//!
//! The linter owns the run: it computes the identities of the findings of each file with [`compute_baseline_info`]
//! once they are final, marks the ones the baseline accepts with [`BaselineState::match_file`], and at the end of the
//! run reports the entries nothing matched ([`BaselineState::unused_entries`]). Writing a baseline is
//! [`Baseline::from_findings`] and [`Baseline::marshal`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use jactionlint_core::Error;
use jactionlint_core::gofmt::go_quote;

use crate::Config;
use crate::gojson::{self, Json};
use crate::gopath;
use crate::goregex::GoRegexp;

/// `DefaultBaselineFile`: the path of the baseline file relative to the root of the repository.
pub const DEFAULT_BASELINE_FILE: &str = ".github/jactionlint-baseline.json";

/// `baselineVersion`: the format version of the baseline file.
pub const BASELINE_VERSION: i64 = 1;

/// `unusedBaselineEntryID`: the rule of the entries which match nothing.
pub const UNUSED_BASELINE_ENTRY_ID: &str = "unused-baseline-entry";

/// One accepted finding of a baseline file (`BaselineEntry`). It identifies the finding without its line number, so
/// that it survives edits which only move the line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaselineEntry {
    /// The path of the file relative to the root of the repository, with forward slashes.
    pub file: String,
    /// The ID of the rule.
    pub rule: String,
    /// A hash of the rule, the enclosing job or top-level key, the trimmed source line and the normalized message.
    pub fingerprint: String,
    /// The same hash without the message, which still matches when a release rewords the message.
    pub context: String,
    /// Tells identical findings (same fingerprint in the same file) apart, from 0 in the order of the file.
    pub occurrence: i64,
    /// The message when the baseline was written, for readers of the file.
    pub message: String,
    /// The line of the entry in the baseline file (0 when it was not read from a file).
    pub line: usize,
}

/// A set of accepted findings (`Baseline`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    pub version: i64,
    /// The entries in the order of the file.
    pub entries: Vec<BaselineEntry>,
}

/// `ReadBaselineFile`.
pub fn read_baseline_file(path: &str) -> Result<Baseline, String> {
    let b = gopath::read_file(path)
        .map_err(|(_, msg)| format!("could not read baseline file {}: {msg}", go_quote(path)))?;
    parse_baseline(&b).map_err(|e| format!("could not parse baseline file {}: {e}", go_quote(path)))
}

/// `ParseBaseline`: the content of a baseline file, with the errors of v2, which reads it with the token API of
/// Go's `json.Decoder`.
pub fn parse_baseline(b: &[u8]) -> Result<Baseline, String> {
    let mut bl = Baseline::default();
    let mut s = Stream { b, pos: 0, depth: 0 };
    if s.peek() != Some(b'{') {
        return Err("a baseline must be a JSON object".to_string());
    }
    s.pos += 1;
    s.depth = 1;
    let mut first = true;
    loop {
        // dec.More()
        let c = match s.peek() {
            None => return Err(END_OF_INPUT.to_string()),
            Some(b'}' | b']') => break,
            Some(c) => c,
        };
        // dec.Token(): the key
        if !first {
            if c != b',' {
                return Err(format!("invalid character {} after object key:value pair", quote_char(b, s.pos)));
            }
            s.pos += 1;
            match s.peek() {
                None => return Err(END_OF_INPUT.to_string()),
                Some(b'}' | b']' | b',') => return Err(TRAILING_COMMA.to_string()),
                Some(b'"') => {}
                Some(_) => return Err(MEMBER_NAME.to_string()),
            }
        } else if c == b',' {
            return Err(TRAILING_COMMA.to_string());
        } else if c != b'"' {
            return Err(MEMBER_NAME.to_string());
        }
        first = false;
        let key = s.string()?;
        match key.as_str() {
            "version" => {
                let v = s.value_after_key().map_err(|e| format!("invalid \"version\": {e}"))?;
                match v {
                    Value::Null => {}
                    Value::Number(n) => {
                        bl.version = go_int(&n).ok_or_else(|| {
                            format!("invalid \"version\": json: cannot unmarshal number {n} into Go value of type int")
                        })?;
                    }
                    v => {
                        return Err(format!(
                            "invalid \"version\": json: cannot unmarshal {} into Go value of type int",
                            v.kind()
                        ));
                    }
                }
            }
            "entries" => {
                let not_array = || "\"entries\" must be an array".to_string();
                if s.peek() != Some(b':') {
                    return Err(not_array());
                }
                s.pos += 1;
                if s.peek() != Some(b'[') {
                    return Err(not_array());
                }
                s.pos += 1;
                s.depth += 1;
                let mut first_el = true;
                loop {
                    let c = match s.peek() {
                        None => return Err(END_OF_INPUT.to_string()),
                        Some(b']' | b'}') => break,
                        Some(c) => c,
                    };
                    if !first_el {
                        if c != b',' {
                            return Err(format!("invalid character {} after array element", quote_char(b, s.pos)));
                        }
                        s.pos += 1;
                        match s.peek() {
                            None => return Err(END_OF_INPUT.to_string()),
                            Some(b']' | b'}') => return Err(TRAILING_COMMA.to_string()),
                            Some(_) => {}
                        }
                    }
                    first_el = false;
                    let start = s.pos;
                    let v = s.value()?;
                    let n = bl.entries.len() + 1;
                    let mut e = decode_entry(&v).map_err(|err| format!("invalid entry {n}: {err}"))?;
                    if e.file.is_empty() || e.rule.is_empty() || e.fingerprint.is_empty() {
                        return Err(format!("entry {n} needs \"file\", \"rule\" and \"fingerprint\""));
                    }
                    e.line = 1 + b[..start].iter().filter(|&&c| c == b'\n').count();
                    bl.entries.push(e);
                }
                // dec.Token(): the end of the array
                match s.peek() {
                    Some(b']') => s.close(),
                    _ => {
                        let what = if first_el { "looking for beginning of value" } else { "after array element" };
                        return Err(format!("invalid character {} {what}", quote_char(b, s.pos)));
                    }
                }
            }
            _ => {
                s.value_after_key()?;
            }
        }
    }
    if bl.version != BASELINE_VERSION {
        return Err(format!(
            "unsupported baseline version {}. this jactionlint reads version {BASELINE_VERSION}. regenerate the file with --baseline-write",
            bl.version
        ));
    }
    Ok(bl)
}

const END_OF_INPUT: &str = "unexpected end of JSON input";
const UNEXPECTED_EOF: &str = "unexpected EOF";
const TRAILING_COMMA: &str = "invalid character ',' looking for beginning of value";
const MEMBER_NAME: &str = "object member name must be a string";

/// A JSON value read from the file. Numbers keep their text.
#[derive(Debug)]
enum Value {
    Null,
    Bool,
    Number(String),
    Str(String),
    Array,
    Object(Vec<(String, Value)>),
}

impl Value {
    /// The name of the kind in the errors of `json.Unmarshal`.
    fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool => "bool",
            Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Array => "array",
            Value::Object(_) => "object",
        }
    }
}

/// The value of a JSON number for a Go `int`: an integer literal in the range of `int64`.
fn go_int(n: &str) -> Option<i64> {
    if n.contains(['.', 'e', 'E']) {
        return None;
    }
    n.parse().ok()
}

/// `json.Unmarshal` of an entry into `BaselineEntry`: the keys are matched without regard to case, and a null leaves
/// the field as it is.
fn decode_entry(v: &Value) -> Result<BaselineEntry, String> {
    let mut e = BaselineEntry::default();
    let members = match v {
        Value::Null => return Ok(e),
        Value::Object(m) => m,
        v => {
            return Err(format!("json: cannot unmarshal {} into Go value of type jactionlint.BaselineEntry", v.kind()));
        }
    };
    let mut first_err: Option<String> = None;
    for (k, v) in members {
        const FIELDS: &[&str] = &["file", "rule", "fingerprint", "context", "occurrence", "message"];
        let Some(field) =
            FIELDS.iter().find(|f| **f == k).or_else(|| FIELDS.iter().find(|f| f.eq_ignore_ascii_case(k)))
        else {
            continue;
        };
        if matches!(v, Value::Null) {
            continue;
        }
        let mut fail = |ty: &str, detail: String| {
            if first_err.is_none() {
                first_err = Some(format!(
                    "json: cannot unmarshal {detail} into Go struct field BaselineEntry.{field} of type {ty}"
                ));
            }
        };
        if *field == "occurrence" {
            match v {
                Value::Number(n) => match go_int(n) {
                    Some(i) => e.occurrence = i,
                    None => fail("int", format!("number {n}")),
                },
                v => fail("int", v.kind().to_string()),
            }
            continue;
        }
        let Value::Str(s) = v else {
            fail("string", v.kind().to_string());
            continue;
        };
        let dst = match *field {
            "file" => &mut e.file,
            "rule" => &mut e.rule,
            "fingerprint" => &mut e.fingerprint,
            "context" => &mut e.context,
            _ => &mut e.message,
        };
        *dst = s.clone();
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(e),
    }
}

/// `quoteChar` of encoding/json: the character at the offset for the syntax errors.
fn quote_char(b: &[u8], pos: usize) -> String {
    let Some(&c) = b.get(pos) else { return "''".to_string() };
    match c {
        b'\'' => "'\\''".to_string(),
        b'"' => "'\"'".to_string(),
        _ => {
            let s = if c < 0x80 {
                (c as char).to_string()
            } else {
                String::from_utf8_lossy(&b[pos..(pos + 4).min(b.len())])
                    .chars()
                    .next()
                    .unwrap_or('\u{fffd}')
                    .to_string()
            };
            let q = go_quote(&s);
            format!("'{}'", &q[1..q.len() - 1])
        }
    }
}

/// A reader of JSON text with the syntax errors of encoding/json.
struct Stream<'a> {
    b: &'a [u8],
    pos: usize,
    /// How many objects and arrays are open, the object of the file included.
    depth: usize,
}

/// The deepest nesting of objects and arrays which encoding/json reads, the object of the file included. Deeper
/// is the error "exceeded max depth".
const MAX_DEPTH: usize = 10000;

impl Stream<'_> {
    /// The next byte which is not white space, which is not consumed.
    fn peek(&mut self) -> Option<u8> {
        while let Some(&c) = self.b.get(self.pos) {
            if !matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
                return Some(c);
            }
            self.pos += 1;
        }
        None
    }

    fn err(&self, what: &str) -> String {
        format!("invalid character {} {what}", quote_char(self.b, self.pos))
    }

    /// The value of a member, after its key: the colon and the value (`Decoder.Decode` after `Token` read the key).
    fn value_after_key(&mut self) -> Result<Value, String> {
        match self.peek() {
            None => Err(UNEXPECTED_EOF.to_string()),
            Some(b':') => {
                self.pos += 1;
                self.value()
            }
            Some(_) => Err(self.err("after object key")),
        }
    }

    /// A value. Nested values are read with a stack of their own, not by recursion, so that the depth is limited by
    /// [`MAX_DEPTH`] and not by the stack. Only the members of the outermost object are kept: an entry needs no more.
    fn value(&mut self) -> Result<Value, String> {
        enum Frame {
            Object { members: Vec<(String, Value)>, key: String },
            Array,
        }
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            let mut v = match self.peek() {
                None => return Err(UNEXPECTED_EOF.to_string()),
                Some(b'{') => {
                    self.open()?;
                    match self.peek() {
                        None => return Err(UNEXPECTED_EOF.to_string()),
                        Some(b'}') => {
                            self.close();
                            Value::Object(Vec::new())
                        }
                        _ => {
                            let key = self.member_key()?;
                            stack.push(Frame::Object { members: Vec::new(), key });
                            continue;
                        }
                    }
                }
                Some(b'[') => {
                    self.open()?;
                    match self.peek() {
                        None => return Err(UNEXPECTED_EOF.to_string()),
                        Some(b']') => {
                            self.close();
                            Value::Array
                        }
                        _ => {
                            stack.push(Frame::Array);
                            continue;
                        }
                    }
                }
                Some(b'"') => Value::Str(self.string()?),
                Some(b'-' | b'0'..=b'9') => self.number()?,
                Some(b't') => self.literal("true").map(|_| Value::Bool)?,
                Some(b'f') => self.literal("false").map(|_| Value::Bool)?,
                Some(b'n') => self.literal("null").map(|_| Value::Null)?,
                Some(_) => return Err(self.err("looking for beginning of value")),
            };
            // The value is complete: add it to the containers it ends, up to one which has more to read
            loop {
                let outermost = stack.len() == 1;
                match stack.last_mut() {
                    None => return Ok(v),
                    Some(Frame::Object { members, key }) => {
                        if outermost {
                            members.push((std::mem::take(key), v));
                        }
                        match self.peek() {
                            None => return Err(UNEXPECTED_EOF.to_string()),
                            Some(b',') => {
                                self.pos += 1;
                                *key = self.member_key()?;
                                break;
                            }
                            Some(b'}') => {
                                self.close();
                                let Some(Frame::Object { members, .. }) = stack.pop() else { unreachable!() };
                                v = Value::Object(members);
                            }
                            Some(_) => return Err(self.err("after object key:value pair")),
                        }
                    }
                    Some(Frame::Array) => match self.peek() {
                        None => return Err(UNEXPECTED_EOF.to_string()),
                        Some(b',') => {
                            self.pos += 1;
                            break;
                        }
                        Some(b']') => {
                            self.close();
                            stack.pop();
                            v = Value::Array;
                        }
                        Some(_) => return Err(self.err("after array element")),
                    },
                }
            }
        }
    }

    /// Consumes the `{` or `[` which opens a value one level deeper.
    fn open(&mut self) -> Result<(), String> {
        self.pos += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("exceeded max depth".to_string());
        }
        Ok(())
    }

    /// Consumes the `}` or `]` which closes a value.
    fn close(&mut self) {
        self.pos += 1;
        self.depth -= 1;
    }

    /// The key of a member of an object and the colon after it.
    fn member_key(&mut self) -> Result<String, String> {
        match self.peek() {
            None => return Err(UNEXPECTED_EOF.to_string()),
            Some(b'"') => {}
            Some(_) => return Err(self.err("looking for beginning of object key string")),
        }
        let k = self.string()?;
        match self.peek() {
            None => Err(UNEXPECTED_EOF.to_string()),
            Some(b':') => {
                self.pos += 1;
                Ok(k)
            }
            Some(_) => Err(self.err("after object key")),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        for (i, w) in word.bytes().enumerate().skip(1) {
            self.pos += 1;
            match self.b.get(self.pos) {
                None => return Err(UNEXPECTED_EOF.to_string()),
                Some(&c) if c == w => {}
                Some(_) => {
                    return Err(self.err(&format!("in literal {word} (expecting {})", quote_char(word.as_bytes(), i))));
                }
            }
        }
        self.pos += 1;
        Ok(())
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        let digits = |s: &mut Self| -> Result<(), String> {
            match s.b.get(s.pos) {
                None => return Err(UNEXPECTED_EOF.to_string()),
                Some(c) if c.is_ascii_digit() => {}
                Some(_) => return Err(s.err("in numeric literal")),
            }
            while s.b.get(s.pos).is_some_and(u8::is_ascii_digit) {
                s.pos += 1;
            }
            Ok(())
        };
        if self.b[self.pos] == b'-' {
            self.pos += 1;
        }
        if self.b.get(self.pos) == Some(&b'0') {
            self.pos += 1;
        } else {
            digits(self)?;
        }
        if self.b.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            digits(self)?;
        }
        if matches!(self.b.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.b.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            digits(self)?;
        }
        Ok(Value::Number(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned()))
    }

    /// A string, at its opening quote.
    fn string(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.pos) else { return Err(UNEXPECTED_EOF.to_string()) };
            match c {
                b'"' => {
                    self.pos += 1;
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&e) = self.b.get(self.pos) else { return Err(UNEXPECTED_EOF.to_string()) };
                    let simple = match e {
                        b'"' => Some(b'"'),
                        b'\\' => Some(b'\\'),
                        b'/' => Some(b'/'),
                        b'b' => Some(8),
                        b'f' => Some(12),
                        b'n' => Some(b'\n'),
                        b'r' => Some(b'\r'),
                        b't' => Some(b'\t'),
                        _ => None,
                    };
                    if let Some(ch) = simple {
                        out.push(ch);
                        self.pos += 1;
                        continue;
                    }
                    if e != b'u' {
                        let ch = String::from_utf8_lossy(&self.b[self.pos..(self.pos + 4).min(self.b.len())])
                            .chars()
                            .next()
                            .unwrap_or('\u{fffd}');
                        return Err(format!("invalid escape sequence `\\{ch}` in string"));
                    }
                    let r = self.hex4()?;
                    let ch = if (0xD800..0xDC00).contains(&r) {
                        // a pair of surrogates makes one character
                        let save = self.pos;
                        if self.b.get(self.pos) == Some(&b'\\') && self.b.get(self.pos + 1) == Some(&b'u') {
                            self.pos += 1;
                            match self.hex4() {
                                Ok(lo) if (0xDC00..0xE000).contains(&lo) => {
                                    char::from_u32(0x10000 + ((r - 0xD800) << 10) + (lo - 0xDC00))
                                }
                                _ => {
                                    self.pos = save;
                                    None
                                }
                            }
                        } else {
                            None
                        }
                    } else {
                        char::from_u32(r)
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.unwrap_or('\u{fffd}').encode_utf8(&mut buf).as_bytes());
                }
                0..0x20 => return Err(self.err("in string")),
                _ => {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }
    }

    /// The four hex digits of a `\u` escape, at the `u`.
    fn hex4(&mut self) -> Result<u32, String> {
        let digits = &self.b[self.pos + 1..(self.pos + 5).min(self.b.len())];
        if digits.len() == 4 && digits.iter().all(u8::is_ascii_hexdigit) {
            self.pos += 5;
            return Ok(u32::from_str_radix(std::str::from_utf8(digits).unwrap_or("0"), 16).unwrap_or(0));
        }
        if digits.len() < 4 && digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(UNEXPECTED_EOF.to_string());
        }
        Err(format!("invalid escape sequence `\\u{}` in string", String::from_utf8_lossy(digits)))
    }
}

impl Baseline {
    /// `Marshal`: the content of the baseline file. It is deterministic.
    pub fn marshal(&self) -> String {
        let entries = self
            .entries
            .iter()
            .map(|e| {
                Json::Object(vec![
                    ("file".to_string(), Json::str(&e.file)),
                    ("rule".to_string(), Json::str(&e.rule)),
                    ("fingerprint".to_string(), Json::str(&e.fingerprint)),
                    ("context".to_string(), Json::str(&e.context)),
                    ("occurrence".to_string(), Json::Int(e.occurrence)),
                    ("message".to_string(), Json::str(&e.message)),
                ])
            })
            .collect();
        let out = Json::Object(vec![
            ("version".to_string(), Json::Int(BASELINE_VERSION)),
            ("entries".to_string(), Json::Array(entries)),
        ]);
        gojson::encode(&out, gojson::Options { escape_html: false, indent: Some("  ") })
    }

    /// The baseline of the findings, as `WriteBaseline` builds it: one entry per finding (findings of
    /// unused-baseline-entry are left out), sorted by file with a stable sort. `findings` are the findings with
    /// their identities from [`compute_baseline_info`].
    pub fn from_findings<'a>(findings: impl IntoIterator<Item = (&'a Error, &'a BaselineInfo)>) -> Baseline {
        let mut entries: Vec<BaselineEntry> = findings
            .into_iter()
            .filter(|(e, _)| e.id != UNUSED_BASELINE_ENTRY_ID)
            .map(|(e, info)| baseline_entry_for(e, info))
            .collect();
        entries.sort_by(|a, b| a.file.cmp(&b.file));
        Baseline { version: BASELINE_VERSION, entries }
    }
}

/// `baselineEntryFor`: the entry of a finding.
pub fn baseline_entry_for(e: &Error, info: &BaselineInfo) -> BaselineEntry {
    BaselineEntry {
        file: info.file.clone(),
        rule: e.id.clone(),
        fingerprint: info.fingerprint.clone(),
        context: info.context.clone(),
        occurrence: info.occurrence,
        message: e.message.clone(),
        line: 0,
    }
}

/// The identity of a finding in a baseline (`baselineInfo`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaselineInfo {
    pub file: String,
    pub fingerprint: String,
    pub context: String,
    pub occurrence: i64,
}

static LINE_REF_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"(?i)\b(line|lines|column|col)(:\s*|\s+)\d+").expect("valid regexp"));
/// `keyLineRe`, on bytes which may not be UTF-8. Go's `[^"]` matches a byte which is not UTF-8 (as U+FFFD), and its
/// `\s` is `[\t\n\f\r ]`.
static KEY_LINE_RE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r#"^(?:"(?-u:[^"])*"|'(?-u:[^'])*'|[A-Za-z0-9_.\-/ ]+?)[\t\n\x0C\r ]*:(?:[\t\n\x0C\r ]|$)"#,
    )
    .expect("valid regexp")
});

/// `strings.Fields` joined with single spaces.
fn join_fields(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The character at the start of the bytes and its length, as `utf8.DecodeRune`: a byte which is not UTF-8 is U+FFFD
/// of length 1. The bytes must not be empty.
fn decode_rune(b: &[u8]) -> (char, usize) {
    let n = match b[0] {
        0x00..=0x7f => return (b[0] as char, 1),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return ('\u{fffd}', 1),
    };
    match b.get(..n).and_then(|s| std::str::from_utf8(s).ok()) {
        Some(s) => (s.chars().next().unwrap(), n),
        None => ('\u{fffd}', 1),
    }
}

/// `unicode.IsSpace`.
fn is_go_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{85}' | '\u{a0}')
        || (c as u32 > 0xff && c.is_whitespace())
}

/// [`join_fields`] on bytes which may not be UTF-8: they are kept as they are, as Go does with the bytes of a string.
fn join_fields_bytes(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut field = false;
    let mut i = 0;
    while i < b.len() {
        let (c, w) = decode_rune(&b[i..]);
        if is_go_space(c) {
            field = false;
        } else {
            if !field && !out.is_empty() {
                out.push(b' ');
            }
            field = true;
            out.extend_from_slice(&b[i..i + w]);
        }
        i += w;
    }
    out
}

/// `strings.TrimSpace` on bytes which may not be UTF-8.
fn trim_space(b: &[u8]) -> &[u8] {
    let mut s = 0;
    while s < b.len() {
        let (c, w) = decode_rune(&b[s..]);
        if !is_go_space(c) {
            break;
        }
        s += w;
    }
    let mut e = b.len();
    while e > s {
        // The start of the last character
        let mut j = e - 1;
        while j > s && (b[j] & 0xc0) == 0x80 && e - j < 4 {
            j -= 1;
        }
        let (c, w) = decode_rune(&b[j..e]);
        // A byte which is not part of a whole character is U+FFFD, which is not a space
        if j + w != e || !is_go_space(c) {
            break;
        }
        e = j;
    }
    &b[s..e]
}

/// `normalizeBaselineMessage`: the message without what changes while the finding stays: runs of spaces, the line
/// and column numbers it mentions and the path of the repository.
pub fn normalize_baseline_message(msg: &str, root: &str) -> String {
    let mut msg = msg.to_string();
    // Some messages contain absolute paths, in the form of the OS or with '/' (on Windows both are replaced)
    for r in [root.to_string(), gopath::to_slash(root)] {
        if r.len() > 1 {
            msg = msg.replace(&r, "<root>");
        }
    }
    let msg = LINE_REF_RE.regex().replace_all(&msg, "${1} N");
    join_fields(&msg)
}

/// `hashParts`: the first 16 hex digits of the SHA-256 of the parts, each followed by a NUL byte. The parts are bytes,
/// which need not be UTF-8: v2 hashes the bytes of the source as they are.
pub fn hash_parts(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
        h.update(&[0]);
    }
    let mut hex = String::with_capacity(64);
    for b in h.finish() {
        hex.push_str(&format!("{b:02x}"));
    }
    hex.truncate(16);
    hex
}

fn line_indent(l: &[u8]) -> usize {
    l.iter().take_while(|&&b| b == b' ').count()
}

/// `yamlKeyOfLine`: the key of a `key:` line of a block mapping.
fn yaml_key_of_line(trimmed: &[u8]) -> Option<Vec<u8>> {
    if trimmed.is_empty() || trimmed.starts_with(b"#") || trimmed.starts_with(b"- ") || trimmed == b"-" {
        return None;
    }
    let m = KEY_LINE_RE.find(trimmed)?.as_bytes();
    let m = trim_space(m);
    let m = trim_space(m.strip_suffix(b":").unwrap_or(m));
    let s = m.iter().position(|b| !matches!(b, b'"' | b'\'')).unwrap_or(m.len());
    let e = m.iter().rposition(|b| !matches!(b, b'"' | b'\'')).map_or(s, |i| i + 1);
    Some(m[s..e].to_vec())
}

/// The lines of a source as v2 splits them (`sourceLines`): at `\n`, without a `\r` at the end. An empty source has
/// no line. The bytes need not be UTF-8.
pub fn source_lines(src: &[u8]) -> Vec<&[u8]> {
    if src.is_empty() {
        return Vec::new();
    }
    src.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect()
}

/// `baselineScope`: the job (or other top-level section) which contains the 1-based line: the top-level key and the
/// key just below it, as `jobs/build`. Empty when the structure is not found.
pub fn baseline_scope(lines: &[&[u8]], line: usize) -> Vec<u8> {
    if line < 1 || line > lines.len() {
        return Vec::new();
    }
    let idx = line - 1;
    let mut top = None;
    for i in (0..=idx).rev() {
        let l = lines[i];
        let s = trim_space(l);
        if s == b"---" || s == b"..." {
            break;
        }
        if line_indent(l) != 0 {
            continue;
        }
        if yaml_key_of_line(l).is_some() {
            top = Some(i);
            break;
        }
    }
    let Some(top) = top else { return Vec::new() };
    let top_key = yaml_key_of_line(lines[top]).unwrap_or_default();
    let mut child_indent = None;
    let mut child = Vec::new();
    for l in &lines[top + 1..=idx] {
        let t = trim_space(l);
        if t.is_empty() || t.starts_with(b"#") {
            continue;
        }
        let ind = line_indent(l);
        if ind == 0 {
            break;
        }
        let ci = *child_indent.get_or_insert(ind);
        if ind == ci
            && let Some(k) = yaml_key_of_line(t)
        {
            child = k;
        }
    }
    scope_of(&top_key, &child)
}

/// `topKey/child`, or `topKey` without a child.
fn scope_of(top_key: &[u8], child: &[u8]) -> Vec<u8> {
    let mut s = top_key.to_vec();
    if !child.is_empty() {
        s.push(b'/');
        s.extend_from_slice(child);
    }
    s
}

/// `baselineScopes`: [`baseline_scope`] of every line in one pass. The scope of the line `i+1` is at the index `i`.
pub fn baseline_scopes(lines: &[&[u8]]) -> Vec<Vec<u8>> {
    let mut scopes = vec![Vec::new(); lines.len()];
    let (mut top_key, mut child) = (Vec::new(), Vec::new());
    let (mut in_top, mut broken) = (false, false);
    let mut child_indent: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let s = trim_space(l);
        if s == b"---" || s == b"..." {
            in_top = false;
            continue;
        }
        if line_indent(l) == 0
            && let Some(k) = yaml_key_of_line(l)
        {
            top_key = k;
            child.clear();
            in_top = true;
            broken = false;
            child_indent = None;
            scopes[i] = top_key.clone();
            continue;
        }
        if !in_top {
            continue;
        }
        if !s.is_empty() && !s.starts_with(b"#") && !broken {
            let ind = line_indent(l);
            if ind == 0 {
                broken = true;
            } else {
                let ci = *child_indent.get_or_insert(ind);
                if ind == ci
                    && let Some(k) = yaml_key_of_line(s)
                {
                    child = k;
                }
            }
        }
        scopes[i] = scope_of(&top_key, &child);
    }
    scopes
}

/// `computeBaselineInfo`: the identity of each finding of a file, in the order of `errs`, which must be sorted by
/// position. `file_key` is the path relative to the root of the repository with forward slashes ([`baseline_file_key`]).
/// `src` is the content of the file as it was read: as in v2, the bytes of its lines are hashed as they are, also
/// when they are not UTF-8 (a UTF-16 file), so that both versions write and match the same fingerprints.
pub fn compute_baseline_info(file_key: &str, root: &str, src: &[u8], errs: &[Error]) -> Vec<BaselineInfo> {
    let lines = source_lines(src);
    let scopes = baseline_scopes(&lines);
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    errs.iter()
        .map(|e| {
            let text =
                if e.line >= 1 && e.line <= lines.len() { join_fields_bytes(lines[e.line - 1]) } else { Vec::new() };
            let scope: &[u8] = if e.line >= 1 && e.line <= scopes.len() { &scopes[e.line - 1] } else { b"" };
            let context = hash_parts(&[e.id.as_bytes(), scope, &text]);
            let msg = normalize_baseline_message(&e.message, root);
            let fingerprint = hash_parts(&[e.id.as_bytes(), scope, &text, msg.as_bytes()]);
            let count = counts.entry(format!("{}\0{fingerprint}", e.id)).or_insert(0);
            let occurrence = *count;
            *count += 1;
            BaselineInfo { file: file_key.to_string(), fingerprint, context, occurrence }
        })
        .collect()
}

/// `baselineFileKey`: the key of a file in the baseline, its path relative to `root` with forward slashes. A file
/// outside the root keeps its path as given.
pub fn baseline_file_key(root: &str, cwd: &str, path: &str) -> String {
    let abs = if gopath::is_abs(path) { path.to_string() } else { gopath::join(&[cwd, path]) };
    if !root.is_empty()
        && let Some(rel) = gopath::rel(root, &abs)
        && !rel.starts_with("..")
    {
        return gopath::to_slash(&rel);
    }
    gopath::to_slash(path)
}

/// `contextFallbackExcluded`: the rules whose message tells what the finding is about while the context is only the
/// line of a call. A leftover entry must not accept another finding of them as a reworded one.
pub const CONTEXT_FALLBACK_EXCLUDED: &[&str] = &[
    "invalid-local-action",
    "invalid-local-workflow",
    "known-vulnerable-actions",
    "missing-action-input",
    "missing-workflow-input",
    "missing-workflow-secret",
    "workflow-call-permissions",
    "required-actions",
];

/// A baseline loaded for one repository while linting (`baselineState`). The linter shares it between the files of
/// the repository; it is not synchronized here.
#[derive(Debug, Clone)]
pub struct BaselineState {
    /// The file the baseline was read from.
    pub path: String,
    /// The root directory the entries are relative to.
    pub root: String,
    pub baseline: Baseline,
    /// The content of the file.
    pub raw: Vec<u8>,
    /// The indexes of the entries by file key, in the order of the file.
    by_file: BTreeMap<String, Vec<usize>>,
    linted: BTreeSet<String>,
    seen: BTreeSet<usize>,
}

impl BaselineState {
    /// `newBaselineState`.
    pub fn new(path: &str, root: &str, baseline: Baseline, raw: Vec<u8>) -> BaselineState {
        let mut by_file: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, e) in baseline.entries.iter().enumerate() {
            by_file.entry(e.file.clone()).or_default().push(i);
        }
        BaselineState {
            path: path.to_string(),
            root: root.to_string(),
            baseline,
            raw,
            by_file,
            linted: BTreeSet::new(),
            seen: BTreeSet::new(),
        }
    }

    /// `match`: marks the findings of one file which the baseline accepts as baselined, and remembers the entries
    /// which matched. A finding matches an entry of the same rule with the same fingerprint and occurrence; the
    /// findings left over then match leftover entries of the same rule and context. Every entry accepts one finding.
    /// `infos` are the identities of `errs` from [`compute_baseline_info`], in the same order.
    pub fn match_file(&mut self, file_key: &str, errs: &mut [Error], infos: &[BaselineInfo]) {
        let Some(idxs) = self.by_file.get(file_key) else { return };
        // The file may be linted again in the same run (the passes of --fix): what the last lint saw counts
        for i in idxs {
            self.seen.remove(i);
        }
        let entries = &self.baseline.entries;
        let mut used: BTreeSet<usize> = BTreeSet::new();
        let mut exact: BTreeMap<(&str, &str, i64), usize> = BTreeMap::new();
        for &i in idxs {
            let e = &entries[i];
            exact.insert((&e.rule, &e.fingerprint, e.occurrence), i);
        }
        let mut rest = Vec::new();
        for (k, e) in errs.iter_mut().enumerate() {
            let Some(info) = infos.get(k) else { continue };
            if e.id == UNUSED_BASELINE_ENTRY_ID {
                continue;
            }
            if let Some(&be) = exact.get(&(e.id.as_str(), info.fingerprint.as_str(), info.occurrence))
                && !used.contains(&be)
            {
                used.insert(be);
                e.baselined = true;
                continue;
            }
            rest.push(k);
        }
        for k in rest {
            let e = &mut errs[k];
            if CONTEXT_FALLBACK_EXCLUDED.contains(&e.id.as_str()) {
                continue;
            }
            for &i in idxs {
                let be = &entries[i];
                if !used.contains(&i) && be.rule == e.id && !be.context.is_empty() && be.context == infos[k].context {
                    used.insert(i);
                    e.baselined = true;
                    break;
                }
            }
        }
        self.seen.extend(used);
    }

    /// `markLinted`: the file was linted in this run.
    pub fn mark_linted(&mut self, file_key: &str) {
        self.linted.insert(file_key.to_string());
    }

    /// `isLinted`.
    pub fn is_linted(&self, file_key: &str) -> bool {
        self.linted.contains(file_key)
    }

    /// `wasSeen`: the entry at the index matched a finding in this run.
    pub fn was_seen(&self, index: usize) -> bool {
        self.seen.contains(&index)
    }

    /// `unusedBaselineEntries`: the entries which matched nothing in this run: the file was linted and the finding is
    /// gone, or the file does not exist any more. `rule_ran_as_is` tells whether the findings of a rule can be
    /// compared in this run (the rule is on, its online checks or its external command are available).
    pub fn unused_entries(&self, rule_ran_as_is: impl Fn(&str) -> bool) -> Vec<&BaselineEntry> {
        self.baseline
            .entries
            .iter()
            .enumerate()
            .filter(|(i, e)| {
                if self.was_seen(*i) || !rule_ran_as_is(&e.rule) {
                    return false;
                }
                if !self.is_linted(&e.file) && std::path::Path::new(&gopath::join(&[&self.root, &e.file])).exists() {
                    return false; // the file exists but was not linted in this run
                }
                true
            })
            .map(|(_, e)| e)
            .collect()
    }
}

/// The finding of unused-baseline-entry about an entry, at its line in the baseline file shown as `path`.
pub fn unused_baseline_entry_error(e: &BaselineEntry, path: &str) -> Error {
    Error {
        message: format!(
            "baseline entry for rule {} in {} matches no finding any more: it was fixed, changed or moved. run jactionlint --baseline-write to remove it",
            go_quote(&e.rule),
            go_quote(&e.file)
        ),
        line: e.line,
        column: 1,
        kind: UNUSED_BASELINE_ENTRY_ID.to_string(),
        id: UNUSED_BASELINE_ENTRY_ID.to_string(),
        filepath: path.to_string(),
        ..Default::default()
    }
}

/// `splitBaselined`: the findings the baseline does not accept, and the ones it does, both in order.
pub fn split_baselined(errs: Vec<Error>) -> (Vec<Error>, Vec<Error>) {
    errs.into_iter().partition(|e| !e.baselined)
}

fn baseline_switch(cfg: &Config) -> String {
    cfg.baseline.trim().to_lowercase()
}

/// `baselineNamesAFile`: the configuration gives the path of a baseline file, not a switch.
pub fn baseline_names_a_file(cfg: Option<&Config>) -> bool {
    cfg.is_some_and(|c| !matches!(baseline_switch(c).as_str(), "" | "false" | "off" | "no" | "auto" | "true" | "yes"))
}

/// `baselineConfigured`: the configuration applies the baseline file at `path` to every run.
pub fn baseline_configured(cfg: Option<&Config>, root: &str, path: &str) -> bool {
    let Some(cfg) = cfg else { return false };
    let applied = match baseline_switch(cfg).as_str() {
        "" | "false" | "off" | "no" => return false,
        "auto" | "true" | "yes" => gopath::join(&[root, DEFAULT_BASELINE_FILE]),
        _ if gopath::is_abs(&cfg.baseline) => cfg.baseline.clone(),
        _ => gopath::join(&[root, &cfg.baseline]),
    };
    gopath::clean(&applied) == gopath::clean(path)
}

/// The baseline flags of a run, for [`resolve_baseline_setting`].
#[derive(Debug, Clone, Default)]
pub struct BaselineFlags {
    /// `--baseline`: apply the baseline even when the config does not ask for it.
    pub on: bool,
    /// The file of `--baseline=FILE`, resolved against the working directory, or empty for the default file.
    pub file: String,
    /// `--no-baseline`.
    pub off: bool,
    /// `--baseline-check`.
    pub check: bool,
    /// The baseline is being written: nothing is applied.
    pub writing: bool,
}

/// `resolveBaselineSetting`: the path of the baseline to apply to the files of the repository at `root`, and whether
/// it must exist. `None` means no baseline.
pub fn resolve_baseline_setting(flags: &BaselineFlags, root: &str, cfg: Option<&Config>) -> Option<(String, bool)> {
    if flags.off || flags.writing {
        return None;
    }
    if flags.on || (flags.check && !baseline_names_a_file(cfg)) {
        if !flags.file.is_empty() {
            return Some((flags.file.clone(), true));
        }
        return Some((gopath::join(&[root, DEFAULT_BASELINE_FILE]), true));
    }
    let cfg = cfg?;
    match baseline_switch(cfg).as_str() {
        "" | "false" | "off" | "no" => None,
        "auto" | "true" | "yes" => Some((gopath::join(&[root, DEFAULT_BASELINE_FILE]), false)),
        _ if gopath::is_abs(&cfg.baseline) => Some((cfg.baseline.clone(), true)),
        _ => Some((gopath::join(&[root, &cfg.baseline]), true)),
    }
}

/// `baselineFor` without the cache of the linter: reads the baseline at the resolved path. `Ok(None)` when an
/// optional ("auto") file does not exist.
pub fn load_baseline(path: &str, required: bool, root: &str) -> Result<Option<BaselineState>, String> {
    let raw = match gopath::read_file(path) {
        Ok(raw) => raw,
        Err((e, _)) if e.kind() == std::io::ErrorKind::NotFound && !required => return Ok(None),
        Err((e, _)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "baseline file {} does not exist. create it with jactionlint --baseline-write",
                go_quote(path)
            ));
        }
        Err((_, msg)) => return Err(format!("could not read baseline file {}: {msg}", go_quote(path))),
    };
    let bl = parse_baseline(&raw).map_err(|e| format!("could not parse baseline file {}: {e}", go_quote(path)))?;
    Ok(Some(BaselineState::new(path, root, bl, raw)))
}

/// The SHA-256 digest of the data. The cache of the online checks names its files with it.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

/// SHA-256 (FIPS 180-4), for the fingerprints. It is small enough not to need a dependency.
struct Sha256 {
    h: [u32; 8],
    buf: Vec<u8>,
    len: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

impl Sha256 {
    fn new() -> Sha256 {
        Sha256 {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: Vec::with_capacity(64),
            len: 0,
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.len += data.len() as u64;
        for &b in data {
            self.buf.push(b);
            if self.buf.len() == 64 {
                let block: [u8; 64] = self.buf[..].try_into().expect("64 bytes");
                self.block(&block);
                self.buf.clear();
            }
        }
    }

    fn block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *x = x.wrapping_add(y);
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.len.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.buf.len() + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        let len = self.len;
        self.update(&pad);
        self.len = len;
        let mut out = [0u8; 32];
        for (i, v) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        h.finish().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(sha_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(sha_hex(&vec![b'a'; 1_000_000]), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // 55, 56 and 64 bytes cross the padding boundaries
        assert_eq!(sha_hex(&[b'a'; 55]), "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318");
        assert_eq!(sha_hex(&[b'a'; 56]), "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a");
        assert_eq!(sha_hex(&[b'a'; 64]), "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb");
    }

    /// `ParseBaseline` of v2 (Go 1.27) on broken files.
    #[test]
    fn parse_errors_like_v2() {
        let f = r#"{"file":"a","rule":"r","fingerprint":"f"}"#;
        let cases: Vec<(String, &str)> = vec![
            ("".into(), "a baseline must be a JSON object"),
            ("[]".into(), "a baseline must be a JSON object"),
            ("\u{feff}{}".into(), "a baseline must be a JSON object"),
            ("{".into(), "unexpected end of JSON input"),
            ("{\"".into(), "unexpected EOF"),
            ("{\"version\"".into(), "invalid \"version\": unexpected EOF"),
            ("{\"version\":1".into(), "unexpected end of JSON input"),
            (r#"{"version":1 "x":2}"#.into(), "invalid character '\"' after object key:value pair"),
            (
                "{}".into(),
                "unsupported baseline version 0. this jactionlint reads version 1. regenerate the file with --baseline-write",
            ),
            (r#"{"version":01}"#.into(), "invalid character '1' after object key:value pair"),
            (
                r#"{"version":1e0}"#.into(),
                "invalid \"version\": json: cannot unmarshal number 1e0 into Go value of type int",
            ),
            (
                r#"{"version":true}"#.into(),
                "invalid \"version\": json: cannot unmarshal bool into Go value of type int",
            ),
            (
                r#"{"version":"1"}"#.into(),
                "invalid \"version\": json: cannot unmarshal string into Go value of type int",
            ),
            (r#"{"version":1,"entries":null}"#.into(), "\"entries\" must be an array"),
            (r#"{"version":1,"entries":[}"#.into(), "invalid character '}' looking for beginning of value"),
            (r#"{"version":1,"entries":[{}]}"#.into(), "entry 1 needs \"file\", \"rule\" and \"fingerprint\""),
            (
                r#"{"version":1,"entries":[[]]}"#.into(),
                "invalid entry 1: json: cannot unmarshal array into Go value of type jactionlint.BaselineEntry",
            ),
            (format!(r#"{{"version":1,"entries":[{f},]}}"#), "invalid character ',' looking for beginning of value"),
            (format!(r#"{{"version":1,"entries":[{f} {f}]}}"#), "invalid character '{' after array element"),
            (format!(r#"{{"version":1,"entries":[{f}}}"#), "invalid character '}' after array element"),
            (format!(r#"{{"version":1,"entries":[{f},"#), "unexpected end of JSON input"),
            (r#"{"version":1,"entries":[{"file":"a"]}"#.into(), "invalid character ']' after object key:value pair"),
            (
                r#"{"version":1,"entries":[{"file":"a",}]}"#.into(),
                "invalid character '}' looking for beginning of object key string",
            ),
            (
                r#"{"version":1,"entries":[{"occurrence":1.5,"file":1}]}"#.into(),
                "invalid entry 1: json: cannot unmarshal number 1.5 into Go struct field BaselineEntry.occurrence of type int",
            ),
            (
                r#"{"version":1,"entries":[{"file":"a","rule":true}]}"#.into(),
                "invalid entry 1: json: cannot unmarshal bool into Go struct field BaselineEntry.rule of type string",
            ),
            ("{1:2}".into(), "object member name must be a string"),
            (r#"{"version":1,}"#.into(), "invalid character ',' looking for beginning of value"),
            (r#"{"a" , 1}"#.into(), "invalid character ',' after object key"),
            (r#"{"version":nul}"#.into(), "invalid \"version\": invalid character '}' in literal null (expecting 'l')"),
            (r#"{"x":tRue}"#.into(), "invalid character 'R' in literal true (expecting 'r')"),
            (r#"{"version":1.}"#.into(), "invalid \"version\": invalid character '}' in numeric literal"),
            (r#"{"version":+1}"#.into(), "invalid \"version\": invalid character '+' looking for beginning of value"),
            (r#"{"a":"\q"}"#.into(), "invalid escape sequence `\\q` in string"),
            (r#"{"x":"\u12x"}"#.into(), "invalid escape sequence `\\u12x\"` in string"),
            ("{\"a\":\"\u{1}\"}".into(), "invalid character '\\x01' in string"),
            (r#"{"a":"x"#.into(), "unexpected EOF"),
            (r#"{"x":[1 2]}"#.into(), "invalid character '2' after array element"),
            (r#"{"x":{"a" 1}}"#.into(), "invalid character '1' after object key"),
            (r#"{"x":{,}}"#.into(), "invalid character ',' looking for beginning of object key string"),
            (r#"{"entries" ["#.into(), "\"entries\" must be an array"),
        ];
        for (src, want) in cases {
            assert_eq!(parse_baseline(src.as_bytes()).unwrap_err(), want, "{src}");
        }
    }

    #[test]
    fn depth_like_v2() {
        // What v2 reports, with the object of the file and the array of "entries" counted as encoding/json does
        let arrays = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let objects = |n: usize| format!("{}1{}", "{\"a\":".repeat(n), "}".repeat(n));
        let unsupported = "unsupported baseline version 0. this jactionlint reads version 1. regenerate the file with --baseline-write";
        for (src, want) in [
            (format!(r#"{{"x":{}}}"#, arrays(9999)), unsupported),
            (format!(r#"{{"x":{}}}"#, objects(9999)), unsupported),
            (format!(r#"{{"x":{}"#, "[".repeat(9999)), "unexpected EOF"),
            (format!(r#"{{"x":{}x"#, "[".repeat(9999)), "invalid character 'x' looking for beginning of value"),
            (format!(r#"{{"x":{}}}"#, arrays(10000)), "exceeded max depth"),
            (format!(r#"{{"x":{}}}"#, objects(10000)), "exceeded max depth"),
            (format!(r#"{{"x":{}x"#, "[".repeat(10000)), "exceeded max depth"),
            (format!(r#"{{"x":{}"#, "[".repeat(1_000_000)), "exceeded max depth"),
            (
                format!(r#"{{"version":{}}}"#, arrays(9999)),
                "invalid \"version\": json: cannot unmarshal array into Go value of type int",
            ),
            (format!(r#"{{"version":{}}}"#, arrays(10000)), "invalid \"version\": exceeded max depth"),
            (
                format!(r#"{{"version":1,"entries":[{}]}}"#, arrays(9998)),
                "invalid entry 1: json: cannot unmarshal array into Go value of type jactionlint.BaselineEntry",
            ),
            (format!(r#"{{"version":1,"entries":[{}]}}"#, arrays(9999)), "exceeded max depth"),
            (
                format!(r#"{{"version":1,"entries":[{{"file":{}}}]}}"#, objects(9997)),
                "invalid entry 1: json: cannot unmarshal object into Go struct field BaselineEntry.file of type string",
            ),
            (format!(r#"{{"version":1,"entries":[{{"file":{}}}]}}"#, objects(9998)), "exceeded max depth"),
        ] {
            assert_eq!(parse_baseline(src.as_bytes()).unwrap_err(), want, "{}", &src[..40]);
        }
        let deep_ok = format!(r#"{{"x":{},"version":1,"entries":[]}}"#, objects(9999));
        assert!(parse_baseline(deep_ok.as_bytes()).is_ok());
    }

    #[test]
    fn parse_and_marshal() {
        let src = "{\n\"version\":1,\n\"entries\":[\n{\"file\":\"a\",\"rule\":\"r\",\"fingerprint\":\"f\",\"FILE\":\"b\",\"occurrence\":null},\n\n  {\"file\":\"a\\u00e9\",\"rule\":\"r\",\"fingerprint\":\"f\",\"message\":\"<&>\\u2028\",\"x\":[1,{}]}\n]} trailing";
        let bl = parse_baseline(src.as_bytes()).unwrap();
        assert_eq!(bl.entries.len(), 2);
        assert_eq!(bl.entries[0].file, "b");
        assert_eq!((bl.entries[0].line, bl.entries[1].line), (4, 6));
        assert_eq!(
            bl.marshal(),
            "{\n  \"version\": 1,\n  \"entries\": [\n    {\n      \"file\": \"b\",\n      \"rule\": \"r\",\n      \"fingerprint\": \"f\",\n      \"context\": \"\",\n      \"occurrence\": 0,\n      \"message\": \"\"\n    },\n    {\n      \"file\": \"aé\",\n      \"rule\": \"r\",\n      \"fingerprint\": \"f\",\n      \"context\": \"\",\n      \"occurrence\": 0,\n      \"message\": \"<&>\\u2028\"\n    }\n  ]\n}\n"
        );
        assert_eq!(Baseline::default().marshal(), "{\n  \"version\": 1,\n  \"entries\": []\n}\n");
        // bytes which are not UTF-8 and lone surrogates become U+FFFD, as in Go
        let bl = parse_baseline(b"{\"version\":1,\"entries\":[{\"file\":\"a\xffb\",\"rule\":\"\\ud800\",\"fingerprint\":\"\\ud83d\\ude00\"}]}")
            .unwrap();
        assert_eq!(bl.entries[0].file, "a\u{fffd}b");
        assert_eq!(bl.entries[0].rule, "\u{fffd}");
        assert_eq!(bl.entries[0].fingerprint, "\u{1f600}");
    }

    /// TestBaselineScopesMatchBaselineScope.
    #[test]
    fn scopes_match_scope() {
        let src = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n\n  # comment\n  test:\n    runs-on: x\n---\nname: x\nfoo\n  bar:\n\"quoted key\": 1\n'k': {a: 1}\nenv:\n  A: 1\n";
        let lines = source_lines(src.as_bytes());
        let scopes = baseline_scopes(&lines);
        for i in 1..=lines.len() {
            assert_eq!(scopes[i - 1], baseline_scope(&lines, i), "line {i}: {:?}", lines[i - 1]);
        }
        assert_eq!(scopes[5], b"jobs/build");
        assert_eq!(scopes[9], b"jobs/test");
        assert_eq!(scopes[17], b"env/A");
    }

    #[test]
    fn normalize_messages() {
        assert_eq!(
            normalize_baseline_message("at line 12,  column: 3 in /repo/x  and LINES 4", "/repo"),
            "at line N, column N in <root>/x and LINES N"
        );
        assert_eq!(normalize_baseline_message("a\tb", "/"), "a b");
        // The '/' form of the root is replaced too, which differs from the root on Windows only (filepath.ToSlash)
        let want = if cfg!(windows) { r"<root>/a and <root>\b" } else { r"C:/repo/a and <root>\b" };
        assert_eq!(normalize_baseline_message(r"C:/repo/a and C:\repo\b", r"C:\repo"), want);
    }

    fn finding(id: &str, line: usize, msg: &str) -> Error {
        Error { id: id.to_string(), line, column: 1, message: msg.to_string(), ..Default::default() }
    }

    #[test]
    fn occurrences_and_matching() {
        let src =
            "on: push\njobs:\n  a:\n    steps:\n      - run: x\n      - run: x\n  b:\n    steps:\n      - run: x\n";
        let errs = vec![
            finding("require-shell", 5, "shell is not set"),
            finding("require-shell", 6, "shell is not set"),
            finding("require-shell", 9, "shell is not set"),
        ];
        let infos = compute_baseline_info(".github/workflows/w.yaml", "/r", src.as_bytes(), &errs);
        assert_eq!(infos[0].fingerprint, infos[1].fingerprint);
        assert_eq!((infos[0].occurrence, infos[1].occurrence, infos[2].occurrence), (0, 1, 0));
        assert_ne!(infos[0].fingerprint, infos[2].fingerprint, "the scope separates the jobs");

        let bl = Baseline::from_findings(errs.iter().zip(infos.iter()));
        let text = bl.marshal();
        let parsed = parse_baseline(text.as_bytes()).unwrap();
        let mut st = BaselineState::new("b.json", "/r", parsed, text.into_bytes());

        // the line moved: still matched; a reworded message matches through the context
        let src2 = format!("# new line\n{src}");
        let mut errs2 = vec![
            finding("require-shell", 6, "shell is not set"),
            finding("require-shell", 7, "shell is not set"),
            finding("require-shell", 10, "the shell is not set"),
            finding("require-shell", 10, "another"),
        ];
        let infos2 = compute_baseline_info(".github/workflows/w.yaml", "/r", src2.as_bytes(), &errs2);
        st.match_file(".github/workflows/w.yaml", &mut errs2, &infos2);
        st.mark_linted(".github/workflows/w.yaml");
        assert_eq!(errs2.iter().map(|e| e.baselined).collect::<Vec<_>>(), vec![true, true, true, false]);
        assert!(st.unused_entries(|_| true).is_empty());
        let (visible, baselined) = split_baselined(errs2);
        assert_eq!((visible.len(), baselined.len()), (1, 3));

        // a lint which sees fewer findings: the entries it no longer matched are unused
        let mut errs3 = vec![finding("require-shell", 6, "shell is not set")];
        let infos3 = compute_baseline_info(".github/workflows/w.yaml", "/r", src2.as_bytes(), &errs3);
        st.match_file(".github/workflows/w.yaml", &mut errs3, &infos3);
        let unused = st.unused_entries(|_| true);
        assert_eq!(unused.len(), 2);
        let e = unused_baseline_entry_error(unused[0], "b.json");
        assert_eq!((e.line, unused[1].line), (12, 20));
        assert_eq!(
            e.message,
            "baseline entry for rule \"require-shell\" in \".github/workflows/w.yaml\" matches no finding any more: it was fixed, changed or moved. run jactionlint --baseline-write to remove it"
        );
        assert!(st.unused_entries(|r| r != "require-shell").is_empty());
    }

    /// TestBaselineContextFallbackSkipsInvalidLocalAction.
    #[test]
    fn context_fallback_skips_excluded_rules() {
        let src = "jobs:\n  a:\n    steps:\n      - uses: ./x\n";
        let errs = vec![finding("invalid-local-action", 4, "problem one")];
        let infos = compute_baseline_info("w.yaml", "", src.as_bytes(), &errs);
        let bl = Baseline::from_findings(errs.iter().zip(infos.iter()));
        let mut st = BaselineState::new("b.json", "", bl, Vec::new());
        let mut errs2 = vec![finding("invalid-local-action", 4, "problem two")];
        let infos2 = compute_baseline_info("w.yaml", "", src.as_bytes(), &errs2);
        st.match_file("w.yaml", &mut errs2, &infos2);
        assert!(!errs2[0].baselined);
    }

    /// The bytes of a line which are not UTF-8 are hashed as they are, as in v2: the expected values are what v2's
    /// computeBaselineInfo returns for these sources.
    #[test]
    fn hashes_bytes_which_are_not_utf8() {
        let src = b"on: push\njobs:\n  \"b\xffuild\":\n    steps:\n      - run: \"caf\xe9\"  \xff\xfe x\n";
        let lines = source_lines(src);
        assert_eq!(baseline_scopes(&lines)[4], b"jobs/b\xffuild");
        let errs = vec![finding("require-shell", 5, "shell is not set")];
        let infos = compute_baseline_info("w.yaml", "/r", src, &errs);
        assert_eq!(
            (infos[0].fingerprint.as_str(), infos[0].context.as_str()),
            ("6e92fcc03b6dd6d3", "f3ccfc9dc1b1732e")
        );
        // A UTF-16 file with a byte order mark
        let src = b"\xff\xfeo\x00n\x00:\x00 \x00p\x00\n\x00";
        let infos = compute_baseline_info("w.yaml", "", src, &[finding("r", 1, "m")]);
        assert_eq!(
            (infos[0].fingerprint.as_str(), infos[0].context.as_str()),
            ("184f6c697cc45782", "eabfe9e745c01542")
        );
    }

    #[test]
    fn file_keys_and_settings() {
        assert_eq!(baseline_file_key("/r", "/r", ".github/workflows/a.yml"), ".github/workflows/a.yml");
        assert_eq!(baseline_file_key("/r", "/r/sub", "../x.yml"), "x.yml");
        assert_eq!(baseline_file_key("/r", "/other", "a.yml"), "a.yml");
        let cfg = |b: &str| {
            let mut c = Config::default();
            c.baseline = b.to_string();
            c
        };
        // The resolved paths are joined with the separator of the platform (filepath.Join)
        let native = |p: &str| p.replace('/', &gopath::SEPARATOR.to_string());
        let flags = BaselineFlags::default();
        assert_eq!(
            resolve_baseline_setting(&flags, "/r", Some(&cfg("auto"))),
            Some((native("/r/.github/jactionlint-baseline.json"), false))
        );
        assert_eq!(resolve_baseline_setting(&flags, "/r", Some(&cfg("Off"))), None);
        assert_eq!(resolve_baseline_setting(&flags, "/r", Some(&cfg("b.json"))), Some((native("/r/b.json"), true)));
        assert_eq!(resolve_baseline_setting(&flags, "/r", None), None);
        let check = BaselineFlags { check: true, ..Default::default() };
        assert_eq!(resolve_baseline_setting(&check, "/r", Some(&cfg("b.json"))), Some((native("/r/b.json"), true)));
        assert_eq!(
            resolve_baseline_setting(&check, "/r", None),
            Some((native("/r/.github/jactionlint-baseline.json"), true))
        );
        assert!(baseline_names_a_file(Some(&cfg("x.json"))));
        assert!(!baseline_names_a_file(Some(&cfg(" YES "))));
        assert!(baseline_configured(Some(&cfg("true")), "/r", "/r/.github/./jactionlint-baseline.json"));
        assert!(!baseline_configured(Some(&cfg("x.json")), "/r", "/r/.github/jactionlint-baseline.json"));
    }
}
