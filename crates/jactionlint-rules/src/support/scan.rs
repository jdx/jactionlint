//! online_scan.go and the scanning part of online_pin.go (`lineStarts`, `scanUsesValue`): a value of the source on
//! one line, found from its position, for the fixes which edit it in place. The linter (the pin fixes of
//! `unpinned-uses` and `unpinned-images`), the rule missing-version-comment and the update command use them.

use crate::support::pin_fix::{PinFixError, shape_err};
use jactionlint_core::gofmt::go_quote;

/// `lineStarts`: the byte offset where each line of the source starts.
pub fn line_starts(src: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(src.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1));
    starts
}

/// The width in bytes of the character at the start of `b`, 1 for a byte which does not start a valid UTF-8 sequence
/// (`utf8.DecodeRune`), 0 at the end.
pub fn rune_width(b: &[u8]) -> usize {
    let n = match b.first() {
        None => return 0,
        Some(c) if *c < 0x80 => return 1,
        Some(c) if *c >= 0xf0 => 4,
        Some(c) if *c >= 0xe0 => 3,
        Some(_) => 2,
    };
    match b.get(..n).map(std::str::from_utf8) {
        Some(Ok(_)) => n,
        _ => 1,
    }
}

/// The line which starts at `line_start`, without its line break (and a `\r` before it).
fn line_at(src: &[u8], line_start: usize) -> &[u8] {
    let rest = &src[line_start..];
    let line = rest.iter().position(|b| *b == b'\n').map_or(rest, |i| &rest[..i]);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// The byte offset in the line of the column (1-based, in characters).
fn column_offset(line: &[u8], col: usize) -> Result<usize, PinFixError> {
    let mut off = 0;
    for _ in 1..col {
        if off >= line.len() {
            return Err(shape_err("the position of the value is outside its line"));
        }
        off += rune_width(&line[off..]);
    }
    Ok(off)
}

/// Where a value which starts at `off` of the line ends: `(start, value_end, token_end)`, with `start` and
/// `value_end` without the quotes and `token_end` after the closing quote.
fn value_bounds(line: &[u8], off: usize) -> Result<(usize, usize, usize, u8), PinFixError> {
    if off < line.len() && (line[off] == b'"' || line[off] == b'\'') {
        let quote = line[off];
        let start = off + 1;
        let Some(i) = line[start..].iter().position(|b| *b == quote) else {
            return Err(shape_err("the quoted value is not closed on its line"));
        };
        return Ok((start, start + i, start + i + 1, quote));
    }
    // A plain value ends at white space. A `#` starts a comment only after white space (or at the start, where there
    // is no value): `a@v1#x` is one value, as YAML reads it. v2 stops at every `#`.
    let mut end = off;
    if line.get(off) != Some(&b'#') {
        while end < line.len() && !matches!(line[end], b' ' | b'\t') {
            end += 1;
        }
    }
    Ok((off, end, end, 0))
}

/// `valueOnLine`: a value of the source, plain or quoted, on one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueOnLine<'a> {
    /// The line, without its line break.
    pub line: &'a [u8],
    /// The value.
    pub text: String,
    /// The byte offset in the line of the end of the value, without a closing quote.
    pub value_end: usize,
    /// The end of the value with its closing quote.
    pub token_end: usize,
}

/// `scanValue`: the value which starts at the column (1-based, in characters) of the line that starts at
/// `line_start`. It refuses what an edit could not keep intact: a value which is not closed on its line, or with
/// characters of a flow collection or an escape in it.
pub fn scan_value(src: &[u8], line_start: usize, col: usize) -> Result<ValueOnLine<'_>, PinFixError> {
    let line = line_at(src, line_start);
    let off = column_offset(line, col)?;
    let (start, value_end, token_end, _) = value_bounds(line, off)?;
    let text = String::from_utf8_lossy(&line[start..value_end]).into_owned();
    if text.contains("${{") {
        return Err(shape_err("the value comes from an expression, which is only known when the workflow runs"));
    }
    if text.contains(['\\', '{', '}', '[', ']', ',']) {
        return Err(shape_err(format!("the value {} is not a plain value", go_quote(&text))));
    }
    Ok(ValueOnLine { line, text, value_end, token_end })
}

/// `usesValueOnLine`: a `uses:` value found in the source, plain or quoted, on one line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsesValueOnLine<'a> {
    /// The line, without its line break.
    pub line: &'a [u8],
    /// The value.
    pub spec: String,
    /// The byte offsets of the value in the line, without the quotes.
    pub value_start: usize,
    pub value_end: usize,
    /// The end of the value with its closing quote.
    pub token_end: usize,
    /// The quote character, or 0.
    pub quote: u8,
}

/// `scanUsesValue`: the `uses:` value which starts at the column (1-based, in characters) of the line that starts at
/// `line_start`. It refuses what an edit could not keep intact: a value which is not plain or closed on its line, or
/// with characters of a flow collection or an escape in it.
pub fn scan_uses_value(src: &[u8], line_start: usize, col: usize) -> Result<UsesValueOnLine<'_>, PinFixError> {
    let line = line_at(src, line_start);
    let off = column_offset(line, col)?;
    let (value_start, value_end, token_end, quote) = value_bounds(line, off)?;
    let spec = String::from_utf8_lossy(&line[value_start..value_end]).into_owned();
    if spec.contains(['\\', '{', '}', '[', ']', ',']) {
        return Err(shape_err(format!("the value {} is not a plain action reference", go_quote(&spec))));
    }
    Ok(UsesValueOnLine { line, spec, value_start, value_end, token_end, quote })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_starts_of_lines() {
        assert_eq!(line_starts(b""), vec![0]);
        assert_eq!(line_starts(b"a\nbc\r\n\n"), vec![0, 2, 6, 7]);
    }

    #[test]
    fn rune_widths() {
        assert_eq!(rune_width(b""), 0);
        assert_eq!(rune_width(b"a"), 1);
        assert_eq!(rune_width("é".as_bytes()), 2);
        assert_eq!(rune_width("日".as_bytes()), 3);
        assert_eq!(rune_width("😀".as_bytes()), 4);
        assert_eq!(rune_width(b"\xff\xfe"), 1);
        assert_eq!(rune_width(b"\xc3"), 1, "a truncated sequence");
    }

    #[test]
    fn scan_values() {
        let src =
            "a: x\n  container: alpine:3.19 # c\n  image: \"u:1\"  \r\n  x: 'a\n  y: ${{ e }}\n  z: [a, b]\n  é: v\n";
        let src = src.as_bytes();
        let s = line_starts(src);
        let v = scan_value(src, s[1], 14).unwrap();
        assert_eq!((v.text.as_str(), v.value_end, v.token_end), ("alpine:3.19", 24, 24));
        let v = scan_value(src, s[2], 10).unwrap();
        assert_eq!((v.text.as_str(), v.value_end, v.token_end, v.line), ("u:1", 13, 14, &b"  image: \"u:1\"  "[..]));
        let reason = |r: Result<ValueOnLine<'_>, PinFixError>| r.unwrap_err().to_string();
        assert_eq!(reason(scan_value(src, s[3], 6)), "the quoted value is not closed on its line");
        assert!(reason(scan_value(src, s[4], 6)).contains("expression"));
        assert_eq!(reason(scan_value(src, s[5], 6)), "the value \"[a,\" is not a plain value");
        assert_eq!(reason(scan_value(src, s[0], 99)), "the position of the value is outside its line");
        // The column counts characters
        assert_eq!(scan_value(src, s[6], 6).unwrap().text, "v");
    }

    #[test]
    fn scan_uses_values() {
        let src = b"      - uses: \"a/b@v1\" # v1\n      - uses: a/b@v1\n      - {uses: a/b@v1}\n";
        let s = line_starts(src);
        let v = scan_uses_value(src, s[0], 15).unwrap();
        assert_eq!((v.spec.as_str(), v.value_start, v.value_end, v.token_end, v.quote), ("a/b@v1", 15, 21, 22, b'"'));
        let v = scan_uses_value(src, s[1], 15).unwrap();
        assert_eq!((v.spec.as_str(), v.value_start, v.value_end, v.token_end, v.quote), ("a/b@v1", 14, 20, 20, 0));
        // The braces of an expression
        assert!(scan_uses_value(b"uses: a/b@${{ x }}", 0, 7).is_err());
        assert_eq!(
            scan_uses_value(src, s[2], 16).unwrap_err().to_string(),
            "the value \"a/b@v1}\" is not a plain action reference"
        );
        // A `#` without white space before it is part of a plain value, as YAML reads it
        let v = scan_uses_value(b"uses: o/r@v1#v1 # c", 0, 7).unwrap();
        assert_eq!((v.spec.as_str(), v.value_end, v.token_end), ("o/r@v1#v1", 15, 15));
        let v = scan_uses_value(b"uses: o/r@v1\t# c", 0, 7).unwrap();
        assert_eq!(v.spec, "o/r@v1");
        assert_eq!(scan_value(b"image: a:1#b", 0, 8).unwrap().text, "a:1#b");
    }
}
