//! The lines of the source on which a scalar goes on, for the tools which edit a YAML file line by line.

use saphyr_parser::{Event, Parser, ScalarStyle};

use super::yaml_lines;

/// For each line of the source, counted as the parser counts them (a line ends at `\r\n`, `\r` or `\n`), whether a
/// scalar which starts on an earlier line goes on on it: the content of a block scalar (`|`, `>`) after its header,
/// with the blank lines at its end when it keeps them (`|+`), and the lines after the first of a quoted or plain
/// scalar. Such a line is text of the scalar even when it looks like a comment (`# text`), so a tool which edits the
/// source line by line must keep it with its scalar. The documents are read up to the first syntax error.
pub fn scalar_continuation_lines(src: &str) -> Vec<bool> {
    let lines = yaml_lines(src);
    let mut out = vec![false; lines.len()];
    let mut parser = Parser::new_from_str(src);
    while let Some(Ok((event, span))) = parser.next_event() {
        let Event::Scalar(_, style, ..) = event else { continue };
        // 1-based lines: the scalar starts on `first`, and goes on up to `last`. The span of a block scalar ends at
        // the start of the line after it, past the blank lines at its end.
        let first = span.start.line();
        let mut last = if span.end.col() == 0 { span.end.line().saturating_sub(1) } else { span.end.line() };
        if matches!(style, ScalarStyle::Literal | ScalarStyle::Folded) {
            // The indicators of the header, after the tag and the anchor
            let keep = lines.get(first.wrapping_sub(1)).is_some_and(|l| {
                l.iter()
                    .skip(span.start.col())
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
    }
}
