//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): generated data about popular actions, webhook events, runner labels and permissions.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! The tables are copies of the Go tables of v2, which TestRustData in rust_data_test.go writes (the `*_data.rs`
//! files and facts_schema.json) and checks, so that they stay in step while both exist:
//!
//! - [`popular_actions`]: popular_actions.go, the inputs and outputs of popular actions and their runtimes
//! - [`webhooks`]: all_webhooks.go, the events of `on:` and their activity types
//! - [`availability`]: availability.go, where contexts and special functions are available
//! - [`runner_labels`]: the labels of runners of rule_runner_label.go, runner_label_providers.go and
//!   runner_label_retirement.go
//! - [`timezones`]: the time zones of `time.LoadLocation`, with the names which time/tzdata embeds
//! - [`facts`]: the types of the document of `--export-facts` (facts.go) and its schema (facts_schema.go)
//!
//! The shapes of the webhook payloads (event_payloads.go) are in jactionlint-expr, which types `github.event` with
//! them.

pub mod availability;
pub mod facts;
pub mod popular_actions;
pub mod runner_labels;
pub mod timezones;
pub mod webhooks;

#[rustfmt::skip]
mod availability_data;
#[rustfmt::skip]
mod popular_actions_data;
#[rustfmt::skip]
mod runner_labels_data;
#[rustfmt::skip]
mod timezones_data;
#[rustfmt::skip]
mod webhooks_data;
