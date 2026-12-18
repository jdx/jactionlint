//! The comments of a YAML source by line (comments.go). The YAML layer does not tell where a comment is, so the
//! index is built by scanning the source. It understands what is not a comment: `#` inside quoted scalars, block
//! scalars (`|` and `>`) and plain scalars (`a#b`).
//!
//! Known limit, as in v2: a continuation line of a multi-line plain scalar that starts with a quote is read as the
//! start of a quoted scalar.

/// One YAML comment of a source (`Comment`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// 1-based line.
    pub line: usize,
    /// 1-based column of the `#`, in characters.
    pub column: usize,
    /// The comment without the leading `#` and the white space around it.
    pub text: String,
    /// The comment follows YAML content on its line (`key: value # comment`).
    pub inline: bool,
}

/// The comments of a source, by line (`CommentIndex`). There is at most one comment per line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentIndex {
    comments: Vec<Comment>,
}

impl CommentIndex {
    /// `NewCommentIndex`: scans the source for comments.
    pub fn new(src: &str) -> CommentIndex {
        let mut idx = CommentIndex::default();
        if !src.contains('#') {
            return idx;
        }
        let mut s = Scanner::default();
        for (i, line) in src.split('\n').enumerate() {
            s.scan_line(&mut idx, i + 1, line.strip_suffix('\r').unwrap_or(line));
        }
        idx
    }

    /// Every comment, in the order of the source.
    pub fn all(&self) -> &[Comment] {
        &self.comments
    }

    /// The comment on the line, inline or not.
    pub fn at(&self, line: usize) -> Option<&Comment> {
        let i = self.comments.partition_point(|c| c.line < line);
        self.comments.get(i).filter(|c| c.line == line)
    }

    /// The comment which follows content on the line.
    pub fn inline(&self, line: usize) -> Option<&Comment> {
        self.at(line).filter(|c| c.inline)
    }

    /// The comments on the lines directly above the line, up to the first blank line or line of content.
    pub fn before(&self, line: usize) -> &[Comment] {
        let mut n = 0;
        let mut l = line;
        while l > 1 {
            l -= 1;
            match self.at(l) {
                Some(c) if !c.inline => n += 1,
                _ => break,
            }
        }
        if n == 0 { &[] } else { self.between(line - n, line - 1) }
    }

    /// The comments on the lines directly below the line, up to the first blank line or line of content.
    pub fn after(&self, line: usize) -> &[Comment] {
        let mut n = 0;
        while let Some(c) = self.at(line + n + 1) {
            if c.inline {
                break;
            }
            n += 1;
        }
        if n == 0 { &[] } else { self.between(line + 1, line + n) }
    }

    /// Whether the line is explained by a comment: one trailing the line or a block directly above it.
    pub fn documented(&self, line: usize) -> bool {
        self.inline(line).is_some() || !self.before(line).is_empty()
    }

    fn between(&self, from: usize, to: usize) -> &[Comment] {
        let i = self.comments.partition_point(|c| c.line < from);
        let j = self.comments.partition_point(|c| c.line <= to);
        &self.comments[i..j]
    }
}

/// The state carried from one line to the next (`commentScanner`).
#[derive(Default)]
struct Scanner {
    /// The quote of a quoted scalar which continues on the next line.
    quote: Option<u8>,
    /// The lines belong to a block scalar, indented deeper than `block_parent`.
    in_block: bool,
    block_parent: usize,
}

fn is_space(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

impl Scanner {
    fn scan_line(&mut self, idx: &mut CommentIndex, line_no: usize, line: &str) {
        let b = line.as_bytes();
        let mut i = 0;

        if self.in_block {
            let ind = indent_of(line);
            if ind == line.len() || ind > self.block_parent {
                return; // blank or content of the scalar
            }
            self.in_block = false;
        }

        let add = |idx: &mut CommentIndex, at: usize, inline: bool| {
            idx.comments.push(Comment {
                line: line_no,
                column: line[..at].chars().count() + 1,
                text: line[at + 1..].trim().to_string(),
                inline,
            });
        };

        if let Some(q) = self.quote {
            i = self.skip_quoted(b, 0, q);
            if self.quote.is_some() {
                return;
            }
        }

        // token_start is true where a new node can begin; only there a quote starts a quoted scalar and "|" or ">"
        // a block scalar.
        let mut token_start = i == 0;
        let mut content = i > 0;
        let mut entry_col = indent_of(line);
        let mut tok_col = entry_col;
        while i < b.len() {
            let c = b[i];
            if is_space(c) {
                i += 1;
                continue;
            }
            if c == b'#' {
                if i == 0 || is_space(b[i - 1]) {
                    add(idx, i, content);
                    return;
                }
                token_start = false;
            } else if (c == b'"' || c == b'\'') && token_start {
                tok_col = i;
                content = true;
                self.quote = Some(c);
                i = self.skip_quoted(b, i + 1, c);
                if self.quote.is_some() {
                    return;
                }
                token_start = false;
                continue;
            } else if (c == b'|' || c == b'>') && token_start {
                // Block scalar header. Only an indentation/chomping indicator and a comment may follow.
                let rest = line[i + 1..].trim_start_matches(|ch: char| ch == '+' || ch == '-' || ch.is_ascii_digit());
                let t = rest.trim_start_matches([' ', '\t']);
                if t.is_empty() || t.starts_with('#') {
                    if !t.is_empty() && t.len() < rest.len() {
                        add(idx, line.len() - t.len(), true);
                    }
                    self.in_block = true;
                    self.block_parent = entry_col;
                    return;
                }
                content = true;
                token_start = false;
            } else if (c == b'-' || c == b'?') && token_start && (i + 1 == b.len() || is_space(b[i + 1])) {
                entry_col = i;
                content = true;
            } else if (c == b'-' && i == 0 && line.starts_with("---"))
                || (c == b'.' && i == 0 && line.starts_with("..."))
            {
                i += 2;
                token_start = true;
                content = true;
            } else if c == b':' && (i + 1 == b.len() || is_space(b[i + 1]) || b",]}".contains(&b[i + 1])) {
                entry_col = tok_col;
                token_start = true;
                content = true;
            } else if c == b'[' || c == b'{' || c == b',' {
                token_start = true;
                content = true;
            } else if (c == b'&' || c == b'!' || c == b'*') && token_start {
                // Anchor, tag or alias: a token of its own. A node may still follow an anchor or a tag.
                while i + 1 < b.len() && !is_space(b[i + 1]) {
                    i += 1;
                }
                content = true;
            } else {
                if token_start {
                    tok_col = i;
                }
                content = true;
                token_start = false;
            }
            i += 1;
        }
    }

    /// The index after the closing quote at or after `from`. When the quote is not closed on the line, it is kept
    /// in `quote` and the length of the line is returned.
    fn skip_quoted(&mut self, b: &[u8], from: usize, q: u8) -> usize {
        let mut i = from;
        while i < b.len() {
            if q == b'"' && b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == q {
                if q == b'\'' && i + 1 < b.len() && b[i + 1] == b'\'' {
                    i += 2; // escaped quote
                    continue;
                }
                self.quote = None;
                return i + 1;
            }
            i += 1;
        }
        self.quote = Some(q);
        b.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(src: &str) -> Vec<String> {
        CommentIndex::new(src)
            .all()
            .iter()
            .map(|c| format!("{}:{}:{}:{}", c.line, c.column, if c.inline { "inline" } else { "own" }, c.text))
            .collect()
    }

    #[test]
    fn placement() {
        let tests: &[(&str, &[&str])] = &[
            ("a: 1\nb: 2\n", &[]),
            ("# above\na: 1\n", &["1:1:own:above"]),
            ("a:\n  # above b\n  b: 1\n", &["2:3:own:above b"]),
            ("a: 1 # trailing\n", &["1:6:inline:trailing"]),
            ("a: # trailing\n  b: 1\n", &["1:4:inline:trailing"]),
            ("- # c\n  a: 1\n", &["1:3:inline:c"]),
            ("a: b#c\nd: e #f\n", &["2:6:inline:f"]),
            ("a: #c\n", &["1:4:inline:c"]),
            ("s:\n  - a\n  # between\n  - b\n", &["3:3:own:between"]),
            ("s:\n  - a # one\n  - b # two\n", &["2:7:inline:one", "3:7:inline:two"]),
            ("e: {A: 1, # in flow\n  B: 2} # after\n", &["1:11:inline:in flow", "2:9:inline:after"]),
            ("e: [a,\n  # own line\n  b]\n", &["2:3:own:own line"]),
            ("e: {A: x#y, B: 'z # w'}\n", &[]),
            ("a: &anc # on anchor\n  b: 1\n", &["1:9:inline:on anchor"]),
            ("- &x # c\n  a: 1\n", &["1:6:inline:c"]),
            ("a: !!str # c\n", &["1:10:inline:c"]),
            ("a: \"x # y\" # z\n", &["1:12:inline:z"]),
            ("a: 'it''s # not' # yes\n", &["1:18:inline:yes"]),
            ("a: \"q\\\" # not\" # yes\n", &["1:16:inline:yes"]),
            ("a: \"one\n  # not a comment\n  two\" # yes\n", &["3:8:inline:yes"]),
            ("a: say \"hi # there\"\n", &["1:12:inline:there\""]),
            ("r: |\n  echo # no\n  # no\nb: 1 # yes\n", &["4:6:inline:yes"]),
            ("r: | # header\n  echo # no\n", &["1:6:inline:header"]),
            ("r: |-2 # h\n    x # no\n", &["1:8:inline:h"]),
            ("- run: >\n    x # no\n  # after\n", &["3:3:own:after"]),
            ("- |\n  x # no\n# after\n", &["3:1:own:after"]),
            ("r: |\n  a\n\n  # inside\n  b\n# out\n", &["6:1:own:out"]),
            ("--- # doc\na: 1\n", &["1:5:inline:doc"]),
            ("# a\r\nb: 1 # c\r\n", &["1:1:own:a", "2:6:inline:c"]),
            ("k: \"é\" # c\n", &["1:8:inline:c"]),
            ("#\na: 1 #\n", &["1:1:own:", "2:6:inline:"]),
            ("a: 1\n# end", &["2:1:own:end"]),
        ];
        for (src, want) in tests {
            assert_eq!(summary(src), *want, "source:\n{src}");
        }
    }

    #[test]
    fn lookups() {
        let src = "# detached\n\n# head 1\n# head 2\npermissions:\n  contents: read # why\n  # above issues\n  issues: write\n  # foot\n\njobs: {}\n";
        let idx = CommentIndex::new(src);
        let texts = |cs: &[Comment]| cs.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("|");
        assert_eq!(texts(idx.before(5)), "head 1|head 2");
        assert_eq!(texts(idx.before(3)), "");
        assert_eq!(texts(idx.before(1)), "");
        assert_eq!(idx.inline(6).map(|c| c.text.as_str()), Some("why"));
        assert!(idx.inline(8).is_none());
        assert_eq!(texts(idx.before(6)), "");
        assert_eq!(texts(idx.before(8)), "above issues");
        assert_eq!(texts(idx.after(8)), "foot");
        assert_eq!(texts(idx.after(6)), "above issues");
        assert_eq!(texts(idx.after(9)), "");
        assert!(idx.documented(5) && idx.documented(6) && idx.documented(8) && !idx.documented(11));
        assert!(!idx.documented(7));
        assert!(idx.at(7).is_some_and(|c| !c.inline));
        assert!(idx.at(0).is_none() && idx.at(1000).is_none());
    }
}
