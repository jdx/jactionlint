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
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Step;

use super::{input, join_os, rel_os, resolve_inside_os, walk_dir};
use crate::action::{PostStep, ResolvedAction};
use crate::archive::{
    GzReader, GzWriter, Header, TYPE_DIR, TYPE_GNU_SPARSE, TYPE_REG, TYPE_SYMLINK, TarReader, TarWriter,
};
use crate::cache::{CacheError, Store};
use crate::engine::{cache_scopes, lock};
use crate::hashfiles::{glob_match, hex};
use crate::job::{JobRun, JobShared, StepResult};
use crate::printer::{Label, Printer};
use crate::step::{Effects, Emit};
use crate::util::{clean, clean_bytes, dir, equal_fold, in_dir, is_abs, join2, os_text, path_error, trim_space};
use jactionlint_config::gopath;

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
/// are relative to the workspace, ** and ! work, and symlinks are never followed. The names and the paths are those
/// of the file system, which on Unix need not be UTF-8, as in v2: such a name is neither left out nor taken for
/// another one with the same text.
fn expand_cache_paths(patterns: &[String], work: &str, home: &str) -> Result<BTreeMap<Vec<u8>, OsString>, String> {
    let mut files: BTreeMap<Vec<u8>, OsString> = BTreeMap::new();
    let roots = [("w", work), ("h", home)];
    let name_of = |p: &OsStr| -> Option<Vec<u8>> {
        for (prefix, d) in roots {
            if let Some(r) = rel_slash_os(d, p) {
                if r == b"." {
                    return Some(prefix.as_bytes().to_vec());
                }
                return Some([prefix.as_bytes(), b"/", &r].concat());
            }
        }
        None
    };
    // filepath.Join and filepath.Clean of the platform: on Windows `\` separates too, and the path keeps its volume
    let abs = |pat: &str| -> String {
        let pat = trim_space(pat);
        if pat == "~" || pat.starts_with("~/") {
            let p = &pat[1..];
            return gopath::join(&[home, p.strip_prefix('/').unwrap_or(p)]);
        }
        if gopath::is_abs(pat) {
            return gopath::clean(pat);
        }
        gopath::join(&[work, pat.strip_prefix("./").unwrap_or(pat)])
    };
    let excludes: Vec<String> = patterns.iter().filter_map(|p| p.strip_prefix('!')).map(abs).collect();
    // The patterns are text: a byte of a name that is not UTF-8 is matched as U+FFFD, which `*` and `?` match, as in
    // Go, where it is a rune of its own. doublestar.PathMatch separates with `\` on Windows and has no escapes there,
    // which is the match of the paths with `/`.
    let excluded = |p: &str| {
        let p_slash = gopath::to_slash(p);
        excludes.iter().any(|x| glob_match(&gopath::to_slash(x), &p_slash) || in_dir(x, p))
    };
    for pat in patterns {
        if pat.starts_with('!') {
            continue;
        }
        let matches =
            super::glob::filepath_glob(&abs(pat)).map_err(|e| format!("bad path pattern {}: {e}", go_quote(pat)))?;
        for m in matches {
            let _ = walk_dir(&m, &mut |p, ft, err| {
                if ft.is_none() || err.is_some() || excluded(&p.to_string_lossy()) {
                    return Ok(());
                }
                // outside the workspace and the home: not cached
                if let Some(name) = name_of(p) {
                    files.insert(name, p.to_owned());
                }
                Ok(())
            });
        }
    }
    Ok(files)
}

/// The path of `p` relative to `root`, with `/` (`filepath.Rel` and `filepath.ToSlash` of the platform: on Windows
/// `\` separates too), when it is `root` (`.`) or inside it. A path that is not UTF-8 (a name of the file system on
/// Unix) keeps its bytes.
fn rel_slash_os(root: &str, p: &OsStr) -> Option<Vec<u8>> {
    match p.to_str() {
        Some(s) => jactionlint_config::gopath::rel_slash_inside(root, s).map(String::into_bytes),
        None => rel_os(root, p).map(|r| os_bytes(&r).into_owned()),
    }
}

/// The bytes of a path: on Unix those of the file system; elsewhere its text (Windows names are Unicode).
fn os_bytes(p: &OsStr) -> std::borrow::Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::borrow::Cow::Borrowed(p.as_bytes())
    }
    #[cfg(not(unix))]
    {
        match p.to_string_lossy() {
            std::borrow::Cow::Borrowed(s) => std::borrow::Cow::Borrowed(s.as_bytes()),
            std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(s.into_bytes()),
        }
    }
}

/// The path of the bytes of a name in an archive: on Unix the bytes as they are; elsewhere their text.
fn bytes_os(b: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(b).to_owned()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(b).into_owned().into()
    }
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
    // the names are sorted as bytes, as Go sorts its strings: a BTreeMap
    for (name, p) in &files {
        let shown = p.to_string_lossy();
        let Ok(mut st) = std::fs::symlink_metadata(p) else { continue };
        // A file is read without following links in its path: the step may have made a directory of it a link out of
        // the workspace and the home (`link/private-file`), and the runner reads what the sandbox keeps from the step.
        // The header comes from the file opened, so that it describes what is copied.
        let mut input = None;
        if st.file_type().is_file() {
            let (root, r): (&str, &[u8]) = match name.iter().position(|&c| c == b'/') {
                Some(i) if &name[..i] == b"h" => (home, &name[i + 1..]),
                Some(i) => (work, &name[i + 1..]),
                None => (work, b""),
            };
            let f = open_beneath(root, bytes_os(r)).map_err(|e| format!("cannot save {shown}: {e}"))?;
            st = f.metadata().map_err(|e| path_error("stat", &shown, &e))?;
            input = Some(f);
        }
        let mut hdr = Header { mode: perm(&st) as i64, mtime: mod_time(&st), ..Header::default() };
        let mut hname = name.clone();
        let ft = st.file_type();
        if ft.is_dir() {
            hdr.typeflag = TYPE_DIR;
            hname.push(b'/');
        } else if ft.is_symlink() {
            let Ok(target) = std::fs::read_link(p) else { continue };
            hdr.typeflag = TYPE_SYMLINK;
            hdr.set_linkname_bytes(os_bytes(target.as_os_str()).into_owned());
        } else if ft.is_file() {
            hdr.typeflag = TYPE_REG;
            hdr.size = st.len() as i64;
        } else {
            continue;
        }
        hdr.set_name_bytes(hname);
        tw.write_header(&hdr).map_err(|e| e.to_string())?;
        if let Some(input) = input {
            let want = st.len();
            let copied = std::io::copy(&mut input.take(want), &mut tw)
                .map_err(|e| format!("{shown} changed while it was being saved: {}", os_text(&e)))?;
            if copied < want {
                return Err(format!("{shown} changed while it was being saved: EOF"));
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
    let p = super::resolve_inside(root, &rel.as_ref().to_string_lossy()).map_err(std::io::Error::other)?;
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

/// `extractCache`. The names of the entries and the targets of the links are bytes, as v2 has them: on Unix a name
/// that is not UTF-8 is restored as it is.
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
        // Only directories, files (sparse ones too, which the reader gives whole) and symbolic links are restored.
        // Any other entry is skipped before its name is checked: a global PAX header (`pax_global_header`, which
        // Go's reader returns as an entry), a hard link or a device writes nothing, and its name need not be under
        // `w/` or `h/`. v2 checks the name first, and fails on such an archive; it also skips an old GNU sparse file
        // (`S`), which is restored here.
        if !matches!(h.typeflag, TYPE_DIR | TYPE_REG | TYPE_GNU_SPARSE | TYPE_SYMLINK) {
            continue;
        }
        let name = entry_name(h.name_bytes(), cfg!(windows));
        let (prefix, rest) = match name.iter().position(|&c| c == b'/') {
            Some(i) => (&name[..i], &name[i + 1..]),
            None => (&name[..], &b""[..]),
        };
        let root = match prefix {
            b"w" => Some(work),
            b"h" => Some(home),
            _ => None,
        };
        let Some(root) = root.filter(|_| !name.starts_with(b"/") && rest != b".." && !rest.starts_with(b"../")) else {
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
        let target = join_os(root, bytes_os(rest));
        // Never write through a link: resolve the directory that holds the entry.
        let (parent, base) = split_last(&target);
        let real = resolve_inside_os(root, parent).map_err(|e| format!("{}: {e}", h.name))?;
        let target = join_os(&real, base);
        restore_entry(&h, &mut tr, root, &real, &target)?;
    }
}

/// The name of an entry, `path.Clean`ed, without the slash of a directory. On Windows (`win`) a `\` in it separates
/// too, as v2 makes it a separator with `filepath.FromSlash` and `filepath.Join`: it is made a `/` before the name is
/// cleaned and checked, so that `w/a\..\..\x` leaves the workspace here as it does in v2 (where `resolveInside`
/// refuses it), and does not pass the check as one name that Windows then resolves outside.
pub(super) fn entry_name(raw: &[u8], win: bool) -> Vec<u8> {
    let raw = raw.strip_suffix(b"/").unwrap_or(raw);
    if win {
        let slashed: Vec<u8> = raw.iter().map(|&c| if c == b'\\' { b'/' } else { c }).collect();
        return clean_bytes(slashed.strip_suffix(b"/").unwrap_or(&slashed));
    }
    clean_bytes(raw)
}

/// `filepath.Dir` and `filepath.Base` of a cleaned path with `/` that need not be UTF-8.
fn split_last(p: &OsStr) -> (OsString, OsString) {
    let b = os_bytes(p);
    match b.iter().rposition(|&c| c == b'/') {
        Some(0) => (OsString::from("/"), bytes_os(&b[1..])),
        Some(i) => (bytes_os(&b[..i]), bytes_os(&b[i + 1..])),
        None => (OsString::from("."), p.to_owned()),
    }
}

/// Writes an entry of the archive at `target`, in the directory `real` that [`resolve_inside_os`] checked under
/// `root`. On Unix the directory is opened one name at a time without following a link, and the entry is made in it
/// by its name, so a link that a step put in the place of one of its directories after the check makes the restore
/// fail instead of writing a file of this machine. v2 writes by name, through such a link. The names and the target
/// of a link are bytes, which need not be UTF-8.
#[cfg(unix)]
pub(super) fn restore_entry(
    h: &Header,
    tr: &mut impl Read,
    root: &str,
    real: impl AsRef<OsStr>,
    target: impl AsRef<OsStr>,
) -> Result<(), String> {
    let (real, target) = (real.as_ref(), target.as_ref());
    let real_root = std::fs::canonicalize(root).map_err(|e| path_error("lstat", root, &e))?;
    let real_root = real_root.to_string_lossy();
    let (real_text, target_text) = (real.to_string_lossy(), target.to_string_lossy());
    let Some(r) = rel_os(&real_root, real) else { return Err(format!("{real_text} is not under {real_root}")) };
    let name = split_last(target).1;
    match h.typeflag {
        TYPE_DIR => {
            // a link inside the root at the name of the directory leads to it, as os.MkdirAll follows it
            let real_dir = resolve_inside_os(root, target).map_err(|e| format!("{}: {e}", h.name))?;
            let Some(rd) = rel_os(&real_root, &real_dir) else {
                return Err(format!("{} is not under {real_root}", real_dir.to_string_lossy()));
            };
            crate::util::BeneathDir::open(&real_root, &rd, true).map_err(|e| path_error("mkdir", &target_text, &e))?;
        }
        TYPE_REG | TYPE_GNU_SPARSE => {
            let d =
                crate::util::BeneathDir::open(&real_root, &r, true).map_err(|e| path_error("mkdir", &real_text, &e))?;
            d.remove(&name);
            let mut out = d
                .create_file(&name, (h.mode as u32 & 0o777) | 0o200, true)
                .map_err(|e| path_error("open", &target_text, &e))?;
            std::io::copy(tr, &mut out).map_err(|e| e.to_string())?;
        }
        TYPE_SYMLINK => {
            // `target` is in the resolved directory, so the link is checked against the resolved root: a root that
            // is reached through a link would make every link look outside it. v2 checks it against the root. The
            // check is lexical, on the text of the paths: a byte that is not UTF-8 becomes U+FFFD, which is never
            // `/` or `.`, so the text has the same `..` and separators as the bytes.
            let link = &h.linkname;
            let resolved = if is_abs(link) { link.clone() } else { join2(&dir(&target_text), link) };
            if is_abs(link) || !in_dir(&real_root, &clean(&resolved)) {
                return Ok(()); // a link that leaves the directory is not restored
            }
            let d =
                crate::util::BeneathDir::open(&real_root, &r, true).map_err(|e| path_error("mkdir", &real_text, &e))?;
            d.remove(&name);
            d.symlink(bytes_os(h.linkname_bytes()), &name)
                .map_err(|e| format!("symlink {link} {target_text}: {}", os_text(&e)))?;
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
    _real: impl AsRef<OsStr>,
    target: impl AsRef<OsStr>,
) -> Result<(), String> {
    let target = &*target.as_ref().to_string_lossy();
    match h.typeflag {
        TYPE_DIR => crate::util::mkdir_all(target)?,
        TYPE_REG | TYPE_GNU_SPARSE => {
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
