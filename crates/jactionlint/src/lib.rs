//! jactionlint, a linter for GitHub Actions workflow files and Dependabot configuration.
//!
//! This crate is the Rust port of the Go implementation, which it replaces in v3. See docs/rust-port.md for the plan
//! and what is ported so far: the linter, the command line, the parsers and the rules of `jactionlint-rules`. The
//! library target exists for the command and its tests; it has no stability promise.

/// The command line. It needs the feature `run`, which the WebAssembly playground leaves out.
#[cfg(feature = "run")]
pub mod cli;
pub mod diagnostic;
pub mod facts;
pub mod format;
pub mod linter;
pub mod output;
pub mod project;

use std::collections::BTreeSet;

pub use jactionlint_core::{Error, error};
pub use linter::{ColorOption, LintError, Linter, LinterOptions, LogLevel};
pub use output::Output;

/// The version of jactionlint, which the SARIF log and `getVersion()` of templates show (`getCommandVersion`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The rule IDs which the linter itself reports, apart from the parsers and the rules: the problems of the ignore
/// comments, of the "ignores" of the configuration and of the baseline.
pub const LINTER_RULE_IDS: &[&str] =
    &["invalid-ignore-comment", "unused-ignore", "expired-ignore", "unused-baseline-entry"];

/// The rule IDs which the port reports like the Go implementation: the parsers, the ported rules and the linter.
/// The golden tests compare the findings of these IDs and list the others as gaps.
pub fn ported_rule_ids() -> BTreeSet<&'static str> {
    let mut s = jactionlint_rules::ported_rule_ids();
    s.extend(LINTER_RULE_IDS.iter().copied());
    s
}

/// Checks the bytes of one workflow file with the default configuration and returns its findings, with `filepath` set
/// to `path`, sorted and without duplicates. Nothing is printed and no file is read: neither the user-global
/// configuration nor the repository of `path` (its configuration, baseline and call graph) applies.
///
/// # Panics
///
/// When a rule fails, which is a bug: with the default configuration nothing else can stop the run.
pub fn lint_bytes(path: &str, src: &[u8]) -> Vec<Error> {
    let opts = LinterOptions {
        working_dir: ".".to_string(),
        config: Some(jactionlint_config::Config::default()),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).expect("the default configuration is valid");
    l.lint_content(path, src).unwrap_or_else(|e| panic!("could not lint {path}: {e}"))
}

/// Checks one workflow file, like [`lint_bytes`].
pub fn lint(path: &str, src: &str) -> Vec<Error> {
    lint_bytes(path, src.as_bytes())
}
