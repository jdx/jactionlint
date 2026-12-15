//! The map from a byte offset of the value of a YAML scalar back to the place in the file where the text is written
//! (scalar_map.go). Every rule which reports a finding inside a string (an expression, a line of a script, a secret)
//! goes through it. It follows the YAML rules for the five styles: plain, single quoted (`''` is a quote), double
//! quoted (escapes, `"\<newline>"`), literal blocks (`|`) and folded blocks (`>`), with the folding of line breaks
//! of the flow styles and of the folded blocks.
//!
//! The result is checked against the value the YAML parser produced. When the decoded text differs (a construct this
//! file does not know), the map is not used and callers fall back to their estimate.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use crate::ast::{Pos, Str};

/// The decoded maps of a source, by the position of the string, then by its value. A lookup hashes the position only
/// and compares the values at that position, so finding a map does not copy or hash the string.
type ScalarMaps = HashMap<Pos, Vec<(String, Option<Arc<ScalarMap>>)>>;

/// The text of the file a [`Str`] was parsed from (`scalarSource`). The strings of one file share it through
/// [`Str::src`]; a string which was not parsed from a file has none.
#[derive(Default)]
pub struct ScalarSource {
    /// The lines of the file, without "\n" (a "\r" may end a line).
    lines: Vec<String>,
    /// The maps of the strings decoded so far. Go keys them by the pointer of the string; a string is known here by
    /// its position and its value, which give the same map.
    maps: Mutex<ScalarMaps>,
}

impl ScalarSource {
    /// `newScalarSource`: the lines are the source split at "\n", as the parser splits it.
    pub fn new(src: &str) -> ScalarSource {
        ScalarSource { lines: src.split('\n').map(str::to_string).collect(), maps: Mutex::default() }
    }

    /// `mapOf`: the offset map of the string, or `None` when it cannot be built.
    pub fn map_of(&self, s: &Str) -> Option<Arc<ScalarMap>> {
        let mut maps = self.maps.lock().unwrap_or_else(|e| e.into_inner());
        let at = maps.entry(s.pos).or_default();
        if let Some((_, m)) = at.iter().find(|(v, _)| *v == s.value) {
            return m.clone();
        }
        let m = decode_scalar(&self.lines, s).map(Arc::new);
        at.push((s.value.clone(), m.clone()));
        m
    }

    /// The lines of the source.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }
}

impl fmt::Debug for ScalarSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ScalarSource({} lines)", self.lines.len())
    }
}

/// The source is an index of the file, not a part of the syntax tree: two strings are equal whatever their sources.
impl PartialEq for ScalarSource {
    fn eq(&self, _: &ScalarSource) -> bool {
        true
    }
}

/// A place in the file: a 1-based line and the byte offset in the line (`scalarPt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScalarPt {
    line: usize,
    col: usize,
}

/// For each byte of the value of a scalar and for the end of the value, the place where that byte is written in the
/// file (`scalarMap`). A byte which is made of an escape or of a folded line break is at the start of the escape or at
/// the end of the line.
#[derive(Debug)]
pub struct ScalarMap {
    pts: Vec<ScalarPt>,
}

impl ScalarMap {
    /// `at`: the line and the byte offset in the line of the byte at `off` of the value.
    pub fn at(&self, off: usize) -> (usize, usize) {
        let p = self.pts[off.min(self.pts.len() - 1)];
        (p.line, p.col)
    }
}

impl Str {
    /// `valueAt`: the place in the file of the byte at `off` of the value: a 1-based line and a column counted in code
    /// points. `None` when the string has no known source or its text could not be followed.
    pub fn value_at(&self, off: usize) -> Option<(usize, usize)> {
        let src = self.src.as_ref()?;
        let m = src.map_of(self)?;
        let (line, bcol) = m.at(off);
        let text = &src.lines[line - 1];
        let b = &text.as_bytes()[..bcol.min(text.len())];
        Some((line, count_runes(b) + 1))
    }

    /// `valueByteAt`: like [`Str::value_at`], with the offset in the line in bytes.
    pub fn value_byte_at(&self, off: usize) -> Option<(usize, usize)> {
        let src = self.src.as_ref()?;
        Some(src.map_of(self)?.at(off))
    }

    /// `endPos`: the position just after the string in the file (after the closing quote of a quoted string). `None`
    /// when the place of the string is not known.
    pub fn end_pos(&self) -> Option<Pos> {
        let (line, mut col) = self.value_at(self.value.len())?;
        if self.quoted {
            col += 1;
        }
        Some(Pos::new(line, col))
    }
}

/// The number of characters of the bytes, as `utf8.RuneCount` counts them: an invalid byte is one.
pub fn count_runes(b: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < b.len() {
        i += rune_len(b, i);
        n += 1;
    }
    n
}

/// The length of the character at `i` as `utf8.DecodeRune` reads it: an invalid byte has length 1.
pub fn rune_len(b: &[u8], i: usize) -> usize {
    let max = (b.len() - i).min(4);
    for w in 1..=max {
        if let Ok(s) = std::str::from_utf8(&b[i..i + w])
            && s.chars().next().is_some()
        {
            return w;
        }
    }
    1
}

/// `trimCR`.
pub fn trim_cr(l: &str) -> &str {
    l.strip_suffix('\r').unwrap_or(l)
}

/// `byteColOf`: converts a column counted in code points (1-based) to a byte offset of the line.
pub fn byte_col_of(line: &str, col: usize) -> Option<usize> {
    let b = line.as_bytes();
    let mut i = 0;
    for _ in 1..col {
        if i >= b.len() {
            return None;
        }
        i += rune_len(b, i);
    }
    Some(i)
}

fn decode_scalar(lines: &[String], s: &Str) -> Option<ScalarMap> {
    if s.pos.line < 1 || s.pos.line > lines.len() {
        return None;
    }
    let first = trim_cr(&lines[s.pos.line - 1]);
    let start = byte_col_of(first, s.pos.col)?;
    if start >= first.len() {
        return None;
    }
    let mut d = ScalarDecoder { lines, want: s.value.as_bytes(), out: Vec::new(), pts: Vec::new() };
    match first.as_bytes()[start] {
        c @ (b'|' | b'>') => {
            if !d.block(s, c == b'>', start) {
                return None;
            }
            // The chomping indicator decides how much of the final line breaks are in the value.
            let v = s.value.as_bytes();
            if !(d.out.starts_with(v) || v.starts_with(&d.out)) {
                return None;
            }
            while d.pts.len() <= v.len() {
                let last = *d.pts.last()?;
                d.pts.push(last);
            }
        }
        b'"' => {
            if !d.flow(b'"', s.pos.line, start + 1) || d.out != s.value.as_bytes() {
                return None;
            }
        }
        b'\'' => {
            if !d.flow(b'\'', s.pos.line, start + 1) || d.out != s.value.as_bytes() {
                return None;
            }
        }
        _ => {
            if !d.flow(0, s.pos.line, start) || d.out != s.value.as_bytes() {
                return None;
            }
        }
    }
    Some(ScalarMap { pts: d.pts })
}

/// Decodes the text of a scalar of the file (`scalarDecoder`). For each byte it appends to `out`, it appends the place
/// of the byte to `pts`. The place of the end of the value is appended last.
struct ScalarDecoder<'a> {
    lines: &'a [String],
    want: &'a [u8],
    out: Vec<u8>,
    pts: Vec<ScalarPt>,
}

fn is_blank(s: &str) -> bool {
    s.trim_matches([' ', '\t']).is_empty()
}

/// The escapes of one character of a double quoted scalar (`simpleEscapes`).
fn simple_escape(e: u8) -> Option<char> {
    Some(match e {
        b'0' => '\0',
        b'a' => '\u{7}',
        b'b' => '\u{8}',
        b't' | b'\t' => '\t',
        b'n' => '\n',
        b'v' => '\u{b}',
        b'f' => '\u{c}',
        b'r' => '\r',
        b'e' => '\u{1b}',
        b' ' => ' ',
        b'"' => '"',
        b'/' => '/',
        b'\\' => '\\',
        b'N' => '\u{85}',
        b'_' => '\u{a0}',
        b'L' => '\u{2028}',
        b'P' => '\u{2029}',
        _ => return None,
    })
}

/// A line of a block scalar (`blockLine`).
struct BlockLine<'a> {
    line: usize,
    /// The content without the indentation.
    content: &'a str,
    blank: bool,
    /// Starts with white space: a more indented line of a folded block.
    more: bool,
}

impl ScalarDecoder<'_> {
    fn emit(&mut self, b: u8, line: usize, col: usize) {
        self.out.push(b);
        self.pts.push(ScalarPt { line, col });
    }

    fn emit_rune(&mut self, r: char, line: usize, col: usize) {
        let mut buf = [0; 4];
        for b in r.encode_utf8(&mut buf).bytes() {
            self.emit(b, line, col);
        }
    }

    /// `flow`: decodes a plain (`quote` is 0), single quoted or double quoted scalar which starts at the byte `col` of
    /// the line.
    fn flow(&mut self, quote: u8, line: usize, col: usize) -> bool {
        let (mut l, mut i) = (line, col);
        loop {
            if l > self.lines.len() {
                return false;
            }
            let lines = self.lines;
            let text = trim_cr(&lines[l - 1]).as_bytes();
            let line_out = self.out.len();
            let mut protected = self.out.len(); // bytes at the start of out[protected..] may be trimmed, not before it
            let mut continued = false; // the line ends with a "\" that escapes the line break
            while i < text.len() {
                let c = text[i];
                if quote == 0 && self.out.len() >= self.want.len() {
                    break;
                }
                if quote == b'\'' && c == b'\'' {
                    if i + 1 < text.len() && text[i + 1] == b'\'' {
                        self.emit(b'\'', l, i);
                        protected = self.out.len();
                        i += 2;
                        continue;
                    }
                    self.pts.push(ScalarPt { line: l, col: i });
                    return true;
                } else if quote == b'"' && c == b'"' {
                    self.pts.push(ScalarPt { line: l, col: i });
                    return true;
                } else if quote == b'"' && c == b'\\' {
                    if i + 1 == text.len() {
                        continued = true;
                        i += 1;
                        continue;
                    }
                    let Some(n) = self.escape(text, i, l) else { return false };
                    protected = self.out.len();
                    i += n;
                } else {
                    let w = rune_len(text, i);
                    for k in 0..w {
                        self.emit(text[i + k], l, i); // all the bytes of a character are at its start
                    }
                    i += w;
                }
            }
            if quote == 0 && self.out.len() >= self.want.len() {
                self.pts.push(ScalarPt { line: l, col: i });
                return true;
            }
            if i < text.len() && !continued {
                return false;
            }
            // The line break. The white space before it is dropped, unless an escape wrote it.
            if !continued {
                while self.out.len() > protected
                    && self.out.len() > line_out
                    && matches!(self.out.last(), Some(b' ' | b'\t'))
                {
                    self.out.pop();
                    self.pts.pop();
                }
            }
            let end_col = trim_cr(&lines[l - 1]).trim_end_matches([' ', '\t']).len();
            let mut blanks = 0;
            let mut next = l + 1;
            while next <= lines.len() && is_blank(trim_cr(&lines[next - 1])) {
                blanks += 1;
                next += 1;
            }
            if next > lines.len() {
                return false;
            }
            if continued || blanks > 0 {
                // "\<newline>" joins the lines; blank lines after it are line breaks
                for k in 0..blanks {
                    self.emit(b'\n', l + 1 + k, 0);
                }
            } else {
                self.emit(b' ', l, end_col);
            }
            l = next;
            let nt = trim_cr(&lines[l - 1]).as_bytes();
            i = 0;
            while i < nt.len() && (nt[i] == b' ' || nt[i] == b'\t') {
                i += 1;
            }
        }
    }

    /// `escape`: decodes the escape which starts at `text[i] == '\\'`. It returns the length of the escape.
    fn escape(&mut self, text: &[u8], i: usize, line: usize) -> Option<usize> {
        let e = text[i + 1];
        if let Some(r) = simple_escape(e) {
            self.emit_rune(r, line, i);
            return Some(2);
        }
        let n = match e {
            b'x' => 2,
            b'u' => 4,
            b'U' => 8,
            _ => return None,
        };
        if i + 2 + n > text.len() {
            return None;
        }
        let hex = std::str::from_utf8(&text[i + 2..i + 2 + n]).ok()?;
        // strconv.ParseUint accepts an underscore only with a base prefix, so the digits are all hexadecimal
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(hex, 16).ok()?;
        if v > 0x10ffff {
            return None;
        }
        // utf8.EncodeRune writes U+FFFD for a surrogate
        let r = char::from_u32(v).unwrap_or('\u{fffd}');
        self.emit_rune(r, line, i);
        Some(2 + n)
    }

    /// `block`: decodes a literal or a folded block scalar whose header is at byte `col` of the line of the string.
    fn block(&mut self, s: &Str, folded: bool, col: usize) -> bool {
        let lines = self.lines;
        let header = trim_cr(&lines[s.pos.line - 1]);
        let mut explicit = 0;
        for c in header[col + 1..].chars() {
            if ('1'..='9').contains(&c) {
                explicit = c as usize - '0' as usize;
            }
            if c == ' ' || c == '#' {
                break;
            }
        }
        let mut indent = s.indent;
        if indent == 0 {
            if explicit > 0 {
                return false;
            }
            for l in s.pos.line + 1..=lines.len() {
                let t = trim_cr(&lines[l - 1]);
                if t.trim_matches(' ').is_empty() {
                    continue;
                }
                indent = t.len() - t.trim_start_matches(' ').len();
                break;
            }
        }
        if indent == 0 {
            return false;
        }
        let mut lns: Vec<BlockLine<'_>> = Vec::new();
        for l in s.pos.line + 1..=lines.len() {
            let t = trim_cr(&lines[l - 1]);
            let blank = t.trim_matches(' ').is_empty();
            if !blank && t.len() - t.trim_start_matches(' ').len() < indent {
                break;
            }
            let content = if t.len() > indent { t.get(indent..).unwrap_or("") } else { "" };
            let more = !blank && matches!(content.as_bytes().first(), Some(b' ' | b'\t'));
            lns.push(BlockLine { line: l, content, blank, more });
        }
        // the empty "line" after the final line break of the file is not a line
        if let Some(last) = lns.last()
            && last.line == lines.len()
            && lines[lines.len() - 1].is_empty()
        {
            lns.pop();
        }
        let mut end_pt = ScalarPt { line: s.pos.line, col: header.len() };
        let eol = |b: &BlockLine<'_>| trim_cr(&lines[b.line - 1]).len();
        let write = |d: &mut ScalarDecoder<'_>, b: &BlockLine<'_>| {
            let c = b.content.as_bytes();
            let mut k = 0;
            while k < c.len() {
                let w = rune_len(c, k);
                for j in 0..w {
                    d.emit(c[k + j], b.line, indent + k);
                }
                k += w;
            }
        };
        if !folded {
            for b in &lns {
                write(self, b);
                self.emit(b'\n', b.line, eol(b));
            }
        } else {
            let mut prev: Option<usize> = None; // index of the previous line which has text
            for (i, b) in lns.iter().enumerate() {
                if b.blank {
                    continue;
                }
                match prev {
                    None => {
                        for ln in &lns[..i] {
                            self.emit(b'\n', ln.line, 0);
                        }
                    }
                    Some(p) => {
                        let blanks = i - p - 1;
                        if !lns[p].more && !b.more {
                            if blanks == 0 {
                                self.emit(b' ', lns[p].line, eol(&lns[p]));
                            }
                        } else {
                            self.emit(b'\n', lns[p].line, eol(&lns[p]));
                        }
                        for ln in &lns[p + 1..p + 1 + blanks] {
                            self.emit(b'\n', ln.line, 0);
                        }
                    }
                }
                write(self, b);
                prev = Some(i);
            }
            if let Some(p) = prev {
                self.emit(b'\n', lns[p].line, eol(&lns[p]));
                for ln in &lns[p + 1..] {
                    self.emit(b'\n', ln.line, 0);
                }
            }
        }
        if let Some(last) = lns.last() {
            end_pt = ScalarPt { line: last.line, col: eol(last) };
        }
        self.pts.push(end_pt);
        true
    }
}

#[cfg(test)]
mod tests;
