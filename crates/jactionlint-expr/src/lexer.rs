//! The lexer of expressions (expr_lexer.go).
//!
//! The Go lexer reads characters with text/scanner. Its positions are what the messages show, so the scanner is
//! emulated here: offsets count bytes, columns count characters, the end of the input counts as one more column,
//! a byte order mark at the very start is skipped (but still counts), and NUL is a scan error.

use std::fmt;

use super::ExprError;
use jactionlint_core::gofmt::go_quote_rune;

/// The kind of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// The default value of a token, which the lexer never makes.
    Unknown,
    /// The end of the token sequence, `}}`. A sequence without it is invalid.
    End,
    Ident,
    String,
    /// An integer, including hex integers.
    Int,
    Float,
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Dot,
    Not,
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Eq,
    NotEq,
    And,
    Or,
    Star,
    Comma,
}

impl TokenKind {
    /// The name of the kind, which messages show.
    pub fn as_str(self) -> &'static str {
        match self {
            TokenKind::Unknown => "UNKNOWN",
            TokenKind::End => "END",
            TokenKind::Ident => "IDENT",
            TokenKind::String => "STRING",
            TokenKind::Int => "INTEGER",
            TokenKind::Float => "FLOAT",
            TokenKind::LeftParen => "(",
            TokenKind::RightParen => ")",
            TokenKind::LeftBracket => "[",
            TokenKind::RightBracket => "]",
            TokenKind::Dot => ".",
            TokenKind::Not => "!",
            TokenKind::Less => "<",
            TokenKind::LessEq => "<=",
            TokenKind::Greater => ">",
            TokenKind::GreaterEq => ">=",
            TokenKind::Eq => "==",
            TokenKind::NotEq => "!=",
            TokenKind::And => "&&",
            TokenKind::Or => "||",
            TokenKind::Star => "*",
            TokenKind::Comma => ",",
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A token of an expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    /// The text of the token.
    pub value: String,
    /// Byte offset of the start of the token.
    pub offset: usize,
    /// 1-based line of the start of the token.
    pub line: usize,
    /// 1-based column of the start of the token, in characters.
    pub column: usize,
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}:{}", self.kind, self.line, self.column, self.offset)
    }
}

/// A position of text/scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    offset: usize,
    line: usize,
    column: usize,
}

/// The lookahead character of the scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ch {
    /// Nothing was read yet.
    Unread,
    Eof,
    Char(char),
}

fn is_whitespace(r: Option<char>) -> bool {
    matches!(r, Some(' ' | '\n' | '\r' | '\t'))
}

fn is_alpha(r: Option<char>) -> bool {
    matches!(r, Some('a'..='z' | 'A'..='Z'))
}

fn is_num(r: Option<char>) -> bool {
    matches!(r, Some('0'..='9'))
}

fn is_hex_num(r: Option<char>) -> bool {
    matches!(r, Some('0'..='9' | 'a'..='f' | 'A'..='F'))
}

fn is_alnum(r: Option<char>) -> bool {
    is_alpha(r) || is_num(r)
}

const EXPECTED_PUNCT_CHARS: &str = "''', '}', '(', ')', '[', ']', '.', '!', '<', '>', '=', '&', '|', '*', ',', ' '";
const EXPECTED_DIGIT_CHARS: &str = "'0'..'9'";
const EXPECTED_ALL_CHARS: &str =
    "'a'..'z', 'A'..'Z', '_', '0'..'9', ''', '}', '(', ')', '[', ']', '.', '!', '<', '>', '=', '&', '|', '*', ',', ' '";

/// The lexer of expressions (`ExprLexer`). It lexes the input up to the end marker `}}` token by token.
#[derive(Debug, Clone)]
pub struct ExprLexer<'s> {
    src: &'s str,
    // The state of text/scanner.
    ch: Ch,
    /// The offset after the lookahead character.
    src_pos: usize,
    /// The width of the lookahead character, 0 at the end.
    last_char_len: usize,
    /// The line of the next character to read.
    line: usize,
    /// The number of characters read on the line; 0 after a line break.
    column: usize,
    /// The length of the finished line after a line break.
    last_line_len: usize,

    lex_err: Option<ExprError>,
    start: Position,
}

impl<'s> ExprLexer<'s> {
    /// A lexer of the source. The source must contain the end marker `}}`, or lexing ends with an error.
    pub fn new(src: &'s str) -> ExprLexer<'s> {
        ExprLexer {
            src,
            ch: Ch::Unread,
            src_pos: 0,
            last_char_len: 0,
            line: 1,
            column: 0,
            last_line_len: 0,
            lex_err: None,
            start: Position { offset: 0, line: 1, column: 1 },
        }
    }

    // text/scanner

    /// Reads the next character (`Scanner.next`).
    fn read(&mut self) -> Ch {
        let Some(c) = self.src[self.src_pos..].chars().next() else {
            if self.last_char_len > 0 {
                // The scanner counts the end of the input as a character after a real one
                self.column += 1;
            }
            self.last_char_len = 0;
            return Ch::Eof;
        };
        let w = c.len_utf8();
        self.src_pos += w;
        self.last_char_len = w;
        self.column += 1;
        match c {
            '\0' => self.error("scan error while lexing expression: invalid character NUL".to_string()),
            '\n' => {
                self.line += 1;
                self.last_line_len = self.column;
                self.column = 0;
            }
            _ => {}
        }
        Ch::Char(c)
    }

    /// Returns the next character without consuming it (`Scanner.Peek`). `None` is the end of the input.
    fn peek(&mut self) -> Option<char> {
        if self.ch == Ch::Unread {
            self.ch = self.read();
            if self.ch == Ch::Char('\u{feff}') {
                self.ch = self.read(); // a byte order mark at the start is ignored
            }
        }
        match self.ch {
            Ch::Char(c) => Some(c),
            _ => None,
        }
    }

    /// Consumes and returns the next character (`Scanner.Next`).
    fn advance(&mut self) -> Option<char> {
        let ch = self.peek();
        if ch.is_some() {
            self.ch = self.read();
        }
        ch
    }

    /// The position immediately after the last consumed character (`Scanner.Pos`).
    fn pos(&self) -> Position {
        let offset = self.src_pos - self.last_char_len;
        if self.column > 0 {
            Position { offset, line: self.line, column: self.column }
        } else if self.last_line_len > 0 {
            Position { offset, line: self.line - 1, column: self.last_line_len }
        } else {
            Position { offset, line: 1, column: 1 }
        }
    }

    // The lexer

    fn error(&mut self, message: String) {
        if self.lex_err.is_none() {
            let p = self.pos();
            self.lex_err =
                Some(ExprError { message, offset: p.offset, line: p.line, column: p.column, id: "expression-syntax" });
        }
    }

    fn token(&mut self, kind: TokenKind) -> Token {
        let p = self.pos();
        let s = self.start;
        self.start = p;
        Token {
            kind,
            value: self.src[s.offset..p.offset].to_string(),
            offset: s.offset,
            line: s.line,
            column: s.column,
        }
    }

    fn eof(&self) -> Token {
        Token {
            kind: TokenKind::End,
            value: String::new(),
            offset: self.start.offset,
            line: self.start.line,
            column: self.start.column,
        }
    }

    /// Consumes a character and returns the next one, unlike `advance`.
    fn eat(&mut self) -> Option<char> {
        self.advance();
        self.peek()
    }

    fn skip_white(&mut self) {
        while is_whitespace(self.peek()) {
            self.advance();
            self.start = self.pos();
        }
    }

    fn unexpected(&mut self, r: Option<char>, place: &str, expected: &str) -> Token {
        let what = match r {
            None => "EOF".to_string(),
            Some(c) => format!("character {}", go_quote_rune(c)),
        };
        let note = if r == Some('"') {
            ". do you mean string literals? only single quotes are available for string delimiter"
        } else {
            ""
        };
        self.error(format!("got unexpected {what} while lexing {place}, expecting {expected}{note}"));
        self.eof()
    }

    fn unexpected_eof(&mut self) -> Token {
        self.error("unexpected EOF while lexing expression".to_string());
        self.eof()
    }

    fn lex_ident(&mut self) -> Token {
        loop {
            // a-z, A-Z, 0-9, - or _
            let r = self.eat();
            if !is_alnum(r) && r != Some('_') && r != Some('-') {
                return self.token(TokenKind::Ident);
            }
        }
    }

    fn rest_of_number(&mut self) -> &'s str {
        let end = self.pos().offset;
        &self.src[self.start.offset..end]
    }

    fn lex_num(&mut self) -> Token {
        // Number literals are 'any number format supported by JSON', and hex numbers starting with 0x
        let mut r = self.peek(); // a digit or '-'
        if r == Some('-') {
            r = self.eat();
        }

        if r == Some('0') {
            r = self.eat();
            if r == Some('x') {
                self.advance();
                return self.lex_hex_int();
            }
        } else {
            if !is_num(r) {
                return self.unexpected(r, "integer part of number", EXPECTED_DIGIT_CHARS);
            }
            loop {
                r = self.eat();
                if !is_num(r) {
                    break;
                }
            }
        }

        let mut k = TokenKind::Int;

        if r == Some('.') {
            r = self.eat(); // eat '.'
            if !is_num(r) {
                return self.unexpected(r, "fraction part of float number", EXPECTED_DIGIT_CHARS);
            }
            loop {
                r = self.eat();
                if !is_num(r) {
                    break;
                }
            }
            k = TokenKind::Float;
        }

        if r == Some('e') || r == Some('E') {
            r = self.eat(); // eat 'e' or 'E'
            if r == Some('-') || r == Some('+') {
                r = self.eat();
            }
            if r == Some('0') {
                r = self.eat();
            } else {
                if !is_num(r) {
                    return self.unexpected(r, "exponent part of float number", EXPECTED_DIGIT_CHARS);
                }
                loop {
                    r = self.eat();
                    if !is_num(r) {
                        break;
                    }
                }
            }
            k = TokenKind::Float;
        }

        if is_alnum(r) {
            let s = self.rest_of_number();
            return self.unexpected(r, &format!("character following number {s}"), EXPECTED_PUNCT_CHARS);
        }

        self.token(k)
    }

    fn lex_hex_int(&mut self) -> Token {
        let mut r = self.peek();
        if r == Some('0') {
            r = self.eat();
        } else {
            if !is_hex_num(r) {
                return self.unexpected(r, "hex integer", "'0'..'9', 'a'..'f', 'A'..'F'");
            }
            loop {
                r = self.eat();
                if !is_hex_num(r) {
                    break;
                }
            }
        }

        // GitHub Actions does not support an exponent part like 0x1f2p-a8

        if is_alnum(r) {
            let s = self.rest_of_number();
            return self.unexpected(r, &format!("character following hex integer {s}"), EXPECTED_PUNCT_CHARS);
        }

        self.token(TokenKind::Int)
    }

    fn lex_string(&mut self) -> Token {
        // The current character is '
        loop {
            match self.eat() {
                // A quote which is not the escaped single quote ''
                Some('\'') if self.eat() != Some('\'') => return self.token(TokenKind::String),
                None => return self.unexpected(None, "end of string literal", "'''"),
                _ => {}
            }
        }
    }

    fn lex_end(&mut self) -> Token {
        let r = self.eat(); // eat the first '}'
        if r != Some('}') {
            return self.unexpected(r, "end marker }}", "'}'");
        }
        self.advance();
        self.token(TokenKind::End)
    }

    fn lex_less(&mut self) -> Token {
        let mut k = TokenKind::Less;
        if self.eat() == Some('=') {
            k = TokenKind::LessEq;
            self.advance();
        }
        self.token(k)
    }

    fn lex_greater(&mut self) -> Token {
        let mut k = TokenKind::Greater;
        if self.eat() == Some('=') {
            k = TokenKind::GreaterEq;
            self.advance();
        }
        self.token(k)
    }

    fn lex_eq(&mut self) -> Token {
        let r = self.eat();
        if r != Some('=') {
            return self.unexpected(r, "== operator", "'='");
        }
        self.advance();
        self.token(TokenKind::Eq)
    }

    fn lex_bang(&mut self) -> Token {
        let mut k = TokenKind::Not;
        if self.eat() == Some('=') {
            self.advance();
            k = TokenKind::NotEq;
        }
        self.token(k)
    }

    fn lex_and(&mut self) -> Token {
        let r = self.eat();
        if r != Some('&') {
            return self.unexpected(r, "&& operator", "'&'");
        }
        self.advance();
        self.token(TokenKind::And)
    }

    fn lex_or(&mut self) -> Token {
        let r = self.eat();
        if r != Some('|') {
            return self.unexpected(r, "|| operator", "'|'");
        }
        self.advance();
        self.token(TokenKind::Or)
    }

    fn lex_char(&mut self, k: TokenKind) -> Token {
        self.advance();
        self.token(k)
    }

    /// Lexes the next token (`ExprLexer.Next`). After an error it returns an `End` token; [`ExprLexer::err`]
    /// returns the first error.
    pub fn next_token(&mut self) -> Token {
        self.skip_white();

        let r = self.peek();
        let Some(c) = r else {
            return self.unexpected_eof();
        };

        // An identifier starts with a-z, A-Z or _
        if is_alpha(r) || c == '_' {
            return self.lex_ident();
        }
        if is_num(r) || c == '-' {
            return self.lex_num();
        }

        match c {
            '\'' => self.lex_string(),
            '}' => self.lex_end(),
            '!' => self.lex_bang(),
            '<' => self.lex_less(),
            '>' => self.lex_greater(),
            '=' => self.lex_eq(),
            '&' => self.lex_and(),
            '|' => self.lex_or(),
            '(' => self.lex_char(TokenKind::LeftParen),
            ')' => self.lex_char(TokenKind::RightParen),
            '[' => self.lex_char(TokenKind::LeftBracket),
            ']' => self.lex_char(TokenKind::RightBracket),
            '.' => self.lex_char(TokenKind::Dot),
            '*' => self.lex_char(TokenKind::Star),
            ',' => self.lex_char(TokenKind::Comma),
            _ => self.unexpected(r, "expression", EXPECTED_ALL_CHARS),
        }
    }

    /// The current byte offset of the scanning position. After the end marker was lexed, it is the number of
    /// bytes which the expression took, including `}}`.
    pub fn offset(&self) -> usize {
        self.pos().offset
    }

    /// The first error of lexing.
    pub fn err(&self) -> Option<&ExprError> {
        self.lex_err.as_ref()
    }
}

/// Lexes the source up to the end marker `}}` (`LexExpression`). It returns the tokens, the last of which is the
/// `End` token, and the offset after the end marker.
pub fn lex_expression(src: &str) -> Result<(Vec<Token>, usize), (ExprError, usize)> {
    let mut l = ExprLexer::new(src);
    let mut ts = Vec::new();
    loop {
        let t = l.next_token();
        if let Some(e) = l.lex_err.take() {
            return Err((e, l.offset()));
        }
        let end = t.kind == TokenKind::End;
        ts.push(t);
        if end {
            return Ok((ts, l.offset()));
        }
    }
}

#[cfg(test)]
pub(super) mod scanner_test_support {
    //! Access to the emulated text/scanner for the tests which compare it with Go's.
    use super::ExprLexer;

    pub fn peek(l: &mut ExprLexer) -> Option<char> {
        l.peek()
    }
    pub fn next(l: &mut ExprLexer) -> Option<char> {
        l.advance()
    }
    pub fn pos(l: &ExprLexer) -> (usize, usize, usize) {
        let p = l.pos();
        (p.offset, p.line, p.column)
    }
}
