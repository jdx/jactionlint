//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the configuration file, profiles, the rule registry, ignores and the baseline.
//!
//! It has no stability promise: everything here may change in any release.

pub mod baseline;
mod config;
pub mod construct;
pub mod glob;
pub mod gojson;
pub mod golookpath;
pub mod gopath;
pub mod goregex;
pub mod ignores;
pub mod inline_ignore;
pub mod migrate;
pub mod online;
pub mod registry;
pub mod required;
#[rustfmt::skip]
mod rule_table;
pub mod rules;
pub mod schema;
pub mod select;
pub mod shellcheck;
pub mod update;
pub mod uses;
pub mod zizmor;

pub use config::*;
pub use registry::{RuleGroup, RuleInfo, lookup_rule, rules};
