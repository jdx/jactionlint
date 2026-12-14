//! The store of archives with the matching rules of GitHub's cache (store.go).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::lock::lock_dir;
use super::time::{format_rfc3339, parse_rfc3339};

/// `DefaultMaxBytes`: the size limit of GitHub's cache.
pub const DEFAULT_MAX_BYTES: i64 = 10 << 30;

/// `DefaultTTL`: how long GitHub keeps a cache that nobody reads.
pub const DEFAULT_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// An error of the store.
#[derive(Debug)]
pub enum CacheError {
    /// `ErrExists`: a key is already saved, and keys are immutable.
    Exists,
    /// `ErrReadOnly`: a write to a store that was opened read-only.
    ReadOnly,
    Io(io::Error),
    Other(String),
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CacheError::Exists => f.write_str("a cache with this key already exists"),
            CacheError::ReadOnly => f.write_str("the cache is read-only"),
            CacheError::Io(e) => e.fmt(f),
            CacheError::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for CacheError {}

impl From<io::Error> for CacheError {
    fn from(e: io::Error) -> CacheError {
        CacheError::Io(e)
    }
}

fn ser_time<S: Serializer>(t: &SystemTime, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format_rfc3339(*t))
}

fn de_time<'de, D: Deserializer<'de>>(d: D) -> Result<SystemTime, D::Error> {
    let s = String::deserialize(d)?;
    parse_rfc3339(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid time {s:?}")))
}

/// A saved cache (`Entry`). The JSON of the index is the one of v2, so that both read the same store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: i64,
    pub key: String,
    pub version: String,
    pub scope: String,
    pub size: i64,
    pub file: String,
    #[serde(serialize_with = "ser_time", deserialize_with = "de_time")]
    pub created: SystemTime,
    #[serde(serialize_with = "ser_time", deserialize_with = "de_time")]
    pub last_used: SystemTime,
}

/// Go writes an empty list of entries as `null`.
fn ser_entries<S: Serializer>(v: &[Entry], s: S) -> Result<S::Ok, S::Error> {
    if v.is_empty() { s.serialize_none() } else { v.serialize(s) }
}

fn de_entries<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Entry>, D::Error> {
    Ok(Option::<Vec<Entry>>::deserialize(d)?.unwrap_or_default())
}

/// The file index.json of the store.
#[derive(Debug, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    next_id: i64,
    #[serde(default, serialize_with = "ser_entries", deserialize_with = "de_entries")]
    entries: Vec<Entry>,
}

/// A cache that is being uploaded (`Pending`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: i64,
    pub key: String,
    pub version: String,
    pub scope: String,
    /// Where the service writes the upload.
    pub path: PathBuf,
}

/// What tells the store the time (`Now`).
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// `Store`: the entries of one repository under a directory. It is safe to use from several threads and, through a
/// lock file, from several processes. Set the public fields before sharing it.
pub struct Store {
    dir: PathBuf,
    pub max_bytes: i64,
    /// A zero TTL keeps entries forever.
    pub ttl: Duration,
    pub read_only: bool,
    pub now: Clock,
    /// The uploads in progress, by ID. The lock also serializes the uses of the index in this process (`mu`).
    pending: Mutex<BTreeMap<i64, Pending>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.dir)
            .field("max_bytes", &self.max_bytes)
            .field("ttl", &self.ttl)
            .field("read_only", &self.read_only)
            .finish()
    }
}

/// Removes a file and ignores the error, as `os.Remove` whose result v2 does not check.
fn remove(p: &Path) {
    let _ = fs::remove_file(p);
}

/// `os.RemoveAll`, which is not an error for a path that does not exist.
fn remove_all(p: &Path) {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => {
            let _ = fs::remove_dir_all(p);
        }
        Ok(_) => remove(p),
        Err(_) => {}
    }
}

impl Store {
    /// `Open`: opens (and creates) the store in the directory.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Store, CacheError> {
        let dir = dir.into();
        for d in [dir.clone(), dir.join("entries"), dir.join("pending")] {
            fs::create_dir_all(&d)?;
        }
        Ok(Store {
            dir,
            max_bytes: DEFAULT_MAX_BYTES,
            ttl: DEFAULT_TTL,
            read_only: false,
            now: Arc::new(SystemTime::now),
            pending: Mutex::new(BTreeMap::new()),
        })
    }

    /// The directory of the store.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("index.json")
    }

    fn lock_pending(&self) -> MutexGuard<'_, BTreeMap<i64, Pending>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `withIndex`: runs `f` with the index loaded under the lock of the process and of the directory, and saves the
    /// index when `f` returns true.
    fn with_index<T>(
        &self,
        f: impl FnOnce(&mut Index, &mut BTreeMap<i64, Pending>) -> Result<(bool, T), CacheError>,
    ) -> Result<T, CacheError> {
        let mut pending = self.lock_pending();
        let _lock = lock_dir(&self.dir)?;
        let mut ix = Index { next_id: 1, entries: Vec::new() };
        match fs::read(self.index_path()) {
            Ok(b) => {
                ix = serde_json::from_slice(&b).map_err(|e| {
                    CacheError::Other(format!(
                        "the cache index {} is damaged (remove it to start over): {e}",
                        self.index_path().display()
                    ))
                })?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let (save, out) = f(&mut ix, &mut pending)?;
        if !save {
            return Ok(out);
        }
        let mut b = Vec::new();
        let mut ser =
            serde_json::Serializer::with_formatter(&mut b, serde_json::ser::PrettyFormatter::with_indent(b" "));
        ix.serialize(&mut ser).map_err(|e| CacheError::Other(e.to_string()))?;
        let tmp = self.dir.join(format!(".index-{}", random_suffix()));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let written = opts.open(&tmp).and_then(|mut f| f.write_all(&b));
        if let Err(e) = written {
            remove(&tmp);
            return Err(e.into());
        }
        fs::rename(&tmp, self.index_path())?;
        Ok(out)
    }

    fn expired(&self, e: &Entry) -> bool {
        !self.ttl.is_zero() && (self.now)().duration_since(e.last_used).is_ok_and(|d| d > self.ttl)
    }

    /// `Lookup`: the entry to restore. `scopes` are in order of preference (the scope of the current ref, then the
    /// default branch). The exact key wins; then each restore key is a prefix, in order, and within a prefix the
    /// newest entry. Only entries with the same version match. The last-used time of the entry is refreshed.
    pub fn lookup(
        &self,
        scopes: &[String],
        key: &str,
        restore_keys: &[String],
        version: &str,
    ) -> Result<Option<Entry>, CacheError> {
        self.with_index(|ix, _| {
            let valid = |e: &Entry| e.version == version && !self.expired(e);
            let mut found: Option<usize> = None;
            for sc in scopes {
                found = ix.entries.iter().position(|e| &e.scope == sc && e.key == key && valid(e));
                if found.is_some() {
                    break;
                }
            }
            if found.is_none() {
                'prefixes: for p in restore_keys {
                    for sc in scopes {
                        let mut best: Option<usize> = None;
                        for (i, e) in ix.entries.iter().enumerate() {
                            if &e.scope == sc
                                && e.key.starts_with(p.as_str())
                                && valid(e)
                                && best.is_none_or(|b| e.created > ix.entries[b].created)
                            {
                                best = Some(i);
                            }
                        }
                        if best.is_some() {
                            found = best;
                            break 'prefixes;
                        }
                    }
                }
            }
            let Some(i) = found else { return Ok((false, None)) };
            ix.entries[i].last_used = (self.now)();
            Ok((true, Some(ix.entries[i].clone())))
        })
    }

    /// `Path`: where the archive of an entry is.
    pub fn path(&self, e: &Entry) -> PathBuf {
        self.dir.join("entries").join(&e.file)
    }

    /// `Reserve`: starts saving a cache. It fails with [`CacheError::Exists`] when the key is already saved in the
    /// scope with the version, or being saved by someone else.
    pub fn reserve(&self, scope: &str, key: &str, version: &str) -> Result<Pending, CacheError> {
        if self.read_only {
            return Err(CacheError::ReadOnly);
        }
        self.with_index(|ix, pending| {
            if ix.entries.iter().any(|e| e.scope == scope && e.key == key && e.version == version && !self.expired(e)) {
                return Err(CacheError::Exists);
            }
            if pending.values().any(|q| q.scope == scope && q.key == key && q.version == version) {
                return Err(CacheError::Exists);
            }
            let id = ix.next_id;
            ix.next_id += 1;
            let p = Pending {
                id,
                key: key.to_string(),
                version: version.to_string(),
                scope: scope.to_string(),
                path: self.dir.join("pending").join(id.to_string()),
            };
            pending.insert(id, p.clone());
            Ok((true, p))
        })
    }

    /// `Pending`: an upload in progress.
    pub fn pending(&self, id: i64) -> Option<Pending> {
        self.lock_pending().get(&id).cloned()
    }

    /// The upload in progress of the key and version in the scope (what FinalizeCacheEntryUpload looks for).
    pub fn find_pending(&self, scope: &str, key: &str, version: &str) -> Option<Pending> {
        self.lock_pending().values().rev().find(|p| p.key == key && p.version == version && p.scope == scope).cloned()
    }

    /// `Abort`: forgets an upload.
    pub fn abort(&self, p: &Pending) {
        self.lock_pending().remove(&p.id);
        remove(&p.path);
        remove_all(&blocks_dir(&p.path));
    }

    /// `Commit`: finishes an upload. The file must have the size that the client announced, unless it is negative.
    pub fn commit(&self, p: &Pending, size: i64) -> Result<Entry, CacheError> {
        let Ok(st) = fs::metadata(&p.path) else {
            return Err(CacheError::Other(format!("nothing was uploaded for {}", p.key)));
        };
        let len = st.len() as i64;
        if size >= 0 && len != size {
            return Err(CacheError::Other(format!("the upload of {} has {len} bytes, the client said {size}", p.key)));
        }
        let sum = Sha256::digest(format!("{}\0{}\0{}", p.scope, p.key, p.version).as_bytes());
        let name = format!("{}.bin", hex(&sum[..16]));
        let out = self.with_index(|ix, _| {
            let mut live = Vec::with_capacity(ix.entries.len());
            for e in std::mem::take(&mut ix.entries) {
                if e.scope == p.scope && e.key == p.key && e.version == p.version {
                    if !self.expired(&e) {
                        return Err(CacheError::Exists);
                    }
                    remove(&self.path(&e));
                    continue;
                }
                live.push(e);
            }
            ix.entries = live;
            fs::rename(&p.path, self.dir.join("entries").join(&name))?;
            let now = (self.now)();
            let out = Entry {
                id: p.id,
                key: p.key.clone(),
                version: p.version.clone(),
                scope: p.scope.clone(),
                size: len,
                file: name.clone(),
                created: now,
                last_used: now,
            };
            ix.entries.push(out.clone());
            self.evict(ix);
            Ok((true, out))
        })?;
        self.lock_pending().remove(&p.id);
        remove_all(&blocks_dir(&p.path));
        Ok(out)
    }

    /// `evict`: removes the expired entries, then the least recently used until the store fits `max_bytes`. It
    /// returns how many entries it removed.
    fn evict(&self, ix: &mut Index) -> usize {
        let mut removed = 0;
        let mut keep = Vec::with_capacity(ix.entries.len());
        for e in std::mem::take(&mut ix.entries) {
            if self.expired(&e) {
                remove(&self.path(&e));
                removed += 1;
                continue;
            }
            keep.push(e);
        }
        ix.entries = keep;
        if self.max_bytes <= 0 {
            return removed;
        }
        let mut total: i64 = ix.entries.iter().map(|e| e.size).sum();
        if total <= self.max_bytes {
            return removed;
        }
        let mut by_use: Vec<usize> = (0..ix.entries.len()).collect();
        by_use.sort_by_key(|&i| ix.entries[i].last_used);
        let mut drop = HashSet::new();
        for i in by_use {
            if total <= self.max_bytes {
                break;
            }
            drop.insert(i);
            total -= ix.entries[i].size;
        }
        let mut keep = Vec::with_capacity(ix.entries.len());
        for (i, e) in std::mem::take(&mut ix.entries).into_iter().enumerate() {
            if drop.contains(&i) {
                remove(&self.path(&e));
                removed += 1;
                continue;
            }
            keep.push(e);
        }
        ix.entries = keep;
        removed
    }

    /// `List`: the entries, newest first.
    pub fn list(&self) -> Result<Vec<Entry>, CacheError> {
        let mut out = self.with_index(|ix, _| Ok((false, ix.entries.clone())))?;
        out.sort_by_key(|e| std::cmp::Reverse(e.created));
        Ok(out)
    }

    /// `Remove`: deletes the entries whose key matches (exactly, or by prefix when the pattern ends in `*`). It
    /// returns how many.
    pub fn remove(&self, pattern: &str) -> Result<usize, CacheError> {
        self.with_index(|ix, _| {
            let mut n = 0;
            let mut keep = Vec::with_capacity(ix.entries.len());
            for e in std::mem::take(&mut ix.entries) {
                let matched = match pattern.strip_suffix('*') {
                    Some(p) => e.key.starts_with(p),
                    None => e.key == pattern,
                };
                if matched {
                    remove(&self.path(&e));
                    n += 1;
                    continue;
                }
                keep.push(e);
            }
            ix.entries = keep;
            Ok((n > 0, n))
        })
    }

    /// `Prune`: removes the expired entries and applies the size limit, deletes the archives that no entry refers to,
    /// and the uploads that were left behind more than an hour ago. It returns how many entries and archives it
    /// removed.
    pub fn prune(&self) -> Result<usize, CacheError> {
        self.with_index(|ix, _| {
            let mut removed = self.evict(ix);
            let known: HashSet<&str> = ix.entries.iter().map(|e| e.file.as_str()).collect();
            if let Ok(rd) = fs::read_dir(self.dir.join("entries")) {
                for f in rd.flatten() {
                    if !known.contains(f.file_name().to_string_lossy().as_ref()) {
                        remove(&f.path());
                        removed += 1;
                    }
                }
            }
            if let Ok(rd) = fs::read_dir(self.dir.join("pending")) {
                for f in rd.flatten() {
                    let old = f
                        .metadata()
                        .and_then(|m| m.modified())
                        .is_ok_and(|t| (self.now)().duration_since(t).is_ok_and(|d| d > Duration::from_secs(3600)));
                    if old {
                        remove_all(&f.path());
                    }
                }
            }
            Ok((true, removed))
        })
    }

    /// `TotalSize`: the number of bytes the entries occupy.
    pub fn total_size(&self) -> Result<i64, CacheError> {
        Ok(self.list()?.iter().map(|e| e.size).sum())
    }
}

/// The directory of the blocks of an upload.
pub(super) fn blocks_dir(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".blocks");
    PathBuf::from(s)
}

/// Lower-case hexadecimal.
pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A random suffix for a temporary file.
fn random_suffix() -> String {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        let n = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        return format!("{n:x}-{}", std::process::id());
    }
    hex(&b)
}
