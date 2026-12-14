//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the configuration file, profiles, the rule registry, ignores and the baseline.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! So far it holds the rule metadata of the registry ([`registry`]). The rest of `config*.go`,
//! `rule_registry.go`, `rule_id.go`, `select.go`, `inline_ignore.go`, `baseline.go` and `zizmor_ignore.go` comes
//! with step 5 of docs/rust-port.md.

pub mod registry;
#[rustfmt::skip]
mod rule_table;

pub use registry::{RuleGroup, RuleInfo, lookup_rule, rules};
