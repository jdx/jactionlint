//! `httpGitHubClient` (github_http.go, github_owner_http.go, github_release_http.go, github_release_date_http.go,
//! github_environment_http.go, github_runs_http.go): the client of the GitHub REST and GraphQL APIs.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use jactionlint_core::gofmt::go_quote;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::auth::{Redactor, token_is_safe_to_send};
use super::cache::{CacheEntry, DiskCache, cache_key};
use super::transport::{HttpRequest, HttpResponse, ReqwestTransport, Transport, TransportError, send};
use super::util::{
    Url, add, before_query, dur_nanos, encode_query, go_duration, jitter_backoff, nanos_dur, path_escape,
    path_unescape, query_escape, round_nanos, sleep_context, sub,
};
use crate::client::{
    Capability, CompareStatus, Ctx, GitHubAdvisory, GitHubBranch, GitHubBranchList, GitHubBranchScan, GitHubClient,
    GitHubEnvironment, GitHubOwner, GitHubRelease, GitHubReleaseDate, GitHubRepo, GitHubRunJob, GitHubRunJobs,
    GitHubTag, GitHubTagList, GitHubVulnerability, GitHubWorkflowRun, OnlineAnswers, RefNamespace,
};
use crate::error::{Cause, GhError, GhResult, RateLimitError, Sentinel};
use crate::names::{valid_git_ref_name, valid_git_sha, valid_github_owner, valid_github_repo, valid_repo_file_path};
use crate::session::{MAX_WORKFLOW_RUNS, Notify, valid_environment_name, valid_workflow_file};
use crate::time::{format_rfc3339_utc, opt_rfc3339, unix};

/// `defaultGitHubAPIURL`.
pub const DEFAULT_GITHUB_API_URL: &str = "https://api.github.com";
/// `gitHubRequestTimeout`: bounds one request.
pub(crate) const GITHUB_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// `maxGitHubPages`: how many pages of a list are read.
pub(crate) const MAX_GITHUB_PAGES: usize = 10;
/// `maxGitHubBodyBytes`: how much of an answer is read.
const MAX_GITHUB_BODY_BYTES: usize = 16 << 20;
/// `maxTagDerefs`: how many tag objects are followed to reach a commit.
pub(crate) const MAX_TAG_DEREFS: usize = 5;
/// `maxRateLimitWaits`: how often one request waits for a primary rate limit to reset.
const MAX_RATE_LIMIT_WAITS: u32 = 2;
/// `backoffBase` and `backoffCap`.
const BACKOFF_BASE: Duration = Duration::from_millis(500);
const BACKOFF_CAP: Duration = Duration::from_secs(8);
/// `unknownLimitWait`: how long a rate limit of unknown length is assumed to last.
const UNKNOWN_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// `maxAPIMessageBytes`.
const MAX_API_MESSAGE_BYTES: usize = 200;
/// `sharedVisibilityTTL`: the age of the confirmation that a repository is public which allows sharing.
pub(crate) const SHARED_VISIBILITY_TTL: Duration = Duration::from_secs(5 * 60);
/// `maxFileContentBytes`.
const MAX_FILE_CONTENT_BYTES: i64 = 1 << 20;
/// `maxBulkAdvisoryPages`.
pub(crate) const MAX_BULK_ADVISORY_PAGES: usize = 5;
/// `ownerLookupAPIHost`: the API host whose answers about owners mean something.
pub(crate) const OWNER_LOOKUP_API_HOST: &str = "api.github.com";

const MINUTE: i128 = 60_000_000_000;
const SECOND: i128 = 1_000_000_000;
const MILLISECOND: i128 = 1_000_000;

/// A clock.
pub(crate) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;
/// `sleep`: waits, or returns the error of a cancelled run.
pub(crate) type Sleep = Arc<dyn Fn(&Ctx, Duration) -> GhResult<()> + Send + Sync>;
/// `jitter`.
pub(crate) type Jitter = Arc<dyn Fn(Duration) -> Duration + Send + Sync>;

/// `httpGitHubOptions`: what [`HttpGitHubClient::new`] needs.
#[derive(Clone, Default)]
pub(crate) struct HttpGitHubOptions {
    /// The access token. Empty means unauthenticated.
    pub token: String,
    /// Where the token came from, for messages.
    pub token_source: String,
    /// The URL of the API.
    pub base_url: String,
    /// The directory of the cache. Empty disables caching.
    pub cache_dir: String,
    /// How long cached answers are used without revalidation.
    pub ttl: Duration,
    /// Answer from the cache only.
    pub offline: bool,
    /// How often a retryable failure is repeated. `None` is `defaultOnlineRetries`.
    pub retries: Option<i64>,
    /// The longest wait for a rate limit, in nanoseconds. `None` is `defaultOnlineMaxWait`.
    pub max_wait: Option<i64>,
    /// Requests in flight at most. Zero is `defaultOnlineInFlight`.
    pub concurrency: i64,
    /// The transport instead of the network (`HTTPClient`).
    pub transport: Option<Arc<dyn Transport>>,
    /// The timeout of a request of the network transport. `None` is 20 seconds.
    pub timeout: Option<Duration>,
    /// Notices such as "no token set".
    pub notify: Option<Notify>,
    /// The URL of the GraphQL API. Empty derives it from the base URL.
    pub graphql_url: String,
    /// A line for every request and cache hit.
    pub debug: Option<Notify>,
    /// Replaces the list of places a token is looked for in the notice about unauthenticated requests.
    pub no_token_hint: String,
    /// The version in the User-Agent, "jactionlint/<version>".
    pub version: String,
    /// The host whose answers about owners count (`ownerLookupAPIHost`). Empty is api.github.com.
    pub owner_lookup_host: String,
}

/// `defaultOnlineMaxWait`: how long a request waits for a rate limit by default.
pub(crate) const DEFAULT_ONLINE_MAX_WAIT: Duration = Duration::from_secs(30);

/// `visibilityFact`: what the repository endpoint said about a repository, and when the server said it.
#[derive(Clone, Copy, Debug)]
struct VisibilityFact {
    public: bool,
    at: Option<SystemTime>,
}

#[derive(Default)]
struct State {
    answers: OnlineAnswers,
    token: String,
    limit: Option<RateLimitError>,
    noticed_anon: bool,
    visibility: HashMap<String, VisibilityFact>,
}

/// A counting semaphore which a cancelled run stops waiting for (`sem chan struct{}`).
pub(crate) struct Semaphore {
    free: Mutex<usize>,
    cv: Condvar,
}

pub(crate) struct Permit<'a>(&'a Semaphore);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap() += 1;
        self.0.cv.notify_one();
    }
}

impl Semaphore {
    pub fn new(n: usize) -> Semaphore {
        Semaphore { free: Mutex::new(n), cv: Condvar::new() }
    }

    pub fn acquire(&self, ctx: &Ctx) -> GhResult<Permit<'_>> {
        let mut free = self.free.lock().unwrap();
        loop {
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            if *free > 0 {
                *free -= 1;
                return Ok(Permit(self));
            }
            free = self.cv.wait_timeout(free, super::util::POLL_INTERVAL).unwrap().0;
        }
    }
}

/// `httpAnswer`: the answer of one request.
#[derive(Clone, Debug, Default)]
pub(crate) struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
    pub link: String,
    pub etag: String,
    /// When the request that the server gave this answer to was sent, after any wait for a rate limit, a slot or a
    /// retry: the server said what the answer says after that. `None` for an answer of the cache.
    pub sent: Option<SystemTime>,
    /// When the answer arrived (for a 304, the confirmation): the server said what it says before that. `None` for an
    /// answer of the cache.
    pub received: Option<SystemTime>,
}

fn answer_from_entry(e: &CacheEntry) -> Answer {
    Answer {
        status: e.status,
        body: e.body.clone(),
        link: e.link.clone(),
        etag: e.etag.clone(),
        sent: None,
        received: None,
    }
}

/// An answer that the server just gave: sent at `sent`, arrived when `e` was made.
fn answer_arrived(e: &CacheEntry, sent: SystemTime) -> Answer {
    Answer { sent: Some(sent), received: Some(e.fetched), ..answer_from_entry(e) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnswerSource {
    /// GitHub answered (a 304 revalidation counts).
    Network,
    /// A cached answer used without asking.
    Cached,
    /// An expired cached answer used because the rate limit left no choice.
    Stale,
    /// A cached answer about something that cannot change.
    Immutable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LimitKind {
    None,
    /// The hourly quota. The answer says when it resets.
    Primary,
    /// The throttle on bursts. Retry-After says how long to wait, if anything.
    Secondary,
}

#[derive(Clone, Copy, Debug)]
struct LimitDetails {
    kind: LimitKind,
    reset: Option<SystemTime>,
    retry_after: i128,
}

/// `httpGitHubClient`: the [`GitHubClient`] of the GitHub REST API. It
///
/// - authenticates with its token, which it sends only to its own API host, never over plain http except to the
///   loopback address, and never prints,
/// - keeps answers in a [`DiskCache`]: an answer younger than the TTL is used as is, an older one is revalidated
///   with its ETag. Answers are keyed by API host and token, but a public answer fetched without a token is also used
///   by a client with one,
/// - reads X-RateLimit-* and Retry-After: a rate limit which resets within the maximum wait is waited for, one which
///   resets later makes the requests fail at once with an error naming the reset time. Cached answers, even expired
///   ones, are still used,
/// - retries server errors, secondary rate limits and a request which timed out once, with exponential backoff and
///   jitter, a bounded number of times,
/// - in the offline mode never uses the network.
pub struct HttpGitHubClient {
    pub(crate) base: Url,
    base_str: String,
    transport: Arc<dyn Transport>,
    pub(crate) cache: Option<DiskCache>,
    ttl: Duration,
    sem: Semaphore,
    notify: Option<Notify>,
    debug: Option<Notify>,
    graphql: String,
    pub(crate) offline: bool,
    retries: i64,
    max_wait: i128,
    token_source: String,
    red: Redactor,
    user_agent: String,
    no_token_hint: String,
    owner_lookup_host: String,
    pub(crate) now: Clock,
    pub(crate) sleep: Sleep,
    pub(crate) jitter: Jitter,
    state: Mutex<State>,
    /// Held while a shared copy is written or removed after a look at the visibility, so that a denial which lands
    /// in between cannot be undone by a copy decided before it.
    sharing: Mutex<()>,
}

/// `parseAPIURL` as a [`Url`].
pub(crate) fn parse_base(s: &str) -> Result<Url, String> {
    let p = jactionlint_config::online::parse_api_url(s)?;
    Url::parse(&p).ok_or_else(|| "invalid GitHub API URL: it must be like https://api.github.com".to_string())
}

/// The local time of day, "15:04:05".
fn local_clock(t: SystemTime) -> String {
    let (secs, _) = unix(t);
    let off = jactionlint_data::timezones::local().map_or(0, |l| l.lookup(secs).0);
    let s = (secs + off).rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

impl RateLimitError {
    /// `GitHubRateLimitError.Error()` at the time `now`: the reset time in the local time zone, how long until then,
    /// and where to set a token when the request had none.
    pub fn text(&self, now: SystemTime) -> String {
        rate_limit_text(self, now)
    }
}

fn rate_limit_text(e: &RateLimitError, now: SystemTime) -> String {
    let mut s = Sentinel::RateLimited.text().to_string();
    if let Some(reset) = e.reset {
        s += &format!(" (resets at {}", local_clock(reset));
        let d = sub(reset, now);
        if d > SECOND {
            s += &format!(", in {}", go_duration(round_nanos(d, SECOND)));
        }
        s += ")";
    }
    if !e.authenticated {
        if !e.token_hint.is_empty() {
            s += &format!(". set a token ({}) to raise the limit", e.token_hint);
        } else {
            s += ". set GITHUB_TOKEN (or GH_TOKEN) to raise the limit";
        }
    }
    s
}

/// `isNotFoundStatus`: the status says the thing asked for does not exist (for this requester).
fn is_not_found_status(st: u16) -> bool {
    matches!(st, 404 | 410 | 451 | 422)
}

fn api_message(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct M {
        #[serde(default)]
        message: Option<String>,
    }
    serde_json::from_slice::<Option<M>>(body).ok().flatten().and_then(|m| m.message).unwrap_or_default()
}

/// `repoBodyPublic`: the answer of the repository endpoint says the repository is public.
fn repo_body_public(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct R {
        #[serde(default)]
        private: Option<bool>,
        #[serde(default)]
        visibility: Option<String>,
    }
    match serde_json::from_slice::<Option<R>>(body) {
        Ok(Some(r)) => r.private == Some(false) && matches!(r.visibility.as_deref().unwrap_or(""), "" | "public"),
        _ => false,
    }
}

/// `parseRetryAfter`: seconds or an HTTP date.
fn parse_retry_after(v: &str, now: SystemTime) -> Option<i128> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    if let Ok(n) = jactionlint_core::gofmt::go_atoi(v)
        && n >= 0
    {
        return Some(n as i128 * SECOND);
    }
    let t = parse_http_date(v)?;
    Some(sub(t, now).max(0))
}

/// `http.ParseTime` of the IMF-fixdate form, "Mon, 02 Jan 2006 15:04:05 GMT".
fn parse_http_date(v: &str) -> Option<SystemTime> {
    let p: Vec<&str> = v.split(' ').collect();
    if p.len() != 6 || p[5] != "GMT" || !p[0].ends_with(',') {
        return None;
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mon = MONTHS.iter().position(|m| *m == p[2])? + 1;
    let s = format!("{}-{:02}-{}T{}Z", p[3], mon, p[1], p[4]);
    crate::time::parse_rfc3339(&s)
}

fn parse_reset_header(v: &str) -> Option<SystemTime> {
    let n: i64 = v.parse().ok()?;
    (n > 0).then(|| crate::time::from_unix(n, 0))
}

/// `nextLink`: the URL of the next page from a Link header, or "".
pub(crate) fn next_link(link: &str) -> String {
    for part in link.split(',') {
        let segs: Vec<&str> = part.split(';').collect();
        if segs.len() < 2 {
            continue;
        }
        if segs[1..].iter().any(|s| s.trim() == r#"rel="next""#) {
            return segs[0].trim().trim_matches(|c| c == '<' || c == '>').to_string();
        }
    }
    String::new()
}

/// `fmt.Errorf("%w: ...", errInvalidGitHubName)`.
fn invalid_name(what: String) -> GhError {
    let s = Sentinel::InvalidGitHubName;
    GhError::sentinel(s).with_text(format!("{}: {what}", s.text()))
}

/// `repoURL`: the only place which builds the path of a repository request. Every segment is escaped on its own.
pub(crate) fn repo_url(owner: &str, repo: &str, tail: &[&str]) -> GhResult<String> {
    if !valid_github_owner(owner) || !valid_github_repo(repo) {
        return Err(invalid_name(format!("{}/{}", go_quote(owner), go_quote(repo))));
    }
    let mut segs = vec!["repos", owner, repo];
    segs.extend_from_slice(tail);
    let mut out = String::new();
    for s in segs {
        if s.is_empty() || s == "." || s == ".." {
            return Err(invalid_name("empty or dot path segment".to_string()));
        }
        out.push('/');
        out.push_str(&path_escape(s));
    }
    Ok(out)
}

/// `refSegments`: validates a ref name and splits it in its segments.
fn ref_segments(name: &str) -> GhResult<Vec<&str>> {
    if !valid_git_ref_name(name) {
        return Err(invalid_name(format!("ref {}", go_quote(name))));
    }
    Ok(name.split('/').collect())
}

/// `ghHostname`: the host the gh command knows an API host by.
pub(crate) fn gh_hostname(api_host: &str) -> String {
    if api_host == "api.github.com" {
        return "github.com".to_string();
    }
    if let Some(h) = api_host.strip_prefix("api.")
        && h.ends_with(".ghe.com")
    {
        return h.to_string();
    }
    api_host.to_string()
}

fn decode_err(target: &str, e: impl std::fmt::Display) -> GhError {
    GhError::msg(format!("could not decode the answer of the GitHub API for {target}: {e}"))
}

/// Decodes JSON like `json.Unmarshal` into a struct: `null` leaves the zero value.
fn from_json<T: DeserializeOwned + Default>(b: &[u8]) -> Result<T, serde_json::Error> {
    Ok(serde_json::from_slice::<Option<T>>(b)?.unwrap_or_default())
}

fn null_vec<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize, Default)]
struct NamedCommit {
    #[serde(default)]
    name: String,
    #[serde(default)]
    commit: ShaOnly,
}

#[derive(Deserialize, Default)]
struct ShaOnly {
    #[serde(default)]
    sha: String,
}

#[derive(Deserialize, Default)]
struct GitObject {
    #[serde(default)]
    object: GitObjectInner,
}

#[derive(Deserialize, Default)]
struct GitObjectInner {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    sha: String,
}

impl HttpGitHubClient {
    /// `newHTTPGitHubClient`.
    pub(crate) fn new(o: HttpGitHubOptions) -> Result<HttpGitHubClient, String> {
        let base_url = if o.base_url.is_empty() { DEFAULT_GITHUB_API_URL } else { o.base_url.as_str() };
        let base = parse_base(base_url)?;
        let transport: Arc<dyn Transport> = match &o.transport {
            Some(t) => t.clone(),
            None => {
                // Go never sends a request to the loopback address through the proxy of the environment
                let loopback = token_is_safe_to_send(&Url { scheme: "http".into(), ..base.clone() });
                Arc::new(ReqwestTransport::new(o.timeout.unwrap_or(GITHUB_REQUEST_TIMEOUT), loopback)?)
            }
        };
        let conc =
            if o.concurrency <= 0 { jactionlint_config::online::DEFAULT_ONLINE_IN_FLIGHT } else { o.concurrency };
        let conc = conc.min(jactionlint_config::online::MAX_ONLINE_IN_FLIGHT) as usize;
        let mut red = Redactor::default();
        red.add(&o.token);
        let version = if o.version.is_empty() { "unknown".to_string() } else { o.version.clone() };
        let mut c = HttpGitHubClient {
            base_str: base.to_url_string(),
            base,
            transport,
            cache: (!o.cache_dir.is_empty()).then(|| DiskCache::new(&o.cache_dir, 0)),
            ttl: o.ttl,
            sem: Semaphore::new(conc),
            notify: o.notify.clone(),
            debug: o.debug.clone(),
            graphql: String::new(),
            offline: o.offline,
            retries: o.retries.map_or(jactionlint_config::online::DEFAULT_ONLINE_RETRIES, |r| r.max(0)),
            max_wait: o.max_wait.map_or(dur_nanos(DEFAULT_ONLINE_MAX_WAIT), |w| w.max(0) as i128),
            token_source: o.token_source.clone(),
            red,
            user_agent: format!("jactionlint/{version}"),
            no_token_hint: o.no_token_hint.clone(),
            owner_lookup_host: if o.owner_lookup_host.is_empty() {
                OWNER_LOOKUP_API_HOST.to_string()
            } else {
                o.owner_lookup_host.clone()
            },
            now: Arc::new(SystemTime::now),
            sleep: Arc::new(sleep_context),
            jitter: Arc::new(jitter_backoff),
            state: Mutex::new(State { token: o.token.clone(), ..State::default() }),
            sharing: Mutex::new(()),
        };
        if !o.token.is_empty() && !token_is_safe_to_send(&c.base) {
            c.state.get_mut().unwrap().token.clear();
            c.noticef(&format!("not sending the token to {} because it is not https", c.base.host));
        }
        if !o.graphql_url.is_empty() {
            match Url::parse(&o.graphql_url) {
                Some(gu) if gu.host == c.base.host && gu.scheme == c.base.scheme && !gu.user => {
                    c.graphql = o.graphql_url.clone();
                }
                _ => c.noticef(&format!(
                    "ignoring GITHUB_GRAPHQL_URL: it is not on the host of the REST API ({})",
                    c.base.host
                )),
            }
        }
        Ok(c)
    }

    /// The host of the API.
    pub fn host(&self) -> &str {
        &self.base.host
    }

    /// `backoff`: the wait before retry number attempt+1: 0.5s, 1s, 2s, ... up to 8s, with jitter.
    pub(crate) fn backoff(&self, attempt: i64) -> Duration {
        let d = BACKOFF_BASE * (1u32 << attempt.clamp(0, 10));
        (self.jitter)(d.min(BACKOFF_CAP))
    }

    fn now(&self) -> SystemTime {
        (self.now)()
    }

    /// `currentToken`.
    pub(crate) fn current_token(&self) -> String {
        self.state.lock().unwrap().token.clone()
    }

    #[cfg(test)]
    pub(crate) fn noticed_anon(&self) -> bool {
        self.state.lock().unwrap().noticed_anon
    }

    fn limit_error(&self, rl: &RateLimitError) -> GhError {
        GhError::rate_limit(rl.clone(), rl.text(self.now()))
    }

    /// `rateLimited`: the limit which is reached, until its window has passed.
    fn rate_limited(&self) -> Option<RateLimitError> {
        let now = self.now();
        let mut st = self.state.lock().unwrap();
        if let Some(l) = &st.limit
            && let Some(reset) = l.reset
            && now > reset
        {
            st.limit = None; // The window has passed
        }
        st.limit.clone()
    }

    /// `setRateLimited`.
    pub(crate) fn set_rate_limited(&self, reset: Option<SystemTime>, authenticated: bool) -> GhError {
        let rl = RateLimitError { reset, authenticated, token_hint: self.no_token_hint.clone() };
        self.state.lock().unwrap().limit = Some(rl.clone());
        self.limit_error(&rl)
    }

    /// `scope`: tells apart the cached answers of different API hosts and credentials.
    pub(crate) fn scope(&self, token: &str) -> String {
        if token.is_empty() {
            format!("{}|anonymous", self.base.host)
        } else {
            format!("{}|token:{}", self.base.host, cache_key("token", token))
        }
    }

    /// `sharedScope`: the slot of the copies that a token made for everybody.
    fn shared_scope(&self) -> String {
        format!("{}|shared", self.base.host)
    }

    #[cfg(test)]
    pub(crate) fn base_string(&self) -> &str {
        &self.base_str
    }

    fn cache_get(&self, key: &str, name: &str) -> Option<CacheEntry> {
        self.cache.as_ref()?.get(key, name)
    }

    pub(crate) fn cache_put(&self, key: &str, e: &CacheEntry) {
        if let Some(c) = &self.cache {
            c.put(key, e);
        }
    }

    fn cache_remove(&self, key: &str) {
        if let Some(c) = &self.cache {
            c.remove(key);
        }
    }

    /// `lookup`: the cached answer of a request, and the key of the client's own answers.
    fn lookup(&self, u: &str, token: &str) -> (Option<CacheEntry>, String) {
        let key = cache_key(&self.scope(token), u);
        let e = self.find_cached(&key, u, token, &self.repo_id(u));
        (e, key)
    }

    /// `findCached`: the slot of the client; for a client with a token the 200 answers fetched without one; then the
    /// shared copies, while they are usable.
    fn find_cached(&self, key: &str, name: &str, token: &str, id: &str) -> Option<CacheEntry> {
        if let Some(e) = self.cache_get(key, name)
            && self.shared_usable(&e, id)
        {
            return Some(e);
        }
        if !token.is_empty()
            && let Some(e) = self.cache_get(&cache_key(&self.scope(""), name), name)
            && e.status == 200
            && self.shared_usable(&e, id)
        {
            return Some(e);
        }
        if let Some(e) = self.cache_get(&cache_key(&self.shared_scope(), name), name)
            && e.status == 200
            && self.shared_usable(&e, id)
        {
            return Some(e);
        }
        None
    }

    fn repo_id(&self, u: &str) -> String {
        match self.repo_of(u) {
            Some((owner, repo, _)) => format!("{owner}/{repo}").to_lowercase(),
            None => String::new(),
        }
    }

    /// `sharedUsable`: a copy made from the answer of a token is served only while its confirmation is fresh and this
    /// run has not seen the repository turn private.
    fn shared_usable(&self, e: &CacheEntry, id: &str) -> bool {
        let Some(shared) = e.shared else { return true };
        let age = sub(self.now(), shared);
        if age >= dur_nanos(SHARED_VISIBILITY_TTL) || age < -MINUTE {
            return false;
        }
        !matches!(self.visibility_of(id), Some(f) if !f.public)
    }

    /// `get`: fetches an API URL (a path relative to the API, or an absolute URL of the same host).
    pub(crate) fn get(&self, ctx: &Ctx, target: &str) -> GhResult<Answer> {
        self.fetch(ctx, target, false, false)
    }

    /// `fetch`. With `revalidate` a cached answer is never served without asking the server; with `immutable` the
    /// answer cannot change, so a cached 200 is used whatever its age, unless the TTL is zero.
    fn fetch(&self, ctx: &Ctx, target: &str, revalidate: bool, immutable: bool) -> GhResult<Answer> {
        let u = if target.starts_with("http://") || target.starts_with("https://") {
            target.to_string()
        } else {
            format!("{}{}", self.base_str, target)
        };
        let pu = match Url::parse(&u) {
            Some(pu) if super::util::same_origin(&pu, &self.base) => pu,
            _ => {
                return Err(GhError::msg(format!(
                    "refusing to request {}: not an URL of the GitHub API",
                    go_quote(&self.red.redact(before_query(target)))
                )));
            }
        };
        if let Err(e) = self.check_api_path(&pu) {
            return Err(GhError::msg(format!("refusing to request {}: {e}", go_quote(target))));
        }

        let token = self.current_token();
        let (entry, key) = self.lookup(&u, &token);
        if let Some(e) = &entry
            && !revalidate
        {
            let age = sub(self.now(), e.fetched);
            if self.offline || (!self.ttl.is_zero() && age < dur_nanos(self.ttl)) {
                self.logf(&format!("GET {target}: from the cache"));
                self.note_answer(AnswerSource::Cached, Some(e.fetched));
                return Ok(answer_from_entry(e));
            }
            if immutable && !self.ttl.is_zero() && e.status == 200 {
                self.logf(&format!("GET {target}: from the cache (it cannot change)"));
                self.note_answer(AnswerSource::Immutable, Some(e.fetched));
                return Ok(answer_from_entry(e));
            }
        }
        if self.offline {
            return Err(GhError::with(before_query(target), Sentinel::NotCached));
        }
        if let Some(rl) = self.wait_out_rate_limit(ctx)? {
            if let Some(e) = &entry {
                self.note_answer(AnswerSource::Stale, Some(e.fetched));
                return Ok(answer_from_entry(e)); // Stale data is better than none
            }
            return Err(rl);
        }

        let res = self.do_limited(ctx, &u, &token, entry.clone(), &key);
        if let Err(err) = &res
            && err.is(Sentinel::RateLimited)
            && let Some(e) = &entry
        {
            self.note_answer(AnswerSource::Stale, Some(e.fetched));
            return Ok(answer_from_entry(e));
        }
        if res.is_ok() {
            self.note_answer(AnswerSource::Network, None);
        }
        if !token.is_empty() && !revalidate {
            self.after_token_request(ctx, &u, &token, &res);
        }
        res
    }

    /// `afterTokenRequest`: a good answer may be shared, and a repository endpoint that no longer answers the token
    /// purges what was shared about the repository.
    fn after_token_request(&self, ctx: &Ctx, u: &str, token: &str, res: &GhResult<Answer>) {
        let Some((owner, repo, is_self)) = self.repo_of(u) else { return };
        if is_self && self.refused(token, res) {
            self.note_refused(&owner, &repo);
            return;
        }
        if let Ok(ans) = res
            && ans.status == 200
            && self.current_token() == token
        {
            self.share_if_public(ctx, u, &owner, &repo, is_self, ans);
        }
    }

    /// Whether the answer of the repository endpoint to a request made with `token` says that the token may not read
    /// the repository (any more): a 401 or 403 that is not a rate limit, a "not found", or the token was rejected and
    /// dropped. The answer of the anonymous request that follows a rejected token does not count: what the token
    /// vouched for is not vouched for any more.
    fn refused(&self, token: &str, res: &GhResult<Answer>) -> bool {
        match res {
            Err(e) => matches!(e.status_code(), Some(403 | 401)),
            Ok(ans) => {
                self.current_token() != token || is_not_found_status(ans.status) || matches!(ans.status, 401 | 403)
            }
        }
    }

    /// The repository no longer answers the token: it counts as private from now on, and its shared copy of the
    /// repository endpoint goes. The other shared copies are not served for the rest of the run, and expire with
    /// their confirmation elsewhere.
    fn note_refused(&self, owner: &str, repo: &str) {
        let _sharing = self.sharing.lock().unwrap();
        self.set_visibility(&format!("{owner}/{repo}").to_lowercase(), false, Some(self.now()));
        if let Ok(path) = repo_url(owner, repo, &[]) {
            self.cache_remove(&cache_key(&self.shared_scope(), &format!("{}{path}", self.base_str)));
        }
    }

    /// `doLimited`: sends the request while holding one of the slots for concurrent requests.
    fn do_limited(&self, ctx: &Ctx, u: &str, token: &str, entry: Option<CacheEntry>, key: &str) -> GhResult<Answer> {
        let _permit = self.sem.acquire(ctx)?;
        self.do_request(ctx, u, token, entry, key, false, false)
    }

    /// `repoOf`: the repository a URL of the API is about, and whether it is the repository endpoint itself.
    fn repo_of(&self, u: &str) -> Option<(String, String, bool)> {
        let pu = Url::parse(u)?;
        let prefix = format!("{}/repos/", self.base.path.trim_end_matches('/'));
        let rest = pu.path.strip_prefix(&prefix)?;
        let segs: Vec<&str> = rest.split('/').collect();
        if segs.len() < 2 || !valid_github_owner(segs[0]) || !valid_github_repo(segs[1]) {
            return None;
        }
        Some((segs[0].to_string(), segs[1].to_string(), segs.len() == 2))
    }

    /// `shareIfPublic`: makes an answer that the server just gave to the token available to every other token, when
    /// the repository is public. Fails closed.
    ///
    /// Everything is decided from what the server just said, never from what the cache holds: the cache may hold an
    /// older answer, because the write of this one failed or another request or process wrote its own meanwhile.
    /// `fresh` is the answer itself (the GraphQL scan makes one of its summary); an answer of the cache is never
    /// shared. What goes to the shared slot is `fresh`, not the slot of the token read back, so the time an answer
    /// counts from is always when `fresh` arrived. v2 reads the answer and its visibility back from the cache.
    ///
    /// The answer of the repository endpoint itself (`is_self`) says whether it may be shared, as of when its request
    /// was sent. Any other answer needs a check of the repository that was sent after the answer arrived: one made
    /// before it, even a minute before, does not cover an answer that the server gave after the repository turned
    /// private. v2 shares on a check up to `SHARED_VISIBILITY_TTL` old. The check is dated when its request went out,
    /// after any wait for the rate limit, a slot or a retry: dated before those waits, a check that waited
    /// `SHARED_VISIBILITY_TTL` was already too old to share on when it succeeded. The check is a conditional request,
    /// which GitHub answers with a 304 that costs no rate limit while the repository is unchanged, and none is made for
    /// a repository that a recent check found private. A check that the token is refused for counts like any other
    /// refused request for the repository: the repository is private from then on (v2 only skips the copy).
    pub(crate) fn share_if_public(&self, ctx: &Ctx, u: &str, owner: &str, repo: &str, is_self: bool, fresh: &Answer) {
        if self.cache.is_none() || self.offline {
            return;
        }
        let id = format!("{owner}/{repo}").to_lowercase();
        let anon = cache_key(&self.shared_scope(), u);
        let (Some(sent), Some(received)) = (fresh.sent, fresh.received) else {
            self.cache_remove(&anon); // not an answer of the server
            return;
        };
        if fresh.status != 200 {
            return;
        }
        if is_self {
            self.set_visibility(&id, repo_body_public(&fresh.body), Some(sent));
        } else if !self.confirms(&id, received) {
            if matches!(self.visibility_of(&id), Some(f) if !f.public) && self.visibility_current(&id) {
                self.cache_remove(&anon); // private a moment ago: not worth a request
                return;
            }
            if self.rate_limited().is_some() {
                return; // sharing is an optimization: it never waits for the limit
            }
            let Ok(path) = repo_url(owner, repo, &[]) else { return };
            let token = self.current_token();
            let res = self.fetch(ctx, &path, true, false);
            if self.refused(&token, &res) {
                self.note_refused(owner, repo);
                self.cache_remove(&anon);
                return;
            }
            match res {
                // An answer without a request came from the cache (the limit was reached meanwhile): unknown
                Ok(Answer { status, body, sent: Some(sent), .. }) => {
                    self.set_visibility(&id, status == 200 && repo_body_public(&body), Some(sent));
                }
                _ => {
                    self.cache_remove(&anon); // could not refresh: unknown
                    return;
                }
            }
        }
        let _sharing = self.sharing.lock().unwrap();
        match self.visibility_of(&id) {
            Some(f) if f.public && self.visibility_current(&id) && (is_self || self.confirms(&id, received)) => {
                let mut shared = CacheEntry::new(u, received, 200);
                shared.etag = fresh.etag.clone();
                shared.link = fresh.link.clone();
                shared.body = fresh.body.clone();
                shared.shared = f.at;
                // Removed first: when the copy cannot be written (too big, a full disk), no older one stays behind
                self.cache_remove(&anon);
                self.cache_put(&anon, &shared);
            }
            _ => self.cache_remove(&anon),
        }
    }

    /// Whether the last check of the visibility of the repository was sent at or after `received`, so that it speaks
    /// for an answer that arrived then.
    fn confirms(&self, id: &str, received: SystemTime) -> bool {
        matches!(self.visibility_of(id), Some(VisibilityFact { at: Some(at), .. }) if at >= received)
    }

    fn visibility_of(&self, id: &str) -> Option<VisibilityFact> {
        self.state.lock().unwrap().visibility.get(id).copied()
    }

    /// `visibilityCurrent`: a recent answer of the server tells the visibility of the repository.
    fn visibility_current(&self, id: &str) -> bool {
        let Some(f) = self.visibility_of(id) else { return false };
        let Some(at) = f.at else { return false };
        let age = sub(self.now(), at);
        age < dur_nanos(SHARED_VISIBILITY_TTL) && age > -MINUTE
    }

    /// Records what the server said about the visibility of a repository at `at`, unless an observation already
    /// recorded is newer. Concurrent lookups finish in any order: a check that saw the repository public and was slow
    /// to answer must not replace what a newer check or denial saw. On a tie "private" stays, the cautious choice.
    /// v2 replaces the fact whatever its age.
    fn set_visibility(&self, id: &str, public: bool, at: Option<SystemTime>) {
        let mut st = self.state.lock().unwrap();
        if let Some(old) = st.visibility.get(id)
            && (old.at > at || (old.at == at && !old.public))
        {
            return;
        }
        st.visibility.insert(id.to_string(), VisibilityFact { public, at });
    }

    /// `waitOutRateLimit`: a limit which ends within the maximum wait is waited for (`Ok(None)`); one which ends later
    /// is returned and the request must not be sent. The error is for a wait which was cancelled.
    fn wait_out_rate_limit(&self, ctx: &Ctx) -> GhResult<Option<GhError>> {
        let Some(rl) = self.rate_limited() else { return Ok(None) };
        let Some(reset) = rl.reset else { return Ok(Some(self.limit_error(&rl))) };
        let wait = sub(reset, self.now());
        if wait > self.max_wait {
            return Ok(Some(self.limit_error(&rl)));
        }
        self.logf(&format!("rate limit reached: waiting {}", go_duration(round_nanos(wait, MILLISECOND))));
        (self.sleep)(ctx, nanos_dur(wait + SECOND))?;
        Ok(None)
    }

    /// `send`: one GET request.
    fn send(
        &self,
        ctx: &Ctx,
        u: &str,
        token: &str,
        entry: Option<&CacheEntry>,
    ) -> Result<HttpResponse, (GhError, bool)> {
        let mut req = HttpRequest::new("GET", u, MAX_GITHUB_BODY_BYTES);
        req.set("Accept", "application/vnd.github+json");
        req.set("X-GitHub-Api-Version", "2022-11-28");
        req.set("User-Agent", self.user_agent.clone());
        if !token.is_empty() {
            req.set("Authorization", format!("Bearer {token}"));
        } else if self.current_token().is_empty() {
            self.notice_anonymous(); // Not when only this request goes without the token
        }
        if let Some(e) = entry
            && !e.etag.is_empty()
            && e.status == 200
        {
            req.set("If-None-Match", e.etag.clone());
        }
        self.round_trip(ctx, req)
    }

    /// `roundTrip`: the answer, or the error and whether a repetition may work (`retryableTransport`).
    fn round_trip(&self, ctx: &Ctx, req: HttpRequest) -> Result<HttpResponse, (GhError, bool)> {
        let res = send(&self.transport, ctx, req).map_err(|e| {
            let retryable = e.retryable;
            (self.wrap_transport(&e), retryable)
        })?;
        if res.body.len() > MAX_GITHUB_BODY_BYTES {
            let path = Url::parse(&res.url).map(|u| u.decoded_path()).unwrap_or_default();
            return Err((GhError::msg(format!("the answer of the GitHub API for {path} is too big")), false));
        }
        Ok(res)
    }

    /// `wrapTransport`: the error of a request, redacted, with its cause in the chain.
    fn wrap_transport(&self, e: &TransportError) -> GhError {
        let err =
            GhError::of(self.red.redact(&format!("could not reach the GitHub API: {}", e.text)), Cause::Net(e.net));
        if e.canceled { err.with_cause(Cause::Is(Sentinel::Canceled)) } else { err }
    }

    /// `do`: sends a request and repeats it as the answer calls for. `retry_anon` is the single repeat without the
    /// token after the token was rejected; `probe` the anonymous request after a token was refused for a repository,
    /// whose rate limit is not the one of the token.
    #[allow(clippy::too_many_arguments)]
    fn do_request(
        &self,
        ctx: &Ctx,
        u: &str,
        token: &str,
        mut entry: Option<CacheEntry>,
        key: &str,
        retry_anon: bool,
        probe: bool,
    ) -> GhResult<Answer> {
        let mut limit_waits = 0;
        let mut attempt: i64 = 0;
        loop {
            let sent = self.now();
            let res = match self.send(ctx, u, token, entry.as_ref()) {
                Ok(r) => r,
                Err((err, retryable)) => {
                    // A timeout is repeated once: a second timeout means the server is not answering
                    if attempt < self.retries.min(1) && retryable && ctx.err().is_none() {
                        let d = self.backoff(attempt);
                        self.logf(&format!(
                            "GET {u}: {err}. trying again in {}",
                            go_duration(round_nanos(dur_nanos(d), MILLISECOND))
                        ));
                        (self.sleep)(ctx, d)?;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            };

            if !probe {
                self.note_rate_limit(&res, !token.is_empty());
            }
            self.logf(&format!(
                "GET {u}: {} (rate limit remaining: {})",
                res.status,
                res.header("X-RateLimit-Remaining")
            ));

            let st = res.status;
            match st {
                304 if entry.is_some() => {
                    let mut e = entry.take().unwrap();
                    e.fetched = self.now();
                    e.shared = None; // the server just answered this client itself
                    self.cache_put(key, &e);
                    return Ok(answer_arrived(&e, sent));
                }
                200 => {
                    let mut e = CacheEntry::new(u, self.now(), st);
                    e.etag = res.header("ETag").to_string();
                    e.link = res.header("Link").to_string();
                    e.body = res.body;
                    self.cache_put(key, &e);
                    return Ok(answer_arrived(&e, sent));
                }
                st if is_not_found_status(st) => {
                    // Remember that it does not exist for the TTL so that the same lookup is not repeated
                    let e = CacheEntry::new(u, self.now(), st);
                    self.cache_put(key, &e);
                    return Ok(answer_arrived(&e, sent));
                }
                401 if !token.is_empty() && !retry_anon => {
                    self.drop_token();
                    let anon_key = cache_key(&self.scope(""), u);
                    return self.do_request(ctx, u, "", None, &anon_key, true, false);
                }
                403 | 429 if probe => {} // Whatever the reason, the caller keeps the first answer
                403 | 429 => {
                    let li = self.limit_info(&res);
                    if li.kind == LimitKind::None {
                        // A token which may not read this repository is refused even for public data: ask without it
                        // once. A definitive "not found" of the anonymous request is an answer as well.
                        if st == 403 && !token.is_empty() && !retry_anon {
                            let anon_key = cache_key(&self.scope(""), u);
                            if let Ok(ans) = self.do_request(ctx, u, "", None, &anon_key, true, true)
                                && (ans.status == 200 || is_not_found_status(ans.status))
                            {
                                return Ok(ans);
                            }
                        }
                    } else {
                        let (wait, mut ok) = self.limit_wait(&li, attempt);
                        if ok && li.kind == LimitKind::Primary {
                            ok = limit_waits < MAX_RATE_LIMIT_WAITS;
                            limit_waits += 1;
                        }
                        if ok && li.kind == LimitKind::Secondary {
                            ok = attempt < self.retries;
                        }
                        if ok {
                            self.logf(&format!(
                                "GET {u}: rate limited. trying again in {}",
                                go_duration(round_nanos(wait, MILLISECOND))
                            ));
                            (self.sleep)(ctx, nanos_dur(wait))?;
                            if li.kind == LimitKind::Primary {
                                attempt -= 1; // Waiting for a reset is not a retry
                            }
                            attempt += 1;
                            continue;
                        }
                        let reset = li.reset.unwrap_or_else(|| add(self.now(), dur_nanos(UNKNOWN_LIMIT_WAIT)));
                        return Err(self.set_rate_limited(Some(reset), !token.is_empty()));
                    }
                }
                500 | 502 | 503 | 504 if attempt < self.retries => {
                    let mut d = dur_nanos(self.backoff(attempt));
                    if let Some(ra) = parse_retry_after(res.header("Retry-After"), self.now())
                        && ra <= self.max_wait
                    {
                        d = ra;
                    }
                    self.logf(&format!("GET {u}: {st}. trying again in {}", go_duration(round_nanos(d, MILLISECOND))));
                    (self.sleep)(ctx, nanos_dur(d))?;
                    attempt += 1;
                    continue;
                }
                _ => {}
            }
            return Err(self.status_error(&res));
        }
    }

    /// `statusError`: what the API said, redacted and cut short.
    fn status_error(&self, res: &HttpResponse) -> GhError {
        let mut msg = self.red.redact(&api_message(&res.body));
        if msg.len() > MAX_API_MESSAGE_BYTES {
            let mut end = MAX_API_MESSAGE_BYTES;
            while !msg.is_char_boundary(end) {
                end -= 1;
            }
            msg.truncate(end);
            msg.push_str("...");
        }
        GhError::status(res.status, msg)
    }

    fn logf(&self, msg: &str) {
        if let Some(d) = &self.debug {
            d(&self.red.redact(msg));
        }
    }

    fn noticef(&self, msg: &str) {
        if let Some(n) = &self.notify {
            n(&self.red.redact(msg));
        }
    }

    fn notice_anonymous(&self) {
        let first = {
            let mut st = self.state.lock().unwrap();
            let first = !st.noticed_anon;
            st.noticed_anon = true;
            first
        };
        if first {
            let hint = if self.no_token_hint.is_empty() {
                "GITHUB_TOKEN, GH_TOKEN, --online-token-file or gh auth login"
            } else {
                self.no_token_hint.as_str()
            };
            self.noticef(&format!("no token found ({hint}) so the online checks use unauthenticated requests, which GitHub limits to 60 per hour. set a token to raise the limit"));
        }
    }

    fn drop_token(&self) {
        let had = {
            let mut st = self.state.lock().unwrap();
            let had = !st.token.is_empty();
            st.token.clear();
            st.noticed_anon = true; // Not "no token is set": it was, and was refused
            had
        };
        if had {
            let src = if self.token_source.is_empty() { "the environment" } else { self.token_source.as_str() };
            self.noticef(&format!("the token from {src} was rejected by the GitHub API (401). continuing without it"));
        }
    }

    /// `noteRateLimit`: remembers that the limit is used up when the answer says so.
    fn note_rate_limit(&self, res: &HttpResponse, authenticated: bool) {
        if res.header("X-RateLimit-Remaining") != "0" {
            return;
        }
        if let Some(reset) = parse_reset_header(res.header("X-RateLimit-Reset"))
            && self.now() < reset
        {
            self.set_rate_limited(Some(reset), authenticated);
        }
    }

    /// `limitInfo`: whether a 403 or 429 answer is about a rate limit.
    fn limit_info(&self, res: &HttpResponse) -> LimitDetails {
        let now = self.now();
        let ra = parse_retry_after(res.header("Retry-After"), now);
        let msg = api_message(&res.body).to_lowercase();
        let remaining0 = res.header("X-RateLimit-Remaining") == "0";
        let secondary = msg.contains("secondary rate limit") || msg.contains("abuse");
        if !remaining0 && ra.is_none() && res.status != 429 && !msg.contains("rate limit") && !secondary {
            return LimitDetails { kind: LimitKind::None, reset: None, retry_after: 0 };
        }
        if ra.is_some() || secondary || (res.status == 429 && !remaining0) {
            return LimitDetails {
                kind: LimitKind::Secondary,
                reset: ra.map(|ra| add(now, ra)),
                retry_after: ra.unwrap_or(0),
            };
        }
        let mut reset = parse_reset_header(res.header("X-RateLimit-Reset"));
        if let Some(r) = reset
            && now > r
        {
            reset = None;
        }
        LimitDetails { kind: LimitKind::Primary, reset, retry_after: 0 }
    }

    /// `limitWait`: how long to wait before trying again, and whether to do it at all.
    fn limit_wait(&self, li: &LimitDetails, attempt: i64) -> (i128, bool) {
        match li.kind {
            LimitKind::Secondary => {
                if li.retry_after > 0 {
                    return (
                        li.retry_after + dur_nanos((self.jitter)(Duration::from_secs(1))),
                        li.retry_after <= self.max_wait,
                    );
                }
                (dur_nanos(self.backoff(attempt)), true)
            }
            LimitKind::Primary => {
                let Some(reset) = li.reset else { return (0, false) };
                let wait = sub(reset, self.now());
                (wait.max(0) + SECOND, wait <= self.max_wait)
            }
            LimitKind::None => (0, false),
        }
    }

    /// `getJSON`: fetches the URL and decodes the answer. Missing things are [`Sentinel::NotFound`].
    fn get_json<T: DeserializeOwned + Default>(&self, ctx: &Ctx, target: &str) -> GhResult<(Answer, T)> {
        let ans = self.get(ctx, target)?;
        if ans.status != 200 {
            return Err(GhError::with(before_query(target), Sentinel::NotFound));
        }
        let v = from_json::<T>(&ans.body).map_err(|e| decode_err(target, e))?;
        Ok((ans, v))
    }

    /// `getPages`: fetches a list and passes every page to the function. Reads at most `max_pages` pages and reports
    /// whether more were left.
    fn get_pages(
        &self,
        ctx: &Ctx,
        target: &str,
        max_pages: usize,
        mut page: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> GhResult<bool> {
        let mut target = target.to_string();
        let mut i = 0;
        while !target.is_empty() {
            if i >= max_pages {
                return Ok(true);
            }
            let ans = self.get(ctx, &target)?;
            if ans.status != 200 {
                return Err(GhError::with(before_query(&target), Sentinel::NotFound));
            }
            page(&ans.body).map_err(GhError::msg)?;
            target = next_link(&ans.link);
            i += 1;
        }
        Ok(false)
    }

    /// `checkAPIPath`: refuses a URL whose path is not below the path of the API or has a dot segment.
    fn check_api_path(&self, u: &Url) -> Result<(), String> {
        let prefix = format!("{}/", self.base.path.trim_end_matches('/'));
        if !u.path.starts_with(&prefix) {
            return Err(format!("path {} is not below {}", go_quote(&u.path), go_quote(&prefix)));
        }
        for seg in u.path.split('/') {
            match path_unescape(seg) {
                Some(d) if d != "." && d != ".." && !d.contains(['/', '\\']) => {}
                _ => return Err(format!("path {} has a segment which changes the path", go_quote(&u.path))),
            }
        }
        Ok(())
    }

    /// `graphqlURL`: $GITHUB_GRAPHQL_URL when set, else the sibling of the REST API.
    pub(crate) fn graphql_url(&self) -> String {
        if !self.graphql.is_empty() {
            return self.graphql.clone();
        }
        let mut u = self.base.clone();
        u.path = match u.path.strip_suffix("/v3") {
            Some(p) => format!("{p}/graphql"),
            None => format!("{}/graphql", u.path.trim_end_matches('/')),
        };
        u.to_url_string()
    }

    /// `postGraphQL`: the token goes only to the GraphQL URL, which is on the host of the REST API.
    fn post_graphql(&self, ctx: &Ctx, token: &str, body: &str) -> GhResult<Vec<u8>> {
        let gu = self.graphql_url();
        let mut limit_waits = 0;
        let mut attempt: i64 = 0;
        loop {
            let mut req = HttpRequest::new("POST", gu.clone(), MAX_GITHUB_BODY_BYTES);
            req.set("Content-Type", "application/json");
            req.set("Authorization", format!("Bearer {token}"));
            req.set("User-Agent", self.user_agent.clone());
            req.body = Some(body.as_bytes().to_vec());
            let res = match self.round_trip(ctx, req) {
                Ok(r) => r,
                Err((err, retryable)) => {
                    // Like the REST requests: a timeout is repeated once
                    if attempt < self.retries.min(1) && retryable && ctx.err().is_none() {
                        let d = self.backoff(attempt);
                        self.logf(&format!(
                            "POST {gu}: {err}. trying again in {}",
                            go_duration(round_nanos(dur_nanos(d), MILLISECOND))
                        ));
                        (self.sleep)(ctx, d)?;
                        attempt += 1;
                        continue;
                    }
                    return Err(err);
                }
            };
            self.note_rate_limit(&res, true);
            self.logf(&format!(
                "POST {gu}: {} (rate limit remaining: {})",
                res.status,
                res.header("X-RateLimit-Remaining")
            ));
            match res.status {
                200 => return Ok(res.body),
                401 => {
                    self.drop_token();
                    return Err(GhError::sentinel(Sentinel::BranchScanUnavailable)); // GraphQL needs a token
                }
                403 | 429 => {
                    let li = self.limit_info(&res);
                    if li.kind != LimitKind::None {
                        let (wait, mut ok) = self.limit_wait(&li, attempt);
                        if ok && li.kind == LimitKind::Primary {
                            ok = limit_waits < MAX_RATE_LIMIT_WAITS;
                            limit_waits += 1;
                        }
                        if ok && li.kind == LimitKind::Secondary {
                            ok = attempt < self.retries;
                        }
                        if ok {
                            self.logf(&format!(
                                "POST {gu}: rate limited. trying again in {}",
                                go_duration(round_nanos(wait, MILLISECOND))
                            ));
                            (self.sleep)(ctx, nanos_dur(wait))?;
                            if li.kind == LimitKind::Primary {
                                attempt -= 1;
                            }
                            attempt += 1;
                            continue;
                        }
                        let reset = li.reset.unwrap_or_else(|| add(self.now(), dur_nanos(UNKNOWN_LIMIT_WAIT)));
                        return Err(self.set_rate_limited(Some(reset), true));
                    }
                }
                500 | 502 | 503 | 504 if attempt < self.retries => {
                    let mut d = dur_nanos(self.backoff(attempt));
                    if let Some(ra) = parse_retry_after(res.header("Retry-After"), self.now())
                        && ra <= self.max_wait
                    {
                        d = ra;
                    }
                    self.logf(&format!(
                        "POST {gu}: {}. trying again in {}",
                        res.status,
                        go_duration(round_nanos(d, MILLISECOND))
                    ));
                    (self.sleep)(ctx, nanos_dur(d))?;
                    attempt += 1;
                    continue;
                }
                _ => {}
            }
            return Err(self.status_error(&res));
        }
    }

    /// `noteAnswer`: counts an answer that a lookup used, and the age of the oldest cached one.
    fn note_answer(&self, src: AnswerSource, fetched: Option<SystemTime>) {
        let mut st = self.state.lock().unwrap();
        let a = &mut st.answers;
        match src {
            AnswerSource::Network => {
                a.network += 1;
                return;
            }
            AnswerSource::Immutable => {
                a.immutable += 1;
                return;
            }
            AnswerSource::Cached => a.cache += 1,
            AnswerSource::Stale => a.stale += 1,
        }
        if let Some(f) = fetched {
            let s = format_rfc3339_utc(f);
            if a.oldest_fetched.is_empty() || s < a.oldest_fetched {
                a.oldest_fetched = s;
            }
        }
    }

    /// Whether the API is the one of github.com, whose registry ghcr.io is (`registryToken`).
    pub(crate) fn is_github_com(&self) -> bool {
        self.base.host == "api.github.com"
    }
}

const BRANCH_SCAN_QUERY: &str = r#"query($owner:String!,$name:String!,$sha:String!,$after:String){
  repository(owner:$owner,name:$name){
    refs(refPrefix:"refs/heads/",first:100,after:$after){
      pageInfo{hasNextPage endCursor}
      nodes{name compare(headRef:$sha){status}}
    }
  }
}"#;

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// The body of the branch scan, with the keys in the order `json.Marshal` of a map writes them.
fn branch_scan_body(owner: &str, repo: &str, sha: &str, after: Option<&str>) -> String {
    format!(
        r#"{{"query":{},"variables":{{"after":{},"name":{},"owner":{},"sha":{}}}}}"#,
        json_str(BRANCH_SCAN_QUERY),
        after.map_or("null".to_string(), json_str),
        json_str(repo),
        json_str(owner),
        json_str(sha)
    )
}

#[derive(Deserialize, Default)]
struct ScanResponse {
    #[serde(default)]
    data: Option<ScanData>,
    #[serde(default, deserialize_with = "null_vec")]
    errors: Vec<ScanError>,
}

#[derive(Deserialize, Default)]
struct ScanData {
    #[serde(default)]
    repository: Option<ScanRepo>,
}

#[derive(Deserialize, Default)]
struct ScanRepo {
    #[serde(default)]
    refs: ScanRefs,
}

#[derive(Deserialize, Default)]
struct ScanRefs {
    #[serde(rename = "pageInfo", default)]
    page_info: ScanPageInfo,
    #[serde(default, deserialize_with = "null_vec")]
    nodes: Vec<ScanNode>,
}

#[derive(Deserialize, Default)]
struct ScanPageInfo {
    #[serde(rename = "hasNextPage", default)]
    has_next_page: bool,
    #[serde(rename = "endCursor", default)]
    end_cursor: Option<String>,
}

#[derive(Deserialize, Default)]
struct ScanNode {
    #[serde(default)]
    compare: Option<ScanCompare>,
}

#[derive(Deserialize, Default)]
struct ScanCompare {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize, Default)]
struct ScanError {
    #[serde(default)]
    message: String,
}

/// `GitHubBranchScan` as `json.Marshal` writes it in the cache: {"Found":..,"Complete":..}.
#[derive(serde::Serialize, Deserialize, Default)]
struct CachedScan {
    #[serde(rename = "Found", alias = "found", default)]
    found: bool,
    #[serde(rename = "Complete", alias = "complete", default)]
    complete: bool,
}

#[derive(Deserialize, Default)]
struct RawAdvisory {
    #[serde(rename = "ghsa_id", default)]
    id: String,
    #[serde(rename = "cve_id", default)]
    cve: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(rename = "html_url", default)]
    url: Option<String>,
    #[serde(default)]
    withdrawn_at: Option<String>,
    #[serde(default, deserialize_with = "null_vec")]
    vulnerabilities: Vec<RawVulnerability>,
}

#[derive(Deserialize, Default)]
struct RawVulnerability {
    #[serde(default)]
    package: RawPackage,
    #[serde(rename = "vulnerable_version_range", default)]
    range: Option<String>,
    #[serde(rename = "first_patched_version", default)]
    first_patched: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct RawPackage {
    #[serde(default)]
    ecosystem: String,
    #[serde(default)]
    name: String,
}

/// `advisoryAccumulator`: drops withdrawn advisories and duplicates, keeps the vulnerabilities of the actions.
struct AdvisoryAccumulator {
    out: Vec<GitHubAdvisory>,
    seen: std::collections::HashSet<String>,
}

impl AdvisoryAccumulator {
    fn new() -> Self {
        AdvisoryAccumulator { out: Vec::new(), seen: Default::default() }
    }

    fn page(&mut self, body: &[u8]) -> Result<(), String> {
        let list: Vec<RawAdvisory> =
            serde_json::from_slice::<Option<Vec<RawAdvisory>>>(body).map_err(|e| e.to_string())?.unwrap_or_default();
        for x in list {
            if !x.withdrawn_at.unwrap_or_default().is_empty() || self.seen.contains(&x.id) {
                continue;
            }
            self.seen.insert(x.id.clone());
            let mut adv = GitHubAdvisory {
                id: x.id,
                cve: x.cve.unwrap_or_default(),
                summary: x.summary.unwrap_or_default(),
                severity: x.severity.unwrap_or_default(),
                url: x.url.unwrap_or_default(),
                vulnerabilities: Vec::new(),
            };
            for v in x.vulnerabilities {
                if !v.package.ecosystem.eq_ignore_ascii_case("actions") {
                    continue;
                }
                adv.vulnerabilities.push(GitHubVulnerability {
                    package: v.package.name,
                    vulnerable_range: v.range.unwrap_or_default(),
                    first_patched: v.first_patched.as_str().unwrap_or("").to_string(),
                });
            }
            self.out.push(adv);
        }
        Ok(())
    }
}

/// A time of the API, which may be absent or null (`time.Time` reads `null` as the zero time).
#[derive(Default)]
struct ApiTime(Option<SystemTime>);

impl<'de> Deserialize<'de> for ApiTime {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        opt_rfc3339::deserialize(d).map(ApiTime)
    }
}

impl GitHubClient for HttpGitHubClient {
    fn repository(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubRepo> {
        let path = repo_url(owner, repo, &[])?;
        let (ans, mut r) = self.get_json::<GitHubRepo>(ctx, &path)?;
        // Not known to be public is private
        r.private = !repo_body_public(&ans.body);
        Ok(r)
    }

    fn tags(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<GitHubTagList> {
        let path = repo_url(owner, repo, &["tags"])?;
        let mut l = GitHubTagList::default();
        let truncated = self.get_pages(ctx, &format!("{path}?per_page=100"), MAX_GITHUB_PAGES, |body| {
            let tags: Vec<NamedCommit> = from_json(body).map_err(|e| e.to_string())?;
            l.tags.extend(tags.into_iter().map(|t| GitHubTag { name: t.name, sha: t.commit.sha }));
            Ok(())
        })?;
        l.truncated = truncated;
        Ok(l)
    }

    fn resolve_ref(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        ns: RefNamespace,
        name: &str,
    ) -> GhResult<(String, bool)> {
        let segs = ref_segments(name)?;
        let mut tail = vec!["git", "ref", ns.as_str()];
        tail.extend(segs);
        let path = repo_url(owner, repo, &tail)?;
        let mut r = match self.get_json::<GitObject>(ctx, &path) {
            Ok((_, r)) => r,
            Err(e) if e.is(Sentinel::NotFound) => return Ok((String::new(), false)),
            Err(e) => return Err(e),
        };
        // An annotated tag points to a tag object which points to the commit (or to another tag)
        let mut i = 0;
        while r.object.kind == "tag" && i < MAX_TAG_DEREFS {
            let sha = std::mem::take(&mut r.object.sha);
            let tag_path = repo_url(owner, repo, &["git", "tags", &sha])?;
            r = self.get_json::<GitObject>(ctx, &tag_path)?.1;
            i += 1;
        }
        if r.object.kind != "commit" {
            return Ok((String::new(), false)); // Points to a tree or a blob
        }
        Ok((r.object.sha, true))
    }

    fn branches(&self, ctx: &Ctx, owner: &str, repo: &str, limit: usize) -> GhResult<GitHubBranchList> {
        let limit = limit.max(1);
        let per_page = limit.min(100);
        let pages = limit.div_ceil(per_page);
        let path = repo_url(owner, repo, &["branches"])?;
        let mut l = GitHubBranchList::default();
        let mut truncated =
            self.get_pages(ctx, &format!("{path}?per_page={per_page}"), pages.min(MAX_GITHUB_PAGES), |body| {
                let bs: Vec<NamedCommit> = from_json(body).map_err(|e| e.to_string())?;
                l.branches.extend(bs.into_iter().map(|b| GitHubBranch { name: b.name, sha: b.commit.sha }));
                Ok(())
            })?;
        if l.branches.len() > limit {
            l.branches.truncate(limit);
            truncated = true;
        }
        l.truncated = truncated;
        Ok(l)
    }

    fn compare(&self, ctx: &Ctx, owner: &str, repo: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        #[derive(Deserialize, Default)]
        struct R {
            #[serde(default)]
            status: String,
        }
        if !valid_git_ref_name(base) || !valid_git_ref_name(head) {
            return Err(invalid_name(format!("compare {}...{}", go_quote(base), go_quote(head))));
        }
        // "base...head" is one path segment, in which '/' of a branch name is escaped
        let path = repo_url(owner, repo, &["compare", &format!("{base}...{head}")])?;
        let (_, r) = self.get_json::<R>(ctx, &format!("{path}?per_page=1"))?;
        CompareStatus::parse(&r.status)
            .ok_or_else(|| GhError::msg(format!("unexpected comparison status {}", go_quote(&r.status))))
    }

    fn advisories(&self, ctx: &Ctx, owner: &str, repo: &str) -> GhResult<Vec<GitHubAdvisory>> {
        self.advisories_for_packages(ctx, &[format!("{owner}/{repo}")])
    }

    fn supports(&self, cap: Capability) -> bool {
        !matches!(cap, Capability::Images)
    }

    fn advisories_for_packages(&self, ctx: &Ctx, packages: &[String]) -> GhResult<Vec<GitHubAdvisory>> {
        let affects = packages.join(",");
        let q = encode_query(&[("ecosystem", "actions"), ("affects", &affects), ("per_page", "100")]);
        let mut acc = AdvisoryAccumulator::new();
        self.get_pages(ctx, &format!("/advisories?{q}"), MAX_GITHUB_PAGES, |b| acc.page(b))?;
        Ok(acc.out)
    }

    fn action_advisories(&self, ctx: &Ctx) -> GhResult<Vec<GitHubAdvisory>> {
        let q = encode_query(&[("ecosystem", "actions"), ("per_page", "100")]);
        let mut acc = AdvisoryAccumulator::new();
        let truncated = self.get_pages(ctx, &format!("/advisories?{q}"), MAX_BULK_ADVISORY_PAGES, |b| acc.page(b))?;
        if truncated {
            return Err(GhError::sentinel(Sentinel::ListTruncated));
        }
        Ok(acc.out)
    }

    fn file_content(&self, ctx: &Ctx, owner: &str, repo: &str, git_ref: &str, path: &str) -> GhResult<Vec<u8>> {
        if !valid_repo_file_path(path) {
            return Err(invalid_name(format!("file path {}", go_quote(path))));
        }
        if !valid_git_ref_name(git_ref) {
            return Err(invalid_name(format!("ref {}", go_quote(git_ref))));
        }
        let mut tail = vec!["contents"];
        tail.extend(path.split('/'));
        let target = format!("{}?ref={}", repo_url(owner, repo, &tail)?, query_escape(git_ref));
        let ans = self.fetch(ctx, &target, false, valid_git_sha(git_ref))?;
        let not_found = || GhError::with(format!("{owner}/{repo}: {path} at {git_ref}"), Sentinel::NotFound);
        if ans.status != 200 {
            return Err(not_found());
        }
        #[derive(Deserialize, Default)]
        struct F {
            #[serde(rename = "type", default)]
            kind: String,
            #[serde(default)]
            encoding: String,
            #[serde(default)]
            size: i64,
            #[serde(default)]
            content: String,
        }
        // A directory is answered with a list
        if ans.body.trim_ascii_start().starts_with(b"[") {
            return Err(not_found());
        }
        let f: F = from_json(&ans.body)
            .map_err(|e| GhError::msg(format!("could not decode the answer of the GitHub API for {path}: {e}")))?;
        if f.kind != "file" {
            return Err(not_found()); // A directory, a symbolic link or a submodule
        }
        if f.encoding != "base64" || f.size > MAX_FILE_CONTENT_BYTES {
            return Err(GhError::msg(format!(
                "{owner}/{repo}: {path} at {git_ref} is too large to read through the contents API"
            )));
        }
        super::util::base64_decode(&f.content)
            .map_err(|e| GhError::msg(format!("could not decode the content of {path}: {e}")))
    }

    fn commit_on_any_branch(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        sha: &str,
        limit: usize,
    ) -> GhResult<GitHubBranchScan> {
        let unavailable = || Err(GhError::sentinel(Sentinel::BranchScanUnavailable));
        let token = self.current_token();
        if token.is_empty() && !self.offline {
            return unavailable();
        }
        if !valid_github_owner(owner) || !valid_github_repo(repo) || sha.len() != 40 || !valid_git_sha(sha) {
            return unavailable();
        }
        let limit = limit.max(1);
        // The answer is cached like a GET under a name that cannot be a URL of the REST API
        let name = format!(
            "graphql:branch-scan:{}/{}@{}:{limit}",
            owner.to_lowercase(),
            repo.to_lowercase(),
            sha.to_lowercase()
        );
        let key = cache_key(&self.scope(&token), &name);
        let mut stale: Option<(GitHubBranchScan, SystemTime)> = None;
        if let Some(e) = self.find_cached(&key, &name, &token, &format!("{owner}/{repo}").to_lowercase())
            && let Ok(s) = serde_json::from_slice::<CachedScan>(&e.body)
        {
            let scan = GitHubBranchScan { found: s.found, complete: s.complete };
            if self.offline || (!self.ttl.is_zero() && sub(self.now(), e.fetched) < dur_nanos(self.ttl)) {
                self.logf(&format!("GraphQL {name}: from the cache"));
                self.note_answer(AnswerSource::Cached, Some(e.fetched));
                return Ok(scan);
            }
            stale = Some((scan, e.fetched));
        }
        if self.offline {
            return unavailable(); // Compared one by one from the cache
        }
        let res = self.scan(ctx, &token, owner, repo, sha, limit, &stale);
        if let Ok((_, Some(fresh))) = &res {
            // Sharing asks for the repository, which needs a slot of its own: after this one is released
            self.share_if_public(ctx, &name, owner, repo, false, fresh);
        }
        res.map(|(s, _)| s)
    }

    fn owner(&self, ctx: &Ctx, login: &str) -> GhResult<GitHubOwner> {
        if !self.base.host.eq_ignore_ascii_case(&self.owner_lookup_host) {
            return Err(GhError::sentinel(Sentinel::NoOwnerLookup));
        }
        if !valid_github_owner(login) {
            return Err(invalid_name(go_quote(login)));
        }
        #[derive(Deserialize, Default)]
        struct O {
            #[serde(default)]
            login: String,
            #[serde(rename = "type", default)]
            kind: String,
        }
        let (_, o) = self.get_json::<O>(ctx, &format!("/users/{}", path_escape(login)))?;
        Ok(GitHubOwner { login: o.login, kind: o.kind })
    }

    fn release(&self, ctx: &Ctx, owner: &str, repo: &str, tag: &str) -> GhResult<GitHubRelease> {
        if !valid_git_ref_name(tag) || tag.contains('/') {
            return Err(invalid_name(format!("release of {}", go_quote(tag))));
        }
        let path = repo_url(owner, repo, &["releases", "tags", tag])?;
        #[derive(Deserialize, Default)]
        struct R {
            #[serde(rename = "tag_name", default)]
            tag: Option<String>,
            #[serde(default)]
            immutable: bool,
            #[serde(default)]
            prerelease: bool,
        }
        let (_, r) = self.get_json::<R>(ctx, &path)?;
        Ok(GitHubRelease { tag: r.tag.unwrap_or_default(), immutable: r.immutable, prerelease: r.prerelease })
    }

    fn release_date(&self, ctx: &Ctx, owner: &str, repo: &str, tag: &str, sha: &str) -> GhResult<GitHubReleaseDate> {
        let mut d = GitHubReleaseDate::default();
        if !tag.is_empty() && valid_git_ref_name(tag) && !tag.contains('/') {
            let path = repo_url(owner, repo, &["releases", "tags", tag])?;
            #[derive(Deserialize, Default)]
            struct Rel {
                #[serde(default)]
                published_at: ApiTime,
                #[serde(default)]
                draft: bool,
            }
            match self.get_json::<Rel>(ctx, &path) {
                Ok((_, rel)) => {
                    if !rel.draft {
                        d.published_at = rel.published_at.0;
                    }
                }
                Err(e) if e.is(Sentinel::NotFound) => {} // A tag without a release
                Err(e) => return Err(e),
            }
        }
        if d.published_at.is_some() || !valid_git_sha(sha) {
            return Ok(d);
        }
        // The commit object, which is small
        let path = repo_url(owner, repo, &["git", "commits", &sha.to_lowercase()])?;
        #[derive(Deserialize, Default)]
        struct Cm {
            #[serde(default)]
            committer: Committer,
        }
        #[derive(Deserialize, Default)]
        struct Committer {
            #[serde(default)]
            date: ApiTime,
        }
        match self.get_json::<Cm>(ctx, &path) {
            Ok((_, cm)) => d.committed_at = cm.committer.date.0,
            Err(e) if e.is(Sentinel::NotFound) => {}
            Err(e) => return Err(e),
        }
        Ok(d)
    }

    fn environment(&self, ctx: &Ctx, owner: &str, repo: &str, name: &str) -> GhResult<GitHubEnvironment> {
        if !valid_environment_name(name) {
            return Err(invalid_name(format!("environment {}", go_quote(name))));
        }
        let path = repo_url(owner, repo, &["environments", name])?;
        #[derive(Deserialize, Default)]
        struct E {
            #[serde(default)]
            name: String,
            #[serde(default, deserialize_with = "null_vec")]
            protection_rules: Vec<Rule>,
        }
        #[derive(Deserialize, Default)]
        struct Rule {
            #[serde(rename = "type", default)]
            kind: String,
        }
        let (_, raw) = self.get_json::<E>(ctx, &path)?;
        let required_reviewers = raw.protection_rules.iter().any(|r| r.kind == "required_reviewers");
        Ok(GitHubEnvironment { name: raw.name, required_reviewers })
    }

    fn workflow_runs(
        &self,
        ctx: &Ctx,
        owner: &str,
        repo: &str,
        workflow_file: &str,
        limit: usize,
    ) -> GhResult<Vec<GitHubWorkflowRun>> {
        if !valid_workflow_file(workflow_file) {
            return Err(invalid_name(format!("workflow {}", go_quote(workflow_file))));
        }
        let limit = limit.clamp(1, MAX_WORKFLOW_RUNS).to_string();
        let path = repo_url(owner, repo, &["actions", "workflows", workflow_file, "runs"])?;
        let q = encode_query(&[("status", "success"), ("per_page", &limit)]);
        #[derive(Deserialize, Default)]
        struct Raw {
            #[serde(rename = "workflow_runs", default, deserialize_with = "null_vec")]
            runs: Vec<Run>,
        }
        #[derive(Deserialize, Default)]
        struct Run {
            #[serde(default)]
            id: i64,
            #[serde(default)]
            created_at: ApiTime,
            #[serde(default)]
            event: Option<String>,
        }
        let (_, raw) = self.get_json::<Raw>(ctx, &format!("{path}?{q}"))?;
        Ok(raw
            .runs
            .into_iter()
            .map(|r| GitHubWorkflowRun { id: r.id, created_at: r.created_at.0, event: r.event.unwrap_or_default() })
            .collect())
    }

    fn run_jobs(&self, ctx: &Ctx, owner: &str, repo: &str, run_id: i64) -> GhResult<GitHubRunJobs> {
        if run_id <= 0 {
            return Err(invalid_name(format!("run {run_id}")));
        }
        let id = run_id.to_string();
        let path = repo_url(owner, repo, &["actions", "runs", &id, "jobs"])?;
        let q = encode_query(&[("filter", "latest"), ("per_page", "100")]);
        #[derive(Deserialize, Default)]
        struct Raw {
            #[serde(rename = "total_count", default)]
            total: i64,
            #[serde(default, deserialize_with = "null_vec")]
            jobs: Vec<Job>,
        }
        #[derive(Deserialize, Default)]
        struct Job {
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            conclusion: Option<String>,
            #[serde(default)]
            started_at: ApiTime,
            #[serde(default)]
            completed_at: ApiTime,
        }
        let (_, raw) = self.get_json::<Raw>(ctx, &format!("{path}?{q}"))?;
        let truncated = raw.total > raw.jobs.len() as i64;
        let jobs = raw
            .jobs
            .into_iter()
            .map(|j| GitHubRunJob {
                name: j.name.unwrap_or_default(),
                conclusion: j.conclusion.unwrap_or_default(),
                started_at: j.started_at.0,
                completed_at: j.completed_at.0,
            })
            .collect();
        Ok(GitHubRunJobs { jobs, truncated })
    }

    fn answer_stats(&self) -> OnlineAnswers {
        let st = self.state.lock().unwrap();
        let mut a = st.answers.clone();
        if !self.offline && !self.ttl.is_zero() {
            // Rounded up: the bound reported must never be tighter than the one enforced
            a.cache_ttl_seconds = self.ttl.as_nanos().div_ceil(1_000_000_000) as i64;
        }
        a
    }
}

impl HttpGitHubClient {
    /// The requests of [`GitHubClient::commit_on_any_branch`] once the cache did not answer: the scan, and whether it
    /// was fetched now (and so may be shared).
    #[allow(clippy::too_many_arguments)]
    fn scan(
        &self,
        ctx: &Ctx,
        token: &str,
        owner: &str,
        repo: &str,
        sha: &str,
        limit: usize,
        stale: &Option<(GitHubBranchScan, SystemTime)>,
    ) -> GhResult<(GitHubBranchScan, Option<Answer>)> {
        // The same policy as for the REST requests: wait for a limit that ends soon, otherwise stale data is better
        // than none
        if let Some(rl) = self.wait_out_rate_limit(ctx)? {
            if let Some((s, fetched)) = stale {
                self.note_answer(AnswerSource::Stale, Some(*fetched));
                return Ok((*s, None));
            }
            return Err(rl);
        }
        let _permit = self.sem.acquire(ctx)?;
        let sent = self.now();
        let mut scan = GitHubBranchScan { found: false, complete: true };
        let mut seen = 0;
        let mut after: Option<String> = None;
        loop {
            let body = branch_scan_body(owner, repo, sha, after.as_deref());
            let raw = match self.post_graphql(ctx, token, &body) {
                Ok(b) => b,
                Err(err) => {
                    if let Some((s, fetched)) = stale
                        && err.is(Sentinel::RateLimited)
                    {
                        self.note_answer(AnswerSource::Stale, Some(*fetched));
                        return Ok((*s, None)); // like the REST requests: stale data is better than none
                    }
                    return Err(err);
                }
            };
            let res: ScanResponse = from_json(&raw).map_err(|e| GhError::msg(e.to_string()))?;
            let repository = res.data.and_then(|d| d.repository);
            let Some(repository) = repository.filter(|_| res.errors.is_empty()) else {
                let msg = res.errors.first().map_or("no data".to_string(), |e| e.message.clone());
                // The scan is an optimization: an error of the query must not count as a failure of the session
                return Err(GhError::sentinel(Sentinel::BranchScanUnavailable)
                    .with_text(format!("{}: GraphQL: {msg}", Sentinel::BranchScanUnavailable.text())));
            };
            let refs = repository.refs;
            for n in &refs.nodes {
                if seen >= limit {
                    scan.complete = false;
                    break;
                }
                seen += 1;
                if let Some(c) = &n.compare
                    && (c.status == "BEHIND" || c.status == "IDENTICAL")
                {
                    scan.found = true;
                }
            }
            if scan.found {
                scan.complete = false; // Does not matter
                break;
            }
            if !refs.page_info.has_next_page || !scan.complete {
                break;
            }
            after = Some(refs.page_info.end_cursor.unwrap_or_default());
        }
        self.note_answer(AnswerSource::Network, None);
        // The answer that just arrived, for sharing: whatever the cache holds after the write below
        let mut fresh = None;
        if let Ok(b) = serde_json::to_vec(&CachedScan { found: scan.found, complete: scan.complete }) {
            let name = format!(
                "graphql:branch-scan:{}/{}@{}:{limit}",
                owner.to_lowercase(),
                repo.to_lowercase(),
                sha.to_lowercase()
            );
            let key = cache_key(&self.scope(token), &name);
            let mut e = CacheEntry::new(name, self.now(), 200);
            e.body = b;
            self.cache_put(&key, &e);
            fresh = Some(answer_arrived(&e, sent));
        }
        Ok((scan, fresh))
    }
}
