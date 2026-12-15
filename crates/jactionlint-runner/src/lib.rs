//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the `run` command, which runs the jobs of a workflow on this machine.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! This crate holds the parts of `internal/runner` that do not need the linter: the local actions cache ([`cache`]),
//! the sandbox that runs the steps ([`sandbox`]) and the cancellation of work ([`ctx`]). The evaluator of expressions
//! is in `jactionlint_expr::eval`. The runner itself waits for the linter (see docs/rust-port.md).

pub mod action;
pub mod archive;
pub mod bg;
pub mod cache;
pub mod cachecmd;
pub mod cli;
pub mod containers;
pub mod contexts;
pub mod ctx;
pub mod dryrun;
pub mod engine;
pub mod explain;
pub mod fetch;
pub(crate) mod flags;
pub mod hashfiles;
pub mod job;
pub(crate) mod list;
pub mod matrix;
pub mod netproxy;
pub mod node;
pub mod plan;
pub mod platform;
pub mod printer;
pub(crate) mod proc;
pub mod rundir;
pub mod sandbox;
pub mod shell;
pub mod shims;
pub mod step;
pub(crate) mod util;
pub mod value;
pub mod wfcmd;
pub mod workflowcall;
