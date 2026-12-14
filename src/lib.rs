//! jactionlint, a linter for GitHub Actions workflow files and Dependabot configuration.
//!
//! This crate is the Rust port of the Go implementation, which it replaces in v3. See docs/rust-port.md for the plan
//! and what is ported so far.

pub mod error;
pub mod yaml;

pub use error::Error;

/// The kinds of findings that the port reports like the Go implementation. tests/golden.rs compares these with the
/// golden files. Add a kind when its rule is ported.
pub const PORTED_KINDS: &[&str] = &["syntax-check"];

/// Checks one workflow file and returns its findings, with `filepath` set to `path`.
pub fn lint(path: &str, src: &str) -> Vec<Error> {
    let mut errors = match yaml::load(src) {
        Ok(_) => Vec::new(),
        Err(e) => vec![Error::new(
            "syntax-check",
            "yaml-syntax",
            e.line,
            e.column,
            format!("could not parse as YAML: {}", e.message),
        )],
    };
    for e in &mut errors {
        e.filepath = path.to_string();
    }
    errors
}
