//! A fake GitHub API (`fakeGitHub`) and a fake registry (`fakeRegistry`) on tiny_http, and temporary directories.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::super::client::{HttpGitHubClient, HttpGitHubOptions};
use super::super::registry::{RegistryClient, RegistryEndpoints, TokenFn};
use super::super::util::{path_unescape, random_below};

/// A request as a handler sees it.
#[derive(Clone, Debug, Default)]
pub struct Req {
    pub method: String,
    /// Decoded, as `r.URL.Path`.
    pub path: String,
    /// As sent, as `r.URL.EscapedPath()`.
    pub raw_path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    pub fn header(&self, name: &str) -> String {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    pub fn query(&self, key: &str) -> String {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default()
    }
}

/// An answer.
#[derive(Clone, Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn ok(body: impl Into<String>) -> Resp {
        Resp { status: 200, headers: Vec::new(), body: body.into().into_bytes() }
    }

    pub fn status(status: u16) -> Resp {
        Resp { status, headers: Vec::new(), body: Vec::new() }
    }

    pub fn with(status: u16, body: impl Into<String>) -> Resp {
        Resp { status, headers: Vec::new(), body: body.into().into_bytes() }
    }

    pub fn header(mut self, k: &str, v: impl Into<String>) -> Resp {
        self.headers.push((k.to_string(), v.into()));
        self
    }

    /// `http.NotFound`.
    pub fn not_found() -> Resp {
        Resp::with(404, "404 page not found\n")
    }

    /// `http.Redirect`.
    pub fn redirect(to: &str, status: u16) -> Resp {
        Resp::status(status).header("Location", to)
    }
}

pub type Handler = Arc<dyn Fn(&Req) -> Resp + Send + Sync>;

/// Holds the answers of a handler until the test opens it, for a test of a client's timeout. A handler which sleeps
/// longer than the timeout is not enough: reqwest's blocking client looks at its deadline only when it wakes up, and
/// takes an answer which came in while it waited for the CPU, as it can on a loaded runner. Behind a closed gate the
/// answer comes after the client has given up, however late it wakes.
#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    /// Blocks until the gate is opened, or for a minute at most so that a failing test cannot hang.
    pub fn wait(&self) {
        let (open, cv) = &*self.0;
        let guard = open.lock().unwrap();
        let _ = cv.wait_timeout_while(guard, Duration::from_secs(60), |open| !*open).unwrap();
    }

    pub fn open(&self) {
        let (open, cv) = &*self.0;
        *open.lock().unwrap() = true;
        cv.notify_all();
    }
}

fn decode_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let d = |s: &str| path_unescape(&s.replace('+', " ")).unwrap_or_default();
            (d(k), d(v))
        })
        .collect()
}

/// A server on 127.0.0.1 which answers every request with the function, each on a thread of its own.
pub struct Server {
    pub url: String,
    server: Arc<tiny_http::Server>,
}

impl Server {
    pub fn start(h: impl Fn(&Req) -> Resp + Send + Sync + 'static) -> Server {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let s2 = server.clone();
        let h: Handler = Arc::new(h);
        std::thread::spawn(move || {
            for mut rq in s2.incoming_requests() {
                let h = h.clone();
                std::thread::spawn(move || {
                    let mut body = Vec::new();
                    let _ = rq.as_reader().read_to_end(&mut body);
                    let raw = rq.url().to_string();
                    let (raw_path, q) = raw.split_once('?').unwrap_or((&raw, ""));
                    let req = Req {
                        method: rq.method().as_str().to_string(),
                        path: path_unescape(raw_path).unwrap_or_default(),
                        raw_path: raw_path.to_string(),
                        query: decode_query(q),
                        headers: rq
                            .headers()
                            .iter()
                            .map(|h| (h.field.as_str().as_str().to_string(), h.value.as_str().to_string()))
                            .collect(),
                        body,
                    };
                    let resp = h(&req);
                    let mut r = tiny_http::Response::from_data(resp.body).with_status_code(resp.status);
                    for (k, v) in resp.headers {
                        if let Ok(hd) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                            r.add_header(hd);
                        }
                    }
                    let _ = rq.respond(r);
                });
            }
        });
        Server { url, server }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

/// A temporary directory, removed when dropped.
pub struct TempDir(pub PathBuf);

static N: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    pub fn new() -> TempDir {
        let p = std::env::temp_dir().join(format!(
            "jactionlint-http-test-{}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed),
            random_below(1 << 40)
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    pub fn join(&self, s: &str) -> String {
        self.0.join(s).to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct State {
    handlers: HashMap<String, Handler>,
    hits: HashMap<String, usize>,
    auth: Vec<String>,
    sleeps: Vec<Duration>,
    dirs: Vec<TempDir>,
}

/// `fakeGitHub`: handlers by path; every other path is "not found".
#[derive(Clone)]
pub struct FakeGitHub {
    pub url: String,
    st: Arc<Mutex<State>>,
    _srv: Arc<Server>,
}

impl FakeGitHub {
    pub fn new() -> FakeGitHub {
        let st: Arc<Mutex<State>> = Arc::default();
        let st2 = st.clone();
        let srv = Server::start(move |r| {
            let h = {
                let mut s = st2.lock().unwrap();
                *s.hits.entry(r.path.clone()).or_default() += 1;
                s.auth.push(r.header("Authorization"));
                s.handlers.get(&r.path).cloned()
            };
            match h {
                Some(h) => h(r),
                None => Resp::not_found(),
            }
        });
        FakeGitHub { url: srv.url.clone(), st, _srv: Arc::new(srv) }
    }

    pub fn handle(&self, path: &str, h: impl Fn(&Req) -> Resp + Send + Sync + 'static) {
        self.st.lock().unwrap().handlers.insert(path.to_string(), Arc::new(h));
    }

    /// `json`: answers the JSON with an ETag, and revalidates it.
    pub fn json(&self, path: &str, body: &str) {
        let etag = format!("\"{}\"", body.len());
        let body = body.to_string();
        self.handle(path, move |r| {
            if r.header("If-None-Match") == etag {
                return Resp::status(304);
            }
            Resp::ok(body.clone()).header("ETag", etag.clone()).header("Content-Type", "application/json")
        });
    }

    pub fn count(&self, path: &str) -> usize {
        self.st.lock().unwrap().hits.get(path).copied().unwrap_or(0)
    }

    pub fn total(&self) -> usize {
        self.st.lock().unwrap().hits.values().sum()
    }

    pub fn auth(&self) -> Vec<String> {
        self.st.lock().unwrap().auth.clone()
    }

    pub fn clear_auth(&self) {
        self.st.lock().unwrap().auth.clear();
    }

    /// `sleptFor`: the waits the clients of the server asked for. The tests never really wait.
    pub fn slept_for(&self) -> Vec<Duration> {
        self.st.lock().unwrap().sleeps.clone()
    }

    pub fn tempdir(&self) -> String {
        let d = TempDir::new();
        let p = d.path();
        self.st.lock().unwrap().dirs.push(d);
        p
    }

    /// `client`: a client of the server which records its waits instead of waiting.
    pub fn client(&self, mut o: HttpGitHubOptions) -> HttpGitHubClient {
        o.base_url = self.url.clone();
        if o.transport.is_none() {
            let timeout = o.timeout.unwrap_or(super::super::client::GITHUB_REQUEST_TIMEOUT);
            o.transport = Some(Arc::new(super::super::transport::ReqwestTransport::unpooled(timeout)));
        }
        if o.cache_dir.is_empty() {
            o.cache_dir = self.tempdir();
        }
        let mut c = HttpGitHubClient::new(o).unwrap();
        c.jitter = Arc::new(|d| d);
        let st = self.st.clone();
        c.sleep = Arc::new(move |ctx, d| {
            st.lock().unwrap().sleeps.push(d);
            match ctx.err() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        });
        c
    }
}

pub const REGISTRY_TEST_DIGEST: &str = "sha256:6baf43584bcb78f2e5847d1de515f23499913ac9f12bdf834811a3145eb11ca1";

#[derive(Default)]
struct RegState {
    token_reqs: Vec<String>,
    manifests: Vec<String>,
    manifest: Option<Handler>,
    token: Option<Handler>,
}

/// `fakeRegistry`: the token service and the v2 API of one registry.
#[derive(Clone)]
pub struct FakeRegistry {
    pub url: String,
    st: Arc<Mutex<RegState>>,
    _srv: Arc<Server>,
}

impl FakeRegistry {
    pub fn new() -> FakeRegistry {
        let st: Arc<Mutex<RegState>> = Arc::default();
        let st2 = st.clone();
        let srv = Server::start(move |r| {
            let mut s = st2.lock().unwrap();
            if r.path.ends_with("/token") {
                s.token_reqs.push(format!("{}|{}", r.query("scope"), r.header("Authorization")));
                if let Some(h) = s.token.clone() {
                    drop(s);
                    return h(r);
                }
                return Resp::ok(format!(r#"{{"token":"t-{}"}}"#, r.query("scope")));
            }
            if r.path.contains("/manifests/") {
                s.manifests.push(format!(
                    "{} {}|{}|{}",
                    r.method,
                    r.path,
                    r.header("Authorization"),
                    r.header("Accept")
                ));
                if let Some(h) = s.manifest.clone() {
                    let n = s.token_reqs.len();
                    drop(s);
                    let mut r = r.clone();
                    r.headers.push(("X-Token-Requests".to_string(), n.to_string()));
                    return h(&r);
                }
                return Resp::status(200).header("Docker-Content-Digest", REGISTRY_TEST_DIGEST);
            }
            Resp::not_found()
        });
        FakeRegistry { url: srv.url.clone(), st, _srv: Arc::new(srv) }
    }

    /// The answer for a manifest request. The request has the number of token requests so far in X-Token-Requests.
    pub fn manifest(&self, h: impl Fn(&Req) -> Resp + Send + Sync + 'static) {
        self.st.lock().unwrap().manifest = Some(Arc::new(h));
    }

    pub fn token(&self, h: impl Fn(&Req) -> Resp + Send + Sync + 'static) {
        self.st.lock().unwrap().token = Some(Arc::new(h));
    }

    /// "scope|Authorization" and "METHOD path|Authorization|Accept".
    pub fn requests(&self) -> (Vec<String>, Vec<String>) {
        let s = self.st.lock().unwrap();
        (s.token_reqs.clone(), s.manifests.clone())
    }
}

/// `testRegistryClient`.
pub fn registry_client(hub: Option<&FakeRegistry>, ghcr: Option<&FakeRegistry>, token: &str) -> RegistryClient {
    registry_client_timeout(hub, ghcr, token, None)
}

pub fn registry_client_timeout(
    hub: Option<&FakeRegistry>,
    ghcr: Option<&FakeRegistry>,
    token: &str,
    timeout: Option<Duration>,
) -> RegistryClient {
    let mut ep = RegistryEndpoints { hub_auth: String::new(), hub_registry: String::new(), ghcr: String::new() };
    if let Some(h) = hub {
        ep.hub_auth = format!("{}/token", h.url);
        ep.hub_registry = h.url.clone();
    }
    if let Some(g) = ghcr {
        ep.ghcr = g.url.clone();
    }
    let tok: Option<TokenFn> = if token.is_empty() {
        None
    } else {
        let t = token.to_string();
        Some(Arc::new(move || t.clone()))
    };
    let t = super::super::transport::ReqwestTransport::unpooled(timeout.unwrap_or(Duration::from_secs(20)));
    let transport = Some(Arc::new(t) as Arc<dyn super::super::transport::Transport>);
    RegistryClient::new(ep, tok, false, transport).unwrap()
}

/// `roundTripFunc`: a transport which a test makes fail as it likes.
pub struct FnTransport<F>(pub F);

impl<F> super::super::transport::Transport for FnTransport<F>
where
    F: Fn(
            &super::super::transport::HttpRequest,
        ) -> Result<super::super::transport::HttpResponse, super::super::transport::TransportError>
        + Send
        + Sync,
{
    fn round_trip(
        &self,
        req: &super::super::transport::HttpRequest,
    ) -> Result<super::super::transport::HttpResponse, super::super::transport::TransportError> {
        (self.0)(req)
    }
}

/// A notify function which collects what it is given.
pub fn collector() -> (Arc<Mutex<Vec<String>>>, crate::session::Notify) {
    let v: Arc<Mutex<Vec<String>>> = Arc::default();
    let v2 = v.clone();
    (v, Arc::new(move |m: &str| v2.lock().unwrap().push(m.to_string())))
}

/// An environment of the given variables, as `func(string) string`.
pub fn env(kv: &[(&str, &str)]) -> super::super::auth::Getenv {
    let m: HashMap<String, String> = kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Arc::new(move |k: &str| m.get(k).cloned().unwrap_or_default())
}
