//! The port of dependabot_fix.go: [`DependabotSource`] maps the positions of a Dependabot configuration to byte
//! offsets so that the rules can build text edits. The syntax tree has no end positions, so every helper verifies the
//! text it is about to edit and gives up (returns `None`) when the source does not look as expected, e.g. when the YAML
//! is written in flow style. A rule then reports the finding without a fix.
//!
//! As in v2, the column of a position (counted in characters) is used as a byte offset into its line: on a line with
//! a character of several bytes before the value the text does not match and the helper gives up.

use jactionlint_core::TextEdit;
use jactionlint_workflow::ast::Pos;
use regex::bytes::Regex;

/// `dependabotSource`: the content of the file and the byte offsets where its lines start.
pub struct DependabotSource {
    src: Vec<u8>,
    starts: Vec<usize>,
}

/// A line of the source (`line`): its content without the line terminator, the offset where the content starts, and
/// the terminator ("\n" or "\r\n"; "\n" for the last line without one, which is what the file most likely uses).
pub struct SrcLine<'a> {
    pub content: &'a [u8],
    pub start: usize,
    pub eol: &'static str,
}

/// What precedes a key or the value of a key on its line (`keyAt`, `keyOfValueAt`).
pub struct KeySite<'a> {
    /// The indent of the key: the indentation, with the "- " of a sequence item.
    pub indent: usize,
    /// The offset of the end of the content of the line.
    pub line_end: usize,
    pub eol: &'static str,
    /// The text after the colon for `key_at`, the text from the value to the end of the line for `key_of_value_at`.
    pub rest: &'a [u8],
}

/// `dependabotKeyPrefix` (`^( *(?:- +)?)$`): what precedes a key in a block mapping: the indentation, optionally with
/// the "- " of a sequence item. A flow mapping ("{ key:") does not match.
fn is_key_prefix(b: &[u8]) -> bool {
    let rest = trim_left(b, b" ");
    match rest.split_first() {
        None => true,
        Some((b'-', tail)) => !tail.is_empty() && tail.iter().all(|&c| c == b' '),
        Some(_) => false,
    }
}

/// `dependabotLineRest` (`^[ \t]*(#.*)?$`): what may follow a value on its line: nothing but a comment.
pub fn is_line_rest(b: &[u8]) -> bool {
    let t = trim_left(b, b" \t");
    t.is_empty() || (t[0] == b'#' && !t.contains(&b'\n'))
}

fn trim_left<'a>(b: &'a [u8], cut: &[u8]) -> &'a [u8] {
    let i = b.iter().position(|c| !cut.contains(c)).unwrap_or(b.len());
    &b[i..]
}

/// `scalarToken`: the length of the scalar written at the start of `text` when it is exactly `value` (in quotes when
/// `quoted` is set) and nothing but a comment follows it.
pub fn scalar_token(text: &[u8], value: &str, quoted: bool) -> Option<usize> {
    let ok = |n: usize| is_line_rest(&text[n..]).then_some(n);
    if quoted {
        for q in ["\"", "'"] {
            if text.starts_with(format!("{q}{value}{q}").as_bytes()) {
                return ok(value.len() + 2);
            }
        }
        return None;
    }
    if text.starts_with(value.as_bytes()) {
        return ok(value.len());
    }
    None
}

impl DependabotSource {
    /// `newDependabotSource`.
    pub fn new(src: &[u8]) -> DependabotSource {
        let mut starts = vec![0];
        starts.extend(src.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1));
        DependabotSource { src: src.to_vec(), starts }
    }

    /// `line`: the 1-based line.
    pub fn line(&self, n: usize) -> Option<SrcLine<'_>> {
        if n < 1 || n > self.starts.len() {
            return None;
        }
        let start = self.starts[n - 1];
        let mut end = if n < self.starts.len() { self.starts[n] - 1 } else { self.src.len() };
        let mut eol = "\n";
        if end > start && self.src[end - 1] == b'\r' {
            end -= 1;
            eol = "\r\n";
        }
        Some(SrcLine { content: &self.src[start..end], start, eol })
    }

    /// The line of the position and the byte offset of its column, when the column is in the line.
    fn at(&self, pos: Pos) -> Option<(SrcLine<'_>, usize)> {
        let l = self.line(pos.line)?;
        if pos.col < 1 || pos.col - 1 > l.content.len() {
            return None;
        }
        Some((l, pos.col - 1))
    }

    /// `keyAt`: checks that the block mapping key `name` (written plain or quoted) starts at `pos`. `rest` is the text
    /// after the colon.
    pub fn key_at(&self, pos: Pos, name: &str) -> Option<KeySite<'_>> {
        let (l, col) = self.at(pos)?;
        let content = l.content;
        // The key starts at pos (a key node), possibly quoted.
        for q in ["", "\"", "'"] {
            let k = format!("{q}{name}{q}");
            if !content[col..].starts_with(k.as_bytes()) {
                continue;
            }
            let prefix = &content[..col];
            if !is_key_prefix(prefix) {
                continue;
            }
            let after = trim_left(&content[col + k.len()..], b" \t");
            if after.first() != Some(&b':') {
                continue;
            }
            return Some(KeySite {
                indent: prefix.len(),
                line_end: l.start + content.len(),
                eol: l.eol,
                rest: &after[1..],
            });
        }
        None
    }

    /// `keyOfValueAt`: like [`key_at`](Self::key_at) for a `pos` which points at the value of the key. `rest` is the
    /// text from the value to the end of the line.
    pub fn key_of_value_at(&self, pos: Pos, name: &str) -> Option<KeySite<'_>> {
        let (l, col) = self.at(pos)?;
        let content = l.content;
        let before = &content[..col];
        let re = Regex::new(&format!(r#"^( *(?:- +)?)(["']?){}(["']?)[ \t]*:[ \t]*$"#, regex::escape(name)))
            .expect("a valid pattern");
        let m = re.captures(before)?;
        if m[2] != m[3] {
            return None;
        }
        Some(KeySite { indent: m[1].len(), line_end: l.start + content.len(), eol: l.eol, rest: &content[col..] })
    }

    /// `replaceScalar`: the edit replacing the scalar value written at `pos` with `repl`, quoted like the original.
    pub fn replace_scalar(&self, pos: Pos, value: &str, quoted: bool, repl: &str) -> Option<TextEdit> {
        let (l, col) = self.at(pos)?;
        let text = &l.content[col..];
        let n = scalar_token(text, value, quoted)?;
        let begin = l.start + col;
        let new_text = if quoted {
            let q = text[0] as char;
            format!("{q}{repl}{q}")
        } else {
            repl.to_string()
        };
        Some(TextEdit { start: begin, end: begin + n, new_text })
    }

    /// `replaceInt`: the edit replacing the integer at `pos` with `n`. The integer must be written as plain decimal
    /// digits so that the edit cannot misread another notation (0o3, 1_0, +3).
    pub fn replace_int(&self, pos: Pos, old: i64, n: i64) -> Option<TextEdit> {
        self.replace_scalar(pos, &old.to_string(), false, &n.to_string())
    }

    /// `insertAfter`: the edit adding lines after the line whose content ends at `line_end`. Each line is indented by
    /// `indent` columns.
    pub fn insert_after(&self, line_end: usize, eol: &str, indent: usize, lines: &[&str]) -> TextEdit {
        let mut b = String::new();
        for l in lines {
            b.push_str(eol);
            b.push_str(&" ".repeat(indent));
            b.push_str(l);
        }
        TextEdit { start: line_end, end: line_end, new_text: b }
    }

    /// `childIndent`: the indent of the first content line after the line `n` whose indent is greater than
    /// `parent_indent`, i.e. how the existing entries of a block mapping are indented, or `None` when the mapping has
    /// no entries on the following lines. Blank and comment lines are skipped.
    pub fn child_indent(&self, n: usize, parent_indent: usize) -> Option<usize> {
        let mut i = n + 1;
        loop {
            let l = self.line(i)?;
            let trimmed = trim_left(l.content, b" ");
            // bytes.TrimSpace: the white space of Unicode, which an invalid byte is not
            if String::from_utf8_lossy(trimmed).trim().is_empty() || trimmed[0] == b'#' {
                i += 1;
                continue;
            }
            let ind = l.content.len() - trimmed.len();
            return (ind > parent_indent).then_some(ind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_prefix_and_line_rest() {
        for (s, want) in [("", true), ("  ", true), ("  - ", true), ("-  ", true), ("  -", false), ("{ ", false)] {
            assert_eq!(is_key_prefix(s.as_bytes()), want, "{s:?}");
        }
        for (s, want) in [("", true), (" \t", true), (" # c", true), ("x", false), (" #a\nb", false)] {
            assert_eq!(is_line_rest(s.as_bytes()), want, "{s:?}");
        }
    }

    #[test]
    fn lines_and_keys() {
        let s = DependabotSource::new(b"a:\r\n  - 'key' : # c\n  - key: \"v\" # x\nlast\r");
        let l = s.line(1).unwrap();
        assert_eq!((l.content, l.start, l.eol), (&b"a:"[..], 0, "\r\n"));
        assert_eq!(s.line(4).unwrap().eol, "\r\n");
        assert!(s.line(5).is_none() && s.line(0).is_none());
        let k = s.key_at(Pos::new(2, 5), "key").unwrap();
        assert_eq!((k.indent, k.rest), (4, &b" # c"[..]));
        assert!(s.key_at(Pos::new(2, 4), "key").is_none());
        let v = s.key_of_value_at(Pos::new(3, 10), "key").unwrap();
        assert_eq!((v.indent, v.rest), (4, &b"\"v\" # x"[..]));
        assert_eq!(scalar_token(v.rest, "v", true), Some(3));
        assert_eq!(scalar_token(v.rest, "v", false), None);
        let e = s.replace_scalar(Pos::new(3, 10), "v", true, "w").unwrap();
        assert_eq!(&e.new_text, "\"w\"");
        assert_eq!(s.child_indent(1, 0), Some(2));
        assert_eq!(s.child_indent(3, 0), None);
    }
}
