//! A port of the `syntax` package of [mvdan.cc/sh](https://github.com/mvdan/sh) v3.14.1, the shell parser of
//! jactionlint v2: its lexer, parser, nodes and walker, for the bash variant and the options jactionlint sets.
//! Positions, trees and error messages are those of mvdan.cc/sh, so that the findings of the shell rules are those
//! of v2. mvdan.cc/sh is Copyright (c) 2016, Daniel Martí, under the BSD-3-Clause license in LICENSE-mvdan-sh.
//!
//! Not ported, because jactionlint does not use them: the printer, `Simplify`, `Quote`, `SplitBraces`, the other
//! language variants, the parser options (comments, `StopAt`, error recovery) and the other entry points (`Stmts`,
//! `Interactive`, `Words`, `Document`, `Arithmetic`).
//!
//! ```
//! use jactionlint_shell::syntax::{parse, walk, Node};
//!
//! let file = parse("echo \"$HOME\" | tee out").unwrap();
//! let mut calls = Vec::new();
//! walk(Node::File(&file), &mut |n| {
//!     if let Some(Node::CallExpr(c)) = n {
//!         calls.push((c.args[0].lit(), c.pos().offset(), c.end().col()));
//!     }
//!     true
//! });
//! assert_eq!(calls, [("echo".to_string(), 0, 13), ("tee".to_string(), 15, 23)]);
//!
//! let err = parse("if true; then\n  echo").unwrap_err();
//! assert_eq!(err.to_string(), "1:1: `if` statement must end with `fi`");
//! ```

mod lexer;
mod nodes;
mod parser;
mod parser_arithm;
mod tokens;
mod walk;

pub use nodes::*;
pub use parser::{Error, LangError, MAX_NESTING, ParseError, parse};
pub use tokens::{
    BinAritOperator, BinCmdOperator, BinTestOperator, CaseOperator, GlobOperator, ParExpOperator, ParNamesOperator,
    ProcOperator, RedirOperator, Token, UnAritOperator, UnTestOperator,
};
pub use walk::{preorder, walk};
