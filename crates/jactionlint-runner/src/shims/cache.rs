//! The native actions/cache (shim_cache.go).
//!
//! It is opt-in (--shim actions/cache): the real action works through the cache service and is what runs by default.
//! The shim needs no Node.js, and its archives are written and read by the runner itself, so they are bounded by this
//! code and not by tar. Its entries use a version of their own, so they are not shared with the entries of the real
//! action.
//!
//! An archive holds entries named w/<path> (under the workspace), h/<path> (under the home directory) and nothing
//! else: restoring never writes anywhere else, whatever a poisoned entry says.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Step;

use super::{input, resolve_inside, walk_dir};
use crate::action::{PostStep, ResolvedAction};
use crate::archive::{GzReader, GzWriter, Header, TYPE_DIR, TYPE_REG, TYPE_SYMLINK, TarReader, TarWriter};
use crate::cache::{CacheError, Store};
use crate::engine::{cache_scopes, lock};
use crate::hashfiles::{glob_match, hex};
use crate::job::{JobRun, JobShared, StepResult};
use crate::printer::{Label, Printer};
use crate::step::{Effects, Emit};
use crate::util::{base, clean, dir, equal_fold, in_dir, is_abs, join2, os_text, path_error, rel, trim_space};

/// `shimCacheSalt`.
const SHIM_CACHE_SALT: &str = "jactionlint-shim-1";

/// `cachePlan`.
#[derive(Debug, Clone)]
pub(crate) struct CachePlan {
    pub(crate) patterns: Vec<String>,
    pub(crate) key: String,
    pub(crate) restore: Vec<String>,
    pub(crate) version: String,
}

fn lines(s: &str) -> Vec<String> {
    s.replace("\r\n", "\n").split('\n').map(trim_space).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// `newCachePlan`.
pub(crate) fn new_cache_plan(inputs: &BTreeMap<String, String>) -> Result<CachePlan, String> {
    let key = trim_space(input(inputs, "key")).to_string();
    let patterns = lines(input(inputs, "path"));
    let restore = lines(input(inputs, "restore-keys"));
    if patterns.is_empty() {
        return Err("input required and not supplied: path".to_string());
    }
    if key.is_empty() {
        return Err("input required and not supplied: key".to_string());
    }
    if key.contains(',') {
        return Err(format!("key {} must not contain commas", go_quote(&key)));
    }
    if key.len() > 512 {
        return Err("key must be at most 512 characters".to_string());
    }
    let sum = Sha256::digest(format!("{}|gzip|{SHIM_CACHE_SALT}", patterns.join("|")).as_bytes());
    Ok(CachePlan { patterns, key, restore, version: hex(&sum) })
}

/// What the cache shim needs of the job, also after the job's steps ran (in the post step).
#[derive(Clone)]
struct CacheJob {
    work: String,
    home: String,
    pr: Arc<Printer>,
    shared: Arc<Mutex<JobShared>>,
}

pub(super) fn shim_cache_main(
    jr: &mut JobRun,
    n: &Label,
    step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    Some(run_cache_shim(jr, n, step, inputs, say, true, true))
}

pub(super) fn shim_cache_restore(
    jr: &mut JobRun,
    n: &Label,
    step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    Some(run_cache_shim(jr, n, step, inputs, say, true, false))
}

pub(super) fn shim_cache_save(
    jr: &mut JobRun,
    n: &Label,
    step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    Some(run_cache_shim(jr, n, step, inputs, say, false, false))
}

/// `runCacheShim`.
fn run_cache_shim(
    jr: &mut JobRun,
    n: &Label,
    step: &Step,
    inputs: &BTreeMap<String, String>,
    say: &dyn Fn(&str),
    restore: bool,
    post_save: bool,
) -> (StepResult, Option<Effects>) {
    let mut eff = Effects::default();
    let plan = match new_cache_plan(inputs) {
        Ok(p) => p,
        Err(err) => return (StepResult::of("failure", err), Some(eff)),
    };
    // cacheReady
    let Some(store) = jr.e.shared.cache_store.clone() else {
        say("the cache is off (--cache=off), so nothing is restored or saved");
        return (StepResult::of("success", ""), Some(eff));
    };
    let scopes = cache_scopes(&jr.e.cfg);
    let cj = CacheJob { work: jr.work.clone(), home: jr.rd.home.clone(), pr: jr.pr.clone(), shared: jr.shared.clone() };
    if !restore {
        let (res, eff) = save_cache(&cj, &store, &scopes, &plan);
        return (res, Some(eff));
    }
    let mut hit = false;
    eff.outputs.insert("cache-primary-key".into(), plan.key.clone());
    let ent = match store.lookup(&scopes, &plan.key, &plan.restore, &plan.version) {
        Ok(e) => e,
        Err(err) => return (StepResult::of("failure", err.to_string()), Some(eff)),
    };
    match ent {
        None => {
            if equal_fold(input(inputs, "fail-on-cache-miss"), "true") {
                let note = format!("failed to restore: cache entry not found for input keys: {}", plan.key);
                return (StepResult::of("failure", note), Some(eff));
            }
            let mut keys = vec![plan.key.clone()];
            keys.extend(plan.restore.iter().cloned());
            say(&format!("cache not found for input keys: {}", keys.join(", ")));
        }
        Some(ent) => {
            hit = ent.key == plan.key;
            eff.outputs.insert("cache-matched-key".into(), ent.key.clone());
            eff.outputs.insert("cache-hit".into(), if hit { "true" } else { "false" }.into());
            if equal_fold(input(inputs, "lookup-only"), "true") {
                say(&format!("cache found ({}); lookup only, not restoring", ent.key));
            } else {
                if let Err(err) = extract_cache(&store.path(&ent).to_string_lossy(), &cj.work, &cj.home) {
                    return (StepResult::of("failure", format!("cache restore failed: {err}")), Some(eff));
                }
                say(&format!("cache restored from key: {} ({} bytes)", ent.key, ent.size));
            }
        }
    }
    if post_save {
        let exact = hit;
        let run = move |_ctx: &crate::ctx::Context| -> (StepResult, Option<Effects>) {
            if exact {
                return (StepResult::of("success", "cache hit on the primary key, not saving"), None);
            }
            if lock(&cj.shared).failed {
                return (StepResult::of("success", "the job failed, not saving"), None);
            }
            let (res, eff) = save_cache(&cj, &store, &scopes, &plan);
            (res, Some(eff))
        };
        lock(&jr.shared).posts.push(PostStep {
            n: Label(format!("post {}", n.0)),
            name: "Post Cache".to_string(),
            step: step.clone(),
            ra: ResolvedAction::default(),
            meta: None,
            inputs: BTreeMap::new(),
            state: BTreeMap::new(),
            run: Some(Arc::new(run)),
        });
    }
    (StepResult::of("success", ""), Some(eff))
}

/// `saveCache`.
fn save_cache(cj: &CacheJob, store: &Store, scopes: &[String], plan: &CachePlan) -> (StepResult, Effects) {
    let mut eff = Effects::default();
    if store.read_only {
        return (StepResult::of("success", "the cache is read-only, not saving"), eff);
    }
    let pend = match store.reserve(&scopes[0], &plan.key, &plan.version) {
        Ok(p) => p,
        Err(CacheError::Exists) => {
            cj.pr.note(
                2,
                &format!("unable to reserve cache with key {}, another job may be creating this cache", plan.key),
            );
            return (StepResult::of("success", ""), eff);
        }
        Err(err) => return (StepResult::of("failure", err.to_string()), eff),
    };
    let files = match write_cache_archive(&pend.path.to_string_lossy(), &plan.patterns, &cj.work, &cj.home) {
        Ok(n) => n,
        Err(err) => {
            store.abort(&pend);
            return (StepResult::of("failure", err), eff);
        }
    };
    if files == 0 {
        store.abort(&pend);
        eff.warn(format!("path specified in the cache step does not match any files: {}", plan.patterns.join(", ")));
        return (StepResult::of("success", ""), eff);
    }
    let ent = match store.commit(&pend, -1) {
        Ok(e) => e,
        Err(err) => {
            store.abort(&pend);
            if matches!(err, CacheError::Exists) {
                return (StepResult::of("success", ""), eff);
            }
            return (StepResult::of("failure", err.to_string()), eff);
        }
    };
    cj.pr.note(2, &format!("cache saved with key: {} ({files} files, {} bytes)", ent.key, ent.size));
    (StepResult::of("success", ""), eff)
}

/// `expandCachePaths`: turns the path patterns into files, by archive name: ~ is the home directory, relative paths
/// are relative to the workspace, ** and ! work, and symlinks are never followed.
fn expand_cache_paths(patterns: &[String], work: &str, home: &str) -> Result<BTreeMap<String, String>, String> {
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    let roots = [("w", work), ("h", home)];
    let name_of = |p: &str| -> Option<String> {
        for (prefix, d) in roots {
            if in_dir(d, p) {
                let r = rel(d, p).unwrap_or_default();
                if r == "." {
                    return Some(prefix.to_string());
                }
                return Some(format!("{prefix}/{r}"));
            }
        }
        None
    };
    let abs = |pat: &str| -> String {
        let pat = trim_space(pat);
        if pat == "~" || pat.starts_with("~/") {
            let p = &pat[1..];
            return join2(home, p.strip_prefix('/').unwrap_or(p));
        }
        if is_abs(pat) {
            return clean(pat);
        }
        join2(work, pat.strip_prefix("./").unwrap_or(pat))
    };
    let excludes: Vec<String> = patterns.iter().filter_map(|p| p.strip_prefix('!')).map(abs).collect();
    let excluded = |p: &str| excludes.iter().any(|x| glob_match(x, p) || in_dir(x, p));
    for pat in patterns {
        if pat.starts_with('!') {
            continue;
        }
        let matches =
            super::glob::filepath_glob(&abs(pat)).map_err(|e| format!("bad path pattern {}: {e}", go_quote(pat)))?;
        for m in matches {
            let _ = walk_dir(&m, &mut |p, ft, err| {
                let p = &*p.to_string_lossy();
                if ft.is_none() || err.is_some() || excluded(p) {
                    return Ok(());
                }
                // outside the workspace and the home: not cached
                if let Some(name) = name_of(p) {
                    files.insert(name, p.to_string());
                }
                Ok(())
            });
        }
    }
    Ok(files)
}

/// `writeCacheArchive`: how many entries it wrote.
pub(super) fn write_cache_archive(dst: &str, patterns: &[String], work: &str, home: &str) -> Result<usize, String> {
    let files = expand_cache_paths(patterns, work, home)?;
    if files.is_empty() {
        return Ok(0);
    }
    let f = std::fs::File::create(dst).map_err(|e| path_error("open", dst, &e))?;
    let mut tw = TarWriter::new(GzWriter::new(std::io::BufWriter::new(f)));
    let mut count = 0;
    // the names are sorted: a BTreeMap
    for (name, p) in &files {
        let Ok(mut st) = std::fs::symlink_metadata(p) else { continue };
        // A file is read without following links in its path: the step may have made a directory of it a link out of
        // the workspace and the home (`link/private-file`), and the runner reads what the sandbox keeps from the step.
        // The header comes from the file opened, so that it describes what is copied.
        let mut input = None;
        if st.file_type().is_file() {
            let (root, r) = match name.split_once('/') {
                Some(("h", r)) => (home, r),
                Some((_, r)) => (work, r),
                None => (work, ""),
            };
            let f = open_beneath(root, r).map_err(|e| format!("cannot save {p}: {e}"))?;
            st = f.metadata().map_err(|e| path_error("stat", p, &e))?;
            input = Some(f);
        }
        let mut hdr = Header { name: name.clone(), mode: perm(&st) as i64, mtime: mod_time(&st), ..Header::default() };
        let ft = st.file_type();
        if ft.is_dir() {
            hdr.typeflag = TYPE_DIR;
            hdr.name.push('/');
        } else if ft.is_symlink() {
            let Ok(target) = std::fs::read_link(p) else { continue };
            hdr.typeflag = TYPE_SYMLINK;
            hdr.linkname = target.to_string_lossy().into_owned();
        } else if ft.is_file() {
            hdr.typeflag = TYPE_REG;
            hdr.size = st.len() as i64;
        } else {
            continue;
        }
        tw.write_header(&hdr).map_err(|e| e.to_string())?;
        if let Some(input) = input {
            let want = st.len();
            let copied = std::io::copy(&mut input.take(want), &mut tw)
                .map_err(|e| format!("{p} changed while it was being saved: {}", os_text(&e)))?;
            if copied < want {
                return Err(format!("{p} changed while it was being saved: EOF"));
            }
        }
        count += 1;
    }
    let gz = tw.finish().map_err(|e| e.to_string())?;
    let mut w = gz.finish().map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())?;
    Ok(count)
}

/// Opens the regular file at `rel` (a cleaned relative path) under `root` for reading, one name at a time and without
/// following a link: a directory of the path that is a link, or a file that is not a regular one, is an error. v2
/// opens the path as it is, through any link in it.
#[cfg(unix)]
pub(super) fn open_beneath(root: &str, rel: impl AsRef<std::ffi::OsStr>) -> std::io::Result<std::fs::File> {
    use std::ffi::{CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let cstr =
        |s: &OsStr| CString::new(s.as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput));
    let open = |dir: Option<&OwnedFd>, name: &OsStr, flags: i32| -> std::io::Result<OwnedFd> {
        let c = cstr(name)?;
        // SAFETY: c is a valid C string and dir an open descriptor; the result is checked
        let fd = unsafe {
            match dir {
                Some(d) => libc::openat(d.as_raw_fd(), c.as_ptr(), flags | libc::O_CLOEXEC),
                None => libc::open(c.as_ptr(), flags | libc::O_CLOEXEC),
            }
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd was just opened and is owned by nothing else
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    // the names as bytes: a name of the file system need not be UTF-8
    let names: Vec<&OsStr> = rel
        .as_ref()
        .as_bytes()
        .split(|b| *b == b'/')
        .filter(|n| !n.is_empty() && *n != b".")
        .map(OsStr::from_bytes)
        .collect();
    let Some((last, dirs)) = names.split_last() else {
        return Err(std::io::Error::other("not a regular file"));
    };
    let mut d = open(None, OsStr::new(root), libc::O_RDONLY | libc::O_DIRECTORY)?;
    for n in dirs {
        if *n == ".." {
            return Err(std::io::Error::other("the path leaves the directory"));
        }
        d = open(Some(&d), n, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW).map_err(|e| {
            if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                std::io::Error::other(format!("{} in its path is a symbolic link", n.to_string_lossy()))
            } else {
                e
            }
        })?;
    }
    if *last == ".." {
        return Err(std::io::Error::other("the path leaves the directory"));
    }
    // O_NONBLOCK: a FIFO put in the place of the file must not block the runner
    let f = std::fs::File::from(open(Some(&d), last, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK)?);
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(f)
}

/// Steps do not run on Windows; the path is checked for links out of the root, then opened.
#[cfg(not(unix))]
pub(super) fn open_beneath(root: &str, rel: impl AsRef<std::ffi::OsStr>) -> std::io::Result<std::fs::File> {
    let p = resolve_inside(root, &rel.as_ref().to_string_lossy()).map_err(std::io::Error::other)?;
    let f = std::fs::File::open(p)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(f)
}

/// `fs.FileMode.Perm`.
fn perm(st: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        st.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        if st.permissions().readonly() { 0o444 } else { 0o666 }
    }
}

/// The modification time in seconds, rounded as Go's tar writer does when no format is asked for.
fn mod_time(st: &std::fs::Metadata) -> i64 {
    let Ok(t) = st.modified() else { return 0 };
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64 + i64::from(d.subsec_nanos() >= 500_000_000),
        Err(e) => {
            let d = e.duration();
            -(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 500_000_000)
        }
    }
}

/// `path.Clean`.
fn path_clean(p: &str) -> String {
    clean(p)
}

/// `extractCache`.
pub(super) fn extract_cache(archive: &str, work: &str, home: &str) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| path_error("open", archive, &e))?;
    let gz = GzReader::new(std::io::BufReader::new(f)).map_err(|e| e.to_string())?;
    let mut tr = TarReader::new(gz);
    loop {
        let h = match tr.next() {
            Ok(Some(h)) => h,
            Ok(None) => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let name = path_clean(h.name.strip_suffix('/').unwrap_or(&h.name));
        let (prefix, rest) = name.split_once('/').unwrap_or((name.as_str(), ""));
        let root = match prefix {
            "w" => Some(work),
            "h" => Some(home),
            _ => None,
        };
        let Some(root) = root.filter(|_| !name.starts_with('/') && rest != ".." && !rest.starts_with("../")) else {
            return Err(format!(
                "the archive has an entry {} outside the workspace and the home directory",
                go_quote(&h.name)
            ));
        };
        if rest.is_empty() {
            // The workspace or the home itself, which a cache of `.` or `~` has: its parent is outside the root, and
            // only a directory can stand there.
            if h.typeflag != TYPE_DIR {
                return Err(format!(
                    "the archive has an entry {} in the place of the workspace or the home directory",
                    go_quote(&h.name)
                ));
            }
            crate::util::mkdir_all(root)?;
            continue;
        }
        let mut target = join2(root, rest);
        // Never write through a link: resolve the directory that holds the entry.
        let real = resolve_inside(root, &dir(&target)).map_err(|e| format!("{}: {e}", h.name))?;
        target = join2(&real, &base(&target));
        restore_entry(&h, &mut tr, root, &real, &target)?;
    }
}

/// Writes an entry of the archive at `target`, in the directory `real` that [`resolve_inside`] checked under `root`.
/// On Unix the directory is opened one name at a time without following a link, and the entry is made in it by its
/// name, so a link that a step put in the place of one of its directories after the check makes the restore fail
/// instead of writing a file of this machine. v2 writes by name, through such a link.
#[cfg(unix)]
pub(super) fn restore_entry(
    h: &Header,
    tr: &mut impl Read,
    root: &str,
    real: &str,
    target: &str,
) -> Result<(), String> {
    let real_root = std::fs::canonicalize(root).map_err(|e| path_error("lstat", root, &e))?;
    let real_root = real_root.to_string_lossy();
    let Some(r) = rel(&real_root, real) else { return Err(format!("{real} is not under {real_root}")) };
    let name = base(target);
    match h.typeflag {
        TYPE_DIR => {
            // a link inside the root at the name of the directory leads to it, as os.MkdirAll follows it
            let real_dir = resolve_inside(root, target).map_err(|e| format!("{}: {e}", h.name))?;
            let Some(rd) = rel(&real_root, &real_dir) else {
                return Err(format!("{real_dir} is not under {real_root}"));
            };
            crate::util::BeneathDir::open(&real_root, &rd, true).map_err(|e| path_error("mkdir", target, &e))?;
        }
        TYPE_REG => {
            let d = crate::util::BeneathDir::open(&real_root, &r, true).map_err(|e| path_error("mkdir", real, &e))?;
            d.remove(&name);
            let mut out = d
                .create_file(&name, (h.mode as u32 & 0o777) | 0o200, true)
                .map_err(|e| path_error("open", target, &e))?;
            std::io::copy(tr, &mut out).map_err(|e| e.to_string())?;
        }
        TYPE_SYMLINK => {
            // `target` is in the resolved directory, so the link is checked against the resolved root: a root that
            // is reached through a link would make every link look outside it. v2 checks it against the root.
            let resolved = if is_abs(&h.linkname) { h.linkname.clone() } else { join2(&dir(target), &h.linkname) };
            if is_abs(&h.linkname) || !in_dir(&real_root, &clean(&resolved)) {
                return Ok(()); // a link that leaves the directory is not restored
            }
            let d = crate::util::BeneathDir::open(&real_root, &r, true).map_err(|e| path_error("mkdir", real, &e))?;
            d.remove(&name);
            d.symlink(&h.linkname, &name).map_err(|e| format!("symlink {} {target}: {}", h.linkname, os_text(&e)))?;
        }
        _ => {}
    }
    Ok(())
}

/// Steps do not run on Windows; the entry is written by its path.
#[cfg(not(unix))]
pub(super) fn restore_entry(
    h: &Header,
    tr: &mut impl Read,
    root: &str,
    _real: &str,
    target: &str,
) -> Result<(), String> {
    match h.typeflag {
        TYPE_DIR => crate::util::mkdir_all(target)?,
        TYPE_REG => {
            go_remove(target);
            crate::util::mkdir_all(&dir(target))?;
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)
                .map_err(|e| path_error("open", target, &e))?;
            std::io::copy(tr, &mut out).map_err(|e| e.to_string())?;
        }
        TYPE_SYMLINK => {
            // as on Unix, against the resolved root, since `target` is in the resolved directory
            let real_root =
                jactionlint_config::gopath::eval_symlinks(root).map_err(|e| path_error("lstat", root, &e))?;
            let resolved = if is_abs(&h.linkname) { h.linkname.clone() } else { join2(&dir(target), &h.linkname) };
            if is_abs(&h.linkname) || !in_dir(&real_root, &clean(&resolved)) {
                return Ok(()); // a link that leaves the directory is not restored
            }
            go_remove(target);
            symlink(&h.linkname, target)?;
        }
        _ => {}
    }
    Ok(())
}

/// `os.Remove`: a file, a link or an empty directory.
#[cfg(not(unix))]
fn go_remove(p: &str) {
    if std::fs::remove_file(p).is_err() {
        let _ = std::fs::remove_dir(p);
    }
}

#[cfg(not(unix))]
fn symlink(old: &str, new: &str) -> Result<(), String> {
    std::os::windows::fs::symlink_file(old, new).map_err(|e| format!("symlink {old} {new}: {}", os_text(&e)))
}
