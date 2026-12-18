//! Regular expressions with the syntax, the meaning and the errors of Go's `regexp` package.
//!
//! Ignore patterns, the `uses:` regular expressions of `ignores` and a few options are Go regular expressions in
//! v2. The syntax of the `regex` crate is close but not the same: `\d`, `\w`, `\s` and `\b` are ASCII in Go and
//! Unicode in Rust, `[a[b]]` is a nested class in Rust and a class followed by `]` in Go, and `a{` is a literal in
//! Go and an error in Rust. [`GoRegexp::compile`] parses the Go syntax with the checks of `regexp/syntax` (parse.go),
//! so that a pattern is an error exactly when Go rejects it and the message is Go's, and translates it into a Rust
//! pattern which matches the same strings.

use std::fmt;

use regex::{Regex, RegexBuilder};

/// A compiled Go regular expression.
#[derive(Clone)]
pub struct GoRegexp {
    src: String,
    re: Regex,
}

impl fmt::Debug for GoRegexp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GoRegexp({:?})", self.src)
    }
}

impl PartialEq for GoRegexp {
    fn eq(&self, other: &Self) -> bool {
        self.src == other.src
    }
}

impl GoRegexp {
    /// `regexp.Compile`. The error is the text of Go's `*syntax.Error`, such as
    /// ``error parsing regexp: missing closing ): `(` ``.
    pub fn compile(src: &str) -> Result<GoRegexp, String> {
        let pattern = translate(src).map_err(|e| e.to_string())?;
        let re = RegexBuilder::new(&pattern)
            .nest_limit(4000)
            .size_limit(1 << 26)
            .build()
            .map_err(|_| SyntaxError { code: "expression too large", expr: src.to_string() }.to_string())?;
        Ok(GoRegexp { src: src.to_string(), re })
    }

    /// The source of the expression (`String()`).
    pub fn as_str(&self) -> &str {
        &self.src
    }

    /// `MatchString`.
    pub fn is_match(&self, s: &str) -> bool {
        self.re.is_match(s)
    }

    /// The translated expression, for captures and finding.
    pub fn regex(&self) -> &Regex {
        &self.re
    }
}

impl fmt::Display for GoRegexp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.src)
    }
}

/// `regexp.QuoteMeta`.
pub fn quote_meta(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `*syntax.Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SyntaxError {
    code: &'static str,
    expr: String,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error parsing regexp: {}: `{}`", self.code, self.expr)
    }
}

const ERR_INVALID_CHAR_RANGE: &str = "invalid character class range";
const ERR_INVALID_ESCAPE: &str = "invalid escape sequence";
const ERR_INVALID_NAMED_CAPTURE: &str = "invalid named capture";
const ERR_INVALID_PERL_OP: &str = "invalid or unsupported Perl syntax";
const ERR_INVALID_REPEAT_OP: &str = "invalid nested repetition operator";
const ERR_INVALID_REPEAT_SIZE: &str = "invalid repeat count";
const ERR_MISSING_BRACKET: &str = "missing closing ]";
const ERR_MISSING_PAREN: &str = "missing closing )";
const ERR_MISSING_REPEAT_ARGUMENT: &str = "missing argument to repetition operator";
const ERR_TRAILING_BACKSLASH: &str = "trailing backslash at end of expression";
const ERR_UNEXPECTED_PAREN: &str = "unexpected )";
const ERR_NESTING_DEPTH: &str = "expression nests too deeply";

/// Go's limit of nested groups and repetitions (`maxHeight`).
const MAX_HEIGHT: usize = 1000;

fn err(code: &'static str, expr: impl Into<String>) -> SyntaxError {
    SyntaxError { code, expr: expr.into() }
}

/// An element of the expression being parsed, translated to Rust.
#[derive(Debug, Clone)]
enum Piece {
    /// Something a repetition can apply to, with the smallest count `repeatIsValid` needs for it and how deep it
    /// nests.
    Operand { text: String, need: u64, depth: usize },
    /// A change of the flags (`(?i)`), which is no operand in Go.
    Flags(String),
    /// `|`, which ends the operands of the branch.
    Bar,
}

struct Group {
    /// The text which opens the group in Rust: `(`, `(?:` or `(?i:`.
    open: String,
    pieces: Vec<Piece>,
}

/// The smallest `n` for which `repeatIsValid(re, n)` holds, for a repetition `{min,max}` of a sub-expression which
/// needs `sub`.
fn repeat_need(min: i64, max: i64, sub: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let m = if max < 0 { min } else { max };
    if m > 0 {
        let m = m as u64;
        m.max(sub.saturating_mul(m))
    } else {
        sub
    }
}

/// Parses the Go expression and returns the equivalent Rust expression.
fn translate(s: &str) -> Result<String, SyntaxError> {
    let mut stack: Vec<Group> = vec![Group { open: String::new(), pieces: Vec::new() }];
    let mut t = s;
    let mut last_repeat: &str = "";
    while !t.is_empty() {
        let mut repeat: &str = "";
        let c0 = t.as_bytes()[0];
        match c0 {
            b'(' => {
                if t.len() >= 2 && t.as_bytes()[1] == b'?' {
                    let (rest, open) = parse_perl_flags(t)?;
                    match open {
                        PerlFlags::Group(open) => stack.push(Group { open, pieces: Vec::new() }),
                        PerlFlags::Set(flags) => {
                            if !flags.is_empty() {
                                cur(&mut stack).push(Piece::Flags(format!("(?{flags})")));
                            }
                        }
                    }
                    t = rest;
                } else {
                    stack.push(Group { open: "(".to_string(), pieces: Vec::new() });
                    t = &t[1..];
                }
            }
            b'|' => {
                cur(&mut stack).push(Piece::Bar);
                t = &t[1..];
            }
            b')' => {
                if stack.len() < 2 {
                    return Err(err(ERR_UNEXPECTED_PAREN, s));
                }
                let g = stack.pop().expect("checked above");
                let (body, need, depth) = render(&g.pieces);
                let open = if g.open.is_empty() { "(?:".to_string() } else { g.open };
                let capture = open == "(";
                let depth = depth + usize::from(capture);
                if depth > MAX_HEIGHT {
                    return Err(err(ERR_NESTING_DEPTH, s));
                }
                cur(&mut stack).push(Piece::Operand { text: format!("{open}{body})"), need, depth });
                t = &t[1..];
            }
            b'^' | b'$' | b'.' => {
                cur(&mut stack).push(operand((c0 as char).to_string()));
                t = &t[1..];
            }
            b'[' => {
                let (text, rest) = parse_class(t)?;
                cur(&mut stack).push(operand(text));
                t = rest;
            }
            b'*' | b'+' | b'?' => {
                let before = t;
                let (non_greedy, after) = repeat_suffix(&t[1..], last_repeat)?;
                apply_repeat(&mut stack, &(c0 as char).to_string(), non_greedy, None, before, after)?;
                repeat = before;
                t = after;
            }
            b'{' => {
                let before = t;
                match parse_repeat(t) {
                    None => {
                        cur(&mut stack).push(operand("\\{".to_string()));
                        t = &t[1..];
                    }
                    Some((min, max, after)) => {
                        if !(0..=1000).contains(&min) || max > 1000 || (max >= 0 && min > max) {
                            return Err(err(ERR_INVALID_REPEAT_SIZE, &before[..before.len() - after.len()]));
                        }
                        let (non_greedy, after) = repeat_suffix(after, last_repeat)?;
                        let op = if max == min {
                            format!("{{{min}}}")
                        } else if max < 0 {
                            format!("{{{min},}}")
                        } else {
                            format!("{{{min},{max}}}")
                        };
                        apply_repeat(&mut stack, &op, non_greedy, Some((min, max)), before, after)?;
                        repeat = before;
                        t = after;
                    }
                }
            }
            b'\\' => {
                let b = t.as_bytes();
                let mut done = false;
                if b.len() >= 2 {
                    let simple = match b[1] {
                        b'A' => Some("\\A"),
                        b'b' => Some("(?-u:\\b)"),
                        b'B' => Some("(?-u:\\B)"),
                        b'z' => Some("\\z"),
                        _ => None,
                    };
                    if let Some(text) = simple {
                        cur(&mut stack).push(operand(text.to_string()));
                        t = &t[2..];
                        done = true;
                    } else if b[1] == b'C' {
                        return Err(err(ERR_INVALID_ESCAPE, &t[..2]));
                    } else if b[1] == b'Q' {
                        let rest = &t[2..];
                        let (lit, after) = match rest.find("\\E") {
                            Some(i) => (&rest[..i], &rest[i + 2..]),
                            None => (rest, ""),
                        };
                        for c in lit.chars() {
                            cur(&mut stack).push(operand(literal(c)));
                        }
                        t = after;
                        done = true;
                    } else if b[1] == b'p' || b[1] == b'P' {
                        let (text, rest) = parse_unicode_class(t)?;
                        cur(&mut stack).push(operand(text));
                        t = rest;
                        done = true;
                    } else if let Some(text) = t.get(..2).and_then(perl_class) {
                        let text = if let Some(neg) = text.strip_prefix('^') {
                            format!("[^{neg}]")
                        } else {
                            format!("[{text}]")
                        };
                        cur(&mut stack).push(operand(text));
                        t = &t[2..];
                        done = true;
                    }
                }
                if !done {
                    let (c, rest) = parse_escape(t)?;
                    cur(&mut stack).push(operand(literal(c)));
                    t = rest;
                }
            }
            _ => {
                let c = t.chars().next().expect("not empty");
                cur(&mut stack).push(operand(literal(c)));
                t = &t[c.len_utf8()..];
            }
        }
        last_repeat = repeat;
    }
    if stack.len() != 1 {
        return Err(err(ERR_MISSING_PAREN, s));
    }
    let (body, _, _) = render(&stack[0].pieces);
    Ok(body)
}

fn operand(text: String) -> Piece {
    Piece::Operand { text, need: 0, depth: 1 }
}

fn cur(stack: &mut [Group]) -> &mut Vec<Piece> {
    &mut stack.last_mut().expect("the outermost group").pieces
}

/// Reads the `?` after a repetition operator and rejects a repetition of a repetition (`a**`), as `repeat` does.
fn repeat_suffix<'a>(after: &'a str, last_repeat: &str) -> Result<(bool, &'a str), SyntaxError> {
    let (non_greedy, after) = match after.strip_prefix('?') {
        Some(a) => (true, a),
        None => (false, after),
    };
    if !last_repeat.is_empty() {
        return Err(err(ERR_INVALID_REPEAT_OP, &last_repeat[..last_repeat.len() - after.len()]));
    }
    Ok((non_greedy, after))
}

/// `repeat`: applies the operator to the last operand of the group. `counted` has the bounds of `{min,max}`.
fn apply_repeat(
    stack: &mut [Group],
    op: &str,
    non_greedy: bool,
    counted: Option<(i64, i64)>,
    before: &str,
    after: &str,
) -> Result<(), SyntaxError> {
    let pieces = cur(stack);
    // The operand is the last piece which is not a change of the flags: `a(?i)*` repeats `a` in Go
    let idx = pieces.iter().rposition(|p| !matches!(p, Piece::Flags(_)));
    let missing = || err(ERR_MISSING_REPEAT_ARGUMENT, &before[..before.len() - after.len()]);
    let Some(i) = idx else { return Err(missing()) };
    let Piece::Operand { text, need, depth } = &pieces[i] else { return Err(missing()) };
    let depth = depth + 1;
    if depth > MAX_HEIGHT {
        return Err(err(ERR_NESTING_DEPTH, before));
    }
    let need = match counted {
        Some((min, max)) => {
            let need = repeat_need(min, max, *need);
            if (min >= 2 || max >= 2) && need > 1000 {
                return Err(err(ERR_INVALID_REPEAT_SIZE, &before[..before.len() - after.len()]));
            }
            need
        }
        None => *need,
    };
    let lazy = if non_greedy { "?" } else { "" };
    pieces[i] = Piece::Operand { text: format!("(?:{text}){op}{lazy}"), need, depth };
    Ok(())
}

/// Joins the pieces of a group. It returns the text, what `repeatIsValid` needs for the group and how deep it nests.
fn render(pieces: &[Piece]) -> (String, u64, usize) {
    let mut out = String::new();
    let mut need = 0;
    let mut depth = 0;
    for p in pieces {
        match p {
            Piece::Operand { text, need: n, depth: d } => {
                out.push_str(text);
                need = need.max(*n);
                depth = depth.max(*d);
            }
            Piece::Flags(f) => out.push_str(f),
            Piece::Bar => out.push('|'),
        }
    }
    (out, need, depth)
}

/// A literal character in Rust syntax.
fn literal(c: char) -> String {
    if c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_control() && !c.is_whitespace()) {
        c.to_string()
    } else {
        format!("\\x{{{:X}}}", c as u32)
    }
}

/// `parseRepeat`: `{n}`, `{n,}` or `{n,m}`. `None` when the text is not a repetition, which makes `{` a literal.
fn parse_repeat(s: &str) -> Option<(i64, i64, &str)> {
    let s = s.strip_prefix('{')?;
    let (mut min, s) = parse_int(s)?;
    if s.is_empty() {
        return None;
    }
    let (max, s) = if let Some(s) = s.strip_prefix(',') {
        if s.is_empty() {
            return None;
        }
        if let Some(rest) = s.strip_prefix('}') {
            return Some((min, -1, rest));
        }
        let (max, s) = parse_int(s)?;
        if max < 0 {
            // An overflow of the maximum makes the minimum invalid too
            min = -1;
        }
        (max, s)
    } else {
        (min, s)
    };
    let rest = s.strip_prefix('}')?;
    Some((min, max, rest))
}

/// `parseInt`: a decimal integer without leading zeros. Values of 1e8 and more are -1.
fn parse_int(s: &str) -> Option<(i64, &str)> {
    let b = s.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() {
        return None;
    }
    if b.len() >= 2 && b[0] == b'0' && b[1].is_ascii_digit() {
        return None;
    }
    let len = b.iter().take_while(|c| c.is_ascii_digit()).count();
    let mut n: i64 = 0;
    for &d in &b[..len] {
        if n >= 100_000_000 {
            n = -1;
            break;
        }
        n = n * 10 + i64::from(d - b'0');
    }
    Some((n, &s[len..]))
}

enum PerlFlags {
    /// A group: `(?:`, `(?i:` or a named capture, with the text which opens it in Rust.
    Group(String),
    /// Flags for the rest of the group, `(?i)`.
    Set(String),
}

/// `parsePerlFlags`.
fn parse_perl_flags(s: &str) -> Result<(&str, PerlFlags), SyntaxError> {
    let b = s.as_bytes();
    let starts_with_p = b.len() > 4 && b[2] == b'P' && b[3] == b'<';
    let starts_with_name = b.len() > 3 && b[2] == b'<';
    if starts_with_p || starts_with_name {
        let start = if starts_with_name { 3 } else { 4 };
        let Some(end) = s.find('>') else { return Err(err(ERR_INVALID_NAMED_CAPTURE, s)) };
        let capture = &s[..end + 1];
        let name = s.get(start..end).unwrap_or("");
        if name.is_empty() || !name.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric()) {
            return Err(err(ERR_INVALID_NAMED_CAPTURE, capture));
        }
        // The name does not change what matches, and Rust is stricter about names (a digit first)
        return Ok((&s[end + 1..], PerlFlags::Group("(".to_string())));
    }
    let mut t = &s[2..];
    let mut sign = 1;
    let mut saw_flag = false;
    let mut letters = String::new();
    while let Some(c) = t.chars().next() {
        t = &t[c.len_utf8()..];
        match c {
            'i' | 'm' | 's' | 'U' => {
                letters.push(c);
                saw_flag = true;
            }
            '-' => {
                if sign < 0 {
                    break;
                }
                sign = -1;
                letters.push(c);
                saw_flag = false;
            }
            ':' | ')' => {
                if sign < 0 && !saw_flag {
                    break;
                }
                return Ok(if c == ':' {
                    (t, PerlFlags::Group(format!("(?{letters}:")))
                } else {
                    (t, PerlFlags::Set(letters))
                });
            }
            _ => break,
        }
    }
    Err(err(ERR_INVALID_PERL_OP, &s[..s.len() - t.len()]))
}

/// `parseEscape`: the character of an escape which stands for one.
fn parse_escape(s: &str) -> Result<(char, &str), SyntaxError> {
    let t = &s[1..];
    let Some(c) = t.chars().next() else { return Err(err(ERR_TRAILING_BACKSLASH, "")) };
    let mut t = &t[c.len_utf8()..];
    let invalid = |t: &str| err(ERR_INVALID_ESCAPE, &s[..s.len() - t.len()]);
    match c {
        '1'..='7' if !t.as_bytes().first().is_some_and(|d| (b'0'..=b'7').contains(d)) => Err(invalid(t)),
        '0'..='7' => {
            let mut r = c as u32 - '0' as u32;
            for _ in 1..3 {
                match t.as_bytes().first() {
                    Some(d @ b'0'..=b'7') => {
                        r = r * 8 + u32::from(d - b'0');
                        t = &t[1..];
                    }
                    _ => break,
                }
            }
            Ok((char::from_u32(r).unwrap_or('\u{fffd}'), t))
        }
        'x' => {
            let Some(c) = t.chars().next() else { return Err(invalid(t)) };
            t = &t[c.len_utf8()..];
            if c == '{' {
                let mut nhex = 0;
                let mut r: u32 = 0;
                loop {
                    let Some(c) = t.chars().next() else { return Err(invalid(t)) };
                    t = &t[c.len_utf8()..];
                    if c == '}' {
                        break;
                    }
                    let Some(v) = c.to_digit(16) else { return Err(invalid(t)) };
                    r = r * 16 + v;
                    if r > 0x10ffff {
                        return Err(invalid(t));
                    }
                    nhex += 1;
                }
                if nhex == 0 {
                    return Err(invalid(t));
                }
                // A surrogate is a character for Go but not for Rust: it can never match valid text
                return Ok((char::from_u32(r).unwrap_or('\u{fffd}'), t));
            }
            let x = c.to_digit(16);
            let Some(c2) = t.chars().next() else { return Err(invalid(t)) };
            t = &t[c2.len_utf8()..];
            match (x, c2.to_digit(16)) {
                (Some(x), Some(y)) => Ok((char::from_u32(x * 16 + y).expect("a byte"), t)),
                _ => Err(invalid(t)),
            }
        }
        'a' => Ok(('\u{7}', t)),
        'f' => Ok(('\u{c}', t)),
        'n' => Ok(('\n', t)),
        'r' => Ok(('\r', t)),
        't' => Ok(('\t', t)),
        'v' => Ok(('\u{b}', t)),
        c if c.is_ascii() && !c.is_ascii_alphanumeric() => Ok((c, t)),
        _ => Err(invalid(t)),
    }
}

/// The ranges of a Perl class escape (`\d`, `\s`, `\w` and their negations, with a `^`) inside a Rust class, ASCII
/// as in Go.
fn perl_class(esc: &str) -> Option<&'static str> {
    Some(match esc {
        "\\d" => "0-9",
        "\\D" => "^0-9",
        "\\s" => "\\t\\n\\x0C\\r ",
        "\\S" => "^\\t\\n\\x0C\\r ",
        "\\w" => "0-9A-Za-z_",
        "\\W" => "^0-9A-Za-z_",
        _ => return None,
    })
}

const POSIX_CLASSES: &[&str] = &[
    "alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "word",
    "xdigit",
];

/// `parseUnicodeClass` at `\p` or `\P`. It returns the class in Rust syntax and the rest.
fn parse_unicode_class(s: &str) -> Result<(String, &str), SyntaxError> {
    let negated = s.as_bytes()[1] == b'P';
    let t = &s[2..];
    let Some(c) = t.chars().next() else { return Err(err(ERR_INVALID_CHAR_RANGE, s)) };
    let (seq, name, rest) = if c != '{' {
        let n = 2 + c.len_utf8();
        (&s[..n], &s[2..n], &s[n..])
    } else {
        let Some(end) = s.find('}') else { return Err(err(ERR_INVALID_CHAR_RANGE, s)) };
        (&s[..end + 1], &s[3..end], &s[end + 1..])
    };
    let (negated, name) = match name.strip_prefix('^') {
        Some(n) => (!negated, n),
        None => (negated, name),
    };
    let p = if negated { 'P' } else { 'p' };
    let text = match name {
        "Any" => if negated { "[^\\x{0}-\\x{10FFFF}]" } else { "[\\x{0}-\\x{10FFFF}]" }.to_string(),
        _ => format!("\\{p}{{{name}}}"),
    };
    if name.is_empty() || name.contains(['{', '}', '\\', '[', ']']) || Regex::new(&text).is_err() {
        return Err(err(ERR_INVALID_CHAR_RANGE, seq));
    }
    Ok((text, rest))
}

/// `parseClass` at `[`. It returns the class in Rust syntax and the rest.
fn parse_class(s: &str) -> Result<(String, &str), SyntaxError> {
    let mut t = &s[1..];
    let mut out = String::from("[");
    if let Some(rest) = t.strip_prefix('^') {
        out.push('^');
        t = rest;
    }
    let mut first = true;
    while t.is_empty() || !t.starts_with(']') || first {
        first = false;
        if t.len() > 2
            && t.starts_with("[:")
            && let Some(i) = t[2..].find(":]")
        {
            let name = &t[..i + 4];
            let inner = &name[2..name.len() - 2];
            let bare = inner.strip_prefix('^').unwrap_or(inner);
            if !POSIX_CLASSES.contains(&bare) {
                return Err(err(ERR_INVALID_CHAR_RANGE, name));
            }
            out.push_str(name);
            t = &t[i + 4..];
            continue;
        }
        if t.len() >= 2 && t.starts_with('\\') && matches!(t.as_bytes()[1], b'p' | b'P') {
            let (text, rest) = parse_unicode_class(t)?;
            out.push_str(&text);
            t = rest;
            continue;
        }
        if t.len() >= 2
            && let Some(ranges) = t.get(..2).and_then(perl_class)
        {
            if ranges.starts_with('^') {
                out.push_str(&format!("[{ranges}]"));
            } else {
                out.push_str(ranges);
            }
            t = &t[2..];
            continue;
        }
        let rng = t;
        let (lo, rest) = parse_class_char(t, s)?;
        t = rest;
        let mut hi = lo;
        if t.len() >= 2 && t.starts_with('-') && !t[1..].starts_with(']') {
            let (h, rest) = parse_class_char(&t[1..], s)?;
            t = rest;
            hi = h;
            if hi < lo {
                return Err(err(ERR_INVALID_CHAR_RANGE, &rng[..rng.len() - t.len()]));
            }
        }
        out.push_str(&format!("\\x{{{:X}}}", lo as u32));
        if hi != lo {
            out.push_str(&format!("-\\x{{{:X}}}", hi as u32));
        }
    }
    out.push(']');
    Ok((out, &t[1..]))
}

/// `parseClassChar`.
fn parse_class_char<'a>(s: &'a str, whole_class: &str) -> Result<(char, &'a str), SyntaxError> {
    if s.is_empty() {
        return Err(err(ERR_MISSING_BRACKET, whole_class));
    }
    if s.starts_with('\\') {
        return parse_escape(s);
    }
    let c = s.chars().next().expect("not empty");
    Ok((c, &s[c.len_utf8()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_err(s: &str) -> String {
        GoRegexp::compile(s).unwrap_err()
    }

    #[test]
    fn errors_like_go() {
        // Messages checked with Go 1.27's regexp.Compile
        for (src, want) in [
            ("(", "error parsing regexp: missing closing ): `(`"),
            ("a(b", "error parsing regexp: missing closing ): `a(b`"),
            ("a)", "error parsing regexp: unexpected ): `a)`"),
            ("[a", "error parsing regexp: missing closing ]: `[a`"),
            ("x[a", "error parsing regexp: missing closing ]: `[a`"),
            ("[z-a]", "error parsing regexp: invalid character class range: `z-a`"),
            ("\\q", "error parsing regexp: invalid escape sequence: `\\q`"),
            ("a\\", "error parsing regexp: trailing backslash at end of expression: ``"),
            ("*", "error parsing regexp: missing argument to repetition operator: `*`"),
            ("a**", "error parsing regexp: invalid nested repetition operator: `**`"),
            ("a*+", "error parsing regexp: invalid nested repetition operator: `*+`"),
            ("a{2}{3}", "error parsing regexp: invalid nested repetition operator: `{2}{3}`"),
            ("a{1001}", "error parsing regexp: invalid repeat count: `{1001}`"),
            ("a{2,1}", "error parsing regexp: invalid repeat count: `{2,1}`"),
            ("(a{100}){100}", "error parsing regexp: invalid repeat count: `{100}`"),
            ("(?=a)", "error parsing regexp: invalid or unsupported Perl syntax: `(?=`"),
            ("(?P<>a)", "error parsing regexp: invalid named capture: `(?P<>`"),
            ("[[:foo:]]", "error parsing regexp: invalid character class range: `[:foo:]`"),
            ("\\p{Foo}", "error parsing regexp: invalid character class range: `\\p{Foo}`"),
            ("(|*)", "error parsing regexp: missing argument to repetition operator: `*`"),
            ("\\8", "error parsing regexp: invalid escape sequence: `\\8`"),
            ("\\pX", "error parsing regexp: invalid character class range: `\\pX`"),
            ("\\p", "error parsing regexp: invalid character class range: `\\p`"),
            ("(?i", "error parsing regexp: invalid or unsupported Perl syntax: `(?i`"),
            ("(?<=a)", "error parsing regexp: invalid named capture: `(?<=a)`"),
            ("(?#x)", "error parsing regexp: invalid or unsupported Perl syntax: `(?#`"),
            ("(?i)*", "error parsing regexp: missing argument to repetition operator: `*`"),
            ("x{99999999999}", "error parsing regexp: invalid repeat count: `{99999999999}`"),
            ("[\\Q]", "error parsing regexp: invalid escape sequence: `\\Q`"),
            // an escaped character which is not ASCII
            ("\\é", "error parsing regexp: invalid escape sequence: `\\é`"),
            ("a\\日", "error parsing regexp: invalid escape sequence: `\\日`"),
            ("[\\é]", "error parsing regexp: invalid escape sequence: `\\é`"),
        ] {
            assert_eq!(compile_err(src), want, "{src}");
        }
    }

    #[test]
    fn matches_like_go() {
        for (re, s, want) in [
            ("a{", "a{", true),
            ("x{2", "x{2", true),
            ("[a[b]]", "[]", true),
            ("[a[b]]", "a]", true),
            ("[]a]", "]", true),
            ("\\d", "٣", false),
            ("\\w+", "é", false),
            ("^\\bfoo\\b$", "foo", true),
            ("(?i)FOO", "foo", true),
            ("a(?i)*", "", true),
            ("\\Qa.b\\E", "a.b", true),
            ("\\Qa.b\\E", "axb", false),
            ("^*a", "a", true),
            ("[^a]", "\n", true),
            ("\\x41\\x{42}\\101", "ABA", true),
            ("[\\d-z]", "-", true),
            ("(?P<1>x)", "x", true),
            ("\\pL", "é", true),
            ("a|", "", true),
            ("[a-]", "-", true),
            ("[&&]", "&", true),
        ] {
            let r = GoRegexp::compile(re).unwrap_or_else(|e| panic!("{re}: {e}"));
            assert_eq!(r.is_match(s), want, "{re} on {s:?}");
        }
    }

    #[test]
    fn quote_meta_like_go() {
        assert_eq!(quote_meta("a.b*c"), "a\\.b\\*c");
    }
}
