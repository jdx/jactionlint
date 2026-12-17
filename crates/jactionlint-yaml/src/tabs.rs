//! The tabs which yaml.v4 rejects. saphyr-parser and libyaml, whose scanner yaml.v4 uses, disagree about tabs:
//! libyaml skips a tab between tokens only in a flow collection or where no simple key may start, so a tab which
//! starts a line or follows `-`, `?` or a `:` without a key is "found character that cannot start any token". It
//! also rejects a tab in the indentation of a plain scalar's continuation line or of a block scalar. saphyr rejects
//! other tabs, with other messages and positions, and accepts some which libyaml rejects.
//!
//! [`scan`] follows libyaml's scanner (internal/libyaml/scanner.go of go.yaml.in/yaml/v4) over the stream: the flow
//! level, the indentation, where a simple key may start, the simple keys and the tokens it inserts, and the comments
//! it reads ahead. It stops at the first error of the scanner. When that is a tab error, it keeps what decides
//! whether yaml.v4's parser gets to see it: the tokens before it, and how far ahead the scanner reads for each
//! token which the parser asks for.

use crate::is_line_break;

/// `isAlpha`: the characters of a directive's name and of a tag handle.
fn is_alpha(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// The tokens of libyaml which [`scan`] keeps apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    StreamStart,
    StreamEnd,
    /// `%YAML` or `%TAG`
    Directive,
    DocumentStart,
    DocumentEnd,
    BlockEntry,
    FlowEntry,
    FlowSequenceStart,
    BlockEnd,
    Other,
}

/// A possible simple key (`SimpleKey`): the scanner inserts a KEY token at `token_number` if a `:` follows on the
/// same line. `line` is 0 for none, as libyaml's zero value.
#[derive(Debug, Clone, Copy, Default)]
struct SimpleKey {
    required: bool,
    flow_level: usize,
    token_number: usize,
    line: usize,
    column: usize,
}

/// A tab which yaml.v4's scanner stops at.
#[derive(Debug, Clone)]
pub(crate) struct TabError {
    pub message: &'static str,
    pub line: usize,
    pub column: usize,
    /// The index of the tab in characters.
    pub index: usize,
    /// The start (line, column) of each token before the fetch which fails, in the order of the stream, and
    /// whether it is a BLOCK-END.
    tokens: Vec<(usize, usize, bool)>,
    /// For each fetch of tokens up to the one which fails: the number of tokens before it, and the token number of
    /// the first possible simple key then.
    fetches: Vec<(usize, Option<usize>)>,
    /// The token which ends the first document (`...`, or the `---` of the next one), if it comes before the tab.
    document_end: Option<usize>,
}

impl TabError {
    /// Whether yaml.v4's scanner gets to the tab before its parser is done with the token at `head`. To give the
    /// parser a token, the scanner fetches until it holds two more, and until the token is not a possible simple
    /// key, which only a later `:` would confirm (`fetchMoreTokens`).
    fn reached_by(&self, head: usize) -> bool {
        let mut fetched = 0;
        for h in 0..=head {
            while let Some(&(tokens, key)) = self.fetches.get(fetched) {
                if tokens > h + 2 && key != Some(h) {
                    break;
                }
                fetched += 1;
            }
            if fetched == self.fetches.len() {
                return true;
            }
        }
        false
    }

    /// Whether yaml.v4 reports this error rather than `error`, the first error of saphyr-parser on the source before
    /// the tab, or None when it reads the first document of that source.
    pub fn wins_over(&self, error: Option<(usize, usize)>) -> bool {
        let Some(at) = error else {
            // The parser stops at the end of the first document
            return self.document_end.is_none_or(|end| self.reached_by(end));
        };
        if at >= (self.line, self.column) {
            return true;
        }
        // BLOCK-END is at the end of the token before, and the parser reports no error at one
        match self.tokens.iter().position(|&(line, column, block_end)| !block_end && (line, column) >= at) {
            // An error of the parser at a token which the scanner had read
            Some(i) if (self.tokens[i].0, self.tokens[i].1) == at => self.reached_by(i),
            // An error of the scanner inside a token before the tab
            Some(_) => false,
            // An error at the token whose scan fails, or a later one
            None => true,
        }
    }
}

/// What [`scan`] found.
pub(crate) struct Scan {
    /// The source with the tabs which libyaml skips as separation, such as those in a flow collection, between a
    /// key and its value, or before a comment, replaced with spaces, or None when there is none. Such a tab is no
    /// part of any value, and saphyr rejects some of them.
    pub text: Option<String>,
    pub error: Option<TabError>,
}

/// Why the scan stopped before the end.
enum Stop {
    Tab(&'static str),
    /// Another error of libyaml's scanner. yaml.v4 does not get to a tab after it.
    Other,
}

type Result<T = ()> = std::result::Result<T, Stop>;

const CANNOT_START: &str = "found character that cannot start any token";
const PLAIN_TAB: &str = "found a tab character that violates indentation";
const BLOCK_TAB: &str = "found a tab character where an indentation space is expected";

/// Follows libyaml's scanner over the source. See the module documentation.
pub(crate) fn scan(src: &str) -> Scan {
    let chars: Vec<char> = src.chars().collect();
    let mut s = Scanner {
        chars: &chars,
        i: 0,
        line: 1,
        column: 1,
        newlines: 0,
        tokens: Vec::new(),
        fetches: Vec::new(),
        flow_level: 0,
        indent: -1,
        indents: Vec::new(),
        allowed: true,
        key: SimpleKey::default(),
        key_possible: false,
        key_stack: Vec::new(),
        separation: Vec::new(),
        pending: Vec::new(),
        document_started: false,
        content: false,
        document_end: None,
    };
    let mut error = None;
    loop {
        match s.fetch_next_token() {
            Ok(true) => continue,
            Ok(false) => break,
            Err(Stop::Tab(message)) => {
                error = Some(TabError {
                    message,
                    line: s.line,
                    column: s.column,
                    index: s.i,
                    tokens: s.tokens.iter().map(|&(t, line, column)| (line, column, t == Token::BlockEnd)).collect(),
                    fetches: std::mem::take(&mut s.fetches),
                    document_end: s.document_end,
                });
                break;
            }
            Err(Stop::Other) => break,
        }
    }
    let separation = std::mem::take(&mut s.separation);
    let text = (!separation.is_empty()).then(|| {
        let mut chars = chars;
        for i in separation {
            chars[i] = ' ';
        }
        chars.into_iter().collect()
    });
    Scan { text, error }
}

struct Scanner<'a> {
    chars: &'a [char],
    i: usize,
    /// 1-based, as libyaml's marks in yaml.v4
    line: usize,
    column: usize,
    /// The line breaks since the last character which is not a blank
    newlines: usize,
    /// The tokens so far with their start, in the order of the stream
    tokens: Vec<(Token, usize, usize)>,
    fetches: Vec<(usize, Option<usize>)>,
    flow_level: usize,
    /// The column of the innermost block collection, -1 for none
    indent: i64,
    indents: Vec<i64>,
    /// `simple_key_allowed`
    allowed: bool,
    key: SimpleKey,
    key_possible: bool,
    key_stack: Vec<SimpleKey>,
    /// The indexes of the tabs which separate tokens
    separation: Vec<usize>,
    /// Tabs after the text of a scalar on its line: part of the value if more text follows on the line, else
    /// separation
    pending: Vec<usize>,
    document_started: bool,
    content: bool,
    document_end: Option<usize>,
}

impl Scanner<'_> {
    /// The character `k` ahead, or NUL past the end like libyaml's buffer. The decoder rejects NUL in the text.
    fn at(&self, k: usize) -> char {
        self.chars.get(self.i + k).copied().unwrap_or('\0')
    }

    fn is_blank(&self, k: usize) -> bool {
        matches!(self.at(k), ' ' | '\t')
    }

    fn is_break(&self, k: usize) -> bool {
        is_line_break(self.at(k))
    }

    fn is_breakz(&self, k: usize) -> bool {
        self.is_break(k) || self.at(k) == '\0'
    }

    fn is_blankz(&self, k: usize) -> bool {
        self.is_blank(k) || self.is_breakz(k)
    }

    fn at_end(&self) -> bool {
        self.i >= self.chars.len()
    }

    /// `skip`, `read`, `skipLine` and `readLine`: a line break moves to the next line, a CRLF at once.
    fn bump(&mut self) {
        let c = self.at(0);
        if self.at_end() {
            return;
        }
        if is_line_break(c) {
            self.i += if c == '\r' && self.at(1) == '\n' { 2 } else { 1 };
            self.line += 1;
            self.column = 1;
            self.newlines += 1;
        } else {
            if !matches!(c, ' ' | '\t') {
                self.newlines = 0;
            }
            self.i += 1;
            self.column += 1;
        }
    }

    fn document_indicator(&self) -> bool {
        self.column == 1
            && matches!(self.at(0), '-' | '.')
            && self.at(1) == self.at(0)
            && self.at(2) == self.at(0)
            && self.is_blankz(3)
    }

    fn push(&mut self, token: Token, line: usize, column: usize) {
        self.insert(self.tokens.len(), token, line, column);
    }

    fn insert(&mut self, at: usize, token: Token, line: usize, column: usize) {
        match token {
            Token::StreamStart | Token::StreamEnd => {}
            // The directives of the next document end the first one, as `---` does
            Token::Directive if !self.content && !self.document_started => {}
            Token::DocumentStart if !self.content && !self.document_started => self.document_started = true,
            Token::Directive | Token::DocumentStart | Token::DocumentEnd => {
                if (self.content || self.document_started) && self.document_end.is_none() {
                    self.document_end = Some(at);
                }
            }
            _ => self.content = true,
        }
        self.tokens.insert(at.min(self.tokens.len()), (token, line, column));
    }

    fn first_key(&self) -> Option<usize> {
        match self.key_stack.first() {
            Some(k) => Some(k.token_number),
            None => self.key_possible.then_some(self.key.token_number),
        }
    }

    /// `fetchNextToken`. False after STREAM-END.
    fn fetch_next_token(&mut self) -> Result<bool> {
        self.fetches.push((self.tokens.len(), self.first_key()));
        if self.fetches.len() == 1 {
            self.push(Token::StreamStart, 1, 1);
            return Ok(true);
        }
        let scan = (self.line, self.column);
        self.scan_to_next_token();
        self.unroll_indent(self.column as i64, scan);
        if self.at_end() {
            if self.column != 1 {
                self.column = 1;
                self.line += 1;
            }
            self.unroll_indent(-1, (self.line, self.column));
            self.remove_simple_key()?;
            self.push(Token::StreamEnd, self.line, self.column);
            return Ok(false);
        }
        let c = self.at(0);
        if self.column == 1 && c == '%' {
            // `fetchDirective`: the directive reads its line to the line break
            self.unroll_indent(-1, (self.line, self.column));
            self.remove_simple_key()?;
            self.allowed = false;
            let start = (self.line, self.column);
            self.scan_directive()?;
            self.push(Token::Directive, start.0, start.1);
            return Ok(true);
        }
        if self.document_indicator() {
            self.unroll_indent(-1, (self.line, self.column));
            self.remove_simple_key()?;
            self.allowed = false;
            let start = (self.line, self.column);
            for _ in 0..3 {
                self.bump();
            }
            let token = if c == '-' { Token::DocumentStart } else { Token::DocumentEnd };
            self.push(token, start.0, start.1);
            return Ok(true);
        }
        let start = (self.line, self.column);
        match c {
            '[' | '{' => {
                self.save_simple_key()?;
                self.flow_level += 1;
                if self.key_possible {
                    self.key_stack.push(self.key);
                }
                self.key = SimpleKey::default();
                self.allowed = true;
                self.bump();
                let token = if c == '[' { Token::FlowSequenceStart } else { Token::Other };
                self.push(token, start.0, start.1);
            }
            ']' | '}' => {
                self.remove_simple_key()?;
                if self.flow_level > 0 {
                    self.flow_level -= 1;
                    let level = self.flow_level;
                    if let Some(key) = self.key_stack.pop_if(|k| k.flow_level == level) {
                        self.key = key;
                        self.key_possible = true;
                    }
                }
                self.allowed = false;
                self.bump();
                self.push(Token::Other, start.0, start.1);
            }
            ',' => {
                self.remove_simple_key()?;
                self.allowed = true;
                self.bump();
                self.push(Token::FlowEntry, start.0, start.1);
            }
            '-' if self.is_blankz(1) => {
                if self.flow_level == 0 {
                    if !self.allowed {
                        return Err(Stop::Other);
                    }
                    self.roll_indent(self.column as i64, None, start);
                }
                self.remove_simple_key()?;
                self.allowed = true;
                self.bump();
                self.push(Token::BlockEntry, start.0, start.1);
            }
            '?' if self.is_blankz(1) => {
                if self.flow_level == 0 {
                    if !self.allowed {
                        return Err(Stop::Other);
                    }
                    self.roll_indent(self.column as i64, None, start);
                }
                self.remove_simple_key()?;
                self.allowed = self.flow_level == 0;
                self.bump();
                self.push(Token::Other, start.0, start.1);
            }
            ':' if (self.flow_level > 0 && !self.after_flow_sequence_entry()) || self.is_blankz(1) => {
                self.fetch_value()?
            }
            '*' | '&' => {
                self.save_simple_key()?;
                self.allowed = false;
                self.scan_anchor()?;
                self.push(Token::Other, start.0, start.1);
            }
            '!' => {
                self.save_simple_key()?;
                self.allowed = false;
                self.scan_tag()?;
                self.push(Token::Other, start.0, start.1);
            }
            '|' | '>' if self.flow_level == 0 => {
                self.remove_simple_key()?;
                self.allowed = true;
                self.scan_block_scalar()?;
                self.push(Token::Other, start.0, start.1);
            }
            '\'' | '"' => {
                self.save_simple_key()?;
                self.allowed = false;
                self.scan_quoted_scalar(c == '\'')?;
                self.push(Token::Other, start.0, start.1);
            }
            _ if self.starts_plain_scalar() => {
                self.save_simple_key()?;
                self.allowed = false;
                self.scan_plain_scalar()?;
                self.push(Token::Other, start.0, start.1);
            }
            '\t' => return Err(Stop::Tab(CANNOT_START)),
            _ => return Err(Stop::Other),
        }
        // A comment after the token on its line, except after `-`
        if self.tokens.last().is_some_and(|t| t.0 != Token::BlockEntry) {
            self.scan_line_comment();
        }
        Ok(true)
    }

    fn starts_plain_scalar(&self) -> bool {
        let c = self.at(0);
        !(self.is_blankz(0) || "-?:,[]{}#&*!|>'\"%@`".contains(c))
            || (c == '-' && !self.is_blank(1))
            || (matches!(c, '?' | ':') && !self.is_blankz(1))
    }

    /// `isFlowSequence`: the token before is `[` or `,`.
    fn after_flow_sequence_entry(&self) -> bool {
        self.tokens.last().is_some_and(|t| matches!(t.0, Token::FlowEntry | Token::FlowSequenceStart))
    }

    /// `scanToNextToken`: blanks, comments and line breaks. A tab is skipped only in a flow collection or where no
    /// simple key may start.
    fn scan_to_next_token(&mut self) {
        loop {
            if self.column == 1 && self.at(0) == '\u{feff}' {
                self.bump();
            }
            while self.at(0) == ' ' || ((self.flow_level > 0 || !self.allowed) && self.at(0) == '\t') {
                if self.at(0) == '\t' {
                    self.separation.push(self.i);
                }
                self.bump();
            }
            if self.at(0) == '#' {
                self.scan_comments();
            }
            if !self.is_break(0) {
                return;
            }
            self.bump();
            if self.flow_level == 0 {
                self.allowed = true;
            }
        }
    }

    /// `scanComments`, from a `#`: it reads that comment, and the comments of the lines after it with only blanks
    /// before them, which skips the blanks there, tabs too.
    fn scan_comments(&mut self) {
        let mut peek = 0;
        while peek < 512 {
            if self.is_blank(peek) {
                peek += 1;
                continue;
            }
            let c = self.at(peek);
            if (self.flow_level > 0 && matches!(c, ']' | '}')) || self.is_breakz(peek) {
                if !self.is_break(peek) {
                    return;
                }
                peek += 1;
                continue;
            }
            if c != '#' {
                return;
            }
            self.read_comment(self.i + peek);
            // `peek = 0` and the `peek++` of the loop
            peek = 1;
        }
    }

    /// `scanLineComment`: a comment after blanks on the line of the token just read.
    fn scan_line_comment(&mut self) {
        if self.newlines > 0 {
            return;
        }
        let blanks = (0..512).take_while(|&k| self.is_blank(k)).count();
        if blanks < 512 && self.at(blanks) == '#' {
            self.read_comment(self.i + blanks);
        }
    }

    /// Reads to the comment which starts at `seen`, then the comment to the end of its line.
    fn read_comment(&mut self, seen: usize) {
        loop {
            if self.is_breakz(0) {
                if self.i >= seen || self.at_end() {
                    return;
                }
            } else if self.i < seen && self.at(0) == '\t' {
                self.separation.push(self.i);
            }
            self.bump();
        }
    }

    fn save_simple_key(&mut self) -> Result {
        let required = self.flow_level == 0 && self.indent == self.column as i64;
        if self.allowed {
            self.remove_simple_key()?;
            self.key_possible = true;
            self.key = SimpleKey {
                required,
                flow_level: self.flow_level,
                token_number: self.tokens.len(),
                line: self.line,
                column: self.column,
            };
        }
        Ok(())
    }

    /// `removeSimpleKey`: a required key which is not one is "could not find expected ':'".
    fn remove_simple_key(&mut self) -> Result {
        if self.key.required {
            return Err(Stop::Other);
        }
        self.key_possible = false;
        Ok(())
    }

    /// `rollIndent`: BLOCK-SEQUENCE-START or BLOCK-MAPPING-START, at `number` or at the end.
    fn roll_indent(&mut self, column: i64, number: Option<usize>, at: (usize, usize)) {
        if self.flow_level > 0 || self.indent >= column {
            return;
        }
        self.indents.push(self.indent);
        self.indent = column;
        let number = number.unwrap_or(self.tokens.len());
        self.insert(number, Token::Other, at.0, at.1);
    }

    /// `unrollIndent`: a BLOCK-END for each block collection indented past the column.
    fn unroll_indent(&mut self, column: i64, at: (usize, usize)) {
        if self.flow_level > 0 {
            return;
        }
        while self.indent > column {
            self.push(Token::BlockEnd, at.0, at.1);
            self.indent = self.indents.pop().unwrap_or(-1);
        }
    }

    /// `fetchValue`: a `:` makes the possible simple key on its line a key, or follows a complex key.
    fn fetch_value(&mut self) -> Result {
        let start = (self.line, self.column);
        if self.key_possible && self.key.line == self.line {
            let key = self.key;
            self.insert(key.token_number, Token::Other, key.line, key.column);
            self.roll_indent(key.column as i64, Some(key.token_number), (key.line, key.column));
            self.key_possible = false;
            self.key.required = false;
            self.allowed = false;
        } else {
            if self.flow_level == 0 {
                if !self.allowed {
                    return Err(Stop::Other);
                }
                self.roll_indent(self.column as i64, None, start);
            }
            self.allowed = self.flow_level == 0;
        }
        self.bump();
        self.push(Token::Other, start.0, start.1);
        Ok(())
    }

    /// `scanAnchor`: the name, which a blank, a line break or one of `?:,]}%@` and a backquote must end.
    fn scan_anchor(&mut self) -> Result {
        self.bump();
        let mut len = 0;
        while matches!(self.at(0), '!'..='~') && !matches!(self.at(0), ':' | ',' | '[' | ']' | '{' | '}') {
            self.bump();
            len += 1;
        }
        if len == 0 || !(self.is_blankz(0) || "?:,]}%@`".contains(self.at(0))) {
            return Err(Stop::Other);
        }
        Ok(())
    }

    /// `scanDirective`: `%YAML` and its version or `%TAG`, its handle and its prefix, then blanks, a comment and
    /// the line break. Any other directive is an error, "found unknown directive name".
    fn scan_directive(&mut self) -> Result {
        self.bump();
        let name = self.i;
        while is_alpha(self.at(0)) {
            self.bump();
        }
        let name: String = self.chars[name..self.i].iter().collect();
        if name.is_empty() || !self.is_blankz(0) {
            return Err(Stop::Other);
        }
        match name.as_str() {
            "YAML" => {
                self.skip_separating_blanks();
                self.version_number()?;
                if self.at(0) != '.' {
                    return Err(Stop::Other);
                }
                self.bump();
                self.version_number()?;
            }
            "TAG" => {
                self.skip_separating_blanks();
                // The handle: `!`, or `!`, alphanumerics, `_` and `-`, and `!`
                if self.at(0) != '!' {
                    return Err(Stop::Other);
                }
                self.bump();
                let mut len = 0;
                while is_alpha(self.at(0)) {
                    self.bump();
                    len += 1;
                }
                if self.at(0) == '!' {
                    self.bump();
                } else if len > 0 {
                    return Err(Stop::Other);
                }
                if !self.is_blank(0) {
                    return Err(Stop::Other);
                }
                self.skip_separating_blanks();
                if self.tag_uri(true)? == 0 || !self.is_blankz(0) {
                    return Err(Stop::Other);
                }
            }
            _ => return Err(Stop::Other),
        }
        self.skip_separating_blanks();
        if self.at(0) == '#' {
            while !self.is_breakz(0) {
                self.bump();
            }
        }
        if !self.is_breakz(0) {
            return Err(Stop::Other);
        }
        self.bump();
        Ok(())
    }

    /// The blanks between the parts of a directive, which separate them.
    fn skip_separating_blanks(&mut self) {
        while self.is_blank(0) {
            if self.at(0) == '\t' {
                self.separation.push(self.i);
            }
            self.bump();
        }
    }

    /// `scanVersionDirectiveNumber`: one or two digits.
    fn version_number(&mut self) -> Result {
        let mut len = 0;
        while self.at(0).is_ascii_digit() {
            len += 1;
            if len > 2 {
                return Err(Stop::Other);
            }
            self.bump();
        }
        if len == 0 {
            return Err(Stop::Other);
        }
        Ok(())
    }

    /// `scanTagURI`: the URI characters, with `%` escapes, and in a verbatim tag or a directive also `,[]{}`. Returns
    /// how many characters it read.
    fn tag_uri(&mut self, verbatim: bool) -> Result<usize> {
        let start = self.i;
        loop {
            let c = self.at(0);
            if c == '%' {
                self.uri_escapes()?;
            } else if is_alpha(c)
                || ";/?:@&=+$.!~*'()".contains(c)
                || (verbatim && matches!(c, ',' | '[' | ']' | '{' | '}'))
            {
                self.bump();
            } else {
                return Ok(self.i - start);
            }
        }
    }

    /// `scanURIEscapes`: `%` and two hexadecimal digits for each octet of a character in UTF-8.
    fn uri_escapes(&mut self) -> Result {
        let mut width = None;
        loop {
            let (Some(hi), Some(lo)) = (self.at(1).to_digit(16), self.at(2).to_digit(16)) else {
                return Err(Stop::Other);
            };
            if self.at(0) != '%' {
                // "did not find URI escaped octet"
                return Err(Stop::Other);
            }
            let octet = (hi << 4) | lo;
            let left = match width {
                None => match octet {
                    0x00..=0x7F => 1,
                    0xC0..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF7 => 4,
                    _ => return Err(Stop::Other),
                },
                Some(_) if octet & 0xC0 != 0x80 => return Err(Stop::Other),
                Some(left) => left,
            };
            for _ in 0..3 {
                self.bump();
            }
            if left == 1 {
                return Ok(());
            }
            width = Some(left - 1);
        }
    }

    /// `scanTag`: `!<uri>`, or a handle and a suffix of URI characters, then a blank or a line break.
    fn scan_tag(&mut self) -> Result {
        if self.at(1) == '<' {
            self.bump();
            self.bump();
            let len = self.tag_uri(true)?;
            if len == 0 || self.at(0) != '>' {
                return Err(Stop::Other);
            }
            self.bump();
        } else {
            // The handle: `!`, then alphanumerics, `_` and `-`, and a `!` which ends a named handle
            self.bump();
            while self.at(0).is_ascii_alphanumeric() || matches!(self.at(0), '_' | '-') {
                self.bump();
            }
            let named = self.at(0) == '!';
            if named {
                self.bump();
            }
            let suffix = self.tag_uri(false)?;
            if named && suffix == 0 {
                // `!!` or `!name!` without a suffix
                return Err(Stop::Other);
            }
        }
        if !self.is_blankz(0) {
            return Err(Stop::Other);
        }
        Ok(())
    }

    /// `scanFlowScalar`: to the closing quote. The blanks at the end of a line and at the start of the next one are
    /// no part of the value.
    fn scan_quoted_scalar(&mut self, single: bool) -> Result {
        let quote = if single { '\'' } else { '"' };
        self.bump();
        loop {
            // A NUL is the end of the stream for libyaml (`isZeroChar`), "found unexpected end of stream". The
            // decoder rejects it, but `load` takes any text.
            if self.document_indicator() || self.at(0) == '\0' {
                return Err(Stop::Other);
            }
            let mut leading_blanks = false;
            while !self.is_blankz(0) {
                // The blanks before are part of the value
                self.pending.clear();
                let c = self.at(0);
                if single && c == '\'' && self.at(1) == '\'' {
                    self.bump();
                    self.bump();
                } else if c == quote {
                    break;
                } else if !single && c == '\\' && self.is_break(1) {
                    self.bump();
                    self.bump();
                    leading_blanks = true;
                    break;
                } else if !single && c == '\\' {
                    let digits = match self.at(1) {
                        'x' => 2,
                        'u' => 4,
                        'U' => 8,
                        '0' | 'a' | 'b' | 't' | '\t' | 'n' | 'v' | 'f' | 'r' | 'e' | ' ' | '"' | '\'' | '\\' | 'N'
                        | '_' | 'L' | 'P' => 0,
                        _ => return Err(Stop::Other),
                    };
                    self.bump();
                    self.bump();
                    let mut value = 0u32;
                    for k in 0..digits {
                        let Some(d) = self.at(k).to_digit(16) else { return Err(Stop::Other) };
                        value = (value << 4) | d;
                    }
                    if digits > 0 && ((0xD800..=0xDFFF).contains(&value) || value > 0x10FFFF) {
                        return Err(Stop::Other);
                    }
                    for _ in 0..digits {
                        self.bump();
                    }
                } else {
                    self.bump();
                }
            }
            if self.at(0) == quote {
                self.bump();
                return Ok(());
            }
            while self.is_blank(0) || self.is_break(0) {
                if self.is_break(0) {
                    self.separation.append(&mut self.pending);
                    leading_blanks = true;
                } else if self.at(0) == '\t' {
                    if leading_blanks {
                        self.separation.push(self.i);
                    } else {
                        self.pending.push(self.i);
                    }
                }
                self.bump();
            }
        }
    }

    /// `scanPlainScalar`. A tab in the blanks after a line break is an error left of the indentation.
    fn scan_plain_scalar(&mut self) -> Result {
        let indent = self.indent + 1;
        let mut leading_blanks = false;
        loop {
            if self.document_indicator() || self.at(0) == '#' {
                break;
            }
            while !self.is_blankz(0) {
                if (self.at(0) == ':' && self.is_blankz(1)) || (self.flow_level > 0 && self.ends_flow_scalar()) {
                    break;
                }
                leading_blanks = false;
                // The blanks before are part of the value
                self.pending.clear();
                self.bump();
            }
            if !(self.is_blank(0) || self.is_break(0)) {
                break;
            }
            while self.is_blank(0) || self.is_break(0) {
                if self.is_blank(0) {
                    if self.at(0) == '\t' {
                        if leading_blanks && (self.column as i64) < indent {
                            return Err(Stop::Tab(PLAIN_TAB));
                        }
                        if leading_blanks {
                            self.separation.push(self.i);
                        } else {
                            self.pending.push(self.i);
                        }
                    }
                } else {
                    self.separation.append(&mut self.pending);
                    leading_blanks = true;
                }
                self.bump();
            }
            if self.flow_level == 0 && (self.column as i64) < indent {
                break;
            }
        }
        self.separation.append(&mut self.pending);
        if leading_blanks {
            self.allowed = true;
        }
        Ok(())
    }

    /// `isEndOfScalarInFlowContentChar`
    fn ends_flow_scalar(&self) -> bool {
        match self.at(0) {
            ',' | '[' | ']' | '{' | '}' => true,
            '?' => self.is_blankz(1),
            ':' => matches!(self.at(1), ' ' | ',' | ']' | '}'),
            _ => false,
        }
    }

    /// `scanBlockScalar`: the header, then the lines indented at least as much as the first one with content.
    fn scan_block_scalar(&mut self) -> Result {
        self.bump();
        let mut increment = 0;
        if matches!(self.at(0), '+' | '-') {
            self.bump();
            if let Some(d) = self.at(0).to_digit(10) {
                if d == 0 {
                    return Err(Stop::Other);
                }
                increment = d as i64;
                self.bump();
            }
        } else if let Some(d) = self.at(0).to_digit(10) {
            if d == 0 {
                return Err(Stop::Other);
            }
            increment = d as i64;
            self.bump();
            if matches!(self.at(0), '+' | '-') {
                self.bump();
            }
        }
        while self.is_blank(0) {
            if self.at(0) == '\t' {
                self.separation.push(self.i);
            }
            self.bump();
        }
        if self.at(0) == '#' {
            while !self.is_breakz(0) {
                self.bump();
            }
        }
        if !self.is_breakz(0) {
            return Err(Stop::Other);
        }
        self.bump();
        let mut indent = match increment {
            0 => 0,
            n if self.indent >= 0 => self.indent + n,
            n => n + 1,
        };
        self.block_scalar_breaks(&mut indent)?;
        while self.column as i64 == indent && !self.at_end() {
            while !self.is_breakz(0) {
                self.bump();
            }
            self.bump();
            self.block_scalar_breaks(&mut indent)?;
        }
        Ok(())
    }

    /// `scanBlockScalarBreaks`: the indentation and the empty lines. A tab in the indentation is an error.
    fn block_scalar_breaks(&mut self, indent: &mut i64) -> Result {
        let mut max = 0;
        loop {
            while (*indent == 0 || (self.column as i64) < *indent) && self.at(0) == ' ' {
                self.bump();
            }
            max = max.max(self.column as i64);
            if (*indent == 0 || (self.column as i64) < *indent) && self.at(0) == '\t' {
                return Err(Stop::Tab(BLOCK_TAB));
            }
            if !self.is_break(0) {
                break;
            }
            self.bump();
        }
        if *indent == 0 {
            *indent = max.max(self.indent + 1).max(1);
        }
        Ok(())
    }
}
