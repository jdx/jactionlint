// Ported from syntax/nodes.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The nodes of the syntax tree.
//!
//! The types and fields are those of mvdan.cc/sh, in snake case, for what the bash variant can produce. Left out:
//! comments (jactionlint does not keep them), the nodes and fields of the other variants (zsh's `FlagsArithm` and
//! parameter flags, mksh's `${%a}` and unsigned arithmetic, the `@test` of bats) and `BraceExp`, which only
//! `SplitBraces` makes. A field which is a nilable pointer in Go and can be nil in a tree without error is an
//! [`Option`]; the others are values, which are empty only in the tree of a failed parse, which is never returned.
//! Rust keywords get a trailing underscore: `do_`, `else_`, `loop_`, `in_`, `let_`.

use std::fmt;

use super::tokens::{
    BinAritOperator, BinCmdOperator, BinTestOperator, CaseOperator, GlobOperator, ParExpOperator, ParNamesOperator,
    ProcOperator, RedirOperator, UnAritOperator, UnTestOperator,
};

/// A position in the source: a byte offset, a line and a column, all as mvdan.cc/sh counts them (the column counts
/// bytes, from 1).
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash, Debug)]
pub struct Pos {
    offs: u32,
    line_col: u32,
}

const OFFSET_MAX: u32 = u32::MAX - 11;
const LINE_BIT_SIZE: u32 = 18;
const LINE_MAX: u32 = (1 << LINE_BIT_SIZE) - 1;
const COL_BIT_SIZE: u32 = 32 - LINE_BIT_SIZE;
const COL_MAX: u32 = (1 << COL_BIT_SIZE) - 1;
const COL_BIT_MASK: u32 = COL_MAX;

impl Pos {
    /// NewPos: a position with the given offset, line and column. A line or a column which does not fit in its bits
    /// is replaced with 0, which prints as `?`.
    pub fn new(offset: usize, line: usize, column: usize) -> Pos {
        let offset = offset.min(OFFSET_MAX as usize) as u32;
        let line = if line > LINE_MAX as usize { 0 } else { line as u32 };
        let column = if column > COL_MAX as usize { 0 } else { column as u32 };
        Pos { offs: offset, line_col: (line << COL_BIT_SIZE) | column }
    }

    /// The byte offset in the source, from 0. Invalid positions report 0.
    pub fn offset(self) -> usize {
        if self.offs > OFFSET_MAX { 0 } else { self.offs as usize }
    }

    /// The line, from 1. Invalid positions, and lines past the 262,143rd, report 0.
    pub fn line(self) -> usize {
        (self.line_col >> COL_BIT_SIZE) as usize
    }

    /// The column in bytes, from 1. Invalid positions, and columns past the 16,383rd, report 0.
    pub fn col(self) -> usize {
        (self.line_col & COL_BIT_MASK) as usize
    }

    /// Whether the position holds position information.
    pub fn is_valid(self) -> bool {
        self.offs <= OFFSET_MAX && self.line_col != 0
    }

    /// Whether the position is after `p2`; always false for an invalid position.
    pub fn after(self, p2: Pos) -> bool {
        if !self.is_valid() {
            return false;
        }
        self.offs > p2.offs
    }
}

/// `line:col`, with `?` for a number which is unknown.
impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line() {
            0 => f.write_str("?")?,
            l => write!(f, "{l}")?,
        }
        f.write_str(":")?;
        match self.col() {
            0 => f.write_str("?"),
            c => write!(f, "{c}"),
        }
    }
}

/// posAddCol: the position `n` bytes further on the same line.
pub(crate) fn pos_add_col(mut p: Pos, n: i64) -> Pos {
    if !p.is_valid() {
        return p;
    }
    let offs = (p.offs as i64 + n).max(0).min(OFFSET_MAX as i64);
    let mut col = p.col() as i64;
    if col > 0 {
        col += n;
        if col < 1 || col > COL_MAX as i64 {
            col = 0;
        }
    }
    p.offs = offs as u32;
    p.line_col = (p.line_col & !COL_BIT_MASK) | col as u32;
    p
}

fn pos_max(p1: Pos, p2: Pos) -> Pos {
    if p2.after(p1) { p2 } else { p1 }
}

fn stmts_pos(stmts: &[Stmt]) -> Pos {
    stmts.first().map_or(Pos::default(), Stmt::pos)
}

fn stmts_end(stmts: &[Stmt]) -> Pos {
    stmts.last().map_or(Pos::default(), Stmt::end)
}

fn word_last_end(ws: &[Word]) -> Pos {
    ws.last().map_or(Pos::default(), Word::end)
}

/// A shell source file.
#[derive(Clone, Default, Debug)]
pub struct File {
    pub stmts: Vec<Stmt>,
}

impl File {
    pub fn pos(&self) -> Pos {
        stmts_pos(&self.stmts)
    }
    pub fn end(&self) -> Pos {
        stmts_end(&self.stmts)
    }
}

/// A statement ("complete command"): a command with what may come before or after it.
#[derive(Clone, Default, Debug)]
pub struct Stmt {
    pub cmd: Option<Command>,
    pub position: Pos,
    /// The position of `;`, `&` or `|&`, if any.
    pub semicolon: Pos,
    /// `! stmt`
    pub negated: bool,
    /// `stmt &`
    pub background: bool,
    /// `stmt |&`
    pub coprocess: bool,
    pub redirs: Vec<Redirect>,
}

impl Stmt {
    pub fn pos(&self) -> Pos {
        self.position
    }
    pub fn end(&self) -> Pos {
        if self.semicolon.is_valid() {
            let mut end = pos_add_col(self.semicolon, 1);
            if self.coprocess {
                end = pos_add_col(end, 1);
            }
            return end;
        }
        let mut end = self.position;
        if self.negated {
            end = pos_add_col(end, 1);
        }
        if let Some(cmd) = &self.cmd {
            end = cmd.end();
        }
        if let Some(r) = self.redirs.last() {
            end = pos_max(end, r.end());
        }
        end
    }
}

/// A simple or compound command, or a function declaration.
#[derive(Clone, Debug)]
pub enum Command {
    CallExpr(CallExpr),
    IfClause(Box<IfClause>),
    WhileClause(Box<WhileClause>),
    ForClause(Box<ForClause>),
    CaseClause(Box<CaseClause>),
    Block(Box<Block>),
    Subshell(Box<Subshell>),
    BinaryCmd(Box<BinaryCmd>),
    FuncDecl(Box<FuncDecl>),
    ArithmCmd(Box<ArithmCmd>),
    TestClause(Box<TestClause>),
    DeclClause(Box<DeclClause>),
    LetClause(Box<LetClause>),
    TimeClause(Box<TimeClause>),
    CoprocClause(Box<CoprocClause>),
}

impl Command {
    pub fn pos(&self) -> Pos {
        Node::from(self).pos()
    }
    pub fn end(&self) -> Pos {
        Node::from(self).end()
    }
}

/// An assignment to a variable. With `naked` and no name, it is an argument of a [`DeclClause`], in `value`.
#[derive(Clone, Default, Debug)]
pub struct Assign {
    /// `+=`
    pub append: bool,
    /// without `=`
    pub naked: bool,
    pub name: Option<Lit>,
    /// `[i]`, `["k"]`
    pub index: Option<ArithmExpr>,
    /// `=val`
    pub value: Option<Word>,
    /// `=(arr)`
    pub array: Option<ArrayExpr>,
}

impl Assign {
    pub fn pos(&self) -> Pos {
        match &self.name {
            None => self.value.as_ref().map_or(Pos::default(), Word::pos),
            Some(name) => name.pos(),
        }
    }
    pub fn end(&self) -> Pos {
        if let Some(v) = &self.value {
            return v.end();
        }
        if let Some(a) = &self.array {
            return a.end();
        }
        if let Some(i) = &self.index {
            if self.naked {
                return pos_add_col(i.end(), 1);
            }
            return pos_add_col(i.end(), 2);
        }
        let name_end = self.name.as_ref().map_or(Pos::default(), Lit::end);
        if self.naked {
            return name_end;
        }
        pos_add_col(name_end, 1)
    }
}

/// An input or output redirection.
#[derive(Clone, Debug)]
pub struct Redirect {
    pub op_pos: Pos,
    pub op: RedirOperator,
    /// `fd>`, or `{varname}>`
    pub n: Option<Lit>,
    /// `>word`
    pub word: Word,
    /// The body of a here-document.
    pub hdoc: Option<Word>,
    /// The index of the here-document in the parser, to attach its body after the parse.
    pub(crate) hdoc_id: usize,
}

impl Redirect {
    pub fn pos(&self) -> Pos {
        match &self.n {
            Some(n) => n.pos(),
            None => self.op_pos,
        }
    }
    pub fn end(&self) -> Pos {
        match &self.hdoc {
            Some(h) => h.end(),
            None => self.word.end(),
        }
    }
}

/// A simple command: a command execution or a function call. Without arguments, the assignments apply to the
/// shell; otherwise they only apply to the call.
#[derive(Clone, Default, Debug)]
pub struct CallExpr {
    pub assigns: Vec<Assign>,
    pub args: Vec<Word>,
}

impl CallExpr {
    pub fn pos(&self) -> Pos {
        if let Some(a) = self.assigns.first() {
            return a.pos();
        }
        self.args.first().map_or(Pos::default(), Word::pos)
    }
    pub fn end(&self) -> Pos {
        match self.args.last() {
            None => self.assigns.last().map_or(Pos::default(), Assign::end),
            Some(w) => w.end(),
        }
    }
}

/// Commands in a nested shell: `( stmts )`.
#[derive(Clone, Default, Debug)]
pub struct Subshell {
    pub lparen: Pos,
    pub rparen: Pos,
    pub stmts: Vec<Stmt>,
}

impl Subshell {
    pub fn pos(&self) -> Pos {
        self.lparen
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 1)
    }
}

/// Commands in curly braces: `{ stmts; }`.
#[derive(Clone, Default, Debug)]
pub struct Block {
    pub lbrace: Pos,
    pub rbrace: Pos,
    pub stmts: Vec<Stmt>,
}

impl Block {
    pub fn pos(&self) -> Pos {
        self.lbrace
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rbrace, 1)
    }
}

/// An `if` statement, or the `elif` or `else` of one.
#[derive(Clone, Default, Debug)]
pub struct IfClause {
    /// The position of `if`, `elif` or `else`.
    pub position: Pos,
    /// The position of `then`; not valid for an `else`.
    pub then_pos: Pos,
    /// The position of `fi`, shared with `else_`.
    pub fi_pos: Pos,
    pub cond: Vec<Stmt>,
    pub then: Vec<Stmt>,
    /// The `elif` or `else`, if any.
    pub else_: Option<Box<IfClause>>,
}

impl IfClause {
    pub fn pos(&self) -> Pos {
        self.position
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.fi_pos, 2)
    }
}

/// A `while` or `until` loop.
#[derive(Clone, Default, Debug)]
pub struct WhileClause {
    pub while_pos: Pos,
    pub do_pos: Pos,
    pub done_pos: Pos,
    pub until: bool,
    pub cond: Vec<Stmt>,
    pub do_: Vec<Stmt>,
}

impl WhileClause {
    pub fn pos(&self) -> Pos {
        self.while_pos
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.done_pos, 4)
    }
}

/// A `for` or `select` loop.
#[derive(Clone, Debug)]
pub struct ForClause {
    pub for_pos: Pos,
    pub do_pos: Pos,
    pub done_pos: Pos,
    pub select: bool,
    /// The form with `{ }` instead of `do`/`done`.
    pub braces: bool,
    pub loop_: Loop,
    pub do_: Vec<Stmt>,
}

impl ForClause {
    pub fn pos(&self) -> Pos {
        self.for_pos
    }
    pub fn end(&self) -> Pos {
        if self.braces { pos_add_col(self.done_pos, 1) } else { pos_add_col(self.done_pos, 4) }
    }
}

/// What a `for` loop iterates over.
#[derive(Clone, Debug)]
pub enum Loop {
    WordIter(WordIter),
    CStyleLoop(CStyleLoop),
}

impl Loop {
    pub fn pos(&self) -> Pos {
        Node::from(self).pos()
    }
    pub fn end(&self) -> Pos {
        Node::from(self).end()
    }
}

/// The variable and the words of a `for` loop. Without `in` (`in_pos` not valid), it iterates over the positional
/// parameters.
#[derive(Clone, Default, Debug)]
pub struct WordIter {
    pub name: Lit,
    pub in_pos: Pos,
    pub items: Vec<Word>,
}

impl WordIter {
    pub fn pos(&self) -> Pos {
        self.name.pos()
    }
    pub fn end(&self) -> Pos {
        if !self.items.is_empty() {
            return word_last_end(&self.items);
        }
        pos_max(self.name.end(), pos_add_col(self.in_pos, 2))
    }
}

/// `for ((init; cond; post))`. Each expression may be missing.
#[derive(Clone, Default, Debug)]
pub struct CStyleLoop {
    pub lparen: Pos,
    pub rparen: Pos,
    pub init: Option<ArithmExpr>,
    pub cond: Option<ArithmExpr>,
    pub post: Option<ArithmExpr>,
}

impl CStyleLoop {
    pub fn pos(&self) -> Pos {
        self.lparen
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 2)
    }
}

/// Two statements joined by `&&`, `||`, `|` or `|&`.
#[derive(Clone, Debug)]
pub struct BinaryCmd {
    pub op_pos: Pos,
    pub op: BinCmdOperator,
    pub x: Stmt,
    pub y: Stmt,
}

impl BinaryCmd {
    pub fn pos(&self) -> Pos {
        self.x.pos()
    }
    pub fn end(&self) -> Pos {
        self.y.end()
    }
}

/// A function declaration. The name is missing in `() cmd`.
#[derive(Clone, Default, Debug)]
pub struct FuncDecl {
    pub position: Pos,
    /// `function f`
    pub rsrv_word: bool,
    /// with `()`
    pub parens: bool,
    pub name: Option<Lit>,
    pub body: Stmt,
}

impl FuncDecl {
    pub fn pos(&self) -> Pos {
        self.position
    }
    pub fn end(&self) -> Pos {
        self.body.end()
    }
}

/// A shell word: parts next to each other.
#[derive(Clone, Default, Debug)]
pub struct Word {
    pub parts: Vec<WordPart>,
}

impl Word {
    pub fn pos(&self) -> Pos {
        self.parts.first().map_or(Pos::default(), WordPart::pos)
    }
    pub fn end(&self) -> Pos {
        self.parts.last().map_or(Pos::default(), WordPart::end)
    }

    /// The word as a string when it is only made of [`Lit`] parts, and an empty string otherwise.
    pub fn lit(&self) -> String {
        let mut s = String::new();
        for part in &self.parts {
            match part {
                WordPart::Lit(l) => s.push_str(&l.value),
                _ => return String::new(),
            }
        }
        s
    }
}

/// A part of a [`Word`].
#[derive(Clone, Debug)]
pub enum WordPart {
    Lit(Lit),
    SglQuoted(SglQuoted),
    DblQuoted(DblQuoted),
    ParamExp(Box<ParamExp>),
    CmdSubst(CmdSubst),
    ArithmExp(Box<ArithmExp>),
    ProcSubst(ProcSubst),
    ExtGlob(ExtGlob),
}

impl WordPart {
    pub fn pos(&self) -> Pos {
        Node::from(self).pos()
    }
    pub fn end(&self) -> Pos {
        Node::from(self).end()
    }
}

/// A literal string. Escaped newlines are removed from the value, but not from the positions.
#[derive(Clone, Default, Debug)]
pub struct Lit {
    pub value_pos: Pos,
    pub value_end: Pos,
    pub value: String,
}

impl Lit {
    pub fn pos(&self) -> Pos {
        self.value_pos
    }
    pub fn end(&self) -> Pos {
        self.value_end
    }
}

/// A string in single quotes, or in `$''`.
#[derive(Clone, Default, Debug)]
pub struct SglQuoted {
    pub left: Pos,
    pub right: Pos,
    /// `$''`
    pub dollar: bool,
    pub value: String,
}

impl SglQuoted {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.right, 1)
    }
}

/// Parts in double quotes, or in `$""`.
#[derive(Clone, Default, Debug)]
pub struct DblQuoted {
    pub left: Pos,
    pub right: Pos,
    /// `$""`
    pub dollar: bool,
    pub parts: Vec<WordPart>,
}

impl DblQuoted {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.right, 1)
    }
}

/// A command substitution: `$(stmts)`, `` `stmts` ``, `${ stmts;}` or `${|stmts;}`.
#[derive(Clone, Default, Debug)]
pub struct CmdSubst {
    pub left: Pos,
    pub right: Pos,
    pub stmts: Vec<Stmt>,
    /// `` `stmts` ``
    pub backquotes: bool,
    /// `${ stmts;}`
    pub temp_file: bool,
    /// `${|stmts;}`
    pub reply_var: bool,
}

impl CmdSubst {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.right, 1)
    }
}

/// A parameter expansion: `$a` (`short`) or `${...}`.
#[derive(Clone, Default, Debug)]
pub struct ParamExp {
    pub dollar: Pos,
    pub rbrace: Pos,
    /// `$a` instead of `${a}`
    pub short: bool,
    /// `${!a}`
    pub excl: bool,
    /// `${#a}`
    pub length: bool,
    pub param: Option<Lit>,
    /// `${a[i]}`, `${a["k"]}`
    pub index: Option<ArithmExpr>,
    /// `${a:x:y}`
    pub slice: Option<Box<Slice>>,
    /// `${a/x/y}`
    pub repl: Option<Box<Replace>>,
    /// `${!prefix*}` or `${!prefix@}`
    pub names: Option<ParNamesOperator>,
    /// `${a:-b}`, `${a#b}`, ...
    pub exp: Option<Box<Expansion>>,
}

impl ParamExp {
    pub fn pos(&self) -> Pos {
        if self.dollar.is_valid() {
            return self.dollar;
        }
        self.param.as_ref().map_or(Pos::default(), Lit::pos)
    }
    pub fn end(&self) -> Pos {
        if !self.short {
            return pos_add_col(self.rbrace, 1);
        }
        if let Some(i) = &self.index {
            return pos_add_col(i.end(), 1);
        }
        self.param.as_ref().map_or(Pos::default(), Lit::end)
    }

    /// nakedIndex: `arr[x]` in arithmetic, without `$`.
    pub(crate) fn naked_index(&self) -> bool {
        self.short && self.index.is_some() && !self.dollar.is_valid()
    }
}

/// `${a:offset:length}`. Not a node.
#[derive(Clone, Default, Debug)]
pub struct Slice {
    pub offset: Option<ArithmExpr>,
    pub length: Option<ArithmExpr>,
}

/// `${a/orig/with}` (`all` for `//`). Not a node.
#[derive(Clone, Default, Debug)]
pub struct Replace {
    pub all: bool,
    pub orig: Option<Word>,
    pub with: Option<Word>,
}

/// The other operators of a parameter expansion, such as `${a:-b}`. Not a node.
#[derive(Clone, Debug)]
pub struct Expansion {
    pub op: ParExpOperator,
    pub word: Option<Word>,
}

/// An arithmetic expansion: `$((x))`, or the old `$[x]` (`bracket`).
#[derive(Clone, Default, Debug)]
pub struct ArithmExp {
    pub left: Pos,
    pub right: Pos,
    /// `$[x]`
    pub bracket: bool,
    pub x: ArithmExpr,
}

impl ArithmExp {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        if self.bracket { pos_add_col(self.right, 1) } else { pos_add_col(self.right, 2) }
    }
}

/// An arithmetic command: `((x))`.
#[derive(Clone, Default, Debug)]
pub struct ArithmCmd {
    pub left: Pos,
    pub right: Pos,
    pub x: ArithmExpr,
}

impl ArithmCmd {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.right, 2)
    }
}

/// An arithmetic expression.
#[derive(Clone, Debug)]
pub enum ArithmExpr {
    BinaryArithm(Box<BinaryArithm>),
    UnaryArithm(Box<UnaryArithm>),
    ParenArithm(Box<ParenArithm>),
    Word(Word),
}

impl Default for ArithmExpr {
    fn default() -> Self {
        ArithmExpr::Word(Word::default())
    }
}

impl ArithmExpr {
    pub fn pos(&self) -> Pos {
        Node::from(self).pos()
    }
    pub fn end(&self) -> Pos {
        Node::from(self).end()
    }
}

/// A binary arithmetic expression. `a ? b : c` is a [`BinAritOperator::TernQuest`] whose `y` is a
/// [`BinAritOperator::TernColon`].
#[derive(Clone, Debug)]
pub struct BinaryArithm {
    pub op_pos: Pos,
    pub op: BinAritOperator,
    pub x: ArithmExpr,
    pub y: ArithmExpr,
}

impl BinaryArithm {
    pub fn pos(&self) -> Pos {
        self.x.pos()
    }
    pub fn end(&self) -> Pos {
        self.y.end()
    }
}

/// A unary arithmetic expression; the operator comes after the operand with `post`.
#[derive(Clone, Debug)]
pub struct UnaryArithm {
    pub op_pos: Pos,
    pub op: UnAritOperator,
    pub post: bool,
    pub x: ArithmExpr,
}

impl UnaryArithm {
    pub fn pos(&self) -> Pos {
        if self.post { self.x.pos() } else { self.op_pos }
    }
    pub fn end(&self) -> Pos {
        if self.post { pos_add_col(self.op_pos, 2) } else { self.x.end() }
    }
}

/// An arithmetic expression in parentheses.
#[derive(Clone, Default, Debug)]
pub struct ParenArithm {
    pub lparen: Pos,
    pub rparen: Pos,
    pub x: ArithmExpr,
}

impl ParenArithm {
    pub fn pos(&self) -> Pos {
        self.lparen
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 1)
    }
}

/// A `case` statement.
#[derive(Clone, Default, Debug)]
pub struct CaseClause {
    pub case: Pos,
    pub in_: Pos,
    pub esac: Pos,
    pub word: Word,
    pub items: Vec<CaseItem>,
}

impl CaseClause {
    pub fn pos(&self) -> Pos {
        self.case
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.esac, 4)
    }
}

/// A pattern list of a [`CaseClause`] and its statements.
#[derive(Clone, Debug)]
pub struct CaseItem {
    pub op: CaseOperator,
    /// Not valid when the item is ended by `esac`.
    pub op_pos: Pos,
    pub patterns: Vec<Word>,
    pub stmts: Vec<Stmt>,
}

impl CaseItem {
    pub fn pos(&self) -> Pos {
        self.patterns.first().map_or(Pos::default(), Word::pos)
    }
    pub fn end(&self) -> Pos {
        if self.op_pos.is_valid() {
            return pos_add_col(self.op_pos, self.op.as_str().len() as i64);
        }
        stmts_end(&self.stmts)
    }
}

/// An extended test: `[[ x ]]`.
#[derive(Clone, Default, Debug)]
pub struct TestClause {
    pub left: Pos,
    pub right: Pos,
    pub x: TestExpr,
}

impl TestClause {
    pub fn pos(&self) -> Pos {
        self.left
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.right, 2)
    }
}

/// A test expression.
#[derive(Clone, Debug)]
pub enum TestExpr {
    BinaryTest(Box<BinaryTest>),
    UnaryTest(Box<UnaryTest>),
    ParenTest(Box<ParenTest>),
    Word(Word),
}

impl Default for TestExpr {
    fn default() -> Self {
        TestExpr::Word(Word::default())
    }
}

impl TestExpr {
    pub fn pos(&self) -> Pos {
        Node::from(self).pos()
    }
    pub fn end(&self) -> Pos {
        Node::from(self).end()
    }
}

/// A binary test expression.
#[derive(Clone, Debug)]
pub struct BinaryTest {
    pub op_pos: Pos,
    pub op: BinTestOperator,
    pub x: TestExpr,
    pub y: TestExpr,
}

impl BinaryTest {
    pub fn pos(&self) -> Pos {
        self.x.pos()
    }
    pub fn end(&self) -> Pos {
        self.y.end()
    }
}

/// A unary test expression.
#[derive(Clone, Debug)]
pub struct UnaryTest {
    pub op_pos: Pos,
    pub op: UnTestOperator,
    pub x: TestExpr,
}

impl UnaryTest {
    pub fn pos(&self) -> Pos {
        self.op_pos
    }
    pub fn end(&self) -> Pos {
        self.x.end()
    }
}

/// A test expression in parentheses.
#[derive(Clone, Default, Debug)]
pub struct ParenTest {
    pub lparen: Pos,
    pub rparen: Pos,
    pub x: TestExpr,
}

impl ParenTest {
    pub fn pos(&self) -> Pos {
        self.lparen
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 1)
    }
}

/// `declare`, `local`, `export`, `readonly`, `typeset` or `nameref` with its arguments, which are assignments or
/// naked words (options and names).
#[derive(Clone, Default, Debug)]
pub struct DeclClause {
    pub variant: Lit,
    pub args: Vec<Assign>,
}

impl DeclClause {
    pub fn pos(&self) -> Pos {
        self.variant.pos()
    }
    pub fn end(&self) -> Pos {
        match self.args.last() {
            Some(a) => a.end(),
            None => self.variant.end(),
        }
    }
}

/// An array: `(a b c)`.
#[derive(Clone, Default, Debug)]
pub struct ArrayExpr {
    pub lparen: Pos,
    pub rparen: Pos,
    pub elems: Vec<ArrayElem>,
}

impl ArrayExpr {
    pub fn pos(&self) -> Pos {
        self.lparen
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 1)
    }
}

/// An element of an array: `value`, `[index]=value` or `[index]=`.
#[derive(Clone, Default, Debug)]
pub struct ArrayElem {
    pub index: Option<ArithmExpr>,
    pub value: Option<Word>,
}

impl ArrayElem {
    pub fn pos(&self) -> Pos {
        if let Some(i) = &self.index {
            return i.pos();
        }
        self.value.as_ref().map_or(Pos::default(), Word::pos)
    }
    pub fn end(&self) -> Pos {
        if let Some(v) = &self.value {
            return v.end();
        }
        pos_add_col(self.index.as_ref().map_or(Pos::default(), ArithmExpr::end), 2)
    }
}

/// An extended glob such as `@(a|b)`, whose pattern is kept as a literal.
#[derive(Clone, Debug)]
pub struct ExtGlob {
    pub op_pos: Pos,
    pub op: GlobOperator,
    pub pattern: Lit,
}

impl ExtGlob {
    pub fn pos(&self) -> Pos {
        self.op_pos
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.pattern.end(), 1)
    }
}

/// A process substitution: `<(stmts)` or `>(stmts)`.
#[derive(Clone, Debug)]
pub struct ProcSubst {
    pub op_pos: Pos,
    pub rparen: Pos,
    pub op: ProcOperator,
    pub stmts: Vec<Stmt>,
}

impl ProcSubst {
    pub fn pos(&self) -> Pos {
        self.op_pos
    }
    pub fn end(&self) -> Pos {
        pos_add_col(self.rparen, 1)
    }
}

/// `time [-p] stmt`.
#[derive(Clone, Default, Debug)]
pub struct TimeClause {
    pub time: Pos,
    /// `-p`
    pub posix_format: bool,
    pub stmt: Option<Stmt>,
}

impl TimeClause {
    pub fn pos(&self) -> Pos {
        self.time
    }
    pub fn end(&self) -> Pos {
        match &self.stmt {
            None => pos_add_col(self.time, 4),
            Some(s) => s.end(),
        }
    }
}

/// `coproc [name] stmt`.
#[derive(Clone, Default, Debug)]
pub struct CoprocClause {
    pub coproc: Pos,
    pub name: Option<Word>,
    pub stmt: Stmt,
}

impl CoprocClause {
    pub fn pos(&self) -> Pos {
        self.coproc
    }
    pub fn end(&self) -> Pos {
        self.stmt.end()
    }
}

/// `let expr...`.
#[derive(Clone, Default, Debug)]
pub struct LetClause {
    pub let_: Pos,
    pub exprs: Vec<ArithmExpr>,
}

impl LetClause {
    pub fn pos(&self) -> Pos {
        self.let_
    }
    pub fn end(&self) -> Pos {
        self.exprs.last().map_or(Pos::default(), ArithmExpr::end)
    }
}

/// A reference to any node of the tree, as the `Node` interface of mvdan.cc/sh, for [`walk`](super::walk).
#[derive(Clone, Copy, Debug)]
pub enum Node<'a> {
    File(&'a File),
    Stmt(&'a Stmt),
    Assign(&'a Assign),
    Redirect(&'a Redirect),
    CallExpr(&'a CallExpr),
    Subshell(&'a Subshell),
    Block(&'a Block),
    IfClause(&'a IfClause),
    WhileClause(&'a WhileClause),
    ForClause(&'a ForClause),
    WordIter(&'a WordIter),
    CStyleLoop(&'a CStyleLoop),
    BinaryCmd(&'a BinaryCmd),
    FuncDecl(&'a FuncDecl),
    Word(&'a Word),
    Lit(&'a Lit),
    SglQuoted(&'a SglQuoted),
    DblQuoted(&'a DblQuoted),
    CmdSubst(&'a CmdSubst),
    ParamExp(&'a ParamExp),
    ArithmExp(&'a ArithmExp),
    ArithmCmd(&'a ArithmCmd),
    BinaryArithm(&'a BinaryArithm),
    UnaryArithm(&'a UnaryArithm),
    ParenArithm(&'a ParenArithm),
    CaseClause(&'a CaseClause),
    CaseItem(&'a CaseItem),
    TestClause(&'a TestClause),
    BinaryTest(&'a BinaryTest),
    UnaryTest(&'a UnaryTest),
    ParenTest(&'a ParenTest),
    DeclClause(&'a DeclClause),
    ArrayExpr(&'a ArrayExpr),
    ArrayElem(&'a ArrayElem),
    ExtGlob(&'a ExtGlob),
    ProcSubst(&'a ProcSubst),
    TimeClause(&'a TimeClause),
    CoprocClause(&'a CoprocClause),
    LetClause(&'a LetClause),
}

macro_rules! node_dispatch {
    ($self:expr, $n:ident => $e:expr) => {
        match $self {
            Node::File($n) => $e,
            Node::Stmt($n) => $e,
            Node::Assign($n) => $e,
            Node::Redirect($n) => $e,
            Node::CallExpr($n) => $e,
            Node::Subshell($n) => $e,
            Node::Block($n) => $e,
            Node::IfClause($n) => $e,
            Node::WhileClause($n) => $e,
            Node::ForClause($n) => $e,
            Node::WordIter($n) => $e,
            Node::CStyleLoop($n) => $e,
            Node::BinaryCmd($n) => $e,
            Node::FuncDecl($n) => $e,
            Node::Word($n) => $e,
            Node::Lit($n) => $e,
            Node::SglQuoted($n) => $e,
            Node::DblQuoted($n) => $e,
            Node::CmdSubst($n) => $e,
            Node::ParamExp($n) => $e,
            Node::ArithmExp($n) => $e,
            Node::ArithmCmd($n) => $e,
            Node::BinaryArithm($n) => $e,
            Node::UnaryArithm($n) => $e,
            Node::ParenArithm($n) => $e,
            Node::CaseClause($n) => $e,
            Node::CaseItem($n) => $e,
            Node::TestClause($n) => $e,
            Node::BinaryTest($n) => $e,
            Node::UnaryTest($n) => $e,
            Node::ParenTest($n) => $e,
            Node::DeclClause($n) => $e,
            Node::ArrayExpr($n) => $e,
            Node::ArrayElem($n) => $e,
            Node::ExtGlob($n) => $e,
            Node::ProcSubst($n) => $e,
            Node::TimeClause($n) => $e,
            Node::CoprocClause($n) => $e,
            Node::LetClause($n) => $e,
        }
    };
}

impl<'a> Node<'a> {
    /// The position of the first character of the node.
    pub fn pos(self) -> Pos {
        node_dispatch!(self, n => n.pos())
    }

    /// The position of the character right after the node.
    pub fn end(self) -> Pos {
        node_dispatch!(self, n => n.end())
    }

    /// The name of the Go type of the node, such as `CallExpr`.
    pub fn kind(self) -> &'static str {
        match self {
            Node::File(_) => "File",
            Node::Stmt(_) => "Stmt",
            Node::Assign(_) => "Assign",
            Node::Redirect(_) => "Redirect",
            Node::CallExpr(_) => "CallExpr",
            Node::Subshell(_) => "Subshell",
            Node::Block(_) => "Block",
            Node::IfClause(_) => "IfClause",
            Node::WhileClause(_) => "WhileClause",
            Node::ForClause(_) => "ForClause",
            Node::WordIter(_) => "WordIter",
            Node::CStyleLoop(_) => "CStyleLoop",
            Node::BinaryCmd(_) => "BinaryCmd",
            Node::FuncDecl(_) => "FuncDecl",
            Node::Word(_) => "Word",
            Node::Lit(_) => "Lit",
            Node::SglQuoted(_) => "SglQuoted",
            Node::DblQuoted(_) => "DblQuoted",
            Node::CmdSubst(_) => "CmdSubst",
            Node::ParamExp(_) => "ParamExp",
            Node::ArithmExp(_) => "ArithmExp",
            Node::ArithmCmd(_) => "ArithmCmd",
            Node::BinaryArithm(_) => "BinaryArithm",
            Node::UnaryArithm(_) => "UnaryArithm",
            Node::ParenArithm(_) => "ParenArithm",
            Node::CaseClause(_) => "CaseClause",
            Node::CaseItem(_) => "CaseItem",
            Node::TestClause(_) => "TestClause",
            Node::BinaryTest(_) => "BinaryTest",
            Node::UnaryTest(_) => "UnaryTest",
            Node::ParenTest(_) => "ParenTest",
            Node::DeclClause(_) => "DeclClause",
            Node::ArrayExpr(_) => "ArrayExpr",
            Node::ArrayElem(_) => "ArrayElem",
            Node::ExtGlob(_) => "ExtGlob",
            Node::ProcSubst(_) => "ProcSubst",
            Node::TimeClause(_) => "TimeClause",
            Node::CoprocClause(_) => "CoprocClause",
            Node::LetClause(_) => "LetClause",
        }
    }
}

impl<'a> From<&'a Command> for Node<'a> {
    fn from(c: &'a Command) -> Self {
        match c {
            Command::CallExpr(n) => Node::CallExpr(n),
            Command::IfClause(n) => Node::IfClause(n),
            Command::WhileClause(n) => Node::WhileClause(n),
            Command::ForClause(n) => Node::ForClause(n),
            Command::CaseClause(n) => Node::CaseClause(n),
            Command::Block(n) => Node::Block(n),
            Command::Subshell(n) => Node::Subshell(n),
            Command::BinaryCmd(n) => Node::BinaryCmd(n),
            Command::FuncDecl(n) => Node::FuncDecl(n),
            Command::ArithmCmd(n) => Node::ArithmCmd(n),
            Command::TestClause(n) => Node::TestClause(n),
            Command::DeclClause(n) => Node::DeclClause(n),
            Command::LetClause(n) => Node::LetClause(n),
            Command::TimeClause(n) => Node::TimeClause(n),
            Command::CoprocClause(n) => Node::CoprocClause(n),
        }
    }
}

impl<'a> From<&'a WordPart> for Node<'a> {
    fn from(p: &'a WordPart) -> Self {
        match p {
            WordPart::Lit(n) => Node::Lit(n),
            WordPart::SglQuoted(n) => Node::SglQuoted(n),
            WordPart::DblQuoted(n) => Node::DblQuoted(n),
            WordPart::ParamExp(n) => Node::ParamExp(n),
            WordPart::CmdSubst(n) => Node::CmdSubst(n),
            WordPart::ArithmExp(n) => Node::ArithmExp(n),
            WordPart::ProcSubst(n) => Node::ProcSubst(n),
            WordPart::ExtGlob(n) => Node::ExtGlob(n),
        }
    }
}

impl<'a> From<&'a ArithmExpr> for Node<'a> {
    fn from(x: &'a ArithmExpr) -> Self {
        match x {
            ArithmExpr::BinaryArithm(n) => Node::BinaryArithm(n),
            ArithmExpr::UnaryArithm(n) => Node::UnaryArithm(n),
            ArithmExpr::ParenArithm(n) => Node::ParenArithm(n),
            ArithmExpr::Word(n) => Node::Word(n),
        }
    }
}

impl<'a> From<&'a TestExpr> for Node<'a> {
    fn from(x: &'a TestExpr) -> Self {
        match x {
            TestExpr::BinaryTest(n) => Node::BinaryTest(n),
            TestExpr::UnaryTest(n) => Node::UnaryTest(n),
            TestExpr::ParenTest(n) => Node::ParenTest(n),
            TestExpr::Word(n) => Node::Word(n),
        }
    }
}

impl<'a> From<&'a Loop> for Node<'a> {
    fn from(l: &'a Loop) -> Self {
        match l {
            Loop::WordIter(n) => Node::WordIter(n),
            Loop::CStyleLoop(n) => Node::CStyleLoop(n),
        }
    }
}

/// ValidName: whether the string is a valid name as per POSIX.
pub fn valid_name(val: &str) -> bool {
    if val.is_empty() {
        return false;
    }
    val.bytes().enumerate().all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

/// numberLiteral: whether the string is made of ASCII digits only, and not empty.
pub(crate) fn number_literal(val: &[u8]) -> bool {
    !val.is_empty() && val.iter().all(u8::is_ascii_digit)
}
