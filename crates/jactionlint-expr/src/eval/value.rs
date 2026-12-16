//! The values of expressions and the coercion rules of GitHub Actions (value.go and ref.go of
//! internal/runner/eval).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::{go_parse_float, shortest_digits};

/// A value of an expression: null, a boolean, a number, a string, an array or an object.
///
/// Arrays and objects are shared: a clone is the same instance, and `==` is true for two arrays or objects only when
/// they are the same instance, as on GitHub. Build them with [`Value::array`] and [`Value::object`] (or `From`), which
/// also give empty arrays the identity they have in v2 (see [`Value::array`]).
#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Arc<Vec<Value>>),
    /// The keys are in byte order, which is the order of `toJSON()` and of `object.*`.
    Object(Arc<BTreeMap<String, Value>>),
}

/// Drops nested values one level at a time. The drop that the compiler writes nests one call per level, and a value
/// as deep as `fromJSON` allows (10,000 levels, which v2 handles on its growable stacks) would exhaust the stack of a
/// thread. Only the containers that this value alone holds are emptied; shared ones lose a reference as usual.
impl Drop for Value {
    fn drop(&mut self) {
        fn take_children(v: &mut Value, out: &mut Vec<Value>) {
            match v {
                Value::Array(a) => {
                    if let Some(items) = Arc::get_mut(a) {
                        out.append(items);
                    }
                }
                Value::Object(o) => {
                    if let Some(props) = Arc::get_mut(o) {
                        out.extend(std::mem::take(props).into_values());
                    }
                }
                _ => {}
            }
        }
        let mut pending = Vec::new();
        take_children(self, &mut pending);
        while let Some(mut v) = pending.pop() {
            take_children(&mut v, &mut pending);
        }
    }
}

/// Every empty array that is made with [`Value::array`]. In v2 an empty Go slice that is not nil points to the zero-size
/// allocation of the Go runtime, which is the same for all of them, so two empty arrays are the same instance there.
static EMPTY: LazyLock<Arc<Vec<Value>>> = LazyLock::new(|| Arc::new(Vec::new()));

/// The nil slice of Go, which `.*` of an empty array makes in v2: an empty array which is the same instance as the
/// other nil ones, and not as the empty arrays of [`EMPTY`].
pub(super) static NIL: LazyLock<Arc<Vec<Value>>> = LazyLock::new(|| Arc::new(Vec::new()));

/// The value of an expression whose outermost operation is an object filter (`a.*`, `a.*.b`, `a.*[0]`) which `toJSON`
/// cannot encode. `EvalNode` of v2 returns the filtered values as they are, in their own Go type, which `ToJSON` does
/// not sanitize: their JSON (and so `${{ }}`) is `null` when the slice is nil (`.*` of an empty array) or when a
/// number in it is NaN or infinite. Inside an expression the filtered values become a plain array first.
pub(super) static TOP_NIL: LazyLock<Arc<Vec<Value>>> = LazyLock::new(|| Arc::new(Vec::new()));

impl Value {
    /// An array. Every empty array is the same instance, as in v2.
    pub fn array(items: Vec<Value>) -> Value {
        if items.is_empty() { Value::Array(EMPTY.clone()) } else { Value::Array(Arc::new(items)) }
    }

    /// An object. Each object is a new instance.
    pub fn object(props: BTreeMap<String, Value>) -> Value {
        Value::Object(Arc::new(props))
    }

    /// An object of the pairs.
    pub fn object_from<K: Into<String>, V: Into<Value>>(pairs: impl IntoIterator<Item = (K, V)>) -> Value {
        Value::object(pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }

    /// The kind of the value, as `kind` in value.go: 0 null, 1 bool, 2 number, 3 string, 4 array or object.
    fn kind(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Number(_) => 2,
            Value::String(_) => 3,
            Value::Array(_) | Value::Object(_) => 4,
        }
    }

    /// Whether the value is null.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The string, when the value is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Value {
        Value::Bool(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Value {
        Value::Number(v)
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Value {
        Value::Number(v as f64)
    }
}

impl From<i32> for Value {
    fn from(v: i32) -> Value {
        Value::Number(f64::from(v))
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::String(v.to_string())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Value {
        Value::String(v)
    }
}

impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Value {
        Value::array(v)
    }
}

impl From<Vec<String>> for Value {
    fn from(v: Vec<String>) -> Value {
        Value::array(v.into_iter().map(Value::String).collect())
    }
}

impl From<BTreeMap<String, Value>> for Value {
    fn from(v: BTreeMap<String, Value>) -> Value {
        Value::object(v)
    }
}

impl From<BTreeMap<String, String>> for Value {
    fn from(v: BTreeMap<String, String>) -> Value {
        Value::object(v.into_iter().map(|(k, v)| (k, Value::String(v))).collect())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Value {
        v.map_or(Value::Null, Into::into)
    }
}

/// `FormatNumber`: a number the way GitHub renders it, integers without a fraction, no trailing zeros, and the
/// exponent form of .NET (`1E+21`, `1E-06`) for large and tiny numbers.
pub fn format_number(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if f == 0.0 {
        return "0".to_string();
    }
    let abs = f.abs();
    if !(1e-5..1e15).contains(&abs) {
        // strconv.FormatFloat(f, 'G', -1, 64), which is always the exponent form here, with at least two digits of
        // exponent: what the .NET form needs already
        return format_exp(f, 'E');
    }
    format_fixed(f)
}

/// `strconv.FormatFloat(f, 'f', -1, 64)` of a finite number which is not zero.
fn format_fixed(f: f64) -> String {
    let (digits, exp) = shortest_digits(f.abs());
    let nd = digits.len() as i64;
    let dp = exp + 1;
    let mut s = String::new();
    if f < 0.0 {
        s.push('-');
    }
    if dp <= 0 {
        s.push_str("0.");
        s.push_str(&"0".repeat((-dp) as usize));
        s.push_str(&digits);
    } else if dp >= nd {
        s.push_str(&digits);
        s.push_str(&"0".repeat((dp - nd) as usize));
    } else {
        s.push_str(&digits[..dp as usize]);
        s.push('.');
        s.push_str(&digits[dp as usize..]);
    }
    s
}

/// `strconv.FormatFloat(f, 'e' or 'E', -1, 64)` of a finite number which is not zero: the shortest digits, and at
/// least two digits of exponent.
fn format_exp(f: f64, e: char) -> String {
    let (digits, exp) = shortest_digits(f.abs());
    let mut s = String::new();
    if f < 0.0 {
        s.push('-');
    }
    s.push_str(&digits[..1]);
    if digits.len() > 1 {
        s.push('.');
        s.push_str(&digits[1..]);
    }
    let _ = write!(s, "{e}{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    s
}

/// `ToNumber`: null is 0, booleans are 0 and 1, a string is parsed (the empty string is 0, an invalid one NaN), arrays
/// and objects are NaN.
pub fn to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(f) => *f,
        Value::String(s) => parse_number(s),
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// `parseNumber`: the number of a string, with the hexadecimal and octal forms of GitHub (`0x1F`, `0o17`).
pub(super) fn parse_number(s: &str) -> f64 {
    // unicode.IsSpace is the White_Space property, as char::is_whitespace
    let s = s.trim_matches(char::is_whitespace);
    if s.is_empty() {
        return 0.0;
    }
    match s {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let body = s.trim_start_matches(['+', '-']);
    if s.len() - body.len() > 1 {
        return f64::NAN;
    }
    let b = body.as_bytes();
    if b.len() > 2 && b[0] == b'0' && matches!(b[1], b'x' | b'X' | b'o' | b'O') {
        let base = if matches!(b[1], b'o' | b'O') { 8 } else { 16 };
        let digits = &body[2..];
        // strconv.ParseUint with a base takes digits only (no sign, no underscores)
        if !digits.chars().all(|c| c.is_digit(base)) {
            return f64::NAN;
        }
        let Ok(n) = u64::from_str_radix(digits, base) else { return f64::NAN };
        return if s.starts_with('-') { -(n as f64) } else { n as f64 };
    }
    if !body.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-')) {
        return f64::NAN;
    }
    match go_parse_float(s) {
        Ok(f) => f,
        // A number out of range is ±Inf, which strconv returns with the error
        Err(e) if e.ends_with("value out of range") => {
            if s.starts_with('-') {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        }
        Err(_) => f64::NAN,
    }
}

/// `Truthy`: false, null, 0, -0, NaN and "" are false, everything else (also empty arrays and objects) is true.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(f) => !(*f == 0.0 || f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `ToString`: the string that `${{ }}` interpolation and `format()` make of a value. Arrays and objects become
/// indented JSON.
pub fn to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(f) => format_number(*f),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => to_json(v),
    }
}

/// `ToJSON`: the two-space indented JSON of `toJSON()`, as encoding/json of Go 1.27 writes it. NaN and the
/// infinities, which JSON does not have, are null.
pub fn to_json(v: &Value) -> String {
    let mut out = String::new();
    write_json(&mut out, v);
    out
}

/// `json.MarshalIndent(v, "", "  ")`, with a stack of its own instead of one call per level, so that a value as deep
/// as `fromJSON` allows does not exhaust the stack of the thread.
fn write_json(out: &mut String, v: &Value) {
    enum Open<'a> {
        Array(std::slice::Iter<'a, Value>),
        Object(std::collections::btree_map::Iter<'a, String, Value>),
    }
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    };
    // the open containers, with whether an element of each was written
    let mut stack: Vec<(Open, bool)> = Vec::new();
    let mut next = Some(v);
    loop {
        match next.take() {
            None => {}
            Some(Value::Null) => out.push_str("null"),
            Some(Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
            Some(Value::Number(f)) => out.push_str(&json_number(*f)),
            Some(Value::String(s)) => json_string(out, s),
            Some(Value::Array(a)) if Arc::ptr_eq(a, &TOP_NIL) => out.push_str("null"),
            Some(Value::Array(a)) if a.is_empty() => out.push_str("[]"),
            Some(Value::Array(a)) => {
                out.push('[');
                stack.push((Open::Array(a.iter()), false));
            }
            Some(Value::Object(m)) if m.is_empty() => out.push_str("{}"),
            Some(Value::Object(m)) => {
                out.push('{');
                stack.push((Open::Object(m.iter()), false));
            }
        }
        let depth = stack.len();
        let Some((open, written)) = stack.last_mut() else { return };
        let item = match open {
            Open::Array(it) => it.next().map(|e| (None, e)),
            Open::Object(it) => it.next().map(|(k, e)| (Some(k), e)),
        };
        match item {
            Some((key, e)) => {
                if *written {
                    out.push(',');
                }
                *written = true;
                newline(out, depth);
                if let Some(k) = key {
                    json_string(out, k);
                    out.push_str(": ");
                }
                next = Some(e);
            }
            None => {
                let close = if matches!(open, Open::Array(_)) { ']' } else { '}' };
                stack.pop();
                newline(out, depth - 1);
                out.push(close);
            }
        }
    }
}

/// A float64 as encoding/json writes it: the shortest form, in exponent form below 1e-6 and from 1e21 on, with the
/// exponent's leading zero removed (`1e-7`, `1e+21`).
fn json_number(f: f64) -> String {
    if !f.is_finite() {
        return "null".to_string();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0" } else { "0" }.to_string();
    }
    let abs = f.abs();
    if !(1e-6..1e21).contains(&abs) {
        let mut s = format_exp(f, 'e');
        // clean up e-09 to e-9
        let n = s.len();
        let b = s.as_bytes();
        if n >= 4 && b[n - 4] == b'e' && b[n - 3] == b'-' && b[n - 2] == b'0' {
            s.remove(n - 2);
        }
        return s;
    }
    format_fixed(f)
}

/// A JSON string as encoding/json of Go 1.27 writes it: the short escapes of `\b \f \n \r \t`, `\u00XX` for the other
/// control characters, and `<`, `>`, `&`, U+2028 and U+2029 escaped for HTML.
fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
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

/// `sameRef`: whether two arrays or objects are the same instance, which is when GitHub says they are equal.
fn same_ref(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => Arc::ptr_eq(x, y),
        (Value::Object(x), Value::Object(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// `strings.ToUpper`: each character by itself, with the simple case mapping of Unicode.
fn go_to_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// `Equal`, which implements `==`: values of one kind compare directly (strings without regard to case), other pairs
/// compare as numbers, and an array or an object equals only itself.
pub fn equal(a: &Value, b: &Value) -> bool {
    let (ka, kb) = (a.kind(), b.kind());
    if ka == 4 || kb == 4 {
        return ka == 4 && kb == 4 && same_ref(a, b);
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => jactionlint_core::gofmt::go_equal_fold(x, y),
        _ => to_number(a) == to_number(b),
    }
}

/// `Compare`, which implements `< <= > >=`: `None` when the values cannot be ordered (NaN, arrays, objects), and then
/// every ordering comparison is false.
pub fn compare(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let (ka, kb) = (a.kind(), b.kind());
    if ka == 4 || kb == 4 {
        return None;
    }
    if let (Value::String(x), Value::String(y)) = (a, b) {
        return Some(go_to_upper(x).cmp(&go_to_upper(y)));
    }
    if ka == 0 && kb == 0 {
        return Some(std::cmp::Ordering::Equal);
    }
    let (x, y) = (to_number(a), to_number(b));
    if x.is_nan() || y.is_nan() {
        return None;
    }
    x.partial_cmp(&y)
}

/// Whether a number in the values, at any depth, is NaN or infinite.
pub(super) fn has_non_finite(items: &[Value]) -> bool {
    // a stack of its own, for values as deep as fromJSON allows
    let mut pending: Vec<&Value> = items.iter().collect();
    // Arrays and objects are shared, and a value can hold the same one many times at each of its levels: each is
    // searched once, or a value of a few dozen containers would take as many steps as its paths.
    let mut seen: HashSet<*const ()> = HashSet::new();
    while let Some(v) = pending.pop() {
        match v {
            Value::Number(f) if !f.is_finite() => return true,
            Value::Array(a) if seen.insert(Arc::as_ptr(a).cast()) => pending.extend(a.iter()),
            Value::Object(m) if seen.insert(Arc::as_ptr(m).cast()) => pending.extend(m.values()),
            _ => {}
        }
    }
    false
}
