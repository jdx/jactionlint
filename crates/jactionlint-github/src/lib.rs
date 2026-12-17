//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the online checks and their GitHub and container registry clients.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! The checks reach GitHub through the [`GitHubClient`] trait (github_client.go) and the [`OnlineSession`] of a run
//! (github_session.go). The fixture client (github_fixture.go) serves recorded answers for tests. All HTTP is in the
//! `http` module, behind the default feature of the same name, so that a build without it (the WebAssembly
//! playground) has no network code.

pub mod client;
pub mod error;
pub mod fixture;
#[cfg(feature = "http")]
pub mod http;
pub mod memo;
pub mod names;
pub mod session;
pub mod time;
pub mod version;

pub use client::{Capability, Ctx, GitHubClient};
pub use error::{GhError, GhResult, Sentinel};
pub use fixture::FixtureGitHubClient;
pub use session::OnlineSession;
