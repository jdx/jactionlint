//! The helpers fixers use to turn a position in the syntax tree into a byte offset of the source and to insert lines
//! in a block-style YAML mapping (fix_source.go). The YAML library does not tell where a node ends, so a fixer looks
//! at the lines of the source instead. A helper returns None when the source has a shape it does not understand
//! (flow style, tabs, anchors, a lone carriage return), and the fixer then reports the problem without a fix rather
//! than guess.

use std::collections::HashSet;
use std::sync::OnceLock;

use jactionlint_core::TextEdit;
use jactionlint_workflow::ast::Job;
use jactionlint_yaml::{Kind, NodeRef, Style};

use crate::verify::parse_yaml_first;

/// `hasUnicodeLineBreak`: the source has NEL, LS or PS, which the YAML parser counts as line breaks and the helpers
/// which split a source into lines do not.
pub fn has_unicode_line_break(src: &[u8]) -> bool {
    let has = |n: &str| src.windows(n.len()).any(|w| w == n.as_bytes());
    has("\u{85}") || has("\u{2028}") || has("\u{2029}")
}

/// `srcLine`: one line of a source file.
#[derive(Debug, Clone, Copy)]
pub struct SrcLine {
    /// The offset of the first byte of the line.
    pub start: usize,
    /// The offset just after the last byte of the line, before its terminator ("\n" or "\r\n").
    pub end: usize,
    /// The offset of the first byte of the next line, or the length of the file.
    pub next: usize,
    /// Whether the terminator is "\r\n".
    pub crlf: bool,
}

/// `lineKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Blank,
    Comment,
    Content,
}

/// `srcDoc`: line based access to the source of a file.
pub struct SrcDoc<'a> {
    pub src: &'a [u8],
    pub lines: Vec<SrcLine>,
    /// The 0-based lines on which a node of the block structure starts. Lines which are not in it continue a node:
    /// the rest of a multi-line scalar, the closing bracket of a flow collection. None when the source does not parse.
    starts: OnceLock<Option<HashSet<usize>>>,
}

/// `jobSite`: where lines can be added to the block-style mapping of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSite {
    /// The indentation of the keys of the job.
    pub body_indent: usize,
    /// The line after which a new key is added: the line of runs-on or name if the job has them in the block style,
    /// or else the line of the key of the job.
    pub after: usize,
}

impl<'a> SrcDoc<'a> {
    /// `newSrcDoc`: the source split into lines. None when the source has a line break other than "\n" and "\r\n",
    /// which the YAML parser counts differently from the helpers.
    pub fn new(src: &'a [u8]) -> Option<SrcDoc<'a>> {
        if has_unicode_line_break(src) {
            return None;
        }
        let mut d = SrcDoc { src, lines: Vec::new(), starts: OnceLock::new() };
        let mut start = 0;
        while start < src.len() {
            let l = match src[start..].iter().position(|&c| c == b'\n') {
                None => SrcLine { start, end: src.len(), next: src.len(), crlf: false },
                Some(i) => {
                    let mut l = SrcLine { start, end: start + i, next: start + i + 1, crlf: false };
                    if l.end > start && src[l.end - 1] == b'\r' {
                        l.end -= 1;
                        l.crlf = true;
                    }
                    l
                }
            };
            if src[l.start..l.end].contains(&b'\r') {
                return None;
            }
            d.lines.push(l);
            start = l.next;
        }
        Some(d)
    }

    /// The text of the line `i` without its terminator. A line which is not UTF-8 is read lossily.
    pub fn text(&self, i: usize) -> std::borrow::Cow<'a, str> {
        let l = self.lines[i];
        String::from_utf8_lossy(&self.src[l.start..l.end])
    }

    /// `eol`: the line terminator to put after the line: the one of the line, or of the file when the line is the
    /// last one and has none.
    pub fn eol(&self, i: usize) -> &'static str {
        let l = self.lines[i];
        if l.next > l.end {
            return if l.crlf { "\r\n" } else { "\n" };
        }
        if self.src.windows(2).any(|w| w == b"\r\n") { "\r\n" } else { "\n" }
    }

    pub fn kind(&self, i: usize) -> LineKind {
        let t = self.text(i);
        let t = t.trim_start_matches([' ', '\t']);
        if t.is_empty() {
            LineKind::Blank
        } else if t.starts_with('#') {
            LineKind::Comment
        } else {
            LineKind::Content
        }
    }

    /// `indent`: the number of the leading spaces of a line, and false for a content line which has a tab after the
    /// spaces: YAML forbids indenting with tabs, so such a line is a part of something the helpers do not
    /// understand, e.g. the text of a block scalar. The line is deeper than a key when its spaces are, whatever
    /// follows them, so callers use the number in the false case to tell that.
    pub fn indent(&self, i: usize) -> (usize, bool) {
        let t = self.text(i);
        let n = t.len() - t.trim_start_matches(' ').len();
        if n < t.len() && t.as_bytes()[n] == b'\t' && self.kind(i) == LineKind::Content {
            return (n, false);
        }
        (n, true)
    }

    /// `keyLine`: the line as a block mapping entry "name:", optionally quoted. It returns the indentation and the text
    /// after the colon without a trailing comment.
    pub fn key_line(&self, i: usize, name: &str) -> Option<(usize, String)> {
        let (indent, ok) = self.indent(i);
        if !ok || self.kind(i) != LineKind::Content {
            return None;
        }
        let full = self.text(i);
        let mut t: &str = &full[indent..];
        if t.starts_with('"') || t.starts_with('\'') {
            let q = &t[..1];
            if !t.starts_with(&format!("{q}{name}{q}")) {
                return None;
            }
            t = &t[name.len() + 2..];
        } else {
            t = t.strip_prefix(name)?;
        }
        t = t.trim_start_matches([' ', '\t']);
        let rest = t.strip_prefix(':')?;
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        let mut rest = rest.trim();
        if rest.starts_with('#') {
            rest = "";
        }
        Some((indent, rest.to_string()))
    }

    /// `blockStarts`: the lines on which a node of the block structure starts, found with the YAML parser. A node
    /// inside a flow collection ("[a, b]", "{a: 1}") does not count: the collection is one node. None when the source
    /// does not parse.
    pub fn block_starts(&self) -> Option<&HashSet<usize>> {
        self.starts
            .get_or_init(|| {
                let root = parse_yaml_first(self.src).ok()?;
                let mut starts = HashSet::new();
                fn walk(n: &NodeRef, starts: &mut HashSet<usize>) {
                    if n.kind != Kind::Document && n.line > 0 {
                        starts.insert(n.line - 1);
                    }
                    if n.style == Style::Flow {
                        return;
                    }
                    for c in &n.content {
                        walk(c, starts);
                    }
                }
                walk(&root.root, &mut starts);
                Some(starts)
            })
            .as_ref()
    }

    /// `entryEnd`: the last content line of the block mapping entry which starts at the line i. The entry has the
    /// indent and the text inline after the colon. Blank and comment lines after the entry are not part of it.
    ///
    /// The entry goes on until the next line on which a node of the block structure starts with no more indentation
    /// than the key. The lines between are the value, whatever they look like. None when the extent cannot be
    /// determined, so that a fixer offers no fix rather than insert a line inside a value.
    pub fn entry_end(&self, i: usize, indent: usize, inline: &str) -> Option<usize> {
        if inline.starts_with('|') || inline.starts_with('>') {
            return None; // the lines which look like comments may belong to the scalar
        }
        let starts = self.block_starts()?;
        if !starts.contains(&i) {
            return None; // the line is not where the parser says the entry starts
        }
        let mut last = i;
        for j in i + 1..self.lines.len() {
            if starts.contains(&j) {
                let (ind, ok) = self.indent(j);
                if !ok && ind <= indent {
                    return None;
                }
                if ind < indent || (ind == indent && !(inline.is_empty() && is_sequence_item(&self.text(j)))) {
                    break;
                }
            }
            if self.kind(j) == LineKind::Content {
                last = j;
            }
        }
        Some(last)
    }

    /// `locateJob`: the block-style mapping of the job in the source. None when the job is written in another style.
    pub fn locate_job(&self, j: &Job) -> Option<JobSite> {
        self.locate_job_without(j, "timeout-minutes")
    }

    /// `locateJobWithout`: [`SrcDoc::locate_job`] for a fix which adds the key `absent` to the job: None when the job
    /// has the key already, because the parser did not see it and the shape is not understood.
    pub fn locate_job_without(&self, j: &Job, absent: &str) -> Option<JobSite> {
        let line = j.id.pos.line;
        if line < 1 || line > self.lines.len() {
            return None;
        }
        let key = line - 1;
        let (key_indent, inline) = self.key_line(key, &j.id.value)?;
        if !inline.is_empty() {
            return None;
        }
        let first = (key + 1..self.lines.len()).find(|&i| self.kind(i) == LineKind::Content)?;
        let (body_indent, ok) = self.indent(first);
        if !ok || body_indent <= key_indent {
            return None;
        }
        if !looks_like_key(&self.text(first)[body_indent..]) {
            return None;
        }

        let mut site = JobSite { body_indent, after: key };
        let (mut runs_on, mut name) = (None, None);
        for i in first..self.lines.len() {
            if self.kind(i) != LineKind::Content {
                continue;
            }
            let (ind, ok) = self.indent(i);
            if !ok && ind <= body_indent {
                return None;
            }
            if ind <= key_indent {
                break;
            }
            if ind != body_indent {
                if ind < body_indent {
                    return None;
                }
                continue;
            }
            if self.key_line(i, absent).is_some() {
                return None;
            }
            if self.text(i)[ind..].starts_with("<<") {
                return None;
            }
            if runs_on.is_none() && self.key_line(i, "runs-on").is_some() {
                runs_on = Some(i);
            }
            if name.is_none() && self.key_line(i, "name").is_some() {
                name = Some(i);
            }
        }
        for (line, key) in [(runs_on, "runs-on"), (name, "name")] {
            let Some(line) = line else { continue };
            let Some((ind, inline)) = self.key_line(line, key) else { continue };
            if let Some(end) = self.entry_end(line, ind, &inline) {
                site.after = end;
                return Some(site);
            }
        }
        Some(site)
    }

    /// `insertAfterLine`: the edit which adds the lines (without terminators) after the line i.
    pub fn insert_after_line(&self, i: usize, lines: &[String]) -> TextEdit {
        let eol = self.eol(i);
        let mut b = String::new();
        for l in lines {
            b.push_str(eol);
            b.push_str(l);
        }
        let at = self.lines[i].end;
        TextEdit { start: at, end: at, new_text: b }
    }

    /// `topLevelKey`: the line of a key of the root mapping of the workflow, with its indentation and its inline text.
    pub fn top_level_key(&self, name: &str) -> Option<(usize, usize, String)> {
        let mut root: Option<usize> = None;
        for i in 0..self.lines.len() {
            if self.kind(i) != LineKind::Content {
                continue;
            }
            let t = self.text(i);
            if t.starts_with("---") || t.starts_with('%') {
                continue;
            }
            let (ind, ok_ind) = self.indent(i);
            if !ok_ind {
                if root.is_none_or(|r| ind <= r) {
                    return None;
                }
                continue;
            }
            let r = *root.get_or_insert(ind);
            if ind != r {
                continue;
            }
            if let Some((ind, inline)) = self.key_line(i, name) {
                return Some((i, ind, inline));
            }
        }
        None
    }

    /// `indentUnit`: how many spaces one level of nesting is, guessed from the keys of "jobs:".
    pub fn indent_unit(&self) -> usize {
        let Some((line, indent, inline)) = self.top_level_key("jobs") else { return 2 };
        if !inline.is_empty() {
            return 2;
        }
        for i in line + 1..self.lines.len() {
            if self.kind(i) != LineKind::Content {
                continue;
            }
            let (ind, ok) = self.indent(i);
            if ok && ind > indent && ind - indent <= 8 {
                return ind - indent;
            }
            break;
        }
        2
    }
}

/// `isSequenceItem`: the line is an item of a block sequence ("- x" or "-").
pub fn is_sequence_item(line: &str) -> bool {
    let t = line.trim_start_matches([' ', '\t']);
    t == "-" || t.starts_with("- ") || t.starts_with("-\t")
}

/// `looksLikeKey`: the text starts a block mapping entry: a plain or quoted key followed by a colon and a space or
/// the end of the line. It is not a YAML parser; it only rules out the scalars, sequences, flow collections, aliases
/// and the like that would make an insertion wrong.
pub fn looks_like_key(t: &str) -> bool {
    let b = t.as_bytes();
    let Some(&c) = b.first() else { return false };
    match c {
        b'{' | b'[' | b'-' | b'*' | b'&' | b'!' | b'<' | b'|' | b'>' | b'%' | b'@' | b'`' | b'#' | b',' | b']'
        | b'}' | b'?' | b':' => false,
        b'"' | b'\'' => {
            let q = c;
            let mut i = 1;
            while i < b.len() {
                let escaped = b[i] == b'\\' && q == b'"';
                let doubled = b[i] == q && q == b'\'' && i + 1 < b.len() && b[i + 1] == b'\'';
                if escaped || doubled {
                    i += 1;
                } else if b[i] == q {
                    let rest = t[i + 1..].trim_start_matches([' ', '\t']).as_bytes();
                    return rest.first() == Some(&b':') && (rest.len() == 1 || rest[1] == b' ' || rest[1] == b'\t');
                }
                i += 1;
            }
            false
        }
        _ => {
            for i in 0..b.len() {
                if b[i] == b':' && (i + 1 == b.len() || b[i + 1] == b' ' || b[i + 1] == b'\t') {
                    return true;
                }
                if b[i] == b'#' && i > 0 && (b[i - 1] == b' ' || b[i - 1] == b'\t') {
                    return false;
                }
            }
            false
        }
    }
}
