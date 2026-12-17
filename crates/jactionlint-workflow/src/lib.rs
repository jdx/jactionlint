//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the syntax tree of workflow files and the
//! parser that builds it, a port of ast.go and parse.go.
//!
//! It has no stability promise: everything here may change in any release.

pub mod ast;
pub mod comments;
pub mod parse;

pub use parse::parse;
