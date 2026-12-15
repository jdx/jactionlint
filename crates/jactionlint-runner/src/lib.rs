//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the `run` command, which runs the jobs of a workflow on this machine.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! This crate holds the parts of `internal/runner` that do not need the linter: the local actions cache ([`cache`]),
//! the sandbox that runs the steps ([`sandbox`]) and the cancellation of work ([`ctx`]). The evaluator of expressions
//! is in `jactionlint_expr::eval`. The runner itself waits for the linter (see docs/rust-port.md).

pub mod archive;
pub mod cache;
pub mod ctx;
pub mod fetch;
pub mod netproxy;
pub mod node;
pub mod platform;
pub mod sandbox;
