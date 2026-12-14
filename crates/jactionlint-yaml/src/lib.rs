//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint), with no stability promise: a YAML node tree with the positions, tags and styles that the workflow parser needs.
//!
//! The Go implementation reads every file into a `yaml.Node` tree of go.yaml.in/yaml/v4. This module builds the
//! same tree from the events of `saphyr-parser`, so that the parser and the rules see the same values:
//!
//! - `line` and `column` are 1-based and count characters. A node with an anchor or a tag starts at the anchor or
//!   the tag, as in libyaml.
//! - `tag` is the resolved short tag (`!!str`, `!!int`, `!!bool`, `!!null`, `!!float`, `!!timestamp`, `!!merge`,
//!   `!!seq`, `!!map`) with the rules of yaml.v4 (see [`resolve`]).
//! - An alias is replaced by the node of its anchor, like `resolveAliases` in parse.go does. An alias to an anchor
//!   whose node is not finished (a recursive alias) stays an [`Kind::Alias`] node and is listed in
//!   [`Document::recursive_aliases`].
//! - Only the first document of the stream is read, like `yaml.Unmarshal`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use saphyr_parser::{Event, Parser, ScalarStyle, Span, Tag};

/// The kind of a node, as `yaml.Kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Document,
    Sequence,
    Mapping,
    Scalar,
    Alias,
}

impl Kind {
    /// The name of the kind in the messages of the parser (`nodeKindName` in parse.go).
    pub fn name(self) -> &'static str {
        match self {
            Kind::Document => "document",
            Kind::Sequence => "sequence",
            Kind::Mapping => "mapping",
            Kind::Scalar => "scalar",
            Kind::Alias => "alias",
        }
    }
}

/// The style of a node, as `yaml.Style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
    /// A sequence or a mapping in flow style (`[a, b]`, `{a: b}`).
    Flow,
}

impl Style {
    pub fn is_quoted(self) -> bool {
        matches!(self, Style::SingleQuoted | Style::DoubleQuoted)
    }
}

pub type NodeRef = Rc<Node>;

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: Kind,
    pub style: Style,
    /// The resolved short tag, such as `!!str`. Empty for a document node.
    pub tag: String,
    /// The value of a scalar. Empty for other kinds.
    pub value: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in characters.
    pub column: usize,
    /// The name of the anchor of the node, or empty.
    pub anchor: String,
    /// The children: the root of a document, the elements of a sequence, or the keys and values of a mapping one
    /// after the other.
    pub content: Vec<NodeRef>,
    /// The name of the anchor of an unresolved (recursive) alias.
    pub alias: String,
}

impl Node {
    fn new(kind: Kind, line: usize, column: usize) -> Node {
        Node {
            kind,
            style: Style::Plain,
            tag: String::new(),
            value: String::new(),
            line,
            column,
            anchor: String::new(),
            content: Vec::new(),
            alias: String::new(),
        }
    }

    pub fn is_null(&self) -> bool {
        self.kind == Kind::Scalar && self.tag == "!!null"
    }
}

/// An anchor defined in the document.
#[derive(Debug, Clone)]
pub struct Anchor {
    pub name: String,
    pub line: usize,
    pub column: usize,
    pub used: bool,
}

/// An alias to an anchor whose node contains the alias.
#[derive(Debug, Clone)]
pub struct RecursiveAlias {
    pub line: usize,
    pub column: usize,
    pub anchor: String,
    pub anchor_line: usize,
    pub anchor_column: usize,
}

#[derive(Debug, Clone)]
pub struct Document {
    /// The document node. It has no content when the stream is empty.
    pub root: NodeRef,
    /// The anchors in the order they are defined.
    pub anchors: Vec<Anchor>,
    pub recursive_aliases: Vec<RecursiveAlias>,
}

/// An error of the YAML syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    /// The message as yaml.v4 words it, such as `did not find expected key`.
    pub message: String,
    pub line: usize,
    pub column: usize,
}

/// Splits the source into lines the way the Go parser does (`strings.Split(src, "\n")`).
pub fn source_lines(src: &str) -> Vec<&str> {
    src.split('\n').collect()
}

struct Frame {
    node: Node,
    anchor_id: usize,
}

enum AnchorState {
    InProgress(usize),
    Done(NodeRef, usize),
}

/// Reads the first document of the source.
pub fn load(src: &str) -> Result<Document, YamlError> {
    let lines = source_lines(src);
    let mut parser = Parser::new_from_str(src);
    let mut stack: Vec<Frame> = Vec::new();
    let mut anchors: Vec<Anchor> = Vec::new();
    let mut by_id: HashMap<usize, AnchorState> = HashMap::new();
    let mut recursive_aliases = Vec::new();
    let mut root: Option<Node> = None;
    let mut done = false;

    while !done {
        let (event, span) = match parser.next_event() {
            None => break,
            Some(Ok(e)) => e,
            Some(Err(e)) => {
                let line = e.marker().line();
                let column = e.marker().col() + 1;
                return Err(YamlError { message: error_message(e.info(), &lines, line, column), line, column });
            }
        };
        let (line, column) = position(&span);
        match event {
            Event::StreamStart | Event::Nothing => {}
            Event::StreamEnd => done = true,
            Event::DocumentStart(_) => {
                stack.push(Frame { node: Node::new(Kind::Document, line, column), anchor_id: 0 });
            }
            Event::DocumentEnd => {
                if let Some(f) = stack.pop() {
                    root = Some(f.node);
                }
                // Only the first document is read, like yaml.Unmarshal
                done = true;
            }
            Event::Alias(id) => {
                let node = match by_id.get(&id) {
                    Some(AnchorState::Done(n, i)) => {
                        anchors[*i].used = true;
                        n.clone()
                    }
                    Some(AnchorState::InProgress(i)) => {
                        let a = &mut anchors[*i];
                        a.used = true;
                        recursive_aliases.push(RecursiveAlias {
                            line,
                            column,
                            anchor: a.name.clone(),
                            anchor_line: a.line,
                            anchor_column: a.column,
                        });
                        let mut n = Node::new(Kind::Alias, line, column);
                        n.alias = a.name.clone();
                        Rc::new(n)
                    }
                    None => {
                        let name = name_after(&lines, line, column, '*');
                        return Err(YamlError { message: format!("unknown anchor '{name}' referenced"), line, column });
                    }
                };
                push_child(&mut stack, node);
            }
            Event::Scalar(value, style, anchor_id, tag) => {
                let (line, column) = if value.is_empty() && anchor_id == 0 && tag.is_none() && span.start == span.end {
                    empty_scalar_position(&stack, &lines, line, column)
                } else {
                    (line, column)
                };
                let mut n = Node::new(Kind::Scalar, line, column);
                n.style = match style {
                    ScalarStyle::Plain => Style::Plain,
                    ScalarStyle::SingleQuoted => Style::SingleQuoted,
                    ScalarStyle::DoubleQuoted => Style::DoubleQuoted,
                    ScalarStyle::Literal => Style::Literal,
                    ScalarStyle::Folded => Style::Folded,
                };
                n.value = value.into_owned();
                n.tag = match tag {
                    Some(t) => short_tag(&t),
                    None if n.style != Style::Plain => "!!str".to_string(),
                    None => resolve(&n.value).to_string(),
                };
                if anchor_id > 0 {
                    n.anchor = anchor_name(&lines, line, column);
                    let i = anchors.len();
                    anchors.push(Anchor { name: n.anchor.clone(), line, column, used: false });
                    let rc = Rc::new(n);
                    by_id.insert(anchor_id, AnchorState::Done(rc.clone(), i));
                    push_child(&mut stack, rc);
                } else {
                    push_child(&mut stack, Rc::new(n));
                }
            }
            Event::SequenceStart(anchor_id, tag) => {
                start_collection(
                    &mut stack,
                    &mut anchors,
                    &mut by_id,
                    &lines,
                    Kind::Sequence,
                    line,
                    column,
                    anchor_id,
                    tag,
                    "!!seq",
                );
            }
            Event::MappingStart(anchor_id, tag) => {
                start_collection(
                    &mut stack,
                    &mut anchors,
                    &mut by_id,
                    &lines,
                    Kind::Mapping,
                    line,
                    column,
                    anchor_id,
                    tag,
                    "!!map",
                );
            }
            Event::SequenceEnd | Event::MappingEnd => {
                let f = stack.pop().expect("collection end without start");
                let id = f.anchor_id;
                let rc = Rc::new(f.node);
                if id > 0
                    && let Some(AnchorState::InProgress(i)) = by_id.get(&id)
                {
                    let i = *i;
                    by_id.insert(id, AnchorState::Done(rc.clone(), i));
                }
                push_child(&mut stack, rc);
            }
        }
    }

    let root = root.or_else(|| stack.into_iter().next().map(|f| f.node));
    let root = root.unwrap_or_else(|| Node::new(Kind::Document, 1, 1));
    Ok(Document { root: Rc::new(root), anchors, recursive_aliases })
}

#[allow(clippy::too_many_arguments)]
fn start_collection(
    stack: &mut Vec<Frame>,
    anchors: &mut Vec<Anchor>,
    by_id: &mut HashMap<usize, AnchorState>,
    lines: &[&str],
    kind: Kind,
    line: usize,
    column: usize,
    anchor_id: usize,
    tag: Option<Cow<'_, Tag>>,
    default_tag: &str,
) {
    let mut n = Node::new(kind, line, column);
    n.tag = tag.map(|t| short_tag(&t)).unwrap_or_else(|| default_tag.to_string());
    if first_content_char(lines, line, column).is_some_and(|c| c == '[' || c == '{') {
        n.style = Style::Flow;
    }
    if anchor_id > 0 {
        n.anchor = anchor_name(lines, line, column);
        by_id.insert(anchor_id, AnchorState::InProgress(anchors.len()));
        anchors.push(Anchor { name: n.anchor.clone(), line, column, used: false });
    }
    stack.push(Frame { node: n, anchor_id });
}

/// The first character of the node at the position after its anchor and tag.
fn first_content_char(lines: &[&str], line: usize, column: usize) -> Option<char> {
    let text = lines.get(line.checked_sub(1)?)?;
    let mut chars = text.chars().skip(column.saturating_sub(1)).peekable();
    loop {
        match chars.peek()? {
            '&' | '!' => {
                while chars.peek().is_some_and(|c| !c.is_whitespace()) {
                    chars.next();
                }
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            c => return Some(*c),
        }
    }
}

/// The position of an empty scalar which no text makes, such as the value of `key:` or the entry of `- `, as libyaml
/// reports it. saphyr-parser puts such a value at the start of the `:` token, or after the spaces which follow `-`.
/// libyaml puts it at the end of the `:` or `-` token, and in a flow mapping (`{a: }`) at the start of the token
/// after the `:`.
fn empty_scalar_position(stack: &[Frame], lines: &[&str], line: usize, column: usize) -> (usize, usize) {
    let Some(top) = stack.last() else { return (line, column) };
    let chars: Vec<char> = lines.get(line.wrapping_sub(1)).map(|l| l.chars().collect()).unwrap_or_default();
    let at = |i: usize| chars.get(i).copied();
    match top.node.kind {
        // A value: the key is already in the content
        Kind::Mapping if top.node.content.len() % 2 == 1 && at(column - 1) == Some(':') => {
            if top.node.style == Style::Flow {
                next_token_position(lines, line, column + 1)
            } else if stack.iter().any(|f| f.node.style == Style::Flow) {
                // The single pair mapping of a flow sequence (`[a: ]`) keeps the position of the `:`
                (line, column)
            } else {
                (line, column + 1)
            }
        }
        Kind::Sequence if top.node.style != Style::Flow => {
            // `column - 1` is the 0-based index of the position. Go back over the spaces after the `-`
            let mut i = column - 1;
            while i > 0 && matches!(at(i - 1), Some(' ' | '\t')) {
                i -= 1;
            }
            if i > 0 && at(i - 1) == Some('-') { (line, i + 1) } else { (line, column) }
        }
        _ => (line, column),
    }
}

/// The position of the first character from the position which is not a space, a line break or in a comment.
fn next_token_position(lines: &[&str], line: usize, column: usize) -> (usize, usize) {
    let mut col = column;
    for (l, text) in lines.iter().enumerate().skip(line.saturating_sub(1)) {
        for (i, c) in text.chars().enumerate().skip(col - 1) {
            match c {
                ' ' | '\t' | '\r' => {}
                '#' => break,
                _ => return (l + 1, i + 1),
            }
        }
        col = 1;
    }
    (line, column)
}

fn push_child(stack: &mut [Frame], node: NodeRef) {
    if let Some(top) = stack.last_mut() {
        top.node.content.push(node);
    }
}

fn position(span: &Span) -> (usize, usize) {
    (span.start.line(), span.start.col() + 1)
}

fn short_tag(t: &Tag) -> String {
    if t.handle == "tag:yaml.org,2002:" || t.handle == "!!" {
        format!("!!{}", t.suffix)
    } else {
        format!("{}{}", t.handle, t.suffix)
    }
}

/// Turns a message of saphyr-parser into the message of libyaml that yaml.v4 reports. Both describe the problem
/// after the context: "while parsing a block mapping, did not find expected key" is "did not find expected key".
fn error_message(info: &str, lines: &[&str], line: usize, column: usize) -> String {
    let m = info.trim();
    if m.ends_with("found unknown anchor") {
        return format!("unknown anchor '{}' referenced", name_after(lines, line, column, '*'));
    }
    if m.starts_with("while ")
        && let Some(i) = m.find(", ")
    {
        return m[i + 2..].to_string();
    }
    m.to_string()
}

/// Reads the name of an anchor (`&name`) or an alias (`*name`) at the position. A node with an anchor starts at the
/// anchor, or at its tag when the tag comes first.
fn name_after(lines: &[&str], line: usize, column: usize, sigil: char) -> String {
    let Some(text) = lines.get(line.wrapping_sub(1)) else { return String::new() };
    let rest: String = text.chars().skip(column.saturating_sub(1)).collect();
    let rest = rest.as_str();
    let start = match rest.find(sigil) {
        Some(i) => i + sigil.len_utf8(),
        None => return String::new(),
    };
    rest[start..].chars().take_while(|c| !c.is_whitespace() && !matches!(c, ',' | '[' | ']' | '{' | '}')).collect()
}

fn anchor_name(lines: &[&str], line: usize, column: usize) -> String {
    name_after(lines, line, column, '&')
}

/// Resolves the tag of a plain scalar like yaml.v4 does (`resolve` in internal/libyaml/resolver.go).
pub fn resolve(s: &str) -> &'static str {
    let hint = match s.as_bytes().first() {
        None => b'N',
        Some(b'+' | b'-') => b'S',
        Some(b'0'..=b'9') => b'D',
        Some(b'y' | b'Y' | b'n' | b'N' | b't' | b'T' | b'f' | b'F' | b'o' | b'O' | b'~' | b'<') => b'M',
        Some(b'.') => b'.',
        Some(_) => return "!!str",
    };
    match s {
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => return "!!bool",
        "" | "~" | "null" | "Null" | "NULL" => return "!!null",
        ".nan" | ".NaN" | ".NAN" | ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf"
        | "-.INF" | "-0" | "-0.0" => return "!!float",
        "<<" => return "!!merge",
        _ => {}
    }
    match hint {
        b'.' => {
            if go_parse_float(s) {
                return "!!float";
            }
        }
        b'D' | b'S' => {
            if is_timestamp(s) {
                return "!!timestamp";
            }
            let plain = s.replace('_', "");
            if go_parse_int(&plain) {
                return "!!int";
            }
            if is_yaml_style_float(&plain) && go_parse_float(&plain) {
                return "!!float";
            }
        }
        _ => {}
    }
    "!!str"
}

/// `strconv.ParseInt(s, 0, 64)` or `strconv.ParseUint(s, 0, 64)` succeeds.
fn go_parse_int(s: &str) -> bool {
    let (neg, body) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    let (radix, digits) = if let Some(d) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        (16, d)
    } else if let Some(d) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        (8, d)
    } else if let Some(d) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        (2, d)
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..])
    } else {
        (10, body)
    };
    if digits.is_empty() {
        return false;
    }
    match u64::from_str_radix(digits, radix) {
        Ok(v) => !neg || v <= (i64::MAX as u64) + 1,
        Err(_) => false,
    }
}

/// `strconv.ParseFloat(s, 64)` succeeds and the value is not NaN. Go also reads hexadecimal floats, `Inf` and
/// `Infinity`, which are not YAML floats and do not start like one.
fn go_parse_float(s: &str) -> bool {
    let t = s.trim_start_matches(['+', '-']);
    if t.is_empty() || t.chars().any(|c| c.is_alphabetic() && c != 'e' && c != 'E') {
        return false;
    }
    s.parse::<f64>().is_ok_and(|f| !f.is_nan())
}

/// `^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?$`
fn is_yaml_style_float(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - s
    };
    if i < b.len() && b[i] == b'.' {
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    } else {
        if digits(&mut i) == 0 {
            return false;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            digits(&mut i);
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// The timestamps that yaml.v4 resolves: `2006-1-2`, and that date followed by `T`, `t` or a space and a time.
fn is_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let num = |i: &mut usize, min: usize, max: usize| {
        let s = *i;
        while *i < b.len() && b[*i].is_ascii_digit() && *i - s < max {
            *i += 1;
        }
        *i - s >= min
    };
    if !num(&mut i, 4, 4) || b.get(i) != Some(&b'-') {
        return false;
    }
    i += 1;
    if !num(&mut i, 1, 2) || b.get(i) != Some(&b'-') {
        return false;
    }
    i += 1;
    if !num(&mut i, 1, 2) {
        return false;
    }
    if i == b.len() {
        return true;
    }
    if !matches!(b[i], b'T' | b't' | b' ') {
        return false;
    }
    i += 1;
    if !num(&mut i, 1, 2) || b.get(i) != Some(&b':') {
        return false;
    }
    i += 1;
    if !num(&mut i, 1, 2) || b.get(i) != Some(&b':') {
        return false;
    }
    i += 1;
    if !num(&mut i, 1, 2) {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !num(&mut i, 1, 9) {
            return false;
        }
    }
    if i == b.len() {
        // Only the space separated form may have no zone
        return s.contains(' ');
    }
    if b[i] == b'Z' {
        return i + 1 == b.len();
    }
    if matches!(b[i], b'+' | b'-') {
        i += 1;
        if !num(&mut i, 2, 2) || b.get(i) != Some(&b':') {
            return false;
        }
        i += 1;
        return num(&mut i, 2, 2) && i == b.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tags_like_yaml_v4() {
        for (s, tag) in [
            ("", "!!null"),
            ("~", "!!null"),
            ("true", "!!bool"),
            ("yes", "!!str"),
            ("on", "!!str"),
            ("42", "!!int"),
            ("-1", "!!int"),
            ("0x1F", "!!int"),
            ("017", "!!int"),
            ("08", "!!float"),
            ("1_000", "!!int"),
            ("1.5", "!!float"),
            (".5", "!!float"),
            ("1e3", "!!float"),
            (".inf", "!!float"),
            ("2024-01-02", "!!timestamp"),
            ("2024-1-2", "!!timestamp"),
            ("ubuntu-latest", "!!str"),
            ("3.10", "!!float"),
            ("<<", "!!merge"),
            ("1.2.3", "!!str"),
        ] {
            assert_eq!(resolve(s), tag, "{s:?}");
        }
    }

    #[test]
    fn positions_and_styles() {
        let d = load("a: &foo\n  x: 1\nb: *foo\nc: 'q'\nd: |\n  lit\n").unwrap();
        let m = &d.root.content[0];
        assert_eq!(m.kind, Kind::Mapping);
        assert_eq!((m.line, m.column), (1, 1));
        let foo = &m.content[1];
        assert_eq!(foo.anchor, "foo");
        assert_eq!((foo.line, foo.column), (1, 4));
        assert!(Rc::ptr_eq(foo, &m.content[3]));
        assert_eq!(m.content[5].style, Style::SingleQuoted);
        assert_eq!(m.content[5].tag, "!!str");
        assert_eq!(m.content[7].style, Style::Literal);
        assert_eq!(m.content[7].value, "lit\n");
        assert!(d.anchors[0].used);
    }

    #[test]
    fn errors_like_yaml_v4() {
        let e = load("on: push\njobs:\n  - a\n x: 1\n").unwrap_err();
        assert!(!e.message.starts_with("while"), "{e:?}");
        let e = load("a: *nope\n").unwrap_err();
        assert_eq!(e.message, "unknown anchor 'nope' referenced");
        assert_eq!((e.line, e.column), (1, 4));
    }

    #[test]
    fn empty_scalars_like_libyaml() {
        let pos = |src: &str, path: &[usize]| {
            let d = load(src).unwrap();
            let mut n = d.root.content[0].clone();
            for &i in path {
                n = n.content[i].clone();
            }
            assert!(n.is_null(), "{src:?} {n:?}");
            (n.line, n.column)
        };
        // At the end of the `:` or `-`, wherever the comments and spaces after it are
        assert_eq!(pos("a:\n", &[1]), (1, 3));
        assert_eq!(pos("a:   # c\nb: 1\n", &[1]), (1, 3));
        assert_eq!(pos("  '': \n", &[1]), (1, 6));
        assert_eq!(pos("- \n- x\n", &[0]), (1, 2));
        assert_eq!(pos("-\n- x\n", &[0]), (1, 2));
        assert_eq!(pos("x:\n  -\n  - \n", &[1, 1]), (3, 4));
        assert_eq!(pos("x:\n- \n- y\n", &[1, 0]), (2, 2));
        assert_eq!(pos("- a:\n", &[0, 1]), (1, 5));
        // At the token after the `:` in a flow mapping
        assert_eq!(pos("{a: }", &[1]), (1, 5));
        assert_eq!(pos("{a: , b: 1}", &[1]), (1, 5));
        assert_eq!(pos("{a: # c\n }", &[1]), (2, 2));
        assert_eq!(pos("{a}", &[1]), (1, 3));
        assert_eq!(pos("[a: ]", &[0, 1]), (1, 3));
        // An anchor or a tag is the start of the node
        assert_eq!(pos("a: &x\nb: *x\n", &[1]), (1, 4));
    }

    #[test]
    fn recursive_alias() {
        let d = load("a: &x\n  b: *x\n").unwrap();
        assert_eq!(d.recursive_aliases.len(), 1);
        assert_eq!(d.recursive_aliases[0].anchor, "x");
    }
}
