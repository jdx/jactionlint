//! The port of diagnostic.go: the region of a finding when its rule did not report where it ends.

use jactionlint_core::Error;

use crate::format::source::decode_rune;

/// `sourceLines`: the lines of the source without their line terminators. An empty source has no line.
pub fn source_lines(src: &[u8]) -> Vec<&[u8]> {
    if src.is_empty() {
        return Vec::new();
    }
    src.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect()
}

/// `tokenEndColumn`: the column just after the run of non-space characters which starts at the column in the line,
/// up to the `}}` of an expression. The column is 1-based and counts code points. When there is no character at the
/// column, the column itself is returned.
pub fn token_end_column(line: &[u8], col: usize) -> usize {
    if col == 0 {
        return col;
    }
    let mut i = 0;
    for _ in 1..col {
        if i >= line.len() {
            return col;
        }
        i += decode_rune(&line[i..]).1;
    }
    let mut end = col;
    while i < line.len() {
        let (r, w) = decode_rune(&line[i..]);
        if r == ' ' || r == '\t' {
            break;
        }
        if r == '}' && end > col && line[i..].starts_with(b"}}") {
            break; // the end of a ${{ }} written without a space before it is not part of the token
        }
        i += w;
        end += 1;
    }
    end
}

/// `Error.fillRegion`: sets the end of the region of the finding to the end of the token at its position when the
/// rule did not report it. That token is what the indicator ^~~~ underlines.
pub fn fill_region(e: &mut Error, lines: &[&[u8]]) {
    if e.end_line > 0 && e.end_column > 0 {
        return;
    }
    if e.line == 0 || e.column == 0 {
        return;
    }
    e.end_line = e.line;
    e.end_column = e.column;
    if e.line <= lines.len() {
        e.end_column = token_end_column(lines[e.line - 1], e.column);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_is_filled_from_token() {
        // TestErrorRegionIsFilledFromToken in diagnostic_test.go
        let src =
            "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo 'こんにちは' foo\r\n";
        let lines = source_lines(src.as_bytes());
        for (line, col, end_line, end_column) in [
            (4, 5, 4, 13),
            (4, 14, 4, 27),
            (6, 7, 6, 8),
            (6, 9, 6, 13),
            (6, 19, 6, 26),
            (6, 999, 6, 999),
            (99, 1, 99, 1),
        ] {
            let mut e = Error { line, column: col, ..Default::default() };
            fill_region(&mut e, &lines);
            assert_eq!((e.end_line, e.end_column), (end_line, end_column), "{line}:{col}");
        }
        let mut e = Error { line: 1, column: 1, end_line: 2, end_column: 3, ..Default::default() };
        fill_region(&mut e, &lines);
        assert_eq!((e.end_line, e.end_column), (2, 3), "an explicit region must not be changed");
        let mut e = Error::default();
        fill_region(&mut e, &lines);
        assert_eq!((e.end_line, e.end_column), (0, 0), "an error without position has no region");
        // `${{x}}` ends before `}}`, but a token which starts with `}}` is kept
        assert_eq!(token_end_column(b"a ${{x}} b", 3), 7);
        assert_eq!(token_end_column(b"}}x", 1), 4);
    }

    #[test]
    fn lines_without_terminators() {
        assert!(source_lines(b"").is_empty());
        assert_eq!(source_lines(b"a\r\nb\n"), vec![&b"a"[..], b"b", b""]);
    }
}
