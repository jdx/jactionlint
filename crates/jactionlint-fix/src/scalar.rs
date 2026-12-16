//! The helpers fixers use to put text into a YAML file (fix_scalar.go). A fixer must never build YAML by
//! concatenating strings: the same text means something else inside a double quoted scalar (where a backslash starts
//! an escape), a single quoted one (where a quote must be doubled), a plain one (where ": " and " #" end the scalar)
//! and a block scalar (where each line needs the indentation).
//!
//! - [`YamlSite::insert`] renders text which is inserted inside a scalar that already exists.
//! - [`render_yaml_value`] renders a whole new scalar value, plain when that reads back as the same string.
//! - [`SiteIndex::at`] finds out how the scalar at a byte offset of a source is written.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_yaml::{Kind, NodeRef, Style};
use regex::Regex;

use crate::verify::{NodeTable, each_scalar, id, parse_yaml_docs};

/// `YAMLContext`: how a scalar is written in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YamlContext {
    /// A plain scalar of the block style: `key: value`
    Plain,
    /// A plain scalar inside a flow collection: `[a, b]` or `{a: b}`
    FlowPlain,
    SingleQuoted,
    DoubleQuoted,
    /// A literal (`|`) or folded (`>`) block scalar
    BlockScalar,
}

impl YamlContext {
    pub fn as_str(self) -> &'static str {
        match self {
            YamlContext::Plain => "plain",
            YamlContext::FlowPlain => "flow plain",
            YamlContext::SingleQuoted => "single quoted",
            YamlContext::DoubleQuoted => "double quoted",
            YamlContext::BlockScalar => "block scalar",
        }
    }
}

/// `YAMLSite`: a place inside an existing scalar where a fixer inserts text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YamlSite {
    pub context: YamlContext,
    /// The number of spaces in front of each line of the content of a block scalar. Text which has line breaks gets
    /// this indentation after each of them.
    pub indent: usize,
    /// The text is inserted at the start of a plain scalar, which cannot start with an indicator character such as
    /// "-", "&", "*", "!", "|", ">", "%" or "@".
    pub at_start: bool,
    /// The line of the site ends with "\r\n": the lines of an inserted block text then do too.
    pub crlf: bool,
}

impl YamlSite {
    fn new(context: YamlContext) -> YamlSite {
        YamlSite { context, indent: 0, at_start: false, crlf: false }
    }

    /// `Insert`: the text rendered so that it reads back as the same text once it is inserted at the site. None when
    /// the context cannot hold the text: the caller then offers no fix or writes the whole scalar again with
    /// [`render_yaml_value`].
    pub fn insert(&self, text: &str) -> Option<String> {
        match self.context {
            YamlContext::DoubleQuoted => Some(escape_double_quoted(text)),
            YamlContext::SingleQuoted => {
                if text.contains(['\r', '\n']) || has_control(text) {
                    // a line break in a single quoted scalar is folded, and a control character is not allowed
                    return None;
                }
                Some(text.replace('\'', "''"))
            }
            YamlContext::BlockScalar => {
                if has_control_except_line_break(text) {
                    return None;
                }
                let text = text.replace("\r\n", "\n");
                if text.contains('\r') {
                    return None;
                }
                let nl = if self.crlf { "\r\n" } else { "\n" };
                Some(text.replace('\n', &format!("{nl}{}", " ".repeat(self.indent))))
            }
            YamlContext::Plain | YamlContext::FlowPlain => {
                if !plain_insertable(text, self.context == YamlContext::FlowPlain, self.at_start) {
                    return None;
                }
                Some(text.to_string())
            }
        }
    }
}

/// `plainInsertable`: whether the text can be put inside a plain scalar as it is.
pub fn plain_insertable(text: &str, flow: bool, at_start: bool) -> bool {
    if has_control(text) {
        return false;
    }
    if text.contains(" #") || text.contains("\t#") || text.contains(": ") || text.contains(":\t") || text.ends_with(':')
    {
        return false;
    }
    // After a space (or at the start) a "#" begins a comment, and the site may be after one
    if text.starts_with('#') {
        return false;
    }
    if flow && text.contains([',', '[', ']', '{', '}']) {
        return false;
    }
    if at_start
        && let Some(&c) = text.as_bytes().first()
        && (b"-?:,[]{}#&*!|>'\"%@`".contains(&c) || c == b' ' || c == b'\t')
    {
        return false;
    }
    true
}

pub fn has_control(s: &str) -> bool {
    s.chars().any(is_yaml_control)
}

fn has_control_except_line_break(s: &str) -> bool {
    s.chars().any(|r| r != '\n' && r != '\r' && is_yaml_control(r))
}

pub fn is_yaml_control(r: char) -> bool {
    let r = r as u32;
    r < 0x20 || r == 0x7f || (0x80..0xa0).contains(&r) || r == 0xfeff || r == 0x2028 || r == 0x2029
}

/// `escapeDoubleQuoted`: the text escaped for the inside of a double quoted YAML scalar.
pub fn escape_double_quoted(s: &str) -> String {
    let mut b = String::with_capacity(s.len());
    for r in s.chars() {
        match r {
            '"' => b.push_str("\\\""),
            '\\' => b.push_str("\\\\"),
            '\n' => b.push_str("\\n"),
            '\r' => b.push_str("\\r"),
            '\t' => b.push_str("\\t"),
            r if (r as u32) < 0x20 || r as u32 == 0x7f => b.push_str(&format!("\\x{:02x}", r as u32)),
            r if is_yaml_control(r) => b.push_str(&format!("\\u{:04x}", r as u32)),
            r => b.push(r),
        }
    }
    b
}

/// `RenderYAMLValue`: the string as a whole YAML scalar for the value of a mapping entry in the block style: plain
/// when that reads back as the same string, or else in double quotes. It checks with the YAML parser, so "true",
/// "1.0", "null", "a: b", "# x" and the like are quoted.
pub fn render_yaml_value(s: &str) -> String {
    if plain_round_trips(s) { s.to_string() } else { format!("\"{}\"", escape_double_quoted(s)) }
}

/// `yaml11Special`: the plain scalars which YAML 1.1 parsers (which GitHub's workflow parser and many tools are) read
/// as something else than a string: numbers in all their spellings (including "1_000", "0x1f", "1:30" and dates) and
/// the special values.
static YAML11_SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(y|n|yes|no|on|off|true|false|null|~|[-+]?\.(inf|nan)|[-+]?[0-9][0-9_.:eE+-]*|[-+]?0[xob][0-9a-f_]+)$",
    )
    .expect("valid regular expression")
});

fn plain_round_trips(s: &str) -> bool {
    if YAML11_SPECIAL.is_match(s) {
        return false;
    }
    if s.is_empty() || s.trim() != s || has_control(s) {
        return false;
    }
    if !plain_insertable(s, false, true) {
        return false;
    }
    let Ok(doc) = jactionlint_yaml::load_raw(&format!("k: {s}\n")) else { return false };
    let n = &doc.root;
    if n.kind != Kind::Document || n.content.len() != 1 {
        return false;
    }
    let m = &n.content[0];
    if m.kind != Kind::Mapping || m.content.len() != 2 {
        return false;
    }
    let v = &m.content[1];
    v.kind == Kind::Scalar && v.tag == "!!str" && v.value == s && v.style == Style::Plain
}

/// `YAMLSiteAt`: how the scalar which contains the byte offset is written. None when the offset is not inside a
/// scalar, when the source does not parse, or when the context is not one the helpers handle (for instance, a block
/// scalar whose content is empty). Every call parses the whole source: build a [`SiteIndex`] to ask about many
/// offsets of one source.
pub fn yaml_site_at(src: &[u8], off: usize) -> Option<YamlSite> {
    SiteIndex::new(src).at(off)
}

/// `yamlSiteIndex`: answers [`yaml_site_at`] for one source without parsing it again for every question.
#[derive(Debug, Clone)]
pub struct SiteIndex {
    src: Vec<u8>,
    /// The start and the end of the extent of each scalar in document order, which is the order of their offsets,
    /// with its style and whether it is in a flow collection.
    scalars: Vec<ScalarExtent>,
    /// The extents of the nodes which an alias repeats elsewhere: the nodes with an anchor which an alias names.
    shared: Vec<(usize, usize)>,
    ok: bool,
}

#[derive(Debug, Clone)]
struct ScalarExtent {
    start: usize,
    end: usize,
    style: Style,
    in_flow: bool,
}

impl SiteIndex {
    /// `newYAMLSiteIndex`: parses the source. The result answers None for everything when the source does not parse.
    pub fn new(src: &[u8]) -> SiteIndex {
        let mut x = SiteIndex { src: src.to_vec(), scalars: Vec::new(), shared: Vec::new(), ok: false };
        let Ok(docs) = parse_yaml_docs(src) else { return x };
        let Some(t) = NodeTable::new(src, &docs) else { return x };
        x.ok = true;
        let mut nodes: Vec<NodeRef> = Vec::new();
        for d in &docs {
            each_scalar(&d.root, &mut |n| nodes.push(n.clone()));
        }
        x.scalars = nodes
            .iter()
            .map(|n| {
                let (start, end) = t.extent(id(n), id(n));
                ScalarExtent { start, end, style: n.style, in_flow: t.in_flow[&id(n)] }
            })
            .collect();
        let mut aliased: HashSet<&str> = HashSet::new();
        let mut anchored: Vec<&NodeRef> = Vec::new();
        fn walk<'n>(n: &'n NodeRef, aliased: &mut HashSet<&'n str>, anchored: &mut Vec<&'n NodeRef>) {
            if n.kind == Kind::Alias {
                aliased.insert(&n.value);
                return;
            }
            if !n.anchor.is_empty() {
                anchored.push(n);
            }
            for c in &n.content {
                walk(c, aliased, anchored);
            }
        }
        for d in &docs {
            walk(&d.root, &mut aliased, &mut anchored);
        }
        x.shared = anchored
            .into_iter()
            .filter(|n| aliased.contains(n.anchor.as_str()))
            .map(|n| t.extent(id(n), id(n)))
            .collect();
        x
    }

    /// Whether the offset is inside a node which an alias repeats elsewhere (`&name` there and `*name` somewhere
    /// else), so that an edit there changes every place which uses the node. True when the source does not parse.
    /// Not in v2.
    pub fn shared(&self, off: usize) -> bool {
        !self.ok || self.shared.iter().any(|&(start, end)| start <= off && off < end)
    }

    /// `at`.
    pub fn at(&self, off: usize) -> Option<YamlSite> {
        if !self.ok {
            return None;
        }
        // The extent of a scalar ends where the next node starts, so the extents do not overlap and only the last
        // scalar which starts at or before the offset can contain it.
        let i = self.scalars.partition_point(|s| s.start <= off).checked_sub(1)?;
        let best = &self.scalars[i];
        if off < best.start || off >= best.end {
            return None;
        }
        match best.style {
            Style::DoubleQuoted => Some(YamlSite::new(YamlContext::DoubleQuoted)),
            Style::SingleQuoted => Some(YamlSite::new(YamlContext::SingleQuoted)),
            Style::Literal | Style::Folded => {
                let ind = block_scalar_indent(&self.src, best.start)?;
                Some(YamlSite {
                    context: YamlContext::BlockScalar,
                    indent: ind,
                    at_start: false,
                    crlf: line_break_is_crlf(&self.src, off),
                })
            }
            _ => Some(YamlSite {
                context: if best.in_flow { YamlContext::FlowPlain } else { YamlContext::Plain },
                indent: 0,
                at_start: off == best.start,
                crlf: false,
            }),
        }
    }
}

/// `lineBreakIsCRLF`: whether the line break which ends the line of the offset is "\r\n". The offset may be on that
/// break. A last line without a break takes the break of the line before it.
fn line_break_is_crlf(src: &[u8], off: usize) -> bool {
    if let Some(i) = src[off..].iter().position(|&c| c == b'\n') {
        return off + i > 0 && src[off + i - 1] == b'\r';
    }
    if let Some(i) = src[..off].iter().rposition(|&c| c == b'\n')
        && i > 0
    {
        return src[i - 1] == b'\r';
    }
    false
}

/// `blockScalarIndent`: the indentation of the first content line of the block scalar whose indicator is at the
/// offset. None when it has no content line, or no indentation.
fn block_scalar_indent(src: &[u8], indicator: usize) -> Option<usize> {
    let mut i = indicator;
    while i < src.len() && src[i] != b'\n' {
        i += 1;
    }
    while i < src.len() {
        i += 1; // the line break
        let mut j = i;
        while j < src.len() && src[j] == b' ' {
            j += 1;
        }
        if j < src.len() && src[j] != b'\n' && src[j] != b'\r' {
            return if j > i { Some(j - i) } else { None };
        }
        while j < src.len() && src[j] != b'\n' {
            j += 1;
        }
        i = j;
    }
    None
}

#[cfg(test)]
mod tests;
