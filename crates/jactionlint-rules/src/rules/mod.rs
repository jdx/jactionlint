//! The rules, one module per rule implementation (one `rule_*.go` file of v2), named after the file.

pub mod dangerous_triggers;
pub mod env_var;
pub mod untrusted;
pub mod untrusted_artifact;
pub mod untrusted_checkout;
pub mod workflow_run;
