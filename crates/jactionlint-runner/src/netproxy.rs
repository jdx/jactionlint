//! The HTTP proxy of `--net=proxy` (`internal/runner/netproxy.go`). It lets CONNECT and plain HTTP requests through
//! to the allowed hosts, logs every host, and refuses the rest. It is the only thing the sandbox lets a step connect
//! to (besides the cache service), so a tool that ignores HTTP_PROXY fails instead of reaching the network.
//!
//! v2 serves it with net/http. Here it is a small HTTP/1.1 server on std::net with a thread per connection, because
//! a tunnel needs the raw connection; plain requests are forwarded with reqwest, to addresses checked beforehand.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::fetch::{error_text, os_text};

/// `builtinHosts` are the hosts a workflow needs most: GitHub and the package registries of the common ecosystems.
pub const BUILTIN_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "*.githubusercontent.com",
    "*.github.com",
    "ghcr.io",
    "*.pkg.github.com",
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "nodejs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "static.rust-lang.org",
    "proxy.golang.org",
    "sum.golang.org",
    "go.dev",
    "dl.google.com",
    "storage.googleapis.com",
    "rubygems.org",
    "index.rubygems.org",
    "repo.maven.apache.org",
    "repo1.maven.org",
    "plugins.gradle.org",
    "services.gradle.org",
    "mise.jdx.dev",
    "mise-versions.jdx.dev",
];

/// `ReadHeaderTimeout` of the server.
const READ_HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// The timeout of the dialer.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);
/// `http.DefaultMaxHeaderBytes`.
const MAX_HEADER_BYTES: usize = 1 << 20;

/// The headers that are not forwarded.
const HOP_HEADERS: &[&str] =
    &["proxy-connection", "proxy-authorization", "connection", "keep-alive", "te", "trailer", "upgrade"];

/// `Proxy`.
pub struct Proxy {
    inner: Arc<Inner>,
    addr: SocketAddr,
    accept: Mutex<Option<JoinHandle<()>>>,
}

struct Inner {
    allow: Vec<String>,
    /// Hosts named by the user, which may be on a private network.
    explicit: HashSet<String>,
    learn: bool,
    hosts: Mutex<Hosts>,
    closed: AtomicBool,
    conns: Mutex<HashMap<u64, Conn>>,
    next_id: AtomicU64,
}

#[derive(Default)]
struct Hosts {
    seen: BTreeSet<String>,
    denied: BTreeSet<String>,
}

/// A connection between requests (idle) or in one, which `close` shuts down when it is idle, as `Server.Shutdown`.
struct Conn {
    stream: TcpStream,
    idle: bool,
}

/// `StartProxy` listens on a loopback port. With learn, nothing is refused and the contacted hosts are collected.
pub fn start_proxy<S: AsRef<str>>(extra: &[S], learn: bool) -> io::Result<Proxy> {
    let ln = TcpListener::bind("127.0.0.1:0")?;
    let addr = ln.local_addr()?;
    let mut allow: Vec<String> = BUILTIN_HOSTS.iter().map(|h| h.to_string()).collect();
    let mut explicit = HashSet::new();
    for h in extra {
        let h = h.as_ref().trim().to_lowercase();
        if !h.is_empty() {
            allow.push(h.clone());
            explicit.insert(h);
        }
    }
    let inner = Arc::new(Inner {
        allow,
        explicit,
        learn,
        hosts: Mutex::new(Hosts::default()),
        closed: AtomicBool::new(false),
        conns: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(0),
    });
    let srv = inner.clone();
    let accept = std::thread::Builder::new().name("jactionlint-proxy".into()).spawn(move || {
        for s in ln.incoming() {
            if srv.closed.load(Ordering::SeqCst) {
                return;
            }
            let Ok(s) = s else { continue };
            let srv = srv.clone();
            let _ = std::thread::Builder::new().name("jactionlint-proxy-conn".into()).spawn(move || srv.serve(s));
        }
    })?;
    Ok(Proxy { inner, addr, accept: Mutex::new(Some(accept)) })
}

/// `hostMatches`: a pattern `*.example.com` matches the hosts under example.com, not example.com itself; any other
/// pattern matches only itself.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(rest) => host.ends_with(&format!(".{rest}")),
        None => pattern == host,
    }
}

impl Proxy {
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// `Close`: stops listening, closes the idle connections and waits up to a second for the requests in flight.
    /// Tunnels are left to end on their own, as `Server.Shutdown` leaves hijacked connections.
    pub fn close(&self) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1)); // wakes the accept loop
        if let Some(h) = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            let busy = {
                let conns = self.inner.conns.lock().unwrap_or_else(|e| e.into_inner());
                for c in conns.values().filter(|c| c.idle) {
                    let _ = c.stream.shutdown(Shutdown::Both);
                }
                conns.values().any(|c| !c.idle)
            };
            if !busy || Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `Env` returns the variables that send a step's traffic to the proxy.
    pub fn env(&self) -> BTreeMap<String, String> {
        let u = self.url();
        let no = "127.0.0.1,localhost,::1";
        let mut m = BTreeMap::new();
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"] {
            m.insert(k.to_string(), u.clone());
        }
        m.insert("NO_PROXY".to_string(), no.to_string());
        m.insert("no_proxy".to_string(), no.to_string());
        m.insert("NODE_USE_ENV_PROXY".to_string(), "1".to_string()); // Node.js 24 honours the proxy variables only when asked
        m
    }

    /// `Hosts` returns the hosts that steps contacted, sorted.
    pub fn hosts(&self) -> Vec<String> {
        self.inner.hosts.lock().unwrap_or_else(|e| e.into_inner()).seen.iter().cloned().collect()
    }

    /// `Denied` returns the hosts that were refused, sorted.
    pub fn denied(&self) -> Vec<String> {
        self.inner.hosts.lock().unwrap_or_else(|e| e.into_inner()).denied.iter().cloned().collect()
    }

    /// `allowed`: whether the host may be contacted; it is recorded as seen, and as denied when it may not.
    pub fn allowed(&self, host: &str) -> bool {
        self.inner.allowed(host)
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.close();
    }
}

/// `ip.IsLoopback() || ip.IsPrivate() || ip.IsLinkLocalUnicast() || ip.IsLinkLocalMulticast() || ip.IsUnspecified()
/// || ip.IsMulticast()` of Go, where an IPv4 address mapped into IPv6 is the IPv4 address.
fn refused_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_loopback()
                || o[0] == 10
                || (o[0] == 172 && o[1] & 0xf0 == 16)
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 224 && o[1] == 0 && o[2] == 0)
                || a == Ipv4Addr::UNSPECIFIED
                || a.is_multicast()
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            a.is_loopback()
                || s[0] & 0xfe00 == 0xfc00
                || s[0] & 0xffc0 == 0xfe80
                || (s[0] & 0xff0f == 0xff02)
                || a == Ipv6Addr::UNSPECIFIED
                || a.is_multicast()
        }
    }
}

/// `net.SplitHostPort`.
fn split_host_port(hostport: &str) -> Result<(String, String), String> {
    let missing = || format!("address {hostport}: missing port in address");
    let too_many = || format!("address {hostport}: too many colons in address");
    let i = hostport.rfind(':').ok_or_else(missing)?;
    let (host, port) = (&hostport[..i], &hostport[i + 1..]);
    if let Some(rest) = host.strip_prefix('[') {
        let Some(h) = rest.strip_suffix(']') else {
            return Err(format!("address {hostport}: missing ']' in address"));
        };
        if h.contains(['[', ']']) {
            return Err(format!("address {hostport}: unexpected '[' in address"));
        }
        return Ok((h.to_string(), port.to_string()));
    }
    if host.contains(':') {
        return Err(too_many());
    }
    if host.contains(['[', ']']) || port.contains(['[', ']']) {
        return Err(format!("address {hostport}: unexpected '[' in address"));
    }
    Ok((host.to_string(), port.to_string()))
}

fn parse_port(port: &str) -> Option<u16> {
    match port {
        "http" => Some(80),
        "https" => Some(443),
        p => p.parse().ok(),
    }
}

/// A request read from the client.
struct Request {
    method: String,
    target: String,
    /// HTTP/1.1 or later.
    http11: bool,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn has_token(&self, name: &str, token: &str) -> bool {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .any(|(_, v)| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
    }

    /// Whether the connection stays open after the response.
    fn keep_alive(&self) -> bool {
        if self.has_token("connection", "close") {
            return false;
        }
        self.http11 || self.has_token("connection", "keep-alive")
    }
}

enum ReadError {
    /// The connection ended or failed: nothing to answer.
    Gone,
    /// A malformed request: 400, or another status, and the connection is closed.
    Bad(u16, &'static str),
}

impl From<io::Error> for ReadError {
    fn from(_: io::Error) -> ReadError {
        ReadError::Gone
    }
}

/// Reads a line ending in LF, with the CR dropped, counting against the limit of the header.
fn read_line(r: &mut impl BufRead, budget: &mut usize) -> Result<String, ReadError> {
    let mut line = Vec::new();
    let n = r.take(*budget as u64 + 1).read_until(b'\n', &mut line)?;
    if n == 0 {
        return Err(ReadError::Gone);
    }
    if n > *budget {
        return Err(ReadError::Bad(431, "Request Header Fields Too Large"));
    }
    *budget -= n;
    if line.last() != Some(&b'\n') {
        return Err(ReadError::Gone);
    }
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| ReadError::Bad(400, "Bad Request"))
}

fn read_request(r: &mut BufReader<TcpStream>) -> Result<Request, ReadError> {
    let mut budget = MAX_HEADER_BYTES + 4096;
    let line = read_line(r, &mut budget)?;
    let mut parts = line.splitn(3, ' ');
    let (Some(method), Some(target), Some(proto)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ReadError::Bad(400, "Bad Request"));
    };
    let http11 = match proto {
        "HTTP/1.1" => true,
        "HTTP/1.0" => false,
        p if p.starts_with("HTTP/1.") => true,
        _ => return Err(ReadError::Bad(505, "HTTP Version Not Supported")),
    };
    if method.is_empty() || target.is_empty() {
        return Err(ReadError::Bad(400, "Bad Request"));
    }
    let mut headers = Vec::new();
    loop {
        let l = read_line(r, &mut budget)?;
        if l.is_empty() {
            break;
        }
        let Some((k, v)) = l.split_once(':') else {
            return Err(ReadError::Bad(400, "Bad Request"));
        };
        if k.is_empty() || k.contains([' ', '\t']) {
            return Err(ReadError::Bad(400, "Bad Request"));
        }
        headers.push((k.to_string(), v.trim().to_string()));
    }
    Ok(Request { method: method.to_string(), target: target.to_string(), http11, headers })
}

/// `http.Error`: a plain text answer.
fn write_error(w: &mut impl Write, code: u16, msg: &str) -> io::Result<()> {
    let body = format!("{msg}\n");
    write!(
        w,
        "HTTP/1.1 {code} {}\r\nContent-Type: text/plain; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\n\r\n{body}",
        reason(code),
        body.len()
    )?;
    w.flush()
}

fn reason(code: u16) -> &'static str {
    reqwest::StatusCode::from_u16(code).ok().and_then(|s| s.canonical_reason()).unwrap_or("")
}

impl Inner {
    fn allowed(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host).to_lowercase();
        let mut hosts = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        hosts.seen.insert(host.clone());
        if self.learn {
            return true;
        }
        if self.allow.iter().any(|p| host_matches(p, &host)) {
            return true;
        }
        hosts.denied.insert(host);
        false
    }

    /// The addresses the dialer may connect to for a host: all of them when the user named the host, otherwise
    /// none on this machine or on a private network, whatever name led to them (`dialer`): a name that resolves to
    /// 127.0.0.1 or to a cloud metadata address must not turn the proxy into a way to reach local services.
    fn addresses(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let addrs: Vec<SocketAddr> =
            (host, port).to_socket_addrs().map_err(|e| format!("dial tcp: lookup {host}: {}", os_text(&e)))?.collect();
        if self.explicit.contains(&host.to_lowercase()) {
            return Ok(addrs);
        }
        let (ok, refused): (Vec<SocketAddr>, Vec<SocketAddr>) = addrs.into_iter().partition(|a| !refused_ip(a.ip()));
        if ok.is_empty() {
            return Err(match refused.first() {
                Some(a) => format!("dial tcp {a}: {} is an address of this machine or of a private network", a.ip()),
                None => format!("dial tcp: lookup {host}: no such host"),
            });
        }
        Ok(ok)
    }

    fn dial(&self, hostport: &str) -> Result<TcpStream, String> {
        let (h, p) = split_host_port(hostport).map_err(|e| format!("dial tcp: {e}"))?;
        let port = parse_port(&p).ok_or_else(|| format!("dial tcp: lookup tcp/{p}: unknown port"))?;
        let mut first = None;
        for a in self.addresses(&h, port)? {
            match TcpStream::connect_timeout(&a, DIAL_TIMEOUT) {
                Ok(s) => return Ok(s),
                Err(e) => {
                    first.get_or_insert(format!("dial tcp {a}: connect: {}", os_text(&e)));
                }
            }
        }
        Err(first.unwrap_or_else(|| format!("dial tcp: lookup {h}: no such host")))
    }

    fn set_idle(&self, id: u64, idle: bool) {
        if let Some(c) = self.conns.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) {
            c.idle = idle;
        }
    }

    fn serve(self: Arc<Inner>, stream: TcpStream) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let Ok(track) = stream.try_clone() else { return };
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Conn { stream: track, idle: true });
        self.serve_conn(id, stream);
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }

    fn serve_conn(&self, id: u64, stream: TcpStream) {
        let Ok(rd) = stream.try_clone() else { return };
        let mut r = BufReader::new(rd);
        let mut w = stream;
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return;
            }
            // idle until the first byte of a request, then the header timeout
            let _ = w.set_read_timeout(None);
            match r.fill_buf() {
                Ok([]) | Err(_) => return,
                Ok(_) => {}
            }
            self.set_idle(id, false);
            let _ = w.set_read_timeout(Some(READ_HEADER_TIMEOUT));
            let req = match read_request(&mut r) {
                Ok(req) => req,
                Err(ReadError::Gone) => return,
                Err(ReadError::Bad(code, text)) => {
                    let _ = write!(
                        w,
                        "HTTP/1.1 {code} {text}\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n{code} {text}"
                    );
                    return;
                }
            };
            let _ = w.set_read_timeout(None);
            let keep = if req.method == "CONNECT" {
                match self.connect(&req, &mut w) {
                    Some(up) => {
                        self.conns.lock().unwrap_or_else(|e| e.into_inner()).remove(&id); // hijacked
                        tunnel(r, w, up);
                        return;
                    }
                    None => req.keep_alive(),
                }
            } else {
                self.forward(req, &mut r, &mut w)
            };
            if !keep {
                return;
            }
            self.set_idle(id, true);
        }
    }

    /// The checks of a CONNECT: the answer when it is refused, or the connection to the target.
    fn connect(&self, req: &Request, w: &mut TcpStream) -> Option<TcpStream> {
        let Ok((host, _)) = split_host_port(&req.target) else {
            let _ = write_error(w, 400, "bad CONNECT target");
            return None;
        };
        if !self.allowed(&host) {
            let _ = write_error(w, 403, &denied_message(&host));
            return None;
        }
        match self.dial(&req.target) {
            Ok(up) => {
                if w.write_all(b"HTTP/1.1 200 OK\r\n\r\n").and_then(|_| w.flush()).is_err() {
                    return None;
                }
                Some(up)
            }
            Err(e) => {
                let _ = write_error(w, 502, &e);
                None
            }
        }
    }

    /// Forwards a plain HTTP request, and says whether the connection stays open.
    fn forward(&self, req: Request, r: &mut BufReader<TcpStream>, w: &mut TcpStream) -> bool {
        let has_body =
            req.header("transfer-encoding").is_some() || req.header("content-length").is_some_and(|v| v.trim() != "0");
        let keep = req.keep_alive() && !has_body;
        let url = match reqwest::Url::parse(&req.target) {
            Ok(u) => u,
            Err(_) => {
                let _ = write_error(w, 400, "jactionlint: this is a proxy; request an absolute URL");
                return keep;
            }
        };
        // Hostname: without the brackets of an IPv6 address
        let h = url.host_str().unwrap_or("");
        let host = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')).unwrap_or(h).to_string();
        if !self.allowed(&host) {
            let _ = write_error(w, 403, &denied_message(&host));
            return keep;
        }
        match self.round_trip(&req, &url, &host, r, w) {
            Ok(k) => k && req.keep_alive(),
            Err(e) => {
                let _ = write_error(w, 502, &e);
                false
            }
        }
    }

    /// Sends the request to the target with reqwest, pinned to the addresses that the dialer rules let through, and
    /// copies the answer back. An error before anything was written back is the error; after, the connection is
    /// closed (false).
    fn round_trip(
        &self,
        req: &Request,
        url: &reqwest::Url,
        host: &str,
        r: &mut BufReader<TcpStream>,
        w: &mut TcpStream,
    ) -> Result<bool, String> {
        let port = url.port_or_known_default().unwrap_or(80);
        let mut b = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(DIAL_TIMEOUT)
            .timeout(None);
        match host.parse::<IpAddr>() {
            Ok(ip) => {
                if !self.explicit.contains(&host.to_lowercase()) && refused_ip(ip) {
                    return Err(format!(
                        "dial tcp {}: {ip} is an address of this machine or of a private network",
                        SocketAddr::new(ip, port)
                    ));
                }
            }
            Err(_) => b = b.resolve_to_addrs(host, &self.addresses(host, port)?),
        }
        let client = b.build().map_err(|e| error_text(&e))?;
        let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
        let mut rb = client.request(method, url.clone());
        let listed: Vec<String> = req
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("connection"))
            .flat_map(|(_, v)| v.split(',').map(|t| t.trim().to_lowercase()))
            .collect();
        let mut expect_continue = false;
        for (k, v) in &req.headers {
            let lk = k.to_lowercase();
            if HOP_HEADERS.contains(&lk.as_str())
                || listed.contains(&lk)
                || matches!(lk.as_str(), "host" | "content-length" | "transfer-encoding")
            {
                continue;
            }
            if lk == "expect" && v.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
                continue;
            }
            rb = rb.header(k.as_str(), v.as_str());
        }
        if expect_continue && req.http11 {
            let _ = w.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        // the body of the request, read from the client while reqwest sends it
        let shared =
            Arc::new(Mutex::new(std::mem::replace(r, BufReader::new(w.try_clone().map_err(|e| e.to_string())?))));
        let chunked = req.header("transfer-encoding").is_some_and(|v| v.to_lowercase().contains("chunked"));
        let sized = req.header("content-length").and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n > 0);
        if chunked {
            rb = rb.body(reqwest::blocking::Body::new(ChunkedBody { r: shared.clone(), left: 0, done: false }));
        } else if let Some(n) = sized {
            rb = rb.body(reqwest::blocking::Body::sized(SizedBody { r: shared.clone(), left: n }, n));
        }
        // the target may answer before it has read the whole body: then the connection cannot be reused
        let with_body = chunked || sized.is_some();
        let result = rb.send();
        // the reader goes back to the connection, unless reqwest still holds the body
        let back = match Arc::try_unwrap(shared) {
            Ok(m) => Some(m.into_inner().unwrap_or_else(|e| e.into_inner())),
            Err(_) => None,
        };
        let back_ok = back.is_some();
        if let Some(b) = back {
            *r = b;
        }
        let mut resp = result.map_err(|e| error_text(&e))?;
        let status = resp.status();
        let mut head = format!("HTTP/1.1 {} {}\r\n", status.as_u16(), status.canonical_reason().unwrap_or(""));
        let mut length: Option<u64> = None;
        for (k, v) in resp.headers() {
            let lk = k.as_str();
            if HOP_HEADERS.contains(&lk) || lk == "transfer-encoding" {
                continue;
            }
            if lk == "content-length" {
                length = v.to_str().ok().and_then(|s| s.trim().parse().ok());
            }
            head.push_str(k.as_str());
            head.push_str(": ");
            head.push_str(&String::from_utf8_lossy(v.as_bytes()));
            head.push_str("\r\n");
        }
        let no_body = req.method == "HEAD" || status.is_informational() || status == 204 || status == 304;
        let chunk_out = !no_body && length.is_none() && req.http11;
        let close_after = !no_body && length.is_none() && !req.http11;
        if chunk_out {
            head.push_str("Transfer-Encoding: chunked\r\n");
        }
        let close = close_after || !back_ok || with_body;
        if close {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        if send_response(w, &head, &mut resp, no_body, chunk_out).is_err() {
            return Ok(false);
        }
        Ok(!close)
    }
}

/// Writes the answer of the target to the client, the body as it comes or in chunks.
fn send_response(
    w: &mut TcpStream,
    head: &str,
    resp: &mut reqwest::blocking::Response,
    no_body: bool,
    chunked: bool,
) -> io::Result<()> {
    w.write_all(head.as_bytes())?;
    if no_body {
        return w.flush();
    }
    if chunked {
        let mut buf = vec![0u8; 32 << 10];
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            write!(w, "{n:x}\r\n")?;
            w.write_all(&buf[..n])?;
            w.write_all(b"\r\n")?;
        }
        w.write_all(b"0\r\n\r\n")?;
    } else {
        io::copy(resp, w)?;
    }
    w.flush()
}

fn denied_message(host: &str) -> String {
    format!("jactionlint: {host} is not on the allow-list of --net=proxy (add it with --allow-net {host})")
}

/// Copies both ways until one side ends (the hijacked connection of v2).
fn tunnel(r: BufReader<TcpStream>, mut down: TcpStream, up: TcpStream) {
    let Ok(mut up_w) = up.try_clone() else { return };
    let pending = r.buffer().to_vec();
    let mut down_r = r.into_inner();
    let up_close = up.try_clone();
    let t = std::thread::spawn(move || {
        if up_w.write_all(&pending).is_ok() {
            let _ = io::copy(&mut down_r, &mut up_w);
        }
        if let Ok(u) = up_close {
            let _ = u.shutdown(Shutdown::Both);
        }
    });
    let mut up_r = up;
    let _ = io::copy(&mut up_r, &mut down);
    let _ = down.shutdown(Shutdown::Both);
    let _ = t.join();
}

/// A body of `Content-Length` bytes read from the client.
struct SizedBody {
    r: Arc<Mutex<BufReader<TcpStream>>>,
    left: u64,
}

impl Read for SizedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.r.lock().unwrap_or_else(|e| e.into_inner()).read(&mut buf[..want])?;
        if n == 0 {
            return Err(crate::archive::unexpected_eof());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// A chunked body read from the client, decoded.
struct ChunkedBody {
    r: Arc<Mutex<BufReader<TcpStream>>>,
    left: u64,
    done: bool,
}

impl Read for ChunkedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        let mut r = self.r.lock().unwrap_or_else(|e| e.into_inner());
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed chunked encoding");
        if self.left == 0 {
            let mut budget = 4096;
            let line = read_line(&mut *r, &mut budget).map_err(|_| bad())?;
            let size = line.split(';').next().unwrap_or("").trim();
            self.left = u64::from_str_radix(size, 16).map_err(|_| bad())?;
            if self.left == 0 {
                // trailers, then the empty line
                loop {
                    let mut budget = 4096;
                    if read_line(&mut *r, &mut budget).map_err(|_| bad())?.is_empty() {
                        break;
                    }
                }
                self.done = true;
                return Ok(0);
            }
        }
        let want = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = r.read(&mut buf[..want])?;
        if n == 0 {
            return Err(crate::archive::unexpected_eof());
        }
        self.left -= n as u64;
        if self.left == 0 {
            let mut budget = 16;
            if !read_line(&mut *r, &mut budget).map_err(|_| bad())?.is_empty() {
                return Err(bad());
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests;
