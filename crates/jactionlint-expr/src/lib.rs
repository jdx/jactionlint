//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint), with no stability promise: the `${{ }}`
//! expression language of GitHub Actions: lexer, parser, types and the semantic checker, as the
//! expr_*.go files of the Go implementation. See
//! https://docs.github.com/en/actions/learn-github-actions/expressions
//!
//! To check the expression of a `${{ }}` placeholder, lex and parse the text after `${{` (the lexer stops at the
//! closing `}}`), then check the syntax tree:
//!
//! ```
//! use jactionlint_expr::{ExprLexer, ExprParser, ExprSemanticsChecker};
//!
//! let mut lexer = ExprLexer::new("github.event.issue.title }} and more");
//! let node = ExprParser::new().parse(&mut lexer).unwrap();
//! assert_eq!(lexer.offset(), "github.event.issue.title }}".len());
//!
//! let mut checker = ExprSemanticsChecker::new(true, None, None);
//! checker.set_context_availability(&["github"]);
//! let (ty, errs) = checker.check(&node);
//! assert_eq!(ty.to_string(), "any");
//! assert_eq!(errs[0].id, "template-injection");
//! ```
//!
//! Not ported here, because they need the syntax tree of workflows: expr_literal.go, expr_scan.go and
//! expr_cache.go (the placeholders of a `String` and their positions in the file), and `payloadOfWorkflow` of
//! event_payload.go (see [`payload_of_webhook_events`]).

mod ast;
pub mod eval;
mod json;
mod lexer;
mod parser;
mod payload;
mod payload_data;
mod sema;
mod types;
mod untrusted;

#[cfg(test)]
mod lexer_tests;
#[cfg(test)]
mod parser_tests;
#[cfg(test)]
mod payload_data_tests;
#[cfg(test)]
mod sema_tests;
#[cfg(test)]
mod types_tests;
#[cfg(test)]
mod untrusted_tests;

use std::fmt;

pub use ast::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
pub use lexer::{ExprLexer, Token, TokenKind, lex_expression};
pub use parser::{ExprParser, MAX_NESTING, parse_expression};
pub use payload::{EventPayload, did_you_mean, payload_of_webhook_events};
pub use sema::{
    ExprSemanticsChecker, FuncSignature, FuncTable, builtin_func_signatures, builtin_global_variable_types,
    special_function_names,
};
pub use types::{ArrayType, ExprType, ObjectType, equal_types};
pub use untrusted::{
    UntrustedInputChecker, UntrustedInputMap, UntrustedInputSearchRoots, builtin_untrusted_inputs,
    normalize_context_name,
};

/// An error of lexing, parsing or checking an expression (`ExprError` in expr.go). The position is relative to the
/// start of the text which was lexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprError {
    pub message: String,
    /// Byte offset of the position which caused the error.
    pub offset: usize,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in characters.
    pub column: usize,
    /// The stable ID of the diagnostic, such as `expression-syntax` or `undefined-property`.
    pub id: &'static str,
}

impl ExprError {
    /// An error at the start of the token.
    pub fn at_token(id: &'static str, t: &Token, message: impl Into<String>) -> ExprError {
        ExprError { message: message.into(), offset: t.offset, line: t.line, column: t.column, id }
    }
}

impl fmt::Display for ExprError {
    /// The form of `ExprError.Error()`: `line:column:offset: message`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: {}", self.line, self.column, self.offset, self.message)
    }
}

impl std::error::Error for ExprError {}
