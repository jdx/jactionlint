//! The built-in client of the GitHub API and of the container registries (github_http.go, github_auth.go,
//! github_cache.go, github_fallback*.go, github_*_http.go, registry_http.go, registry_default.go). It is the only
//! code of jactionlint which uses the network.

use std::sync::Arc;
use std::time::Duration;

use jactionlint_config::online::OnlineOptions;

use crate::client::{Ctx, GitHubClient};
use crate::session::{ImageDigestClient, Notify};

/// `defaultClientOptions`: what [`new_default_client`] needs to know.
#[derive(Clone, Default)]
pub struct DefaultClientOptions {
    /// The resolved options of the run (the flags over the configuration file).
    pub options: OnlineOptions,
    /// False when the API URL came from the config file of a repository: it gets no token.
    pub options_trusted: bool,
    /// The cache time-to-live. Zero revalidates every answer.
    pub ttl: Duration,
    /// Warnings about the run.
    pub notify: Option<Notify>,
    /// Notices which are no problem of the run (a setting without effect). `None` sends them to `notify`.
    pub note: Option<Notify>,
    /// The debug log.
    pub debug: Option<Notify>,
    /// The verbose log: which token source is used.
    pub verbose: Option<Notify>,
    /// Bounds "gh auth token".
    pub ctx: Ctx,
}

/// The client of the run and the client of the registries (`defaultImageClient`), `None` when the client answers
/// the digests itself.
pub type DefaultClients = (Arc<dyn GitHubClient>, Option<Arc<dyn ImageDigestClient>>);

/// `newDefaultGitHubClient` with `defaultImageClient`: the REST client of api.github.com (or of the host of the
/// options), with the token of the environment or of `gh`, the disk cache, and the fallback to github.com.
pub fn new_default_client(_o: DefaultClientOptions) -> Result<DefaultClients, String> {
    // TODO(step 12): the HTTP client
    Err("the HTTP client of the online checks is not ported yet".to_string())
}
