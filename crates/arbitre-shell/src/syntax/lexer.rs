// Ported from syntax/lexer.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The lexer: the methods of the parser which read runes and make tokens.
//!
//! mvdan.cc/sh reads its input through a buffer of 1024 bytes, and a few of its checks only look inside the buffer
//! (the escapes of backquotes look at the byte after a backslash only when it is in the buffer). The port reads
//! from the whole script but keeps the same window over it, refilled at the same points, so that it behaves the
//! same at the edges of the buffer too.

use super::nodes::{Word, number_literal, valid_name};
use super::parser::{Parser, Quote};
use super::tokens::Token;

/// A rune of the lexer: a Unicode scalar value, or one of the sentinels below.
pub(crate) type Rune = u32;

/// The input ran out, or the parser stopped.
pub(crate) const RUNE_EOF: Rune = 0x11_0000;
/// An escaped newline, `\` and a line break.
pub(crate) const ESC_NEWL: Rune = 0x11_0001;
/// utf8.RuneSelf, which peek returns when there is no byte to peek at.
pub(crate) const RUNE_SELF: u8 = 0x80;

pub(crate) const BUF_SIZE: usize = 1 << 10;

/// The rune as a char, to match it against characters. The sentinels are U+FFFF, which no branch matches.
pub(crate) fn ch(r: Rune) -> char {
    char::from_u32(r).unwrap_or('\u{FFFF}')
}

pub(crate) fn rune_of(c: char) -> Rune {
    c as Rune
}

fn bquote_escaped(b: u8) -> bool {
    matches!(b, b'$' | b'`' | b'\\')
}

fn reg_ops(r: Rune) -> bool {
    matches!(ch(r), ';' | '"' | '\'' | '(' | ')' | '$' | '|' | '&' | '>' | '<' | '`')
}

fn param_ops(r: Rune) -> bool {
    matches!(ch(r), '}' | '#' | '!' | ':' | '-' | '+' | '=' | '?' | '%' | '[' | ']' | '/' | '^' | ',' | '@' | '*')
}

fn arithm_ops(r: Rune) -> bool {
    matches!(
        ch(r),
        '+' | '-'
            | '!'
            | '~'
            | '*'
            | '/'
            | '%'
            | '('
            | ')'
            | '^'
            | '<'
            | '>'
            | ':'
            | '='
            | ','
            | '?'
            | '|'
            | '&'
            | '['
            | ']'
            | '#'
            | '.'
    )
}

pub(crate) fn positional_rune_param(r: Rune) -> bool {
    ch(r).is_ascii_digit()
}

pub(crate) fn single_rune_param(r: Rune) -> bool {
    matches!(ch(r), '@' | '*' | '#' | '$' | '?' | '!' | '-') || positional_rune_param(r)
}

pub(crate) fn param_name_rune(r: Rune) -> bool {
    let c = ch(r);
    c.is_ascii_alphanumeric() || c == '_'
}

pub(crate) fn param_name_start_rune(r: Rune) -> bool {
    single_rune_param(r) || param_name_rune(r)
}

/// The length of the UTF-8 sequence which starts with the byte, as utf8.DecodeRune reads it.
fn utf8_len(b: u8) -> usize {
    match b {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 1,
    }
}

impl Parser<'_> {
    /// The byte at index i of the buffer.
    fn bs(&self, i: usize) -> u8 {
        self.src[self.offs + i]
    }

    pub(crate) fn rune(&mut self) -> Rune {
        if self.r == rune_of('\n') || self.r == ESC_NEWL {
            // p.r instead of b so that newline character positions don't have col 0.
            self.line += 1;
            self.col = 0;
        }
        self.col += self.w as i64;
        let mut bquotes = 0;
        loop {
            if self.bsp >= self.bs_len && self.fill() == 0 {
                if self.bs_len == 0 {
                    // Necessary for the last position to be correct.
                    self.bsp = 1;
                }
                self.r = RUNE_EOF;
                self.w = 1;
                return self.r;
            }
            let b = self.bs(self.bsp);
            if b >= 0x80 {
                break;
            }
            self.bsp += 1;
            match b {
                0 => {
                    // Ignore null bytes while parsing, like bash.
                    self.col += 1;
                    continue;
                }
                b'\r' => {
                    if self.peek() == b'\n' {
                        // \r\n turns into \n
                        self.col += 1;
                        continue;
                    }
                }
                b'\\' => {
                    if self.r == rune_of('\\') {
                    } else if self.peek() == b'\n' {
                        self.bsp += 1;
                        self.w = 1;
                        self.r = ESC_NEWL;
                        return ESC_NEWL;
                    } else {
                        let (p1, p2) = self.peek_two();
                        if p1 == b'\r' && p2 == b'\n' {
                            // \\\r\n turns into \\\n
                            self.col += 1;
                            self.bsp += 2;
                            self.w = 2;
                            self.r = ESC_NEWL;
                            return ESC_NEWL;
                        }
                    }
                    self.read_eof = false;
                    if self.open_bquotes > 0
                        && self.bsp < self.bs_len
                        && ((bquotes < self.open_bquotes && bquote_escaped(self.bs(self.bsp)))
                            || (bquotes < self.open_bquote_dbls && self.bs(self.bsp) == b'"'))
                    {
                        // Backquote command substitutions turn into $(), so the extra backslashes needed by the
                        // backquotes are removed.
                        bquotes += 1;
                        self.col += 1;
                        continue;
                    }
                }
                _ => {}
            }
            if b == b'`' {
                self.last_bquote_esc = bquotes;
            }
            if self.lit_on {
                self.lit_bs.push(b);
            }
            self.w = 1;
            self.r = b as Rune;
            return self.r;
        }
        // decodeRune: the input is valid UTF-8, so a rune is only incomplete at the end of the buffer.
        loop {
            let n = utf8_len(self.bs(self.bsp));
            if self.bsp + n > self.bs_len && self.fill() > 0 {
                continue;
            }
            let start = self.offs + self.bsp;
            let end = (start + n).min(self.offs + self.bs_len);
            let c = std::str::from_utf8(&self.src[start..end]).ok().and_then(|s| s.chars().next());
            match c {
                Some(c) => {
                    if self.lit_on {
                        self.lit_bs.extend_from_slice(&self.src[start..end]);
                    }
                    self.bsp += n;
                    self.r = c as Rune;
                    self.w = n;
                }
                None => {
                    if self.lit_on {
                        self.lit_bs.push(self.src[start]);
                    }
                    self.bsp += 1;
                    self.r = 0xFFFD;
                    let pos = self.next_pos();
                    self.pos_err(pos, "invalid UTF-8 encoding".to_string());
                    self.w = 1;
                }
            }
            return self.r;
        }
    }

    /// fill reads more bytes into the buffer, as mvdan.cc/sh reads from a strings.Reader into its buffer of
    /// [`BUF_SIZE`] bytes. It returns how many bytes it read.
    pub(crate) fn fill(&mut self) -> usize {
        if self.read_eof || self.r == RUNE_EOF {
            return 0;
        }
        self.offs += self.bsp;
        let left = self.bs_len.saturating_sub(self.bsp);
        let mut n = 0;
        if !self.read_err {
            let avail = self.src.len() - self.src_pos;
            if avail == 0 {
                self.read_err = true;
                self.read_eof = true;
            } else {
                n = (BUF_SIZE - left).min(avail);
                self.src_pos += n;
            }
        }
        self.bs_len = left + n;
        self.bsp = 0;
        n
    }

    fn next_keep_spaces(&mut self) {
        let mut r = self.r;
        if self.quote != Quote::HDOC_BODY && self.quote != Quote::HDOC_BODY_TABS {
            // Heredocs handle escaped newlines in a special way, but others do not.
            while r == ESC_NEWL {
                r = self.rune();
            }
        }
        self.pos = self.next_pos();
        match self.quote {
            Quote::RUNE_BY_RUNE => self.tok = Token::Illegal,
            Quote::DBL_QUOTES => match ch(r) {
                '`' | '"' | '$' => self.tok = self.dq_token(r),
                _ => self.advance_lit_dquote(r),
            },
            Quote::HDOC_BODY | Quote::HDOC_BODY_TABS => match ch(r) {
                '`' | '$' => self.tok = self.dq_token(r),
                _ => self.advance_lit_hdoc(r),
            },
            Quote::PARAM_EXP_REPL | Quote::PARAM_EXP_EXP => {
                if self.quote == Quote::PARAM_EXP_REPL && r == rune_of('/') {
                    self.rune();
                    self.tok = Token::Slash;
                } else {
                    match ch(r) {
                        '}' => self.tok = self.param_token(r),
                        '`' | '"' | '$' | '\'' => self.tok = self.reg_token(r),
                        _ => self.advance_lit_other(r),
                    }
                }
            }
            _ => {}
        }
        if self.err.is_some() {
            self.tok = Token::Eof;
        }
    }

    pub(crate) fn next(&mut self) {
        if self.r == RUNE_EOF {
            self.tok = Token::Eof;
            return;
        }
        self.spaced = false;
        if self.quote.intersects(Quote::ALL_KEEP_SPACES) {
            self.next_keep_spaces();
            return;
        }
        let mut r = self.r;
        while r == ESC_NEWL {
            r = self.rune();
        }
        'skip_space: loop {
            loop {
                match ch(r) {
                    _ if r == RUNE_EOF => {
                        self.tok = Token::Eof;
                        return;
                    }
                    _ if r == ESC_NEWL => r = self.rune(),
                    ' ' | '\t' | '\r' => {
                        self.spaced = true;
                        r = self.rune();
                    }
                    '\n' => {
                        if self.tok == Token::Newl {
                            // merge consecutive newline tokens
                            r = self.rune();
                            continue;
                        }
                        self.spaced = true;
                        self.tok = Token::Newl;
                        if self.quote != Quote::HDOC_WORD && self.heredocs.len > self.buried_hdocs {
                            self.do_heredocs();
                        }
                        return;
                    }
                    _ => break,
                }
            }
            self.pos = self.next_pos();
            if self.quote.intersects(Quote::ALL_REG_TOKENS) {
                match ch(r) {
                    ';' | '"' | '\'' | '(' | ')' | '$' | '|' | '&' | '>' | '<' | '`' => self.tok = self.reg_token(r),
                    '#' => {
                        // If we're parsing $foo#bar, ${foo}#bar, 'foo'#bar, or "foo"#bar, #bar is a continuation
                        // of the same word, not a comment. The same applies inside [[ ]] tests, where '#' has no
                        // comment meaning.
                        if !self.spaced && (self.quote == Quote::UNQUOTED_WORD_CONT || self.quote == Quote::TEST_EXPR) {
                            self.advance_lit_none(r);
                            return;
                        }
                        r = self.rune();
                        self.new_lit(r);
                        loop {
                            match ch(r) {
                                '\n' => break,
                                _ if r == RUNE_EOF => break,
                                _ if r == ESC_NEWL => {
                                    self.lit_bs.extend_from_slice(b"\\\n");
                                    break;
                                }
                                '`' if self.backquote_end() => break,
                                _ => {}
                            }
                            r = self.rune();
                        }
                        // Comments are not kept.
                        self.lit_on = false;
                        self.lit_bs.clear();
                        // mvdan.cc/sh calls p.next() here. After a newline token, the newline ending the comment is
                        // merged into it and the next line is read in the same call, so each line of comments is
                        // a frame deeper; Go's stacks grow, Rust's do not. Reading on in this loop is the same.
                        self.spaced = false;
                        r = self.r;
                        continue 'skip_space;
                    }
                    '[' => {
                        // `[` only starts an `[idx]=val` element when it begins a new word; otherwise it continues
                        // a glob like `foo[0-9]`.
                        if self.quote == Quote::ARRAY_ELEMS
                            && (self.spaced || self.tok == Token::LeftParen || self.tok == Token::Newl)
                        {
                            self.rune();
                            self.tok = Token::LeftBrack;
                        } else {
                            self.advance_lit_none(r);
                        }
                    }
                    '=' => {
                        if self.peek() == b'(' {
                            self.rune();
                            self.rune();
                            self.tok = Token::AssgnParen;
                        } else if self.quote == Quote::ARRAY_ELEMS {
                            self.rune();
                            self.tok = Token::Assgn;
                        } else {
                            self.advance_lit_none(r);
                        }
                    }
                    '?' | '*' | '+' | '@' | '!' => {
                        if self.extended_glob() {
                            self.tok = match ch(r) {
                                '?' => Token::GlobQuest,
                                '*' => Token::GlobStar,
                                '+' => Token::GlobPlus,
                                '@' => Token::GlobAt,
                                _ => Token::GlobExcl,
                            };
                            self.rune();
                            self.rune();
                        } else {
                            self.advance_lit_none(r);
                        }
                    }
                    _ => self.advance_lit_none(r),
                }
            } else if self.quote == Quote::PARAM_EXP_ARITHM && r == rune_of('#') {
                // '#' is mksh's unsigned prefix, which only ArithmExp and ArithmCmd can represent, so in a
                // subscript it starts a literal instead.
                self.advance_lit_other(r);
            } else if self.quote.intersects(Quote::ALL_ARITHM_EXPR) && arithm_ops(r) {
                self.tok = self.arithm_token(r);
            } else if self.quote.intersects(Quote::ALL_PARAM_EXP) && param_ops(r) {
                self.tok = self.param_token(r);
            } else if self.quote == Quote::TEST_EXPR_REGEXP {
                if !self.rx_first_part && self.spaced {
                    self.quote = Quote::TEST_EXPR;
                    continue 'skip_space;
                }
                self.rx_first_part = false;
                match ch(r) {
                    ';' | '"' | '\'' | '$' | '&' | '>' | '<' | '`' => self.tok = self.reg_token(r),
                    ')' => {
                        if self.rx_open_parens > 0 {
                            // continuation of open paren
                            self.advance_lit_re(r);
                        } else {
                            self.tok = Token::RightParen;
                            self.quote = Quote::TEST_EXPR;
                            self.rune(); // we are tokenizing manually
                        }
                    }
                    _ => self.advance_lit_re(r), // including '(', '|'
                }
            } else if reg_ops(r) {
                self.tok = self.reg_token(r);
            } else {
                self.advance_lit_other(r);
            }
            break;
        }
        if self.err.is_some() {
            self.tok = Token::Eof;
        }
    }

    /// extendedGlob: whether `?`, `*`, `+`, `@` or `!` starts an extended glob such as `@(foo)`.
    fn extended_glob(&mut self) -> bool {
        if self.val == "function" {
            return false;
        }
        if self.peek() == b'(' {
            // An empty pattern list like `@()` is likely a function; only tokenize a non-empty pattern list.
            let (_, p2) = self.peek_two();
            return p2 != b')';
        }
        false
    }

    pub(crate) fn peek(&mut self) -> u8 {
        if self.bsp >= self.bs_len {
            self.fill();
        }
        if self.bsp >= self.bs_len {
            return RUNE_SELF;
        }
        self.bs(self.bsp)
    }

    pub(crate) fn peek_two(&mut self) -> (u8, u8) {
        if self.bsp + 1 >= self.bs_len {
            self.fill();
        }
        if self.bsp >= self.bs_len {
            return (RUNE_SELF, RUNE_SELF);
        }
        if self.bsp + 1 >= self.bs_len {
            return (self.bs(self.bsp), RUNE_SELF);
        }
        (self.bs(self.bsp), self.bs(self.bsp + 1))
    }

    pub(crate) fn reg_token(&mut self, r: Rune) -> Token {
        match ch(r) {
            '\'' => {
                self.rune();
                Token::SglQuote
            }
            '"' => {
                self.rune();
                Token::DblQuote
            }
            // Don't call rune, as openBquotes must be worked out to handle backslashes in the lexer.
            '`' => Token::BckQuote,
            '&' => match ch(self.rune()) {
                '&' => {
                    self.rune();
                    Token::AndAnd
                }
                '>' => match ch(self.rune()) {
                    '|' => {
                        self.rune();
                        Token::RdrAllClob
                    }
                    '>' => {
                        if self.rune() == rune_of('|') {
                            self.rune();
                            return Token::AppAllClob;
                        }
                        Token::AppAll
                    }
                    _ => Token::RdrAll,
                },
                _ => Token::And,
            },
            '|' => match ch(self.rune()) {
                '|' => {
                    self.rune();
                    Token::OrOr
                }
                '&' => {
                    self.rune();
                    Token::OrAnd
                }
                _ => Token::Or,
            },
            '$' => match ch(self.rune()) {
                '\'' => {
                    self.rune();
                    Token::DollSglQuote
                }
                '"' => {
                    self.rune();
                    Token::DollDblQuote
                }
                '{' => {
                    self.rune();
                    Token::DollBrace
                }
                '[' => {
                    self.rune();
                    Token::DollBrack
                }
                '(' => {
                    if self.rune() == rune_of('(') {
                        self.rune();
                        return Token::DollDblParen;
                    }
                    Token::DollParen
                }
                _ => Token::Dollar,
            },
            '(' => {
                if self.rune() == rune_of('(') && self.quote != Quote::TEST_EXPR {
                    self.rune();
                    return Token::DblLeftParen;
                }
                Token::LeftParen
            }
            ')' => {
                self.rune();
                Token::RightParen
            }
            ';' => match ch(self.rune()) {
                ';' => {
                    if self.rune() == rune_of('&') {
                        self.rune();
                        return Token::DblSemiAnd;
                    }
                    Token::DblSemicolon
                }
                '&' => {
                    self.rune();
                    Token::SemiAnd
                }
                _ => Token::Semicolon,
            },
            '<' => match ch(self.rune()) {
                '<' => match ch(self.rune()) {
                    '-' => {
                        self.rune();
                        Token::DashHdoc
                    }
                    '<' => {
                        self.rune();
                        Token::WordHdoc
                    }
                    _ => Token::Hdoc,
                },
                '>' => {
                    self.rune();
                    Token::RdrInOut
                }
                '&' => {
                    self.rune();
                    Token::DplIn
                }
                '(' => {
                    self.rune();
                    Token::CmdIn
                }
                _ => Token::RdrIn,
            },
            '>' => match ch(self.rune()) {
                '>' => {
                    if self.rune() == rune_of('|') {
                        self.rune();
                        return Token::AppClob;
                    }
                    Token::AppOut
                }
                '&' => {
                    self.rune();
                    Token::DplOut
                }
                '|' => {
                    self.rune();
                    Token::RdrClob
                }
                '(' => {
                    self.rune();
                    Token::CmdOut
                }
                _ => Token::RdrOut,
            },
            _ => unreachable!("reg_token called on {r:#x}"),
        }
    }

    pub(crate) fn dq_token(&mut self, r: Rune) -> Token {
        match ch(r) {
            '"' => {
                self.rune();
                Token::DblQuote
            }
            // Don't call rune, as openBquotes must be worked out to handle backslashes in the lexer.
            '`' => Token::BckQuote,
            '$' => match ch(self.rune()) {
                '{' => {
                    self.rune();
                    Token::DollBrace
                }
                '[' => {
                    self.rune();
                    Token::DollBrack
                }
                '(' => {
                    if self.rune() == rune_of('(') {
                        self.rune();
                        return Token::DollDblParen;
                    }
                    Token::DollParen
                }
                _ => Token::Dollar,
            },
            _ => unreachable!("dq_token called on {r:#x}"),
        }
    }

    pub(crate) fn param_token(&mut self, r: Rune) -> Token {
        match ch(r) {
            '}' => {
                self.rune();
                Token::RightBrace
            }
            ':' => match ch(self.rune()) {
                '+' => {
                    self.rune();
                    Token::ColPlus
                }
                '-' => {
                    self.rune();
                    Token::ColMinus
                }
                '?' => {
                    self.rune();
                    Token::ColQuest
                }
                '=' => {
                    self.rune();
                    Token::ColAssgn
                }
                '#' => {
                    self.rune();
                    Token::ColHash
                }
                '|' => {
                    self.rune();
                    Token::ColPipe
                }
                '*' => {
                    self.rune();
                    Token::ColStar
                }
                _ => Token::Colon,
            },
            '+' => {
                self.rune();
                Token::Plus
            }
            '-' => {
                self.rune();
                Token::Minus
            }
            '?' => {
                self.rune();
                Token::Quest
            }
            '=' => {
                self.rune();
                Token::Assgn
            }
            '%' => {
                if self.rune() == rune_of('%') {
                    self.rune();
                    return Token::DblPerc;
                }
                Token::Perc
            }
            '#' => {
                if self.rune() == rune_of('#') {
                    self.rune();
                    return Token::DblHash;
                }
                Token::Hash
            }
            '!' => {
                self.rune();
                Token::ExclMark
            }
            ']' => {
                self.rune();
                Token::RightBrack
            }
            '/' => {
                if self.rune() == rune_of('/') {
                    self.rune();
                    return Token::DblSlash;
                }
                Token::Slash
            }
            '^' => {
                if self.rune() == rune_of('^') {
                    self.rune();
                    return Token::DblCaret;
                }
                Token::Caret
            }
            ',' => {
                if self.rune() == rune_of(',') {
                    self.rune();
                    return Token::DblComma;
                }
                Token::Comma
            }
            '@' => {
                self.rune();
                Token::At
            }
            '*' => {
                self.rune();
                Token::Star
            }
            // Called by the parser in runeByRune mode, which must handle EOF and unexpected runes.
            _ if r == RUNE_EOF => Token::Eof,
            _ => Token::Illegal,
        }
    }

    pub(crate) fn arithm_token(&mut self, r: Rune) -> Token {
        match ch(r) {
            '!' => {
                if self.rune() == rune_of('=') {
                    self.rune();
                    return Token::Nequal;
                }
                Token::ExclMark
            }
            '=' => {
                if self.rune() == rune_of('=') {
                    self.rune();
                    return Token::Equal;
                }
                Token::Assgn
            }
            '~' => {
                self.rune();
                Token::Tilde
            }
            '(' => {
                self.rune();
                Token::LeftParen
            }
            ')' => {
                self.rune();
                Token::RightParen
            }
            '&' => match ch(self.rune()) {
                '&' => {
                    self.rune();
                    Token::AndAnd
                }
                '=' => {
                    self.rune();
                    Token::AndAssgn
                }
                _ => Token::And,
            },
            '|' => match ch(self.rune()) {
                '|' => {
                    self.rune();
                    Token::OrOr
                }
                '=' => {
                    self.rune();
                    Token::OrAssgn
                }
                _ => Token::Or,
            },
            '<' => match ch(self.rune()) {
                '<' => {
                    if self.rune() == rune_of('=') {
                        self.rune();
                        return Token::ShlAssgn;
                    }
                    Token::Hdoc
                }
                '=' => {
                    self.rune();
                    Token::Lequal
                }
                _ => Token::RdrIn,
            },
            '>' => match ch(self.rune()) {
                '>' => {
                    if self.rune() == rune_of('=') {
                        self.rune();
                        return Token::ShrAssgn;
                    }
                    Token::AppOut
                }
                '=' => {
                    self.rune();
                    Token::Gequal
                }
                _ => Token::RdrOut,
            },
            '+' => match ch(self.rune()) {
                '+' => {
                    self.rune();
                    Token::AddAdd
                }
                '=' => {
                    self.rune();
                    Token::AddAssgn
                }
                _ => Token::Plus,
            },
            '-' => match ch(self.rune()) {
                '-' => {
                    self.rune();
                    Token::SubSub
                }
                '=' => {
                    self.rune();
                    Token::SubAssgn
                }
                _ => Token::Minus,
            },
            '%' => {
                if self.rune() == rune_of('=') {
                    self.rune();
                    return Token::RemAssgn;
                }
                Token::Perc
            }
            '*' => match ch(self.rune()) {
                '*' => {
                    self.rune();
                    Token::Power
                }
                '=' => {
                    self.rune();
                    Token::MulAssgn
                }
                _ => Token::Star,
            },
            '/' => {
                if self.rune() == rune_of('=') {
                    self.rune();
                    return Token::QuoAssgn;
                }
                Token::Slash
            }
            '^' => match ch(self.rune()) {
                '^' => {
                    self.rune();
                    Token::DblCaret
                }
                '=' => {
                    self.rune();
                    Token::XorAssgn
                }
                _ => Token::Caret,
            },
            '[' => {
                self.rune();
                Token::LeftBrack
            }
            ']' => {
                self.rune();
                Token::RightBrack
            }
            ',' => {
                self.rune();
                Token::Comma
            }
            '?' => {
                self.rune();
                Token::Quest
            }
            ':' => {
                self.rune();
                Token::Colon
            }
            '#' => {
                self.rune();
                Token::Hash
            }
            '.' => {
                self.rune();
                Token::Period
            }
            _ => unreachable!("arithm_token called on {r:#x}"),
        }
    }

    /// newLit starts a literal with the rune, which was just read.
    pub(crate) fn new_lit(&mut self, r: Rune) {
        self.lit_on = true;
        self.lit_bs.clear();
        if r != RUNE_EOF && r != ESC_NEWL {
            let mut buf = [0; 4];
            self.lit_bs.extend_from_slice(ch(r).encode_utf8(&mut buf).as_bytes());
        }
    }

    /// endLit ends the literal, without the rune which was read last unless it is a sentinel.
    pub(crate) fn end_lit(&mut self) -> String {
        lossy(&self.end_lit_bytes())
    }

    fn end_lit_bytes(&mut self) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.lit_bs);
        self.lit_on = false;
        if self.r != RUNE_EOF && self.r != ESC_NEWL {
            bytes.truncate(bytes.len().saturating_sub(self.w));
        }
        bytes
    }

    fn is_lit_redir(&self) -> bool {
        let lit = &self.lit_bs[..self.lit_bs.len().saturating_sub(1)];
        if lit.len() >= 2 && lit[0] == b'{' && lit[lit.len() - 1] == b'}' {
            let mut name = &lit[1..lit.len() - 1];
            // Bash also allows an array element such as {name[idx]}.
            if name.last() == Some(&b']')
                && let Some(i) = name.iter().position(|&b| b == b'[')
                && i > 0
                && i + 2 < name.len()
            {
                name = &name[..i];
            }
            return std::str::from_utf8(name).is_ok_and(valid_name);
        }
        number_literal(lit)
    }

    fn advance_lit_other(&mut self, mut r: Rune) {
        let mut tok = Token::LitWord;
        self.new_lit(r);
        while r != RUNE_EOF {
            let stop = match ch(r) {
                '\\' => {
                    // escaped byte follows
                    self.rune();
                    false
                }
                '\'' | '"' | '`' | '$' => {
                    tok = Token::Lit;
                    true
                }
                '}' => self.quote.intersects(Quote::ALL_PARAM_EXP),
                '/' => self.quote != Quote::PARAM_EXP_EXP,
                ':' | '=' | '%' | '^' | ',' | '?' | '!' | '~' | '*' | '.' => {
                    self.quote.intersects(Quote::ALL_ARITHM_EXPR)
                }
                '[' | ']' => {
                    self.quote.intersects(Quote::ALL_ARITHM_EXPR) || !self.quote.intersects(Quote::ALL_KEEP_SPACES)
                }
                '+' | '-' | ' ' | '\t' | ';' | '&' | '>' | '<' | '|' | '(' | ')' | '\n' | '\r' => {
                    !self.quote.intersects(Quote::ALL_KEEP_SPACES)
                }
                _ => false,
            };
            if stop {
                break;
            }
            r = self.rune();
        }
        self.tok = tok;
        self.val = self.end_lit();
    }

    fn advance_lit_none(&mut self, mut r: Rune) {
        self.eql_offs = -1;
        let mut tok = Token::LitWord;
        self.new_lit(r);
        while r != RUNE_EOF {
            let stop = match ch(r) {
                ' ' | '\t' | '\n' | '\r' | '&' | '|' | ';' | ')' | '(' => true,
                '\\' => {
                    // escaped byte follows
                    self.rune();
                    false
                }
                '>' | '<' => {
                    if self.peek() == b'(' {
                        tok = Token::Lit;
                    } else if self.is_lit_redir() {
                        tok = Token::LitRedir;
                    }
                    true
                }
                '`' => {
                    if self.quote != Quote::SUB_CMD_BCKQUO {
                        tok = Token::Lit;
                    }
                    true
                }
                '"' | '\'' | '$' => {
                    tok = Token::Lit;
                    true
                }
                '?' | '*' | '+' | '@' | '!' => {
                    if self.extended_glob() {
                        tok = Token::Lit;
                        true
                    } else {
                        false
                    }
                }
                '=' => {
                    if self.eql_offs < 0 {
                        self.eql_offs = self.lit_bs.len() as isize - 1;
                    }
                    false
                }
                '}' => {
                    if self.quote == Quote::SUB_CMD_BRACES && self.lit_bs.len() == 1 {
                        // A word-initial `}` closes the substitution even if more characters follow, as in
                        // `${ foo;}bar`.
                        self.rune();
                        true
                    } else {
                        false
                    }
                }
                '[' => {
                    // In bash, words beginning with '{' are always kept whole, so that {name[idx]} literals can
                    // prefix a redirect operator.
                    if self.lit_bs[0] == b'{' {
                        false
                    } else {
                        if self.lit_bs.len() > 1 && self.lit_bs[0] != b'[' {
                            tok = Token::Lit;
                            true
                        } else {
                            false
                        }
                    }
                }
                _ => false,
            };
            if stop {
                break;
            }
            r = self.rune();
        }
        self.tok = tok;
        self.val = self.end_lit();
    }

    fn advance_lit_dquote(&mut self, mut r: Rune) {
        let mut tok = Token::LitWord;
        self.new_lit(r);
        while r != RUNE_EOF {
            match ch(r) {
                '"' => break,
                '\\' => {
                    // escaped byte follows
                    self.rune();
                }
                '`' | '$' => {
                    tok = Token::Lit;
                    break;
                }
                _ if r == ESC_NEWL => {
                    tok = Token::Lit;
                    break;
                }
                _ => {}
            }
            r = self.rune();
        }
        self.tok = tok;
        self.val = self.end_lit();
    }

    fn advance_lit_hdoc(&mut self, mut r: Rune) {
        // Unlike the rest of the nextKeepSpaces quote states, escaped newlines are handled here. If lastTok is Lit,
        // this follows an escaped newline, so the first line can't end the heredoc.
        let mut last_tok = self.tok;
        while r == ESC_NEWL {
            r = self.rune();
            last_tok = Token::Lit;
        }
        self.pos = self.next_pos();

        self.tok = Token::Lit;
        self.new_lit(r);
        while self.quote == Quote::HDOC_BODY_TABS && r == rune_of('\t') {
            r = self.rune();
        }
        let mut l_start = self.lit_bs.len() as isize - 1;
        let stop = self.hdoc_stops.last().cloned().flatten().unwrap_or_default();
        loop {
            let mut at_end = false;
            match ch(r) {
                '$' => {
                    self.val = self.end_lit();
                    return;
                }
                _ if r == ESC_NEWL => {
                    self.val = self.end_lit();
                    return;
                }
                '\\' => {
                    // escaped byte follows
                    self.rune();
                }
                '`' => {
                    if !self.backquote_end() {
                        self.val = self.end_lit();
                        return;
                    }
                    at_end = true;
                }
                '\n' => at_end = true,
                _ if r == RUNE_EOF => at_end = true,
                _ => {}
            }
            if at_end {
                if self.parsing_doc {
                    if r == RUNE_EOF {
                        self.tok = Token::LitWord;
                        self.val = self.end_lit();
                        return;
                    }
                } else if l_start == 0 && last_tok == Token::Lit {
                    // This line starts right after an escaped newline, so it should never end the heredoc.
                } else if l_start >= 0 {
                    // Compare the current line with the stop word.
                    let mut line = &self.lit_bs[l_start as usize..];
                    if r != RUNE_EOF && !line.is_empty() {
                        line = &line[..line.len() - 1]; // minus trailing character
                    }
                    if line == stop.as_slice() {
                        self.tok = Token::LitWord;
                        let val = self.end_lit_bytes();
                        self.val = lossy(&val[..(l_start as usize).min(val.len())]);
                        if self.val.is_empty() {
                            self.tok = Token::Newl;
                        }
                        if let Some(last) = self.hdoc_stops.last_mut() {
                            *last = None;
                        }
                        return;
                    }
                }
                if r != rune_of('\n') {
                    return; // hit an unexpected EOF or closing backquote
                }
                while self.quote == Quote::HDOC_BODY_TABS && self.peek() == b'\t' {
                    self.rune();
                }
                l_start = self.lit_bs.len() as isize;
            }
            r = self.rune();
        }
    }

    pub(crate) fn quoted_hdoc_word(&mut self) -> Option<Word> {
        let mut r = self.r;
        self.new_lit(r);
        let pos = self.next_pos();
        let stop = self.hdoc_stops.last().cloned().flatten().unwrap_or_default();
        loop {
            if r == RUNE_EOF {
                return None;
            }
            while self.quote == Quote::HDOC_BODY_TABS && r == rune_of('\t') {
                r = self.rune();
            }
            let l_start = self.lit_bs.len() as isize - 1;
            loop {
                match ch(r) {
                    '\n' => break,
                    _ if r == RUNE_EOF => break,
                    '`' => {
                        if self.backquote_end() {
                            break;
                        }
                    }
                    _ if r == ESC_NEWL => {
                        self.lit_bs.extend_from_slice(b"\\\n");
                        break;
                    }
                    _ => {}
                }
                r = self.rune();
            }
            if l_start >= 0 {
                // Compare the current line with the stop word.
                let mut line = &self.lit_bs[l_start as usize..];
                if r != RUNE_EOF && !line.is_empty() {
                    line = &line[..line.len() - 1]; // minus \n
                }
                if line == stop.as_slice() {
                    if let Some(last) = self.hdoc_stops.last_mut() {
                        *last = None;
                    }
                    let val = self.end_lit_bytes();
                    let val = lossy(&val[..(l_start as usize).min(val.len())]);
                    if val.is_empty() {
                        return None;
                    }
                    let lit = self.lit(pos, val);
                    return Some(Parser::word_one(super::nodes::WordPart::Lit(lit)));
                }
            }
            r = self.rune();
        }
    }

    fn advance_lit_re(&mut self, mut r: Rune) {
        self.new_lit(r);
        loop {
            match ch(r) {
                '\\' => {
                    self.rune();
                }
                '(' => self.rx_open_parens += 1,
                ')' => {
                    self.rx_open_parens -= 1;
                    if self.rx_open_parens < 0 {
                        self.tok = Token::LitWord;
                        self.val = self.end_lit();
                        self.quote = Quote::TEST_EXPR;
                        return;
                    }
                }
                ' ' | '\t' | '\r' | '\n' | ';' | '&' | '>' | '<' => {
                    if self.rx_open_parens <= 0 {
                        self.tok = Token::LitWord;
                        self.val = self.end_lit();
                        self.quote = Quote::TEST_EXPR;
                        return;
                    }
                }
                '"' | '\'' | '$' | '`' => {
                    self.tok = Token::Lit;
                    self.val = self.end_lit();
                    return;
                }
                _ if r == RUNE_EOF => {
                    self.tok = Token::LitWord;
                    self.val = self.end_lit();
                    self.quote = Quote::NO_STATE;
                    return;
                }
                _ => {}
            }
            r = self.rune();
        }
    }
}

/// The bytes as a string. They are always valid UTF-8, as they come from a string and are cut at rune boundaries.
pub(crate) fn lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}
