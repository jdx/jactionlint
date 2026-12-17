// Ported from go.yaml.in/yaml/v4 v4.0.0-rc.6: Copyright 2006-2010 Kirill Simonov, Copyright 2011-2019 Canonical Ltd,
// Copyright 2025 The go-yaml Project Contributors. Apache-2.0 AND MIT, see LICENSE-go-yaml in this crate.

//! A port of the scanner and the parser of go.yaml.in/yaml/v4 v4.0.0-rc.6 (`internal/libyaml/scanner.go` and
//! `parser.go`), which jactionlint v2 reads every file with. They descend from libyaml, with changes of yaml.v4's
//! own: the scanner keeps a stack of possible simple keys instead of dropping stale ones, looks two tokens ahead for
//! its comments, and reads `:` after a scalar in a flow mapping as a value indicator.
//!
//! The port keeps what decides the events, their positions and the errors: the order in which the scanner reads
//! ahead of the parser, its buffer requests (for the reader, see [`Parser::record_requests`]), the simple keys, the
//! indentation, the marks of the comments (they move the end of a block mapping, where the empty value of a `? key`
//! is), and the messages and positions of the errors. It drops the text of comments, the reader (the text is
//! decoded before), and the events' end marks. Columns and lines are 1-based, as in yaml.v4's marks.
//! Names follow the Go code, so that the two can be read side by side.

use std::collections::VecDeque;

/// A position: `index` counts characters from 0, `line` and `column` count from 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    pub index: usize,
    pub line: usize,
    pub column: usize,
}

/// An error of the scanner or the parser: the problem and its mark (the context of libyaml is not kept).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Error {
    pub message: String,
    pub mark: Mark,
}

type Result<T> = std::result::Result<T, Error>;

fn fail<T>(message: impl Into<String>, mark: Mark) -> Result<T> {
    Err(Error { message: message.into(), mark })
}

/// The maximum nesting of flow collections and of block indentation (`DefaultDepthCheck`): 10,000 of each, as yaml.v3.
///
/// The playground (crates/jactionlint-wasm) stops at 200. Many walkers recurse once per level of a document, and
/// WebAssembly has no threads to give them a big stack as the command does (`jactionlint_core::stack`). The module
/// traps at about 1,600 levels of mappings in a matrix: its stack in linear memory has 1 MiB, which the linker could
/// raise, but the frames are also on the stack of the JavaScript engine (about 1 MiB in V8), where it stops between
/// 2,000 and 3,000 levels and which neither the module nor the page can raise. A trapped module fails every later call
/// too. 200 levels of each kind, 400 in all, fit in a quarter of the 1 MiB.
const MAX_DEPTH: usize = if cfg!(target_family = "wasm") { 200 } else { 10000 };

/// The maximum nesting of the nodes of a document once its aliases are replaced by the nodes of their anchors: as
/// deep as the text can nest them without aliases, [`MAX_DEPTH`] levels of flow collections in as many levels of
/// block indentation. An anchor's node can hold an alias of another anchor nested as deep, and so on, so a short
/// document under both limits and under [`crate::MAX_ALIASED_NODES`] can describe a tree tens of thousands of levels
/// deep, which overflows the stack of the walkers: of the playground at a few thousand levels, and of the threads of
/// the command (`jactionlint_core::stack`, sized for the 20,000 levels of the text) at about 100,000.
pub(crate) const MAX_ALIASED_DEPTH: usize = 2 * MAX_DEPTH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenType {
    StreamStart,
    StreamEnd,
    VersionDirective,
    TagDirective,
    DocumentStart,
    DocumentEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowSequenceEnd,
    FlowMappingStart,
    FlowMappingEnd,
    BlockEntry,
    FlowEntry,
    Key,
    Value,
    Alias,
    Anchor,
    Tag,
    Scalar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

#[derive(Clone, Debug)]
struct Token {
    typ: TokenType,
    start: Mark,
    end: Mark,
    /// The name of an anchor or alias, the value of a scalar, the handle of a tag or of a %TAG directive.
    value: String,
    /// The suffix of a tag, or the prefix of a %TAG directive.
    suffix: String,
    style: ScalarStyle,
    major: u32,
    minor: u32,
}

impl Token {
    fn new(typ: TokenType, start: Mark, end: Mark) -> Token {
        Token {
            typ,
            start,
            end,
            value: String::new(),
            suffix: String::new(),
            style: ScalarStyle::Plain,
            major: 0,
            minor: 0,
        }
    }
}

/// A comment, with its marks and which kinds of text it has (`Comment` in parser.go).
#[derive(Clone, Copy, Debug, Default)]
struct Comment {
    scan_mark: Mark,
    token_mark: Mark,
    start_mark: Mark,
    end_mark: Mark,
    /// A head comment, of the token after it.
    head: bool,
    /// A comment on the line of the token before it.
    line: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct SimpleKey {
    required: bool,
    flow_level: usize,
    token_number: usize,
    mark: Mark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventType {
    StreamStart,
    StreamEnd,
    DocumentStart,
    DocumentEnd,
    Alias,
    Scalar,
    SequenceStart,
    SequenceEnd,
    MappingStart,
    MappingEnd,
}

#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub typ: EventType,
    /// Where the node starts: at its anchor or tag, if it has one.
    pub start: Mark,
    /// Where a scalar starts after its anchor and tag: at its first character, or at the `|` or `>` of a block
    /// scalar. The start for any other event.
    pub token_start: Mark,
    /// Where the node ends: after the last character of a scalar, or at the start of the line after a block scalar.
    /// The start for an event which is not a scalar.
    pub end: Mark,
    /// The anchor of a node, or the name of an alias.
    pub anchor: String,
    /// The full tag (`tag:yaml.org,2002:str`, `!foo`), or empty.
    pub tag: String,
    pub value: String,
    pub style: ScalarStyle,
    /// A flow sequence or mapping.
    pub flow: bool,
}

impl Event {
    fn new(typ: EventType, start: Mark) -> Event {
        Event {
            typ,
            start,
            token_start: start,
            end: start,
            anchor: String::new(),
            tag: String::new(),
            value: String::new(),
            style: ScalarStyle::Plain,
            flow: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentContent,
    DocumentEnd,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
    End,
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// `isLineBreak`: LF, CR, NEL, LS and PS.
fn is_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// The end of the text reads as NUL, as in the buffer of yaml.v4 (which rejects a NUL in the text).
fn is_breakz(c: char) -> bool {
    is_break(c) || c == '\0'
}

fn is_blankz(c: char) -> bool {
    is_blank(c) || is_breakz(c)
}

fn is_alpha(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_flow_indicator(c: char) -> bool {
    matches!(c, '[' | ']' | '{' | '}' | ',')
}

/// `isAnchorChar`: printable ASCII but blanks, `:` and the flow indicators.
fn is_anchor_char(c: char) -> bool {
    c != ':' && ('\u{21}'..='\u{7e}').contains(&c) && !is_flow_indicator(c)
}

fn is_tag_uri_char(c: char, verbatim: bool) -> bool {
    is_alpha(c)
        || matches!(
            c,
            ';' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | '.' | '!' | '~' | '*' | '\'' | '(' | ')' | '%'
        )
        || (verbatim && matches!(c, ',' | '[' | ']' | '{' | '}'))
}

/// The length of the UTF-8 sequence which the octet starts, or 0 (`width`).
fn utf8_width(b: u8) -> usize {
    match b {
        b if b & 0x80 == 0x00 => 1,
        b if b & 0xE0 == 0xC0 => 2,
        b if b & 0xF0 == 0xE0 => 3,
        b if b & 0xF8 == 0xF0 => 4,
        _ => 0,
    }
}

/// The scanner and the parser, over the decoded text.
pub(crate) struct Parser<'a> {
    chars: &'a [char],
    mark: Mark,
    /// The requests to the reader, when recorded (see [`Parser::record_requests`]).
    requests: Option<Vec<(usize, bool)>>,
    /// The largest requests so far which must succeed, and which may fail.
    max_request: usize,
    max_peek: usize,
    /// Line breaks read since the last character which is not a blank.
    newlines: usize,

    stream_start_produced: bool,
    stream_end_produced: bool,
    token_available: bool,
    tokens: VecDeque<Token>,
    tokens_parsed: usize,
    /// The type and start of the last two tokens of the queue, consumed or not: `tokens[len(tokens)-2]` and
    /// `tokens[len(tokens)-1]` in Go (which drops consumed tokens when its slice is full, not followed here).
    back: [Option<(TokenType, Mark)>; 2],
    comments: Vec<Comment>,
    comments_head: usize,

    flow_level: usize,
    indent: isize,
    indents: Vec<isize>,
    simple_key_allowed: bool,
    simple_key_possible: bool,
    simple_key: SimpleKey,
    simple_key_stack: Vec<SimpleKey>,

    state: State,
    states: Vec<State>,
    marks: Vec<Mark>,
    tag_directives: Vec<(String, String)>,
    error: Option<Error>,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(chars: &'a [char]) -> Parser<'a> {
        Parser {
            chars,
            mark: Mark { index: 0, line: 1, column: 1 },
            requests: None,
            max_request: 0,
            max_peek: 0,
            newlines: 0,
            stream_start_produced: false,
            stream_end_produced: false,
            token_available: false,
            tokens: VecDeque::new(),
            tokens_parsed: 0,
            back: [None, None],
            comments: Vec::new(),
            comments_head: 0,
            flow_level: 0,
            indent: -1,
            indents: Vec::new(),
            simple_key_allowed: false,
            simple_key_possible: false,
            simple_key: SimpleKey::default(),
            simple_key_stack: Vec::new(),
            state: State::StreamStart,
            states: Vec::new(),
            marks: Vec::new(),
            tag_directives: Vec::new(),
            error: None,
        }
    }

    /// Records the requests of the scanner for characters from the reader (`updateBuffer`), which decodes the input
    /// as they come: `(n, true)` is a request for the first `n` characters, which is an error if they do not decode;
    /// `(n, false)` one where the scanner only peeks for comments, and goes on without them. Only the requests which
    /// ask for more than the ones before of their kind are listed.
    pub(crate) fn record_requests(&mut self) {
        self.requests = Some(Vec::new());
    }

    pub(crate) fn requests(&mut self) -> Vec<(usize, bool)> {
        self.requests.take().unwrap_or_default()
    }

    fn request(&mut self, n: usize, must: bool) {
        let max = if must { &mut self.max_request } else { &mut self.max_peek };
        if n > *max {
            *max = n;
            if let Some(r) = &mut self.requests {
                r.push((n, must));
            }
        }
    }

    // ---------------------------------------------------------------------------------------------------------
    // Reading characters

    fn ch(&self, k: usize) -> char {
        self.chars.get(self.mark.index + k).copied().unwrap_or('\0')
    }

    /// `if parser.unread < n { parser.updateBuffer(n) }`
    fn cache(&mut self, n: usize) {
        self.request(self.mark.index + n, true);
    }

    /// `if parser.unread < n { if parser.updateBuffer(n) != nil { break } }` while peeking for comments
    fn cache_peek(&mut self, n: usize) {
        self.request(self.mark.index + n, false);
    }

    fn skip(&mut self) {
        if !is_blank(self.ch(0)) {
            self.newlines = 0;
        }
        self.mark.index += 1;
        self.mark.column += 1;
    }

    fn skip_line(&mut self) {
        if self.ch(0) == '\r' && self.ch(1) == '\n' {
            self.mark.index += 2;
        } else if is_break(self.ch(0)) {
            self.mark.index += 1;
        } else {
            return;
        }
        self.mark.column = 1;
        self.mark.line += 1;
        self.newlines += 1;
    }

    fn read(&mut self, s: &mut String) {
        s.push(self.ch(0));
        self.skip();
    }

    /// Reads a line break into the string, as `\n`, or LS or PS as themselves.
    fn read_line(&mut self, s: &mut String) {
        match self.ch(0) {
            '\r' if self.ch(1) == '\n' => {
                s.push('\n');
                self.mark.index += 2;
            }
            '\r' | '\n' | '\u{85}' => {
                s.push('\n');
                self.mark.index += 1;
            }
            c @ ('\u{2028}' | '\u{2029}') => {
                s.push(c);
                self.mark.index += 1;
            }
            _ => return,
        }
        self.mark.column = 1;
        self.mark.line += 1;
        self.newlines += 1;
    }

    fn is_document_indicator(&self) -> bool {
        self.mark.column == 1
            && ((self.ch(0) == '-' && self.ch(1) == '-' && self.ch(2) == '-')
                || (self.ch(0) == '.' && self.ch(1) == '.' && self.ch(2) == '.'))
            && is_blankz(self.ch(3))
    }

    // ---------------------------------------------------------------------------------------------------------
    // The token queue

    /// `insertToken`: at the position from the head of the queue, or at its end for a negative position.
    fn insert_token(&mut self, pos: isize, token: Token) {
        let len = self.tokens.len();
        let entry = Some((token.typ, token.start));
        if pos < 0 || pos as usize >= len {
            self.back = [self.back[1], entry];
            self.tokens.push_back(token);
        } else {
            if pos as usize + 1 == len {
                self.back[0] = entry;
            }
            self.tokens.insert(pos as usize, token);
        }
    }

    fn last_token(&self) -> Option<TokenType> {
        self.back[1].map(|(t, _)| t)
    }

    fn append_token(&mut self, token: Token) {
        self.insert_token(-1, token);
    }

    /// `fetchMoreTokens`: at least three tokens in the queue, and the token at its head is not a possible simple key.
    fn fetch_more_tokens(&mut self) -> Result<()> {
        loop {
            if self.tokens.len() > 2 {
                let first_key = if let Some(k) = self.simple_key_stack.first() {
                    Some(k.token_number)
                } else if self.simple_key_possible {
                    Some(self.simple_key.token_number)
                } else {
                    None
                };
                match first_key {
                    None => break,
                    Some(n) if self.tokens_parsed != n => break,
                    Some(_) => {}
                }
            }
            self.fetch_next_token()?;
        }
        self.token_available = true;
        Ok(())
    }

    fn fetch_next_token(&mut self) -> Result<()> {
        self.cache(1);
        if !self.stream_start_produced {
            self.fetch_stream_start();
            return Ok(());
        }
        let scan_mark = self.mark;
        self.scan_to_next_token()?;
        self.unroll_indent(self.mark.column as isize, scan_mark);
        self.cache(4);
        let c = self.ch(0);
        if c == '\0' {
            return self.fetch_stream_end();
        }
        if self.mark.column == 1 && c == '%' {
            return self.fetch_directive();
        }
        if self.mark.column == 1 && self.ch(1) == c && self.ch(2) == c && is_blankz(self.ch(3)) {
            if c == '-' {
                return self.fetch_document_indicator(TokenType::DocumentStart);
            }
            if c == '.' {
                return self.fetch_document_indicator(TokenType::DocumentEnd);
            }
        }
        // Comments after `:` (in the block context) or `,` (in a flow) go with the token before
        let comment_mark = match self.back[1] {
            Some((_, start)) if (self.flow_level == 0 && c == ':') || (self.flow_level > 0 && c == ',') => start,
            _ => self.mark,
        };
        let next = self.ch(1);
        match c {
            '[' => self.fetch_flow_collection_start(TokenType::FlowSequenceStart)?,
            '{' => self.fetch_flow_collection_start(TokenType::FlowMappingStart)?,
            ']' => self.fetch_flow_collection_end(TokenType::FlowSequenceEnd)?,
            '}' => self.fetch_flow_collection_end(TokenType::FlowMappingEnd)?,
            ',' => self.fetch_flow_entry()?,
            '-' if is_blankz(next) => self.fetch_block_entry()?,
            '?' if is_blankz(next) => self.fetch_key()?,
            ':' if (self.flow_level > 0 && !self.is_flow_sequence()) || is_blankz(next) => self.fetch_value()?,
            '*' => self.fetch_anchor(TokenType::Alias)?,
            '&' => self.fetch_anchor(TokenType::Anchor)?,
            '!' => self.fetch_tag()?,
            '|' if self.flow_level == 0 => self.fetch_block_scalar(true)?,
            '>' if self.flow_level == 0 => self.fetch_block_scalar(false)?,
            '\'' => self.fetch_flow_scalar(true)?,
            '"' => self.fetch_flow_scalar(false)?,
            _ if !(is_blankz(c)
                || matches!(
                    c,
                    '-' | '?'
                        | ':'
                        | ','
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '#'
                        | '&'
                        | '*'
                        | '!'
                        | '|'
                        | '>'
                        | '\''
                        | '"'
                        | '%'
                        | '@'
                        | '`'
                ))
                || (c == '-' && !is_blank(next))
                || ((c == '?' || c == ':') && !is_blankz(next)) =>
            {
                self.fetch_plain_scalar()?
            }
            _ => return fail("found character that cannot start any token", self.mark),
        }
        // The comment after the token on its line, except after `-`
        if self.last_token() != Some(TokenType::BlockEntry) {
            self.scan_line_comment(comment_mark);
        }
        Ok(())
    }

    fn is_flow_sequence(&self) -> bool {
        matches!(self.last_token(), Some(TokenType::FlowEntry | TokenType::FlowSequenceStart))
    }

    fn save_simple_key(&mut self) -> Result<()> {
        let required = self.flow_level == 0 && self.indent == self.mark.column as isize;
        if self.simple_key_allowed {
            self.remove_simple_key()?;
            self.simple_key_possible = true;
            self.simple_key = SimpleKey {
                required,
                flow_level: self.flow_level,
                token_number: self.tokens_parsed + self.tokens.len(),
                mark: self.mark,
            };
        }
        Ok(())
    }

    fn remove_simple_key(&mut self) -> Result<()> {
        if self.simple_key.required {
            return fail("could not find expected ':'", self.mark);
        }
        self.simple_key_possible = false;
        Ok(())
    }

    fn increase_flow_level(&mut self) -> Result<()> {
        self.flow_level += 1;
        if self.flow_level > MAX_DEPTH {
            return fail(format!("exceeded max depth of {MAX_DEPTH}"), self.mark);
        }
        if self.simple_key_possible {
            self.simple_key_stack.push(self.simple_key);
        }
        self.simple_key = SimpleKey::default();
        Ok(())
    }

    fn decrease_flow_level(&mut self) {
        if self.flow_level > 0 {
            self.flow_level -= 1;
            if let Some(last) = self.simple_key_stack.last()
                && last.flow_level == self.flow_level
            {
                self.simple_key = *last;
                self.simple_key_stack.pop();
                self.simple_key_possible = true;
            }
        }
    }

    /// `rollIndent`; `number` is the token number before which the token goes, or None for the end of the queue.
    fn roll_indent(&mut self, column: isize, number: Option<usize>, typ: TokenType, mark: Mark) -> Result<()> {
        if self.flow_level > 0 {
            return Ok(());
        }
        if self.indent < column {
            self.indents.push(self.indent);
            self.indent = column;
            if self.indents.len() > MAX_DEPTH {
                return fail(format!("exceeded max depth of {MAX_DEPTH}"), self.mark);
            }
            let pos = number.map_or(-1, |n| n as isize - self.tokens_parsed as isize);
            self.insert_token(pos, Token::new(typ, mark, mark));
        }
        Ok(())
    }

    /// `unrollIndent`: a BLOCK-END token for each block indented past the column. yaml.v4 moves it back before
    /// the comments at the indentation of the block, which become its foot comments.
    fn unroll_indent(&mut self, column: isize, scan_mark: Mark) {
        if self.flow_level > 0 {
            return;
        }
        let mut block_mark = scan_mark;
        // `block_mark.Index--`, which is -1 at the start of the text
        let mut block_index = scan_mark.index as isize - 1;
        while self.indent > column {
            let mut stop_index = block_index;
            for comment in self.comments.iter().rev() {
                if (comment.end_mark.index as isize) < stop_index {
                    break;
                }
                if comment.start_mark.column as isize == self.indent + 1 {
                    block_mark = comment.start_mark;
                    block_index = block_mark.index as isize;
                }
                stop_index = comment.scan_mark.index as isize;
            }
            block_mark.index = block_index.max(0) as usize;
            self.append_token(Token::new(TokenType::BlockEnd, block_mark, block_mark));
            self.indent = self.indents.pop().unwrap_or(-1);
        }
    }

    fn fetch_stream_start(&mut self) {
        self.indent = -1;
        self.simple_key = SimpleKey::default();
        self.simple_key_stack.clear();
        self.simple_key_allowed = true;
        self.stream_start_produced = true;
        self.append_token(Token::new(TokenType::StreamStart, self.mark, self.mark));
    }

    fn fetch_stream_end(&mut self) -> Result<()> {
        if self.mark.column != 1 {
            self.mark.column = 1;
            self.mark.line += 1;
        }
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key = SimpleKey::default();
        self.simple_key_stack.clear();
        self.simple_key_allowed = false;
        self.append_token(Token::new(TokenType::StreamEnd, self.mark, self.mark));
        Ok(())
    }

    fn fetch_directive(&mut self) -> Result<()> {
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_directive()?;
        self.append_token(token);
        Ok(())
    }

    fn fetch_document_indicator(&mut self, typ: TokenType) -> Result<()> {
        self.unroll_indent(-1, self.mark);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let start = self.mark;
        self.skip();
        self.skip();
        self.skip();
        self.append_token(Token::new(typ, start, self.mark));
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, typ: TokenType) -> Result<()> {
        self.save_simple_key()?;
        self.increase_flow_level()?;
        self.simple_key_allowed = true;
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(typ, start, self.mark));
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, typ: TokenType) -> Result<()> {
        self.remove_simple_key()?;
        self.decrease_flow_level();
        self.simple_key_allowed = false;
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(typ, start, self.mark));
        Ok(())
    }

    fn fetch_flow_entry(&mut self) -> Result<()> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(TokenType::FlowEntry, start, self.mark));
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> Result<()> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                return fail("block sequence entries are not allowed in this context", self.mark);
            }
            self.roll_indent(self.mark.column as isize, None, TokenType::BlockSequenceStart, self.mark)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(TokenType::BlockEntry, start, self.mark));
        Ok(())
    }

    fn fetch_key(&mut self) -> Result<()> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                return fail("mapping keys are not allowed in this context", self.mark);
            }
            self.roll_indent(self.mark.column as isize, None, TokenType::BlockMappingStart, self.mark)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = self.flow_level == 0;
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(TokenType::Key, start, self.mark));
        Ok(())
    }

    fn fetch_value(&mut self) -> Result<()> {
        if self.simple_key_possible && self.simple_key.mark.line == self.mark.line {
            let key = self.simple_key;
            let pos = key.token_number as isize - self.tokens_parsed as isize;
            self.insert_token(pos, Token::new(TokenType::Key, key.mark, key.mark));
            self.roll_indent(key.mark.column as isize, Some(key.token_number), TokenType::BlockMappingStart, key.mark)?;
            self.simple_key_possible = false;
            self.simple_key.required = false;
            self.simple_key_allowed = false;
        } else {
            if self.flow_level == 0 {
                if !self.simple_key_allowed {
                    return fail("mapping values are not allowed in this context", self.mark);
                }
                self.roll_indent(self.mark.column as isize, None, TokenType::BlockMappingStart, self.mark)?;
            }
            self.simple_key_allowed = self.flow_level == 0;
        }
        let start = self.mark;
        self.skip();
        self.append_token(Token::new(TokenType::Value, start, self.mark));
        Ok(())
    }

    fn fetch_anchor(&mut self, typ: TokenType) -> Result<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_anchor(typ)?;
        self.append_token(token);
        Ok(())
    }

    fn fetch_tag(&mut self) -> Result<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_tag()?;
        self.append_token(token);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, literal: bool) -> Result<()> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let token = self.scan_block_scalar(literal)?;
        self.append_token(token);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, single: bool) -> Result<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_flow_scalar(single)?;
        self.append_token(token);
        Ok(())
    }

    fn fetch_plain_scalar(&mut self) -> Result<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_plain_scalar()?;
        self.append_token(token);
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------------------
    // Scanning

    fn scan_to_next_token(&mut self) -> Result<()> {
        let scan_mark = self.mark;
        loop {
            self.cache(1);
            // A tab separates tokens only in a flow collection or where no simple key may start
            while self.ch(0) == ' ' || ((self.flow_level > 0 || !self.simple_key_allowed) && self.ch(0) == '\t') {
                self.skip();
                self.cache(1);
            }
            // The comment on the line of a `-` which starts a sequence is a head comment of what follows on the next
            if let ([Some((TokenType::BlockSequenceStart, _)), Some((TokenType::BlockEntry, _))], Some(comment)) =
                (self.back, self.comments.last_mut())
                && comment.line
                && !is_break(self.chars.get(self.mark.index).copied().unwrap_or('\0'))
            {
                comment.head = true;
                comment.line = false;
                if comment.start_mark.line + 1 == self.mark.line {
                    comment.token_mark = self.mark;
                }
            }
            if self.ch(0) == '#' {
                self.scan_comments(scan_mark);
            }
            if is_break(self.ch(0)) {
                self.cache(2);
                self.skip_line();
                if self.flow_level == 0 {
                    self.simple_key_allowed = true;
                }
            } else {
                return Ok(());
            }
        }
    }

    /// Reads the comment at the position to the end of its line (`seen` is the index of its `#`). Returns the mark
    /// of the `#`.
    fn consume_comment(&mut self, seen: usize) -> Mark {
        let mut start = self.mark;
        loop {
            self.cache(1);
            if is_breakz(self.ch(0)) {
                if self.mark.index >= seen {
                    return start;
                }
                self.cache(2);
                self.skip_line();
            } else if self.mark.index >= seen {
                if self.mark.index == seen {
                    start = self.mark;
                }
                self.skip();
            } else {
                self.skip();
            }
        }
    }

    /// `scanComments`: the comment at the position, and the lines after it which hold only blanks and comments,
    /// up to the end of the last comment. Blanks between them are read whatever they are, tabs too. The comments are
    /// foot comments of the token before, or a head comment of the next one.
    fn scan_comments(&mut self, scan_mark: Mark) {
        let mut scan_mark = scan_mark;
        let token = match self.back {
            [Some(before), Some((TokenType::FlowEntry, _))] => before,
            [_, Some(last)] => last,
            _ => (TokenType::StreamStart, Mark::default()),
        };
        let mut token_mark = token.1;
        let mut start_mark = Mark::default();
        let mut next_indent = self.indent.max(0);
        let mut recent_empty = false;
        let mut first_empty = self.newlines <= 1;
        let mut line = self.mark.line;
        let mut column = self.mark.column;
        let mut text = false;
        let mut foot_line: isize = -1;
        if scan_mark.line > 0 {
            foot_line = self.mark.line as isize - self.newlines as isize + 1;
            if self.newlines == 0 && self.mark.column > 1 {
                foot_line += 1;
            }
        }
        let mut peek = 0;
        while peek < 512 {
            self.cache_peek(peek + 1);
            column += 1;
            let c = self.ch(peek);
            if is_blank(c) {
                peek += 1;
                continue;
            }
            let close_flow = self.flow_level > 0 && (c == ']' || c == '}');
            let end = Mark { index: self.mark.index + peek, line, column };
            if close_flow || is_breakz(c) {
                if close_flow || !recent_empty {
                    let start_column = start_mark.column as isize - 1;
                    if text
                        && (close_flow
                            || (first_empty
                                && ((start_mark.line as isize == foot_line && token.0 != TokenType::Value)
                                    || start_column < next_indent)))
                    {
                        if start_column < next_indent {
                            token_mark = start_mark;
                        }
                        self.comments.push(Comment {
                            scan_mark,
                            token_mark,
                            start_mark,
                            end_mark: end,
                            ..Comment::default()
                        });
                        scan_mark = end;
                        token_mark = scan_mark;
                        text = false;
                    }
                }
                if !is_break(c) {
                    break;
                }
                first_empty = false;
                recent_empty = true;
                column = 1;
                line += 1;
                peek += 1;
                continue;
            }
            if text && ((column as isize - 1) < next_indent && column != start_mark.column) {
                self.comments.push(Comment { scan_mark, token_mark, start_mark, end_mark: end, ..Comment::default() });
                scan_mark = end;
                token_mark = scan_mark;
                text = false;
            }
            if c != '#' {
                break;
            }
            if !text {
                // [Go] `column` was counted up before the `#` was looked at, so it is one past the `#`
                start_mark = end;
            }
            recent_empty = false;
            let seen = self.mark.index + peek;
            self.consume_comment(seen);
            text = true;
            // `peek = 0`, then the `peek++` of the loop
            peek = 1;
            column = 1;
            line = self.mark.line;
            next_indent = self.indent.max(0);
        }
        if text {
            let end_mark = Mark { index: (self.mark.index + peek).saturating_sub(1), line, column };
            self.comments.push(Comment {
                scan_mark,
                token_mark: start_mark,
                start_mark,
                end_mark,
                head: true,
                ..Comment::default()
            });
        }
    }

    /// `scanLineComment`: a comment after a token, on its line.
    fn scan_line_comment(&mut self, token_mark: Mark) {
        if self.newlines > 0 {
            return;
        }
        for peek in 0..512 {
            self.cache_peek(peek + 1);
            if is_blank(self.ch(peek)) {
                continue;
            }
            if self.ch(peek) == '#' {
                let seen = self.mark.index + peek;
                let start_mark = self.consume_comment(seen);
                self.comments.push(Comment {
                    scan_mark: token_mark,
                    token_mark,
                    start_mark,
                    end_mark: self.mark,
                    line: true,
                    ..Comment::default()
                });
            }
            break;
        }
    }

    /// `UnfoldComments`: the comments before the token go to the event, except a head comment before a BLOCK-END.
    fn unfold_comments(&mut self) {
        let Some(token) = self.tokens.front() else { return };
        let (typ, index) = (token.typ, token.start.index);
        while let Some(comment) = self.comments.get_mut(self.comments_head)
            && index >= comment.token_mark.index
        {
            if comment.head && typ == TokenType::BlockEnd {
                break;
            }
            *comment = Comment::default();
            self.comments_head += 1;
        }
    }

    fn scan_directive(&mut self) -> Result<Token> {
        let start = self.mark;
        self.skip();
        let name = self.scan_directive_name()?;
        let token = if name == "YAML" {
            let (major, minor) = self.scan_version_directive_value()?;
            let mut t = Token::new(TokenType::VersionDirective, start, self.mark);
            t.major = major;
            t.minor = minor;
            t
        } else if name == "TAG" {
            let (handle, prefix) = self.scan_tag_directive_value()?;
            let mut t = Token::new(TokenType::TagDirective, start, self.mark);
            t.value = handle;
            t.suffix = prefix;
            t
        } else {
            return fail("found unknown directive name", self.mark);
        };
        self.cache(1);
        while is_blank(self.ch(0)) {
            self.skip();
            self.cache(1);
        }
        if self.ch(0) == '#' {
            while !is_breakz(self.ch(0)) {
                self.skip();
                self.cache(1);
            }
        }
        if !is_breakz(self.ch(0)) {
            return fail("did not find expected comment or line break", self.mark);
        }
        if is_break(self.ch(0)) {
            self.cache(2);
            self.skip_line();
        }
        Ok(token)
    }

    fn scan_directive_name(&mut self) -> Result<String> {
        self.cache(1);
        let mut s = String::new();
        while is_alpha(self.ch(0)) {
            self.read(&mut s);
            self.cache(1);
        }
        if s.is_empty() {
            return fail("could not find expected directive name", self.mark);
        }
        if !is_blankz(self.ch(0)) {
            return fail("found unexpected non-alphabetical character", self.mark);
        }
        Ok(s)
    }

    fn scan_version_directive_value(&mut self) -> Result<(u32, u32)> {
        self.cache(1);
        while is_blank(self.ch(0)) {
            self.skip();
            self.cache(1);
        }
        let major = self.scan_version_directive_number()?;
        if self.ch(0) != '.' {
            return fail("did not find expected digit or '.' character", self.mark);
        }
        self.skip();
        let minor = self.scan_version_directive_number()?;
        Ok((major, minor))
    }

    fn scan_version_directive_number(&mut self) -> Result<u32> {
        self.cache(1);
        let (mut value, mut length) = (0u32, 0);
        while let Some(d) = self.ch(0).to_digit(10) {
            length += 1;
            if length > 2 {
                return fail("found extremely long version number", self.mark);
            }
            value = value * 10 + d;
            self.skip();
            self.cache(1);
        }
        if length == 0 {
            return fail("did not find expected version number", self.mark);
        }
        Ok(value)
    }

    fn scan_tag_directive_value(&mut self) -> Result<(String, String)> {
        self.cache(1);
        while is_blank(self.ch(0)) {
            self.skip();
            self.cache(1);
        }
        let handle = self.scan_tag_handle(true)?;
        self.cache(1);
        if !is_blank(self.ch(0)) {
            return fail("did not find expected whitespace", self.mark);
        }
        while is_blank(self.ch(0)) {
            self.skip();
            self.cache(1);
        }
        let prefix = self.scan_tag_uri(true, None)?;
        self.cache(1);
        if !is_blankz(self.ch(0)) {
            return fail("did not find expected whitespace or line break", self.mark);
        }
        Ok((handle, prefix))
    }

    fn scan_anchor(&mut self, typ: TokenType) -> Result<Token> {
        let start = self.mark;
        self.skip();
        self.cache(1);
        let mut s = String::new();
        while is_anchor_char(self.ch(0)) {
            self.read(&mut s);
            self.cache(1);
        }
        let end = self.mark;
        let c = self.ch(0);
        if s.is_empty() || !(is_blankz(c) || matches!(c, '?' | ':' | ',' | ']' | '}' | '%' | '@' | '`')) {
            return fail("did not find expected alphabetic or numeric character", self.mark);
        }
        let mut token = Token::new(typ, start, end);
        token.value = s;
        Ok(token)
    }

    fn scan_tag(&mut self) -> Result<Token> {
        let start = self.mark;
        self.cache(2);
        let (handle, suffix);
        if self.ch(1) == '<' {
            self.skip();
            self.skip();
            suffix = self.scan_tag_uri(true, None)?;
            if self.ch(0) != '>' {
                return fail("did not find the expected '>'", self.mark);
            }
            self.skip();
            handle = String::new();
        } else {
            let h = self.scan_tag_handle(false)?;
            if h.len() > 1 && h.starts_with('!') && h.ends_with('!') {
                suffix = self.scan_tag_uri(false, None)?;
                handle = h;
            } else {
                let s = self.scan_tag_uri(false, Some(&h))?;
                // `!foo` is the handle `!` and the suffix `foo`; a lone `!` is the suffix `!`
                if s.is_empty() {
                    (handle, suffix) = (String::new(), "!".to_string());
                } else {
                    (handle, suffix) = ("!".to_string(), s);
                }
            }
        }
        self.cache(1);
        if !is_blankz(self.ch(0)) {
            return fail("did not find expected whitespace or line break", self.mark);
        }
        let mut token = Token::new(TokenType::Tag, start, self.mark);
        token.value = handle;
        token.suffix = suffix;
        Ok(token)
    }

    fn scan_tag_handle(&mut self, directive: bool) -> Result<String> {
        self.cache(1);
        if self.ch(0) != '!' {
            return fail("did not find expected '!'", self.mark);
        }
        let mut s = String::new();
        self.read(&mut s);
        self.cache(1);
        while is_alpha(self.ch(0)) {
            self.read(&mut s);
            self.cache(1);
        }
        if self.ch(0) == '!' {
            self.read(&mut s);
        } else if directive && s != "!" {
            return fail("did not find expected '!'", self.mark);
        }
        Ok(s)
    }

    /// `scanTagURI`. `verbatim` is also the URI of a %TAG directive; `head` is the handle read before, whose
    /// characters after the `!` start the URI.
    fn scan_tag_uri(&mut self, verbatim: bool, head: Option<&str>) -> Result<String> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut has_tag = head.is_some_and(|h| !h.is_empty());
        if let Some(h) = head
            && h.len() > 1
        {
            bytes.extend_from_slice(&h.as_bytes()[1..]);
        }
        self.cache(1);
        while is_tag_uri_char(self.ch(0), verbatim) {
            if self.ch(0) == '%' {
                self.scan_uri_escapes(&mut bytes)?;
            } else {
                let mut s = String::new();
                self.read(&mut s);
                bytes.extend_from_slice(s.as_bytes());
            }
            self.cache(1);
            has_tag = true;
        }
        if !verbatim {
            let c = self.ch(0);
            if !is_blankz(c) && (' '..='~').contains(&c) {
                return fail(format!("found character '{c}' that is not allowed in a YAML tag"), self.mark);
            }
        }
        if !has_tag {
            return fail("did not find expected tag URI", self.mark);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn scan_uri_escapes(&mut self, bytes: &mut Vec<u8>) -> Result<()> {
        let mut w = 1024;
        while w > 0 {
            self.cache(3);
            let (h, l) = (self.ch(1).to_digit(16), self.ch(2).to_digit(16));
            let (Some(h), Some(l), '%') = (h, l, self.ch(0)) else {
                return fail("did not find URI escaped octet", self.mark);
            };
            let octet = ((h << 4) + l) as u8;
            if w == 1024 {
                w = utf8_width(octet);
                if w == 0 {
                    return fail("found an incorrect leading UTF-8 octet", self.mark);
                }
            } else if octet & 0xC0 != 0x80 {
                return fail("found an incorrect trailing UTF-8 octet", self.mark);
            }
            bytes.push(octet);
            self.skip();
            self.skip();
            self.skip();
            w -= 1;
        }
        Ok(())
    }

    fn scan_block_scalar(&mut self, literal: bool) -> Result<Token> {
        let start = self.mark;
        self.skip();
        self.cache(1);
        let mut chomping = 0;
        let mut increment: isize = 0;
        if matches!(self.ch(0), '+' | '-') {
            chomping = if self.ch(0) == '+' { 1 } else { -1 };
            self.skip();
            self.cache(1);
            if let Some(d) = self.ch(0).to_digit(10) {
                if d == 0 {
                    return fail("found an indentation indicator equal to 0", self.mark);
                }
                increment = d as isize;
                self.skip();
            }
        } else if let Some(d) = self.ch(0).to_digit(10) {
            if d == 0 {
                return fail("found an indentation indicator equal to 0", self.mark);
            }
            increment = d as isize;
            self.skip();
            self.cache(1);
            if matches!(self.ch(0), '+' | '-') {
                chomping = if self.ch(0) == '+' { 1 } else { -1 };
                self.skip();
            }
        }
        self.cache(1);
        while is_blank(self.ch(0)) {
            self.skip();
            self.cache(1);
        }
        if self.ch(0) == '#' {
            self.scan_line_comment(start);
            while !is_breakz(self.ch(0)) {
                self.skip();
                self.cache(1);
            }
        }
        if !is_breakz(self.ch(0)) {
            return fail("did not find expected comment or line break", self.mark);
        }
        if is_break(self.ch(0)) {
            self.cache(2);
            self.skip_line();
        }
        let mut end = self.mark;
        let mut indent: isize = match increment {
            0 => 0,
            _ if self.indent >= 0 => self.indent + increment,
            _ => increment + 1,
        };
        let (mut s, mut leading_break, mut trailing_breaks) = (String::new(), String::new(), String::new());
        self.scan_block_scalar_breaks(&mut indent, &mut trailing_breaks, &mut end)?;
        self.cache(1);
        let mut leading_blank = false;
        while self.mark.column as isize == indent && self.ch(0) != '\0' {
            let trailing_blank = is_blank(self.ch(0));
            if !literal && !leading_blank && !trailing_blank && leading_break.starts_with('\n') {
                if trailing_breaks.is_empty() {
                    s.push(' ');
                }
            } else {
                s.push_str(&leading_break);
            }
            leading_break.clear();
            s.push_str(&trailing_breaks);
            trailing_breaks.clear();
            leading_blank = is_blank(self.ch(0));
            while !is_breakz(self.ch(0)) {
                self.read(&mut s);
                self.cache(1);
            }
            self.cache(2);
            self.read_line(&mut leading_break);
            self.scan_block_scalar_breaks(&mut indent, &mut trailing_breaks, &mut end)?;
        }
        if chomping != -1 {
            s.push_str(&leading_break);
        }
        if chomping == 1 {
            s.push_str(&trailing_breaks);
        }
        let mut token = Token::new(TokenType::Scalar, start, end);
        token.value = s;
        token.style = if literal { ScalarStyle::Literal } else { ScalarStyle::Folded };
        Ok(token)
    }

    fn scan_block_scalar_breaks(&mut self, indent: &mut isize, breaks: &mut String, end: &mut Mark) -> Result<()> {
        *end = self.mark;
        let mut max_indent: isize = 0;
        loop {
            self.cache(1);
            while (*indent == 0 || (self.mark.column as isize) < *indent) && self.ch(0) == ' ' {
                self.skip();
                self.cache(1);
            }
            max_indent = max_indent.max(self.mark.column as isize);
            if (*indent == 0 || (self.mark.column as isize) < *indent) && self.ch(0) == '\t' {
                return fail("found a tab character where an indentation space is expected", self.mark);
            }
            if !is_break(self.ch(0)) {
                break;
            }
            self.cache(2);
            self.read_line(breaks);
            *end = self.mark;
        }
        if *indent == 0 {
            *indent = max_indent.max(self.indent + 1).max(1);
        }
        Ok(())
    }

    fn scan_flow_scalar(&mut self, single: bool) -> Result<Token> {
        let start = self.mark;
        self.skip();
        let (mut s, mut leading_break, mut trailing_breaks, mut whitespaces) =
            (String::new(), String::new(), String::new(), String::new());
        loop {
            self.cache(4);
            if self.is_document_indicator() {
                return fail("found unexpected document indicator", self.mark);
            }
            if self.ch(0) == '\0' {
                return fail("found unexpected end of stream", self.mark);
            }
            let mut leading_blanks = false;
            while !is_blankz(self.ch(0)) {
                let c = self.ch(0);
                if single && c == '\'' && self.ch(1) == '\'' {
                    s.push('\'');
                    self.skip();
                    self.skip();
                } else if (single && c == '\'') || (!single && c == '"') {
                    break;
                } else if !single && c == '\\' && is_break(self.ch(1)) {
                    self.cache(3);
                    self.skip();
                    self.skip_line();
                    leading_blanks = true;
                    break;
                } else if !single && c == '\\' {
                    let code_length = match self.ch(1) {
                        'x' => 2,
                        'u' => 4,
                        'U' => 8,
                        e => {
                            s.push(match e {
                                '0' => '\0',
                                'a' => '\x07',
                                'b' => '\x08',
                                't' | '\t' => '\t',
                                'n' => '\n',
                                'v' => '\x0B',
                                'f' => '\x0C',
                                'r' => '\r',
                                'e' => '\x1B',
                                ' ' => ' ',
                                '"' => '"',
                                '\'' => '\'',
                                '\\' => '\\',
                                'N' => '\u{85}',
                                '_' => '\u{A0}',
                                'L' => '\u{2028}',
                                'P' => '\u{2029}',
                                _ => return fail("found unknown escape character", self.mark),
                            });
                            0
                        }
                    };
                    self.skip();
                    self.skip();
                    if code_length > 0 {
                        self.cache(code_length);
                        let mut value: u32 = 0;
                        for k in 0..code_length {
                            let Some(d) = self.ch(k).to_digit(16) else {
                                return fail("did not find expected hexadecimal number", self.mark);
                            };
                            value = (value << 4) + d;
                        }
                        let Some(c) = char::from_u32(value) else {
                            return fail("found invalid Unicode character escape code", self.mark);
                        };
                        s.push(c);
                        for _ in 0..code_length {
                            self.skip();
                        }
                    }
                } else {
                    self.read(&mut s);
                }
                self.cache(2);
            }
            self.cache(1);
            if (single && self.ch(0) == '\'') || (!single && self.ch(0) == '"') {
                break;
            }
            while is_blank(self.ch(0)) || is_break(self.ch(0)) {
                if is_blank(self.ch(0)) {
                    if !leading_blanks {
                        self.read(&mut whitespaces);
                    } else {
                        self.skip();
                    }
                } else {
                    self.cache(2);
                    if !leading_blanks {
                        whitespaces.clear();
                        self.read_line(&mut leading_break);
                        leading_blanks = true;
                    } else {
                        self.read_line(&mut trailing_breaks);
                    }
                }
                self.cache(1);
            }
            if leading_blanks {
                if leading_break.starts_with('\n') {
                    if trailing_breaks.is_empty() {
                        s.push(' ');
                    } else {
                        s.push_str(&trailing_breaks);
                    }
                } else {
                    s.push_str(&leading_break);
                    s.push_str(&trailing_breaks);
                }
                trailing_breaks.clear();
                leading_break.clear();
            } else {
                s.push_str(&whitespaces);
                whitespaces.clear();
            }
        }
        self.skip();
        let mut token = Token::new(TokenType::Scalar, start, self.mark);
        token.value = s;
        token.style = if single { ScalarStyle::SingleQuoted } else { ScalarStyle::DoubleQuoted };
        Ok(token)
    }

    fn is_end_of_scalar_in_flow(&self) -> bool {
        match self.ch(0) {
            ',' | '[' | ']' | '{' | '}' => true,
            '?' => is_blankz(self.ch(1)),
            ':' => matches!(self.ch(1), ' ' | ',' | ']' | '}'),
            _ => false,
        }
    }

    fn scan_plain_scalar(&mut self) -> Result<Token> {
        let (mut s, mut leading_break, mut trailing_breaks, mut whitespaces) =
            (String::new(), String::new(), String::new(), String::new());
        let mut leading_blanks = false;
        let indent = self.indent + 1;
        let start = self.mark;
        let mut end = self.mark;
        loop {
            self.cache(4);
            if self.is_document_indicator() || self.ch(0) == '#' {
                break;
            }
            while !is_blankz(self.ch(0)) {
                if (self.ch(0) == ':' && is_blankz(self.ch(1)))
                    || (self.flow_level > 0 && self.is_end_of_scalar_in_flow())
                {
                    break;
                }
                if leading_blanks || !whitespaces.is_empty() {
                    if leading_blanks {
                        if leading_break.starts_with('\n') {
                            if trailing_breaks.is_empty() {
                                s.push(' ');
                            } else {
                                s.push_str(&trailing_breaks);
                            }
                        } else {
                            s.push_str(&leading_break);
                            s.push_str(&trailing_breaks);
                        }
                        trailing_breaks.clear();
                        leading_break.clear();
                        leading_blanks = false;
                    } else {
                        s.push_str(&whitespaces);
                        whitespaces.clear();
                    }
                }
                self.read(&mut s);
                end = self.mark;
                self.cache(2);
            }
            if !(is_blank(self.ch(0)) || is_break(self.ch(0))) {
                break;
            }
            self.cache(1);
            while is_blank(self.ch(0)) || is_break(self.ch(0)) {
                if is_blank(self.ch(0)) {
                    if leading_blanks && (self.mark.column as isize) < indent && self.ch(0) == '\t' {
                        return fail("found a tab character that violates indentation", self.mark);
                    }
                    if !leading_blanks {
                        self.read(&mut whitespaces);
                    } else {
                        self.skip();
                    }
                } else {
                    self.cache(2);
                    if !leading_blanks {
                        whitespaces.clear();
                        self.read_line(&mut leading_break);
                        leading_blanks = true;
                    } else {
                        self.read_line(&mut trailing_breaks);
                    }
                }
                self.cache(1);
            }
            if self.flow_level == 0 && (self.mark.column as isize) < indent {
                break;
            }
        }
        let mut token = Token::new(TokenType::Scalar, start, end);
        token.value = s;
        if leading_blanks {
            self.simple_key_allowed = true;
        }
        Ok(token)
    }

    // ---------------------------------------------------------------------------------------------------------
    // Parsing

    /// The next event (`Parse`). After an error, the same error again.
    pub(crate) fn parse(&mut self) -> Result<Event> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let r = self.state_machine();
        if let Err(e) = &r {
            self.error = Some(e.clone());
        }
        r
    }

    fn peek_token(&mut self) -> Result<&Token> {
        if !self.token_available {
            self.fetch_more_tokens()?;
        }
        self.unfold_comments();
        Ok(self.tokens.front().expect("the scanner keeps tokens in the queue"))
    }

    fn peek_type(&mut self) -> Result<(TokenType, Mark, Mark)> {
        let t = self.peek_token()?;
        Ok((t.typ, t.start, t.end))
    }

    /// `skipToken`, returning the token.
    fn skip_token(&mut self) -> Token {
        self.token_available = false;
        self.tokens_parsed += 1;
        let t = self.tokens.pop_front().expect("the parser skips a token it has peeked");
        self.stream_end_produced = t.typ == TokenType::StreamEnd;
        t
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop().unwrap_or(State::End);
    }

    fn state_machine(&mut self) -> Result<Event> {
        match self.state {
            State::StreamStart => self.parse_stream_start(),
            State::ImplicitDocumentStart => self.parse_document_start(true),
            State::DocumentStart => self.parse_document_start(false),
            State::DocumentContent => self.parse_document_content(),
            State::DocumentEnd => self.parse_document_end(),
            State::BlockNode => self.parse_node(true, false),
            State::BlockSequenceFirstEntry => self.parse_block_sequence_entry(true),
            State::BlockSequenceEntry => self.parse_block_sequence_entry(false),
            State::IndentlessSequenceEntry => self.parse_indentless_sequence_entry(),
            State::BlockMappingFirstKey => self.parse_block_mapping_key(true),
            State::BlockMappingKey => self.parse_block_mapping_key(false),
            State::BlockMappingValue => self.parse_block_mapping_value(),
            State::FlowSequenceFirstEntry => self.parse_flow_sequence_entry(true),
            State::FlowSequenceEntry => self.parse_flow_sequence_entry(false),
            State::FlowSequenceEntryMappingKey => self.parse_flow_sequence_entry_mapping_key(),
            State::FlowSequenceEntryMappingValue => self.parse_flow_sequence_entry_mapping_value(),
            State::FlowSequenceEntryMappingEnd => self.parse_flow_sequence_entry_mapping_end(),
            State::FlowMappingFirstKey => self.parse_flow_mapping_key(true),
            State::FlowMappingKey => self.parse_flow_mapping_key(false),
            State::FlowMappingValue => self.parse_flow_mapping_value(false),
            State::FlowMappingEmptyValue => self.parse_flow_mapping_value(true),
            State::End => Ok(Event::new(EventType::StreamEnd, self.mark)),
        }
    }

    fn parse_stream_start(&mut self) -> Result<Event> {
        let (typ, start, _) = self.peek_type()?;
        if typ != TokenType::StreamStart {
            return fail("did not find expected <stream-start>", start);
        }
        self.state = State::ImplicitDocumentStart;
        self.skip_token();
        Ok(Event::new(EventType::StreamStart, start))
    }

    fn parse_document_start(&mut self, implicit: bool) -> Result<Event> {
        let (mut typ, mut start, _) = self.peek_type()?;
        while typ == TokenType::DocumentEnd {
            self.skip_token();
            (typ, start, _) = self.peek_type()?;
        }
        if implicit
            && !matches!(
                typ,
                TokenType::VersionDirective | TokenType::TagDirective | TokenType::DocumentStart | TokenType::StreamEnd
            )
        {
            self.process_directives()?;
            self.states.push(State::DocumentEnd);
            self.state = State::BlockNode;
            Ok(Event::new(EventType::DocumentStart, start))
        } else if typ != TokenType::StreamEnd {
            self.process_directives()?;
            let (typ, token_start, _) = self.peek_type()?;
            if typ != TokenType::DocumentStart {
                return fail("did not find expected <document start>", token_start);
            }
            self.states.push(State::DocumentEnd);
            self.state = State::DocumentContent;
            self.skip_token();
            Ok(Event::new(EventType::DocumentStart, start))
        } else {
            self.state = State::End;
            self.skip_token();
            Ok(Event::new(EventType::StreamEnd, start))
        }
    }

    fn parse_document_content(&mut self) -> Result<Event> {
        let (typ, start, _) = self.peek_type()?;
        if matches!(
            typ,
            TokenType::VersionDirective
                | TokenType::TagDirective
                | TokenType::DocumentStart
                | TokenType::DocumentEnd
                | TokenType::StreamEnd
        ) {
            self.pop_state();
            return Ok(empty_scalar(start));
        }
        self.parse_node(true, false)
    }

    fn parse_document_end(&mut self) -> Result<Event> {
        let (typ, start, _) = self.peek_type()?;
        if typ == TokenType::DocumentEnd {
            self.skip_token();
        }
        self.tag_directives.clear();
        self.state = State::DocumentStart;
        Ok(Event::new(EventType::DocumentEnd, start))
    }

    fn process_directives(&mut self) -> Result<()> {
        let mut version = false;
        let mut own: Vec<String> = Vec::new();
        loop {
            let (typ, start, _) = self.peek_type()?;
            match typ {
                TokenType::VersionDirective => {
                    if version {
                        return fail("found duplicate %YAML directive", start);
                    }
                    let t = self.peek_token()?;
                    if t.major != 1 || t.minor != 1 {
                        return fail("found incompatible YAML document", start);
                    }
                    version = true;
                }
                TokenType::TagDirective => {
                    let t = self.peek_token()?;
                    let (handle, prefix) = (t.value.clone(), t.suffix.clone());
                    if own.contains(&handle) || self.tag_directives.iter().any(|(h, _)| *h == handle) {
                        return fail("found duplicate %TAG directive", start);
                    }
                    own.push(handle.clone());
                    self.tag_directives.push((handle, prefix));
                }
                _ => break,
            }
            self.skip_token();
        }
        for (handle, prefix) in [("!", "!"), ("!!", "tag:yaml.org,2002:")] {
            if !self.tag_directives.iter().any(|(h, _)| h == handle) {
                self.tag_directives.push((handle.to_string(), prefix.to_string()));
            }
        }
        Ok(())
    }

    fn parse_node(&mut self, block: bool, indentless_sequence: bool) -> Result<Event> {
        let (typ, token_start, _) = self.peek_type()?;
        if typ == TokenType::Alias {
            self.pop_state();
            let t = self.skip_token();
            let mut e = Event::new(EventType::Alias, t.start);
            e.anchor = t.value;
            return Ok(e);
        }
        let mut start = token_start;
        let mut anchor = String::new();
        let mut tag_token: Option<(String, String, Mark)> = None;
        match typ {
            TokenType::Anchor => {
                let t = self.skip_token();
                anchor = t.value;
                start = t.start;
                if self.peek_type()?.0 == TokenType::Tag {
                    let t = self.skip_token();
                    tag_token = Some((t.value, t.suffix, t.start));
                }
            }
            TokenType::Tag => {
                let t = self.skip_token();
                start = t.start;
                tag_token = Some((t.value, t.suffix, t.start));
                if self.peek_type()?.0 == TokenType::Anchor {
                    anchor = self.skip_token().value;
                }
            }
            _ => {}
        }
        let mut tag = String::new();
        if let Some((handle, suffix, tag_mark)) = tag_token {
            if handle.is_empty() {
                tag = suffix;
            } else {
                match self.tag_directives.iter().find(|(h, _)| *h == handle) {
                    Some((_, prefix)) => tag = format!("{prefix}{suffix}"),
                    None => return fail("found undefined tag handle", tag_mark),
                }
                if tag.is_empty() {
                    return fail("found undefined tag handle", tag_mark);
                }
            }
        }
        let (typ, token_start, _) = self.peek_type()?;
        let event = |typ: EventType, anchor: String, tag: String| {
            let mut e = Event::new(typ, start);
            e.anchor = anchor;
            e.tag = tag;
            e
        };
        if indentless_sequence && typ == TokenType::BlockEntry {
            self.state = State::IndentlessSequenceEntry;
            return Ok(event(EventType::SequenceStart, anchor, tag));
        }
        match typ {
            TokenType::Scalar => {
                self.pop_state();
                let t = self.skip_token();
                let mut e = event(EventType::Scalar, anchor, tag);
                e.token_start = t.start;
                e.end = t.end;
                e.value = t.value;
                e.style = t.style;
                Ok(e)
            }
            TokenType::FlowSequenceStart => {
                self.state = State::FlowSequenceFirstEntry;
                let mut e = event(EventType::SequenceStart, anchor, tag);
                e.flow = true;
                Ok(e)
            }
            TokenType::FlowMappingStart => {
                self.state = State::FlowMappingFirstKey;
                let mut e = event(EventType::MappingStart, anchor, tag);
                e.flow = true;
                Ok(e)
            }
            TokenType::BlockSequenceStart if block => {
                self.state = State::BlockSequenceFirstEntry;
                Ok(event(EventType::SequenceStart, anchor, tag))
            }
            TokenType::BlockMappingStart if block => {
                self.state = State::BlockMappingFirstKey;
                Ok(event(EventType::MappingStart, anchor, tag))
            }
            _ if !anchor.is_empty() || !tag.is_empty() => {
                self.pop_state();
                Ok(event(EventType::Scalar, anchor, tag))
            }
            _ => fail("did not find expected node content", token_start),
        }
    }

    fn parse_block_sequence_entry(&mut self, first: bool) -> Result<Event> {
        if first {
            let (_, start, _) = self.peek_type()?;
            self.marks.push(start);
            self.skip_token();
        }
        let (typ, start, end) = self.peek_type()?;
        if typ == TokenType::BlockEntry {
            self.skip_token();
            let (typ, _, _) = self.peek_type()?;
            if typ != TokenType::BlockEntry && typ != TokenType::BlockEnd {
                self.states.push(State::BlockSequenceEntry);
                return self.parse_node(true, false);
            }
            self.state = State::BlockSequenceEntry;
            return Ok(empty_scalar(end));
        }
        if typ == TokenType::BlockEnd {
            self.pop_state();
            self.marks.pop();
            self.skip_token();
            return Ok(Event::new(EventType::SequenceEnd, start));
        }
        self.marks.pop();
        fail("did not find expected '-' indicator", start)
    }

    fn parse_indentless_sequence_entry(&mut self) -> Result<Event> {
        let (typ, start, end) = self.peek_type()?;
        if typ == TokenType::BlockEntry {
            self.skip_token();
            let (typ, _, _) = self.peek_type()?;
            if !matches!(typ, TokenType::BlockEntry | TokenType::Key | TokenType::Value | TokenType::BlockEnd) {
                self.states.push(State::IndentlessSequenceEntry);
                return self.parse_node(true, false);
            }
            self.state = State::IndentlessSequenceEntry;
            return Ok(empty_scalar(end));
        }
        self.pop_state();
        Ok(Event::new(EventType::SequenceEnd, start))
    }

    fn parse_block_mapping_key(&mut self, first: bool) -> Result<Event> {
        if first {
            let (_, start, _) = self.peek_type()?;
            self.marks.push(start);
            self.skip_token();
        }
        let (typ, start, end) = self.peek_type()?;
        match typ {
            TokenType::Key => {
                self.skip_token();
                let (typ, _, _) = self.peek_type()?;
                if !matches!(typ, TokenType::Key | TokenType::Value | TokenType::BlockEnd) {
                    self.states.push(State::BlockMappingValue);
                    return self.parse_node(true, true);
                }
                self.state = State::BlockMappingValue;
                Ok(empty_scalar(end))
            }
            TokenType::BlockEnd => {
                self.pop_state();
                self.marks.pop();
                self.skip_token();
                Ok(Event::new(EventType::MappingEnd, start))
            }
            _ => {
                self.marks.pop();
                fail("did not find expected key", start)
            }
        }
    }

    fn parse_block_mapping_value(&mut self) -> Result<Event> {
        let (typ, start, end) = self.peek_type()?;
        if typ == TokenType::Value {
            self.skip_token();
            let (typ, _, _) = self.peek_type()?;
            if !matches!(typ, TokenType::Key | TokenType::Value | TokenType::BlockEnd) {
                self.states.push(State::BlockMappingKey);
                return self.parse_node(true, true);
            }
            self.state = State::BlockMappingKey;
            return Ok(empty_scalar(end));
        }
        self.state = State::BlockMappingKey;
        Ok(empty_scalar(start))
    }

    fn parse_flow_sequence_entry(&mut self, first: bool) -> Result<Event> {
        if first {
            let (_, start, _) = self.peek_type()?;
            self.marks.push(start);
            self.skip_token();
        }
        let (mut typ, mut start, _) = self.peek_type()?;
        if typ != TokenType::FlowSequenceEnd {
            if !first {
                if typ == TokenType::FlowEntry {
                    self.skip_token();
                    (typ, start, _) = self.peek_type()?;
                } else {
                    self.marks.pop();
                    return fail("did not find expected ',' or ']'", start);
                }
            }
            if typ == TokenType::Key {
                self.state = State::FlowSequenceEntryMappingKey;
                self.skip_token();
                let mut e = Event::new(EventType::MappingStart, start);
                e.flow = true;
                return Ok(e);
            } else if typ != TokenType::FlowSequenceEnd {
                self.states.push(State::FlowSequenceEntry);
                return self.parse_node(false, false);
            }
        }
        self.pop_state();
        self.marks.pop();
        self.skip_token();
        Ok(Event::new(EventType::SequenceEnd, start))
    }

    fn parse_flow_sequence_entry_mapping_key(&mut self) -> Result<Event> {
        let (typ, _, end) = self.peek_type()?;
        if !matches!(typ, TokenType::Value | TokenType::FlowEntry | TokenType::FlowSequenceEnd) {
            self.states.push(State::FlowSequenceEntryMappingValue);
            return self.parse_node(false, false);
        }
        // [Go] the token after the `?` (a `:`, `,` or `]`) is skipped
        self.skip_token();
        self.state = State::FlowSequenceEntryMappingValue;
        Ok(empty_scalar(end))
    }

    fn parse_flow_sequence_entry_mapping_value(&mut self) -> Result<Event> {
        let (typ, start, _) = self.peek_type()?;
        if typ == TokenType::Value {
            self.skip_token();
            let (typ, _, _) = self.peek_type()?;
            if typ != TokenType::FlowEntry && typ != TokenType::FlowSequenceEnd {
                self.states.push(State::FlowSequenceEntryMappingEnd);
                return self.parse_node(false, false);
            }
            // [Go] `token` is shadowed in the branch: the empty value is at the `:`, unlike in a flow mapping
        }
        self.state = State::FlowSequenceEntryMappingEnd;
        Ok(empty_scalar(start))
    }

    fn parse_flow_sequence_entry_mapping_end(&mut self) -> Result<Event> {
        let (_, start, _) = self.peek_type()?;
        self.state = State::FlowSequenceEntry;
        Ok(Event::new(EventType::MappingEnd, start))
    }

    fn parse_flow_mapping_key(&mut self, first: bool) -> Result<Event> {
        if first {
            let (_, start, _) = self.peek_type()?;
            self.marks.push(start);
            self.skip_token();
        }
        let (mut typ, mut start, _) = self.peek_type()?;
        if typ != TokenType::FlowMappingEnd {
            if !first {
                if typ == TokenType::FlowEntry {
                    self.skip_token();
                    (typ, start, _) = self.peek_type()?;
                } else {
                    self.marks.pop();
                    return fail("did not find expected ',' or '}'", start);
                }
            }
            if typ == TokenType::Key {
                self.skip_token();
                let (typ, start, _) = self.peek_type()?;
                if !matches!(typ, TokenType::Value | TokenType::FlowEntry | TokenType::FlowMappingEnd) {
                    self.states.push(State::FlowMappingValue);
                    return self.parse_node(false, false);
                }
                self.state = State::FlowMappingValue;
                return Ok(empty_scalar(start));
            } else if typ != TokenType::FlowMappingEnd {
                self.states.push(State::FlowMappingEmptyValue);
                return self.parse_node(false, false);
            }
        }
        self.pop_state();
        self.marks.pop();
        self.skip_token();
        Ok(Event::new(EventType::MappingEnd, start))
    }

    fn parse_flow_mapping_value(&mut self, empty: bool) -> Result<Event> {
        let (typ, mut start, _) = self.peek_type()?;
        if empty {
            self.state = State::FlowMappingKey;
            return Ok(empty_scalar(start));
        }
        if typ == TokenType::Value {
            self.skip_token();
            let (typ, next_start, _) = self.peek_type()?;
            if typ != TokenType::FlowEntry && typ != TokenType::FlowMappingEnd {
                self.states.push(State::FlowMappingKey);
                return self.parse_node(false, false);
            }
            start = next_start;
        }
        self.state = State::FlowMappingKey;
        Ok(empty_scalar(start))
    }
}

/// `processEmptyScalar`
fn empty_scalar(mark: Mark) -> Event {
    Event::new(EventType::Scalar, mark)
}
