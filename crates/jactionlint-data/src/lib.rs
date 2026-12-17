//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): generated data about popular actions, webhook events, runner labels and permissions.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! The tables began as copies of the Go tables of v2. Some are generated from GitHub by `cargo xtask` (crates/xtask),
//! the others are edited by hand:
//!
//! - [`popular_actions`]: the inputs and outputs of popular actions and their runtimes (`cargo xtask popular-actions`,
//!   from scripts/generate-popular-actions/popular_actions.json)
//! - [`webhooks`]: the events of `on:` and their activity types (`cargo xtask webhook-events`)
//! - [`availability`]: where contexts and special functions are available (`cargo xtask availability`)
//! - [`runner_labels`]: the labels of runners, their providers and their retirements (edited by hand)
//! - [`timezones`]: the time zones of `time.LoadLocation`, with the names which time/tzdata of Go embeds (edited by
//!   hand)
//! - [`facts`]: the types of the document of `--export-facts` and its schema, facts_schema.json, the source of
//!   schema/jactionlint-facts.json
//!
//! The shapes of the webhook payloads are in jactionlint-expr (`cargo xtask event-payloads`), which types
//! `github.event` with them.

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
