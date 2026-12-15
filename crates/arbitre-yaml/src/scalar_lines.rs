//! The lines of the source on which a scalar goes on, for the tools which edit a YAML file line by line.

use super::libyaml::{EventType, Parser, ScalarStyle};

/// The lines of the source, as the scanner counts them: a line ends at `\r\n`, `\r`, `\n`, NEL, LS or PS.
fn yaml_lines(src: &str) -> Vec<Vec<char>> {
    let mut lines = vec![Vec::new()];
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(Vec::new());
            }
            c => lines.last_mut().expect("starts with a line").push(c),
        }
    }
    lines
}

/// For each line of the source, counted as the scanner counts them (a line ends at `\r\n`, `\r`, `\n`, NEL, LS or
/// PS), whether a scalar which starts on an earlier line goes on on it: the content of a block scalar (`|`, `>`)
/// after its header, with the blank lines at its end when it keeps them (`|+`), and the lines after the first of a
/// quoted or plain scalar. Such a line is text of the scalar even when it looks like a comment (`# text`), so a tool
/// which edits the source line by line must keep it with its scalar. The documents are read up to the first syntax
/// error, and a byte order mark at the start is skipped as [`load`](crate::load) skips it.
pub fn scalar_continuation_lines(src: &str) -> Vec<bool> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let lines = yaml_lines(src);
    let mut out = vec![false; lines.len()];
    let chars: Vec<char> = src.chars().collect();
    let mut parser = Parser::new(&chars);
    while let Ok(event) = parser.parse() {
        match event.typ {
            EventType::StreamEnd => break,
            EventType::Scalar => {}
            _ => continue,
        }
        // 1-based lines: the scalar starts on `first`, after its anchor and tag, which can be on an earlier line, and
        // goes on up to `last`. A block scalar starts at its header and ends at the start of the line after it, past
        // the blank lines at its end.
        let start = event.token_start;
        let first = start.line;
        let mut last = if event.end.column <= 1 { event.end.line.saturating_sub(1) } else { event.end.line };
        if matches!(event.style, ScalarStyle::Literal | ScalarStyle::Folded) {
            // The indicators of the header
            let keep = lines.get(first.wrapping_sub(1)).is_some_and(|l| {
                l.iter()
                    .skip(start.column.saturating_sub(1))
                    .skip_while(|&&c| c != '|' && c != '>')
                    .skip(1)
                    .take_while(|&&c| c == '-' || c == '+' || c.is_ascii_digit())
                    .any(|&c| c == '+')
            });
            if !keep {
                while last > first && lines.get(last - 1).is_some_and(|l| l.iter().all(|c| c.is_whitespace())) {
                    last -= 1;
                }
            }
        }
        // The 0-based lines of the 1-based ones first + 1 ..= last
        for l in out.iter_mut().take(last).skip(first) {
            *l = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(src: &str) -> Vec<usize> {
        scalar_continuation_lines(src).iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i + 1).collect()
    }

    #[test]
    fn continuation_lines() {
        // A block scalar: its content, with a line which looks like a comment, and not the blank lines at its end
        assert_eq!(lines("a:\n  - |-\n    first\n    # second\nb: true\n"), [3, 4]);
        assert_eq!(lines("a: |\n  text\n\n  # c\n\n# real\nb: 1\n"), [2, 3, 4]);
        assert_eq!(lines("a: !!str &x >2\n   text\n\nb: 1\n"), [2]);
        // ... unless it keeps them
        assert_eq!(lines("a: |+\n  text\n\n\nb: 1\n"), [2, 3, 4]);
        assert_eq!(lines("a: !!str &x |2+\n   text\n\nb: 1\n"), [2, 3]);
        assert_eq!(lines("a: |\n  x"), [2]);
        assert_eq!(lines("a: |\nb: 1\n"), Vec::<usize>::new());
        // Quoted and plain scalars on several lines
        assert_eq!(lines("a: \"x\n  # y\"\nb: 1\n"), [2]);
        assert_eq!(lines("a: 'x\r\n\r\n  # y'\r\nb: 1\r\n"), [2, 3]);
        assert_eq!(lines("a: x\n  y\n  z # c\n# d\nb: 1\n"), [2, 3]);
        // Comments are not
        assert_eq!(lines("# a\na: 1 # b\n# c\nb: [\n  # d\n  1]\n"), Vec::<usize>::new());
        // NEL, LS and PS end a line too
        assert_eq!(lines("a: |\u{85}  text\u{2028}  # c\u{2029}b: 1\n"), [2, 3]);
        // The header of a block scalar can be on a line after its tag and anchor, and so can a quoted scalar
        assert_eq!(lines("a: !!str\u{85}  |+\u{85}    x\u{85}\u{85}b: 1\n"), [3, 4]);
        assert_eq!(lines("a: &x !!str # c\n  >-\n    x\n    # y\n\nb: 1\n"), [3, 4]);
        assert_eq!(lines("a: !<tag:a> |+\n  x\n\nb: 1\n"), [2, 3]);
        assert_eq!(lines("a: !!str\n  \"x\n  # y\"\nb: 1\n"), [3]);
    }

    /// A byte order mark at the start is skipped like `load` skips it, so the scalars are those of the tree: a file
    /// which starts with two, of which a caller drops the first, has the lines of the one without.
    #[test]
    fn byte_order_mark() {
        for src in ["\nfoo: |\n  # x\n", "# c\nfoo: |\n  # x\n", "foo: |\n  # x\n"] {
            assert_eq!(lines(&format!("\u{feff}{src}")), lines(src), "{src:?}");
        }
        assert_eq!(lines("\u{feff}\nfoo: |\n  # x\n"), [3]);
        assert_eq!(scalar_continuation_lines("\u{feff}a: |+\n  x\n").len(), 3);
    }
}
