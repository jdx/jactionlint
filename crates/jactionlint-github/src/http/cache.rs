//! The disk cache of the answers of the GitHub API (github_cache.go). The files are the ones of v2: a JSON
//! object per answer, named by the hash of the scope and the URL, so that v2 and v3 share a cache directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::util::{base64_decode, base64_encode, random_below};
use crate::time::{format_rfc3339_nano_utc, opt_rfc3339::GO_ZERO, parse_rfc3339};

/// `defaultGitHubCacheMaxBytes`: the size the directory may grow to.
pub(crate) const DEFAULT_GITHUB_CACHE_MAX_BYTES: u64 = 32 << 20;
/// `maxCachedBodyBytes`: the largest answer which is cached.
pub(crate) const MAX_CACHED_BODY_BYTES: usize = 4 << 20;
/// `cacheFileExt`: other files in the directory are never touched.
const CACHE_FILE_EXT: &str = ".json";
/// `staleTempAge`: how old a leftover temporary file must be before it is removed.
const STALE_TEMP_AGE: Duration = Duration::from_secs(3600);

/// `cacheEntry`: one cached answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CacheEntry {
    pub url: String,
    pub etag: String,
    pub fetched: SystemTime,
    pub status: u16,
    pub link: String,
    pub body: Vec<u8>,
    /// On a copy made into the shared slot from the answer of a token: when the repository was last confirmed public.
    pub shared: Option<SystemTime>,
}

impl CacheEntry {
    pub fn new(url: impl Into<String>, fetched: SystemTime, status: u16) -> CacheEntry {
        CacheEntry {
            url: url.into(),
            etag: String::new(),
            fetched,
            status,
            link: String::new(),
            body: Vec::new(),
            shared: None,
        }
    }
}

/// The JSON of an entry as `encoding/json` writes `cacheEntry`: the body in base64, the times in RFC 3339.
#[derive(Serialize, Deserialize)]
struct RawEntry {
    #[serde(default)]
    url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    etag: String,
    #[serde(default)]
    fetched: Option<String>,
    #[serde(default)]
    status: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    link: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<String>,
}

fn encode(e: &CacheEntry) -> Option<Vec<u8>> {
    let raw = RawEntry {
        url: e.url.clone(),
        etag: e.etag.clone(),
        fetched: Some(format_rfc3339_nano_utc(e.fetched)),
        status: e.status as i64,
        link: e.link.clone(),
        body: (!e.body.is_empty()).then(|| base64_encode(&e.body)),
        shared: e.shared.map(format_rfc3339_nano_utc),
    };
    serde_json::to_vec(&raw).ok()
}

fn decode(b: &[u8]) -> Option<CacheEntry> {
    let raw: RawEntry = serde_json::from_slice(b).ok()?;
    let time = |s: &Option<String>| -> Option<Option<SystemTime>> {
        match s.as_deref() {
            None | Some(GO_ZERO) => Some(None),
            Some(s) => parse_rfc3339(s).map(Some),
        }
    };
    let fetched = time(&raw.fetched)?.unwrap_or(SystemTime::UNIX_EPOCH);
    let shared = time(&raw.shared)?;
    let body = match &raw.body {
        Some(s) => base64_decode(s).ok()?,
        None => Vec::new(),
    };
    Some(CacheEntry {
        url: raw.url,
        etag: raw.etag,
        fetched,
        status: u16::try_from(raw.status).unwrap_or(0),
        link: raw.link,
        body,
        shared,
    })
}

/// `diskCache`: answers in a directory, one file per request. A file is written under a temporary name and renamed
/// into place, so that several processes can share the directory; a file which cannot be decoded is a miss. When
/// the directory grows over its bound, the least recently written files are removed.
#[derive(Debug)]
pub(crate) struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    state: Mutex<(u64, bool)>,
}

/// `defaultGitHubCacheDir`: $XDG_CACHE_HOME/jactionlint when it is absolute, else $HOME/.cache/jactionlint; empty
/// when no directory can be determined. `getenv` reads the environment. ($JACTIONLINT_CACHE_DIR is the directory
/// of `jactionlint run`, not this one, as in v2.)
pub(crate) fn default_github_cache_dir(getenv: &dyn Fn(&str) -> String) -> String {
    let d = getenv("XDG_CACHE_HOME");
    if !d.is_empty() && Path::new(&d).is_absolute() {
        return Path::new(&d).join("jactionlint").to_string_lossy().into_owned();
    }
    let home = if cfg!(windows) { getenv("USERPROFILE") } else { getenv("HOME") };
    if !home.is_empty() {
        return Path::new(&home).join(".cache").join("jactionlint").to_string_lossy().into_owned();
    }
    String::new()
}

/// `cacheKey`: the file name of a request; the scope tells apart the answers of different credentials.
pub(crate) fn cache_key(scope: &str, url: &str) -> String {
    let mut data = Vec::with_capacity(scope.len() + url.len() + 1);
    data.extend_from_slice(scope.as_bytes());
    data.push(0);
    data.extend_from_slice(url.as_bytes());
    let h = jactionlint_config::baseline::sha256(&data);
    h[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl DiskCache {
    /// `newDiskCache`: the directory is created on the first write. `max_bytes` 0 is the default bound.
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> DiskCache {
        let max_bytes = if max_bytes == 0 { DEFAULT_GITHUB_CACHE_MAX_BYTES } else { max_bytes };
        DiskCache { dir: dir.into(), max_bytes, state: Mutex::new((0, false)) }
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}{CACHE_FILE_EXT}"))
    }

    /// `get`: the entry, or `None` when there is none or it is unreadable or belongs to another URL.
    pub fn get(&self, key: &str, url: &str) -> Option<CacheEntry> {
        let b = std::fs::read(self.path(key)).ok()?;
        let e = decode(&b)?;
        (e.url == url && e.status != 0).then_some(e)
    }

    /// `put`: failures are ignored, the cache is an optimization.
    pub fn put(&self, key: &str, e: &CacheEntry) {
        if e.body.len() > MAX_CACHED_BODY_BYTES {
            return;
        }
        let Some(b) = encode(e) else { return };
        if create_dir(&self.dir).is_err() {
            return;
        }
        let Some((name, mut f)) = create_temp(&self.dir) else { return };
        let ok = std::io::Write::write_all(&mut f, &b).is_ok();
        drop(f);
        if !ok || std::fs::rename(&name, self.path(key)).is_err() {
            let _ = std::fs::remove_file(&name);
            return;
        }
        self.grew(b.len() as u64);
    }

    /// `remove`.
    pub fn remove(&self, key: &str) {
        let _ = std::fs::remove_file(self.path(key));
    }

    fn grew(&self, n: u64) {
        let mut st = self.state.lock().unwrap();
        if !st.1 {
            st.1 = true;
            st.0 = self.prune(); // Counts the files, including the one just written
            return;
        }
        st.0 += n;
        if st.0 > self.max_bytes {
            st.0 = self.prune();
        }
    }

    /// `pruneLocked`: removes the oldest files until the directory is down to three quarters of the bound, and
    /// abandoned temporary files. Returns the size which remains.
    fn prune(&self) -> u64 {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return 0 };
        let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total = 0u64;
        for e in rd.flatten() {
            let Ok(info) = e.metadata() else { continue };
            if info.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let mtime = info.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if name.starts_with(".tmp-") {
                if SystemTime::now().duration_since(mtime).is_ok_and(|age| age > STALE_TEMP_AGE) {
                    let _ = std::fs::remove_file(e.path());
                }
            } else if name.ends_with(CACHE_FILE_EXT) {
                files.push((e.path(), info.len(), mtime));
                total += info.len();
            }
        }
        if total <= self.max_bytes {
            return total;
        }
        files.sort_by_key(|f| f.2);
        let target = self.max_bytes / 4 * 3;
        for (p, size, _) in files {
            if total <= target {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total -= size;
            }
        }
        total
    }
}

fn create_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// `os.CreateTemp(dir, ".tmp-*")`.
fn create_temp(dir: &Path) -> Option<(PathBuf, std::fs::File)> {
    for _ in 0..100 {
        let name = dir.join(format!(".tmp-{}", random_below(u32::MAX as u64)));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        match o.open(&name) {
            Ok(f) => return Some((name, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_entry_of_v2() {
        // Written by v2 (encoding/json of cacheEntry, the time in the local zone of the machine)
        let v2 = br#"{"url":"https://api.github.com/repos/o/r","etag":"\"1\"","fetched":"2026-12-14T10:00:00.123456789+01:00","status":200,"link":"<x>; rel=\"next\"","body":"eyJhIjoxfQ==","shared":"2026-12-14T09:00:00Z"}"#;
        let e = decode(v2).unwrap();
        assert_eq!(e.url, "https://api.github.com/repos/o/r");
        assert_eq!(e.etag, "\"1\"");
        // a SystemTime of Windows counts in 100 ns, so the last two digits of a time of Go are lost there
        let want = if cfg!(windows) { "2026-12-14T09:00:00.1234567Z" } else { "2026-12-14T09:00:00.123456789Z" };
        assert_eq!(format_rfc3339_nano_utc(e.fetched), want);
        assert_eq!(e.body, br#"{"a":1}"#);
        assert_eq!(e.shared.map(format_rfc3339_nano_utc).as_deref(), Some("2026-12-14T09:00:00Z"));
        let again = decode(&encode(&e).unwrap()).unwrap();
        assert_eq!(again, e);
        let nf = decode(br#"{"url":"u","fetched":"2026-12-14T10:00:00Z","status":404}"#).unwrap();
        assert!(nf.body.is_empty() && nf.shared.is_none());
        // What v3 writes, v2 reads: no "shared" when there is none, no body when it is empty
        let s = String::from_utf8(encode(&nf).unwrap()).unwrap();
        assert_eq!(s, r#"{"url":"u","fetched":"2026-12-14T10:00:00Z","status":404}"#);
    }

    #[test]
    fn keys_are_the_ones_of_v2() {
        // hex(sha256("api.github.com|anonymous\x00https://api.github.com/repos/o/r")[:16])
        assert_eq!(
            cache_key("api.github.com|anonymous", "https://api.github.com/repos/o/r"),
            "226200dca2b78d8d86138e19a6f38bca"
        );
    }
}
