//! The values of matrices (value.go): YAML values as expressions see them, and how they are shown and compared.

use std::collections::BTreeMap;
use std::fmt::Write;

use jactionlint_core::gofmt::{go_parse_float, shortest_digits};
use jactionlint_expr::eval::Value;
use jactionlint_workflow::ast::RawYamlValue;

/// `rawToAny`: a value of the workflow (a matrix value) as an expression sees it. A scalar that the YAML parser did
/// not tag as a string follows the core schema of YAML 1.2, which is what GitHub uses (so 3.10 is the number 3.1 and
/// "3.10" is a string).
pub fn raw_to_value(v: &RawYamlValue) -> Value {
    match v {
        RawYamlValue::String { value, string_tag, .. } => {
            if *string_tag {
                Value::String(value.clone())
            } else {
                scalar_to_value(value)
            }
        }
        RawYamlValue::Array { elems, .. } => Value::array(elems.iter().map(raw_to_value).collect()),
        RawYamlValue::Object { props, .. } => {
            Value::object(props.iter().map(|(k, e)| (k.clone(), raw_to_value(e))).collect())
        }
    }
}

/// `scalarToAny`.
pub fn scalar_to_value(s: &str) -> Value {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    if let Some(n) = parse_yaml_number(s) {
        return Value::Number(n);
    }
    Value::String(s.to_string())
}

/// `parseYAMLNumber`.
pub fn parse_yaml_number(s: &str) -> Option<f64> {
    if s.contains('_') {
        return None; // YAML 1.2 core has no digit separators
    }
    match s {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return Some(f64::NAN),
        _ => {}
    }
    let b = s.as_bytes();
    if b.len() > 2 && b[0] == b'0' && (b[1] == b'x' || b[1] == b'o') {
        let radix = if b[1] == b'o' { 8 } else { 16 };
        // strconv.ParseInt(s[2:], base, 64): an optional sign, then digits
        return parse_int(&s[2..], radix).map(|n| n as f64);
    }
    let c = *b.first()?;
    if !(c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.') {
        return None;
    }
    if s.contains(['x', 'X', 'o', 'O', 'b', 'B', 'p', 'P']) || s.ends_with('e') || (s.ends_with('.') && s.len() == 1) {
        return None;
    }
    go_parse_float(s).ok()
}

/// `strconv.ParseInt(s, radix, 64)`.
fn parse_int(s: &str, radix: u32) -> Option<i64> {
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let n = i128::from_str_radix(digits, radix).ok()?;
    let n = if neg { -n } else { n };
    i64::try_from(n).ok()
}

/// `formatScalar`: a scalar as GitHub renders it in a job name or a string conversion: numbers without trailing zeros,
/// booleans lower case, null empty. `None` for arrays and objects.
pub fn format_scalar(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some(String::new()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(f) => Some(format_number(*f)),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// `formatNumber` of value.go.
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
    if !(1e-6..1e21).contains(&abs) {
        // strconv.FormatFloat(f, 'g', -1, 64), which is the exponent form at these magnitudes
        return jactionlint_core::gofmt::go_format_float(f);
    }
    // strconv.FormatFloat(f, 'f', -1, 64)
    let (digits, exp) = shortest_digits(abs);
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

/// `matchValue`: whether a matrix exclude entry matches a value of a combination: strings compare without regard to
/// case, a mapping in the exclude entry matches when each of its keys matches, other kinds compare equal.
pub fn match_value(have: &Value, want: &Value) -> bool {
    match want {
        Value::String(w) => matches!(have, Value::String(h) if crate::util::equal_fold(h, w)),
        Value::Object(w) => {
            let Value::Object(h) = have else { return false };
            w.iter().all(|(k, wv)| h.get(k).is_some_and(|hv| match_value(hv, wv)))
        }
        Value::Array(w) => {
            let Value::Array(h) = have else { return false };
            h.len() == w.len() && w.iter().zip(h.iter()).all(|(wv, hv)| match_value(hv, wv))
        }
        Value::Null => have.is_null(),
        Value::Bool(w) => matches!(have, Value::Bool(h) if h == w),
        Value::Number(w) => matches!(have, Value::Number(h) if h == w || (h.is_nan() && w.is_nan())),
    }
}

/// `equalValue`: strict equality, which decides whether an include entry would overwrite an original value.
pub fn equal_value(a: &Value, b: &Value) -> bool {
    if let Value::String(s) = a {
        return matches!(b, Value::String(t) if s == t);
    }
    match_value(a, b) && match_value(b, a)
}

/// `valueText`: any value for display: scalars as [`format_scalar`] does, containers as JSON.
pub fn value_text(v: &Value) -> String {
    if let Some(s) = format_scalar(v) {
        return s;
    }
    go_json(v).unwrap_or_else(|_| "?".to_string())
}

/// `json.Marshal` of a value: compact, keys in order, `<`, `>` and `&` escaped. NaN and the infinities are the error
/// of encoding/json.
pub fn go_json(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_go_json(&mut out, v, None, 0)?;
    Ok(out)
}

/// `json.MarshalIndent(v, prefix, "  ")` at the depth, for values inside a document that is written by hand.
pub fn go_json_indent(v: &Value, depth: usize) -> Result<String, String> {
    let mut out = String::new();
    write_go_json(&mut out, v, Some("  "), depth)?;
    Ok(out)
}

fn write_go_json(out: &mut String, v: &Value, indent: Option<&str>, depth: usize) -> Result<(), String> {
    let nl = |out: &mut String, d: usize| {
        if let Some(i) = indent {
            out.push('\n');
            out.push_str(&i.repeat(d));
        }
    };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(f) => out.push_str(&json_number(*f)?),
        Value::String(s) => json_string(out, s),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (i, e) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                write_go_json(out, e, indent, depth + 1)?;
            }
            nl(out, depth);
            out.push(']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (i, (k, e)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                json_string(out, k);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_go_json(out, e, indent, depth + 1)?;
            }
            nl(out, depth);
            out.push('}');
        }
    }
    Ok(())
}

/// A float64 as encoding/json writes it.
fn json_number(f: f64) -> Result<String, String> {
    if !f.is_finite() {
        return Err(format!("json: unsupported value: {}", crate::util::fmt_float(f)));
    }
    if f == 0.0 {
        return Ok(if f.is_sign_negative() { "-0" } else { "0" }.to_string());
    }
    let abs = f.abs();
    if !(1e-6..1e21).contains(&abs) {
        let s = jactionlint_core::gofmt::go_format_float(f);
        // clean up e-09 to e-9
        return Ok(match s.find("e-0") {
            Some(i) if s.len() == i + 4 => format!("{}e-{}", &s[..i], &s[i + 3..]),
            _ => s,
        });
    }
    Ok(format_number(f))
}

/// A JSON string as encoding/json writes it, escaped for HTML.
pub fn json_string(out: &mut String, s: &str) {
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

/// A map of strings as the values of a context.
pub fn str_map(m: &BTreeMap<String, String>) -> Value {
    Value::object(m.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
}

/// The properties of an object value, or none.
pub fn props(v: &Value) -> BTreeMap<String, Value> {
    match v {
        Value::Object(m) => (**m).clone(),
        _ => BTreeMap::new(),
    }
}

/// The string at the key of an object value, or "".
pub fn get_str(v: &Value, key: &str) -> String {
    match v {
        Value::Object(m) => match m.get(key) {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(format_number(3.1), "3.1");
        assert_eq!(format_number(1e21), "1e+21");
        assert_eq!(format_number(1e-7), "1e-07");
        assert_eq!(format_number(100.0), "100");
        assert_eq!(parse_yaml_number("3.10"), Some(3.1));
        assert_eq!(parse_yaml_number("0x1f"), Some(31.0));
        assert_eq!(parse_yaml_number("1_000"), None);
        assert_eq!(parse_yaml_number("1e"), None);
        assert_eq!(go_json(&Value::Number(1e-7)).unwrap(), "1e-7");
    }
}
