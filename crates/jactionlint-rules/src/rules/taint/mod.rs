//! The code which the rules of the taint family share: the judgement of the `${{ }}` expressions and the variables
//! of a script (rule_run_exprs.go), the data flow of github-env through a script (the judging half of
//! rule_github_env.go, rule_github_env_flow.go and rule_github_env_sanitize.go) and the commands whose output is text
//! of an outsider (script_taint.go).
//!
//! github-env, command-injection, argument-injection and output-clobbering judge values with the same [`Flow`]; they
//! differ in the destination of the value and in what counts as untrusted (its options).

pub mod flow;
pub mod run_exprs;
pub mod sanitize;
pub mod script_taint;

#[cfg(test)]
pub(crate) mod tests;

use std::sync::LazyLock;

use jactionlint_config::goregex::GoRegexp;
use jactionlint_workflow::ast::go_space;
use regex::Regex;

pub use flow::{Flow, FlowOptions, StepCursor};
pub use run_exprs::{Data, DataKind};

/// A regular expression of v2, compiled with the syntax and the meaning of Go's `regexp` (`\b`, `\w`, `\s` and `\d`
/// are ASCII there), so that the patterns of the Go rules are copied as they are.
pub(crate) fn go_regex(src: &str) -> Regex {
    GoRegexp::compile(src).unwrap_or_else(|e| panic!("invalid regular expression {src:?}: {e}")).regex().clone()
}

/// A lazily compiled [`go_regex`].
pub(crate) type GoRe = LazyLock<Regex>;

/// `strings.TrimSpace`.
pub(crate) fn trim_space(s: &str) -> &str {
    s.trim_matches(go_space)
}

/// `strings.Fields`.
#[allow(dead_code)] // used by the rules that are not ported yet
pub(crate) fn fields(s: &str) -> impl Iterator<Item = &str> {
    s.split(go_space).filter(|f| !f.is_empty())
}

/// `strings.ToUpper`: each character is mapped on its own, and one whose upper case is several characters stays.
#[allow(dead_code)] // used by the rules that are not ported yet
pub(crate) fn go_to_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// `quote` (rule_github_env.go): the text in double quotes, without escaping.
pub(crate) use crate::support::helpers::quote;
