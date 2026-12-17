//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the syntax tree of workflow files and the
//! parser that builds it, a port of ast.go and parse.go, with the metadata of actions (action_file.go) and the call
//! graph of the workflows and actions of a repository (action_graph.go).
//!
//! It has no stability promise: everything here may change in any release.

pub mod action;
pub mod ast;
pub mod comments;
pub mod git;
mod gopath;
pub mod graph;
pub mod parse;
pub mod scalar_map;
pub mod uses;

pub use action::{is_action_path, parse_action};
pub use parse::parse;
