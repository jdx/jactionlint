//! jactionlint, a linter for GitHub Actions workflow files and Dependabot configuration.
//!
//! This is the Rust rewrite, which checks only the YAML and workflow syntax of workflow files so far.
//!
//! This crate is the Rust port of the Go implementation, which it replaces in v3. See docs/rust-port.md for the plan
//! and what is ported so far. The library target exists for the command and its tests; it has no stability promise.

pub mod diagnostic;
pub mod format;

pub use jactionlint_core::{Error, error};
use jactionlint_workflow::parse;

/// The version of jactionlint, which the SARIF log and `getVersion()` of templates show (`getCommandVersion`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The kinds of findings that the port reports like the Go implementation. tests/golden.rs compares these with the
/// golden files. Add a kind when its rule is ported.
pub const PORTED_KINDS: &[&str] = &["syntax-check"];

/// Checks the bytes of one workflow file, like [`lint`]. Bytes that are not text which YAML reads (see
/// [`jactionlint_yaml::decode_first_document`]) are one YAML syntax finding, as in the Go implementation, unless
/// they are past the first document, which is all that is checked.
pub fn lint_bytes(path: &str, src: &[u8]) -> Vec<Error> {
    match jactionlint_yaml::decode_first_document(src) {
        Ok(s) => lint(path, &s),
        Err(e) => {
            let mut err = Error::new(
                "syntax-check",
                "yaml-syntax",
                e.line,
                e.column,
                format!("could not parse as YAML: {}", e.message),
            );
            err.filepath = path.to_string();
            vec![err]
        }
    }
}

/// Checks one workflow file and returns its findings, with `filepath` set to `path`, sorted and without duplicates.
pub fn lint(path: &str, src: &str) -> Vec<Error> {
    // TODO: run the rules on the workflow
    let (_workflow, mut errors) = parse::parse(src);
    for e in &mut errors {
        e.filepath = path.to_string();
    }
    // An alias may duplicate errors: the parser reads the node of an anchor once for each alias to it
    errors.sort_by(error::compare);
    errors.dedup_by(|a, b| {
        a.filepath == b.filepath && a.line == b.line && a.column == b.column && a.message == b.message
    });
    errors
}
