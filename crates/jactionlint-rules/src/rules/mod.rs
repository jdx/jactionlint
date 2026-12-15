//! The rules, one module per rule implementation (one `rule_*.go` file of v2), named after the file.

pub mod bot_conditions;
pub mod cache_poisoning;
pub mod checkout_static_credentials;
pub mod dangerous_triggers;
pub mod duplicate_triggers;
pub mod env_var;
pub mod event_name_never_received;
pub mod github_app;
#[cfg(test)]
pub(crate) mod triggers_test;
#[allow(dead_code)] // until the rules of the family use all of it
pub(crate) mod triggers_util;
pub mod unsound_contains;
pub mod unsound_prefix_match;
pub mod untrusted;
pub mod untrusted_artifact;
pub mod untrusted_checkout;
pub mod workflow_run;
