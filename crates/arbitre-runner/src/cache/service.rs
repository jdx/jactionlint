//! The cache service of the runner (service.go): it listens on a loopback port and speaks both generations of the
//! protocol of @actions/cache, so that actions which cache (actions/cache, setup-*, Swatinem/rust-cache,
//! jdx/mise-action) work without changes.
//!
//! - v1 REST, under `<ACTIONS_CACHE_URL>_apis/artifactcache/` (libraries up to 3.x, and the fallback of the newer
//!   ones);
//! - v2 Twirp, `POST /twirp/github.actions.results.api.v1.CacheService/{CreateCacheEntry,FinalizeCacheEntryUpload,
//!   GetCacheEntryDownloadURL}`, whose upload goes to a "signed URL" with the three blob operations that the Azure
//!   SDK uses (Put Blob, Put Block, Put Block List) and whose download is a plain GET.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Request, Response, StatusCode};

use super::store::{CacheError, Entry, Pending, Store, blocks_dir, create_dirs, hex, random_suffix};
use super::time::format_http_date;

const TWIRP_PREFIX: &str = "/twirp/github.actions.results.api.v1.CacheService/";

/// What receives a line for every request (`Log`, for --debug).
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

struct Inner {
    store: Arc<Store>,
    /// The scopes a restore reads, in order: the current ref, then the default branch. Saves go to the first.
    scopes: Vec<String>,
    token: String,
    /// The key of the signatures of blob URLs. Not the token: every step has the token, and with it a step could
    /// sign the URL of any entry, past the scopes that a lookup checks. v2 signs with the token.
    sign_key: [u8; 32],
    origin: String,
    log: Mutex<Option<LogFn>>,
    /// The requests being served, which `close` waits for.
    active: (Mutex<usize>, Condvar),
    /// The bytes that the chunks of each v1 upload wrote, by ID: `[from, to)`. A commit needs all of them, since
    /// chunks come in any order and a missing one leaves a hole of zeros in a file of the right length. v2 checks
    /// only the length.
    received: Mutex<BTreeMap<i64, Vec<(u64, u64)>>>,
}

/// `Service`: the cache service. It stops when it is closed or dropped.
pub struct Service {
    inner: Arc<Inner>,
    server: Option<Arc<tiny_http::Server>>,
    addr: SocketAddr,
    accept: Option<JoinHandle<()>>,
}

impl Service {
    /// `NewService`: starts a service on 127.0.0.1 with a random port and a random token.
    pub fn new(store: Arc<Store>, scopes: Vec<String>) -> Result<Service, CacheError> {
        if scopes.is_empty() {
            return Err(CacheError::Other("no cache scope".to_string()));
        }
        let server = tiny_http::Server::http("127.0.0.1:0").map_err(|e| CacheError::Other(e.to_string()))?;
        let Some(addr) = server.server_addr().to_ip() else {
            return Err(CacheError::Other("the cache service has no TCP address".to_string()));
        };
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| CacheError::Other(e.to_string()))?;
        let mut sign_key = [0u8; 32];
        getrandom::fill(&mut sign_key).map_err(|e| CacheError::Other(e.to_string()))?;
        let inner = Arc::new(Inner {
            store,
            scopes,
            token: hex(&raw),
            sign_key,
            origin: format!("http://{addr}"),
            log: Mutex::new(None),
            active: (Mutex::new(0), Condvar::new()),
            received: Mutex::new(BTreeMap::new()),
        });
        let server = Arc::new(server);
        let accept = {
            let (inner, server) = (inner.clone(), server.clone());
            std::thread::Builder::new()
                .name("cache-service".to_string())
                .spawn(move || {
                    while let Ok(req) = server.recv() {
                        let inner = inner.clone();
                        *inner.active.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                        let spawned = std::thread::Builder::new().name("cache-request".to_string()).spawn({
                            let inner = inner.clone();
                            move || {
                                inner.serve(req);
                                inner.done();
                            }
                        });
                        if spawned.is_err() {
                            inner.done();
                        }
                    }
                })
                .map_err(CacheError::Io)?
        };
        Ok(Service { inner, server: Some(server), addr, accept: Some(accept) })
    }

    /// `Origin`: the base URL of the service, such as `http://127.0.0.1:41233` (no trailing slash).
    pub fn origin(&self) -> &str {
        &self.inner.origin
    }

    /// `Port`: the TCP port of the service.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `Token`: what the client sends as a bearer token (ACTIONS_RUNTIME_TOKEN).
    pub fn token(&self) -> &str {
        &self.inner.token
    }

    /// Sets what receives a line for every request (`Log`).
    pub fn set_log(&self, log: Option<LogFn>) {
        *self.inner.log.lock().unwrap_or_else(|e| e.into_inner()) = log;
    }

    /// `Env`: the variables that point a step at the service.
    pub fn env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("ACTIONS_CACHE_URL".to_string(), format!("{}/", self.inner.origin));
        env.insert("ACTIONS_RESULTS_URL".to_string(), format!("{}/", self.inner.origin));
        env.insert("ACTIONS_CACHE_SERVICE_V2".to_string(), "true".to_string());
        env.insert("ACTIONS_RUNTIME_TOKEN".to_string(), self.inner.token.clone());
        if self.inner.store.read_only {
            env.insert("ACTIONS_CACHE_MODE".to_string(), "read".to_string());
        }
        env
    }

    /// `Close`: stops the service. Requests being served get two seconds to finish.
    pub fn close(&mut self) {
        let Some(server) = self.server.take() else { return };
        server.unblock();
        if let Some(t) = self.accept.take() {
            let _ = t.join();
        }
        // The last reference: tiny_http stops listening, in a thread of its own. Wait for it, so that the port is
        // closed when this returns, as after Shutdown in Go.
        drop(server);
        for _ in 0..200 {
            match std::net::TcpStream::connect_timeout(&self.addr, Duration::from_millis(50)) {
                Ok(_) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let (lock, cv) = &self.inner.active;
        let mut n = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            n = cv.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    #[cfg(test)]
    pub(super) fn sign(&self, kind: &str, id: i64) -> String {
        self.inner.sign(kind, id)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.close();
    }
}

/// HMAC-SHA256 (RFC 2104).
pub(super) fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |b: u8| k.iter().map(|x| x ^ b).collect::<Vec<u8>>();
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(msg).finalize();
    Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize().into()
}

/// Compares in a time that does not depend on where the inputs differ (`subtle.ConstantTimeCompare`).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A request, read into the parts the handlers use.
struct Req {
    method: Method,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<Header>,
}

impl Req {
    fn header(&self, name: &'static str) -> &str {
        self.headers.iter().find(|h| h.field.equiv(name)).map_or("", |h| h.value.as_str())
    }

    /// `URL.Query().Get`: the first value of the parameter.
    fn query(&self, name: &str) -> &str {
        self.query.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v.as_str())
    }
}

/// The body of a request, which ends with an error when the connection ends before the `Content-Length` it declared,
/// as a body of net/http does (`io.ErrUnexpectedEOF`). tiny_http ends such a body as if it were complete, so a
/// truncated blob or chunk would be saved and acknowledged.
struct FullBody<'a> {
    r: &'a mut dyn Read,
    left: Option<u64>,
}

impl Read for FullBody<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.left == Some(0) {
            return Ok(0);
        }
        let n = self.r.read(buf)?;
        if let Some(left) = &mut self.left {
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF"));
            }
            *left = left.saturating_sub(n as u64);
        }
        Ok(n)
    }
}

/// An answer: the status, the headers and the body.
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Body,
}

enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// A file, at the position to start from, and how many bytes of it.
    File(fs::File, u64),
}

/// The value with the names of its objects in byte order, as Go encodes a map, whatever the order of serde_json's
/// objects is in this build.
fn sorted(v: &Json) -> Json {
    match v {
        Json::Object(m) => {
            let m: BTreeMap<&String, Json> = m.iter().map(|(k, v)| (k, sorted(v))).collect();
            Json::Object(m.into_iter().map(|(k, v)| (k.clone(), v)).collect())
        }
        Json::Array(a) => Json::Array(a.iter().map(sorted).collect()),
        v => v.clone(),
    }
}

/// `writeJSON`: the value as JSON (with a newline, as `json.Encoder` writes it).
fn json_answer(status: u16, v: &Json) -> Answer {
    let mut b = serde_json::to_vec(&sorted(v)).unwrap_or_default();
    b.push(b'\n');
    Answer { status, headers: vec![("Content-Type", "application/json".to_string())], body: Body::Bytes(b) }
}

/// `twirpError`: an error in the Twirp format. Clients parse every body as JSON and retry on text, so even errors
/// must be JSON.
fn twirp_error(status: u16, code: &str, msg: &str) -> Answer {
    json_answer(status, &json!({"code": code, "msg": msg}))
}

fn empty(status: u16) -> Answer {
    Answer { status, headers: Vec::new(), body: Body::Empty }
}

/// The value of a JSON number or of a string holding one, as `json.Number` takes both.
#[derive(Debug, Default)]
struct Number(Option<String>);

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Number, D::Error> {
        Ok(Number(match Json::deserialize(d)? {
            Json::Null => None,
            Json::Number(n) => Some(n.to_string()),
            Json::String(s) => Some(s),
            v => return Err(serde::de::Error::custom(format!("cannot unmarshal {v} into a number"))),
        }))
    }
}

/// The request of the Twirp methods. The JSON client names fields like the proto does (size_bytes, restore_keys);
/// camelCase is accepted too.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TwirpRequest {
    key: Option<String>,
    version: Option<String>,
    restore_keys: Option<Vec<String>>,
    #[serde(rename = "restoreKeys")]
    restore_keys2: Option<Vec<String>>,
    size_bytes: Number,
    #[serde(rename = "sizeBytes")]
    size_bytes2: Number,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct V1Reserve {
    key: Option<String>,
    version: Option<String>,
    #[serde(rename = "cacheSize")]
    _cache_size: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct V1Commit {
    size: i64,
}

/// Decodes the first JSON value of the body, as `json.NewDecoder(body).Decode` does.
fn decode_first<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, String> {
    let mut it = serde_json::Deserializer::from_slice(body).into_iter::<T>();
    match it.next() {
        Some(Ok(v)) => Ok(v),
        Some(Err(e)) => Err(e.to_string()),
        None => Err("EOF".to_string()),
    }
}

fn read_limited(r: &mut dyn Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    r.take(limit).read_to_end(&mut b)?;
    Ok(b)
}

impl Inner {
    fn lock_received(&self) -> std::sync::MutexGuard<'_, BTreeMap<i64, Vec<(u64, u64)>>> {
        self.received.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Why a v1 upload cannot be committed: a byte of its file that no chunk wrote.
    fn missing_chunk(&self, p: &Pending) -> Option<String> {
        let got = self.lock_received().get(&p.id).map_or(0, |r| covered(r));
        let len = fs::metadata(&p.path).ok()?.len();
        (got < len).then(|| format!("the upload of {} has no chunk for the bytes from {got}", p.key))
    }

    fn done(&self) {
        let (lock, cv) = &self.active;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        cv.notify_all();
    }

    fn logf(&self, line: &str) {
        if let Some(log) = self.log.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            log(line);
        }
    }

    fn sign(&self, kind: &str, id: i64) -> String {
        hex(&hmac_sha256(&self.sign_key, format!("{kind}/{id}").as_bytes()))
    }

    fn authorized(&self, r: &Req) -> bool {
        let want = format!("Bearer {}", self.token);
        constant_time_eq(r.header("Authorization").as_bytes(), want.as_bytes())
    }

    /// Serves one request and sends the answer.
    fn serve(&self, mut request: Request) {
        let (path, query) = parse_target(request.url());
        let r = Req { method: request.method().clone(), path, query, headers: request.headers().to_vec() };
        self.logf(&format!("cache service: {} {}", r.method, r.path));
        let declared = request.body_length();
        let answer = {
            let body = &mut FullBody { r: request.as_reader(), left: declared.map(|n| n as u64) };
            let body: &mut dyn Read = body;
            if r.path.starts_with("/twirp/") {
                self.twirp(&r, body)
            } else if r.path.starts_with("/_apis/artifactcache/") {
                self.v1(&r, body)
            } else if r.path.starts_with("/_blobs/") {
                self.blob(&r, body)
            } else {
                twirp_error(404, "bad_route", &format!("unknown route {}", r.path))
            }
        };
        let headers: Vec<Header> =
            answer.headers.iter().filter_map(|(k, v)| Header::from_bytes(k.as_bytes(), v.as_bytes()).ok()).collect();
        let status = StatusCode(answer.status);
        let _ = match answer.body {
            Body::Empty => request.respond(Response::new(status, headers, io::empty(), Some(0), None)),
            Body::Bytes(b) => {
                let n = b.len();
                request.respond(Response::new(status, headers, io::Cursor::new(b), Some(n), None))
            }
            Body::File(f, n) => request.respond(Response::new(status, headers, f.take(n), Some(n as usize), None)),
        };
    }

    // ---- v2: Twirp

    fn twirp(&self, r: &Req, body: &mut dyn Read) -> Answer {
        if !self.authorized(r) {
            return twirp_error(401, "unauthenticated", "the runtime token is missing or wrong");
        }
        if r.method != Method::Post || !r.path.starts_with(TWIRP_PREFIX) {
            return twirp_error(404, "bad_route", &format!("unknown route {}", r.path));
        }
        let body = match read_limited(body, 1 << 20) {
            Ok(b) => b,
            Err(e) => return twirp_error(400, "malformed", &e.to_string()),
        };
        let req: TwirpRequest = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return twirp_error(400, "malformed", &format!("invalid JSON: {e}")),
        };
        let key = req.key.clone().unwrap_or_default();
        let version = req.version.clone().unwrap_or_default();
        let ok_false = |msg: String| json_answer(200, &json!({"ok": false, "message": msg}));
        match &r.path[TWIRP_PREFIX.len()..] {
            "CreateCacheEntry" => match self.store.reserve(&self.scopes[0], &key, &version) {
                Err(e) => ok_false(e.to_string()),
                Ok(p) => {
                    let u = self.blob_url("up", p.id);
                    json_answer(200, &json!({"ok": true, "signed_upload_url": u, "signedUploadUrl": u}))
                }
            },
            "FinalizeCacheEntryUpload" => {
                let Some(pend) = self.store.find_pending(&self.scopes[0], &key, &version) else {
                    return ok_false("no upload in progress for this key".to_string());
                };
                // an upload that v1 chunks wrote needs all of them here too
                if self.lock_received().contains_key(&pend.id)
                    && let Some(msg) = self.missing_chunk(&pend)
                {
                    return ok_false(msg);
                }
                let mut size = -1;
                for n in [&req.size_bytes, &req.size_bytes2] {
                    // json.Number.Int64
                    if let Some(v) = n.0.as_deref().and_then(|s| s.parse::<i64>().ok())
                        && v > 0
                    {
                        size = v;
                    }
                }
                match self.store.commit(&pend, size) {
                    Err(e) => ok_false(e.to_string()),
                    Ok(e) => {
                        let id = e.id.to_string();
                        json_answer(200, &json!({"ok": true, "entry_id": id, "entryId": id}))
                    }
                }
            }
            "GetCacheEntryDownloadURL" => {
                let mut restore = req.restore_keys.unwrap_or_default();
                restore.extend(req.restore_keys2.unwrap_or_default());
                match self.store.lookup(&self.scopes, &key, &restore, &version) {
                    Err(e) => twirp_error(500, "internal", &e.to_string()),
                    Ok(None) => json_answer(200, &json!({"ok": false})),
                    Ok(Some(e)) => {
                        let u = self.blob_url("dl", e.id);
                        json_answer(
                            200,
                            &json!({"ok": true, "signed_download_url": u, "signedDownloadUrl": u,
                                "matched_key": e.key, "matchedKey": e.key}),
                        )
                    }
                }
            }
            _ => twirp_error(404, "bad_route", "unknown method"),
        }
    }

    /// `blobURL`: the "signed URL" of an upload or a download. The Azure SDK keeps the query string on every request,
    /// so the signature rides along; the path has the shape account/container/blob that the SDK expects of a
    /// loopback host.
    fn blob_url(&self, kind: &str, id: i64) -> String {
        format!("{}/_blobs/{kind}/{id}?sig={}", self.origin, self.sign(kind, id))
    }

    fn blob_target(&self, r: &Req) -> Option<(String, i64)> {
        let rest = &r.path["/_blobs/".len()..];
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 2 {
            return None;
        }
        let id = go_parse_int(parts[1])?;
        if !constant_time_eq(r.query("sig").as_bytes(), self.sign(parts[0], id).as_bytes()) {
            return None;
        }
        Some((parts[0].to_string(), id))
    }

    /// `blob`: the upload (Put Blob, Put Block, Put Block List) and the download (GET) of v2, and the archive of v1.
    fn blob(&self, r: &Req, body: &mut dyn Read) -> Answer {
        let Some((kind, id)) = self.blob_target(r) else {
            return twirp_error(403, "permission_denied", "bad signature");
        };
        match kind.as_str() {
            "dl" => {
                let Some(e) = self.entry_by_id(id) else {
                    return twirp_error(404, "not_found", "no such cache");
                };
                let Ok(f) = fs::File::open(self.store.path(&e)) else {
                    return twirp_error(404, "not_found", "the archive is gone");
                };
                serve_content(r, f, &e)
            }
            "up" => {
                let Some(p) = self.store.pending(id) else {
                    return twirp_error(404, "not_found", "no such upload");
                };
                if r.method != Method::Put {
                    return twirp_error(405, "bad_route", "only PUT");
                }
                put_blob(r, body, &p)
            }
            _ => twirp_error(404, "not_found", "unknown blob"),
        }
    }

    fn entry_by_id(&self, id: i64) -> Option<Entry> {
        self.store.list().ok()?.into_iter().find(|e| e.id == id)
    }

    // ---- v1: REST

    fn v1(&self, r: &Req, body: &mut dyn Read) -> Answer {
        if !self.authorized(r) {
            return twirp_error(401, "unauthenticated", "the runtime token is missing or wrong");
        }
        let res = &r.path["/_apis/artifactcache/".len()..];
        match (res, &r.method) {
            ("cache", Method::Get) => {
                let keys: Vec<String> = r.query("keys").split(',').map(str::to_string).collect();
                match self.store.lookup(&self.scopes, &keys[0], &keys[1..], r.query("version")) {
                    Err(e) => twirp_error(500, "internal", &e.to_string()),
                    Ok(None) => empty(204),
                    Ok(Some(e)) => json_answer(
                        200,
                        &json!({"cacheKey": e.key, "scope": e.scope, "archiveLocation": self.blob_url("dl", e.id)}),
                    ),
                }
            }
            // listing, used for diagnostics when debugging
            ("caches", Method::Get) => json_answer(200, &json!({"totalCount": 0, "artifactCaches": []})),
            ("caches", Method::Post) => {
                let req: V1Reserve =
                    match read_limited(body, 1 << 20).map_err(|e| e.to_string()).and_then(|b| decode_first(&b)) {
                        Ok(v) => v,
                        Err(e) => return twirp_error(400, "malformed", &e),
                    };
                let (key, version) = (req.key.unwrap_or_default(), req.version.unwrap_or_default());
                match self.store.reserve(&self.scopes[0], &key, &version) {
                    Err(e) => {
                        let code = if matches!(e, CacheError::ReadOnly) { 403 } else { 409 };
                        twirp_error(code, "already_exists", &e.to_string())
                    }
                    Ok(p) => json_answer(201, &json!({"cacheId": p.id})),
                }
            }
            (res, Method::Patch | Method::Post) if res.starts_with("caches/") => {
                let id = go_parse_int(&res["caches/".len()..]);
                // An upload of another scope is not this service's: another service may share the store, and the
                // token of this one must not change what that one saves. v2 finds the upload by its ID alone.
                let Some(p) = id.and_then(|id| self.store.pending(id)).filter(|p| p.scope == self.scopes[0]) else {
                    return twirp_error(404, "not_found", "no such upload");
                };
                if r.method == Method::Patch {
                    // chunks arrive concurrently and out of order: write at the offset of Content-Range
                    let Some((from, to)) = parse_content_range(r.header("Content-Range")) else {
                        return twirp_error(400, "malformed", "Content-Range");
                    };
                    let mut limited = body.take(chunk_len(from, to));
                    // The upload is one of v1 from its first chunk on, even one that fails. Only the chunks before
                    // one is recorded create the file: after that, a file that is gone was removed (`cache prune`
                    // deletes an upload left alone for an hour), and creating it again would leave zeros where the
                    // recorded chunks were.
                    let create = self.lock_received().entry(p.id).or_default().is_empty();
                    match write_body_at(&p.path, &mut limited, create, from as u64) {
                        Err(e) if !create && e.kind() == io::ErrorKind::NotFound => {
                            return twirp_error(404, "not_found", &format!("the upload of {} was removed", p.key));
                        }
                        Err(e) => return twirp_error(500, "internal", &e.to_string()),
                        Ok(n) => self.lock_received().entry(p.id).or_default().push((from as u64, from as u64 + n)),
                    }
                    return empty(204);
                }
                let size = read_limited(body, 1 << 20)
                    .ok()
                    .and_then(|b| decode_first::<V1Commit>(&b).ok())
                    .map_or(0, |c| c.size);
                if let Some(msg) = self.missing_chunk(&p) {
                    return twirp_error(400, "malformed", &msg);
                }
                if let Err(e) = self.store.commit(&p, size) {
                    return twirp_error(400, "malformed", &e.to_string());
                }
                self.lock_received().remove(&p.id);
                empty(204)
            }
            _ => twirp_error(404, "bad_route", &format!("unknown route {}", r.path)),
        }
    }
}

/// `azureHeaders`: what the Azure SDK expects in the answer to a blob operation.
fn azure_headers(r: &Req) -> Vec<(&'static str, String)> {
    vec![
        ("ETag", "\"0x8DC0000000000\"".to_string()),
        ("Last-Modified", format_http_date(SystemTime::now())),
        ("x-ms-request-id", "00000000-0000-0000-0000-000000000000".to_string()),
        ("x-ms-version", r.header("x-ms-version").to_string()),
        ("x-ms-request-server-encrypted", "true".to_string()),
    ]
}

/// `putBlob`: Put Blob, Put Block and Put Block List of the Azure blob API.
fn put_blob(r: &Req, body: &mut dyn Read, p: &Pending) -> Answer {
    let blocks = blocks_dir(&p.path);
    match r.query("comp") {
        // Put Blob: archives up to 128 MiB
        "" => {
            if r.header("x-ms-blob-type") != "BlockBlob" {
                return twirp_error(400, "malformed", "x-ms-blob-type must be BlockBlob");
            }
            if let Err(e) = write_body(&p.path, body, true, 0) {
                return twirp_error(500, "internal", &e.to_string());
            }
        }
        // Put Block: the parts of a larger archive, concurrently and in any order
        "block" => {
            let id = r.query("blockid");
            if id.is_empty() || id.len() > 256 {
                return twirp_error(400, "malformed", "blockid");
            }
            if let Err(e) = create_dirs(&blocks) {
                return twirp_error(500, "internal", &e.to_string());
            }
            if let Err(e) = write_body(&blocks.join(block_file(id)), body, true, 0) {
                return twirp_error(500, "internal", &e.to_string());
            }
        }
        // Put Block List: assemble the parts in the order given, in a file of its own that replaces the upload only
        // when every part is in it. v2 assembles in the upload itself, so a list with a missing block leaves a part
        // of the archive (or truncates a complete one) for the commit to save.
        "blocklist" => {
            let b = read_limited(body, 8 << 20).unwrap_or_default();
            let ids = match block_list(&String::from_utf8_lossy(&b)) {
                Ok(ids) => ids,
                Err(e) => return twirp_error(400, "malformed", &format!("block list: {e}")),
            };
            let mut tmp = p.path.as_os_str().to_owned();
            tmp.push(format!(".assembly-{}", random_suffix()));
            let tmp = PathBuf::from(tmp);
            if let Err(a) = assemble(&tmp, &blocks, &ids) {
                let _ = fs::remove_file(&tmp);
                return a;
            }
            if let Err(e) = fs::rename(&tmp, &p.path) {
                let _ = fs::remove_file(&tmp);
                return twirp_error(500, "internal", &e.to_string());
            }
            let _ = fs::remove_dir_all(&blocks);
        }
        other => return twirp_error(400, "malformed", &format!("unsupported blob operation {other}")),
    }
    Answer { status: 201, headers: azure_headers(r), body: Body::Empty }
}

/// Copies the blocks of the list, in order, to a new file.
fn assemble(path: &Path, blocks: &Path, ids: &[String]) -> Result<(), Answer> {
    let internal = |e: io::Error| twirp_error(500, "internal", &e.to_string());
    let mut out = open_write(path, true).map_err(internal)?;
    for id in ids {
        let Ok(mut part) = fs::File::open(blocks.join(block_file(id.trim()))) else {
            return Err(twirp_error(400, "malformed", &format!("InvalidBlockList: block {id} was not uploaded")));
        };
        io::copy(&mut part, &mut out).map_err(internal)?;
    }
    out.flush().map_err(internal)
}

/// How many bytes from the start the ranges `[from, to)` cover without a gap.
fn covered(ranges: &[(u64, u64)]) -> u64 {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut end = 0;
    for (from, to) in sorted {
        if from > end {
            break;
        }
        end = end.max(to);
    }
    end
}

fn open_write(path: &Path, truncate: bool) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.create(true).write(true).truncate(truncate);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// `writeBody`: writes the request body to a file at an offset. It returns how many bytes it wrote.
fn write_body(path: &Path, body: &mut dyn Read, truncate: bool, off: u64) -> io::Result<u64> {
    let mut f = open_write(path, truncate)?;
    f.seek(SeekFrom::Start(off))?;
    io::copy(body, &mut f)
}

/// Writes a chunk of a v1 upload at its offset, in a file that exists already unless `create`.
fn write_body_at(path: &Path, body: &mut dyn Read, create: bool, off: u64) -> io::Result<u64> {
    if create {
        return write_body(path, body, false, off);
    }
    let mut f = fs::OpenOptions::new().write(true).open(path)?;
    f.seek(SeekFrom::Start(off))?;
    io::copy(body, &mut f)
}

/// `http.ServeContent` for an archive: the whole file, or the single byte range that the client asks for.
fn serve_content(r: &Req, mut f: fs::File, e: &Entry) -> Answer {
    let size = match f.metadata() {
        Ok(m) => m.len(),
        Err(err) => return twirp_error(500, "internal", &err.to_string()),
    };
    let mut headers = vec![
        ("Content-Type", "application/octet-stream".to_string()),
        ("Accept-Ranges", "bytes".to_string()),
        ("Last-Modified", format_http_date(e.created)),
    ];
    let (status, start, len) = match parse_range(r.header("Range"), size) {
        RangeAnswer::Whole => (200, 0, size),
        RangeAnswer::Part(start, len) => {
            headers.push(("Content-Range", format!("bytes {start}-{}/{size}", start + len - 1)));
            (206, start, len)
        }
        RangeAnswer::Unsatisfiable => {
            headers.push(("Content-Range", format!("bytes */{size}")));
            return Answer { status: 416, headers, body: Body::Bytes(b"invalid range: failed to overlap\n".to_vec()) };
        }
    };
    // tiny_http sends no body to a HEAD request, with the length of this one
    if f.seek(SeekFrom::Start(start)).is_err() {
        return twirp_error(500, "internal", "seek");
    }
    Answer { status, headers, body: Body::File(f, len) }
}

enum RangeAnswer {
    Whole,
    Part(u64, u64),
    Unsatisfiable,
}

/// The Range header of a request for a file of the size: one range of bytes. Several ranges, which the clients of the
/// cache do not ask for, get the whole file.
fn parse_range(h: &str, size: u64) -> RangeAnswer {
    let Some(spec) = h.strip_prefix("bytes=") else { return RangeAnswer::Whole };
    if spec.contains(',') {
        return RangeAnswer::Whole;
    }
    let Some((a, b)) = spec.trim().split_once('-') else { return RangeAnswer::Unsatisfiable };
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        // the last n bytes
        let Ok(n) = b.parse::<u64>() else { return RangeAnswer::Unsatisfiable };
        if n == 0 || size == 0 {
            return RangeAnswer::Unsatisfiable;
        }
        let n = n.min(size);
        return RangeAnswer::Part(size - n, n);
    }
    let Ok(start) = a.parse::<u64>() else { return RangeAnswer::Unsatisfiable };
    if start >= size {
        return RangeAnswer::Unsatisfiable;
    }
    let end = if b.is_empty() {
        size - 1
    } else {
        match b.parse::<u64>() {
            Ok(e) if e >= start => e.min(size - 1),
            _ => return RangeAnswer::Unsatisfiable,
        }
    };
    RangeAnswer::Part(start, end - start + 1)
}

/// The two numbers of `Content-Range: bytes <from>-<to>/...`, as `fmt.Sscanf(h, "bytes %d-%d/", ...)` reads them, when
/// `0 <= from <= to`.
fn parse_content_range(h: &str) -> Option<(i64, i64)> {
    let rest = h.strip_prefix("bytes")?;
    let int = |s: &str| -> Option<(i64, usize)> {
        let t = s.trim_start_matches([' ', '\t']);
        let skipped = s.len() - t.len();
        let sign = usize::from(t.starts_with(['+', '-']));
        let digits = t[sign..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        Some((t[..sign + digits].parse().ok()?, skipped + sign + digits))
    };
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let (from, n) = int(rest)?;
    let rest = rest[n..].strip_prefix('-')?;
    let (to, n) = int(rest)?;
    rest[n..].strip_prefix('/')?;
    (from >= 0 && to >= from).then_some((from, to))
}

/// The length of the chunk `from..=to` of a Content-Range, as `io.LimitReader(r.Body, to-from+1)` reads it: the sum
/// wraps around in Go for `bytes 0-9223372036854775807/*`, and a negative limit reads nothing.
fn chunk_len(from: i64, to: i64) -> u64 {
    u64::try_from((to - from).wrapping_add(1)).unwrap_or(0)
}

/// `strconv.ParseInt(s, 10, 64)`.
fn go_parse_int(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// The IDs of the blocks of a Put Block List body: the text of each child element of the root (`xml:",any"`).
fn block_list(xml: &str) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    let mut depth = 0;
    let mut text = String::new();
    let mut rest = xml;
    let mut seen_root = false;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if depth == 2 {
                return Err("unexpected EOF".to_string());
            }
            if !rest.trim().is_empty() && depth == 0 && !seen_root {
                return Err("EOF".to_string());
            }
            break;
        };
        if depth == 2 {
            text.push_str(&unescape(&rest[..lt])?);
        }
        rest = &rest[lt..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->").map(|i| i + 3)
        } else if rest.starts_with("<![CDATA[") {
            let i = rest.find("]]>").ok_or("unexpected EOF in CDATA section")?;
            if depth == 2 {
                text.push_str(&rest[9..i]);
            }
            Some(i + 3)
        } else {
            rest.find('>').map(|i| i + 1)
        };
        let Some(end) = end else { return Err("unexpected EOF".to_string()) };
        let tag = &rest[..end];
        rest = &rest[end..];
        if tag.starts_with("<?") || tag.starts_with("<!") {
            continue;
        }
        if tag.starts_with("</") {
            if depth == 0 {
                return Err(format!("unexpected end element {tag}"));
            }
            if depth == 2 {
                ids.push(std::mem::take(&mut text));
            }
            depth -= 1;
            continue;
        }
        if tag.ends_with("/>") {
            if depth == 1 {
                ids.push(String::new());
            }
            seen_root = true;
            continue;
        }
        depth += 1;
        seen_root = true;
        if depth == 2 {
            text.clear();
        }
    }
    if depth != 0 {
        return Err("unexpected EOF".to_string());
    }
    if !seen_root {
        return Err("EOF".to_string());
    }
    Ok(ids)
}

/// The text of XML character data, with the predefined and numeric entities resolved.
fn unescape(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let Some(j) = rest.find(';') else { return Err("invalid character entity".to_string()) };
        let name = &rest[..j];
        let c = match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "apos" => '\'',
            "quot" => '"',
            _ => {
                let n = if let Some(h) = name.strip_prefix("#x") {
                    u32::from_str_radix(h, 16).ok()
                } else if let Some(d) = name.strip_prefix('#') {
                    d.parse().ok()
                } else {
                    None
                };
                n.and_then(char::from_u32).ok_or_else(|| format!("invalid character entity &{name};"))?
            }
        };
        out.push(c);
        rest = &rest[j + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The name of the file of a block in the directory of the blocks of its upload: the SHA-256 of its ID, in hexadecimal.
/// The ID comes from the client, and only such a name is one file in that directory on every system. v2 names it with
/// `url.PathEscape` of the ID, which keeps `:` and `.`: on Windows, `C:x` replaces the directory in `filepath.Join`,
/// and names such as `CON` or `x.` are not the file they say. It is also never longer than a file name may be.
fn block_file(id: &str) -> String {
    hex(&Sha256::digest(id.as_bytes()))
}

/// The path and the query parameters of a request target, decoded as `url.URL.Path` and `URL.Query` decode them.
fn parse_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = percent_decode(path, false).unwrap_or_else(|| path.to_string());
    let mut params = Vec::new();
    for pair in query.split(['&']) {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if let (Some(k), Some(v)) = (percent_decode(k, true), percent_decode(v, true)) {
            params.push((k, v));
        }
    }
    (path, params)
}

/// Decodes `%XX` escapes (and `+` as a space in a query). An invalid escape fails, as in `url.QueryUnescape`.
fn percent_decode(s: &str, query: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b'+' if query => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2 of RFC 4231
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let long = [0xaau8; 131];
        assert_eq!(
            hex(&hmac_sha256(&long, b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9)));
        assert_eq!(parse_content_range("bytes 0-4/10"), Some((0, 4)));
        assert_eq!(parse_content_range("bytes 9-5/*"), None);
        assert_eq!(parse_content_range("bytes 5-9"), None);
        assert_eq!(parse_content_range(""), None);
        let (p, q) = parse_target("/_apis/artifactcache/cache?keys=miss%2Cv1&version=v+1&x");
        assert_eq!(p, "/_apis/artifactcache/cache");
        assert_eq!(
            q,
            vec![("keys".into(), "miss,v1".into()), ("version".into(), "v 1".into()), ("x".into(), "".into())]
        );
        assert_eq!(
            block_list(
                r#"<?xml version="1.0" encoding="utf-8"?><BlockList><Latest>AAA=</Latest><Uncommitted> B&amp;B </Uncommitted></BlockList>"#
            ),
            Ok(vec!["AAA=".to_string(), " B&B ".to_string()])
        );
        assert!(block_list("<BlockList><Latest>x</Latest>").is_err());
        assert!(block_list("").is_err());
        assert!(matches!(parse_range("bytes=2-4", 10), RangeAnswer::Part(2, 3)));
        assert!(matches!(parse_range("bytes=-3", 10), RangeAnswer::Part(7, 3)));
        assert!(matches!(parse_range("bytes=8-", 10), RangeAnswer::Part(8, 2)));
        assert!(matches!(parse_range("bytes=10-", 10), RangeAnswer::Unsatisfiable));
        assert!(matches!(parse_range("", 10), RangeAnswer::Whole));
    }

    /// Whatever the client sends as a block ID, its file is a plain name in the directory of the blocks, on Windows
    /// as on Unix: no drive, root, separator, dot name, reserved device name or trailing dot or space.
    #[test]
    fn block_files_stay_in_their_directory() {
        let ids =
            ["C:Cargo.toml", "C:\\x", "\\\\?\\C:\\x", "..", ".", "a/../../b", "CON", "nul.txt", "x.", "x ", "AAA="];
        let mut names = std::collections::HashSet::new();
        for id in ids {
            let f = block_file(id);
            assert_eq!(f.len(), 64, "{id}: {f}");
            assert!(f.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{id}: {f}");
            assert!(names.insert(f), "{id}: two IDs share a file");
            let joined = Path::new("blocks").join(block_file(id));
            assert_eq!(joined.parent(), Some(Path::new("blocks")), "{id}");
        }
        assert_eq!(block_file("AAA="), block_file("AAA="));
    }

    #[test]
    fn chunk_len_of_the_largest_range_does_not_overflow() {
        assert_eq!(chunk_len(5, 9), 5);
        assert_eq!(chunk_len(0, 0), 1);
        let (from, to) = parse_content_range("bytes 0-9223372036854775807/*").unwrap();
        // to-from+1 wraps to a negative limit in Go, and io.LimitReader reads nothing
        assert_eq!(chunk_len(from, to), 0);
        assert_eq!(chunk_len(1, i64::MAX), i64::MAX as u64);
    }
}
