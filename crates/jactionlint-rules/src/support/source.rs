//! The byte offsets of the positions of the syntax tree (source_offsets.go), and the positions of the bytes of the
//! values of strings for the strings whose text cannot be decoded exactly (the parts of expr_scan.go which read the
//! source: `valueOffset`, `valuePosition`, ...).

use jactionlint_core::TextEdit;
use jactionlint_workflow::ast::{Pos, Str};
use jactionlint_workflow::scalar_map::{count_runes, rune_len};

use super::exprs::value_pos;

/// The index of the lines of a source (`sourceIndex`), which converts the positions of the syntax tree (a line and a
/// column counted in code points) into the byte offsets which the edits of a fix use.
///
/// [`SourceIndex::sites`] is the YAML structure of the source (`yamlSiteIndex` of fix_scalar.go), built when it is first
/// asked for.
#[derive(Debug, Clone)]
pub struct SourceIndex {
    pub src: Vec<u8>,
    /// The byte offset of the start of each line.
    pub line_starts: Vec<usize>,
    /// False when the source uses a line break other than "\n" or "\r\n", which the YAML parser counts as a line break
    /// and this index does not, so positions cannot be converted reliably.
    pub valid: bool,
    /// The source has a line break written as "\r\n" anywhere.
    pub crlf: bool,
    sites: std::sync::OnceLock<jactionlint_fix::SiteIndex>,
}

pub use jactionlint_fix::source::has_unicode_line_break;

impl SourceIndex {
    /// `newSourceIndex`.
    pub fn new(src: &[u8]) -> SourceIndex {
        let mut idx = SourceIndex {
            src: src.to_vec(),
            line_starts: vec![0],
            valid: true,
            crlf: false,
            sites: std::sync::OnceLock::new(),
        };
        for (i, &b) in src.iter().enumerate() {
            if b == b'\n' {
                idx.line_starts.push(i + 1);
                if i > 0 && src[i - 1] == b'\r' {
                    idx.crlf = true;
                }
            } else if b == b'\r' && (i + 1 >= src.len() || src[i + 1] != b'\n') {
                idx.valid = false;
            }
        }
        if has_unicode_line_break(src) {
            idx.valid = false;
        }
        idx
    }

    /// `sites`: the YAML structure of the source, which tells how the scalar at an offset is written. It is parsed
    /// once, when it is first needed.
    pub fn sites(&self) -> &jactionlint_fix::SiteIndex {
        self.sites.get_or_init(|| jactionlint_fix::SiteIndex::new(&self.src))
    }

    /// `offset`: the byte offset of a line and a column (both 1-based, the column in code points). `None` when the
    /// position is outside the source.
    pub fn offset(&self, line: usize, col: usize) -> Option<usize> {
        if !self.valid || line < 1 || line > self.line_starts.len() || col < 1 {
            return None;
        }
        let mut off = self.line_starts[line - 1];
        let end = self.line_end(line);
        for _ in 1..col {
            if off >= end {
                return None;
            }
            off += rune_len(&self.src, off);
        }
        Some(off)
    }

    /// `offsetOf`.
    pub fn offset_of(&self, p: Pos) -> Option<usize> {
        self.offset(p.line, p.col)
    }

    /// `lineEnd`: the offset of the end of the line without its line break.
    pub fn line_end(&self, line: usize) -> usize {
        let mut end = self.src.len();
        if line < self.line_starts.len() {
            end = self.line_starts[line] - 1;
        }
        if end > self.line_starts[line - 1] && self.src[end - 1] == b'\r' {
            end -= 1;
        }
        end
    }

    /// `lineStart`: the offset of the first byte of the line.
    pub fn line_start(&self, line: usize) -> usize {
        self.line_starts[line - 1]
    }

    /// `newline`: the line break the source uses, "\r\n" when its first line break is.
    pub fn newline(&self) -> &'static str {
        match self.src.iter().position(|&b| b == b'\n') {
            Some(i) if i > 0 && self.src[i - 1] == b'\r' => "\r\n",
            _ => "\n",
        }
    }

    /// `selfRepositoryEdit`: the edit which changes the "./" at the start of the `uses:` value at the position into
    /// "$/", or `None` when the value is not written that way.
    pub fn self_repository_edit(&self, p: Pos) -> Option<TextEdit> {
        let mut off = self.offset_of(p)?;
        if off < self.src.len() && (self.src[off] == b'"' || self.src[off] == b'\'') {
            off += 1;
        }
        if off + 2 > self.src.len() || self.src[off] != b'.' || self.src[off + 1] != b'/' {
            return None;
        }
        Some(TextEdit { start: off, end: off + 1, new_text: "$".to_string() })
    }

    /// `matches`: the source at the offset starts with the text.
    pub fn matches(&self, off: usize, text: &str) -> bool {
        off + text.len() <= self.src.len() && &self.src[off..off + text.len()] == text.as_bytes()
    }

    /// `lineCol`: converts a byte offset to a 1-based line and a column counted in characters.
    pub fn line_col(&self, off: usize) -> (usize, usize) {
        let line = self.line_starts.partition_point(|&s| s <= off);
        (line, count_runes(&self.src[self.line_starts[line - 1]..off]) + 1)
    }

    /// `valueOffset`: converts a byte offset in the value of the string to a byte offset in the source. The result is
    /// only a guess for strings with escapes or folded lines, so callers must compare the source at the offset with
    /// what they expect to find there.
    pub fn value_offset(&self, s: &Str, off: usize) -> Option<usize> {
        if off > s.value.len() {
            return None;
        }
        if let Some((line, bcol)) = s.value_byte_at(off)
            && line <= self.line_starts.len()
        {
            return Some(self.line_starts[line - 1] + bcol);
        }
        if s.literal && s.indent > 0 {
            let before = &s.value[..off];
            let line = s.pos.line + 1 + before.matches('\n').count();
            if line > self.line_starts.len() {
                return None;
            }
            let last = before.rfind('\n').map_or(0, |i| i + 1);
            return Some(self.line_starts[line - 1] + s.indent + off - last);
        }
        if let Some((base, indent)) = self.folded_block_base(s) {
            return self.walk_folded(s, base, off, Some(indent));
        }
        let mut base = self.offset(s.pos.line, s.pos.col)?;
        if s.quoted {
            base += 1;
        }
        if s.value.as_bytes()[..off].contains(&b'\n') {
            return None;
        }
        if self.multiline(s) {
            return self.walk_folded(s, base, off, None);
        }
        Some(base + off)
    }

    /// `walkFolded`: the source offset of the byte at `off` of the value of a scalar which starts at the source offset
    /// `base`. A line break inside the scalar is folded into one space in the value. `block_indent` is the indentation
    /// of a folded block scalar, whose more indented lines keep their line breaks.
    pub fn walk_folded(&self, s: &Str, base: usize, off: usize, block_indent: Option<usize>) -> Option<usize> {
        let v = s.value.as_bytes();
        let src = &self.src;
        let mut i = base;
        let mut j = 0;
        while j < off {
            if i >= src.len() {
                return None;
            }
            let c = src[i];
            if c == b'\r' && i + 1 < src.len() && src[i + 1] == b'\n' {
                i += 1;
            } else if c == v[j] && c != b'\n' {
                i += 1;
                j += 1;
            } else if c == b'\n' && (v[j] == b' ' || (v[j] == b'\n' && block_indent.is_some())) {
                // A line break is folded into a space; in a block scalar a more indented line keeps it.
                i += 1;
                let mut k = 0;
                while i < src.len() && (src[i] == b' ' || src[i] == b'\t') && block_indent.is_none_or(|b| k < b) {
                    i += 1;
                    k += 1;
                }
                j += 1;
            } else {
                return None;
            }
        }
        Some(i)
    }

    /// `foldedBlockBase`: the source offset where the content of a folded block scalar (`>`) starts and its
    /// indentation, or `None` when the string is not one. The header is on the line of the position of the string.
    pub fn folded_block_base(&self, s: &Str) -> Option<(usize, usize)> {
        let hdr = self.offset(s.pos.line, s.pos.col)?;
        if hdr >= self.src.len() || self.src[hdr] != b'>' || s.quoted {
            return None;
        }
        for l in s.pos.line + 1..=self.line_starts.len() {
            let line = &self.src[self.line_starts[l - 1]..self.line_end(l)];
            let n = line.iter().take_while(|&&b| b == b' ').count();
            if n < line.len() {
                return Some((self.line_starts[l - 1] + n, n));
            }
        }
        None
    }

    /// `multiline`: the scalar spans several lines in the source.
    pub fn multiline(&self, s: &Str) -> bool {
        let Some(base) = self.offset(s.pos.line, s.pos.col) else { return false };
        let end = self.line_end(s.pos.line);
        if base > end {
            return false;
        }
        // A scalar that is longer than the rest of its first line continues on the next line.
        let mut n = s.value.len();
        if s.quoted {
            n += 2;
        }
        base + n > end
    }

    /// `valuePosition`: the source position of the byte at `off` of the value of the string. Unlike [`value_pos`] it
    /// follows the line breaks of a scalar which spans several lines.
    pub fn value_position(&self, s: &Str, off: usize) -> (usize, usize) {
        if let Some(p) = s.value_at(off) {
            return p;
        }
        if s.literal && s.indent > 0 {
            return literal_position(s, off);
        }
        if let Some((base, indent)) = self.folded_block_base(s)
            && let Some(o) = self.walk_folded(s, base, off, Some(indent))
        {
            return self.line_col(o);
        }
        if self.multiline(s)
            && let Some(mut base) = self.offset(s.pos.line, s.pos.col)
        {
            if s.quoted {
                base += 1;
            }
            if let Some(o) = self.walk_folded(s, base, off, None) {
                return self.line_col(o);
            }
        }
        value_pos(s, off)
    }
}

/// `valuePosition` without an index (a nil `*sourceIndex` in Go).
pub fn value_position(idx: Option<&SourceIndex>, s: &Str, off: usize) -> (usize, usize) {
    match idx {
        Some(x) => x.value_position(s, off),
        None => match s.value_at(off) {
            Some(p) => p,
            None => value_pos(s, off),
        },
    }
}

/// `literalPosition`: [`value_pos`] for a literal block scalar.
pub fn literal_position(s: &Str, off: usize) -> (usize, usize) {
    let off = off.min(s.value.len());
    let before = &s.value.as_bytes()[..off];
    let n = before.iter().filter(|&&b| b == b'\n').count();
    let last = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    (s.pos.line + 1 + n, s.indent + 1 + count_runes(&before[last..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets() {
        let x = SourceIndex::new("a: é\r\nb: x\n".as_bytes());
        assert!(x.valid && x.crlf);
        assert_eq!(x.newline(), "\r\n");
        assert_eq!(x.offset(1, 4), Some(3));
        assert_eq!(x.offset(1, 5), Some(5));
        assert_eq!(x.offset(1, 6), None);
        assert_eq!(x.line_end(1), 5);
        assert_eq!(x.offset(2, 4), Some(10));
        assert_eq!(x.line_col(10), (2, 4));
        assert!(x.matches(7, "b:"));
        assert!(!SourceIndex::new(b"a\rb").valid);
        assert!(!SourceIndex::new("a\u{2028}b".as_bytes()).valid);
        assert_eq!(SourceIndex::new(b"x\ny").newline(), "\n");
    }

    #[test]
    fn self_repository_edits() {
        let x = SourceIndex::new(b"uses: ./a\nuses: './b'\nuses: o/r@v1\n");
        assert_eq!(x.self_repository_edit(Pos::new(1, 7)), Some(TextEdit { start: 6, end: 7, new_text: "$".into() }));
        assert_eq!(x.self_repository_edit(Pos::new(2, 7)), Some(TextEdit { start: 17, end: 18, new_text: "$".into() }));
        assert_eq!(x.self_repository_edit(Pos::new(3, 7)), None);
    }
}
