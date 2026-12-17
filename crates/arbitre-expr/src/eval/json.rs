//! `fromJSON()`: the value of a JSON text, as v2 decodes it with a `json.Decoder` of Go 1.27 and `UseNumber`.
//!
//! A decoder reads one value and stops there, unlike `json.Unmarshal`: `1 ]` is 1, and `1 2` is an error only because
//! `fromJSON` asks the decoder whether more values follow (`Decoder.More`, which is true unless the next byte that
//! is not white space is `]` or `}` or there is none). The errors are those of `json.Unmarshal` (see `crate::json`),
//! except that an early end is `unexpected EOF`.

use std::collections::BTreeMap;

use super::value::Value;
use crate::json::{Decoder, JErr, MAX_NESTING_DEPTH, Step, invalid_char, replace_legacy_words, unquote};

/// A container which is being decoded.
enum Frame {
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>, String),
}

/// The message of a decoding error, as `%v` of the error of `Decoder.Decode` prints it.
fn message(e: JErr) -> String {
    if let JErr::Eof = e {
        return "unexpected EOF".to_string();
    }
    let mut msg = e.text();
    if let Some(i) = msg.find(" (expecting")
        && !msg.contains(" in literal")
    {
        msg.truncate(i);
    }
    replace_legacy_words(&msg)
}

/// The value of a number (`json.Number.Float64`): a number out of range is ±Inf.
fn number(text: &[u8]) -> f64 {
    let s = std::str::from_utf8(text).unwrap_or("0");
    s.parse::<f64>().unwrap_or(0.0)
}

fn scalar(d: &Decoder, pos: usize) -> Step<(Value, usize)> {
    let b = d.b;
    Ok(match b[pos] {
        b'n' => (Value::Null, d.literal(pos, "null")?),
        b't' => (Value::Bool(true), d.literal(pos, "true")?),
        b'f' => (Value::Bool(false), d.literal(pos, "false")?),
        b'"' => {
            let end = d.string(pos)?;
            (Value::String(unquote(&b[pos..end])), end)
        }
        b'-' | b'0'..=b'9' => {
            let end = d.number(pos)?;
            (Value::Number(number(&b[pos..end])), end)
        }
        _ => return Err((pos, invalid_char(&b[pos..], "at start of value"))),
    })
}

/// Decodes the value at the position, which is not white space, and returns it with its end.
fn value(d: &Decoder, mut pos: usize) -> Step<(Value, usize)> {
    let b = d.b;
    let mut stack: Vec<Frame> = Vec::new();
    loop {
        let mut done: Option<Value> = None;
        match b[pos] {
            c @ (b'{' | b'[') => {
                if stack.len() == MAX_NESTING_DEPTH {
                    return Err((pos, JErr::MaxDepth));
                }
                let p = d.ws_more(pos + 1)?;
                if c == b'{' {
                    if b[p] == b'}' {
                        pos = p + 1;
                        done = Some(Value::object(BTreeMap::new()));
                    } else {
                        let (key, p) = d.object_name(p)?;
                        stack.push(Frame::Object(BTreeMap::new(), key));
                        pos = p;
                    }
                } else if b[p] == b']' {
                    pos = p + 1;
                    done = Some(Value::array(Vec::new()));
                } else {
                    stack.push(Frame::Array(Vec::new()));
                    pos = p;
                }
            }
            _ => {
                let (v, end) = scalar(d, pos)?;
                pos = end;
                done = Some(v);
            }
        }

        while let Some(v) = done.take() {
            let Some(top) = stack.last_mut() else {
                return Ok((v, pos));
            };
            let is_array = match top {
                Frame::Array(items) => {
                    items.push(v);
                    true
                }
                Frame::Object(props, key) => {
                    // A repeated name takes the last value
                    props.insert(std::mem::take(key), v);
                    false
                }
            };
            let p = d.ws_more(pos)?;
            match (b[p], is_array) {
                (b',', true) => pos = d.ws_more(p + 1)?,
                (b',', false) => {
                    let p = d.ws_more(p + 1)?;
                    let (name, p) = d.object_name(p)?;
                    if let Some(Frame::Object(_, key)) = stack.last_mut() {
                        *key = name;
                    }
                    pos = p;
                }
                (b']', true) | (b'}', false) => {
                    pos = p + 1;
                    done = Some(match stack.pop() {
                        Some(Frame::Array(items)) => Value::array(items),
                        Some(Frame::Object(props, _)) => Value::object(props),
                        None => unreachable!(),
                    });
                }
                (_, true) => {
                    return Err((p, invalid_char(&b[p..], "after array element (expecting ',' or ']')")));
                }
                (_, false) => {
                    return Err((p, invalid_char(&b[p..], "after object value (expecting ',' or '}')")));
                }
            }
        }
    }
}

/// The value of the JSON text, or the message that follows `fromJSON: ` in the error of v2.
pub fn from_json(s: &str) -> Result<Value, String> {
    if s.trim_matches(char::is_whitespace).is_empty() {
        return Err("empty input".to_string());
    }
    let d = Decoder { b: s.as_bytes(), overflow: false };
    let pos = d.ws(0);
    if pos >= d.b.len() {
        return Err(format!("invalid JSON: {}", message(JErr::Eof)));
    }
    let (v, end) = value(&d, pos).map_err(|(_, e)| format!("invalid JSON: {}", message(e)))?;
    // Decoder.More
    let p = d.ws(end);
    if p < d.b.len() && d.b[p] != b']' && d.b[p] != b'}' {
        return Err("invalid JSON: unexpected data after the value".to_string());
    }
    Ok(v)
}
