//! The rules, one module per rule implementation (one `rule_*.go` file of v2), named after the file.

pub mod action;
pub mod artipacked;
pub mod bot_conditions;
pub mod cache_poisoning;
pub mod checkout_static_credentials;
pub mod concurrency_cancels_prs;
pub mod concurrency_cancels_release;
pub mod concurrency_deadlock;
pub mod concurrency_limits;
pub mod dangerous_triggers;
pub mod docker_cli;
pub mod duplicate_triggers;
pub mod env_var;
pub mod event_name_never_received;
pub mod fail_fast_action_inputs;
pub mod forbidden_uses;
pub mod gate_job_skipped_on_failure;
pub mod github_app;
pub mod image_ref;
pub(crate) mod release_commands;
#[cfg(test)]
pub(crate) mod triggers_test;
pub(crate) mod triggers_util;
pub mod unpinned_images;
pub mod unsound_contains;
pub mod unsound_prefix_match;
pub mod untrusted;
pub mod untrusted_artifact;
pub mod untrusted_checkout;
pub mod unused_job_output;
pub mod unused_needs;
pub mod unused_workflow_input;
pub mod unused_workflow_secret;
pub mod workflow_run;
