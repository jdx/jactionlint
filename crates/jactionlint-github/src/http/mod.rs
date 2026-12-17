//! The built-in client of the GitHub API and of the container registries (github_http.go, github_auth.go,
//! github_cache.go, github_fallback*.go, github_*_http.go, registry_http.go, registry_default.go). It is the only
//! code of jactionlint which uses the network.

use std::sync::Arc;
use std::time::Duration;

use jactionlint_config::online::OnlineOptions;

use crate::client::{Ctx, GitHubClient};
use crate::session::{ImageDigestClient, Notify};

mod auth;
mod cache;
mod client;
mod fallback;
mod registry;
mod transport;
mod util;

#[cfg(test)]
mod tests;

pub use client::{DEFAULT_GITHUB_API_URL, HttpGitHubClient};
pub use fallback::FallbackGitHubClient;
pub use registry::RegistryClient;

use auth::{Getenv, ReadFile, RunGh, TokenDiscovery};
use client::{HttpGitHubOptions, gh_hostname, parse_base};
use registry::{RegistryEndpoints, TokenFn};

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
    /// The version of jactionlint, for the User-Agent of the requests. Empty is "unknown".
    pub version: String,
}

/// The client of the run and the client of the registries (`defaultImageClient`), `None` when the client answers
/// the digests itself.
pub type DefaultClients = (Arc<dyn GitHubClient>, Option<Arc<dyn ImageDigestClient>>);

/// `githubComTokenEnv`: the variable of the token for api.github.com when the API is an Enterprise Server.
pub const GITHUB_COM_TOKEN_ENV: &str = "GITHUB_COM_TOKEN";

/// What [`new_default_client`] takes from the machine: the environment, files, `gh`, and the hosts which the
/// tests replace (`gitHubComAPIURL`, `defaultRegistryEndpoints`).
#[derive(Clone)]
pub(crate) struct Env {
    pub getenv: Getenv,
    pub read_file: ReadFile,
    /// `runGHAuthToken`.
    pub run_gh: Option<RunGh>,
    /// `runGHAuthTokenOfTheKeyring`.
    pub run_gh_keyring: Option<RunGh>,
    /// `gitHubComAPIURL`: the API of the fallback.
    pub github_com_api_url: String,
    pub registry: RegistryEndpoints,
    /// `ownerLookupAPIHost`.
    pub owner_lookup_host: String,
}

impl Env {
    /// The environment of the process.
    pub fn system() -> Env {
        let getenv: Getenv = Arc::new(|k: &str| std::env::var(k).unwrap_or_default());
        let gh = |keyring_only: bool| -> RunGh {
            Arc::new(move |ctx: &Ctx, host: &str| {
                let path = std::env::var("PATH").unwrap_or_default();
                let env: Vec<(String, String)> = std::env::vars().collect();
                auth::run_gh_auth_token(ctx, host, &path, &env, keyring_only)
            })
        };
        Env {
            getenv,
            read_file: Arc::new(auth::read_token_file_limited),
            run_gh: Some(gh(false)),
            run_gh_keyring: Some(gh(true)),
            github_com_api_url: DEFAULT_GITHUB_API_URL.to_string(),
            registry: RegistryEndpoints::default(),
            owner_lookup_host: String::new(),
        }
    }
}

/// `onlineAPIDefaults`: the API URL of the environment: $GITHUB_API_URL, else the API of $GITHUB_SERVER_URL or of
/// $GH_HOST, else "".
pub fn online_api_defaults(getenv: &dyn Fn(&str) -> String) -> String {
    let v = getenv("GITHUB_API_URL");
    if !v.trim().is_empty() {
        return v.trim().to_string();
    }
    let v = getenv("GITHUB_SERVER_URL");
    if !v.trim().is_empty()
        && let Some(u) = util::Url::parse(v.trim())
        && !u.host.is_empty()
    {
        return api_url_for_host(&u.host, &u.scheme);
    }
    let v = getenv("GH_HOST");
    if !v.trim().is_empty() {
        return api_url_for_host(v.trim(), "https");
    }
    String::new()
}

/// `apiURLForHost`: the REST API URL of a GitHub host: "" for github.com, api.NAME.ghe.com for GitHub Enterprise
/// Cloud with data residency, HOST/api/v3 otherwise.
pub fn api_url_for_host(host: &str, scheme: &str) -> String {
    let host = host.trim().to_lowercase();
    let scheme = if scheme == "http" { "http" } else { "https" };
    if host.is_empty() || host == "github.com" || host == "www.github.com" {
        return String::new();
    }
    if host.ends_with(".ghe.com") && !host.starts_with("api.") {
        return format!("{scheme}://api.{host}");
    }
    format!("{scheme}://{host}/api/v3")
}

/// `newDefaultGitHubClient` with `defaultImageClient`: the REST client of api.github.com (or of the host of the
/// options), with the token of the environment or of `gh`, the disk cache, and the fallback to github.com.
pub fn new_default_client(o: DefaultClientOptions) -> Result<DefaultClients, String> {
    new_default_client_in(o, &Env::system())
}

fn notify(n: &Option<Notify>, msg: &str) {
    if let Some(n) = n {
        n(msg);
    }
}

/// [`new_default_client`] in the environment `env`.
pub(crate) fn new_default_client_in(o: DefaultClientOptions, env: &Env) -> Result<DefaultClients, String> {
    let (client, token) = new_default_github_client(&o, env)?;
    let images = RegistryClient::new(env.registry.clone(), token, o.options.mode.offline(), None)?;
    Ok((client, Some(Arc::new(images))))
}

/// `newDefaultGitHubClient`, with the token for ghcr.io (`registryTokenSource`).
fn new_default_github_client(
    o: &DefaultClientOptions,
    env: &Env,
) -> Result<(Arc<dyn GitHubClient>, Option<TokenFn>), String> {
    let mut api_url = o.options.api_url.clone();
    let mut trusted = o.options_trusted;
    if api_url.is_empty() {
        api_url = online_api_defaults(&*env.getenv);
        trusted = true; // The environment is the user's
    }
    let base = parse_base(if api_url.is_empty() { DEFAULT_GITHUB_API_URL } else { &api_url })?;
    let mut co = HttpGitHubOptions {
        base_url: base.to_url_string(),
        graphql_url: (env.getenv)("GITHUB_GRAPHQL_URL"),
        cache_dir: cache::default_github_cache_dir(&*env.getenv),
        ttl: o.ttl,
        offline: o.options.mode.offline(),
        retries: o.options.retries,
        max_wait: o.options.max_rate_limit_wait,
        concurrency: o.options.concurrency,
        notify: o.notify.clone(),
        debug: o.debug.clone(),
        version: o.version.clone(),
        owner_lookup_host: env.owner_lookup_host.clone(),
        ..HttpGitHubOptions::default()
    };
    if !trusted {
        // A repository chose the host: the GraphQL variable is the user's but only valid for its own host
        co.graphql_url.clear();
    }
    let use_gh = o.options.gh_cli.unwrap_or(true);
    let d = TokenDiscovery {
        host: gh_hostname(&base.host),
        dot_com: base.host == "api.github.com",
        trusted,
        token_env: o.options.token_env.clone(),
        token_file: o.options.token_file.clone(),
        use_gh,
        env_names: None,
        getenv: env.getenv.clone(),
        read_file: env.read_file.clone(),
        run_gh: env.run_gh.clone(),
    };
    let (tok, notices) = d.discover(&o.ctx);
    for n in &notices {
        notify(&o.notify, n);
    }
    co.token = tok.token.clone();
    co.token_source = tok.source.clone();
    if tok.token.is_empty() {
        notify(&o.verbose, &format!("online: no token for {}", base.host));
    } else {
        notify(&o.verbose, &format!("online: using the token from {} for {}", tok.source, base.host));
    }
    let primary = Arc::new(HttpGitHubClient::new(co.clone())?);
    let primary_token = registry_token(&primary);
    if !o.options.github_com_fallback.unwrap_or(false) {
        return Ok((primary, primary_token));
    }
    if base.host == "api.github.com" {
        let note = if o.note.is_some() { &o.note } else { &o.notify };
        notify(note, "online-options.github-com-fallback has no effect: the API is api.github.com already");
        return Ok((primary, primary_token));
    }
    let secondary = Arc::new(new_github_com_client(o, co, env)?);
    notify(
        &o.verbose,
        &format!("online: repositories which {} does not have are looked up on api.github.com", base.host),
    );
    // The token of the Server is never the token for ghcr.io, which is the registry of github.com
    let token = registry_token(&secondary);
    Ok((Arc::new(FallbackGitHubClient::new(primary, secondary)), token))
}

/// `registryToken`: the token of the client when its API is the one of github.com, whose registry ghcr.io is.
fn registry_token(c: &Arc<HttpGitHubClient>) -> Option<TokenFn> {
    if !c.is_github_com() {
        return None;
    }
    let c = c.clone();
    Some(Arc::new(move || c.current_token()))
}

/// `newGitHubComClient`: the client for api.github.com of the fallback of an Enterprise Server. It shares the options
/// of the client of the Server but the host, the token and the cache keys. The token of the Server is never used for
/// it: the token is $GITHUB_COM_TOKEN (or the variable or file of the options, or the keyring of gh).
fn new_github_com_client(
    o: &DefaultClientOptions,
    mut co: HttpGitHubOptions,
    env: &Env,
) -> Result<HttpGitHubClient, String> {
    let d = TokenDiscovery {
        host: "github.com".to_string(),
        dot_com: true,
        trusted: true,
        token_env: o.options.github_com_token_env.clone(),
        token_file: o.options.github_com_token_file.clone(),
        use_gh: o.options.gh_cli.unwrap_or(true),
        env_names: Some(vec![GITHUB_COM_TOKEN_ENV.to_string()]),
        getenv: env.getenv.clone(),
        read_file: env.read_file.clone(),
        run_gh: env.run_gh_keyring.clone(),
    };
    let (tok, notices) = d.discover(&o.ctx);
    for n in &notices {
        notify(&o.notify, &format!("api.github.com: {n}"));
    }
    co.base_url = env.github_com_api_url.clone();
    co.graphql_url.clear();
    co.token = tok.token.clone();
    co.token_source = tok.source.clone();
    co.no_token_hint = format!("{GITHUB_COM_TOKEN_ENV} or gh auth login --hostname github.com");
    if tok.token.is_empty() {
        notify(&o.verbose, "online: no token for api.github.com");
    } else {
        notify(&o.verbose, &format!("online: using the token from {} for api.github.com", tok.source));
    }
    HttpGitHubClient::new(co)
}
