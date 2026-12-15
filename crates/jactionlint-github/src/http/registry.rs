//! `registryClient` (registry_http.go): asks Docker Hub and ghcr.io for the digest of an image (the registry v2
//! API). It sends no request to another host. It asks anonymously, which works for every public image, and only when
//! that is refused does it send the GitHub token to ghcr.io. Docker Hub gets no credentials.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use jactionlint_core::gofmt::go_quote;
use serde::Deserialize;

use super::client::Clock;
use super::transport::{HttpRequest, ReqwestTransport, Transport, TransportError, send};
use super::util::{Url, base64_encode, encode_query, path_escape};
use crate::client::Ctx;
use crate::error::{Cause, GhError, GhResult, Sentinel};
use crate::session::{ImageDigestClient, REGISTRY_DOCKER_HUB, REGISTRY_GHCR, valid_image_tag};

/// `registryRequestTimeout`.
const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// `maxRegistryTokenBody`.
const MAX_REGISTRY_TOKEN_BODY: usize = 64 << 10;
/// `maxRegistryErrorBody`.
const MAX_REGISTRY_ERROR_BODY: usize = 4 << 10;

/// `manifestAccept`: the formats of manifests, so that the registry answers with the digest of what `docker pull`
/// resolves.
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

/// `registryTokenMargin`: how long before its end a token is not used any more.
const REGISTRY_TOKEN_MARGIN: i64 = 10;

/// `imageRepoRe`.
static IMAGE_REPO_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*$").unwrap()
});

/// The token for ghcr.io, or "".
pub(crate) type TokenFn = Arc<dyn Fn() -> String + Send + Sync>;

/// `registryEndpoints`: the URLs of the two registries.
#[derive(Clone, Debug)]
pub(crate) struct RegistryEndpoints {
    pub hub_auth: String,
    pub hub_registry: String,
    pub ghcr: String,
}

impl Default for RegistryEndpoints {
    /// `defaultRegistryEndpoints`.
    fn default() -> Self {
        RegistryEndpoints {
            hub_auth: "https://auth.docker.io/token".to_string(),
            hub_registry: "https://registry-1.docker.io".to_string(),
            ghcr: "https://ghcr.io".to_string(),
        }
    }
}

/// `isSHA256Digest`.
fn is_sha256_digest(d: &str) -> bool {
    d.to_ascii_lowercase()
        .strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// `registryStatusError`.
fn registry_status_error(token: bool, registry: &str, status: u16) -> GhError {
    let text = if token {
        format!("the token service of {registry} answered with status {status}")
    } else {
        format!("the registry {registry} answered with status {status}")
    };
    GhError::of(text, Cause::RegistryStatus { token, registry: registry.to_string(), status, message: String::new() })
}

/// `fmt.Errorf("%w: %w", errRegistryRateLimited, &registryStatusError{...})`.
fn registry_rate_limited(token: bool, registry: &str, status: u16) -> GhError {
    let se = registry_status_error(token, registry, status);
    GhError::sentinel(Sentinel::RegistryRateLimited)
        .with_text(format!("{}: {}", Sentinel::RegistryRateLimited.text(), se.text()))
        .with_cause(se.causes()[0].clone())
}

/// `redactURLError`: the error of a request without the URL, which has the name of the repository.
fn redact_url_error(req: &HttpRequest, e: &TransportError) -> GhError {
    let text = format!("{}: {}", req.op(), e.cause);
    if e.canceled { GhError::with(req.op(), Sentinel::Canceled) } else { GhError::of(text, Cause::Net(e.net)) }
}

/// `registryClient`.
pub struct RegistryClient {
    transport: Arc<dyn Transport>,
    ep: RegistryEndpoints,
    github_token: Option<TokenFn>,
    pub(crate) offline: bool,
    /// By registry, repository and whether credentials were sent.
    pub(crate) tokens: Mutex<HashMap<String, (String, SystemTime)>>,
    pub(crate) now: Clock,
}

impl RegistryClient {
    /// `newRegistryClient`. `transport` replaces the network.
    pub(crate) fn new(
        ep: RegistryEndpoints,
        github_token: Option<TokenFn>,
        offline: bool,
        transport: Option<Arc<dyn Transport>>,
    ) -> Result<RegistryClient, String> {
        let transport: Arc<dyn Transport> = match transport {
            Some(t) => t,
            None => {
                let loopback = [&ep.hub_auth, &ep.hub_registry, &ep.ghcr].iter().filter(|u| !u.is_empty()).all(|u| {
                    Url::parse(u)
                        .is_some_and(|u| super::auth::token_is_safe_to_send(&Url { scheme: "http".into(), ..u }))
                });
                Arc::new(ReqwestTransport::new(REGISTRY_REQUEST_TIMEOUT, loopback)?)
            }
        };
        Ok(RegistryClient {
            transport,
            ep,
            github_token,
            offline,
            tokens: Mutex::new(HashMap::new()),
            now: Arc::new(SystemTime::now),
        })
    }

    /// `manifestDigest`.
    fn manifest_digest(
        &self,
        ctx: &Ctx,
        registry: &str,
        base: &str,
        repository: &str,
        tag: &str,
        with_creds: bool,
    ) -> GhResult<String> {
        let token = self.token(ctx, registry, repository, with_creds)?;
        let target = format!("{}/v2/{repository}/manifests/{}", base.trim_end_matches('/'), path_escape(tag));
        let mut req = HttpRequest::new("HEAD", target, MAX_REGISTRY_ERROR_BODY);
        req.set("Accept", MANIFEST_ACCEPT);
        req.set("User-Agent", "jactionlint");
        if !token.is_empty() {
            req.set("Authorization", format!("Bearer {token}"));
        }
        let res = send(&self.transport, ctx, req.clone()).map_err(|e| redact_url_error(&req, &e))?;
        match res.status {
            200 => {
                let d = res.header("Docker-Content-Digest");
                if !is_sha256_digest(d) {
                    return Err(GhError::msg(format!(
                        "the registry {registry} did not answer with a sha256 digest for {repository}:{tag}"
                    )));
                }
                Ok(d.to_lowercase())
            }
            404 => Err(GhError::with(format!("{registry}/{repository}:{tag}"), Sentinel::ImageNotFound)),
            // The registry answered, and the token it gave cannot read the image: it is private, or it does not exist
            401 | 403 => Err(GhError::with(
                format!("{registry}/{repository}:{tag} is private or does not exist"),
                Sentinel::ImageNotFound,
            )),
            429 => Err(registry_rate_limited(false, registry, res.status)),
            st => Err(registry_status_error(false, registry, st)),
        }
    }

    /// `token`: a token to pull the repository. With credentials, ghcr.io is asked with the GitHub token as the
    /// password.
    fn token(&self, ctx: &Ctx, registry: &str, repository: &str, with_creds: bool) -> GhResult<String> {
        let key = format!("{registry}|{repository}|{with_creds}");
        if let Some((v, expires)) = self.tokens.lock().unwrap().get(&key)
            && (self.now)() < *expires
        {
            return Ok(v.clone());
        }
        let (endpoint, service) = match registry {
            REGISTRY_DOCKER_HUB => (self.ep.hub_auth.clone(), "registry.docker.io"),
            _ => (format!("{}/token", self.ep.ghcr.trim_end_matches('/')), "ghcr.io"),
        };
        let scope = format!("repository:{repository}:pull");
        let q = encode_query(&[("service", service), ("scope", &scope)]);
        let mut req = HttpRequest::new("GET", format!("{endpoint}?{q}"), MAX_REGISTRY_TOKEN_BODY - 1);
        req.set("User-Agent", "jactionlint");
        if with_creds {
            let tok = self.github_token.as_ref().map(|f| f()).unwrap_or_default();
            req.set("Authorization", format!("Basic {}", base64_encode(format!("jactionlint:{tok}").as_bytes())));
        }
        let res = send(&self.transport, ctx, req.clone()).map_err(|e| redact_url_error(&req, &e))?;
        if res.status == 429 {
            return Err(registry_rate_limited(true, registry, res.status));
        }
        if res.status != 200 {
            return Err(registry_status_error(true, registry, res.status));
        }
        #[derive(Deserialize, Default)]
        struct Tok {
            #[serde(default)]
            token: Option<String>,
            #[serde(default)]
            access_token: Option<String>,
            #[serde(default)]
            expires_in: i64,
        }
        let tok: Tok = serde_json::from_slice::<Option<Tok>>(&res.body)
            .map_err(|_| {
                GhError::msg(format!("the token service of {registry} answered with something else than a token"))
            })?
            .unwrap_or_default();
        let mut t = tok.token.unwrap_or_default();
        if t.is_empty() {
            t = tok.access_token.unwrap_or_default();
        }
        if t.is_empty() {
            return Err(GhError::msg(format!("the token service of {registry} answered without a token")));
        }
        // Keep a token for the time it says, less a margin, and 60 seconds when it says nothing
        let life = if tok.expires_in <= 0 { 60 } else { tok.expires_in } - REGISTRY_TOKEN_MARGIN;
        if life > 0 {
            let expires = (self.now)() + Duration::from_secs(life as u64);
            self.tokens.lock().unwrap().insert(key, (t.clone(), expires));
        }
        Ok(t)
    }
}

impl ImageDigestClient for RegistryClient {
    /// `ImageDigest`. A manifest which is refused (401, 403, 404) is an image which is private or absent
    /// ([`Sentinel::ImageNotFound`]); ghcr.io is asked once more with the GitHub token then.
    fn image_digest(&self, ctx: &Ctx, registry: &str, repository: &str, tag: &str) -> GhResult<String> {
        if self.offline {
            return Err(GhError::sentinel(Sentinel::ImagesOffline));
        }
        if !IMAGE_REPO_RE.is_match(repository) || !valid_image_tag(tag) {
            return Err(GhError::msg(format!(
                "{} is not a name of an image",
                go_quote(&format!("{repository}:{tag}"))
            )));
        }
        let base = match registry {
            REGISTRY_DOCKER_HUB => self.ep.hub_registry.clone(),
            REGISTRY_GHCR => self.ep.ghcr.clone(),
            _ => return Err(GhError::msg(format!("the registry {} is not supported", go_quote(registry)))),
        };
        let mut r = self.manifest_digest(ctx, registry, &base, repository, tag, false);
        // ghcr.io answers 401, 403 or 404 for a package which is private, or does not exist. The token of GitHub can
        // read the packages it has access to, so it is sent only now, to that host only.
        if registry == REGISTRY_GHCR
            && let Some(f) = &self.github_token
            && matches!(&r, Err(e) if e.is(Sentinel::ImageNotFound))
            && !f().is_empty()
        {
            r = self.manifest_digest(ctx, registry, &base, repository, tag, true);
        }
        r
    }
}
