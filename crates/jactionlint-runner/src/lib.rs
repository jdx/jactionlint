//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the `run` command, which runs the jobs of a workflow on this machine.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! This crate holds the parts of `internal/runner` that do not need the linter: so far the local actions cache
//! ([`cache`]). The evaluator of expressions is in `jactionlint_expr::eval`. The runner itself waits for the linter
//! (see docs/rust-port.md).

pub mod cache;
