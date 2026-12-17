// Ported from syntax/parser.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The parser, with the options jactionlint sets: the bash variant, comments not kept, no error recovery.
//!
//! The code follows the Go code function by function. The branches for the other variants are gone, except their
//! errors, which bash reports too (`${(f)a}` is "a zsh feature; tried parsing as bash"). After the first error the
//! Go parser goes on until it unwinds, with every later error ignored, and so does the port.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use jactionlint_core::gofmt::go_quote;

use super::lexer::{
    ESC_NEWL, RUNE_EOF, RUNE_SELF, Rune, ch, param_name_rune, param_name_start_rune, rune_of, single_rune_param,
};
use super::nodes::{
    ArithmExp, ArithmExpr, ArrayElem, ArrayExpr, Assign, BinaryCmd, BinaryTest, Block, CStyleLoop, CallExpr,
    CaseClause, CaseItem, CmdSubst, Command, CoprocClause, DblQuoted, DeclClause, Expansion, ExtGlob, File, ForClause,
    FuncDecl, IfClause, LetClause, Lit, Loop, ParamExp, ParenTest, Pos, ProcSubst, Redirect, Replace, SglQuoted, Slice,
    Stmt, Subshell, TestClause, TestExpr, TimeClause, UnaryTest, WhileClause, Word, WordIter, WordPart, number_literal,
    pos_add_col, valid_name,
};
use super::tokens::{
    BinCmdOperator, BinTestOperator, CaseOperator, GlobOperator, ParExpOperator, ParNamesOperator, ProcOperator,
    RedirOperator, Token, UnTestOperator, test_binary_op, test_unary_op,
};

/// An error of [`parse`](super::parse).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Error {
    /// A syntax error (syntax.ParseError).
    Parse(ParseError),
    /// Code which only another shell accepts (syntax.LangError).
    Lang(LangError),
}

impl Error {
    /// The position of the error.
    pub fn pos(&self) -> Pos {
        match self {
            Error::Parse(e) => e.pos,
            Error::Lang(e) => e.pos,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(e) => e.fmt(f),
            Error::Lang(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

/// A syntax error, which the parser cannot recover from.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ParseError {
    pub pos: Pos,
    /// The message, such as "`if` statement must end with `fi`".
    pub text: String,
    /// Whether more input could have avoided the error, such as an unclosed quote at the end.
    pub incomplete: bool,
}

/// `line:col: text`, as the Go error of a file without a name.
impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.pos, self.text)
    }
}

/// Code which is only valid in other shells than bash.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LangError {
    pub pos: Pos,
    /// The feature, such as "parameter expansion flags".
    pub feature: String,
    /// The shells which have it, such as `["zsh"]`.
    pub langs: Vec<&'static str>,
}

/// `line:col: feature is a zsh feature; tried parsing as bash`.
impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.pos, self.feature)?;
        f.write_str(if self.feature.ends_with('s') { " are a " } else { " is a " })?;
        f.write_str(&self.langs.join("/"))?;
        f.write_str(" feature; tried parsing as bash")
    }
}

/// strconv.CanBackquote.
fn can_backquote(s: &str) -> bool {
    s.chars().all(|c| c != '\u{feff}' && c != '`' && c != '\u{7f}' && (c >= ' ' || c == '\t'))
}

/// Go's `%#q` of a string.
pub(crate) fn q(s: &str) -> String {
    if can_backquote(s) { format!("`{s}`") } else { go_quote(s) }
}

/// Go's `%#q` of a token: the tokens without source text are not quoted.
pub(crate) fn qt(t: Token) -> String {
    if t < Token::RealTokenBoundary { t.as_str().to_string() } else { q(t.as_str()) }
}

/// Go's `string(r)` of a rune, U+FFFD for the sentinels.
pub(crate) fn rune_string(r: Rune) -> String {
    char::from_u32(r).unwrap_or('\u{FFFD}').to_string()
}

/// The states of the lexer, a bit set as quoteState of mvdan.cc/sh.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Quote(u32);

impl Quote {
    pub(crate) const NO_STATE: Quote = Quote(1 << 0);
    pub(crate) const RUNE_BY_RUNE: Quote = Quote(1 << 1);
    pub(crate) const UNQUOTED_WORD_CONT: Quote = Quote(1 << 2);
    pub(crate) const SUB_CMD: Quote = Quote(1 << 3);
    pub(crate) const SUB_CMD_BCKQUO: Quote = Quote(1 << 4);
    pub(crate) const SUB_CMD_BRACES: Quote = Quote(1 << 5);
    pub(crate) const DBL_QUOTES: Quote = Quote(1 << 6);
    pub(crate) const HDOC_WORD: Quote = Quote(1 << 7);
    pub(crate) const HDOC_BODY: Quote = Quote(1 << 8);
    pub(crate) const HDOC_BODY_TABS: Quote = Quote(1 << 9);
    pub(crate) const ARITHM_EXPR: Quote = Quote(1 << 10);
    pub(crate) const ARITHM_EXPR_LET: Quote = Quote(1 << 11);
    pub(crate) const ARITHM_EXPR_CMD: Quote = Quote(1 << 12);
    pub(crate) const TEST_EXPR: Quote = Quote(1 << 13);
    pub(crate) const TEST_EXPR_REGEXP: Quote = Quote(1 << 14);
    pub(crate) const SWITCH_CASE: Quote = Quote(1 << 15);
    pub(crate) const PARAM_EXP_ARITHM: Quote = Quote(1 << 16);
    pub(crate) const PARAM_EXP_SLICE: Quote = Quote(1 << 17);
    pub(crate) const PARAM_EXP_REPL: Quote = Quote(1 << 18);
    pub(crate) const PARAM_EXP_EXP: Quote = Quote(1 << 19);
    pub(crate) const ARRAY_ELEMS: Quote = Quote(1 << 20);

    pub(crate) const ALL_KEEP_SPACES: Quote = Quote(
        Self::RUNE_BY_RUNE.0
            | Self::PARAM_EXP_REPL.0
            | Self::DBL_QUOTES.0
            | Self::HDOC_BODY.0
            | Self::HDOC_BODY_TABS.0
            | Self::PARAM_EXP_EXP.0,
    );
    pub(crate) const ALL_REG_TOKENS: Quote = Quote(
        Self::NO_STATE.0
            | Self::UNQUOTED_WORD_CONT.0
            | Self::SUB_CMD.0
            | Self::SUB_CMD_BCKQUO.0
            | Self::SUB_CMD_BRACES.0
            | Self::HDOC_WORD.0
            | Self::SWITCH_CASE.0
            | Self::ARRAY_ELEMS.0
            | Self::TEST_EXPR.0,
    );
    pub(crate) const ALL_ARITHM_EXPR: Quote = Quote(
        Self::ARITHM_EXPR.0
            | Self::ARITHM_EXPR_LET.0
            | Self::ARITHM_EXPR_CMD.0
            | Self::PARAM_EXP_ARITHM.0
            | Self::PARAM_EXP_SLICE.0,
    );
    pub(crate) const ALL_PARAM_EXP: Quote =
        Quote(Self::PARAM_EXP_ARITHM.0 | Self::PARAM_EXP_SLICE.0 | Self::PARAM_EXP_REPL.0 | Self::PARAM_EXP_EXP.0);

    pub(crate) fn intersects(self, other: Quote) -> bool {
        self.0 & other.0 != 0
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SaveState {
    quote: Quote,
    buried_hdocs: usize,
}

/// A here-document waiting for its body: the redirect is in the tree, the body is attached after the parse.
#[derive(Clone, Copy)]
pub(crate) struct PendingHdoc {
    id: usize,
    op: RedirOperator,
    pos: Pos,
    /// [`Parser::nesting`] and [`Parser::links`] at the operator: the body is attached under the redirect, so it
    /// nests as deep as the operator does, with the links of chains read after it, which wrap it.
    nesting: usize,
    links: usize,
}

/// The list of pending here-documents, a Go slice: truncating it and appending again overwrites the elements in
/// place, which a loop over an earlier slice of it sees, until an append outgrows the capacity and moves the list.
/// doHeredocs loops over such a slice while the bodies it reads may append nested here-documents.
#[derive(Clone, Default)]
pub(crate) struct HdocList {
    buf: Rc<RefCell<Vec<PendingHdoc>>>,
    pub(crate) len: usize,
    cap: usize,
}

impl HdocList {
    fn push(&mut self, h: PendingHdoc) {
        if self.len == self.cap {
            let cap = if self.cap == 0 { 1 } else { self.cap * 2 };
            let moved = self.buf.borrow()[..self.len].to_vec();
            self.buf = Rc::new(RefCell::new(moved));
            self.cap = cap;
        }
        let mut buf = self.buf.borrow_mut();
        if self.len < buf.len() {
            buf[self.len] = h;
        } else {
            buf.push(h);
        }
        self.len += 1;
    }
}

pub(crate) struct Parser<'a> {
    pub(crate) src: &'a [u8],
    /// How far the reader has read.
    pub(crate) src_pos: usize,
    /// The offset of the buffer in the source.
    pub(crate) offs: usize,
    pub(crate) bs_len: usize,
    /// The index in the buffer of the rune after `r`.
    pub(crate) bsp: usize,
    /// The next rune.
    pub(crate) r: Rune,
    /// The width of `r`.
    pub(crate) w: usize,

    pub(crate) spaced: bool,

    pub(crate) err: Option<Error>,
    pub(crate) read_err: bool,
    pub(crate) read_eof: bool,

    pub(crate) tok: Token,
    pub(crate) val: String,

    pub(crate) line: i64,
    pub(crate) col: i64,

    pub(crate) pos: Pos,

    pub(crate) quote: Quote,
    pub(crate) eql_offs: isize,

    forbid_nested: bool,

    pub(crate) buried_hdocs: usize,
    pub(crate) heredocs: HdocList,
    pub(crate) hdoc_stops: Vec<Option<Vec<u8>>>,
    /// The stop word and whether it is quoted, of each here-document, by id.
    hdoc_words: Vec<(Vec<u8>, bool)>,
    /// The body of each here-document, by id.
    hdoc_bodies: Vec<Option<Word>>,

    pub(crate) parsing_doc: bool,

    open_nodes: i32,
    pub(crate) open_bquotes: i32,
    pub(crate) open_bquote_dbls: i32,
    pub(crate) last_bquote_esc: i32,

    pub(crate) rx_open_parens: i32,
    pub(crate) rx_first_part: bool,

    pub(crate) lit_on: bool,
    pub(crate) lit_bs: Vec<u8>,

    /// The depth of nesting, in units of [`NESTING_CHAIN`]: see [`MAX_NESTING`].
    pub(crate) nesting: usize,
    /// The depth of the deepest node, in units of [`NESTING_CHAIN`], of the tree which the innermost chain has read
    /// so far, with the links which wrap it: see [`Parser::chain`].
    pub(crate) peak: usize,
    /// How many links of chains the parser has read, in units of [`NESTING_CHAIN`]: see [`PendingHdoc::nesting`].
    links: usize,
}

/// How deep a script can nest: statements in statements, words in words, and arithmetic and test expressions in
/// themselves, together. Each level is a few frames of recursion of the parser, so a deeper script is an error
/// instead of a stack overflow (mvdan.cc/sh is written in Go, whose stacks grow). A level takes up to 16 KiB of stack
/// in a debug build, and the default stack of a thread is 2 MiB. No real script comes close.
pub const MAX_NESTING: usize = 100;

/// The share of a level which a link of a chain takes: `&&`, `||`, `|`, `elif` and the operators of arithmetic. A
/// chain is a loop in the parser, but a deep tree after it, which dropping and walking it recurse into. A link of
/// `&&`, `||`, `|` or a left-associative operator wraps all the tree before it, which counts too: see
/// [`Parser::chain`].
pub(crate) const NESTING_CHAIN: usize = 1;

/// A level of nesting, in units of [`NESTING_CHAIN`]: a chain can have 8 links for each level.
pub(crate) const NESTING_LEVEL: usize = 8;

/// Parses a script as jactionlint does with mvdan.cc/sh: the bash variant, comments dropped.
pub fn parse(src: &str) -> Result<File, Error> {
    let mut p = Parser::new(src.as_bytes());
    p.rune();
    p.next();
    let stmts = p.stmt_list(&[]);
    if p.err.is_none() {
        // EOF immediately after heredoc word so no newline to trigger the parsing error.
        p.do_heredocs();
    }
    if let Some(err) = p.err.take() {
        return Err(err);
    }
    let mut f = File { stmts };
    let mut bodies = std::mem::take(&mut p.hdoc_bodies);
    for s in &mut f.stmts {
        attach_stmt(s, &mut bodies);
    }
    Ok(f)
}

impl<'a> Parser<'a> {
    fn new(src: &'a [u8]) -> Parser<'a> {
        Parser {
            src,
            src_pos: 0,
            offs: 0,
            bs_len: 0,
            bsp: 0,
            r: 0,
            w: 0,
            spaced: false,
            err: None,
            read_err: false,
            read_eof: false,
            tok: Token::Illegal,
            val: String::new(),
            line: 1,
            col: 1,
            pos: Pos::default(),
            quote: Quote::NO_STATE,
            eql_offs: 0,
            forbid_nested: false,
            buried_hdocs: 0,
            heredocs: HdocList::default(),
            hdoc_stops: Vec::new(),
            hdoc_words: Vec::new(),
            hdoc_bodies: Vec::new(),
            parsing_doc: false,
            open_nodes: 0,
            open_bquotes: 0,
            open_bquote_dbls: 0,
            last_bquote_esc: 0,
            rx_open_parens: 0,
            rx_first_part: false,
            lit_on: false,
            lit_bs: Vec::new(),
            nesting: 0,
            peak: 0,
            links: 0,
        }
    }

    /// Goes `units` deeper, or fails with an error when the script nests deeper than [`MAX_NESTING`]. The caller
    /// restores [`Parser::nesting`] when it returns, as [`Parser::nested`] does.
    pub(crate) fn deeper(&mut self, units: usize) -> bool {
        if self.nesting + units > MAX_NESTING * NESTING_LEVEL {
            self.too_deep();
            return false;
        }
        self.nesting += units;
        self.peak = self.peak.max(self.nesting);
        true
    }

    fn too_deep(&mut self) {
        self.cur_err(format!("the script is nested too deeply. it can nest at most {MAX_NESTING} levels"));
    }

    /// Reads a left-associative chain with `f`: `&&` and `||`, `|`, or an operator of arithmetic. `f` calls
    /// [`Parser::link`] before each link. `a && b && c` is `(a && b) && c`, so a link wraps all the tree read before
    /// it and makes it deeper, not only what follows: `{ a && a; } && a && a` nests as deep as both chains together,
    /// and so does `1*1*1+1+1`. [`Parser::nesting`] is the depth at which the parser reads, which a link of an
    /// earlier chain no longer counts in; [`Parser::peak`] is the depth of the tree, which links do.
    pub(crate) fn chain<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let outer = std::mem::replace(&mut self.peak, self.nesting);
        let r = self.nested(0, f);
        self.peak = self.peak.max(outer);
        r
    }

    /// Goes a link of a chain deeper (see [`Parser::chain`]), or fails like [`Parser::deeper`] when the tree read so
    /// far would nest too deeply.
    pub(crate) fn link(&mut self) -> bool {
        if self.peak + NESTING_CHAIN > MAX_NESTING * NESTING_LEVEL {
            self.too_deep();
            return false;
        }
        self.peak += NESTING_CHAIN;
        self.links += NESTING_CHAIN;
        self.deeper(NESTING_CHAIN)
    }

    /// Runs `f` `units` deeper and restores the depth after it, with the links of chains which `f` read.
    pub(crate) fn nested<T>(&mut self, units: usize, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let saved = self.nesting;
        let r = if self.deeper(units) { f(self) } else { None };
        self.nesting = saved;
        r
    }

    fn incomplete(&self) -> bool {
        self.open_nodes > 0 || !self.lit_bs.is_empty()
    }

    /// nextPos: the position of the next rune, `r`.
    pub(crate) fn next_pos(&self) -> Pos {
        let offset = (self.offs as i64 + self.bsp as i64 - self.w as i64).max(0);
        Pos::new(offset as usize, self.line as usize, self.col as usize)
    }

    pub(crate) fn lit(&self, pos: Pos, val: String) -> Lit {
        Lit { value_pos: pos, value_end: self.next_pos(), value: val }
    }

    fn word_any_number(&mut self) -> Word {
        Word { parts: self.word_parts(Vec::new()) }
    }

    pub(crate) fn word_one(part: WordPart) -> Word {
        Word { parts: vec![part] }
    }

    fn pre_nested(&mut self, quote: Quote) -> SaveState {
        let s = SaveState { quote: self.quote, buried_hdocs: self.buried_hdocs };
        self.buried_hdocs = self.heredocs.len;
        self.quote = quote;
        s
    }

    pub(crate) fn post_nested(&mut self, s: SaveState) {
        self.quote = s.quote;
        self.buried_hdocs = s.buried_hdocs;
    }

    pub(crate) fn do_heredocs(&mut self) {
        let start = self.buried_hdocs;
        let end = self.heredocs.len;
        if end <= start {
            // Nothing to do; don't even issue a read.
            return;
        }
        let view = self.heredocs.buf.clone();
        self.rune(); // consume '\n', since we know tok is Newl
        let old = self.quote;
        self.heredocs.len = self.buried_hdocs;
        for i in 0..end - start {
            if self.err.is_some() {
                break;
            }
            let r = view.borrow()[start + i];
            self.quote = if r.op == RedirOperator::DashHdoc { Quote::HDOC_BODY_TABS } else { Quote::HDOC_BODY };
            let (stop, quoted) = self.hdoc_words[r.id].clone();
            self.hdoc_stops.push(Some(stop));
            if i > 0 && self.r == rune_of('\n') {
                self.rune();
            }
            // The body is read after the newline, where the blocks and substitutions around the operator have
            // closed, but it goes in the tree under the operator: it nests from there, and the links read since may
            // have wrapped the operator (or not: counting them all errs on the safe side).
            let saved = self.nesting;
            self.nesting = self.nesting.max(r.nesting + (self.links - r.links));
            let body = if quoted {
                self.quoted_hdoc_word()
            } else {
                self.next();
                self.get_word()
            };
            self.nesting = saved;
            self.hdoc_bodies[r.id] = body;
            if let Some(Some(stop)) = self.hdoc_stops.last() {
                let text = format!("unclosed here-document {}", q(&super::lexer::lossy(stop)));
                self.pos_err(r.pos, text);
            }
            self.hdoc_stops.pop();
        }
        self.quote = old;
    }

    pub(crate) fn got(&mut self, tok: Token) -> bool {
        if self.tok == tok {
            self.next();
            return true;
        }
        false
    }

    fn got_rsrv(&mut self, val: &str) -> (Pos, bool) {
        let pos = self.pos;
        if self.tok == Token::LitWord && self.val == val {
            self.next();
            return (pos, true);
        }
        (pos, false)
    }

    pub(crate) fn follow_err(&mut self, pos: Pos, left: String, right: String) {
        self.pos_err(pos, format!("{left} must be followed by {right}"));
    }

    pub(crate) fn follow_err_exp(&mut self, pos: Pos, left: String) {
        self.follow_err(pos, left, "an expression".to_string());
    }

    fn follow(&mut self, lpos: Pos, left: &str, tok: Token) {
        if !self.got(tok) {
            self.follow_err(lpos, q(left), qt(tok));
        }
    }

    fn follow_rsrv(&mut self, lpos: Pos, left: &str, val: &str) -> Pos {
        let (pos, ok) = self.got_rsrv(val);
        if !ok {
            self.follow_err(lpos, q(left), q(val));
        }
        pos
    }

    fn follow_stmts(&mut self, left: &str, lpos: Pos, stops: &[&str]) -> Vec<Stmt> {
        if self.got(Token::Semicolon) {
            self.follow_err(lpos, q(left), "a statement list".to_string());
            return Vec::new();
        }
        let stmts = self.stmt_list(stops);
        if stmts.is_empty() {
            self.follow_err(lpos, q(left), "a statement list".to_string());
        }
        stmts
    }

    fn follow_word_tok(&mut self, tok: Token, pos: Pos) -> Option<Word> {
        let w = self.get_word();
        if w.is_none() {
            self.follow_err(pos, qt(tok), "a word".to_string());
        }
        w
    }

    fn stmt_end(&mut self, npos: Pos, start: &str, end: &str) -> Pos {
        let (pos, ok) = self.got_rsrv(end);
        if !ok {
            self.pos_err(npos, format!("{} statement must end with {}", q(start), q(end)));
        }
        pos
    }

    pub(crate) fn quote_err(&mut self, lpos: Pos, quote: Token) {
        let text = format!("reached {} without closing quote {}", qt(self.tok), qt(quote));
        self.pos_err(lpos, text);
    }

    pub(crate) fn matching_err(&mut self, lpos: Pos, left: Token, right: Token) {
        let text = format!("reached {} without matching {} with {}", qt(self.tok), qt(left), qt(right));
        self.pos_err(lpos, text);
    }

    pub(crate) fn matched(&mut self, lpos: Pos, left: Token, right: Token) -> Pos {
        let pos = self.pos;
        if !self.got(right) {
            self.matching_err(lpos, left, right);
        }
        pos
    }

    fn err_pass(&mut self, err: Error) {
        if self.err.is_none() {
            self.err = Some(err);
            self.bsp = self.bs_len + 1;
            self.r = RUNE_EOF;
            self.w = 1;
            self.tok = Token::Eof;
        }
    }

    pub(crate) fn pos_err(&mut self, pos: Pos, text: String) {
        let incomplete = self.tok == Token::Eof && self.incomplete();
        self.err_pass(Error::Parse(ParseError { pos, text, incomplete }));
    }

    pub(crate) fn cur_err(&mut self, text: String) {
        self.pos_err(self.pos, text);
    }

    /// checkLang for a feature of another shell: always an error in bash.
    pub(crate) fn lang_err(&mut self, pos: Pos, lang: &'static str, feature: String) {
        self.err_pass(Error::Lang(LangError { pos, feature, langs: vec![lang] }));
    }

    fn stmts(&mut self, out: &mut Vec<Stmt>, stops: &[&str]) {
        let mut got_end = true;
        while self.tok != Token::Eof {
            let new_line = self.got(Token::Newl);
            match self.tok {
                Token::LitWord => {
                    if stops.contains(&self.val.as_str()) {
                        break;
                    }
                    if self.val == "}" {
                        self.cur_err(format!("{} can only be used to close a block", qt(Token::RightBrace)));
                    }
                }
                Token::RightParen => {
                    if self.quote == Quote::SUB_CMD {
                        break;
                    }
                }
                Token::BckQuote => {
                    if self.backquote_end() {
                        break;
                    }
                }
                Token::DblSemicolon | Token::SemiAnd | Token::DblSemiAnd | Token::SemiOr => {
                    if self.quote == Quote::SWITCH_CASE {
                        break;
                    }
                    self.cur_err(format!("{} can only be used in a case clause", qt(self.tok)));
                }
                _ => {}
            }
            if !new_line && !got_end {
                self.cur_err("statements must be separated by &, ; or a newline".to_string());
            }
            if self.tok == Token::Eof {
                break;
            }
            self.open_nodes += 1;
            let s = self.get_stmt(true, false, false);
            self.open_nodes -= 1;
            let Some(s) = s else {
                self.invalid_stmt_start();
                break;
            };
            got_end = s.semicolon.is_valid();
            out.push(s);
        }
    }

    pub(crate) fn stmt_list(&mut self, stops: &[&str]) -> Vec<Stmt> {
        let mut stmts = Vec::new();
        self.stmts(&mut stmts, stops);
        stmts
    }

    fn invalid_stmt_start(&mut self) {
        match self.tok {
            Token::Semicolon | Token::And | Token::Or | Token::AndAnd | Token::OrOr => {
                self.cur_err(format!("{} can only immediately follow a statement", qt(self.tok)));
            }
            Token::RightParen => self.cur_err(format!("{} can only be used to close a subshell", qt(self.tok))),
            _ => self.cur_err(format!("{} is not a valid start for a statement", qt(self.tok))),
        }
    }

    pub(crate) fn get_word(&mut self) -> Option<Word> {
        let w = self.word_any_number();
        if !w.parts.is_empty() && self.err.is_none() {
            return Some(w);
        }
        None
    }

    fn get_lit(&mut self) -> Option<Lit> {
        if self.tok.is_lit() {
            let l = self.lit(self.pos, self.val.clone());
            self.next();
            return Some(l);
        }
        None
    }

    fn word_parts(&mut self, mut wps: Vec<WordPart>) -> Vec<WordPart> {
        let restore = self.quote == Quote::NO_STATE;
        if restore {
            self.quote = Quote::UNQUOTED_WORD_CONT;
        }
        loop {
            self.open_nodes += 1;
            let n = self.word_part();
            self.open_nodes -= 1;
            let Some(n) = n else {
                break;
            };
            wps.push(n);
            if self.spaced {
                break;
            }
        }
        if restore {
            self.quote = Quote::NO_STATE;
        }
        wps
    }

    fn ensure_no_nested(&mut self, pos: Pos) {
        if self.forbid_nested {
            self.pos_err(pos, "expansions not allowed in heredoc words".to_string());
        }
    }

    fn word_part(&mut self) -> Option<WordPart> {
        self.nested(NESTING_LEVEL, Parser::word_part_nested)
    }

    fn word_part_nested(&mut self) -> Option<WordPart> {
        match self.tok {
            Token::Lit | Token::LitWord | Token::LitRedir => {
                let l = self.lit(self.pos, self.val.clone());
                self.next();
                Some(WordPart::Lit(l))
            }
            Token::DollBrace => {
                self.ensure_no_nested(self.pos);
                match ch(self.r) {
                    '|' | ' ' | '\t' | '\n' => {
                        let mut cs = CmdSubst {
                            left: self.pos,
                            temp_file: self.r != rune_of('|'),
                            reply_var: self.r == rune_of('|'),
                            ..Default::default()
                        };
                        let old = self.pre_nested(Quote::SUB_CMD_BRACES);
                        self.rune(); // don't tokenize '|'
                        self.next();
                        cs.stmts = self.stmt_list(&["}"]);
                        self.post_nested(old);
                        let (pos, ok) = self.got_rsrv("}");
                        if !ok {
                            self.matching_err(cs.left, Token::DollBrace, Token::RightBrace);
                        }
                        cs.right = pos;
                        Some(WordPart::CmdSubst(cs))
                    }
                    _ => self.param_exp().map(|pe| WordPart::ParamExp(Box::new(pe))),
                }
            }
            Token::DollDblParen | Token::DollBrack => {
                self.ensure_no_nested(self.pos);
                let left = self.tok;
                let mut ar = ArithmExp { left: self.pos, bracket: left == Token::DollBrack, ..Default::default() };
                let old = self.pre_nested(Quote::ARITHM_EXPR);
                self.next();
                if self.got(Token::Hash) {
                    self.lang_err(ar.left, "mksh", "unsigned expressions".to_string());
                }
                ar.x = self.follow_arithm(left, ar.left).unwrap_or_default();
                if ar.bracket {
                    if self.tok != Token::RightBrack {
                        self.arithm_matching_err(ar.left, Token::DollBrack, Token::RightBrack);
                    }
                    self.post_nested(old);
                    ar.right = self.pos;
                    self.next();
                } else {
                    ar.right = self.arithm_end(Token::DollDblParen, ar.left, old);
                }
                Some(WordPart::ArithmExp(Box::new(ar)))
            }
            Token::DollParen => {
                self.ensure_no_nested(self.pos);
                Some(WordPart::CmdSubst(self.cmd_subst()))
            }
            Token::Dollar => {
                let Some(pe) = self.param_exp() else {
                    // was not actually a parameter expansion, like: "foo$"
                    let l = self.lit(self.pos, "$".to_string());
                    self.next();
                    return Some(WordPart::Lit(l));
                };
                self.ensure_no_nested(pe.dollar);
                Some(WordPart::ParamExp(Box::new(pe)))
            }
            Token::AssgnParen | Token::CmdIn | Token::CmdOut => {
                if self.tok == Token::AssgnParen {
                    self.lang_err(self.pos, "zsh", format!("{} process substitutions", qt(self.tok)));
                }
                self.ensure_no_nested(self.pos);
                let op = ProcOperator::from_token(self.tok).unwrap_or(ProcOperator::CmdIn);
                let op_pos = self.pos;
                let old = self.pre_nested(Quote::SUB_CMD);
                self.next();
                let stmts = self.stmt_list(&[]);
                self.post_nested(old);
                let rparen = self.matched(op_pos, op.token(), Token::RightParen);
                Some(WordPart::ProcSubst(ProcSubst { op_pos, rparen, op, stmts }))
            }
            Token::SglQuote | Token::DollSglQuote => {
                let mut sq =
                    SglQuoted { left: self.pos, dollar: self.tok == Token::DollSglQuote, ..Default::default() };
                let mut r = self.r;
                self.new_lit(r);
                loop {
                    match ch(r) {
                        '\\' => {
                            if sq.dollar {
                                self.rune();
                            }
                        }
                        '\'' => {
                            sq.right = self.next_pos();
                            sq.value = self.end_lit();
                            self.rune();
                            self.next();
                            return Some(WordPart::SglQuoted(sq));
                        }
                        _ if r == ESC_NEWL => self.lit_bs.extend_from_slice(b"\\\n"),
                        _ if r == RUNE_EOF => {
                            self.tok = Token::Eof;
                            self.quote_err(sq.left, Token::SglQuote);
                            return None;
                        }
                        _ => {}
                    }
                    r = self.rune();
                }
            }
            Token::DblQuote | Token::DollDblQuote => {
                if self.quote == Quote::DBL_QUOTES {
                    // tok is DblQuote, as "foo$" puts $ in the lit
                    return None;
                }
                Some(WordPart::DblQuoted(self.dbl_quoted()))
            }
            Token::BckQuote => {
                if self.backquote_end() {
                    return None;
                }
                self.ensure_no_nested(self.pos);
                let mut cs = CmdSubst { left: self.pos, backquotes: true, ..Default::default() };
                let old = self.pre_nested(Quote::SUB_CMD_BCKQUO);
                self.open_bquotes += 1;
                if old.quote == Quote::DBL_QUOTES {
                    self.open_bquote_dbls += 1;
                }

                // The lexer didn't call rune, so that it could have the right openBquotes to handle backslashes.
                self.rune();

                self.next();
                cs.stmts = self.stmt_list(&[]);
                if self.tok == Token::BckQuote && self.last_bquote_esc < self.open_bquotes - 1 {
                    // e.g. found ` before the nested backquote \` was closed.
                    self.tok = Token::Eof;
                    self.quote_err(cs.left, Token::BckQuote);
                }
                self.post_nested(old);
                self.open_bquotes -= 1;
                if old.quote == Quote::DBL_QUOTES {
                    self.open_bquote_dbls -= 1;
                }
                cs.right = self.pos;

                // Like above, the lexer didn't call rune.
                self.rune();
                if !self.got(Token::BckQuote) {
                    self.quote_err(cs.left, Token::BckQuote);
                }
                Some(WordPart::CmdSubst(cs))
            }
            Token::GlobQuest | Token::GlobStar | Token::GlobPlus | Token::GlobAt | Token::GlobExcl => {
                let op = GlobOperator::from_token(self.tok).unwrap_or(GlobOperator::GlobOne);
                let op_pos = self.pos;
                let mut lparens = 1;
                let mut r = self.r;
                self.new_lit(r);
                loop {
                    match ch(r) {
                        _ if r == RUNE_EOF => break,
                        '(' => lparens += 1,
                        ')' => {
                            lparens -= 1;
                            if lparens == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    r = self.rune();
                }
                let val = self.end_lit();
                let pattern = self.lit(pos_add_col(op_pos, 2), val);
                self.rune();
                self.next();
                if lparens != 0 {
                    self.matching_err(op_pos, op.token(), Token::RightParen);
                }
                Some(WordPart::ExtGlob(ExtGlob { op_pos, op, pattern }))
            }
            _ => None,
        }
    }

    fn cmd_subst(&mut self) -> CmdSubst {
        let mut cs = CmdSubst { left: self.pos, ..Default::default() };
        let old = self.pre_nested(Quote::SUB_CMD);
        self.next();
        cs.stmts = self.stmt_list(&[]);
        self.post_nested(old);
        cs.right = self.matched(cs.left, Token::DollParen, Token::RightParen);
        cs
    }

    fn dbl_quoted(&mut self) -> DblQuoted {
        let mut q = DblQuoted { left: self.pos, dollar: self.tok == Token::DollDblQuote, ..Default::default() };
        let old = self.quote;
        self.quote = Quote::DBL_QUOTES;
        self.next();
        q.parts = self.word_parts(Vec::new());
        self.quote = old;
        q.right = self.pos;
        if !self.got(Token::DblQuote) {
            self.quote_err(q.left, Token::DblQuote);
        }
        q
    }

    /// paramExp parses `$a` or `${...}`, as tok is Dollar or DollBrace. It returns None when a Dollar does not
    /// start a parameter expansion, which is then a literal.
    fn param_exp(&mut self) -> Option<ParamExp> {
        let old = self.quote;
        self.quote = Quote::RUNE_BY_RUNE;
        let mut pe = ParamExp { dollar: self.pos, short: self.tok == Token::Dollar, ..Default::default() };
        if !pe.short && self.r == rune_of('(') {
            self.lang_err(pe.pos(), "zsh", "parameter expansion flags".to_string());
        }
        if !pe.short {
            // Prefixes, like ${#name} to get the length of a variable.
            let prefix = ch(self.r);
            if matches!(prefix, '#' | '%' | '!' | '+') && self.param_name_start(&pe) {
                match prefix {
                    '#' => pe.length = true,
                    '%' => self.lang_err(pe.pos(), "mksh", "`${%foo}`".to_string()),
                    '!' => pe.excl = true,
                    _ => self.lang_err(pe.pos(), "zsh", "`${+foo}`".to_string()),
                }
            }
        }
        if !self.param_exp_parameter(&mut pe) {
            self.quote = old;
            return None; // just "$"
        }
        // In short mode, any indexing or suffixes is not allowed, and we don't require '}'.
        if pe.short {
            self.quote = old;
            self.next();
            return Some(pe);
        }
        // Index expressions like ${foo[1]}. Expansion suffixes can be combined, like ${foo[@]//replace/with}.
        if self.r == rune_of('[') {
            if let Some(param) = &pe.param
                && !valid_name(&param.value)
            {
                let pos = self.next_pos();
                self.pos_err(pos, "cannot index a special parameter name".to_string());
            }
            self.pos = self.next_pos();
            self.rune();
            pe.index = self.either_index();
        }
        let tok_rune = self.r;
        self.pos = self.next_pos();
        self.tok = self.param_token(self.r);
        if self.tok == Token::RightBrace {
            pe.rbrace = self.pos;
            self.quote = old;
            self.next();
            return Some(pe);
        }
        if self.tok != Token::Eof && pe.length {
            self.cur_err("cannot combine multiple parameter expansion operators".to_string());
        }
        match self.tok {
            Token::Slash | Token::DblSlash => {
                // pattern search and replace
                let mut repl = Replace { all: self.tok == Token::DblSlash, ..Default::default() };
                self.quote = Quote::PARAM_EXP_REPL;
                self.next();
                repl.orig = self.get_word();
                self.quote = Quote::PARAM_EXP_EXP;
                if self.got(Token::Slash) {
                    repl.with = self.get_word();
                }
                pe.repl = Some(Box::new(repl));
            }
            Token::Colon => {
                // slicing
                let mut slice = Slice::default();
                let mut colon_pos = self.pos;
                self.quote = Quote::PARAM_EXP_SLICE;
                self.next();
                if self.tok != Token::Colon {
                    slice.offset = self.follow_arithm(Token::Colon, colon_pos);
                }
                colon_pos = self.pos;
                if self.got(Token::Colon) {
                    slice.length = self.follow_arithm(Token::Colon, colon_pos);
                }
                pe.slice = Some(Box::new(slice));
                // Need to use a different matched style so arithm errors get reported correctly
                self.quote = old;
                pe.rbrace = self.pos;
                self.matched_arithm(pe.dollar, Token::DollBrace, Token::RightBrace);
                return Some(pe);
            }
            Token::Caret | Token::DblCaret | Token::Comma | Token::DblComma => {
                // upper/lower case
                pe.exp = Some(Box::new(self.param_exp_exp()));
            }
            Token::At | Token::Star => {
                if self.tok == Token::Star && !pe.excl {
                    self.cur_err(format!("not a valid parameter expansion operator: {}", qt(self.tok)));
                } else if pe.excl && self.r == rune_of('}') {
                    pe.names = ParNamesOperator::from_token(self.tok);
                    self.next();
                } else {
                    pe.exp = Some(Box::new(self.param_exp_exp()));
                }
            }
            Token::Plus
            | Token::ColPlus
            | Token::Minus
            | Token::ColMinus
            | Token::Quest
            | Token::ColQuest
            | Token::Assgn
            | Token::ColAssgn
            | Token::Perc
            | Token::DblPerc
            | Token::Hash
            | Token::DblHash
            | Token::ColHash
            | Token::ColPipe
            | Token::ColStar => {
                pe.exp = Some(Box::new(self.param_exp_exp()));
            }
            Token::Eof => {}
            _ => {
                if param_name_rune(tok_rune) {
                    match &pe.param {
                        Some(param) => {
                            let text = format!("{} cannot be followed by a word", q(&param.value));
                            self.cur_err(text);
                        }
                        None => self.cur_err("nested parameter expansion cannot be followed by a word".to_string()),
                    }
                } else {
                    let text = format!("not a valid parameter expansion operator: {}", q(&rune_string(tok_rune)));
                    self.cur_err(text);
                }
            }
        }
        if self.tok != Token::Eof && self.tok != Token::RightBrace {
            self.tok = self.param_token(self.r);
        }
        self.quote = old;
        pe.rbrace = self.matched(pe.dollar, Token::DollBrace, Token::RightBrace);
        Some(pe)
    }

    /// paramNameStart: whether a parameter name can begin after a prefix rune such as the '#' in ${#foo},
    /// consuming the prefix rune if so.
    fn param_name_start(&mut self, pe: &ParamExp) -> bool {
        let r = self.peek();
        if param_name_start_rune(r as Rune) || (!pe.short && (r == b'"' || r == RUNE_SELF)) {
            self.rune();
            return true;
        }
        false
    }

    /// paramExpParameter, with nestedParameterStart: reads the name of the parameter into `pe`. It returns false
    /// when a short expansion has no valid name, which makes it a literal `$`.
    fn param_exp_parameter(&mut self, pe: &mut ParamExp) -> bool {
        // Nested parameter expansions like ${"$(foo)"} are zsh's: an error in bash.
        if !pe.short {
            let mut quote_pos = Pos::default();
            if self.r == rune_of('"') {
                quote_pos = self.next_pos();
                self.rune();
            }
            if self.r != rune_of('$') {
                if quote_pos.is_valid() {
                    self.tok = Token::Dollar;
                    self.pos_err(pe.pos(), "invalid nested parameter expansion".to_string());
                    if self.r != rune_of('"') {
                        self.tok = self.param_token(self.r);
                        if self.tok == Token::Illegal {
                            self.pos_err(pe.pos(), "invalid nested parameter expansion".to_string());
                        } else {
                            self.quote_err(quote_pos, Token::DblQuote);
                        }
                    }
                    self.rune();
                    return true;
                }
            } else {
                let p1 = self.peek();
                if p1 == b'{' || p1 == b'(' {
                    self.pos = self.next_pos();
                    self.lang_err(self.pos, "zsh", "nested parameter expansions".to_string());
                }
            }
        }
        // The parameter name itself, like $foo or $?.
        let r = self.r;
        match ch(r) {
            '?' | '-' if pe.length && self.peek() != b'}' => {
                // actually ${#-default}, not ${#-}; fix the ambiguity
                pe.length = false;
                let pos = self.next_pos();
                let mut l = self.lit(pos_add_col(pos, -1), "#".to_string());
                l.value_end = pos;
                pe.param = Some(l);
            }
            '?' | '-' | '@' | '*' | '#' | '!' | '$' => {
                let pos = self.next_pos();
                self.rune();
                pe.param = Some(self.lit(pos, rune_string(r)));
            }
            _ => {
                // $1a is ${1}a, but ${1a} is not.
                let pos = self.next_pos();
                if pe.short && single_rune_param(self.r) {
                    self.val = rune_string(self.r);
                    self.rune();
                } else {
                    self.new_lit(self.r);
                    while self.r != RUNE_EOF {
                        if !param_name_rune(self.r) && self.r != ESC_NEWL {
                            break;
                        }
                        self.rune();
                    }
                    self.val = self.end_lit();
                    if !number_literal(self.val.as_bytes()) && !valid_name(&self.val) {
                        if pe.short {
                            return false; // just "$"
                        }
                        self.pos_err(pos, "invalid parameter name".to_string());
                    }
                }
                pe.param = Some(self.lit(pos, self.val.clone()));
            }
        }
        true
    }

    fn param_exp_exp(&mut self) -> Expansion {
        let op = ParExpOperator::from_token(self.tok).unwrap_or(ParExpOperator::DefaultUnset);
        if matches!(op, ParExpOperator::MatchEmpty | ParExpOperator::ArrayExclude | ParExpOperator::ArrayIntersect) {
            self.lang_err(self.pos, "zsh", format!("${{name{op}arg}}"));
        }
        self.quote = Quote::PARAM_EXP_EXP;
        self.next();
        if op == ParExpOperator::OtherParamOps {
            if !self.tok.is_lit() {
                self.cur_err("@ expansion operator requires a literal".to_string());
            }
            match self.val.as_str() {
                "a" | "k" | "u" | "A" | "E" | "K" | "L" | "P" | "U" | "Q" => {}
                "#" => self.lang_err(self.pos, "mksh", "this expansion operator".to_string()),
                _ => {
                    let text = format!("invalid @ expansion operator {}", q(&self.val));
                    self.cur_err(text);
                }
            }
        }
        Expansion { op, word: self.get_word() }
    }

    pub(crate) fn either_index(&mut self) -> Option<ArithmExpr> {
        let old = self.quote;
        let lpos = self.pos;
        self.quote = Quote::PARAM_EXP_ARITHM;
        self.next();
        if self.tok == Token::Star || self.tok == Token::At {
            self.val = self.tok.as_str().to_string();
            self.tok = Token::LitWord;
        }
        let expr = self.follow_arithm(Token::LeftBrack, lpos);
        self.quote = old;
        self.matched_arithm(lpos, Token::LeftBrack, Token::RightBrack);
        expr
    }

    pub(crate) fn stop_token(&self) -> bool {
        match self.tok {
            Token::Eof
            | Token::Newl
            | Token::Semicolon
            | Token::And
            | Token::Or
            | Token::AndAnd
            | Token::OrOr
            | Token::OrAnd
            | Token::DblSemicolon
            | Token::SemiAnd
            | Token::DblSemiAnd
            | Token::SemiOr
            | Token::RightParen => true,
            Token::BckQuote => self.backquote_end(),
            _ => false,
        }
    }

    pub(crate) fn backquote_end(&self) -> bool {
        self.last_bquote_esc < self.open_bquotes
    }

    /// The bytes of the value before the `=` at eqlOffs, if it is in the value.
    fn val_before_eql(&self, end: usize) -> &[u8] {
        &self.val.as_bytes()[..end.min(self.val.len())]
    }

    fn has_valid_ident(&self) -> bool {
        if !self.tok.is_lit() {
            return false;
        }
        if self.eql_offs > 0 {
            let mut end = self.eql_offs as usize;
            if self.val.as_bytes().get(end - 1) == Some(&b'+') {
                end -= 1; // a+=x
            }
            if std::str::from_utf8(self.val_before_eql(end)).is_ok_and(valid_name) {
                return true;
            }
        } else if !valid_name(&self.val) {
            return false; // *[i]=x
        }
        self.r == rune_of('[') // a[i]=x
    }

    fn get_assign(&mut self, need_equal: bool) -> Option<Assign> {
        let mut as_ = Assign::default();
        if self.eql_offs > 0 {
            // foo=bar
            let eql = self.eql_offs as usize;
            let mut name_end = eql;
            if self.val.as_bytes().get(eql - 1) == Some(&b'+') {
                // a+=b
                as_.append = true;
                name_end -= 1;
            }
            let name = super::lexer::lossy(self.val_before_eql(name_end));
            let mut name = self.lit(self.pos, name);
            // since we're not using the entire val
            name.value_end = pos_add_col(name.value_pos, name_end as i64);
            as_.name = Some(name);
            let rest = super::lexer::lossy(self.val.as_bytes().get(eql + 1..).unwrap_or_default());
            let mut left = self.lit(pos_add_col(self.pos, 1), rest);
            if !left.value.is_empty() {
                left.value_pos = pos_add_col(left.value_pos, eql as i64);
                as_.value = Some(Parser::word_one(WordPart::Lit(left)));
            }
            self.next();
        } else {
            // foo[x]=bar
            as_.name = Some(self.lit(self.pos, self.val.clone()));
            // hasValidIdent already checks r is '['
            self.rune();
            self.pos = pos_add_col(self.pos, 1);
            as_.index = self.either_index();
            if self.spaced || self.stop_token() {
                if need_equal {
                    self.follow_err(as_.pos(), q("a[b]"), qt(Token::Assgn));
                } else {
                    as_.naked = true;
                    return Some(as_);
                }
            }
            if self.tok == Token::AssgnParen {
                self.cur_err("arrays cannot be nested".to_string());
                return None;
            }
            if self.val.starts_with('+') {
                as_.append = true;
                self.val.remove(0);
                self.pos = pos_add_col(self.pos, 1);
            }
            if !self.val.starts_with('=') {
                let left = if as_.append { "a[b]+" } else { "a[b]" };
                self.follow_err(as_.pos(), q(left), qt(Token::Assgn));
                return None;
            }
            self.pos = pos_add_col(self.pos, 1);
            self.val.remove(0);
            if self.val.is_empty() {
                self.next();
            }
        }
        if self.spaced || self.stop_token() {
            return Some(as_);
        }
        if as_.value.is_none() && self.tok == Token::LeftParen {
            let mut array = ArrayExpr { lparen: self.pos, ..Default::default() };
            let old = self.pre_nested(Quote::ARRAY_ELEMS);
            self.next();
            self.got(Token::Newl);
            while self.tok != Token::Eof && self.tok != Token::RightParen {
                let mut ae = ArrayElem::default();
                if self.tok == Token::LeftBrack {
                    let left = self.pos;
                    ae.index = self.either_index();
                    if self.tok == Token::AssgnParen {
                        self.cur_err("arrays cannot be nested".to_string());
                        return None;
                    }
                    self.follow(left, "[x]", Token::Assgn);
                }
                ae.value = self.get_word();
                if ae.value.is_none() {
                    match self.tok {
                        Token::Newl | Token::RightParen | Token::LeftBrack => {}
                        _ => {
                            self.cur_err("array element values must be words".to_string());
                            return None;
                        }
                    }
                }
                array.elems.push(ae);
                self.got(Token::Newl);
            }
            self.post_nested(old);
            array.rparen = self.matched(array.lparen, Token::LeftParen, Token::RightParen);
            as_.array = Some(array);
        } else if let Some(w) = self.get_word() {
            match &mut as_.value {
                None => as_.value = Some(w),
                Some(v) => v.parts.extend(w.parts),
            }
        }
        Some(as_)
    }

    fn peek_redir(&self) -> bool {
        matches!(
            self.tok,
            Token::LitRedir
                | Token::RdrOut
                | Token::AppOut
                | Token::RdrIn
                | Token::RdrInOut
                | Token::DplIn
                | Token::DplOut
                | Token::RdrClob
                | Token::AppClob
                | Token::Hdoc
                | Token::DashHdoc
                | Token::WordHdoc
                | Token::RdrAll
                | Token::RdrAllClob
                | Token::AppAll
                | Token::AppAllClob
        )
    }

    fn do_redirect(&mut self, s: &mut Stmt) {
        let n = self.get_lit();
        let op = RedirOperator::from_token(self.tok).unwrap_or(RedirOperator::RdrOut);
        let op_pos = self.pos;
        if matches!(op, RedirOperator::AppClob | RedirOperator::RdrAllClob | RedirOperator::AppAllClob) {
            self.lang_err(self.pos, "zsh", format!("{} redirects", q(op.as_str())));
        }
        self.next();
        let mut r = Redirect { op_pos, op, n, word: Word::default(), hdoc: None, hdoc_id: 0 };
        match op {
            RedirOperator::Hdoc | RedirOperator::DashHdoc => {
                let old = self.quote;
                self.quote = Quote::HDOC_WORD;
                self.forbid_nested = true;
                let id = self.hdoc_bodies.len();
                self.hdoc_bodies.push(None);
                self.hdoc_words.push((Vec::new(), false));
                self.heredocs.push(PendingHdoc { id, op, pos: r.pos(), nesting: self.nesting, links: self.links });
                r.hdoc_id = id;
                let word = self.follow_word_tok(op.token(), op_pos);
                if let Some(w) = &word {
                    self.hdoc_words[id] = unquoted_word_bytes(w);
                }
                r.word = word.unwrap_or_default();
                self.quote = old;
                self.forbid_nested = false;
                s.redirs.push(r);
                if self.tok == Token::Newl {
                    self.do_heredocs();
                }
            }
            _ => {
                r.word = self.follow_word_tok(op.token(), op_pos).unwrap_or_default();
                s.redirs.push(r);
            }
        }
    }

    fn get_stmt(&mut self, read_end: bool, bin_cmd: bool, fn_body: bool) -> Option<Stmt> {
        self.nested(NESTING_LEVEL, |p| p.chain(|p| p.get_stmt_nested(read_end, bin_cmd, fn_body)))
    }

    fn get_stmt_nested(&mut self, read_end: bool, bin_cmd: bool, _fn_body: bool) -> Option<Stmt> {
        let (pos, ok) = self.got_rsrv("!");
        let mut s = Stmt { position: pos, ..Default::default() };
        if ok {
            s.negated = true;
            if self.stop_token() {
                self.pos_err(s.pos(), format!("{} cannot form a statement alone", qt(Token::ExclMark)));
            }
            if self.got_rsrv("!").1 {
                self.pos_err(s.pos(), "cannot negate a command multiple times".to_string());
            }
        }
        let s = self.got_stmt_pipe(s, false);
        let mut s = match s {
            Some(s) if self.err.is_none() => s,
            _ => return None,
        };
        // instead of using recursion, iterate manually
        while self.tok == Token::AndAnd || self.tok == Token::OrOr {
            if bin_cmd {
                // left associativity: in a list of BinaryCmds, the right recursion should only read a single element
                return Some(s);
            }
            if !self.link() {
                return None;
            }
            let op_pos = self.pos;
            let op = BinCmdOperator::from_token(self.tok).unwrap_or(BinCmdOperator::AndStmt);
            self.next();
            self.got(Token::Newl);
            let y = match self.get_stmt(false, true, false) {
                Some(y) if self.err.is_none() => y,
                _ => {
                    self.follow_err(op_pos, q(op.as_str()), "a statement".to_string());
                    return None;
                }
            };
            let position = s.position;
            let b = BinaryCmd { op_pos, op, x: s, y };
            s = Stmt { position, cmd: Some(Command::BinaryCmd(Box::new(b))), ..Default::default() };
        }
        if read_end {
            match self.tok {
                Token::Semicolon => {
                    s.semicolon = self.pos;
                    self.next();
                }
                Token::And => {
                    s.semicolon = self.pos;
                    self.next();
                    s.background = true;
                }
                Token::OrAnd => {
                    s.semicolon = self.pos;
                    self.next();
                    s.coprocess = true;
                }
                _ => {}
            }
        }
        Some(s)
    }

    fn got_stmt_pipe(&mut self, s: Stmt, bin_cmd: bool) -> Option<Stmt> {
        self.chain(|p| p.got_stmt_pipe_nested(s, bin_cmd))
    }

    fn got_stmt_pipe_nested(&mut self, mut s: Stmt, bin_cmd: bool) -> Option<Stmt> {
        while self.peek_redir() {
            self.do_redirect(&mut s);
        }
        let redirs_start = s.redirs.len();
        match self.tok {
            Token::LitWord => {
                match self.val.as_str() {
                    "{" => self.block(&mut s),
                    "if" => self.if_clause(&mut s),
                    "while" | "until" => {
                        let until = self.val == "until";
                        self.while_clause(&mut s, until);
                    }
                    "for" => self.for_clause(&mut s),
                    "case" => self.case_clause(&mut s),
                    "}" => self.cur_err(format!("{} can only be used to close a block", qt(Token::RightBrace))),
                    "then" | "elif" => {
                        let text = format!("{} can only be used in an `if`", q(&self.val));
                        self.cur_err(text);
                    }
                    "fi" => {
                        let text = format!("{} can only be used to end an `if`", q(&self.val));
                        self.cur_err(text);
                    }
                    "do" => {
                        let text = format!("{} can only be used in a loop", q(&self.val));
                        self.cur_err(text);
                    }
                    "done" => {
                        let text = format!("{} can only be used to end a loop", q(&self.val));
                        self.cur_err(text);
                    }
                    "esac" => {
                        let text = format!("{} can only be used to end a `case`", q(&self.val));
                        self.cur_err(text);
                    }
                    "!" => {
                        if !s.negated {
                            self.cur_err(format!("{} can only be used in full statements", qt(Token::ExclMark)));
                        }
                    }
                    "[[" => self.test_clause(&mut s),
                    "]]" => self.cur_err(format!("{} can only be used to close a test", qt(Token::DblRightBrack))),
                    "let" => self.let_clause(&mut s),
                    "function" => self.bash_func_decl(&mut s),
                    "declare" | "local" | "export" | "readonly" | "typeset" | "nameref" => self.decl_clause(&mut s),
                    "time" => self.time_clause(&mut s),
                    "coproc" => self.coproc_clause(&mut s),
                    "select" => self.select_clause(&mut s),
                    _ => {}
                }
                if s.cmd.is_none() {
                    if self.has_valid_ident() {
                        self.call_expr(&mut s, None, true);
                    } else {
                        let name = self.lit(self.pos, self.val.clone());
                        self.next();
                        if self.tok == Token::LeftParen {
                            self.next();
                            self.follow(name.value_pos, "foo(", Token::RightParen);
                            let pos = name.value_pos;
                            self.func_decl(&mut s, pos, false, true, Some(name));
                        } else {
                            let w = Parser::word_one(WordPart::Lit(name));
                            self.call_expr(&mut s, Some(w), false);
                        }
                    }
                }
            }
            Token::BckQuote
            | Token::Lit
            | Token::DollBrace
            | Token::DollDblParen
            | Token::DollParen
            | Token::Dollar
            | Token::CmdIn
            | Token::AssgnParen
            | Token::CmdOut
            | Token::SglQuote
            | Token::DollSglQuote
            | Token::DblQuote
            | Token::DollDblQuote
            | Token::DollBrack
            | Token::GlobQuest
            | Token::GlobStar
            | Token::GlobPlus
            | Token::GlobAt
            | Token::GlobExcl
                if !(self.tok == Token::BckQuote && self.backquote_end()) =>
            {
                if self.has_valid_ident() {
                    self.call_expr(&mut s, None, true);
                } else {
                    let w = self.word_any_number();
                    if self.got(Token::LeftParen) {
                        self.pos_err(w.pos(), "invalid func name".to_string());
                    }
                    self.call_expr(&mut s, Some(w), false);
                }
            }
            Token::LeftParen => {
                if self.r == rune_of(')') {
                    self.rune();
                    let fpos = self.pos;
                    self.next();
                    if self.tok == Token::LitWord && self.val == "{" {
                        self.lang_err(fpos, "zsh", "anonymous functions".to_string());
                    }
                    self.func_decl(&mut s, fpos, false, true, None);
                } else {
                    self.subshell(&mut s);
                }
            }
            Token::DblLeftParen => self.arithm_exp_cmd(&mut s),
            _ => {}
        }
        if s.cmd.is_none() && s.redirs.is_empty() {
            return None; // no statement found
        }
        if redirs_start > 0 && s.cmd.as_ref().is_some_and(|c| !matches!(c, Command::CallExpr(_))) {
            self.lang_err(s.pos(), "zsh", "redirects before compound commands".to_string());
        }
        while self.peek_redir() {
            self.do_redirect(&mut s);
        }
        // instead of using recursion, iterate manually
        while self.tok == Token::Or || self.tok == Token::OrAnd {
            if bin_cmd {
                // left associativity: in a list of BinaryCmds, the right recursion should only read a single element
                return Some(s);
            }
            if !self.link() {
                break;
            }
            let op_pos = self.pos;
            let op = BinCmdOperator::from_token(self.tok).unwrap_or(BinCmdOperator::Pipe);
            self.next();
            self.got(Token::Newl);
            let y = Stmt { position: self.pos, ..Default::default() };
            let y = match self.got_stmt_pipe(y, true) {
                Some(y) if self.err.is_none() => y,
                _ => {
                    self.follow_err(op_pos, q(op.as_str()), "a statement".to_string());
                    break;
                }
            };
            let position = s.position;
            // in "! x | y", the bang applies to the entire pipeline
            let negated = s.negated;
            s.negated = false;
            let b = BinaryCmd { op_pos, op, x: s, y };
            s = Stmt { position, negated, cmd: Some(Command::BinaryCmd(Box::new(b))), ..Default::default() };
        }
        Some(s)
    }

    fn subshell(&mut self, s: &mut Stmt) {
        let mut sub = Subshell { lparen: self.pos, ..Default::default() };
        let old = self.pre_nested(Quote::SUB_CMD);
        self.next();
        sub.stmts = self.follow_stmts("(", sub.lparen, &[]);
        self.post_nested(old);
        sub.rparen = self.matched(sub.lparen, Token::LeftParen, Token::RightParen);
        s.cmd = Some(Command::Subshell(Box::new(sub)));
    }

    fn arithm_exp_cmd(&mut self, s: &mut Stmt) {
        let mut ar = super::nodes::ArithmCmd { left: self.pos, ..Default::default() };
        let old = self.pre_nested(Quote::ARITHM_EXPR_CMD);
        self.next();
        if self.got(Token::Hash) {
            self.lang_err(ar.left, "mksh", "unsigned expressions".to_string());
        }
        ar.x = self.follow_arithm(Token::DblLeftParen, ar.left).unwrap_or_default();
        ar.right = self.arithm_end(Token::DblLeftParen, ar.left, old);
        s.cmd = Some(Command::ArithmCmd(Box::new(ar)));
    }

    fn block(&mut self, s: &mut Stmt) {
        let mut b = Block { lbrace: self.pos, ..Default::default() };
        self.next();
        b.stmts = self.follow_stmts("{", b.lbrace, &["}"]);
        let (pos, ok) = self.got_rsrv("}");
        if ok {
            b.rbrace = pos;
        } else {
            self.matching_err(b.lbrace, Token::LeftBrace, Token::RightBrace);
        }
        s.cmd = Some(Command::Block(Box::new(b)));
    }

    fn if_clause(&mut self, s: &mut Stmt) {
        let mut root = IfClause { position: self.pos, ..Default::default() };
        self.next();
        root.cond = self.follow_stmts("if", root.position, &["then"]);
        root.then_pos = self.follow_rsrv(root.position, "if <cond>", "then");
        root.then = self.follow_stmts("then", root.then_pos, &["fi", "elif", "else"]);
        let mut elses = Vec::new();
        let saved = self.nesting;
        while self.tok == Token::LitWord && self.val == "elif" {
            if !self.deeper(NESTING_CHAIN) {
                break;
            }
            let mut elf = IfClause { position: self.pos, ..Default::default() };
            self.next();
            elf.cond = self.follow_stmts("elif", elf.position, &["then"]);
            elf.then_pos = self.follow_rsrv(elf.position, "elif <cond>", "then");
            elf.then = self.follow_stmts("then", elf.then_pos, &["fi", "elif", "else"]);
            elses.push(elf);
        }
        let (else_pos, ok) = self.got_rsrv("else");
        if ok {
            let mut els = IfClause { position: else_pos, ..Default::default() };
            els.then = self.follow_stmts("else", els.position, &["fi"]);
            elses.push(els);
        }
        root.fi_pos = self.stmt_end(root.position, "if", "fi");
        self.nesting = saved;
        // All the nested IfClauses share the same FiPos.
        let mut tail: Option<Box<IfClause>> = None;
        while let Some(mut els) = elses.pop() {
            els.fi_pos = root.fi_pos;
            els.else_ = tail;
            tail = Some(Box::new(els));
        }
        root.else_ = tail;
        s.cmd = Some(Command::IfClause(Box::new(root)));
    }

    fn while_clause(&mut self, s: &mut Stmt, until: bool) {
        let mut wc = WhileClause { while_pos: self.pos, until, ..Default::default() };
        let (rsrv, rsrv_cond) = if until { ("until", "until <cond>") } else { ("while", "while <cond>") };
        self.next();
        wc.cond = self.follow_stmts(rsrv, wc.while_pos, &["do"]);
        wc.do_pos = self.follow_rsrv(wc.while_pos, rsrv_cond, "do");
        wc.do_ = self.follow_stmts("do", wc.do_pos, &["done"]);
        wc.done_pos = self.stmt_end(wc.while_pos, rsrv, "done");
        s.cmd = Some(Command::WhileClause(Box::new(wc)));
    }

    fn for_clause(&mut self, s: &mut Stmt) {
        let for_pos = self.pos;
        self.next();
        let loop_ = self.loop_(for_pos);
        let (mut start, mut end) = ("do", "done");
        let mut braces = false;
        let (pos, ok) = self.got_rsrv("{");
        let do_pos = if ok {
            braces = true;
            (start, end) = ("{", "}");
            pos
        } else {
            self.follow_rsrv(for_pos, "for foo [in words]", start)
        };
        let do_ = self.follow_stmts(start, do_pos, &[end]);
        let done_pos = self.stmt_end(for_pos, "for", end);
        let fc = ForClause { for_pos, do_pos, done_pos, select: false, braces, loop_, do_ };
        s.cmd = Some(Command::ForClause(Box::new(fc)));
    }

    fn loop_(&mut self, fpos: Pos) -> Loop {
        if self.tok == Token::DblLeftParen {
            let mut cl = CStyleLoop { lparen: self.pos, ..Default::default() };
            let old = self.pre_nested(Quote::ARITHM_EXPR_CMD);
            self.next();
            cl.init = self.arithm_expr(false);
            if !self.got(Token::DblSemicolon) {
                self.follow(self.pos, "expr", Token::Semicolon);
                cl.cond = self.arithm_expr(false);
                self.follow(self.pos, "expr", Token::Semicolon);
            }
            cl.post = self.arithm_expr(false);
            cl.rparen = self.arithm_end(Token::DblLeftParen, cl.lparen, old);
            self.got(Token::Semicolon);
            self.got(Token::Newl);
            return Loop::CStyleLoop(cl);
        }
        Loop::WordIter(self.word_iter("for", fpos))
    }

    fn word_iter(&mut self, ftok: &str, fpos: Pos) -> WordIter {
        let mut wi = WordIter::default();
        match self.get_lit() {
            Some(name) => wi.name = name,
            None => self.follow_err(fpos, q(ftok), "a literal".to_string()),
        }
        if self.got(Token::Semicolon) {
            self.got(Token::Newl);
            return wi;
        }
        self.got(Token::Newl);
        let (pos, ok) = self.got_rsrv("in");
        if ok {
            wi.in_pos = pos;
            while !self.stop_token() {
                match self.get_word() {
                    None => self.cur_err("word list can only contain words".to_string()),
                    Some(w) => wi.items.push(w),
                }
            }
            self.got(Token::Semicolon);
            self.got(Token::Newl);
        } else if self.tok == Token::LitWord && self.val == "do" {
        } else {
            self.follow_err(fpos, q(&format!("{ftok} foo")), "`in`, `do`, `;`, or a newline".to_string());
        }
        wi
    }

    fn select_clause(&mut self, s: &mut Stmt) {
        let for_pos = self.pos;
        self.next();
        let loop_ = Loop::WordIter(self.word_iter("select", for_pos));
        let do_pos = self.follow_rsrv(for_pos, "select foo [in words]", "do");
        let do_ = self.follow_stmts("do", do_pos, &["done"]);
        let done_pos = self.stmt_end(for_pos, "select", "done");
        let fc = ForClause { for_pos, do_pos, done_pos, select: true, braces: false, loop_, do_ };
        s.cmd = Some(Command::ForClause(Box::new(fc)));
    }

    fn case_clause(&mut self, s: &mut Stmt) {
        let mut cc = CaseClause { case: self.pos, ..Default::default() };
        self.next();
        match self.get_word() {
            Some(w) => cc.word = w,
            None => self.follow_err(cc.case, q("case"), "a word".to_string()),
        }
        let mut end = "esac";
        self.got(Token::Newl);
        let (pos, ok) = self.got_rsrv("{");
        if ok {
            cc.in_ = pos;
            self.lang_err(cc.case, "mksh", "`case i {`".to_string());
            end = "}";
        } else {
            cc.in_ = self.follow_rsrv(cc.case, "case x", "in");
        }
        cc.items = self.case_items(end);
        cc.esac = self.stmt_end(cc.case, "case", end);
        s.cmd = Some(Command::CaseClause(Box::new(cc)));
    }

    fn case_items(&mut self, stop: &str) -> Vec<CaseItem> {
        let mut items = Vec::new();
        self.got(Token::Newl);
        while self.tok != Token::Eof && (self.tok != Token::LitWord || self.val != stop) {
            let mut patterns = Vec::new();
            self.got(Token::LeftParen);
            while self.tok != Token::Eof {
                match self.get_word() {
                    None => self.cur_err("case patterns must consist of words".to_string()),
                    Some(w) => patterns.push(w),
                }
                if self.tok == Token::RightParen {
                    break;
                }
                if !self.got(Token::Or) {
                    self.cur_err(format!("case patterns must be separated with {}", qt(Token::Or)));
                }
            }
            let old = self.pre_nested(Quote::SWITCH_CASE);
            self.next();
            let stmts = self.stmt_list(&[stop]);
            self.post_nested(old);
            let Some(op) = CaseOperator::from_token(self.tok) else {
                items.push(CaseItem { op: CaseOperator::Break, op_pos: Pos::default(), patterns, stmts });
                return items;
            };
            let op_pos = self.pos;
            self.next();
            self.got(Token::Newl);
            items.push(CaseItem { op, op_pos, patterns, stmts });
        }
        items
    }

    fn test_clause(&mut self, s: &mut Stmt) {
        let mut tc = TestClause { left: self.pos, ..Default::default() };
        let old = self.pre_nested(Quote::TEST_EXPR);
        self.next();
        match self.test_expr_binary(false) {
            Some(x) => tc.x = x,
            None => self.follow_err_exp(tc.left, qt(Token::DblLeftBrack)),
        }
        tc.right = self.pos;
        if !self.got_rsrv("]]").1 {
            self.matching_err(tc.left, Token::DblLeftBrack, Token::DblRightBrack);
        }
        self.post_nested(old);
        s.cmd = Some(Command::TestClause(Box::new(tc)));
    }

    fn test_expr_binary(&mut self, past_and_or: bool) -> Option<TestExpr> {
        if past_and_or {
            return self.test_expr_binary_nested(true);
        }
        self.nested(NESTING_LEVEL, |p| p.test_expr_binary_nested(false))
    }

    fn test_expr_binary_nested(&mut self, past_and_or: bool) -> Option<TestExpr> {
        self.got(Token::Newl);
        let left = if past_and_or { self.test_expr_unary() } else { self.test_expr_binary(true) };
        let left = left?;
        self.got(Token::Newl);
        match self.tok {
            Token::AndAnd | Token::OrOr => {}
            Token::LitWord => {
                if self.val == "]]" {
                    return Some(left);
                }
                self.tok = test_binary_op(&self.val);
                if self.tok == Token::Illegal {
                    let text = format!("not a valid test operator: {}", q(&self.val));
                    self.cur_err(text);
                }
            }
            Token::RdrIn | Token::RdrOut => {}
            Token::Eof | Token::RightParen => return Some(left),
            Token::Lit => self.cur_err("test operator words must consist of a single literal".to_string()),
            _ => self.cur_err(format!("not a valid test operator: {}", qt(self.tok))),
        }
        let op_pos = self.pos;
        let op = BinTestOperator::from_token(self.tok);
        let y = match op {
            Some(BinTestOperator::AndTest | BinTestOperator::OrTest) => {
                self.next();
                let y = self.test_expr_binary(false);
                if y.is_none() {
                    self.follow_err_exp(op_pos, q(op.map_or("", BinTestOperator::as_str)));
                }
                y.unwrap_or_default()
            }
            _ => {
                if op == Some(BinTestOperator::TsReMatch) {
                    self.rx_open_parens = 0;
                    self.rx_first_part = true;
                    // Using nested states within a regex will break in all sorts of ways.
                    self.quote = Quote::TEST_EXPR_REGEXP;
                }
                if !matches!(left, TestExpr::Word(_)) {
                    let text = format!(
                        "expected {}, {} or {} after complex expr",
                        q(BinTestOperator::AndTest.as_str()),
                        q(BinTestOperator::OrTest.as_str()),
                        qt(Token::DblRightBrack)
                    );
                    self.pos_err(op_pos, text);
                }
                self.next();
                TestExpr::Word(self.follow_word_tok(self.tok_of_test_op(op), op_pos).unwrap_or_default())
            }
        };
        let op = op.unwrap_or(BinTestOperator::TsMatchShort);
        Some(TestExpr::BinaryTest(Box::new(BinaryTest { op_pos, op, x: left, y })))
    }

    fn tok_of_test_op(&self, op: Option<BinTestOperator>) -> Token {
        op.map_or(Token::Eof, BinTestOperator::token)
    }

    fn test_expr_unary(&mut self) -> Option<TestExpr> {
        match self.tok {
            Token::Eof | Token::RightParen => return None,
            Token::LitWord => {
                let op = test_unary_op(&self.val);
                if op != Token::Illegal {
                    self.tok = op;
                }
            }
            _ => {}
        }
        match self.tok {
            Token::ExclMark => {
                let op_pos = self.pos;
                self.next();
                let x = self.test_expr_binary(false);
                if x.is_none() {
                    self.follow_err_exp(op_pos, q(UnTestOperator::TsNot.as_str()));
                }
                let x = x.unwrap_or_default();
                Some(TestExpr::UnaryTest(Box::new(UnaryTest { op_pos, op: UnTestOperator::TsNot, x })))
            }
            Token::LeftParen => {
                let lparen = self.pos;
                self.next();
                let x = self.test_expr_binary(false);
                if x.is_none() {
                    self.follow_err_exp(lparen, qt(Token::LeftParen));
                }
                let x = x.unwrap_or_default();
                let rparen = self.matched(lparen, Token::LeftParen, Token::RightParen);
                Some(TestExpr::ParenTest(Box::new(ParenTest { lparen, rparen, x })))
            }
            Token::LitWord if self.val == "]]" => None,
            tok => {
                if let Some(op) = UnTestOperator::from_token(tok) {
                    let op_pos = self.pos;
                    self.next();
                    let x = TestExpr::Word(self.follow_word_tok(op.token(), op_pos).unwrap_or_default());
                    return Some(TestExpr::UnaryTest(Box::new(UnaryTest { op_pos, op, x })));
                }
                self.get_word().map(TestExpr::Word)
            }
        }
    }

    fn decl_clause(&mut self, s: &mut Stmt) {
        let mut ds = DeclClause { variant: self.lit(self.pos, self.val.clone()), ..Default::default() };
        self.next();
        while !self.stop_token() && !self.peek_redir() {
            if self.has_valid_ident() {
                if let Some(a) = self.get_assign(false) {
                    ds.args.push(a);
                }
            } else if self.tok.is_lit()
                && self.eql_offs > 0
                && !self.val_before_eql(self.eql_offs as usize).contains(&b'{')
            {
                self.cur_err("invalid var name".to_string());
            } else if self.tok == Token::LitWord && valid_name(&self.val) {
                ds.args.push(Assign { naked: true, name: self.get_lit(), ..Default::default() });
            } else if let Some(w) = self.get_word() {
                ds.args.push(Assign { naked: true, value: Some(w), ..Default::default() });
            } else {
                let left = q(&ds.variant.value);
                self.follow_err(self.pos, left, "names or assignments".to_string());
            }
        }
        s.cmd = Some(Command::DeclClause(Box::new(ds)));
    }

    /// Reads the statement of `time` or `coproc`, a level deeper like the statements of [`Parser::get_stmt`]: it
    /// can be `time` or `coproc` again, so `time time ... true` would recurse without a limit otherwise.
    fn clause_stmt(&mut self) -> Option<Stmt> {
        self.nested(NESTING_LEVEL, |p| p.got_stmt_pipe(Stmt { position: p.pos, ..Default::default() }, false))
    }

    fn time_clause(&mut self, s: &mut Stmt) {
        let mut tc = TimeClause { time: self.pos, ..Default::default() };
        self.next();
        if self.got_rsrv("-p").1 {
            tc.posix_format = true;
        }
        tc.stmt = self.clause_stmt();
        s.cmd = Some(Command::TimeClause(Box::new(tc)));
    }

    fn coproc_clause(&mut self, s: &mut Stmt) {
        let mut cc = CoprocClause { coproc: self.pos, ..Default::default() };
        self.next();
        if is_bash_compound_command(self.tok, &self.val) {
            // has no name
            let stmt = self.clause_stmt();
            cc.stmt = stmt.unwrap_or_default();
            s.cmd = Some(Command::CoprocClause(Box::new(cc)));
            return;
        }
        cc.name = self.get_word();
        let stmt = self.clause_stmt();
        match stmt {
            None => {
                let Some(name) = cc.name.take() else {
                    self.pos_err(cc.coproc, "coproc clause requires a command".to_string());
                    return;
                };
                // name was in fact the stmt
                let position = name.pos();
                let call = CallExpr { assigns: Vec::new(), args: vec![name] };
                cc.stmt = Stmt { position, cmd: Some(Command::CallExpr(call)), ..Default::default() };
            }
            Some(mut stmt) => {
                if let Some(Command::CallExpr(call)) = &mut stmt.cmd
                    && let Some(name) = cc.name.take()
                {
                    // name was in fact the start of a call
                    call.args.insert(0, name);
                }
                cc.stmt = stmt;
            }
        }
        s.cmd = Some(Command::CoprocClause(Box::new(cc)));
    }

    fn let_clause(&mut self, s: &mut Stmt) {
        let mut lc = LetClause { let_: self.pos, ..Default::default() };
        let old = self.pre_nested(Quote::ARITHM_EXPR_LET);
        self.next();
        while !self.stop_token() && !self.peek_redir() {
            let Some(x) = self.arithm_expr(true) else {
                break;
            };
            lc.exprs.push(x);
        }
        if lc.exprs.is_empty() {
            self.follow_err_exp(lc.let_, q("let"));
        }
        self.post_nested(old);
        s.cmd = Some(Command::LetClause(Box::new(lc)));
    }

    fn bash_func_decl(&mut self, s: &mut Stmt) {
        let fpos = self.pos;
        self.next();
        let mut names = Vec::new();
        while self.tok == Token::LitWord && self.val != "{" {
            names.push(self.lit(self.pos, self.val.clone()));
            self.next();
        }
        let has_parens = self.got(Token::LeftParen);
        match names.len() {
            0 => {
                if has_parens || (self.tok == Token::LitWord && self.val == "{") {
                    self.lang_err(fpos, "zsh", "anonymous functions".to_string());
                } else {
                    self.follow_err(fpos, q("function"), "a name".to_string());
                }
            }
            1 => {}
            _ => self.lang_err(fpos, "zsh", "multi-name functions".to_string()),
        }
        if has_parens {
            self.follow(fpos, "function foo(", Token::RightParen);
        }
        let name = if names.len() == 1 { names.pop() } else { None };
        self.func_decl(s, fpos, true, has_parens, name);
    }

    fn unexpected_in_call_expr(&mut self) {
        self.cur_err(format!("a command can only contain words and redirects; encountered {}", qt(self.tok)));
    }

    fn call_expr(&mut self, s: &mut Stmt, w: Option<Word>, assign: bool) {
        let mut ce = CallExpr::default();
        if let Some(w) = w {
            ce.args.push(w);
        }
        if assign && let Some(a) = self.get_assign(true) {
            ce.assigns.push(a);
        }
        loop {
            match self.tok {
                Token::Eof
                | Token::Newl
                | Token::Semicolon
                | Token::And
                | Token::Or
                | Token::AndAnd
                | Token::OrOr
                | Token::OrAnd
                | Token::DblSemicolon
                | Token::SemiAnd
                | Token::DblSemiAnd
                | Token::SemiOr => break,
                Token::LitWord => {
                    if ce.args.is_empty() && self.has_valid_ident() {
                        if let Some(a) = self.get_assign(true) {
                            ce.assigns.push(a);
                        }
                        continue;
                    }
                    let w = Parser::word_one(WordPart::Lit(self.lit(self.pos, self.val.clone())));
                    self.next();
                    ce.args.push(w);
                }
                Token::Lit => {
                    if ce.args.is_empty() && self.has_valid_ident() {
                        if let Some(a) = self.get_assign(true) {
                            ce.assigns.push(a);
                        }
                        continue;
                    }
                    let w = self.word_any_number();
                    ce.args.push(w);
                }
                Token::BckQuote
                | Token::DollBrace
                | Token::DollDblParen
                | Token::DollParen
                | Token::Dollar
                | Token::CmdIn
                | Token::AssgnParen
                | Token::CmdOut
                | Token::SglQuote
                | Token::DollSglQuote
                | Token::DblQuote
                | Token::DollDblQuote
                | Token::DollBrack
                | Token::GlobQuest
                | Token::GlobStar
                | Token::GlobPlus
                | Token::GlobAt
                | Token::GlobExcl => {
                    if self.tok == Token::BckQuote && self.backquote_end() {
                        break;
                    }
                    let w = self.word_any_number();
                    ce.args.push(w);
                }
                Token::DblLeftParen => {
                    self.cur_err(format!("{} can only be used to open an arithmetic cmd", qt(self.tok)));
                }
                Token::LeftParen => self.unexpected_in_call_expr(),
                Token::RightParen => {
                    if self.quote == Quote::SUB_CMD {
                        break;
                    }
                    self.unexpected_in_call_expr();
                }
                _ => {
                    if self.peek_redir() {
                        self.do_redirect(s);
                        continue;
                    }
                    self.unexpected_in_call_expr();
                }
            }
        }
        if !ce.args.is_empty() {
            let arrays: Vec<Pos> =
                ce.assigns.iter().filter(|a| a.index.is_some() || a.array.is_some()).map(Assign::pos).collect();
            for pos in arrays {
                self.pos_err(pos, "inline variables cannot be arrays".to_string());
            }
        }
        s.cmd = Some(Command::CallExpr(ce));
    }

    fn func_decl(&mut self, s: &mut Stmt, pos: Pos, long: bool, with_parens: bool, name: Option<Lit>) {
        let mut fd = FuncDecl { position: pos, rsrv_word: long, parens: with_parens, name, ..Default::default() };
        self.got(Token::Newl);
        match self.get_stmt(false, false, true) {
            Some(body) => fd.body = body,
            None => self.follow_err(fd.position, q("foo()"), "a statement".to_string()),
        }
        s.cmd = Some(Command::FuncDecl(Box::new(fd)));
    }
}

fn is_bash_compound_command(tok: Token, val: &str) -> bool {
    match tok {
        Token::LeftParen | Token::DblLeftParen => true,
        Token::LitWord => matches!(
            val,
            "{" | "if"
                | "while"
                | "until"
                | "for"
                | "case"
                | "[["
                | "coproc"
                | "let"
                | "function"
                | "declare"
                | "local"
                | "export"
                | "readonly"
                | "typeset"
                | "nameref"
        ),
        _ => false,
    }
}

/// unquotedWordBytes: the stop word of a here-document, and whether it was quoted.
fn unquoted_word_bytes(w: &Word) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut did_unquote = false;
    for wp in &w.parts {
        did_unquote = unquoted_word_part(&mut buf, wp, false);
    }
    (buf, did_unquote)
}

fn unquoted_word_part(buf: &mut Vec<u8>, wp: &WordPart, quotes: bool) -> bool {
    let mut quoted = false;
    match wp {
        WordPart::Lit(l) => {
            let v = l.value.as_bytes();
            let mut i = 0;
            while i < v.len() {
                if v[i] == b'\\' && !quotes {
                    i += 1;
                    if i < v.len() {
                        buf.push(v[i]);
                    }
                    quoted = true;
                } else {
                    buf.push(v[i]);
                }
                i += 1;
            }
        }
        WordPart::SglQuoted(s) => {
            buf.extend_from_slice(s.value.as_bytes());
            quoted = true;
        }
        WordPart::DblQuoted(d) => {
            for wp2 in &d.parts {
                unquoted_word_part(buf, wp2, true);
            }
            quoted = true;
        }
        _ => {}
    }
    quoted
}

/// Attaches the bodies of the here-documents to their redirects, after the parse. A body can hold more of them, in
/// command substitutions, so the walk goes into the bodies too.
fn attach_stmt(s: &mut Stmt, bodies: &mut [Option<Word>]) {
    for r in &mut s.redirs {
        if matches!(r.op, RedirOperator::Hdoc | RedirOperator::DashHdoc) {
            r.hdoc = bodies.get_mut(r.hdoc_id).and_then(Option::take);
        }
        attach_word(&mut r.word, bodies);
        if let Some(h) = &mut r.hdoc {
            attach_word(h, bodies);
        }
    }
    let Some(cmd) = &mut s.cmd else { return };
    match cmd {
        Command::CallExpr(c) => {
            for a in &mut c.assigns {
                attach_assign(a, bodies);
            }
            for w in &mut c.args {
                attach_word(w, bodies);
            }
        }
        Command::IfClause(c) => {
            let mut cur = Some(&mut **c);
            while let Some(c) = cur {
                attach_stmts(&mut c.cond, bodies);
                attach_stmts(&mut c.then, bodies);
                cur = c.else_.as_deref_mut();
            }
        }
        Command::WhileClause(c) => {
            attach_stmts(&mut c.cond, bodies);
            attach_stmts(&mut c.do_, bodies);
        }
        Command::ForClause(c) => {
            match &mut c.loop_ {
                Loop::WordIter(wi) => {
                    for w in &mut wi.items {
                        attach_word(w, bodies);
                    }
                }
                Loop::CStyleLoop(cl) => {
                    for x in [&mut cl.init, &mut cl.cond, &mut cl.post].into_iter().flatten() {
                        attach_arithm(x, bodies);
                    }
                }
            }
            attach_stmts(&mut c.do_, bodies);
        }
        Command::CaseClause(c) => {
            attach_word(&mut c.word, bodies);
            for item in &mut c.items {
                for w in &mut item.patterns {
                    attach_word(w, bodies);
                }
                attach_stmts(&mut item.stmts, bodies);
            }
        }
        Command::Block(b) => attach_stmts(&mut b.stmts, bodies),
        Command::Subshell(b) => attach_stmts(&mut b.stmts, bodies),
        Command::BinaryCmd(b) => {
            attach_stmt(&mut b.x, bodies);
            attach_stmt(&mut b.y, bodies);
        }
        Command::FuncDecl(f) => attach_stmt(&mut f.body, bodies),
        Command::ArithmCmd(a) => attach_arithm(&mut a.x, bodies),
        Command::TestClause(t) => attach_test(&mut t.x, bodies),
        Command::DeclClause(d) => {
            for a in &mut d.args {
                attach_assign(a, bodies);
            }
        }
        Command::LetClause(l) => {
            for x in &mut l.exprs {
                attach_arithm(x, bodies);
            }
        }
        Command::TimeClause(t) => {
            if let Some(s) = &mut t.stmt {
                attach_stmt(s, bodies);
            }
        }
        Command::CoprocClause(c) => {
            if let Some(w) = &mut c.name {
                attach_word(w, bodies);
            }
            attach_stmt(&mut c.stmt, bodies);
        }
    }
}

fn attach_stmts(stmts: &mut [Stmt], bodies: &mut [Option<Word>]) {
    for s in stmts {
        attach_stmt(s, bodies);
    }
}

fn attach_assign(a: &mut Assign, bodies: &mut [Option<Word>]) {
    if let Some(x) = &mut a.index {
        attach_arithm(x, bodies);
    }
    if let Some(w) = &mut a.value {
        attach_word(w, bodies);
    }
    if let Some(arr) = &mut a.array {
        for e in &mut arr.elems {
            if let Some(x) = &mut e.index {
                attach_arithm(x, bodies);
            }
            if let Some(w) = &mut e.value {
                attach_word(w, bodies);
            }
        }
    }
}

fn attach_word(w: &mut Word, bodies: &mut [Option<Word>]) {
    for p in &mut w.parts {
        attach_word_part(p, bodies);
    }
}

fn attach_word_part(p: &mut WordPart, bodies: &mut [Option<Word>]) {
    match p {
        WordPart::Lit(_) | WordPart::SglQuoted(_) | WordPart::ExtGlob(_) => {}
        WordPart::DblQuoted(d) => {
            for p in &mut d.parts {
                attach_word_part(p, bodies);
            }
        }
        WordPart::ParamExp(pe) => {
            if let Some(x) = &mut pe.index {
                attach_arithm(x, bodies);
            }
            if let Some(s) = &mut pe.slice {
                for x in [&mut s.offset, &mut s.length].into_iter().flatten() {
                    attach_arithm(x, bodies);
                }
            }
            if let Some(r) = &mut pe.repl {
                for w in [&mut r.orig, &mut r.with].into_iter().flatten() {
                    attach_word(w, bodies);
                }
            }
            if let Some(e) = &mut pe.exp
                && let Some(w) = &mut e.word
            {
                attach_word(w, bodies);
            }
        }
        WordPart::CmdSubst(c) => attach_stmts(&mut c.stmts, bodies),
        WordPart::ArithmExp(a) => attach_arithm(&mut a.x, bodies),
        WordPart::ProcSubst(p) => attach_stmts(&mut p.stmts, bodies),
    }
}

fn attach_arithm(x: &mut ArithmExpr, bodies: &mut [Option<Word>]) {
    match x {
        ArithmExpr::BinaryArithm(b) => {
            attach_arithm(&mut b.x, bodies);
            attach_arithm(&mut b.y, bodies);
        }
        ArithmExpr::UnaryArithm(u) => attach_arithm(&mut u.x, bodies),
        ArithmExpr::ParenArithm(p) => attach_arithm(&mut p.x, bodies),
        ArithmExpr::Word(w) => attach_word(w, bodies),
    }
}

fn attach_test(x: &mut TestExpr, bodies: &mut [Option<Word>]) {
    match x {
        TestExpr::BinaryTest(b) => {
            attach_test(&mut b.x, bodies);
            attach_test(&mut b.y, bodies);
        }
        TestExpr::UnaryTest(u) => attach_test(&mut u.x, bodies),
        TestExpr::ParenTest(p) => attach_test(&mut p.x, bodies),
        TestExpr::Word(w) => attach_word(w, bodies),
    }
}
