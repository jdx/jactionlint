//! What the clients need of `net/http`: one request and its whole answer, with Go's redirect policy, and a
//! cancellation of the run which ends the wait for an answer at once (`http.NewRequestWithContext`).

use std::error::Error as StdError;
use std::io::Read;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use jactionlint_core::gofmt::go_quote;

use super::util::{POLL_INTERVAL, Url, same_origin};
use crate::client::Ctx;
use crate::error::NetFailure;

/// A request.
#[derive(Clone, Debug)]
pub(crate) struct HttpRequest {
    /// "GET", "HEAD" or "POST".
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// At most this many bytes of the answer are read, plus one to tell that it was longer (`io.LimitReader`).
    pub max_body: usize,
}

impl HttpRequest {
    pub fn new(method: &'static str, url: impl Into<String>, max_body: usize) -> HttpRequest {
        HttpRequest { method, url: url.into(), headers: Vec::new(), body: None, max_body }
    }

    /// `req.Header.Set`.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.into()));
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.as_str())
    }

    /// `strings.Title(method)` as the `Op` of a `url.Error`: "Get", "Head", "Post".
    pub fn op(&self) -> String {
        let m = self.method.to_ascii_lowercase();
        let mut c = m.chars();
        c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
    }
}

/// An answer, read up to the limit of the request.
#[derive(Clone, Debug, Default)]
pub(crate) struct HttpResponse {
    pub status: u16,
    /// The names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The URL of the request which was answered, after the redirects.
    pub url: String,
}

impl HttpResponse {
    /// `res.Header.Get`: the first value, "" when there is none.
    pub fn header(&self, name: &str) -> &str {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(n, _)| *n == name).map_or("", |(_, v)| v.as_str())
    }
}

/// A request which got no answer (`*url.Error`). Its text is `Op "URL": cause`, as in Go.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TransportError {
    /// `Get "https://...": dial tcp ...: connection refused`.
    pub text: String,
    /// The text without the operation and the URL (`url.Error.Err`).
    pub cause: String,
    pub net: NetFailure,
    /// The run was cancelled (`context.Canceled`).
    pub canceled: bool,
    /// `retryableTransport`: a timeout or a connection which was cut may work when repeated.
    pub retryable: bool,
}

impl TransportError {
    pub fn new(req: &HttpRequest, url: &str, cause: impl Into<String>, net: NetFailure, retryable: bool) -> Self {
        let cause = cause.into();
        TransportError {
            text: format!("{} {}: {}", req.op(), go_quote(url), cause),
            cause,
            net,
            canceled: false,
            retryable,
        }
    }

    pub fn canceled(req: &HttpRequest) -> Self {
        TransportError {
            canceled: true,
            ..TransportError::new(req, &req.url, "context canceled", NetFailure::Other, false)
        }
    }
}

/// `http.Client.Do` with the whole body read: the network, or a fake of the tests.
pub(crate) trait Transport: Send + Sync {
    fn round_trip(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// Sends the request on a thread of its own and waits for the answer while the run is not cancelled, so that an
/// interrupted run does not wait for the timeout of a request.
pub(crate) fn send(t: &Arc<dyn Transport>, ctx: &Ctx, req: HttpRequest) -> Result<HttpResponse, TransportError> {
    if ctx.err().is_some() {
        return Err(TransportError::canceled(&req));
    }
    let (tx, rx) = mpsc::channel();
    let t2 = t.clone();
    let r2 = req.clone();
    std::thread::spawn(move || {
        let _ = tx.send(t2.round_trip(&r2));
    });
    loop {
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(r) => return r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if ctx.err().is_some() {
                    return Err(TransportError::canceled(&req));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(TransportError::new(&req, &req.url, "the request failed", NetFailure::Other, false));
            }
        }
    }
}

/// The transport of the network: reqwest with Go's policy of redirects (`authRedirectPolicy`), which is applied
/// here because reqwest does not show the headers of the request to its policy.
pub(crate) struct ReqwestTransport {
    hc: reqwest::blocking::Client,
}

/// How many redirects are followed (Go's default policy).
const MAX_REDIRECTS: usize = 10;

impl ReqwestTransport {
    /// `timeout` bounds a request (`http.Client.Timeout`). `no_proxy` is for an API on the loopback address, which
    /// Go never sends through the proxy of the environment.
    pub fn new(timeout: Duration, no_proxy: bool) -> Result<ReqwestTransport, String> {
        let mut b = reqwest::blocking::Client::builder().timeout(timeout).redirect(reqwest::redirect::Policy::none());
        if no_proxy {
            b = b.no_proxy();
        }
        let hc = b.build().map_err(|e| chain(&e))?;
        Ok(ReqwestTransport { hc })
    }

    /// The transport of the tests: no idle connections are kept, so that every connection to a fake server ends with
    /// its request. tiny_http serves a connection with a thread of a pool for as long as it is open, and a burst of
    /// new connections can leave one queued behind connections which a client keeps open.
    #[cfg(test)]
    pub fn unpooled(timeout: Duration) -> ReqwestTransport {
        let b = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .pool_max_idle_per_host(0);
        ReqwestTransport { hc: b.build().unwrap() }
    }

    fn once(&self, req: &HttpRequest, url: &str) -> Result<reqwest::blocking::Response, TransportError> {
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut rb = self.hc.request(method, url);
        for (n, v) in &req.headers {
            rb = rb.header(n.as_str(), v.as_str());
        }
        if let Some(b) = &req.body {
            rb = rb.body(b.clone());
        }
        rb.send().map_err(|e| classify(req, url, &e))
    }
}

impl Transport for ReqwestTransport {
    fn round_trip(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut cur = req.clone();
        let first = Url::parse(&req.url);
        let mut via = 0;
        loop {
            let url = cur.url.clone();
            let resp = self.once(&cur, &url)?;
            let status = resp.status().as_u16();
            let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                let next = reqwest::Url::parse(&url).and_then(|b| b.join(&loc)).map(|u| u.to_string());
                let Ok(next) = next else {
                    return Err(TransportError::new(
                        &cur,
                        &url,
                        format!("failed to parse Location header {}", go_quote(&loc)),
                        NetFailure::Other,
                        false,
                    ));
                };
                via += 1;
                if via > MAX_REDIRECTS {
                    return Err(TransportError::new(
                        &cur,
                        &next,
                        "stopped after 10 redirects",
                        NetFailure::Other,
                        false,
                    ));
                }
                let nu = Url::parse(&next);
                let cross = match (&first, &nu) {
                    (Some(a), Some(b)) => !same_origin(a, b),
                    _ => true,
                };
                if cross {
                    if !req.header("Authorization").is_empty() {
                        let host = nu.map(|u| u.host).unwrap_or_default();
                        return Err(TransportError::new(
                            &cur,
                            &next,
                            format!(
                                "refusing to follow a redirect of an authenticated request to another host ({host})"
                            ),
                            NetFailure::Other,
                            false,
                        ));
                    }
                    cur.headers.retain(|(n, _)| !n.eq_ignore_ascii_case("Authorization"));
                }
                // 301, 302 and 303 make every method but HEAD a GET without a body, as in Go
                if matches!(status, 301..=303) && cur.method != "GET" && cur.method != "HEAD" {
                    cur.method = "GET";
                    cur.body = None;
                }
                cur.url = next;
                continue;
            }
            let headers = resp
                .headers()
                .iter()
                .map(|(n, v)| (n.as_str().to_ascii_lowercase(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
                .collect();
            let mut body = Vec::new();
            if cur.method != "HEAD" {
                let limit = req.max_body as u64 + 1;
                if let Err(e) = resp.take(limit).read_to_end(&mut body) {
                    let net = if e.kind() == std::io::ErrorKind::TimedOut || chain(&e).contains("timed out") {
                        NetFailure::Timeout
                    } else {
                        NetFailure::Other
                    };
                    return Err(TransportError::new(&cur, &url, format!("could not read the answer: {e}"), net, true));
                }
            }
            return Ok(HttpResponse { status, headers, body, url });
        }
    }
}

/// The text of an error and its causes, `: ` between them, without the repetitions which reqwest and hyper make.
pub(crate) fn chain(e: &dyn StdError) -> String {
    let mut parts: Vec<String> = vec![e.to_string()];
    let mut cur = e.source();
    while let Some(s) = cur {
        let t = s.to_string();
        if !parts.iter().any(|p| p.contains(&t)) {
            parts.push(t);
        }
        cur = s.source();
    }
    parts.join(": ")
}

fn io_kind(e: &reqwest::Error) -> Option<std::io::ErrorKind> {
    let mut cur: Option<&dyn StdError> = e.source();
    while let Some(s) = cur {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            return Some(io.kind());
        }
        cur = s.source();
    }
    None
}

/// The kind of a failed request, as `classifyFailure` and `retryableTransport` tell it from Go's errors.
fn classify(req: &HttpRequest, url: &str, e: &reqwest::Error) -> TransportError {
    // reqwest names the URL in its own text: the cause is what follows
    let mut causes: Vec<String> = Vec::new();
    let mut cur = e.source();
    while let Some(s) = cur {
        let t = s.to_string();
        if !causes.iter().any(|p| p.contains(&t)) {
            causes.push(t);
        }
        cur = s.source();
    }
    let cause = if causes.is_empty() { e.to_string() } else { causes.join(": ") };
    let lower = cause.to_ascii_lowercase();
    let kind = io_kind(e);
    use std::io::ErrorKind as K;
    let (net, retryable) = if e.is_timeout() || kind == Some(K::TimedOut) {
        (NetFailure::Timeout, true)
    } else if kind == Some(K::ConnectionRefused) {
        (NetFailure::Refused, false)
    } else if e.is_dns() || lower.contains("dns error") || lower.contains("failed to lookup address") {
        (NetFailure::Dns, false)
    } else if matches!(kind, Some(K::ConnectionReset | K::ConnectionAborted | K::UnexpectedEof | K::BrokenPipe))
        || lower.contains("connection closed")
        || lower.contains("incomplete message")
        || lower.contains("connection reset")
    {
        (NetFailure::Other, true)
    } else {
        (NetFailure::Other, false)
    };
    TransportError::new(req, url, cause, net, retryable)
}
