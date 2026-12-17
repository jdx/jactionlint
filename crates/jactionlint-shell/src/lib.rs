//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the analysis of `run:` scripts: shell parsing, taint tracking and untrusted input.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! [`syntax`] is the shell parser, a port of mvdan.cc/sh. The rest of the crate is a stub: it will hold the port of
//! `shell_scan.go`, `script_*.go`, `run_script.go`, `untrusted_*.go`, `template_injection.go` and
//! `internal/runscript` (see docs/rust-port.md).

pub mod syntax;
