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
//! - Tabs are accepted and rejected as libyaml does, with its messages (see the `tabs` module).

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use saphyr_parser::{Event, Parser, ScalarStyle, Span, Tag};

mod scalar_lines;
pub use scalar_lines::scalar_continuation_lines;

mod tabs;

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

/// Drops the descendants with a work list: the drop that the compiler writes for a node calls itself once per level,
/// and a document nested 10,000 levels deep, which the YAML reader accepts, overflowed the stack of a worker thread
/// (2 MiB) in a debug build on Windows. A child that is also held elsewhere (an alias, a node kept by a caller) is
/// only released here; its own drop runs when its last holder lets go, and works the same way.
impl Drop for Node {
    fn drop(&mut self) {
        let mut work = std::mem::take(&mut self.content);
        while let Some(child) = work.pop() {
            if let Ok(mut node) = Rc::try_unwrap(child) {
                work.append(&mut node.content);
            }
        }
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

/// Decodes the bytes of a file the way the reader of yaml.v4 does (internal/libyaml/reader.go): a byte order mark
/// selects UTF-16LE or UTF-16BE and is skipped, like the one of UTF-8; without one the input is UTF-8. A byte
/// sequence that does not decode, or a character that YAML does not allow, is an error. The error has no position
/// (line and column 0), as yaml.v4 reports it.
pub fn decode(b: &[u8]) -> Result<String, YamlError> {
    match decode_partial(b) {
        (text, None) => Ok(text),
        (_, Some(bad)) => Err(bad.error),
    }
}

/// Where [`decode_partial`] stopped.
struct BadInput {
    error: YamlError,
    /// The offset of the first byte which does not decode.
    offset: usize,
    utf16: bool,
    /// The length of the byte order mark.
    bom: usize,
}

/// Decodes like [`decode`], and returns the text before the first error with the error.
fn decode_partial(b: &[u8]) -> (String, Option<BadInput>) {
    let mut out = String::with_capacity(b.len());
    let utf16 = match b {
        [0xff, 0xfe, ..] => Some(false),
        [0xfe, 0xff, ..] => Some(true),
        _ => None,
    };
    let bom = match (utf16, b) {
        (Some(_), _) => 2,
        (None, [0xef, 0xbb, 0xbf, ..]) => 3,
        _ => 0,
    };
    let mut i = bom;
    macro_rules! fail {
        ($message:expr) => {{
            let error = YamlError { message: $message, line: 0, column: 0 };
            return (out, Some(BadInput { error, offset: i, utf16: utf16.is_some(), bom }));
        }};
    }
    while i < b.len() {
        let (value, width) = match utf16 {
            None => {
                let octet = b[i];
                let width = match octet {
                    o if o & 0x80 == 0x00 => 1,
                    o if o & 0xe0 == 0xc0 => 2,
                    o if o & 0xf0 == 0xe0 => 3,
                    o if o & 0xf8 == 0xf0 => 4,
                    o => fail!(format!("invalid leading UTF-8 octet (value: {o})")),
                };
                if i + width > b.len() {
                    fail!("incomplete UTF-8 octet sequence".to_string());
                }
                let mut value = u32::from(match width {
                    1 => octet & 0x7f,
                    2 => octet & 0x1f,
                    3 => octet & 0x0f,
                    _ => octet & 0x07,
                });
                for &o in &b[i + 1..i + width] {
                    if o & 0xc0 != 0x80 {
                        fail!(format!("invalid trailing UTF-8 octet (value: {o})"));
                    }
                    value = (value << 6) + u32::from(o & 0x3f);
                }
                let shortest = match width {
                    1 => true,
                    2 => value >= 0x80,
                    3 => value >= 0x800,
                    _ => value >= 0x10000,
                };
                if !shortest {
                    fail!("invalid length of a UTF-8 sequence".to_string());
                }
                if (0xd800..=0xdfff).contains(&value) || value > 0x10ffff {
                    fail!(format!("invalid Unicode character (value: {value})"));
                }
                (value, width)
            }
            Some(big_endian) => {
                let unit = |j: usize| {
                    let (lo, hi) = if big_endian { (b[j + 1], b[j]) } else { (b[j], b[j + 1]) };
                    u32::from(lo) + (u32::from(hi) << 8)
                };
                if i + 2 > b.len() {
                    fail!("incomplete UTF-16 character".to_string());
                }
                let value = unit(i);
                if value & 0xfc00 == 0xdc00 {
                    fail!(format!("unexpected low surrogate area (value: {value})"));
                }
                if value & 0xfc00 == 0xd800 {
                    if i + 4 > b.len() {
                        fail!("incomplete UTF-16 surrogate pair".to_string());
                    }
                    let value2 = unit(i + 2);
                    if value2 & 0xfc00 != 0xdc00 {
                        fail!(format!("expected low surrogate area (value: {value2})"));
                    }
                    (0x10000 + ((value & 0x3ff) << 10) + (value2 & 0x3ff), 4)
                } else {
                    (value, 2)
                }
            }
        };
        // The character set of YAML 1.2, with DEL and the C1 controls that JSON allows in quoted scalars
        let allowed = matches!(value, 0x09 | 0x0a | 0x0d | 0x20..=0x7e | 0x7f..=0x9f | 0xa0..=0xd7ff | 0xe000..=0xfffd | 0x10000..=0x10ffff);
        if !allowed {
            fail!(format!("control characters are not allowed (value: {value})"));
        }
        // The checks above leave only valid scalar values
        out.push(char::from_u32(value).unwrap_or(char::REPLACEMENT_CHARACTER));
        i += width;
    }
    (out, None)
}

/// The lines of the source as the YAML parser counts them, decoded into characters once so that positions can be
/// indexed: a line ends at `\r\n`, `\r` or `\n`. Positions of saphyr-parser count a bare `\r` as a line break too.
fn yaml_lines(src: &str) -> Vec<Vec<char>> {
    let mut lines = vec![Vec::new()];
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\n' => {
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

/// Splits the source into lines the way the Go parser does (`strings.Split(src, "\n")`).
pub fn source_lines(src: &str) -> Vec<&str> {
    src.split('\n').collect()
}

struct Frame {
    node: Node,
    anchor_id: usize,
    /// The number of nodes of the document before this one, see [`MAX_ALIASED_NODES`].
    start: u64,
    /// A mapping which saphyr opens for a `key: value` (or `? key`) entry of a flow sequence. libyaml reads the pair
    /// as an entry of the sequence, which has no `}` of its own.
    implicit_pair: bool,
}

enum AnchorState {
    InProgress(usize),
    /// The node, the index of the anchor, and the number of nodes in the node with its descendants.
    Done(NodeRef, usize, u64),
}

/// How many nodes aliases may add to a document. An alias stands for its whole anchored node, so a few lines which
/// alias aliases of aliases describe a tree of billions of nodes, and each walk of the tree by the checks would take
/// that long ("billion laughs"). Past this many nodes added by aliases the document is an error, with the message of
/// yaml.v3. yaml.v4 has no limit for nodes, so v2 runs out of memory on such a document instead.
pub const MAX_ALIASED_NODES: u64 = 1_000_000;

/// Reads the first document of the source.
pub fn load(src: &str) -> Result<Document, YamlError> {
    load_reading(src, None)
}

/// How many tokens past the one which the parser looks at yaml.v4's scanner has read: its comments need two
/// (`fetchMoreTokens` in internal/libyaml/scanner.go). After the first document, that is the start of the next one.
const SCANNER_LOOKAHEAD_TOKENS: usize = 2;

/// How many characters the scanner makes sure it has at the start of each token (`fetchNextToken`): `---` and `...`
/// are recognized by the character after them.
const SCANNER_LOOKAHEAD: usize = 4;

/// The size of the chunks in which yaml.v4 reads and decodes its input (`input_raw_buffer_size`).
const READ_CHUNK: usize = 512;

/// Decodes the bytes of a file for reading its first document, as yaml.v4 does. Like [`decode`], except for bytes
/// which the parse of the first document never reads: yaml.v4 decodes its input in chunks of 512 bytes as the scanner
/// needs more characters, so an error in a later chunk than the one where the first document ends (or has a syntax
/// error) is not seen. The source returned then ends before the bytes which do not decode.
pub fn decode_first_document(b: &[u8]) -> Result<String, YamlError> {
    let (text, bad) = decode_partial(b);
    let Some(bad) = bad else { return Ok(text) };
    let mut read = 0;
    // The result is the one of the source returned: parsing it again gives the same document or syntax error
    let _ = load_reading(&text, Some(&mut read));
    // The offset of the byte after the last character the scanner needed. Needing one past the text which decodes
    // is needing the bytes which do not.
    let mut offset = bad.bom;
    let mut chars = text.chars();
    for _ in 0..read {
        let Some(c) = chars.next() else { return Err(bad.error) };
        offset += match (bad.utf16, c.len_utf16()) {
            (true, n) => 2 * n,
            (false, _) => c.len_utf8(),
        };
    }
    if bad.offset >= offset.max(1).div_ceil(READ_CHUNK) * READ_CHUNK { Ok(text) } else { Err(bad.error) }
}

/// [`load`], which also sets `read` to the index of the character after the last one which yaml.v4's scanner has
/// needed when it is done with the first document.
fn load_reading(src: &str, read: Option<&mut usize>) -> Result<Document, YamlError> {
    if !src.contains('\t') {
        return load_events(src, read);
    }
    // saphyr-parser treats tabs unlike libyaml: follow libyaml's scanner for them (see the tabs module)
    let scan = tabs::scan(src);
    let text = scan.text.as_deref().unwrap_or(src);
    let Some(tab) = scan.error else { return load_events(text, read) };
    // What saphyr makes of the source up to the tab decides which error yaml.v4 reports first: the parser's, or
    // the scanner's at the tab, which the scanner reaches when it reads ahead of the parser
    let end = text.char_indices().nth(tab.index).map_or(text.len(), |(i, _)| i);
    let result = load_events(&text[..end], None);
    if tab.wins_over(result.as_ref().err().map(|e| (e.line, e.column))) {
        if let Some(r) = read {
            *r = (*r).max(tab.index + SCANNER_LOOKAHEAD);
        }
        let (line, column) = (tab.line, tab.column);
        return Err(YamlError { message: tab.message.to_string(), line, column });
    }
    match result {
        Err(_) => load_events(&text[..end], read),
        // The first document ends before the scanner reaches the tab
        Ok(doc) => Ok(load_events(text, read).unwrap_or(doc)),
    }
}

/// [`load_reading`] with the events of saphyr-parser.
fn load_events(src: &str, mut read: Option<&mut usize>) -> Result<Document, YamlError> {
    let reading = read.is_some();
    let mut mark = |i: usize| {
        if let Some(r) = read.as_deref_mut() {
            *r = (*r).max(i);
        }
    };
    // Positions are in characters, so each line is decoded once and indexed, not rescanned for every node
    let lines = yaml_lines(src);
    let mut parser = Parser::new_from_str(src);
    let mut stack: Vec<Frame> = Vec::new();
    let mut anchors: Vec<Anchor> = Vec::new();
    let mut by_id: HashMap<usize, AnchorState> = HashMap::new();
    let mut recursive_aliases = Vec::new();
    let mut root: Option<Node> = None;
    let mut done = false;
    let mut doc_end: Option<Span> = None;
    // The number of nodes of the document so far, with an alias counted as all the nodes it stands for
    let mut nodes: u64 = 0;
    let mut aliased: u64 = 0;

    while !done {
        let (event, span) = match parser.next_event() {
            None => break,
            Some(Ok(e)) => e,
            Some(Err(e)) => {
                mark(e.marker().index() + SCANNER_LOOKAHEAD);
                let line = e.marker().line();
                let column = e.marker().col() + 1;
                let mut message = error_message(e.info(), &lines, line, column);
                if message == "did not find expected ',' or '}'" && in_implicit_pair(&stack) {
                    // saphyr opens a mapping for a `key: value` pair in a flow sequence; libyaml reads it as an
                    // entry of the sequence, so the sequence is what is left unclosed
                    message = "did not find expected ',' or ']'".to_string();
                }
                return Err(YamlError { message, line, column });
            }
        };
        mark(span.end.index().max(span.start.index() + SCANNER_LOOKAHEAD));
        let (line, column) = position(&span);
        match event {
            Event::StreamStart | Event::Nothing => {}
            Event::StreamEnd => done = true,
            Event::DocumentStart(_) => {
                stack.push(Frame {
                    node: Node::new(Kind::Document, line, column),
                    anchor_id: 0,
                    start: nodes,
                    implicit_pair: false,
                });
            }
            Event::DocumentEnd => {
                if let Some(f) = stack.pop() {
                    root = Some(f.node);
                }
                doc_end = Some(span);
                // Only the first document is read, like yaml.Unmarshal
                done = true;
            }
            Event::Alias(id) => {
                let node = match by_id.get(&id) {
                    Some(AnchorState::Done(n, i, size)) => {
                        anchors[*i].used = true;
                        nodes = nodes.saturating_add(*size);
                        aliased = aliased.saturating_add(*size);
                        if aliased > MAX_ALIASED_NODES {
                            let message = "document contains excessive aliasing".to_string();
                            return Err(YamlError { message, line, column });
                        }
                        n.clone()
                    }
                    Some(AnchorState::InProgress(i)) => {
                        // The placeholder is a node of the anchor's value: a later alias of it stands for it too
                        nodes += 1;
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
                nodes += 1;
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
                    by_id.insert(anchor_id, AnchorState::Done(rc.clone(), i, 1));
                    push_child(&mut stack, rc);
                } else {
                    push_child(&mut stack, Rc::new(n));
                }
            }
            Event::SequenceStart(anchor_id, tag) => {
                nodes += 1;
                start_collection(
                    nodes - 1,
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
                nodes += 1;
                // The mapping of a pair starts at the Key token: zero-width before a key, or the `?` of an explicit
                // one. The `{` of a flow mapping is its own token, also when the mapping is the key of a pair.
                let implicit_pair =
                    stack.last().is_some_and(|f| f.node.kind == Kind::Sequence && f.node.style == Style::Flow)
                        && (span.start.index() == span.end.index()
                            || lines.get(line - 1).and_then(|l| l.get(column - 1)) == Some(&'?'));
                start_collection(
                    nodes - 1,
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
                if let Some(f) = stack.last_mut() {
                    f.implicit_pair = implicit_pair;
                }
            }
            Event::SequenceEnd | Event::MappingEnd => {
                let f = stack.pop().expect("collection end without start");
                let id = f.anchor_id;
                let rc = Rc::new(f.node);
                if id > 0
                    && let Some(AnchorState::InProgress(i)) = by_id.get(&id)
                {
                    let i = *i;
                    by_id.insert(id, AnchorState::Done(rc.clone(), i, nodes - f.start));
                }
                push_child(&mut stack, rc);
            }
        }
    }
    if reading && let Some(end) = doc_end {
        // The scanner of yaml.v4 has read on into the next document by then
        let chars: Vec<char> = src.chars().collect();
        mark(scanned_after(&chars, end.end.index()));
    }

    let root = root.or_else(|| stack.into_iter().next().map(|f| f.node));
    let root = root.unwrap_or_else(|| Node::new(Kind::Document, 1, 1));
    Ok(Document { root: Rc::new(root), anchors, recursive_aliases })
}

#[allow(clippy::too_many_arguments)]
fn start_collection(
    start: u64,
    stack: &mut Vec<Frame>,
    anchors: &mut Vec<Anchor>,
    by_id: &mut HashMap<usize, AnchorState>,
    lines: &[Vec<char>],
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
    stack.push(Frame { node: n, anchor_id, start, implicit_pair: false });
}

/// The properties of the node at the position, read in order: its anchor (`&name`), and the first character of its
/// content after the anchor and the tag (`!tag`, `!<uri>`). Properties may continue on the following lines, with
/// comments between them.
fn node_properties(lines: &[Vec<char>], line: usize, column: usize) -> (Option<String>, Option<char>) {
    let mut anchor = None;
    let mut l = line.wrapping_sub(1);
    let mut i = column.saturating_sub(1);
    let ends_token = |c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']' | '{' | '}');
    while let Some(text) = lines.get(l) {
        let Some(&c) = text.get(i) else {
            l += 1;
            i = 0;
            continue;
        };
        match c {
            ' ' | '\t' => i += 1,
            '#' if i == 0 || matches!(text[i - 1], ' ' | '\t') => i = text.len(),
            '&' => {
                let len = text[i + 1..].iter().take_while(|&&c| !ends_token(c)).count();
                if anchor.is_none() {
                    anchor = Some(text[i + 1..i + 1 + len].iter().collect());
                }
                i += 1 + len;
            }
            '!' if text.get(i + 1) == Some(&'<') => {
                // A verbatim tag ends at `>`, and may contain any of the characters which end other tokens
                i += text[i..].iter().position(|&c| c == '>').map_or(text.len() - i, |p| p + 1);
            }
            '!' => i += 1 + text[i + 1..].iter().take_while(|&&c| !ends_token(c)).count(),
            c => return (anchor, Some(c)),
        }
    }
    (anchor, None)
}

fn first_content_char(lines: &[Vec<char>], line: usize, column: usize) -> Option<char> {
    node_properties(lines, line, column).1
}

/// The position of an empty scalar which no text makes, such as the value of `key:` or the entry of `- `, as libyaml
/// reports it. saphyr-parser puts such a value at the start of the `:` token, or after the spaces which follow `-`.
/// libyaml puts it at the end of the `:` or `-` token, and in a flow mapping (`{a: }`) at the start of the token
/// after the `:`.
fn empty_scalar_position(stack: &[Frame], lines: &[Vec<char>], line: usize, column: usize) -> (usize, usize) {
    let Some(top) = stack.last() else { return (line, column) };
    let chars: &[char] = lines.get(line.wrapping_sub(1)).map_or(&[], Vec::as_slice);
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
fn next_token_position(lines: &[Vec<char>], line: usize, column: usize) -> (usize, usize) {
    let mut col = column;
    for (l, text) in lines.iter().enumerate().skip(line.saturating_sub(1)) {
        let start = (col - 1).min(text.len());
        for (i, c) in text[start..].iter().enumerate() {
            match c {
                ' ' | '\t' | '\r' => {}
                '#' => break,
                _ => return (l + 1, start + i + 1),
            }
        }
        col = 1;
    }
    (line, column)
}

/// The characters of the line from the 1-based column on.
fn rest(lines: &[Vec<char>], line: usize, column: usize) -> &[char] {
    let Some(text) = lines.get(line.wrapping_sub(1)) else { return &[] };
    &text[column.saturating_sub(1).min(text.len())..]
}

fn push_child(stack: &mut [Frame], node: NodeRef) {
    if let Some(top) = stack.last_mut() {
        top.node.content.push(node);
    }
}

/// How far yaml.v4's scanner has read when the first document ends with the token which ends at `start` (`---`,
/// `...`, or the end of the stream): it fetches tokens until it holds [`SCANNER_LOOKAHEAD_TOKENS`] more
/// (`fetchMoreTokens` in internal/libyaml/scanner.go). This follows libyaml's scanner over those few tokens: what
/// each kind of token reads, and the tokens it inserts, which count too: the start of a block collection, its end
/// when the indentation goes back, and the KEY of a simple key, which only the `:` after the key confirms. Returns
/// the index of the character after the last one read, or the length of the text when the scanner reaches its end.
fn scanned_after(chars: &[char], start: usize) -> usize {
    let column = chars[..start.min(chars.len())].iter().rev().take_while(|&&c| !is_line_break(c)).count();
    let mut c = Cursor { chars, i: start, column, line: 0, seen: Cell::new(start) };
    let mut need = start;
    let mut flow = 0usize;
    // The columns of the open block collections; none is the indentation -1 of the document
    let mut indents: Vec<usize> = Vec::new();
    // The line and column of a possible simple key: a scalar, a flow collection, an alias, or the anchor or tag
    // before one
    let mut key: Option<(usize, usize)> = None;
    let mut tokens = 0;
    // BLOCK-SEQUENCE-START or BLOCK-MAPPING-START when a collection starts at a column past the indentation
    let roll = |indents: &mut Vec<usize>, column: usize| {
        if indents.last().is_none_or(|&i| column > i) {
            indents.push(column);
            1
        } else {
            0
        }
    };
    while tokens < SCANNER_LOOKAHEAD_TOKENS {
        // Blanks, comments and line breaks before the next token
        loop {
            while c.is_blank(0) {
                c.bump();
            }
            if c.at(0) == Some('#') {
                while !c.is_breakz(0) {
                    c.bump();
                }
            }
            if !c.is_break(0) {
                break;
            }
            c.bump();
        }
        if c.at(0).is_none() {
            // STREAM-END: the scanner has looked past the end
            return chars.len() + 1;
        }
        need = need.max(c.i + SCANNER_LOOKAHEAD);
        if flow == 0 {
            // A simple key is on one line, and BLOCK-END closes each collection indented past this token
            if key.is_some_and(|(line, _)| line != c.line) {
                key = None;
            }
            while indents.last().is_some_and(|&i| i > c.column) {
                indents.pop();
                tokens += 1;
            }
        }
        match c.at(0) {
            Some('%') if c.column == 0 => {
                while !c.is_breakz(0) {
                    c.bump();
                }
            }
            Some('-' | '.') if c.document_marker() => {
                tokens += indents.len();
                indents.clear();
                key = None;
                for _ in 0..3 {
                    c.bump();
                }
            }
            Some('[' | '{') => {
                key.get_or_insert((c.line, c.column));
                flow += 1;
                c.bump();
            }
            Some(']' | '}') => {
                flow = flow.saturating_sub(1);
                c.bump();
            }
            Some(',') => {
                key = None;
                c.bump();
            }
            Some('-') if flow == 0 && c.is_blankz(1) => {
                key = None;
                tokens += roll(&mut indents, c.column);
                c.bump();
            }
            Some('?') if c.is_blankz(1) => {
                key = None;
                if flow == 0 {
                    tokens += roll(&mut indents, c.column);
                }
                c.bump();
            }
            Some(':') if c.is_blankz(1) || (flow > 0 && c.is_flow_indicator(1)) => {
                match key.take() {
                    Some((_, column)) => {
                        tokens += 1;
                        if flow == 0 {
                            tokens += roll(&mut indents, column);
                        }
                    }
                    None if flow == 0 => tokens += roll(&mut indents, c.column),
                    None => {}
                }
                c.bump();
            }
            Some('&' | '*' | '!') => {
                key.get_or_insert((c.line, c.column));
                let verbatim = c.at(0) == Some('!') && c.at(1) == Some('<');
                c.bump();
                if verbatim {
                    while !c.is_breakz(0) && c.at(0) != Some('>') {
                        c.bump();
                    }
                    c.bump();
                } else {
                    while !c.is_blankz(0) && !(flow > 0 && c.is_flow_indicator(0)) {
                        c.bump();
                    }
                }
            }
            Some('|' | '>') if flow == 0 => {
                key = None;
                c.block_scalar(indents.last().map_or(0, |&i| i + 1));
            }
            Some(q @ ('\'' | '"')) => {
                key.get_or_insert((c.line, c.column));
                if !c.quoted(q) {
                    // A scanner error: the scanner reads no further
                    return need.max(c.seen.get());
                }
            }
            _ => {
                key.get_or_insert((c.line, c.column));
                c.plain(flow > 0, indents.last().map_or(0, |&i| i + 1));
            }
        }
        tokens += 1;
    }
    need.max(c.seen.get())
}

/// The line breaks of libyaml (`is_break`): LF, CR, NEL, LS and PS.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// A position in the text for [`scanned_after`], with libyaml's line and column.
struct Cursor<'a> {
    chars: &'a [char],
    i: usize,
    column: usize,
    line: usize,
    /// The index after the last character looked at
    seen: Cell<usize>,
}

impl Cursor<'_> {
    fn at(&self, k: usize) -> Option<char> {
        self.seen.set(self.seen.get().max(self.i + k + 1));
        self.chars.get(self.i + k).copied()
    }

    /// The scanner fills its buffer to `k` characters from here (`cache` in libyaml).
    fn need(&self, k: usize) {
        self.seen.set(self.seen.get().max(self.i + k));
    }

    fn is_blank(&self, k: usize) -> bool {
        matches!(self.at(k), Some(' ' | '\t'))
    }

    fn is_break(&self, k: usize) -> bool {
        self.at(k).is_some_and(is_line_break)
    }

    fn is_breakz(&self, k: usize) -> bool {
        self.at(k).is_none() || self.is_break(k)
    }

    fn is_blankz(&self, k: usize) -> bool {
        self.is_blank(k) || self.is_breakz(k)
    }

    fn is_flow_indicator(&self, k: usize) -> bool {
        matches!(self.at(k), Some(',' | '[' | ']' | '{' | '}'))
    }

    fn document_marker(&self) -> bool {
        self.column == 0
            && matches!(self.at(0), Some('-' | '.'))
            && self.at(1) == self.at(0)
            && self.at(2) == self.at(0)
            && self.is_blankz(3)
    }

    fn bump(&mut self) {
        match self.at(0) {
            Some('\r') if self.at(1) == Some('\n') => {
                self.i += 2;
                self.line += 1;
                self.column = 0;
            }
            Some(c) if is_line_break(c) => {
                self.i += 1;
                self.line += 1;
                self.column = 0;
            }
            Some(_) => {
                self.i += 1;
                self.column += 1;
            }
            None => {}
        }
    }

    /// `yaml_parser_scan_plain_scalar`: the scalar goes on over lines, past the blanks and breaks which it reads,
    /// until `: `, ` #`, a document marker, a line indented less than `indent`, or a flow indicator in a flow. The
    /// buffer is filled like in [`Cursor::quoted`].
    fn plain(&mut self, flow: bool, indent: usize) {
        loop {
            self.need(4);
            if self.document_marker() || self.at(0) == Some('#') {
                return;
            }
            while !self.is_blankz(0) {
                if self.at(0) == Some(':') && (self.is_blankz(1) || (flow && self.is_flow_indicator(1))) {
                    return;
                }
                if flow && self.is_flow_indicator(0) {
                    return;
                }
                self.bump();
                self.need(2);
            }
            if !(self.is_blank(0) || self.is_break(0)) {
                return;
            }
            self.need(1);
            self.blanks();
            if !flow && self.column < indent {
                return;
            }
        }
    }

    /// `scanFlowScalar`: a single or double quoted scalar, to its closing quote, with the buffer fills of yaml.v4's
    /// scanner: four characters at the start of each run, two after each character in it, three for an escaped line
    /// break, and the digits of a `\x`, `\u` or `\U` escape. False where yaml.v4 stops with a scanner error: an
    /// unknown escape, a digit which is not hex, or an escape of no Unicode character.
    fn quoted(&mut self, quote: char) -> bool {
        self.bump();
        loop {
            self.need(4);
            if self.at(0).is_none() {
                return true;
            }
            while !self.is_blankz(0) {
                match self.at(0) {
                    Some('\'') if quote == '\'' && self.at(1) == Some('\'') => {
                        self.bump();
                        self.bump();
                    }
                    Some(c) if c == quote => break,
                    // An escaped line break ends the run
                    Some('\\') if quote == '"' && self.is_break(1) => {
                        self.need(3);
                        self.bump();
                        self.bump();
                        break;
                    }
                    Some('\\') if quote == '"' => {
                        let digits = match self.at(1) {
                            Some('x') => 2,
                            Some('u') => 4,
                            Some('U') => 8,
                            Some(
                                '0' | 'a' | 'b' | 't' | '\t' | 'n' | 'v' | 'f' | 'r' | 'e' | ' ' | '"' | '\'' | '\\'
                                | 'N' | '_' | 'L' | 'P',
                            ) => 0,
                            _ => return false,
                        };
                        self.bump();
                        self.bump();
                        if digits > 0 {
                            self.need(digits);
                            let mut value = 0u32;
                            for k in 0..digits {
                                let Some(d) = self.at(k).and_then(|c| c.to_digit(16)) else { return false };
                                value = (value << 4) | d;
                            }
                            if (0xD800..=0xDFFF).contains(&value) || value > 0x10FFFF {
                                return false;
                            }
                            for _ in 0..digits {
                                self.bump();
                            }
                        }
                    }
                    _ => self.bump(),
                }
                self.need(2);
            }
            self.need(1);
            if self.at(0) == Some(quote) {
                self.bump();
                return true;
            }
            self.blanks();
        }
    }

    /// The blanks and line breaks between the runs of a quoted or plain scalar, with the buffer fills of yaml.v4's
    /// scanner: two before a line break, one after each.
    fn blanks(&mut self) {
        while self.is_blank(0) || self.is_break(0) {
            if self.is_break(0) {
                self.need(2);
            }
            self.bump();
            self.need(1);
        }
    }

    /// `yaml_parser_scan_block_scalar`: the header, then the lines indented at least as much as the first line with
    /// content (at least `indent`, and 1), with the empty lines among them.
    fn block_scalar(&mut self, indent: usize) {
        self.bump();
        let mut increment = 0;
        while let Some(c @ ('+' | '-' | '0'..='9')) = self.at(0) {
            increment = c.to_digit(10).map_or(increment, |d| d as usize);
            self.bump();
        }
        while self.is_blank(0) {
            self.bump();
        }
        if self.at(0) == Some('#') {
            while !self.is_breakz(0) {
                self.bump();
            }
        }
        if !self.is_break(0) {
            return;
        }
        self.bump();
        let mut content = if increment > 0 { indent.saturating_sub(1) + increment } else { 0 };
        let mut max = 0;
        // The empty lines before the content, and the indentation of the first line with content
        let breaks = |c: &mut Self, content: usize, max: &mut usize| loop {
            while (content == 0 || c.column < content) && c.at(0) == Some(' ') {
                c.bump();
            }
            *max = (*max).max(c.column);
            if !c.is_break(0) {
                return;
            }
            c.bump();
        };
        breaks(self, content, &mut max);
        if content == 0 {
            content = max.max(indent).max(1);
        }
        while self.column == content && self.at(0).is_some() {
            while !self.is_breakz(0) {
                self.bump();
            }
            if self.at(0).is_none() {
                return;
            }
            self.bump();
            breaks(self, content, &mut max);
        }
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
fn error_message(info: &str, lines: &[Vec<char>], line: usize, column: usize) -> String {
    let m = info.trim();
    if m.ends_with("found unknown anchor") {
        return format!("unknown anchor '{}' referenced", name_after(lines, line, column, '*'));
    }
    let m = match m.find(", ") {
        Some(i) if m.starts_with("while ") => &m[i + 2..],
        _ => m,
    };
    // libyaml words the end of a flow sequence like the one of a flow mapping
    if m == "expected ',' or ']'" {
        return "did not find expected ',' or ']'".to_string();
    }
    m.to_string()
}

/// Whether the innermost open collection is the mapping which saphyr makes of a single `key: value` pair in a flow
/// sequence (`[a, b: c]`, `[[a]: b`, `[{a: b}: c`), recorded from the event that opened it, so neither the key nor
/// tags and anchors before either collection matter.
fn in_implicit_pair(stack: &[Frame]) -> bool {
    stack.last().is_some_and(|f| f.implicit_pair)
}

/// Reads the name of an anchor (`&name`) or an alias (`*name`) at the position. A node with an anchor starts at the
/// anchor, or at its tag when the tag comes first.
fn name_after(lines: &[Vec<char>], line: usize, column: usize, sigil: char) -> String {
    let rest = rest(lines, line, column);
    let Some(start) = rest.iter().position(|&c| c == sigil) else { return String::new() };
    rest[start + 1..].iter().take_while(|c| !c.is_whitespace() && !matches!(c, ',' | '[' | ']' | '{' | '}')).collect()
}

fn anchor_name(lines: &[Vec<char>], line: usize, column: usize) -> String {
    node_properties(lines, line, column).0.unwrap_or_default()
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

/// `strconv.ParseInt(s, 0, 64)` or `strconv.ParseUint(s, 0, 64)` succeeds. The caller has removed the underscores.
fn go_parse_int(s: &str) -> bool {
    // ParseInt takes one sign off and reads the rest with ParseUint, then applies the signed limit
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    let signed = go_parse_uint(rest).is_some_and(|u| if neg { u <= 1 << 63 } else { u < 1 << 63 });
    // ParseUint takes no sign
    signed || go_parse_uint(s).is_some()
}

/// `strconv.ParseUint(s, 0, 64)` on a string without underscores: a `0b`, `0o` or `0x` prefix, or a leading `0` for
/// octal, then digits of the base. None for a syntax error or a value out of range.
fn go_parse_uint(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let (base, digits): (u64, &[u8]) = match b {
        [] => return None,
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'b') => (2, &b[2..]),
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'o') => (8, &b[2..]),
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'x') => (16, &b[2..]),
        [b'0', ..] => (8, &b[1..]),
        _ => (10, b),
    };
    let mut n: u64 = 0;
    for &c in digits {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' | b'A'..=b'Z' => c.to_ascii_lowercase() - b'a' + 10,
            _ => return None,
        };
        if u64::from(d) >= base {
            return None;
        }
        n = n.checked_mul(base)?.checked_add(u64::from(d))?;
    }
    Some(n)
}

/// `strconv.ParseFloat(s, 64)` succeeds: Go's syntax, including underscores between digits, and a value in range.
fn go_parse_float(s: &str) -> bool {
    jactionlint_core::gofmt::go_parse_float(s).is_ok()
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

/// `parseTimestamp` of yaml.v4: four digits and a `-`, then `time.Parse` with one of its layouts succeeds.
fn is_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    let year_digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if year_digits != 4 || b.get(4) != Some(&b'-') {
        return false;
    }
    // "2006-1-2T15:4:5.999999999Z07:00", the same with `t`, "2006-1-2 15:4:5.999999999" and "2006-1-2"
    [Some(b'T'), Some(b't'), Some(b' '), None].into_iter().any(|sep| parse_time(b, sep))
}

/// `time.Parse` of one of the layouts of [`is_timestamp`]. `sep` separates the date from the time, which has a zone
/// unless `sep` is a space; without `sep` there is only the date.
fn parse_time(b: &[u8], sep: Option<u8>) -> bool {
    // `getnum`: one digit, or two when the second is a digit too
    fn getnum(v: &[u8]) -> Option<(u32, &[u8])> {
        match v {
            [a, b, rest @ ..] if a.is_ascii_digit() && b.is_ascii_digit() => {
                Some((u32::from(a - b'0') * 10 + u32::from(b - b'0'), rest))
            }
            [a, rest @ ..] if a.is_ascii_digit() => Some((u32::from(a - b'0'), rest)),
            _ => None,
        }
    }
    fn lit(v: &[u8], c: u8) -> Option<&[u8]> {
        v.strip_prefix(&[c])
    }
    let check = || -> Option<bool> {
        let year: u32 = std::str::from_utf8(&b[..4]).ok()?.parse().ok()?;
        let (month, v) = getnum(&b[5..])?;
        let (day, mut v) = getnum(lit(v, b'-')?)?;
        let mut in_range = (1..=12).contains(&month);
        if let Some(sep) = sep {
            let after_sep = if sep == b' ' {
                // A space in a layout matches any number of spaces
                if v.first().is_some_and(|&c| c != b' ') {
                    return None;
                }
                &v[v.iter().take_while(|&&c| c == b' ').count()..]
            } else {
                lit(v, sep)?
            };
            let (hour, t) = getnum(after_sep)?;
            let (minute, t) = getnum(lit(t, b':')?)?;
            let (second, mut t) = getnum(lit(t, b':')?)?;
            in_range &= hour < 24 && minute < 60 && second < 60;
            // The fraction is optional and takes any number of digits, after a period or a comma
            if t.len() >= 2 && matches!(t[0], b'.' | b',') && t[1].is_ascii_digit() {
                t = &t[1 + t[1..].iter().take_while(|c| c.is_ascii_digit()).count()..];
            }
            if sep != b' ' {
                t = if let Some(rest) = lit(t, b'Z') {
                    rest
                } else {
                    // `±hh:mm`; Go accepts offsets up to 24 hours and 60 minutes
                    if t.len() < 6 || t[3] != b':' || !matches!(t[0], b'+' | b'-') {
                        return None;
                    }
                    let num = |d: &[u8]| {
                        d.iter().all(u8::is_ascii_digit).then(|| u32::from(d[0] - b'0') * 10 + u32::from(d[1] - b'0'))
                    };
                    let (hh, mm) = (num(&t[1..3])?, num(&t[4..6])?);
                    in_range &= hh <= 24 && mm <= 60;
                    &t[6..]
                };
            }
            v = t;
        }
        if !v.is_empty() {
            return None;
        }
        let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        Some(in_range && (1..=days).contains(&day))
    };
    check() == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document nested deeper than the YAML reader allows (10,000 levels) is dropped on a small stack, also when a
    /// deep part of it is held elsewhere: that part outlives the document whole, and is dropped the same way.
    #[test]
    fn a_deep_document_is_dropped_without_recursion() {
        const DEPTH: usize = 10_000;
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(|| {
                let nest = |inner: NodeRef, levels: usize| {
                    let mut n = inner;
                    for _ in 0..levels {
                        let mut seq = Node::new(Kind::Sequence, 1, 1);
                        seq.content.push(n);
                        n = Rc::new(seq);
                    }
                    n
                };
                let leaf = Rc::new(Node::new(Kind::Scalar, 1, 1));
                let kept = nest(leaf.clone(), DEPTH / 2);
                let mut doc = Node::new(Kind::Document, 1, 1);
                doc.content.push(nest(kept.clone(), DEPTH / 2));
                let doc = Document { root: Rc::new(doc), anchors: Vec::new(), recursive_aliases: Vec::new() };
                drop(doc);
                // The part held elsewhere is whole: every level is still there, down to the leaf
                let mut n = kept.clone();
                for _ in 0..DEPTH / 2 {
                    let next = n.content[0].clone();
                    n = next;
                }
                assert!(Rc::ptr_eq(&n, &leaf));
                drop(n);
                assert_eq!(Rc::strong_count(&kept), 1);
                drop(kept);
                assert_eq!(Rc::strong_count(&leaf), 1, "the nodes of the kept part were not all released");
            })
            .unwrap()
            .join()
            .unwrap();
    }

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

    /// The messages are the ones of yaml.v4 on the same bytes (`jactionlint` v2 reports them at 0:0).
    #[test]
    fn decode_like_yaml_v4() {
        let msg = |b: &[u8]| decode(b).map_err(|e| (e.message, e.line, e.column));
        assert_eq!(msg(b"run: echo \xff\xfe\n"), Err(("invalid leading UTF-8 octet (value: 255)".into(), 0, 0)));
        assert_eq!(msg(b"on: push\n\xc3"), Err(("incomplete UTF-8 octet sequence".into(), 0, 0)));
        assert_eq!(
            msg(b"on: push # caf\xe9\njobs: {}\n"),
            Err(("invalid trailing UTF-8 octet (value: 10)".into(), 0, 0))
        );
        assert_eq!(msg(b"on: push\x00\n"), Err(("control characters are not allowed (value: 0)".into(), 0, 0)));
        assert_eq!(msg(b"a: \xc0\x80"), Err(("invalid length of a UTF-8 sequence".into(), 0, 0)));
        assert_eq!(msg(b"a: \xed\xa0\x80"), Err(("invalid Unicode character (value: 55296)".into(), 0, 0)));
        assert_eq!(msg(b"\xef\xbb\xbfon: push"), Ok("on: push".to_string()));
        assert_eq!(msg(b"\xff\xfeo\x00n\x00:\x00"), Ok("on:".to_string()));
        assert_eq!(msg(b"\xfe\xff\x00o\x00n"), Ok("on".to_string()));
        assert_eq!(msg(b"\xff\xfeo"), Err(("incomplete UTF-16 character".into(), 0, 0)));
        assert_eq!(msg(b"\xff\xfe\x00\xdc"), Err(("unexpected low surrogate area (value: 56320)".into(), 0, 0)));
        assert_eq!(msg("caf\u{e9} \u{7f}\u{85}".as_bytes()), Ok("caf\u{e9} \u{7f}\u{85}".to_string()));
    }

    /// Bytes which do not decode are an error only when yaml.v4 reads them for the first document. It reads its
    /// input in chunks of 512 bytes, and two tokens into the next document. Each case is what v2 reports.
    #[test]
    fn decode_first_document_like_yaml_v4() {
        let first = |b: &[u8]| decode_first_document(b).map(|s| s.len()).map_err(|e| e.message);
        let invalid = Err("invalid leading UTF-8 octet (value: 255)".to_string());
        let mut lines = b"on: push
---
"
        .to_vec();
        lines.extend(
            b"b: c
"
            .repeat(100_000),
        );
        lines.extend(b"\xff\n");
        assert_eq!(first(&lines), Ok(13 + 5 * 100_000));
        let mut explicit = b"on: push
...
---
"
        .to_vec();
        explicit.extend(
            b"b: c
"
            .repeat(200),
        );
        explicit.extend(b"\xff\n");
        assert_eq!(first(&explicit), Ok(17 + 5 * 200));
        // In the chunk which the first document ends in
        assert_eq!(
            first(
                b"on: push
---
b: c
d: e
\xff\n"
            ),
            invalid
        );
        // In the first token of the next document, which the scanner reads whole
        let mut scalar = b"on: push
---
"
        .to_vec();
        scalar.extend(b"x".repeat(5000));
        scalar.extend(b"\xff\n");
        assert_eq!(first(&scalar), invalid);
        // In the first document
        let mut inner = b"on: push
"
        .to_vec();
        inner.extend(b"#".repeat(5000));
        inner.extend(b"\nx: \xff\n");
        assert_eq!(first(&inner), invalid);
        // The scanner stops two tokens into the next document, so what it reads depends on how that starts. Each
        // invalid byte below is in a later chunk than the `---`.
        let next = |doc: &[u8]| {
            let mut b = b"on: push\n---\n".to_vec();
            b.extend(doc.iter().map(|&c| if c == b'@' { 0xff } else { c }));
            first(&b).is_ok()
        };
        let long = |s: &str| s.replace('K', &"k".repeat(1000));
        // A key is read whole with its `:`, since only the `:` makes it a key, but not its value
        assert!(!next(long("K: v@\n").as_bytes()));
        assert!(next(format!("{}@\n", long("K: ") + &"y".repeat(600)).as_bytes()));
        // `[` is one token: the scalar after it is read whole
        assert!(!next(long("[K@]\n").as_bytes()));
        // `- ` is two tokens, so is `? `: what follows is not read
        assert!(next(long("- KK@\n").as_bytes()));
        assert!(next(long("? KK@\n").as_bytes()));
        // An anchor is a token, and so is a `---`
        assert!(!next(long("&a K@\n").as_bytes()));
        assert!(!next(long("---\nK@\n").as_bytes()));
        // A comment is read to its end while the scanner looks for the next token
        assert!(!next(long("# K@\n").as_bytes()));
        // An anchor or a tag is a token of its own, read whole, before a flow collection or a scalar
        assert!(next(long("&a {K@: v}\n").as_bytes()));
        assert!(next(long("!!map {K@: v}\n").as_bytes()));
        assert!(next(long("&a !!str K@\n").as_bytes()));
        assert!(!next(long("&K@ x\n").as_bytes()));
        assert!(next(long("&a\n---\nK@\n").as_bytes()));
        // `...` ends the next document too
        assert!(next(long("b\n...\n---\nK@\n").as_bytes()));
        // The `:` of a key is read past the blanks before it
        assert!(!next(format!("{}{}: v@\n", "k".repeat(480), " ".repeat(400)).as_bytes()));
        // A block scalar is one token: the line after it is the next one
        assert!(!next(long("|\n  a\nK@\n").as_bytes()));
        let mut directive = b"on: push\n...\n%YAML 1.2\n---\n".to_vec();
        directive.extend(long("K@\n").as_bytes().iter().map(|&c| if c == b'@' { 0xff } else { c }));
        // A directive is a token before the `---`
        assert!(first(&directive).is_ok());
        // The scanner needs four characters at the start of a token, not past its end: a `[` at offset 508 needs
        // the first chunk only, one at 509 the byte at 512 too
        let bracket = |at: usize| {
            let mut b = b"on: push\n...\n#".to_vec();
            b.extend(b"#".repeat(at - b.len() - 5));
            b.extend(b"\n---\n[");
            assert_eq!(b.len() - 1, at);
            b.extend(b" ".repeat(512 - b.len()));
            b.extend(b"\xff\n");
            first(&b).is_ok()
        };
        assert!(bracket(508));
        assert!(!bracket(509));
        // A quoted scalar fills the buffer two characters past each one it reads: a closing quote at offset 511
        // needs the byte at 512, one at 510 does not
        let quoted = |close: usize| {
            let mut b = b"on: push\n---\n&a \"".to_vec();
            b.extend(b"a".repeat(close - b.len()));
            b.push(b'"');
            b.extend(b" ".repeat(512 - b.len()));
            b.extend(b"\xff\n");
            first(&b).is_ok()
        };
        assert!(quoted(510));
        assert!(!quoted(511));
        // An escaped line break asks for three characters and ends the run without asking for more: with the
        // backslash at offset 509 the closing quote after the break needs the first chunk only, at 510 the next
        let escaped_break = |at: usize| {
            let mut b = b"on: push\n---\n&a \"".to_vec();
            b.extend(b"a".repeat(at - b.len()));
            b.extend(b"\\\n\"");
            b.extend(b" ".repeat(512usize.saturating_sub(b.len())));
            b.extend(b"\xff\n");
            first(&b).is_ok()
        };
        assert!(escaped_break(509));
        assert!(!escaped_break(510));
        // An escape which is not valid stops the scanner, which does not read the rest of the text
        for escape in [r"\x4", r"\u00", r"\q", r"\uD800", r"\U00110000"] {
            let mut b = format!("on: push\n---\n&a \"{escape}\" {}", "a".repeat(700)).into_bytes();
            b.extend(b"\xff\n");
            assert!(first(&b).is_ok(), "{escape}");
        }
        // NEL, LS and PS are line breaks to the scanner, like LF: the `---` after them ends the scalar
        for line_break in ["\n", "\u{85}", "\u{2028}", "\u{2029}"] {
            let mut b = format!("on: push\n---\nx{line_break}---\n{}", "a".repeat(600)).into_bytes();
            b.extend(b"\xff\n");
            assert!(first(&b).is_ok(), "{line_break:?}");
        }
        // The UTF-16 byte offsets count two bytes for each character
        let mut utf16 = vec![0xff, 0xfe];
        for c in "on: push
---
"
        .chars()
        .chain(
            "b: c
"
            .repeat(200)
            .chars(),
        ) {
            utf16.extend([c as u8, 0]);
        }
        utf16.extend([0x00, 0xdc]);
        assert_eq!(first(&utf16), Ok(13 + 5 * 200));
    }

    /// Unclosed flow collections, with the messages and positions of yaml.v4.
    #[test]
    fn unclosed_flow_collections_like_yaml_v4() {
        for (src, msg, line, column) in [
            ("on: [push, foo: bar\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [push, foo\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [push\n", "did not find expected ',' or ']'", 2, 1),
            ("on: {a: b\n", "did not find expected ',' or '}'", 2, 1),
            ("a: [x: y, z\n", "did not find expected ',' or ']'", 2, 1),
            ("a: [b, {c: d]\n", "did not find expected ',' or '}'", 1, 13),
            ("a: [[x: y\n", "did not find expected ',' or ']'", 2, 1),
            ("a: {b: [c: d\n", "did not find expected ',' or ']'", 2, 1),
            // A pair whose key is a collection, or an explicit key, is still an entry of the sequence
            ("on: [[a]: b\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [{a: b}: c\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [a, {b: c}: d, [e]: f\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [? a : b\n", "did not find expected ',' or ']'", 2, 1),
            ("on: [? [a]\n", "did not find expected ',' or ']'", 2, 1),
            // A flow mapping in the sequence is left open itself, also after a tag or an anchor
            ("on: [{a: b\n", "did not find expected ',' or '}'", 2, 1),
            ("on: [!!map {b: c\n", "did not find expected ',' or '}'", 2, 1),
            ("on: [&m {b: c\n", "did not find expected ',' or '}'", 2, 1),
        ] {
            let e = load(src).expect_err(src);
            assert_eq!((e.message.as_str(), e.line, e.column), (msg, line, column), "{src:?}");
        }
    }

    /// Tabs, with the errors of yaml.v4 (go.yaml.in/yaml/v4 v4.0.0-rc.6, as jactionlint v2 reports them), or None
    /// where it reads the document.
    #[test]
    fn tabs_like_yaml_v4() {
        for (src, want) in [
            ("\ton: push\n", Some(("found character that cannot start any token", 1, 1))),
            ("\t\non: push\n", Some(("found character that cannot start any token", 1, 1))),
            ("on:\n\t- push\n", Some(("found character that cannot start any token", 2, 1))),
            ("# x\n\ton: push\n", Some(("found character that cannot start any token", 2, 1))),
            ("-\tb\n", Some(("found character that cannot start any token", 1, 2))),
            ("- a\n-\t# c\n", Some(("found character that cannot start any token", 2, 2))),
            ("? a\n?\tb\n", Some(("found character that cannot start any token", 2, 2))),
            ("on: push\n...\n\t\n", Some(("found character that cannot start any token", 3, 1))),
            ("on: push\n---\n\t\n", Some(("found character that cannot start any token", 3, 1))),
            ("{a: b}\n\tc: d\n", Some(("found character that cannot start any token", 2, 1))),
            ("on: push\n\tjobs:\n", Some(("found a tab character that violates indentation", 2, 1))),
            ("on: push\n\t# c\n", Some(("found a tab character that violates indentation", 2, 1))),
            ("a: b\n  c\n\td\n", Some(("found a tab character that violates indentation", 3, 1))),
            ("a:\n  b: c\n\t# d\n", Some(("found a tab character that violates indentation", 3, 1))),
            ("- a\nb\n\tc: d\n", Some(("found a tab character that violates indentation", 3, 1))),
            ("a: |\n\tb\n", Some(("found a tab character where an indentation space is expected", 2, 1))),
            ("a: |\n  x\n\ty\n", Some(("found a tab character where an indentation space is expected", 3, 1))),
            ("a: |\n  b\n \t\n", Some(("found a tab character where an indentation space is expected", 3, 2))),
            ("a: >\n  b\n\n\tc\n", Some(("found a tab character where an indentation space is expected", 4, 1))),
            ("a:\tb\n", None),
            ("a\t: b\n", None),
            ("a: b\t# c\n", None),
            ("? a\n:\t# c\n", None),
            ("a: [b,\tc]\n", None),
            ("a: [b,\n\tc]\n", None),
            ("a: \"b\"\t\n", None),
            ("a: 'f\n\t  g'\n", None),
            ("a: b\n  \t\n", None),
            ("# x\n\t# y\non: push\n", None),
            ("a: b\n# c\n\t# d\n", None),
            ("a: b\n--- \t\nc: d\n", None),
            ("on: push\n---\na: b\n\t\n", None),
            ("- a\nb: c\n\tx\n", Some(("did not find expected '-' indicator", 2, 1))),
            ("a: *x\nb: c\n\td\n", Some(("unknown anchor 'x' referenced", 1, 4))),
            ("a:\n  - b\n [c, d, e]\n\tx\n", Some(("found character that cannot start any token", 4, 1))),
            ("a:\n  - b\n [c, d, e] f\n\tx\n", Some(("found a tab character that violates indentation", 4, 1))),
            // The scanner reads past the `[` at which the parser stops while it may be a simple key
            ("a:\n  - b\n [c, d, e]\n \"x\"\n\ty\n", Some(("did not find expected key", 3, 2))),
            // Directives, and `%` escapes in tags, which the scanner reads on past
            ("%YAML 1.1\n---\n-\tx\n", Some(("found character that cannot start any token", 3, 2))),
            ("%YAML 1.1 # c\n---\n-\tx\n", Some(("found character that cannot start any token", 3, 2))),
            (
                "%TAG !e! tag:example.com,2000:\n---\n-\tx\n",
                Some(("found character that cannot start any token", 3, 2)),
            ),
            (
                "%TAG !e! tag:x,2000:\n---\n- !e!a b\n-\tx\n",
                Some(("found character that cannot start any token", 4, 2)),
            ),
            ("%YAML\t1.1\t# c\n---\n- x\n", None),
            ("%TAG\t!e!\ttag:x,2000:\n---\n- !e!a b\n", None),
            // After a directive no simple key may start, so the tab at the start of the next line separates tokens
            ("%YAML 1.1\n\t---\n- x\n", Some(("did not find expected <document start>", 2, 2))),
            ("- !%41 a\n-\tb\n", Some(("found character that cannot start any token", 2, 2))),
            ("- !%C3%A9 a\n-\tb\n", Some(("found character that cannot start any token", 2, 2))),
            ("- !<tag:%41> a\n-\tb\n", Some(("found character that cannot start any token", 2, 2))),
        ] {
            let got = load(src).err();
            assert_eq!(got.as_ref().map(|e| (e.message.as_str(), e.line, e.column)), want, "{src:?}");
        }
    }

    /// A NUL ends the stream for libyaml, also in a quoted scalar: the tab scan stops there, with the result of
    /// a source without tabs, instead of looping at it. The decoder rejects NUL, but [`load`] takes any text.
    #[test]
    fn nul_in_a_quoted_scalar_with_a_tab() {
        for (with_tab, without) in
            [("a: \"x\0y\"\t\n", "a: \"x\0y\"\n"), ("a: 'x\0y'\t\n", "a: 'x\0y'\n"), ("a: \"x\ty\0\n", "a: \"x y\0\n")]
        {
            let got = load(with_tab).err().map(|e| (e.message, e.line, e.column));
            let want = load(without).err().map(|e| (e.message, e.line, e.column));
            assert_eq!(got, want, "{with_tab:?}");
        }
    }

    /// A tab which only separates tokens is no part of any value.
    #[test]
    fn separating_tabs_are_not_content() {
        let d = load("a\t: [b,\n\tc]\nd: 'e\t\n\t  f'\ng: h\t# i\nj: k\tl\n").unwrap();
        let m = &d.root.content[0];
        let values: Vec<&str> = m.content.iter().map(|n| n.value.as_str()).collect();
        assert_eq!(values, ["a", "", "d", "e f", "g", "h", "j", "k\tl"]);
        assert_eq!(m.content[1].content.iter().map(|n| n.value.as_str()).collect::<Vec<_>>(), ["b", "c"]);
        assert_eq!((m.content[3].line, m.content[3].column), (3, 4));
    }

    /// Aliases of aliases ("billion laughs") stop at [`MAX_ALIASED_NODES`] at the alias which passes it; ordinary
    /// reuse of anchors is not limited.
    #[test]
    fn excessive_aliasing() {
        let mut src = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..8 {
            let refs = vec![format!("*a{}", i - 1); 10].join(", ");
            src.push_str(&format!("a{i}: &a{i} [{refs}]\n"));
        }
        // a5 has ten aliases of a4, 1,111,111 nodes in all, which pass the limit
        let e = load(&src).expect_err("ten million nodes");
        assert_eq!((e.message.as_str(), e.line), ("document contains excessive aliasing", 6));

        let mut src = String::from("base: &base {runs-on: ubuntu-latest, timeout-minutes: 5}\njobs:\n");
        for i in 0..1000 {
            src.push_str(&format!("  j{i}: *base\n"));
        }
        assert!(load(&src).is_ok());
    }

    /// The alias of an anchor whose value aliases itself stands for the alias in it too: `*r` is two nodes, so
    /// 500 aliases of a sequence of 1,000 of them pass the limit.
    #[test]
    fn excessive_aliasing_counts_recursive_aliases() {
        let refs = vec!["*r"; 1000].join(", ");
        let b = vec!["*b"; 500].join(", ");
        let e = load(&format!("r: &r [*r]\nb: &b [{refs}]\nc: [{b}]\n")).expect_err("over a million nodes");
        assert_eq!((e.message.as_str(), e.line), ("document contains excessive aliasing", 3));
    }

    /// The tags of yaml.v4 rc.6 for these plain scalars, printed by a Go program calling `yaml.Unmarshal`.
    #[test]
    fn resolves_numbers_and_timestamps_like_yaml_v4() {
        for (s, tag) in [
            (".1_2", "!!float"),
            ("1e400", "!!str"),
            ("-1e400", "!!str"),
            ("0.1e+400", "!!str"),
            ("+18446744073709551615", "!!float"),
            ("18446744073709551615", "!!int"),
            ("-9223372036854775808", "!!int"),
            ("+9223372036854775808", "!!float"),
            ("0x+1", "!!str"),
            ("0x-1", "!!str"),
            ("0b+1", "!!str"),
            ("+0x1", "!!int"),
            ("0x_1", "!!int"),
            ("1.5_", "!!float"),
            ("2024-02-29", "!!timestamp"),
            ("2024-02-30", "!!str"),
            ("2023-02-29", "!!str"),
            ("1900-02-29", "!!str"),
            ("2000-02-29", "!!timestamp"),
            ("2024-1-2", "!!timestamp"),
            ("2024-13-01", "!!str"),
            ("2024-01-02T25:00:00Z", "!!str"),
            ("2024-01-02T23:59:60Z", "!!str"),
            ("2024-01-02T10:00:00+24:60", "!!timestamp"),
            ("2024-01-02T10:00:00+25:00", "!!str"),
            ("2024-01-02 10:00:00,123", "!!timestamp"),
            ("2024-01-02  10:00:00", "!!timestamp"),
            ("2024-01-02T10:00:00", "!!str"),
            ("2024-01-02 10:00:00Z", "!!str"),
            ("2024-01-02T10:00:00Zjunk", "!!str"),
        ] {
            assert_eq!(resolve(s), tag, "{s}");
        }
    }

    /// Anchors and tags before a node, in either order and on separate lines, as yaml.v4 reads them.
    #[test]
    fn node_properties_like_yaml_v4() {
        let anchor = |src: &str| load(src).unwrap().anchors.first().map(|a| a.name.clone());
        assert_eq!(anchor("name: !<tag:example.org,x&y> &anchor demo\n").as_deref(), Some("anchor"));
        assert_eq!(anchor("name: !!str\n  &anchor demo\n").as_deref(), Some("anchor"));
        // A bare CR is a line break
        assert_eq!(anchor("on: push\rname: &anchor demo\r").as_deref(), Some("anchor"));

        // `{` on the line after the anchor or tag is still a flow mapping, so its empty value is at the `}`
        for src in ["jobs: &j\n  {build: }\n", "jobs: !!map\n  {build: }\n", "jobs: &j # c\n  {build: }\n"] {
            let doc = load(src).unwrap();
            let jobs = &doc.root.content[0].content[1];
            assert_eq!(jobs.style, Style::Flow, "{src:?}");
            assert_eq!((jobs.content[1].line, jobs.content[1].column), (2, 11), "{src:?}");
        }

        // Tags and anchors before a flow collection do not hide which one is left open
        for (src, msg) in [
            ("on: [!!map {b: c\n", "did not find expected ',' or '}'"),
            ("on: !!seq [foo: bar\n", "did not find expected ',' or ']'"),
            ("on: &s [foo: bar\n", "did not find expected ',' or ']'"),
            ("on: [&m {b: c\n", "did not find expected ',' or '}'"),
        ] {
            assert_eq!(load(src).expect_err(src).message, msg, "{src:?}");
        }
    }
}
