//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the rules.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! The interface of the rules ([`Pass`], [`Rule`], [`RuleBase`], [`RuleEnv`]) and the registry of their factories
//! ([`factories`]) are here; the rules themselves are in [`rules`], one module per rule implementation, ported from
//! `rule_*.go` family by family (docs/rust-port.md, "How to port a rule").

pub mod dependabot;
pub mod external;
pub mod pass;
pub mod rule;
pub mod rules;
pub mod support;

pub use pass::{DebugLog, Pass, VisitResult, Visitor};
pub use rule::{
    ActionScope, Rule, RuleBase, RuleEnv, RuleFactory, SYNTAX_CHECK_IDS, SYNTAX_CHECK_KIND, SkipLater, SourceRule,
    check_source_rules, factories, new_builtin_rules, ported_kinds, ported_rule_ids,
};
