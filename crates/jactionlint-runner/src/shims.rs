//! The built-in replacements of actions that a local run cannot run as they are (shims.go, shim_cache.go):
//! actions/checkout, the artifact actions and, when asked for, actions/cache.

mod cache;
mod glob;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Step;
use jactionlint_workflow::uses::UsesRef;

use crate::engine::{Engine, lock};
use crate::hashfiles::glob_match;
use crate::job::{JobRun, StepResult};
use crate::printer::Label;
use crate::step::{Effects, Emit, github_str};
use crate::util::{
    dir, equal_fold, in_dir, join2, leaves_dir, lower, os_text, path_error, rel as filepath_rel, trim_space,
};

/// `shim`: runs a step in place of an action. None (Go's `handled == false`) when it cannot do what the inputs ask,
/// and then the real action runs.
pub(crate) type Shim = fn(
    &mut JobRun,
    &Label,
    &Step,
    &BTreeMap<String, String>,
    &Emit,
    &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)>;

/// `shimFor`: the built-in replacement of an action, unless the user turned it off (--no-shim).
pub(crate) fn shim_for(e: &Engine, r: &UsesRef) -> Option<Shim> {
    let name = lower(&format!("{}/{}", r.owner, r.repo));
    if e.cfg.no_shim.iter().any(|n| equal_fold(n, &name)) {
        return None;
    }
    if name == "actions/cache" {
        // off unless asked for: the real action works through the cache service
        if !e.cfg.enable_shim.iter().any(|n| equal_fold(n, &name)) {
            return None;
        }
        return match r.subpath.as_str() {
            "" => Some(cache::shim_cache_main),
            "restore" => Some(cache::shim_cache_restore),
            "save" => Some(cache::shim_cache_save),
            _ => None,
        };
    }
    if !r.subpath.is_empty() {
        return None;
    }
    match name.as_str() {
        "actions/checkout" => Some(shim_checkout),
        "actions/upload-artifact" => Some(shim_upload_artifact),
        "actions/download-artifact" => Some(shim_download_artifact),
        _ => None,
    }
}

fn input<'a>(inputs: &'a BTreeMap<String, String>, k: &str) -> &'a str {
    inputs.get(k).map_or("", String::as_str)
}

/// `shimCheckout`: the workspace of the job already is a copy of your checkout, which is what a checkout of this
/// repository at the current commit gives. Anything else (another repository, a ref, a path) needs the real action.
fn shim_checkout(
    jr: &mut JobRun,
    _n: &Label,
    _step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    let cur = github_str(&jr.env, "repository");
    let sha = github_str(&jr.env, "sha");
    let r#ref = github_str(&jr.env, "ref");
    let ref_name = github_str(&jr.env, "ref_name");
    let repo = input(inputs, "repository");
    let want = input(inputs, "ref");
    let p = input(inputs, "path");
    let p = p.strip_prefix("./").unwrap_or(p);
    let path = p.strip_suffix('/').unwrap_or(p);
    if (!repo.is_empty() && !equal_fold(repo, &cur))
        || (!want.is_empty() && want != r#ref && want != ref_name && want != sha)
        || (!path.is_empty() && path != ".")
    {
        say(
            "actions/checkout with repository, ref or path other than this checkout needs the real action, which runs now",
        );
        return None;
    }
    say(&format!(
        "actions/checkout is replaced by the workspace copy of your checkout ({}); use --no-shim actions/checkout to run the real action",
        short_sha(&sha)
    ));
    let mut eff = Effects::default();
    eff.outputs.insert("ref".into(), r#ref);
    eff.outputs.insert("commit".into(), sha);
    Some((StepResult::of("success", ""), Some(eff)))
}

/// `shortSHA`.
fn short_sha(s: &str) -> &str {
    if s.len() > 12 { s.get(..12).unwrap_or(s) } else { s }
}

/// `artifactCounter`.
static ARTIFACT_COUNTER: AtomicI64 = AtomicI64::new(0);

/// `filepath.EvalSymlinks`, with Go's error text (and not a verbatim path on Windows).
fn eval_symlinks(p: &str) -> Result<String, String> {
    jactionlint_config::gopath::eval_symlinks(p).map_err(|e| path_error("lstat", p, &e))
}

/// `resolveInside`: resolves symlinks in p (relative to root) and reports an error when the result is not under root.
/// The runner uses it before it reads or writes a path that a step could have turned into a link. The paths are
/// those of `path/filepath` on the platform, as in v2: on Windows `\` separates too.
pub(crate) fn resolve_inside(root: &str, p: &str) -> Result<String, String> {
    use jactionlint_config::gopath;
    let p = if gopath::is_abs(p) { gopath::clean(p) } else { gopath::join(&[root, p]) };
    let real_root = eval_symlinks(root)?;
    // resolve the longest existing prefix, then append the rest
    let mut existing = p.clone();
    loop {
        if std::fs::symlink_metadata(&existing).is_ok() {
            break;
        }
        let parent = gopath::dir(&existing);
        if parent == existing {
            break;
        }
        existing = parent;
    }
    let rest = gopath::rel(&existing, &p).unwrap_or_default();
    let real_existing = eval_symlinks(&existing)?;
    let full = gopath::join(&[&real_existing, &rest]);
    if !in_dir(&real_root, &full) {
        return Err(format!("{p} resolves outside the workspace (a symlink?)"));
    }
    Ok(full)
}

/// [`resolve_inside`] of a path that need not be UTF-8: a name of the file system on Unix, which the artifact actions
/// copy as it is, as v2 does. A UTF-8 path is resolved by [`resolve_inside`].
pub(crate) fn resolve_inside_os(root: &str, p: impl AsRef<OsStr>) -> Result<OsString, String> {
    let p = p.as_ref();
    if let Some(s) = p.to_str() {
        return resolve_inside(root, s).map(OsString::from);
    }
    #[cfg(not(unix))]
    {
        resolve_inside(root, &p.to_string_lossy()).map(OsString::from)
    }
    #[cfg(unix)]
    {
        use std::path::Component;
        let p = Path::new(root).join(p);
        let shown = p.to_string_lossy();
        // the names come from the file system, never `..`; a path with one is not resolved lexically here
        if p.components().any(|c| c == Component::ParentDir) {
            return Err(format!("{shown} leaves the workspace"));
        }
        let real_root = eval_symlinks(root)?;
        // resolve the longest existing prefix, then append the rest
        let mut existing: &Path = &p;
        while std::fs::symlink_metadata(existing).is_err() {
            match existing.parent() {
                Some(d) => existing = d,
                None => break,
            }
        }
        let rest = p.strip_prefix(existing).unwrap_or(Path::new(""));
        let real_existing =
            std::fs::canonicalize(existing).map_err(|e| path_error("lstat", &existing.to_string_lossy(), &e))?;
        let full = if rest.as_os_str().is_empty() { real_existing } else { real_existing.join(rest) };
        if !full.starts_with(&real_root) {
            return Err(format!("{shown} resolves outside the workspace (a symlink?)"));
        }
        Ok(full.into_os_string())
    }
}

/// The path of `p` relative to `base` ([`filepath_rel`]) when it is under it. A path that is not UTF-8 (a name of
/// the file system on Unix) is kept as it is.
fn rel_os(base: &str, p: &OsStr) -> Option<OsString> {
    if let Some(s) = p.to_str() {
        return filepath_rel(base, s).filter(|r| !leaves_dir(r)).map(OsString::from);
    }
    let r = Path::new(p).strip_prefix(base).ok()?;
    if r.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    Some(if r.as_os_str().is_empty() { OsString::from(".") } else { r.as_os_str().to_owned() })
}

/// [`join2`] of paths that need not be UTF-8: a name of the file system that is not is joined as it is.
fn join_os(a: impl AsRef<OsStr>, b: impl AsRef<OsStr>) -> OsString {
    let (a, b) = (a.as_ref(), b.as_ref());
    if let (Some(x), Some(y)) = (a.to_str(), b.to_str()) {
        return join2(x, y).into();
    }
    if b.is_empty() {
        return a.to_owned();
    }
    if a.is_empty() {
        return b.to_owned();
    }
    let mut s = a.to_owned();
    if !a.as_encoded_bytes().ends_with(b"/") {
        s.push("/");
    }
    s.push(b);
    s
}

/// `rel`: a path of a pattern relative to the workspace, when it is an absolute path inside it, with `/` (filepath.Rel
/// and filepath.ToSlash of the platform: on Windows an absolute path has a volume, and `\` separates too). A name
/// that starts with two dots (`..foo`) is in the workspace; v2 kept such a path absolute, and it matched nothing.
fn rel(work: &str, p: &str) -> String {
    use jactionlint_config::gopath;
    let p = p.strip_prefix("./").unwrap_or(p);
    if gopath::is_abs(p)
        && let Some(r) = gopath::rel(work, p)
        && !leaves_dir(&r)
    {
        return gopath::to_slash(&r);
    }
    p.to_string()
}

/// What [`walk_dir`] calls: the path, its type (None when the root cannot be read) and the error to read it.
type WalkFn<'a> = dyn FnMut(&OsStr, Option<std::fs::FileType>, Option<&std::io::Error>) -> Result<(), String> + 'a;

/// `filepath.WalkDir` for the shims: calls `f` with each path under `root` (the root first) and its type, in lexical
/// order, without following links. An error to read a directory is passed to `f` after the directory itself; `f`
/// returns an error to stop. The names are those of the file system, which on Unix need not be UTF-8, as in v2. The
/// paths still to visit are a work list and not calls, so a tree deeper than the stack, which a step can make by
/// changing directories, does not abort the runner.
fn walk_dir(root: impl AsRef<OsStr>, f: &mut WalkFn) -> Result<(), String> {
    let root = root.as_ref();
    let st = match std::fs::symlink_metadata(root) {
        Err(e) => return f(root, None, Some(&e)),
        Ok(st) => st,
    };
    // the next path to visit is the last one
    let mut todo: Vec<(OsString, std::fs::FileType)> = vec![(root.to_owned(), st.file_type())];
    while let Some((p, ft)) = todo.pop() {
        f(&p, Some(ft), None)?;
        if !ft.is_dir() {
            continue;
        }
        match read_dir_sorted(&p) {
            Ok(ents) => todo.extend(ents.into_iter().rev().map(|(name, t)| (join_os(&p, &name), t))),
            Err(err) => f(&p, Some(ft), Some(&err))?,
        }
    }
    Ok(())
}

/// The entries of the directory `p` sorted by name, with their types; a link is not followed.
fn read_dir_sorted(p: &OsStr) -> std::io::Result<Vec<(OsString, std::fs::FileType)>> {
    let mut v: Vec<(OsString, std::fs::FileType)> = Vec::new();
    for e in std::fs::read_dir(p)? {
        let e = e?;
        if let Ok(t) = e.file_type() {
            v.push((e.file_name(), t));
        }
    }
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v)
}

/// `uploadFiles`: the regular files that the path patterns match, relative to work, without following links, and
/// how many links were skipped. In a matched directory every entry that is neither a directory nor a link is listed,
/// as in v2, a named pipe too: [`copy_uploads`] passes over what is not a regular file. The paths are those of the file system, which on Unix need not be UTF-8; the
/// patterns are matched against them as text.
fn upload_files(work: &str, patterns: &[&str], hidden: bool) -> (Vec<OsString>, usize) {
    let mut include: BTreeSet<OsString> = BTreeSet::new();
    let mut exclude: Vec<String> = Vec::new();
    let mut skipped_links = 0;
    for pat in patterns {
        let pat = trim_space(pat);
        if pat.is_empty() {
            continue;
        }
        if let Some(x) = pat.strip_prefix('!') {
            exclude.push(rel(work, x));
            continue;
        }
        let pat = rel(work, pat);
        let matches = glob::glob(work, &pat).unwrap_or_default();
        for m in matches {
            let full = join_os(work, &m);
            let Ok(st) = std::fs::symlink_metadata(&full) else { continue };
            let ft = st.file_type();
            if ft.is_symlink() {
                skipped_links += 1;
            } else if ft.is_dir() {
                let _ = walk_dir(&full, &mut |p, t, err| {
                    let Some(t) = t else { return Ok(()) };
                    if err.is_some() {
                        return Ok(());
                    }
                    if t.is_symlink() {
                        skipped_links += 1;
                        return Ok(());
                    }
                    if !t.is_dir()
                        && let Some(r) = rel_os(work, p)
                    {
                        include.insert(r);
                    }
                    Ok(())
                });
            } else if ft.is_file() {
                include.insert(m);
            }
        }
    }
    let mut files = Vec::new();
    for f in include {
        let text = f.to_string_lossy();
        let mut skip = false;
        for x in &exclude {
            if glob_match(x, &text) || glob_match(&format!("{x}/**"), &text) {
                skip = true;
            }
        }
        if !hidden && text.split('/').any(|seg| seg.starts_with('.')) {
            skip = true;
        }
        if !skip {
            files.push(f);
        }
    }
    (files, skipped_links)
}

/// `shimUploadArtifact`.
fn shim_upload_artifact(
    jr: &mut JobRun,
    _n: &Label,
    _step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    let e = jr.e.clone();
    let mut eff = Effects::default();
    let mut name = input(inputs, "name");
    if name.is_empty() {
        name = "artifact";
    }
    if name.contains(['"', '<', '>', '|', '*', '?', '\r', '\n', '\\', '/', ':']) {
        let note = format!("the artifact name {} contains a character that is not allowed", go_quote(name));
        return Some((StepResult::of("failure", note), Some(eff)));
    }
    // "." and ".." would name the directory of the artifacts or the run directory, which overwrite: true deletes
    if name == "." || name == ".." {
        let note = format!("the artifact name {} is not allowed", go_quote(name));
        return Some((StepResult::of("failure", note), Some(eff)));
    }
    let path_in = input(inputs, "path").replace("\r\n", "\n");
    let patterns: Vec<&str> = path_in.split('\n').collect();
    let hidden = equal_fold(input(inputs, "include-hidden-files"), "true");
    let (files, links) = upload_files(&jr.work, &patterns, hidden);
    if links > 0 {
        eff.warn(format!("{links} symbolic link(s) were not uploaded"));
    }
    if files.is_empty() {
        let msg = format!("no files were found with the provided path: {}", trim_space(input(inputs, "path")));
        match lower(input(inputs, "if-no-files-found")).as_str() {
            "error" => return Some((StepResult::of("failure", msg), Some(eff))),
            "ignore" => {}
            _ => eff.warn(format!("{msg}. No artifacts will be uploaded.")),
        }
        return Some((StepResult::of("success", ""), Some(eff)));
    }
    let dest = join2(&e.artifacts_dir(), name);
    let overwrite = equal_fold(input(inputs, "overwrite"), "true");
    // With --in-place the steps can write the run directory, which lies in the checkout: the artifact is written
    // under the checkout one name at a time, without following a link.
    let base = &e.cfg.root;
    if let Err(note) = reserve_artifact(&e.shared.artifacts, base, &dest, name, overwrite) {
        return Some((StepResult::of("failure", note), Some(eff)));
    }
    let total = match copy_uploads(&jr.work, &files, base, &dest, &mut |w| eff.warn(w)) {
        Ok(n) => n,
        Err(err) => return Some((StepResult::of("failure", err), Some(eff))),
    };
    say(&format!(
        "uploaded artifact {}: {} file(s), {total} bytes (kept in .jactionlint/artifacts after the run)",
        go_quote(name),
        files.len()
    ));
    let id = ARTIFACT_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
    eff.outputs.insert("artifact-id".into(), id.to_string());
    eff.outputs.insert("artifact-url".into(), format!("file://{dest}"));
    Some((StepResult::of("success", ""), Some(eff)))
}

/// Copies the files of an upload (relative to `work`) into the artifact `dest` under `base`, and returns how many
/// bytes they hold. The paths in the artifact are relative to the least common directory of the files, like the real
/// action. A file that resolves outside the workspace is left out with a warning.
fn copy_uploads(
    work: &str,
    files: &[OsString],
    base: &str,
    dest: &str,
    warn: &mut dyn FnMut(String),
) -> Result<u64, String> {
    let common = common_dir(files);
    let real_root = eval_symlinks(work)?;
    let mut total: u64 = 0;
    for f in files {
        let src = match resolve_inside_os(work, f) {
            Ok(s) => s,
            Err(err) => {
                warn(format!("{err}: not uploaded"));
                continue;
            }
        };
        // v2 (`copyEntry`) copies nothing for a named pipe, a socket or a device found in a matched directory, and
        // still counts it and places the other files by it; it also makes the directory that would hold it. The
        // open below refuses anything but a regular file, so such an entry is passed over here.
        if std::fs::symlink_metadata(&src).is_ok_and(|st| !st.is_file()) {
            continue;
        }
        let r = Path::new(f).strip_prefix(&common).map_or(f.as_os_str(), Path::as_os_str);
        total += copy_upload(&real_root, &src, base, join_os(dest, r))?;
    }
    Ok(total)
}

/// Copies a file of an upload, `src` under `real_root` as [`resolve_inside`] resolved it, to `dst` under `base`
/// with its permissions, and returns its size. The file is opened one name at a time from `real_root` without
/// following a link (on Unix), so a link that a step, such as a `background: true` one, put in the place of the file
/// or of one of its directories after the check makes the upload fail instead of copying a file of this machine into
/// the artifact. `dst` and its directories are made and opened from `base` the same way, so a link that a step put in
/// the run directory (which it can write with `--in-place`) makes the upload fail instead of writing a file of this
/// machine. v2 opens both by name, through such links.
fn copy_upload(real_root: &str, src: impl AsRef<OsStr>, base: &str, dst: impl AsRef<OsStr>) -> Result<u64, String> {
    let (src_os, dst_os) = (src.as_ref(), dst.as_ref());
    let (src, dst) = (&*src_os.to_string_lossy(), &*dst_os.to_string_lossy());
    let r = match src_os.to_str() {
        Some(s) => jactionlint_config::gopath::rel(real_root, s).filter(|r| !leaves_dir(r)).map(OsString::from),
        None => rel_os(real_root, src_os),
    }
    .ok_or_else(|| format!("{src} is not under {real_root}"))?;
    let mut input = cache::open_beneath(real_root, &r).map_err(|e| format!("cannot upload {src}: {e}"))?;
    let st = input.metadata().map_err(|e| path_error("stat", src, &e))?;
    #[cfg(unix)]
    let mut out = {
        use std::os::unix::fs::PermissionsExt;
        let Some(r) = rel_os(base, dst_os) else {
            return Err(format!("{dst} is not under {base}"));
        };
        let (parent, name) = split_os(&r);
        let d = crate::util::BeneathDir::open(base, parent, true).map_err(|e| path_error("mkdir", &dir(dst), &e))?;
        d.create_file(name, st.permissions().mode() & 0o777, false).map_err(|e| path_error("open", dst, &e))?
    };
    #[cfg(not(unix))]
    let mut out = {
        let _ = (base, dst_os);
        crate::util::create_dir_all(dir(dst)).map_err(|e| path_error("mkdir", &dir(dst), &e))?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        o.open(dst).map_err(|e| path_error("open", dst, &e))?
    };
    std::io::copy(&mut input, &mut out).map_err(|e| format!("copy {src}: {}", os_text(&e)))?;
    Ok(st.len())
}

/// Takes the directory of an artifact for an upload: an artifact of the same name is refused, or removed with
/// `overwrite`, and the directory is made before the lock of the run is released, so that a parallel job that
/// uploads the same name sees it at once. v2 makes it only when it copies the first file, so two parallel uploads
/// could both pass the check and merge their files. On Unix the directory of the artifacts is opened from `base`
/// one name at a time without following a link, and the artifact is looked for, removed and made in it, so that a
/// link a step put in the run directory (with `--in-place`) does not make the runner delete or create a directory
/// of this machine. v2 removes and makes it by name, through such a link.
fn reserve_artifact(
    l: &std::sync::Mutex<()>,
    base: &str,
    dest: &str,
    name: &str,
    overwrite: bool,
) -> Result<(), String> {
    let _g = lock(l);
    let exists =
        || Err(format!("an artifact named {} already exists (pass overwrite: true to replace it)", go_quote(name)));
    #[cfg(unix)]
    {
        let Some(r) = filepath_rel(base, &dir(dest)).filter(|r| !leaves_dir(r)) else {
            return Err(format!("{dest} is not under {base}"));
        };
        let d = crate::util::BeneathDir::open(base, &r, true).map_err(|e| path_error("mkdir", &dir(dest), &e))?;
        if d.exists(name).map_err(|e| path_error("lstat", dest, &e))? {
            if !overwrite {
                return exists();
            }
            d.remove_all(name).map_err(|e| path_error("unlinkat", dest, &e))?;
        }
        d.make_dir(name).map_err(|e| path_error("mkdir", dest, &e))
    }
    #[cfg(not(unix))]
    {
        let _ = base;
        if std::fs::metadata(dest).is_ok() {
            if !overwrite {
                return exists();
            }
            let _ = std::fs::remove_dir_all(dest);
        }
        crate::util::create_dir_all(dir(dest)).map_err(|e| path_error("mkdir", &dir(dest), &e))?;
        std::fs::create_dir(dest).map_err(|e| path_error("mkdir", dest, &e))
    }
}

/// `commonDir`: the deepest directory (slash separated) that holds all the files; "" for the root. The names are
/// compared as the file system has them, so a name that is not UTF-8 is not taken for another.
fn common_dir(files: &[OsString]) -> OsString {
    let dirs = |f: &OsString| -> Vec<OsString> {
        let parent = Path::new(f).parent().unwrap_or(Path::new(""));
        parent.components().map(|c| c.as_os_str().to_owned()).collect()
    };
    let mut parts = dirs(&files[0]);
    for f in &files[1..] {
        let d = dirs(f);
        let mut i = 0;
        while i < parts.len() && i < d.len() && parts[i] == d[i] {
            i += 1;
        }
        parts.truncate(i);
    }
    let mut out = OsString::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push("/");
        }
        out.push(p);
    }
    out
}

/// The directory of a relative path and its last name ([`dir`] and [`crate::util::base`]), as the file system has
/// them; the directory is "" for a name alone.
#[cfg(unix)]
fn split_os(r: &OsStr) -> (&OsStr, &OsStr) {
    let p = Path::new(r);
    (p.parent().map_or(OsStr::new(""), Path::as_os_str), p.file_name().unwrap_or(OsStr::new("")))
}

/// `shimDownloadArtifact`.
fn shim_download_artifact(
    jr: &mut JobRun,
    _n: &Label,
    _step: &Step,
    inputs: &BTreeMap<String, String>,
    _emit: &Emit,
    say: &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)> {
    let e = jr.e.clone();
    let mut eff = Effects::default();
    if !input(inputs, "run-id").is_empty() || !input(inputs, "repository").is_empty() {
        say("actions/download-artifact with run-id or repository downloads from GitHub, so the real action runs now");
        return None;
    }
    let root = e.artifacts_dir();
    let mut target = input(inputs, "path");
    if target.is_empty() {
        target = ".";
    }
    let dest = match resolve_inside(&jr.work, target) {
        Ok(d) => d,
        Err(err) => return Some((StepResult::of("failure", err), Some(eff))),
    };
    let want = input(inputs, "name");
    // With --in-place the steps can write the run directory, which lies in the checkout: the artifacts are listed
    // and read from it one name at a time, without following a link.
    let base = &e.cfg.root;
    let ents = match artifact_entries(base, &root) {
        Ok(v) => v,
        Err(err) => return Some((StepResult::of("failure", err), Some(eff))),
    };
    let mut names = Vec::new();
    for (nm, is_dir) in ents {
        if !is_dir {
            continue;
        }
        if !want.is_empty() && nm.to_str() != Some(want) {
            continue;
        }
        let p = input(inputs, "pattern");
        if !p.is_empty() && !glob_match(p, &nm.to_string_lossy()) {
            continue;
        }
        names.push(nm);
    }
    if !want.is_empty() && names.is_empty() {
        let note = format!("unable to download artifact(s): artifact not found for name: {want}");
        return Some((StepResult::of("failure", note), Some(eff)));
    }
    let merge = equal_fold(input(inputs, "merge-multiple"), "true");
    for nm in &names {
        let out = if want.is_empty() && !merge { join_os(&dest, nm) } else { OsString::from(&dest) };
        if let Err(err) = copy_artifact(base, &root, nm, &out, &jr.work) {
            return Some((StepResult::of("failure", err), Some(eff)));
        }
    }
    say(&format!("downloaded {} artifact(s) to {target}", names.len()));
    eff.outputs.insert("download-path".into(), dest);
    Some((StepResult::of("success", ""), Some(eff)))
}

/// Opens `rel` (a name, or "" for the directory itself) of the directory of the artifacts, `root`, from `base` (the
/// checkout) one name at a time without following a link, so that a link that a step put in the run directory (which
/// it can write with `--in-place`) in the place of the directory of the artifacts, of one of its parents or of an
/// artifact makes the download fail instead of reading a directory of this machine.
#[cfg(unix)]
fn open_artifacts(base: &str, root: &str, rel: &OsStr) -> std::io::Result<crate::util::BeneathDir> {
    let Some(r) = filepath_rel(base, root).filter(|r| !leaves_dir(r)) else {
        return Err(std::io::Error::other(format!("{root} is not under {base}")));
    };
    crate::util::BeneathDir::open(base, join_os(&r, rel), false)
}

/// The names in the directory of the artifacts, `root` under `base`, sorted, and whether each is a directory (a link
/// is not); none when the directory does not exist. v2 lists it by name, through a link in its path.
fn artifact_entries(base: &str, root: &str) -> Result<Vec<(OsString, bool)>, String> {
    #[cfg(unix)]
    {
        let d = match open_artifacts(base, root, OsStr::new("")) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(path_error("open", root, &e)),
        };
        let ents = d.entries().map_err(|e| path_error("open", root, &e))?;
        Ok(ents.into_iter().map(|(n, k)| (n, k == crate::util::EntryKind::Dir)).collect())
    }
    #[cfg(not(unix))]
    {
        let _ = base;
        let mut ents: Vec<(OsString, bool)> = std::fs::read_dir(root)
            .map(|rd| {
                rd.filter_map(|e| e.ok()).map(|e| (e.file_name(), e.file_type().is_ok_and(|t| t.is_dir()))).collect()
            })
            .unwrap_or_default();
        ents.sort();
        Ok(ents)
    }
}

/// `copyDir` of the artifact `name` of the directory of the artifacts, `root` under `base`: copies its files into
/// `dst`, refusing to write through a link that leads out of `work`. On Unix the artifact is read through directory
/// handles opened from `base` one name at a time without following a link, so a link in the run directory (put there
/// by a step with `--in-place`) makes the download fail instead of copying files of this machine into the workspace.
/// Links in the artifact are left out, as the upload leaves them out. v2 reads the artifact by name, through such
/// links.
fn copy_artifact(
    base: &str,
    root: &str,
    name: impl AsRef<OsStr>,
    dst: impl AsRef<OsStr>,
    work: &str,
) -> Result<(), String> {
    let (name, dst) = (name.as_ref(), dst.as_ref());
    let src = join_os(root, name);
    let real_root = eval_symlinks(work)?;
    #[cfg(unix)]
    {
        let d = open_artifacts(base, root, name).map_err(|e| path_error("open", &src.to_string_lossy(), &e))?;
        copy_tree(d, &src, dst, work, &real_root)
    }
    #[cfg(not(unix))]
    {
        let _ = base;
        // Windows names are Unicode; what is not is taken as text
        let (src, dst) = (&*src.to_string_lossy(), &*dst.to_string_lossy());
        walk_dir(src, &mut |p, ft, err| {
            let p = &*p.to_string_lossy();
            if let Some(err) = err {
                let op = if ft.is_some() { "open" } else { "lstat" };
                return Err(path_error(op, p, err));
            }
            let Some(ft) = ft else { return Ok(()) };
            let r = filepath_rel(&src, p).unwrap_or_else(|| ".".to_string());
            let real = resolve_inside(work, &join2(dst, &r))?;
            if ft.is_dir() {
                return make_dir_beneath(&real_root, &real);
            }
            if ft.is_symlink() {
                return Ok(());
            }
            let input = std::fs::File::open(p).map_err(|e| path_error("open", p, &e))?;
            copy_file(input, p, &real_root, &real)
        })
    }
}

/// The walk of [`copy_artifact`] on Unix: makes `dst` (checked to stay under `work`) and copies into it the
/// regular files and directories of `src` (shown as `shown` in errors), in lexical order. Links, named pipes and
/// devices are left out. The names are copied as the file system has them, so a name that is not UTF-8 keeps its
/// bytes, as in v2. The levels of the tree are a work list and not calls, so a tree deeper than the stack does not
/// abort the runner; each holds its open directory while the copy is below it.
#[cfg(unix)]
fn copy_tree(
    src: crate::util::BeneathDir,
    shown: &OsStr,
    dst: &OsStr,
    work: &str,
    real_root: &str,
) -> Result<(), String> {
    use crate::util::{BeneathDir, EntryKind};
    /// A directory being copied: its handle, its paths, and the entries still to copy.
    struct Level {
        dir: BeneathDir,
        shown: OsString,
        dst: OsString,
        ents: std::vec::IntoIter<(OsString, EntryKind)>,
    }
    let level = |dir: BeneathDir, shown: OsString, dst: OsString| -> Result<Level, String> {
        make_dir_beneath(real_root, resolve_inside_os(work, &dst)?)?;
        let ents = dir.entries().map_err(|e| path_error("open", &shown.to_string_lossy(), &e))?;
        Ok(Level { dir, shown, dst, ents: ents.into_iter() })
    };
    let mut stack = vec![level(src, shown.to_owned(), dst.to_owned())?];
    while let Some(top) = stack.last_mut() {
        let Some((name, kind)) = top.ents.next() else {
            stack.pop();
            continue;
        };
        let (p, target) = (join_os(&top.shown, &name), join_os(&top.dst, &name));
        match kind {
            EntryKind::Dir => {
                let sub = top.dir.open_dir(&name).map_err(|e| path_error("open", &p.to_string_lossy(), &e))?;
                let next = level(sub, p, target)?;
                stack.push(next);
            }
            EntryKind::File => {
                let p_text = p.to_string_lossy();
                let real = resolve_inside_os(work, &target)?;
                let input = top.dir.open_file(&name).map_err(|e| path_error("open", &p_text, &e))?;
                copy_file(input, &p_text, real_root, &real)?;
            }
            EntryKind::Other => {}
        }
    }
    Ok(())
}

/// The directory part of `copyDir`: `os.MkdirAll` of `real`, a path under `real_root` that [`resolve_inside`]
/// checked. On Unix it is made one name at a time, without following a link that a step put in the place of one of
/// its directories after the check. v2 makes it by name, through such a link.
fn make_dir_beneath(real_root: &str, real: impl AsRef<OsStr>) -> Result<(), String> {
    let (real_os, real) = (real.as_ref(), &*real.as_ref().to_string_lossy());
    #[cfg(unix)]
    {
        let Some(r) = rel_os(real_root, real_os) else { return Err(format!("{real} is not under {real_root}")) };
        crate::util::BeneathDir::open(real_root, r, true).map(drop).map_err(|e| path_error("mkdir", real, &e))
    }
    #[cfg(not(unix))]
    {
        let _ = (real_root, real_os);
        crate::util::mkdir_all(real)
    }
}

/// The file part of `copyDir`: copies `input` (the file `src`) to `dst` with the permissions of the source and the
/// owner's write bit, for a new file. On Unix `dst` is opened under `real_root` one name at a time and without
/// following a link, so a link that a step put in the place of the file or of one of its directories after the check
/// makes the copy fail instead of writing a file of this machine. v2 opens the path by name, through such a link.
fn copy_file(mut input: std::fs::File, src: &str, real_root: &str, dst: impl AsRef<OsStr>) -> Result<(), String> {
    let (dst_os, dst) = (dst.as_ref(), &*dst.as_ref().to_string_lossy());
    #[cfg(unix)]
    let mut out = {
        use std::os::unix::fs::PermissionsExt;
        let mode = input.metadata().map(|m| m.permissions().mode() & 0o777).unwrap_or(0) | 0o600;
        let Some(r) = rel_os(real_root, dst_os) else { return Err(format!("{dst} is not under {real_root}")) };
        let (parent, name) = split_os(&r);
        crate::util::BeneathDir::open(real_root, parent, true)
            .and_then(|d| d.create_file(name, mode, false))
            .map_err(|e| path_error("open", dst, &e))?
    };
    #[cfg(not(unix))]
    let mut out = {
        let _ = (real_root, dst_os);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        o.open(dst).map_err(|e| path_error("open", dst, &e))?
    };
    std::io::copy(&mut input, &mut out).map_err(|e| format!("read {src}: {}", os_text(&e)))?;
    Ok(())
}
