//! Strings with `${{ }}` placeholders: interpolation, typed values and conditions (template.go).

use super::{Env, EvalError, Value, parse, to_string, truthy, walk::has_status_call};

/// A piece of a template: literal text, or the source of one `${{ }}` expression.
#[derive(Debug)]
pub(super) struct Segment<'a> {
    pub(super) text: &'a str,
    pub(super) expr: bool,
}

/// `split`: cuts a string at its `${{ }}` placeholders. The end of a placeholder is the first `}}` outside a string
/// literal.
pub(super) fn split(mut s: &str) -> Result<Vec<Segment<'_>>, EvalError> {
    let mut segs = Vec::new();
    loop {
        let Some(i) = s.find("${{") else {
            if !s.is_empty() {
                segs.push(Segment { text: s, expr: false });
            }
            return Ok(segs);
        };
        if i > 0 {
            segs.push(Segment { text: &s[..i], expr: false });
        }
        s = &s[i + 3..];
        let b = s.as_bytes();
        let mut end = None;
        let mut in_str = false;
        let mut j = 0;
        while j < b.len() {
            if b[j] == b'\'' {
                if in_str && j + 1 < b.len() && b[j + 1] == b'\'' {
                    j += 1;
                } else {
                    in_str = !in_str;
                }
            } else if !in_str && b[j] == b'}' && j + 1 < b.len() && b[j + 1] == b'}' {
                end = Some(j);
                break;
            }
            j += 1;
        }
        let Some(end) = end else {
            return Err(EvalError { expr: s.to_string(), msg: "unterminated ${{ in the string".to_string() });
        };
        segs.push(Segment { text: &s[..end], expr: true });
        s = &s[end + 2..];
    }
}

/// `HasExpr`: whether the string contains a `${{ }}` placeholder.
pub fn has_expr(s: &str) -> bool {
    s.contains("${{")
}

/// `strings.TrimSpace`.
fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

impl Env {
    /// `Interpolate`: replaces each `${{ }}` of the string by its value converted to a string.
    pub fn interpolate(&self, s: &str) -> Result<String, EvalError> {
        if !has_expr(s) {
            return Ok(s.to_string());
        }
        let mut out = String::new();
        for sg in split(s)? {
            if sg.expr {
                out.push_str(&to_string(&self.eval(sg.text)?));
            } else {
                out.push_str(sg.text);
            }
        }
        Ok(out)
    }

    /// `Value`: evaluates a string that is exactly one `${{ }}` (white space around it aside) to its typed value, and
    /// any other string to itself with its placeholders interpolated. This is what the fields that take a typed value
    /// (a matrix, fromJSON results) do.
    pub fn value_of(&self, s: &str) -> Result<Value, EvalError> {
        if let Ok(segs) = split(s) {
            if segs.len() == 1 && segs[0].expr {
                return self.eval(segs[0].text);
            }
            if segs.len() == 3
                && segs[1].expr
                && trim_space(segs[0].text).is_empty()
                && trim_space(segs[2].text).is_empty()
            {
                return self.eval(segs[1].text);
            }
        }
        Ok(Value::String(self.interpolate(s)?))
    }

    /// `Condition`: evaluates the `if:` of a job or step. A condition without a status function gets an implicit
    /// success() in front, like on GitHub; a condition that is not wrapped in `${{ }}` is the expression itself.
    pub fn condition(&self, s: &str) -> Result<bool, EvalError> {
        let s = trim_space(s);
        let mut expr = s;
        match split(s) {
            Ok(segs) if segs.len() == 1 && segs[0].expr => expr = trim_space(segs[0].text),
            _ if has_expr(s) => {
                // text around placeholders: the whole string is interpolated and the result tested
                let out = self.interpolate(s)?;
                return Ok(self.status_and(!trim_space(&out).is_empty(), false));
            }
            _ => {}
        }
        if expr.is_empty() {
            return Ok(self.status("success"));
        }
        let n = parse(expr)?;
        let v = self.eval_node(&n, expr)?;
        Ok(self.status_and(truthy(&v), has_status_call(&n)))
    }

    fn status_and(&self, v: bool, has_status: bool) -> bool {
        if has_status { v } else { v && self.status("success") }
    }
}
