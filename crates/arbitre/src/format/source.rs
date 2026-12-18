//! The lines of a source and the columns in them (`lineIndex` and `columnInLine` in error.go), with Go's view of
//! bytes which are not UTF-8: each such byte is one character, U+FFFD.

use std::borrow::Cow;

/// The size of the buffer of `bufio.Scanner`. The text output leaves out a line as long as this.
const MAX_SCAN_TOKEN_SIZE: usize = 64 * 1024;

/// The character at the start of the bytes and its length, as `utf8.DecodeRune`: an invalid byte is U+FFFD of
/// length 1. The bytes must not be empty.
pub fn decode_rune(b: &[u8]) -> (char, usize) {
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

/// The characters of the bytes with their byte offsets, as `for i, r := range string(b)` in Go.
pub fn runes(b: &[u8]) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        if i >= b.len() {
            return None;
        }
        let (c, w) = decode_rune(&b[i..]);
        let at = i;
        i += w;
        Some((at, c))
    })
}

/// The bytes as a string, with U+FFFD for each byte which is not UTF-8, as Go's JSON encoder writes them.
pub fn go_lossy(b: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(b) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(runes(b).map(|(_, c)| c).collect()),
    }
}

/// Finds the lines of a source without scanning it from its start for each (`lineIndex` in error.go).
pub struct LineIndex<'a> {
    pub src: &'a [u8],
    /// The byte offset where each line starts; the text after a trailing line break is a line
    starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(src: &'a [u8]) -> LineIndex<'a> {
        let mut starts = vec![0];
        starts.extend(src.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1));
        LineIndex { src, starts }
    }

    /// The text of the 1-based line without its line break (`getLine` in error.go). A line which does not fit the
    /// buffer of `bufio.Scanner` (64 KiB) is not returned, as the text output would be useless.
    pub fn line(&self, line: usize) -> Option<&'a [u8]> {
        if line < 1 || line > self.starts.len() || self.starts[line - 1] >= self.src.len() {
            return None;
        }
        let b = self.starts[line - 1];
        let end = if line < self.starts.len() { self.starts[line] } else { self.src.len() };
        let mut l = &self.src[b..end];
        l = l.strip_suffix(b"\n").unwrap_or(l);
        l = l.strip_suffix(b"\r").unwrap_or(l);
        if l.len() >= MAX_SCAN_TOKEN_SIZE {
            return None;
        }
        Some(l)
    }

    /// The 1-based line and the 1-based column, in code points, of the byte offset (`lineIndex.position`). A carriage
    /// return before a line feed is not counted, so that the end of a line is the same position with LF and CRLF.
    pub fn position(&self, off: usize) -> (usize, usize) {
        self.position_from(&mut ColumnCursor::default(), off)
    }

    /// [`LineIndex::position`] that goes on from where the cursor stopped when the offset is not before it on its
    /// line, so that offsets in increasing order read each line once and not once per offset.
    pub fn position_from(&self, cur: &mut ColumnCursor, off: usize) -> (usize, usize) {
        let src = self.src;
        let off = off.min(src.len());
        let line = self.starts.partition_point(|&s| s <= off);
        // The characters are read from the start of the line on, so the read up to an earlier offset of the line is
        // the start of the read up to this one: it stopped at the first character which does not start before it
        let (mut i, mut col) =
            if cur.line == line && cur.off <= off { (cur.i, cur.col) } else { (self.starts[line - 1], 1) };
        while i < off {
            let (r, w) = decode_rune(&src[i..]);
            if !(r == '\r' && i + 1 < src.len() && src[i + 1] == b'\n') {
                col += 1;
            }
            i += w;
        }
        *cur = ColumnCursor { line, off, i, col };
        (line, col)
    }
}

/// Where [`LineIndex::position_from`] stopped: the offset it was asked for, on its line, and the character it read up
/// to with its column.
#[derive(Default, Clone, Copy)]
pub struct ColumnCursor {
    /// 0 when nothing was read.
    line: usize,
    off: usize,
    i: usize,
    col: usize,
}

/// The byte offset of the 1-based column of a line, counted in code points (`columnInLine`). `None` when the line
/// is too short for the column; the column just after the last character is valid.
pub fn column_in_line(line: &[u8], col: usize) -> Option<usize> {
    if col < 1 {
        return None;
    }
    let mut n = 1;
    for (i, _) in runes(line) {
        if n == col {
            return Some(i);
        }
        n += 1;
    }
    (n == col).then_some(line.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_like_go() {
        // TestOffsetPosition in format_test.go
        let x = LineIndex::new("ab\r\nこ😀d\nlast".as_bytes());
        for (off, line, col) in [
            (0, 1, 1),
            (1, 1, 2),
            (2, 1, 3),
            (3, 1, 3),
            (4, 2, 1),
            (7, 2, 2),
            (11, 2, 3),
            (12, 2, 4),
            (13, 3, 1),
            (17, 3, 5),
        ] {
            assert_eq!(x.position(off), (line, col), "offset {off}");
        }
    }

    #[test]
    fn position_from_a_cursor_is_position() {
        let mut src = "ab\r\nこ😀d\nlast\r\n".as_bytes().to_vec();
        src.extend_from_slice(b"\xff\xe3\x81z\r\n");
        let x = LineIndex::new(&src);
        // Every pair of offsets, in increasing order or not, also inside a character
        for a in 0..=src.len() {
            for b in 0..=src.len() {
                let mut cur = ColumnCursor::default();
                assert_eq!(x.position_from(&mut cur, a), x.position(a), "offset {a}");
                assert_eq!(x.position_from(&mut cur, b), x.position(b), "offset {b} after {a}");
            }
        }
    }

    #[test]
    fn invalid_bytes_are_one_character_each() {
        assert_eq!(decode_rune(b"\xe3\x81"), ('\u{fffd}', 1));
        assert_eq!(column_in_line(b"\xffab", 2), Some(1));
        assert_eq!(go_lossy(b"a\xe3\x81b"), "a\u{fffd}\u{fffd}b");
    }
}
