//! Downloads of action repositories (`internal/runner/fetch.go`): a ref resolved to a commit SHA through the GitHub
//! API, and the tarball of the commit unpacked into a content-addressed cache.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, AUTHORIZATION, LOCATION, USER_AGENT};

use crate::archive::{self, GzReader, TarReader};
use crate::ctx::Context;

/// `apiBase` and `codeloadBase`: where actions come from.
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
pub const DEFAULT_CODELOAD_BASE: &str = "https://codeload.github.com";

static BASES: RwLock<Option<(String, String)>> = RwLock::new(None);

/// Points the downloads of actions at another server, as the Go tests do with `apiBase` and `codeloadBase`; `None`
/// goes back to GitHub.
pub fn set_bases(bases: Option<(String, String)>) {
    *BASES.write().unwrap_or_else(|e| e.into_inner()) = bases;
}

/// `apiBase`.
pub fn api_base() -> String {
    BASES.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(DEFAULT_API_BASE.to_string(), |b| b.0.clone())
}

/// `codeloadBase`.
pub fn codeload_base() -> String {
    BASES.read().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(DEFAULT_CODELOAD_BASE.to_string(), |b| b.1.clone())
}

/// `maxArchiveBytes`: the most an action repository may weigh, compressed and unpacked.
pub const MAX_ARCHIVE_BYTES: u64 = 512 << 20;
/// `maxArchiveFiles`.
pub const MAX_ARCHIVE_FILES: usize = 200_000;

/// `reSHA.MatchString`: a full commit SHA in lower case.
pub fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `repoToken` is the token used to read action repositories: from the environment of the runner itself (never from
/// a step).
pub fn repo_token() -> String {
    for k in ["JACTIONLINT_GITHUB_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            return v;
        }
    }
    String::new()
}

/// `httpClient`: a client with the timeout of 5 minutes of v2, which follows redirects. One client is shared.
pub(crate) fn http_client() -> Result<&'static Client, String> {
    static C: OnceLock<Result<Client, String>> = OnceLock::new();
    C.get_or_init(|| Client::builder().timeout(Duration::from_secs(300)).build().map_err(|e| error_text(&e)))
        .as_ref()
        .map_err(String::clone)
}

/// A client that does not follow redirects, for [`fetch_repo`], which follows them itself.
fn no_redirect_client() -> Result<&'static Client, String> {
    static C: OnceLock<Result<Client, String>> = OnceLock::new();
    C.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| error_text(&e))
    })
    .as_ref()
    .map_err(String::clone)
}

/// The text of an error and its causes, without the URL that reqwest puts in its own text.
pub(crate) fn error_text(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    if let Some(i) = s.find(" for url (") {
        s.truncate(i);
    }
    let mut src = e.source();
    while let Some(c) = src {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        src = c.source();
    }
    s
}

/// The error of a request as Go's `*url.Error` prints it: `Get "<url>": <cause>`.
pub(crate) fn request_error(url: &str, e: &reqwest::Error) -> String {
    format!("Get {}: {}", go_quote(url), error_text(e))
}

/// `resp.Status`: `404 Not Found`.
pub(crate) fn status_text(s: reqwest::StatusCode) -> String {
    match s.canonical_reason() {
        Some(r) => format!("{} {r}", s.as_u16()),
        None => s.as_u16().to_string(),
    }
}

/// Sends a GET with the context checked before and after, as `http.NewRequestWithContext` would end it.
pub(crate) fn get(
    ctx: &Context,
    client: &Client,
    url: &str,
    headers: &[(reqwest::header::HeaderName, String)],
) -> Result<Response, String> {
    if let Some(e) = ctx.err() {
        return Err(format!("Get {}: {e}", go_quote(url)));
    }
    let mut req = client.get(url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().map_err(|e| request_error(url, &e))?;
    if let Some(e) = ctx.err() {
        return Err(format!("Get {}: {e}", go_quote(url)));
    }
    Ok(resp)
}

/// A body that stops with the error of the context once it is done.
pub(crate) struct CtxReader<'a, R> {
    pub(crate) ctx: &'a Context,
    pub(crate) r: R,
}

impl<R: Read> Read for CtxReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(e) = self.ctx.err() {
            return Err(io::Error::other(e.to_string()));
        }
        self.r.read(buf)
    }
}

/// `resolveRef` returns the commit SHA a ref of a repository points at.
pub fn resolve_ref(ctx: &Context, owner: &str, repo: &str, r#ref: &str) -> Result<String, String> {
    resolve_ref_with(ctx, owner, repo, r#ref, &repo_token())
}

fn resolve_ref_with(ctx: &Context, owner: &str, repo: &str, r#ref: &str, token: &str) -> Result<String, String> {
    if is_sha(r#ref) {
        return Ok(r#ref.to_string());
    }
    let fail = |why: String| format!("cannot resolve {owner}/{repo}@{}: {why}", r#ref);
    let url = format!("{}/repos/{owner}/{repo}/commits/{}", api_base(), r#ref);
    let mut headers = vec![(ACCEPT, "application/vnd.github.sha".to_string()), (USER_AGENT, "jactionlint".to_string())];
    if !token.is_empty() {
        headers.push((AUTHORIZATION, format!("Bearer {token}")));
    }
    let resp = get(ctx, http_client()?, &url, &headers).map_err(fail)?;
    let status = resp.status();
    let mut body = Vec::new();
    let _ = resp.take(1 << 10).read_to_end(&mut body);
    if status != 200 {
        return Err(fail(format!("GitHub answered {}", status_text(status))));
    }
    let sha = String::from_utf8_lossy(&body).trim().to_string();
    if !is_sha(&sha) {
        return Err(fail("unexpected answer".to_string()));
    }
    Ok(sha)
}

/// `fetchRepo` makes sure the files of the repository at the commit are in the cache and returns their directory,
/// and whether nothing was downloaded. The directory is content-addressed (owner/repo/sha), never written by a step,
/// and shared between runs.
pub fn fetch_repo(
    ctx: &Context,
    state_dir: &Path,
    owner: &str,
    repo: &str,
    sha: &str,
) -> Result<(PathBuf, bool), String> {
    fetch_repo_with(ctx, state_dir, owner, repo, sha, &repo_token())
}

fn fetch_repo_with(
    ctx: &Context,
    state_dir: &Path,
    owner: &str,
    repo: &str,
    sha: &str,
    token: &str,
) -> Result<(PathBuf, bool), String> {
    if !is_sha(sha) {
        return Err(format!("{} is not a commit SHA", go_quote(sha)));
    }
    let both = format!("{owner}{repo}");
    if both.contains(['/', '\\']) || owner.is_empty() || repo.is_empty() || both.contains("..") {
        return Err(format!("invalid repository {owner}/{repo}"));
    }
    let dir = clean_path(&state_dir.join("actions").join(go_to_lower(owner)).join(go_to_lower(repo)).join(sha));
    if is_complete(&dir) {
        return Ok((dir, true));
    }
    let mut url = format!("{}/{owner}/{repo}/tar.gz/{sha}", codeload_base());
    if !token.is_empty() {
        url = format!("{}/repos/{owner}/{repo}/tarball/{sha}", api_base());
    }
    let fail = |why: String| format!("cannot download {owner}/{repo}@{sha}: {why}");
    let resp = get_following(ctx, &url, token).map_err(fail)?;
    if resp.status() != 200 {
        return Err(fail(format!("{} (is it private? set GITHUB_TOKEN for jactionlint)", status_text(resp.status()))));
    }
    let parent = dir.parent().unwrap_or(Path::new("."));
    crate::util::create_dir_all(parent).map_err(|e| path_error("mkdir", parent, &e))?;
    let tmp = RemoveOnDrop(mkdir_temp(parent, ".incoming-")?);
    let body = CtxReader { ctx, r: resp.take(MAX_ARCHIVE_BYTES + 1) };
    extract_tar_gz(body, &tmp.0).map_err(|e| format!("cannot unpack {owner}/{repo}@{sha}: {e}"))?;
    write_marker(&tmp.0)?;
    let cached = publish(&tmp.0, &dir, &state_dir.join("actions"))?;
    Ok((dir, cached))
}

/// Moves a finished download into its place in the cache, and returns whether another job or run had already put
/// one there, which is kept: a job may be running it. Only an unfinished directory is removed first. The lock on
/// `lock_root` (the `actions` directory of the cache, or the directory of a Node.js release in the tool cache) makes
/// the check and the move one step between jobs and runs (on Unix), so that a download that finishes second never
/// removes the files of the first. v2 removes whatever is there.
pub(crate) fn publish(tmp: &Path, dir: &Path, lock_root: &Path) -> Result<bool, String> {
    let _lock = crate::cache::lock_dir(lock_root).map_err(|e| path_error("open", &lock_root.join(".lock"), &e))?;
    if is_complete(dir) {
        return Ok(true); // another job finished first
    }
    let _ = fs::remove_dir_all(dir); // an interrupted earlier attempt
    if let Err(e) = fs::rename(tmp, dir) {
        if is_complete(dir) {
            return Ok(true); // another run finished first
        }
        return Err(format!("rename {} {}: {}", tmp.display(), dir.display(), os_text(&e)));
    }
    Ok(false)
}

/// The GET of [`fetch_repo`], which follows at most 5 redirects itself, as Go's `CheckRedirect` does, and drops the
/// token at the first one, whatever host it leads to: the token is not for the storage that GitHub redirects to.
fn get_following(ctx: &Context, url: &str, token: &str) -> Result<Response, String> {
    let client = no_redirect_client()?;
    let mut url = url.to_string();
    let mut auth = !token.is_empty();
    let mut via = 0;
    loop {
        let mut headers = vec![(USER_AGENT, "jactionlint".to_string())];
        if auth {
            headers.push((AUTHORIZATION, format!("Bearer {token}")));
        }
        let resp = get(ctx, client, &url, &headers)?;
        let code = resp.status().as_u16();
        let Some(loc) = resp.headers().get(LOCATION).filter(|_| matches!(code, 301 | 302 | 303 | 307 | 308)) else {
            return Ok(resp);
        };
        let loc = String::from_utf8_lossy(loc.as_bytes()).into_owned();
        let next = reqwest::Url::parse(&url)
            .and_then(|base| base.join(&loc))
            .map_err(|e| format!("Get {}: failed to parse Location header {}: {e}", go_quote(&url), go_quote(&loc)))?;
        via += 1;
        if via > 5 {
            return Err(format!("Get {}: too many redirects", go_quote(next.as_str())));
        }
        url = next.to_string();
        auth = false;
    }
}

/// Writes the marker of a finished download into `dir`, as a new file: whatever the archive put at that name, a
/// link to a file of another cached commit say, is removed first and never written through. v2 writes through it.
pub(crate) fn write_marker(dir: &Path) -> Result<(), String> {
    let marker = dir.join(".jactionlint-complete");
    // remove_file removes a link, not what it points at; a directory stays, and the create below fails on it
    let _ = fs::remove_file(&marker);
    fs::OpenOptions::new().write(true).create_new(true).open(&marker).map_err(|e| path_error("open", &marker, &e))?;
    Ok(())
}

/// Whether the marker of a finished download is there (`os.Stat` and not a directory).
fn is_complete(dir: &Path) -> bool {
    fs::metadata(dir.join(".jactionlint-complete")).is_ok_and(|m| !m.is_dir())
}

/// A directory removed when it goes out of scope (`defer os.RemoveAll`).
pub(crate) struct RemoveOnDrop(pub(crate) PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A random suffix for a temporary name, as `os.MkdirTemp` adds.
pub(crate) fn random_suffix() -> String {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        return format!("{n}{}", std::process::id());
    }
    u32::from_le_bytes(b).to_string()
}

/// `os.MkdirTemp(dir, prefix + "*")`: the directory has the mode 0o700, so that no other user reads what goes into
/// it (an action fetched with a token, which keeps the mode once it is moved into the cache).
pub(crate) fn mkdir_temp(dir: &Path, prefix: &str) -> Result<PathBuf, String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    loop {
        let p = dir.join(format!("{prefix}{}", random_suffix()));
        match b.create(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(path_error("mkdir", &p, &e)),
        }
    }
}

/// The text of an OS error as Go prints a `syscall.Errno`: the C library's text in lower case.
pub(crate) fn os_text(e: &io::Error) -> String {
    let s = e.to_string();
    let s = match s.rfind(" (os error ") {
        Some(i) => &s[..i],
        None => &s,
    };
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `*fs.PathError`: `open /x: permission denied`.
pub(crate) fn path_error(op: &str, p: &Path, e: &io::Error) -> String {
    format!("{op} {}: {}", p.display(), os_text(e))
}

/// `filepath.Clean` on the components of a path.
pub(crate) fn clean_path(p: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            c => out.push(c),
        }
    }
    if out.is_empty() {
        return PathBuf::from(".");
    }
    out.iter().collect()
}

/// `inDir`: whether `p` is `root` or inside it, lexically (`filepath.Rel` gives no `..`).
pub(crate) fn in_dir(root: impl AsRef<Path>, p: impl AsRef<Path>) -> bool {
    let root = clean_path(root.as_ref());
    let p = clean_path(p.as_ref());
    if root.has_root() != p.has_root() {
        return false;
    }
    let base: Vec<Component> = root.components().filter(|c| *c != Component::CurDir).collect();
    let targ: Vec<Component> = p.components().filter(|c| *c != Component::CurDir).collect();
    let mut i = 0;
    while i < base.len() && i < targ.len() && base[i] == targ[i] {
        i += 1;
    }
    if base[i..].contains(&Component::ParentDir) {
        return false; // filepath.Rel fails
    }
    i == base.len() && targ.get(i) != Some(&Component::ParentDir)
}

/// `isAbsLink` reports whether a link target is absolute on any OS: a rooted path counts on Windows too, where
/// `filepath.IsAbs` wants a drive letter.
pub fn is_abs_link(target: &str) -> bool {
    Path::new(target).is_absolute() || target.starts_with('/') || target.starts_with('\\')
}

/// `path.IsAbs(name) || name == ".." || strings.HasPrefix(name, "../") || strings.Contains(name, "\x00")`.
fn unsafe_name(name: &str) -> bool {
    name.starts_with('/') || name == ".." || name.starts_with("../") || name.contains('\0')
}

/// Copies the data of an entry into a file, with the errors of Go's `io.Copy` to an `*os.File`.
pub(crate) fn copy_to_file(r: &mut impl Read, f: &mut fs::File, path: &Path) -> Result<u64, String> {
    let mut buf = vec![0u8; 64 << 10];
    let mut n = 0u64;
    loop {
        let k = match r.read(&mut buf) {
            Ok(0) => return Ok(n),
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        f.write_all(&buf[..k]).map_err(|e| path_error("write", path, &e))?;
        n += k as u64;
    }
}

/// `os.OpenFile(path, O_WRONLY|O_CREATE|O_TRUNC, mode)`.
pub(crate) fn create_file(path: &Path, mode: u32) -> Result<fs::File, String> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode);
    #[cfg(not(unix))]
    let _ = mode;
    o.open(path).map_err(|e| path_error("open", path, &e))
}

/// `os.Symlink`, with the text of Go's `*os.LinkError`.
pub(crate) fn symlink(target: &str, link: &Path) -> Result<(), String> {
    #[cfg(unix)]
    let r = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let r = std::os::windows::fs::symlink_file(target, link);
    #[cfg(not(any(unix, windows)))]
    let r: io::Result<()> = Err(io::Error::from(io::ErrorKind::Unsupported));
    r.map_err(|e| format!("symlink {target} {}: {}", link.display(), os_text(&e)))
}

/// `extractTarGz` unpacks a GitHub tarball (one top-level directory, which is dropped) into `dst`. It refuses entries
/// that would land outside `dst`, hard links, devices, and symlinks that point outside `dst`.
pub fn extract_tar_gz(r: impl Read, dst: &Path) -> Result<(), String> {
    let gz = GzReader::new(r).map_err(|e| e.to_string())?;
    let mut tr = TarReader::new(gz);
    let mut total: i64 = 0;
    let mut files = 0usize;
    let root = absolute(dst);
    let mut links: Vec<(String, String)> = Vec::new();
    while let Some(h) = tr.next().map_err(|e| e.to_string())? {
        files += 1;
        if files > MAX_ARCHIVE_FILES {
            return Err("too many files".to_string());
        }
        let unsafe_path = || format!("unsafe path {}", go_quote(&h.name));
        let name = crate::sandbox::go_clean(h.name.strip_prefix("./").unwrap_or(&h.name));
        if unsafe_name(&name) {
            return Err(unsafe_path());
        }
        // drop the top-level directory
        let Some(i) = name.find('/') else {
            continue; // the top-level directory itself, or pax headers
        };
        let name = &name[i + 1..];
        if name.is_empty() || name == "." {
            continue;
        }
        if unsafe_name(name) {
            return Err(unsafe_path());
        }
        let target = clean_path(&root.join(name));
        if !in_dir(&root, &target) {
            return Err(unsafe_path());
        }
        match h.typeflag {
            archive::TYPE_DIR => crate::util::create_dir_all(&target).map_err(|e| path_error("mkdir", &target, &e))?,
            archive::TYPE_REG => {
                total += h.size;
                if total > MAX_ARCHIVE_BYTES as i64 {
                    return Err("archive too large".to_string());
                }
                make_parent(&target)?;
                let mode = if h.mode & 0o111 != 0 { 0o755 } else { 0o644 };
                let mut f = create_file(&target, mode)?;
                copy_to_file(&mut (&mut tr).take(h.size as u64), &mut f, &target)?;
            }
            archive::TYPE_SYMLINK => links.push((name.to_string(), h.linkname.clone())),
            archive::TYPE_X_GLOBAL_HEADER | archive::TYPE_X_HEADER => {}
            _ => {
                return Err(format!(
                    "{} is a kind of file that an action repository must not contain",
                    go_quote(&h.name)
                ));
            }
        }
    }
    // Symlinks last, and only when they stay inside the directory.
    let mut made = Vec::new();
    for (name, link) in links {
        let target = clean_path(&root.join(&name));
        if is_abs_link(&link) || !link_inside(&root, &target, &link) {
            continue; // dropped: a link out of the repository is never needed to run an action
        }
        // The text of the link is checked as text; the place of the link must stay inside on disk too, where an
        // earlier link in its path can lead out.
        if !target.parent().is_some_and(|d| resolves_inside(&root, d)) {
            continue;
        }
        make_parent(&target)?;
        symlink(&link, &target)?;
        made.push(target);
    }
    // A link whose text goes through another link can lead out on disk (x/up -> .., then y -> x/up/..), whatever
    // the order of the entries: those are dropped once all are made, until none is left. v2 checks the text only.
    loop {
        let (out, kept): (Vec<PathBuf>, Vec<PathBuf>) = made.into_iter().partition(|t| !resolves_inside(&root, t));
        if out.is_empty() {
            return Ok(());
        }
        for t in &out {
            fs::remove_file(t).map_err(|e| path_error("remove", t, &e))?;
        }
        made = kept;
    }
}

/// Whether `p`, a path inside `root` as text, stays inside `root` on disk: the links on its way are followed, as
/// the system would follow them, and what does not exist is taken as text. A link that is absolute, or a chain of
/// more than 40 links, counts as leading out.
pub(crate) fn resolves_inside(root: &Path, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(root) else {
        return false;
    };
    let mut todo: std::collections::VecDeque<std::ffi::OsString> = std::collections::VecDeque::new();
    let push_front = |todo: &mut std::collections::VecDeque<std::ffi::OsString>, p: &Path| -> bool {
        let mut parts = Vec::new();
        for c in p.components() {
            match c {
                Component::Normal(n) => parts.push(n.to_os_string()),
                Component::ParentDir => parts.push("..".into()),
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => return false,
            }
        }
        for c in parts.into_iter().rev() {
            todo.push_front(c);
        }
        true
    };
    if !push_front(&mut todo, rel) {
        return false;
    }
    let mut cur = root.to_path_buf();
    let mut depth = 0usize;
    let mut hops = 0;
    while let Some(c) = todo.pop_front() {
        if c == ".." {
            if depth == 0 {
                return false;
            }
            cur.pop();
            depth -= 1;
            continue;
        }
        let next = cur.join(&c);
        match fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() => {
                hops += 1;
                let Ok(link) = fs::read_link(&next) else {
                    return false;
                };
                if hops > 40 || is_abs_link(&link.to_string_lossy()) || !push_front(&mut todo, &link) {
                    return false;
                }
            }
            _ => {
                cur = next;
                depth += 1;
            }
        }
    }
    true
}

/// Whether a link at `target` to `link` resolves inside `root`, lexically.
pub(crate) fn link_inside(root: &Path, target: &Path, link: &str) -> bool {
    let resolved = if Path::new(link).is_absolute() {
        PathBuf::from(link)
    } else {
        target.parent().unwrap_or(Path::new(".")).join(link)
    };
    in_dir(root, clean_path(&resolved))
}

pub(crate) fn make_parent(p: &Path) -> Result<(), String> {
    match p.parent() {
        Some(d) => crate::util::create_dir_all(d).map_err(|e| path_error("mkdir", d, &e)),
        None => Ok(()),
    }
}

/// `filepath.Abs`, which never fails here: the path cleaned, joined to the working directory when it is relative.
pub(crate) fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return clean_path(p);
    }
    match std::env::current_dir() {
        Ok(wd) => clean_path(&wd.join(p)),
        Err(_) => clean_path(p),
    }
}

#[cfg(test)]
pub(crate) mod tests;
