//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint), with no stability promise: a YAML node tree with the positions, tags and styles that the workflow parser needs.
//!
//! The Go implementation reads every file into a `yaml.Node` tree of go.yaml.in/yaml/v4. This module builds the
//! same tree with a port of the scanner and the parser of yaml.v4 (the `libyaml` module), so that the parser and the
//! rules see the same values, and the same syntax errors at the same positions:
//!
//! - `line` and `column` are 1-based and count characters. A node with an anchor or a tag starts at the anchor or
//!   the tag, as in libyaml.
//! - `tag` is the resolved short tag (`!!str`, `!!int`, `!!bool`, `!!null`, `!!float`, `!!timestamp`, `!!merge`,
//!   `!!seq`, `!!map`) with the rules of yaml.v4 (see [`resolve`]).
//! - An alias is replaced by the node of its anchor, like `resolveAliases` in parse.go does. An alias to an anchor
//!   whose node is not finished (a recursive alias) stays an [`Kind::Alias`] node and is listed in
//!   [`Document::recursive_aliases`].
//! - Only the first document of the stream is read, like `yaml.Unmarshal`: what follows it is read only as far as
//!   the scanner of yaml.v4 reads ahead.

use std::collections::HashMap;
use std::rc::Rc;

mod libyaml;

mod scalar_lines;
pub use scalar_lines::scalar_continuation_lines;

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

/// Splits the source into lines the way the Go parser does (`strings.Split(src, "\n")`).
pub fn source_lines(src: &str) -> Vec<&str> {
    src.split('\n').collect()
}

struct Frame {
    node: Node,
    /// The name of the anchor of the node and its index in [`Document::anchors`].
    anchor: Option<(String, usize)>,
    /// The number of nodes of the document before this one, see [`MAX_ALIASED_NODES`].
    start: u64,
    /// The levels of nodes below this one so far, with an alias counted as the levels of its node, see
    /// [`libyaml::MAX_ALIASED_DEPTH`].
    height: usize,
}

impl Frame {
    fn new(node: Node, anchor: Option<(String, usize)>, start: u64) -> Frame {
        Frame { node, anchor, start, height: 0 }
    }
}

enum AnchorState {
    InProgress(usize),
    /// The node, the index of the anchor, the number of nodes in the node with its descendants, and its levels (1 for
    /// a scalar).
    Done(NodeRef, usize, u64, usize),
}

/// How many nodes aliases may add to a document. An alias stands for its whole anchored node, so a few lines which
/// alias aliases of aliases describe a tree of billions of nodes, and each walk of the tree by the checks would take
/// that long ("billion laughs"). Past this many nodes added by aliases the document is an error, with the message of
/// yaml.v3. yaml.v4 has no limit for nodes, so v2 runs out of memory on such a document instead.
pub const MAX_ALIASED_NODES: u64 = 1_000_000;

/// Reads the first document of the source.
pub fn load(src: &str) -> Result<Document, YamlError> {
    load_reading(src)
}

/// The size of the chunks in which yaml.v4 reads and decodes its input (`input_raw_buffer_size`).
const READ_CHUNK: usize = 512;

/// Decodes the bytes of a file for reading its first document, as yaml.v4 does. Like [`decode`], except for bytes
/// which the parse of the first document never reads: yaml.v4 decodes its input in chunks of 512 bytes as the scanner
/// needs more characters, so an error in a later chunk than the one where the first document ends (or has a syntax
/// error) is not seen. The source returned then ends before the bytes which do not decode.
pub fn decode_first_document(b: &[u8]) -> Result<String, YamlError> {
    let (text, bad) = decode_partial(b);
    let Some(bad) = bad else { return Ok(text) };
    // The requests of the scanner for characters, while it reads the first document of the text which decodes
    let chars: Vec<char> = text.chars().collect();
    let mut parser = libyaml::Parser::new(&chars);
    parser.record_requests();
    // The result is the one of the source returned: parsing it again gives the same document or syntax error
    let _ = compose(&mut parser);
    // The byte offset of the end of the first n characters, from the start of the input
    let mut ends = Vec::with_capacity(chars.len() + 1);
    let mut offset = bad.bom;
    ends.push(offset);
    for c in &chars {
        offset += match (bad.utf16, c.len_utf16()) {
            (true, n) => 2 * n,
            (false, _) => c.len_utf8(),
        };
        ends.push(offset);
    }
    // The bytes which yaml.v4 needs in its buffer to decode the bad character, and so to fail: fewer at the end of
    // the buffer make it wait for the next chunk, or fail as incomplete at the end of the input
    let rest = &b[bad.offset..];
    let width = match (bad.utf16, rest) {
        (false, [o, ..]) if o & 0xe0 == 0xc0 => 2,
        (false, [o, ..]) if o & 0xf0 == 0xe0 => 3,
        (false, [o, ..]) if o & 0xf8 == 0xf0 => 4,
        (false, _) => 1,
        (true, [x, y, ..]) => {
            let high = if b[0] == 0xff { *y } else { *x };
            if high & 0xfc == 0xd8 { 4 } else { 2 }
        }
        (true, _) => 2,
    };
    // The reader (`updateBuffer`, `updateRawBuffer`, `determineEncoding`) reads the input in chunks of 512 bytes,
    // the next one starting at the first byte which is not decoded yet, and decodes each chunk whole, but for a
    // character cut at its end. A request of the scanner for more characters than are decoded reads the next chunk
    // (at the end of the input, the first read after the last byte sets EOF and gives NULs). Decoding the bad
    // character is the error, unless the scanner only peeks for comments: it then stops peeking, with the
    // characters before it.
    let len = b.len();
    let (mut raw_end, mut eof, mut pos, mut decoded) = (0, false, 0, 0);
    let refill = |pos: usize, raw_end: &mut usize, eof: &mut bool| {
        if *eof {
        } else if *raw_end == len {
            *eof = true;
        } else {
            *raw_end = len.min(pos + READ_CHUNK);
        }
    };
    let mut encoding = false;
    for (n, must) in parser.requests() {
        if decoded >= n {
            continue;
        }
        if !encoding {
            while !eof && raw_end - pos < 3 {
                refill(pos, &mut raw_end, &mut eof);
            }
            pos = bad.bom;
            encoding = true;
        }
        let mut first = true;
        let mut failed = false;
        'outer: while decoded < n {
            if !first || pos == raw_end {
                refill(pos, &mut raw_end, &mut eof);
            }
            first = false;
            while pos != raw_end {
                if decoded == chars.len() {
                    if width > raw_end - pos && !eof {
                        break;
                    }
                    failed = true;
                    break 'outer;
                }
                if ends[decoded + 1] > raw_end {
                    break;
                }
                decoded += 1;
                pos = ends[decoded];
            }
            if eof {
                break;
            }
        }
        if failed && must {
            return Err(bad.error);
        }
    }
    Ok(text)
}

/// [`load`] with the parser of yaml.v4. A byte order mark at the start is no part of the text: yaml.v4's reader
/// skips it before the scanner reads, without moving the marks. [`decode`] drops it too, but callers which read the
/// raw text of a file (the zizmor ignores) keep it.
fn load_reading(src: &str) -> Result<Document, YamlError> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let chars: Vec<char> = src.chars().collect();
    compose(&mut libyaml::Parser::new(&chars))
}

/// Reads every document of the source as `yaml.Node`s, the way a `yaml.Decoder` of yaml.v4 decodes them one after
/// the other: an alias stays an [`Kind::Alias`] node at the position of its `*`, whose `value` and `alias` are the
/// name of its anchor (yaml.v4 keeps alias nodes in a `yaml.Node` tree). The fixes compare such trees. A source
/// without a document gives none, as `Decode` returns `io.EOF` at once.
pub fn load_all_raw(src: &str) -> Result<Vec<Document>, YamlError> {
    let chars: Vec<char> = src.chars().collect();
    compose_docs(&mut libyaml::Parser::new(&chars), true, true)
}

/// Reads the first document of the source like [`load`], but keeps the aliases as [`load_all_raw`] does: the tree of
/// `yaml.Unmarshal` into a `yaml.Node`.
pub fn load_raw(src: &str) -> Result<Document, YamlError> {
    let chars: Vec<char> = src.chars().collect();
    let mut docs = compose_docs(&mut libyaml::Parser::new(&chars), false, true)?;
    Ok(if docs.is_empty() {
        Document { root: Rc::new(Node::new(Kind::Document, 1, 1)), anchors: Vec::new(), recursive_aliases: Vec::new() }
    } else {
        docs.swap_remove(0)
    })
}

/// Builds the tree of the first document from the events of the parser, like the composer and the resolver of
/// yaml.v4 (internal/libyaml/composer.go, resolver.go). The composer stops at the end of the first document; the
/// parser has read on as far as it needed to end it.
fn compose(parser: &mut libyaml::Parser) -> Result<Document, YamlError> {
    let mut docs = compose_docs(parser, false, false)?;
    Ok(if docs.is_empty() {
        Document { root: Rc::new(Node::new(Kind::Document, 1, 1)), anchors: Vec::new(), recursive_aliases: Vec::new() }
    } else {
        docs.swap_remove(0)
    })
}

/// The composer: the first document, or every document with `all`. With `raw`, aliases are not resolved (see
/// [`load_all_raw`]).
fn compose_docs(parser: &mut libyaml::Parser, all: bool, raw: bool) -> Result<Vec<Document>, YamlError> {
    use libyaml::EventType as E;
    let mut docs = Vec::new();
    let error = |e: libyaml::Error| YamlError { message: e.message, line: e.mark.line, column: e.mark.column };
    let mut stack: Vec<Frame> = Vec::new();
    let mut anchors: Vec<Anchor> = Vec::new();
    // By name: a later anchor of the same name replaces the earlier one for the aliases after it
    let mut by_name: HashMap<String, AnchorState> = HashMap::new();
    let mut recursive_aliases = Vec::new();
    let mut root: Option<Node> = None;
    // The number of nodes of the document so far, with an alias counted as all the nodes it stands for
    let mut nodes: u64 = 0;
    let mut aliased: u64 = 0;
    loop {
        let event = parser.parse().map_err(error)?;
        let (line, column) = (event.start.line, event.start.column);
        match event.typ {
            E::StreamStart => {}
            E::StreamEnd => break,
            E::DocumentStart => {
                stack.push(Frame::new(Node::new(Kind::Document, line, column), None, nodes));
            }
            E::DocumentEnd => {
                root = stack.pop().map(|f| f.node);
                if !all {
                    // Only the first document is read, like yaml.Unmarshal
                    break;
                }
                if let Some(r) = root.take() {
                    docs.push(Document {
                        root: Rc::new(r),
                        // The anchors stay defined for the documents after (yaml.v4 keeps them in its parser)
                        anchors: anchors.clone(),
                        recursive_aliases: std::mem::take(&mut recursive_aliases),
                    });
                }
            }
            E::Alias if raw => {
                if !by_name.contains_key(&event.anchor) {
                    let message = format!("unknown anchor '{}' referenced", event.anchor);
                    return Err(YamlError { message, line, column });
                }
                if let Some(AnchorState::Done(_, i, _, _) | AnchorState::InProgress(i)) = by_name.get(&event.anchor)
                    && let Some(a) = anchors.get_mut(*i)
                {
                    a.used = true;
                }
                nodes += 1;
                let mut n = Node::new(Kind::Alias, line, column);
                n.value = event.anchor.clone();
                n.alias = event.anchor;
                push_child(&mut stack, Rc::new(n), 1);
            }
            E::Alias => {
                let (node, height) = match by_name.get(&event.anchor) {
                    Some(AnchorState::Done(n, i, size, height)) => {
                        anchors[*i].used = true;
                        nodes = nodes.saturating_add(*size);
                        aliased = aliased.saturating_add(*size);
                        if aliased > MAX_ALIASED_NODES {
                            let message = "document contains excessive aliasing".to_string();
                            return Err(YamlError { message, line, column });
                        }
                        // The collections the alias is in, without the document
                        if stack.len().saturating_sub(1) + height > libyaml::MAX_ALIASED_DEPTH {
                            let message = format!(
                                "aliases nest the document more than {} levels deep",
                                libyaml::MAX_ALIASED_DEPTH
                            );
                            return Err(YamlError { message, line, column });
                        }
                        (n.clone(), *height)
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
                        (Rc::new(n), 1)
                    }
                    None => {
                        let message = format!("unknown anchor '{}' referenced", event.anchor);
                        return Err(YamlError { message, line, column });
                    }
                };
                push_child(&mut stack, node, height);
            }
            E::Scalar => {
                nodes += 1;
                let mut n = Node::new(Kind::Scalar, line, column);
                n.style = match event.style {
                    libyaml::ScalarStyle::Plain => Style::Plain,
                    libyaml::ScalarStyle::SingleQuoted => Style::SingleQuoted,
                    libyaml::ScalarStyle::DoubleQuoted => Style::DoubleQuoted,
                    libyaml::ScalarStyle::Literal => Style::Literal,
                    libyaml::ScalarStyle::Folded => Style::Folded,
                };
                n.value = event.value;
                n.tag = match short_tag(&event.tag) {
                    Some(t) => t,
                    None if n.style != Style::Plain => "!!str".to_string(),
                    None => resolve(&n.value).to_string(),
                };
                if event.anchor.is_empty() {
                    push_child(&mut stack, Rc::new(n), 1);
                } else {
                    n.anchor = event.anchor;
                    let i = anchors.len();
                    anchors.push(Anchor { name: n.anchor.clone(), line, column, used: false });
                    let rc = Rc::new(n);
                    by_name.insert(rc.anchor.clone(), AnchorState::Done(rc.clone(), i, 1, 1));
                    push_child(&mut stack, rc, 1);
                }
            }
            E::SequenceStart | E::MappingStart => {
                let (kind, default_tag) =
                    if event.typ == E::SequenceStart { (Kind::Sequence, "!!seq") } else { (Kind::Mapping, "!!map") };
                let mut n = Node::new(kind, line, column);
                n.tag = short_tag(&event.tag).unwrap_or_else(|| default_tag.to_string());
                if event.flow {
                    n.style = Style::Flow;
                }
                let mut anchor = None;
                if !event.anchor.is_empty() {
                    let i = anchors.len();
                    anchors.push(Anchor { name: event.anchor.clone(), line, column, used: false });
                    by_name.insert(event.anchor.clone(), AnchorState::InProgress(i));
                    n.anchor = event.anchor.clone();
                    anchor = Some((event.anchor, i));
                }
                stack.push(Frame::new(n, anchor, nodes));
                nodes += 1;
            }
            E::SequenceEnd | E::MappingEnd => {
                let f = stack.pop().expect("collection end without start");
                let height = f.height + 1;
                let rc = Rc::new(f.node);
                if let Some((name, i)) = f.anchor
                    && matches!(by_name.get(&name), Some(AnchorState::InProgress(j)) if *j == i)
                {
                    by_name.insert(name, AnchorState::Done(rc.clone(), i, nodes - f.start, height));
                }
                push_child(&mut stack, rc, height);
            }
        }
    }
    if let Some(r) = root {
        docs.push(Document { root: Rc::new(r), anchors, recursive_aliases });
    }
    Ok(docs)
}

/// Adds the node to the collection being read, with its levels (see [`Frame::height`]).
fn push_child(stack: &mut [Frame], node: NodeRef, height: usize) {
    if let Some(top) = stack.last_mut() {
        top.node.content.push(node);
        top.height = top.height.max(height);
    }
}

/// The tag of a node as yaml.v4 keeps it: `tag:yaml.org,2002:str` is `!!str`, and the non-specific tag `!` stays as
/// it is. None for no tag, which the resolver fills in.
fn short_tag(tag: &str) -> Option<String> {
    match tag {
        "" => None,
        t => Some(t.strip_prefix("tag:yaml.org,2002:").map_or_else(|| t.to_string(), |rest| format!("!!{rest}"))),
    }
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
        // The value of an explicit key without one is at the end of the block, which yaml.v4 moves back to the
        // comments indented like the block; their column is one past the `#`
        assert_eq!(pos("? a\n", &[1]), (2, 1));
        assert_eq!(pos("? a\n# c\n", &[1]), (2, 2));
        assert_eq!(pos("x:\n  ? a\n  # c\nb: c\n", &[1, 1]), (3, 4));
        assert_eq!(pos("x:\n  ? a\n# c\nb: c\n", &[1, 1]), (3, 1));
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

    /// Syntax errors with the messages and positions of yaml.v4 (go.yaml.in/yaml/v4 v4.0.0-rc.6, as jactionlint v2
    /// reports them), or None where it reads the document.
    #[test]
    fn syntax_errors_like_yaml_v4() {
        for (src, want) in [
            // At the character where the scanner stops in an anchor, a tag or the header of a block scalar, not at the
            // start of the token
            ("a: & x\n", Some(("did not find expected alphabetic or numeric character", 1, 5))),
            ("a: *\n", Some(("did not find expected alphabetic or numeric character", 1, 5))),
            ("a: &a@ b\n", None),
            ("a: !<x\n", Some(("did not find the expected '>'", 1, 7))),
            ("a: !x{y}\n", Some(("found character '{' that is not allowed in a YAML tag", 1, 6))),
            ("a: !! x\n", Some(("did not find expected tag URI", 1, 6))),
            ("a: !e!x y\n", Some(("found undefined tag handle", 1, 4))),
            ("a: |0\n", Some(("found an indentation indicator equal to 0", 1, 5))),
            ("a: |x\n", Some(("did not find expected comment or line break", 1, 5))),
            ("a: >-2 x\n", Some(("did not find expected comment or line break", 1, 8))),
            ("a: \"\\q\"\n", Some(("found unknown escape character", 1, 5))),
            ("a: \"\\x4g\"\n", Some(("did not find expected hexadecimal number", 1, 7))),
            // A simple key without its `:`, and indicators where the scanner does not allow them
            ("a: b\nc\nd: e\n", Some(("could not find expected ':'", 3, 1))),
            ("on:\n  push\n  x: y\n", Some(("mapping values are not allowed in this context", 3, 4))),
            ("a: b: c\n", Some(("mapping values are not allowed in this context", 1, 5))),
            ("a: b\n- c\n", Some(("did not find expected key", 2, 1))),
            ("key: \"v\" x: y\n", Some(("mapping values are not allowed in this context", 1, 11))),
            // A quoted scalar followed by more content is a scalar: what comes after it is the parser's error, or the
            // next document
            ("\"a\" \"b\"\n", None),
            ("a: \"b\" \"c\"\n", Some(("did not find expected key", 1, 8))),
            ("- \"a\" b\n", Some(("did not find expected '-' indicator", 1, 7))),
            // An unclosed flow collection, also when a `key: value` pair in it is the last entry
            ("a: [b: c\n", Some(("did not find expected ',' or ']'", 2, 1))),
            ("a: [b\nc: d\n", Some(("did not find expected ',' or ']'", 2, 2))),
            ("a: {b: [c}\n", Some(("did not find expected ',' or ']'", 1, 10))),
            ("[a, b\n", Some(("did not find expected ',' or ']'", 2, 1))),
            // What saphyr-parser rejected: a plain scalar with `- ` in it, a continuation line of a quoted scalar or a
            // flow collection indented less than its block, a comment right after a quoted scalar, a comment between
            // the lines of a plain scalar, and what comes after the first document
            ("-- - # c\n", None),
            ("on:\n  schedule:\n    - cron: '0\n 6 * * 1'\njobs: {}\n", None),
            ("on:\n  pull_request:\n    types: [opened,\n synchronize]\njobs: {}\n", None),
            ("name: 'x'# c\njobs: {}\n", None),
            ("#\n issue #232\non: push\n", None),
            ("on: push\n---\n\"a\" \"b\"\n", None),
            ("on: push\n--- [\n", None),
            ("a: |2\n  x\n   y\n", None),
            ("%YAML 1.1\n---\na: b\n", None),
            // Directives: only %YAML 1.1 and %TAG, as in yaml.v4
            ("%YAML 1.2\n---\na: b\n", Some(("found incompatible YAML document", 1, 1))),
            ("%FOO\n---\na: b\n", Some(("found unknown directive name", 1, 5))),
            ("a: b\n--- x\n...\n%\n", None),
        ] {
            let got = load(src).err();
            assert_eq!(got.as_ref().map(|e| (e.message.as_str(), e.line, e.column)), want, "{src:?}");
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

    /// A byte order mark at the start is skipped as yaml.v4's reader skips it, without moving the positions.
    #[test]
    fn byte_order_mark() {
        let d = load("\u{feff}on: push\njobs: {}\n").unwrap();
        let keys: Vec<(&str, usize, usize)> =
            d.root.content[0].content.iter().step_by(2).map(|n| (n.value.as_str(), n.line, n.column)).collect();
        assert_eq!(keys, [("on", 1, 1), ("jobs", 2, 1)]);
        let with = load("\u{feff}a: [b\n").unwrap_err();
        let without = load("a: [b\n").unwrap_err();
        assert_eq!((with.message, with.line, with.column), (without.message, without.line, without.column));
    }

    /// A file which starts with two byte order marks loses both and nothing else, where yaml.v4 also drops the first
    /// character of the lines after them (see "A second byte order mark" in docs/rust-port.md).
    #[test]
    fn two_byte_order_marks() {
        let src = decode(b"\xef\xbb\xbf\xef\xbb\xbf\nab: 1\ncd: 2\n").unwrap();
        assert_eq!(src, "\u{feff}\nab: 1\ncd: 2\n");
        let d = load(&src).unwrap();
        let keys: Vec<(&str, usize, usize)> =
            d.root.content[0].content.iter().step_by(2).map(|n| (n.value.as_str(), n.line, n.column)).collect();
        assert_eq!(keys, [("ab", 2, 1), ("cd", 3, 1)]);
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

    /// Anchors that each nest an alias of the one before stop at [`libyaml::MAX_ALIASED_DEPTH`] levels, at the alias
    /// which passes it, though each is under the limit of the text and the aliases add few nodes.
    #[test]
    fn chained_aliases_stop_at_the_depth_limit() {
        // `levels` sequences around the alias of the anchor before, in `count` anchors
        let chain = |count: usize, levels: usize| {
            let mut src = String::from("a0: &a0 x\n");
            for i in 1..=count {
                src.push_str(&format!("a{i}: &a{i} {}*a{}{}\n", "[".repeat(levels), i - 1, "]".repeat(levels)));
            }
            src
        };
        let limit = libyaml::MAX_ALIASED_DEPTH;
        let levels = limit / 20;
        // 20 anchors of limit/20 levels each, under a mapping, and the scalar: the alias in the last one passes the
        // limit by two
        let e = load(&chain(20, levels)).expect_err("too deep");
        assert_eq!(
            (e.message, e.line, e.column),
            (format!("aliases nest the document more than {limit} levels deep"), 21, 11 + levels)
        );
        // Under it: the mapping, 19 anchors and the scalar
        let d = load(&chain(19, levels)).unwrap();
        let mut n = &d.root.content[0].content[39];
        let mut depth = 1;
        while let Some(c) = n.content.first() {
            (n, depth) = (c, depth + 1);
        }
        assert_eq!((n.value.as_str(), depth), ("x", 19 * levels + 1), "the levels from the value of a19");
        // The levels of the text around an alias count too
        let src = format!(
            "a: &a {}x{}\nb: {}*a{}\n",
            "[".repeat(levels),
            "]".repeat(levels),
            "[".repeat(limit - levels),
            "]".repeat(limit - levels)
        );
        assert!(load(&src).is_err());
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
