//! Helpers of the runner for what Go's standard library gives it: `path/filepath` on paths held as strings, the home
//! directory, and the texts of OS errors.

#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use crate::sandbox::go_clean;

/// `filepath.Join`: the non-empty parts joined with `/` and cleaned; "" when every part is empty.
pub(crate) fn join(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    go_clean(&parts.join("/"))
}

/// `filepath.Join(a, b)`.
pub(crate) fn join2(a: &str, b: &str) -> String {
    join(&[a, b])
}

/// `filepath.Clean`.
pub(crate) fn clean(p: &str) -> String {
    go_clean(p)
}

/// [`clean`] of a `/`-separated path held as bytes, which need not be UTF-8 (a name of the file system on Unix).
pub(crate) fn clean_bytes(p: &[u8]) -> Vec<u8> {
    if p.is_empty() {
        return b".".to_vec();
    }
    let rooted = p.starts_with(b"/");
    let mut out: Vec<&[u8]> = Vec::new();
    for part in p.split(|&c| c == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if out.last().is_some_and(|l| *l != b"..") {
                    out.pop();
                } else if !rooted {
                    out.push(b"..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join(&b'/');
    match (rooted, joined.is_empty()) {
        (true, _) => [&b"/"[..], &joined].concat(),
        (false, true) => b".".to_vec(),
        (false, false) => joined,
    }
}

/// `filepath.Dir`.
pub(crate) fn dir(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => go_clean(&p[..=i]),
        None => ".".to_string(),
    }
}

/// `filepath.Base`.
pub(crate) fn base(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/".to_string();
    }
    match t.rfind('/') {
        Some(i) => t[i + 1..].to_string(),
        None => t.to_string(),
    }
}

/// `filepath.Ext`.
pub(crate) fn ext(p: &str) -> &str {
    let b = p.rfind('/').map_or(p, |i| &p[i + 1..]);
    match b.rfind('.') {
        Some(i) => &b[i..],
        None => "",
    }
}

/// `filepath.IsAbs`.
pub(crate) fn is_abs(p: &str) -> bool {
    Path::new(p).is_absolute()
}

/// `filepath.Abs`.
pub(crate) fn abs(p: &str) -> Result<String, String> {
    if is_abs(p) {
        return Ok(go_clean(p));
    }
    let wd = std::env::current_dir().map_err(|e| format!("getwd: {}", os_text(&e)))?;
    Ok(join2(&wd.to_string_lossy(), p))
}

/// `filepath.Rel`: the path of `targ` relative to `basepath`, or `None` where Go returns an error.
pub(crate) fn rel(basepath: &str, targ: &str) -> Option<String> {
    let b = go_clean(basepath);
    let t = go_clean(targ);
    if t == b {
        return Some(".".to_string());
    }
    let b = if b == "." { String::new() } else { b };
    if b.starts_with('/') != t.starts_with('/') {
        return None;
    }
    let bp: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    let tp: Vec<&str> = t.split('/').filter(|s| !s.is_empty()).collect();
    let mut i = 0;
    while i < bp.len() && i < tp.len() && bp[i] == tp[i] {
        i += 1;
    }
    if bp[i..].contains(&"..") {
        return None;
    }
    let mut out: Vec<&str> = vec![".."; bp.len() - i];
    out.extend(&tp[i..]);
    if out.is_empty() {
        return Some(".".to_string());
    }
    Some(out.join("/"))
}

/// `inDir`: whether `p` is `root` or inside it, lexically. filepath.Rel of the platform, as in v2: on Windows `\`
/// separates too and the volumes are compared without regard to case.
pub(crate) fn in_dir(root: &str, p: &str) -> bool {
    jactionlint_config::gopath::rel(root, p).is_some_and(|r| !leaves_dir(&r))
}

/// Whether a relative path, as [`rel`] or `filepath.Rel` make it, leaves the directory it is relative to: its first
/// component is `..`. A name that only starts with two dots, such as `..foo`, is in the directory.
pub(crate) fn leaves_dir(r: &str) -> bool {
    let sep = jactionlint_config::gopath::SEPARATOR;
    r == ".." || r.starts_with("../") || r.strip_prefix("..").is_some_and(|rest| rest.starts_with(sep))
}

/// `filepath.EvalSymlinks` of a path that exists: the real path (not a verbatim one on Windows).
pub(crate) fn eval_symlinks(p: &str) -> Option<String> {
    jactionlint_config::gopath::eval_symlinks(p).ok()
}

/// `userHome`: `os.UserHomeDir`, or "".
pub(crate) fn user_home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// The text of an OS error as Go prints a `syscall.Errno`: the C library's text in lower case.
pub(crate) fn os_text(e: &std::io::Error) -> String {
    crate::fetch::os_text(e)
}

/// `*fs.PathError`: `open /x: permission denied`.
pub(crate) fn path_error(op: &str, p: &str, e: &std::io::Error) -> String {
    format!("{op} {p}: {}", os_text(e))
}

/// `os.MkdirAll(p, 0o755)` with Go's error text.
pub(crate) fn mkdir_all(p: &str) -> Result<(), String> {
    create_dir_all(p).map_err(|e| path_error("mkdir", p, &e))
}

/// `os.MkdirAll(p, 0o755)`: the directories it creates have the mode 0o755 (less the umask), where
/// `std::fs::create_dir_all` gives 0o777.
pub(crate) fn create_dir_all(p: impl AsRef<Path>) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o755);
    }
    b.create(p)
}

/// `os.WriteFile` with the mode for a new file and Go's error text.
pub(crate) fn write_file(p: &str, data: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = o.open(p).map_err(|e| path_error("open", p, &e))?;
    f.write_all(data).map_err(|e| path_error("write", p, &e))
}

/// Writes a new file at `p` in a directory that steps can write to: whatever a step left at that path (a link to a
/// file of this machine, say) is removed first, and the file is created exclusively, so the write never goes through
/// a link. A link planted again in between makes it fail instead. A directory at `p` is not removed.
pub(crate) fn write_new_file(p: &str, data: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    if std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir()) {
        std::fs::remove_file(p).map_err(|e| path_error("remove", p, &e))?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = o.open(p).map_err(|e| path_error("open", p, &e))?;
    f.write_all(data).map_err(|e| path_error("write", p, &e))
}

/// `os.ReadFile` of a file that a step could have replaced: on Unix the open does not block, and anything but a
/// regular file is refused before it is read. A named pipe with no writer would otherwise block the runner for ever,
/// outside the step and its timeout, and a device such as /dev/zero would never end. A link is followed, as in v2;
/// a file under a directory whose links must not lead out of it, such as the action.yml of a local action, is read
/// with [`read_file_beneath`]. v2 reads whatever is there.
pub(crate) fn read_regular_file(p: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NONBLOCK);
    }
    let mut f = o.open(p)?;
    let st = f.metadata()?;
    if !st.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut b = Vec::with_capacity(usize::try_from(st.len()).unwrap_or(0));
    f.read_to_end(&mut b)?;
    Ok(b)
}

/// The error of [`open_file_beneath`] for a path that leaves its root through a link.
#[derive(Debug)]
pub(crate) struct LeadsOutside;

impl std::fmt::Display for LeadsOutside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a symbolic link on the way leads out of the directory it must stay in")
    }
}

impl std::error::Error for LeadsOutside {}

/// Whether an error of [`open_file_beneath`] is [`LeadsOutside`].
pub(crate) fn leads_outside(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|x| x.is::<LeadsOutside>())
}

/// Opens the regular file at `rel` (a `/`-separated path) under `root` for reading, for a file that the repository
/// or a step could have made a link, such as the action.yml of a local action. A link on the way is followed only
/// while it stays under `root`: one whose target is absolute, or whose `..` climbs above `root`, is refused with
/// [`LeadsOutside`], so the runner never reads a file of this machine through it. A chain of more than 40 links is
/// refused too. On Unix the walk opens one name at a time from directory handles without following a link (`openat`
/// with `O_NOFOLLOW`) and reads each link itself, so a link that a step puts in place while the runner walks is
/// checked like any other. Elsewhere the path is resolved and must lie in the resolved `root`. The open does not
/// block on a named pipe, and anything but a regular file is refused, as [`read_regular_file`] does. `root` itself
/// is opened as it is.
pub(crate) fn open_file_beneath(root: &str, rel: &str) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        let f = std::fs::File::from(walk_beneath(root, rel, false)?);
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(f)
    }
    #[cfg(not(unix))]
    {
        let real_root = std::fs::canonicalize(root)?;
        let p = std::fs::canonicalize(Path::new(root).join(rel))?;
        if !p.starts_with(&real_root) {
            return Err(std::io::Error::other(LeadsOutside));
        }
        let f = std::fs::File::open(&p)?;
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(f)
    }
}

/// The directory at `rel` (a `/`-separated path; `.` or "" is `root`) under `root`, walked as [`open_file_beneath`]
/// walks a path: a link on the way, the last name included, is followed only while it stays under `root`, and one
/// that leads out is refused with [`LeadsOutside`].
#[cfg(unix)]
pub(crate) fn open_dir_beneath(root: &str, rel: &str) -> std::io::Result<BeneathDir> {
    walk_beneath(root, rel, true).map(BeneathDir)
}

/// The walk of [`open_file_beneath`] and [`open_dir_beneath`]: the last name is opened as a file (without blocking on
/// a named pipe; the caller checks what it is) or, with `dir`, as a directory.
#[cfg(unix)]
fn walk_beneath(root: &str, rel: &str, dir: bool) -> std::io::Result<std::os::fd::OwnedFd> {
    walk_from(BeneathDir(open_at(None, root, libc::O_RDONLY | libc::O_DIRECTORY, 0)?), rel, dir)
}

/// [`walk_beneath`] from the directory `start`, which the walk must stay in.
#[cfg(unix)]
fn walk_from(start: BeneathDir, rel: &str, dir: bool) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::collections::VecDeque;
    let outside = || std::io::Error::other(LeadsOutside);
    let mut stack = vec![start];
    let mut todo: VecDeque<OsString> = path_names(OsStr::new(rel)).map(OsStr::to_os_string).collect();
    let mut hops = 0;
    while let Some(name) = todo.pop_front() {
        if name == ".." {
            if stack.len() == 1 {
                return Err(outside());
            }
            stack.pop();
            continue;
        }
        let Some(top) = stack.last() else { return Err(outside()) };
        let last = todo.is_empty() && !dir;
        let flags = if last {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW
        };
        match open_at(Some(&top.0), &name, flags, 0) {
            Ok(fd) if last => return Ok(fd),
            Ok(fd) => stack.push(BeneathDir(fd)),
            Err(e) => {
                // ELOOP (ENOTDIR with O_DIRECTORY, EMLINK on FreeBSD) for a link: its target is walked in its place
                let Some(target) = top.read_link(&name) else { return Err(e) };
                hops += 1;
                if hops > 40 {
                    return Err(std::io::Error::from_raw_os_error(libc::ELOOP));
                }
                if target.as_bytes().starts_with(b"/") {
                    return Err(outside());
                }
                for n in target.as_bytes().split(|b| *b == b'/').rev() {
                    if !n.is_empty() && n != b"." {
                        todo.push_front(OsStr::from_bytes(n).to_os_string());
                    }
                }
            }
        }
    }
    // `rel` names `root` or a directory under it
    match stack.pop() {
        Some(d) if dir => Ok(d.0),
        _ => Err(std::io::Error::other("not a regular file")),
    }
}

/// [`open_file_beneath`], then the whole file.
pub(crate) fn read_file_beneath(root: &str, rel: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut f = open_file_beneath(root, rel)?;
    let mut b = Vec::with_capacity(usize::try_from(f.metadata()?.len()).unwrap_or(0));
    f.read_to_end(&mut b)?;
    Ok(b)
}

/// `os.RemoveAll` of a directory that steps could write in (the run directory, the home): a link is removed, not
/// followed, and a path that does not exist is not an error. On Unix the tree is removed through directory handles
/// with a work list ([`BeneathDir::remove_all`]), so a tree deeper than the stack, which a step can make by changing
/// directories, does not abort the runner, where `std::fs::remove_dir_all` recurses once per level. Elsewhere it is
/// `std::fs::remove_dir_all`, which on Windows is iterative.
pub(crate) fn remove_tree(p: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let name = base(p);
        if check_name(&name).is_ok() {
            return match BeneathDir::open(&dir(p), "", false) {
                Ok(d) => d.remove_all(&name),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            };
        }
    }
    match std::fs::remove_dir_all(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// A directory opened under a root one name at a time, without following a link, for the runner to write in a
/// directory that steps can change while it works there (a `background: true` step, say). A path checked by name
/// and then opened by name can meet a link put in its place between the two; a write through such a directory
/// handle cannot.
#[cfg(unix)]
pub(crate) struct BeneathDir(std::os::fd::OwnedFd);

#[cfg(unix)]
impl BeneathDir {
    /// Opens `rel` (a `/`-separated path relative to `root`; `.` or "" is the root itself) under `root`. Each name
    /// of `rel` must be a directory and not a link, and none may be `..`; with `create`, a missing one is made with
    /// the mode 0o755 (less the umask), as `os.MkdirAll` makes it. `root` itself is opened as it is. The names are
    /// taken as bytes, so a name that is not UTF-8 is opened as it is.
    pub(crate) fn open(root: &str, rel: impl AsRef<OsStr>, create: bool) -> std::io::Result<BeneathDir> {
        let mut d = BeneathDir(open_at(None, root, libc::O_RDONLY | libc::O_DIRECTORY, 0)?);
        for n in path_names(rel.as_ref()) {
            d = d.subdir(n, create)?;
        }
        Ok(d)
    }

    fn subdir(&self, name: &OsStr, create: bool) -> std::io::Result<BeneathDir> {
        use std::os::fd::AsRawFd;
        check_name(name)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
        let link = |e: std::io::Error| {
            if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                let name = name.to_string_lossy();
                std::io::Error::other(format!("{name} in its path is a symbolic link or not a directory"))
            } else {
                e
            }
        };
        match open_at(Some(&self.0), name, flags, 0) {
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                let c = c_name(name)?;
                // SAFETY: a valid descriptor and C string; the result is checked
                if unsafe { libc::mkdirat(self.0.as_raw_fd(), c.as_ptr(), 0o755) } != 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
                open_at(Some(&self.0), name, flags, 0).map(BeneathDir).map_err(link)
            }
            r => r.map(BeneathDir).map_err(link),
        }
    }

    /// Opens the regular file `name` of the directory for writing, without following a link and without blocking on
    /// a named pipe: created with `mode` (less the umask) when it does not exist; with `excl` it must not, otherwise
    /// it is truncated. Whatever is not a regular file is refused.
    pub(crate) fn create_file(&self, name: impl AsRef<OsStr>, mode: u32, excl: bool) -> std::io::Result<std::fs::File> {
        let name = name.as_ref();
        check_name(name)?;
        let mut flags = libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if excl {
            flags |= libc::O_EXCL;
        }
        let f = std::fs::File::from(open_at(Some(&self.0), name, flags, mode)?);
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        if !excl {
            f.set_len(0)?;
        }
        Ok(f)
    }

    /// `os.Remove` of the name in the directory: a file, a link or an empty directory; an error is ignored.
    pub(crate) fn remove(&self, name: impl AsRef<OsStr>) {
        use std::os::fd::AsRawFd;
        let Ok(c) = c_name(name) else { return };
        // SAFETY: a valid descriptor and C string
        unsafe {
            if libc::unlinkat(self.0.as_raw_fd(), c.as_ptr(), 0) != 0 {
                libc::unlinkat(self.0.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR);
            }
        }
    }

    /// `unlinkat` of the name in the directory: a file or a link (not what it leads to), never a directory.
    pub(crate) fn unlink(&self, name: impl AsRef<OsStr>) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        check_name(&name)?;
        let c = c_name(name)?;
        // SAFETY: a valid descriptor and C string; the result is checked
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), c.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `os.Mkdir` of the name in the directory, with the mode 0o755 (less the umask); it must not exist.
    pub(crate) fn make_dir(&self, name: &str) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        check_name(name)?;
        let c = c_name(name)?;
        // SAFETY: a valid descriptor and C string; the result is checked
        if unsafe { libc::mkdirat(self.0.as_raw_fd(), c.as_ptr(), 0o755) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether the directory holds `name`, of any type; a link is not followed.
    pub(crate) fn exists(&self, name: &str) -> std::io::Result<bool> {
        use std::os::fd::AsRawFd;
        check_name(name)?;
        let c = c_name(name)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a valid descriptor, C string and buffer; the result is checked
        if unsafe { libc::fstatat(self.0.as_raw_fd(), c.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } == 0 {
            return Ok(true);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::NotFound { Ok(false) } else { Err(e) }
    }

    /// `os.RemoveAll` of the name in the directory: a link is removed, not what it leads to, and a directory is
    /// emptied through handles opened without following a link. A name that does not exist is not an error.
    pub(crate) fn remove_all(&self, name: &str) -> std::io::Result<()> {
        check_name(name)?;
        self.remove_all_c(&c_name(name)?)
    }

    /// Opens `rel` (a `/`-separated path; `.` or "" is this directory, opened again) under this directory as
    /// [`BeneathDir::open`] opens it under a root: each name must be a directory and not a link, and with `create`
    /// a missing one is made.
    pub(crate) fn open_beneath(&self, rel: &str, create: bool) -> std::io::Result<BeneathDir> {
        let mut d: Option<BeneathDir> = None;
        for n in path_names(OsStr::new(rel)) {
            let next = d.as_ref().unwrap_or(self).subdir(n, create)?;
            d = Some(next);
        }
        match d {
            Some(d) => Ok(d),
            None => Ok(BeneathDir(self.0.try_clone()?)),
        }
    }

    /// Opens the regular file `name` of the directory for reading and writing, without following a link, without
    /// blocking on a named pipe and without truncating it: created with `mode` (less the umask) when it does not
    /// exist; with `excl` it must not. Whatever is not a regular file is refused.
    pub(crate) fn open_rw(&self, name: &str, mode: u32, excl: bool) -> std::io::Result<std::fs::File> {
        check_name(name)?;
        let mut flags = libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if excl {
            flags |= libc::O_EXCL;
        }
        let f = std::fs::File::from(open_at(Some(&self.0), name, flags, mode)?);
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(f)
    }

    /// `os.Rename` of `from`, a name in the directory, to `to`, a name in the directory `into`: a link at either is
    /// renamed or replaced, not followed.
    pub(crate) fn rename_into(&self, from: &str, into: &BeneathDir, to: &str) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        check_name(from)?;
        check_name(to)?;
        let (f, t) = (c_name(from)?, c_name(to)?);
        // SAFETY: valid descriptors and C strings; the result is checked
        if unsafe { libc::renameat(self.0.as_raw_fd(), f.as_ptr(), into.0.as_raw_fd(), t.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `os.MkdirTemp` in the directory: makes a new directory named `prefix` and a random suffix, with the mode
    /// 0o700 (less the umask), and returns its name.
    pub(crate) fn make_temp_dir(&self, prefix: &str) -> std::io::Result<String> {
        use std::os::fd::AsRawFd;
        loop {
            let name = format!("{prefix}{}", crate::fetch::random_suffix());
            check_name(&name)?;
            let c = c_name(&name)?;
            // SAFETY: a valid descriptor and C string; the result is checked
            if unsafe { libc::mkdirat(self.0.as_raw_fd(), c.as_ptr(), 0o700) } == 0 {
                return Ok(name);
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
    }

    /// Writes the file `name` of the directory with `data` as a new file that replaces what was there (a file, a
    /// link, a named pipe) without following a link or writing through a hard link: the data goes to a new file of a
    /// random name, which is then renamed over `name`. A directory at `name` is not replaced.
    pub(crate) fn replace_file(&self, name: &str, data: &[u8], mode: u32) -> std::io::Result<()> {
        use std::io::Write;
        check_name(name)?;
        let tmp = loop {
            let t = format!("{name}.{}.tmp", crate::fetch::random_suffix());
            match self.create_file(&t, mode, true) {
                Ok(f) => break (t, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        let (t, mut f) = tmp;
        let r = f.write_all(data).and_then(|()| self.rename(&t, name));
        if r.is_err() {
            self.remove(&t);
        }
        r
    }

    /// `os.Rename` of `from` to `to`, both names in the directory: a link at either is renamed or replaced, not
    /// followed.
    pub(crate) fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        check_name(from)?;
        check_name(to)?;
        let (f, t) = (c_name(from)?, c_name(to)?);
        let fd = self.0.as_raw_fd();
        // SAFETY: a valid descriptor and C strings; the result is checked
        if unsafe { libc::renameat(fd, f.as_ptr(), fd, t.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether `name` in the directory is a regular file; a link is not followed, so it is not one.
    pub(crate) fn is_file(&self, name: &str) -> bool {
        use std::os::fd::AsRawFd;
        let Ok(c) = c_name(name) else { return false };
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a valid descriptor, C string and buffer; the result is checked
        if unsafe { libc::fstatat(self.0.as_raw_fd(), c.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return false;
        }
        // SAFETY: fstatat filled it
        unsafe { st.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFREG
    }

    /// [`BeneathDir::remove_all`] of a name. The levels of the tree are a work list and not calls, so a tree deeper
    /// than the stack, which a step can make by changing directories, is removed as any other. Each level holds its
    /// open directory until it is empty, as `os.RemoveAll` does, so the depth is bounded by the number of open files
    /// (an error, not an abort).
    fn remove_all_c(&self, c: &std::ffi::CStr) -> std::io::Result<()> {
        /// A directory being emptied: its handle, its name in the directory above and the names still in it, the
        /// next one last.
        struct Level {
            dir: BeneathDir,
            name: std::ffi::CString,
            names: Vec<std::ffi::CString>,
        }
        let level = |dir: BeneathDir, name: &std::ffi::CStr| -> std::io::Result<Level> {
            let mut names = dir.names()?;
            names.reverse();
            Ok(Level { dir, name: name.to_owned(), names })
        };
        let Some(sub) = self.unlink_or_open(c)? else { return Ok(()) };
        let mut stack = vec![level(sub, c)?];
        while let Some(top) = stack.last_mut() {
            if let Some(n) = top.names.pop() {
                if let Some(sub) = top.dir.unlink_or_open(&n)? {
                    let next = level(sub, &n)?;
                    stack.push(next);
                }
                continue;
            }
            let Some(done) = stack.pop() else { break };
            drop(done.dir);
            stack.last().map_or(self, |l| &l.dir).remove_dir_c(&done.name)?;
        }
        Ok(())
    }

    /// Removes the name of the directory when it is not a directory (a link is removed, not followed), and opens it,
    /// without following a link, when it is one; `None` when nothing is left to remove.
    fn unlink_or_open(&self, c: &std::ffi::CStr) -> std::io::Result<Option<BeneathDir>> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let fd = self.0.as_raw_fd();
        // SAFETY: a valid descriptor and C string; the result is checked
        if unsafe { libc::unlinkat(fd, c.as_ptr(), 0) } == 0 {
            return Ok(None);
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::ENOENT) => return Ok(None),
            // a directory: EISDIR on Linux, EPERM on macOS
            Some(libc::EISDIR | libc::EPERM) => {}
            _ => return Err(e),
        }
        // SAFETY: as above
        let sub = unsafe {
            libc::openat(fd, c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if sub < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: sub was just opened and is owned by nothing else
        Ok(Some(BeneathDir(unsafe { OwnedFd::from_raw_fd(sub) })))
    }

    /// Removes the empty directory `c` of the directory; one that is gone already is not an error.
    fn remove_dir_c(&self, c: &std::ffi::CStr) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid descriptor and C string; the result is checked
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e);
            }
        }
        Ok(())
    }

    /// The names in the directory, without `.` and `..`, in the order the directory gives them. An error to read the
    /// directory is an error, not the end of the listing.
    fn names(&self) -> std::io::Result<Vec<std::ffi::CString>> {
        use std::os::fd::AsRawFd;
        // SAFETY: dup of a valid descriptor; fdopendir takes the copy, which closedir closes
        let d = unsafe { libc::dup(self.0.as_raw_fd()) };
        if d < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let dp = unsafe { libc::fdopendir(d) };
        if dp.is_null() {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(d) };
            return Err(e);
        }
        // the copy shares the offset of the descriptor, which an earlier listing left at the end
        // SAFETY: dp is an open directory stream
        unsafe { libc::rewinddir(dp) };
        // SAFETY: dp is an open directory stream, closed just after
        let names = unsafe { read_names(dp) };
        // SAFETY: dp is open and not used after
        unsafe { libc::closedir(dp) };
        names
    }

    /// The entries of the directory, sorted by name (as bytes, as Go sorts them), with their kind; a link is not
    /// followed, so it is [`EntryKind::Other`]. A name that is gone by the time it is looked at is left out. The
    /// names are those of the file system, which on Unix need not be UTF-8.
    pub(crate) fn entries(&self) -> std::io::Result<Vec<(OsString, EntryKind)>> {
        use std::os::fd::AsRawFd;
        let mut v = Vec::new();
        for c in self.names()? {
            let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: a valid descriptor, C string and buffer; the result is checked
            if unsafe { libc::fstatat(self.0.as_raw_fd(), c.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0
            {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::NotFound {
                    continue;
                }
                return Err(e);
            }
            // SAFETY: fstatat filled it
            let mode = unsafe { st.assume_init() }.st_mode & libc::S_IFMT;
            let kind = match mode {
                libc::S_IFDIR => EntryKind::Dir,
                libc::S_IFREG => EntryKind::File,
                _ => EntryKind::Other,
            };
            v.push((OsString::from_vec(c.into_bytes()), kind));
        }
        v.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(v)
    }

    /// Opens the directory `name` of the directory, which must be a directory and not a link.
    pub(crate) fn open_dir(&self, name: impl AsRef<OsStr>) -> std::io::Result<BeneathDir> {
        self.subdir(name.as_ref(), false)
    }

    /// Opens the regular file `name` of the directory for reading, without following a link and without blocking on
    /// a named pipe. Whatever is not a regular file is refused.
    pub(crate) fn open_file(&self, name: impl AsRef<OsStr>) -> std::io::Result<std::fs::File> {
        let name = name.as_ref();
        check_name(name)?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let f = std::fs::File::from(open_at(Some(&self.0), name, flags, 0)?);
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(f)
    }

    /// Opens the regular file at `rel` (a `/`-separated path) under the directory for reading, as
    /// [`open_file_beneath`] opens one under a root: a link on the way is followed only while it stays in the
    /// directory, and one that leads out is refused with [`LeadsOutside`].
    pub(crate) fn open_file_beneath(&self, rel: &str) -> std::io::Result<std::fs::File> {
        let f = std::fs::File::from(walk_from(BeneathDir(self.0.try_clone()?), rel, false)?);
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(f)
    }

    /// The target of the link `name` in the directory; None when it is not a link (or is gone).
    pub(crate) fn read_link(&self, name: impl AsRef<OsStr>) -> Option<OsString> {
        use std::os::fd::AsRawFd;
        let c = c_name(name).ok()?;
        let mut buf = vec![0u8; 4096];
        loop {
            // SAFETY: a valid descriptor, C string and buffer of that length; the result is checked
            let n = unsafe { libc::readlinkat(self.0.as_raw_fd(), c.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
            let n = usize::try_from(n).ok()?;
            if n < buf.len() {
                buf.truncate(n);
                return Some(OsString::from_vec(buf));
            }
            // the target may have been cut: read it again with room for more
            buf.resize(buf.len() * 2, 0);
        }
    }

    /// Copies the tree of the directory into `dst`, an empty directory: directories, regular files (with their
    /// permission bits) and links, as links whose targets are not followed; named pipes, sockets and devices are left
    /// out. Every name is opened from the handle of its directory without following a link, so a link that a step
    /// puts in the place of a directory or a file while the copy runs fails the copy (or is copied as a link) instead
    /// of having the runner read what it leads to, and a named pipe does not block it. The levels of the tree are a
    /// work list and not calls, so a tree deeper than the stack does not abort the runner.
    pub(crate) fn copy_tree_into(&self, dst: &BeneathDir) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let level = |src: BeneathDir, dst: BeneathDir| -> std::io::Result<_> {
            let ents = src.entries()?.into_iter();
            Ok((src, dst, ents))
        };
        let mut stack = vec![level(BeneathDir(self.0.try_clone()?), BeneathDir(dst.0.try_clone()?))?];
        while let Some((src, dst, ents)) = stack.last_mut() {
            let Some((name, kind)) = ents.next() else {
                stack.pop();
                continue;
            };
            match kind {
                EntryKind::Dir => {
                    let sub = src.open_dir(&name)?;
                    let out = dst.subdir(&name, true)?;
                    let next = level(sub, out)?;
                    stack.push(next);
                }
                EntryKind::File => {
                    let mut input = src.open_file(&name)?;
                    let mode = input.metadata()?.permissions().mode() & 0o777;
                    let mut out = dst.create_file(&name, mode, true)?;
                    std::io::copy(&mut input, &mut out)?;
                }
                EntryKind::Other => {
                    if let Some(target) = src.read_link(&name) {
                        dst.symlink(target, &name)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Makes the link `name` in the directory, which leads to `target`.
    pub(crate) fn symlink(&self, target: impl AsRef<OsStr>, name: impl AsRef<OsStr>) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        check_name(&name)?;
        let (t, c) = (c_name(target)?, c_name(name)?);
        // SAFETY: a valid descriptor and C strings; the result is checked
        if unsafe { libc::symlinkat(t.as_ptr(), self.0.as_raw_fd(), c.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The names that `readdir` gives for the directory stream `dp`, without `.` and `..`. `readdir` returns null both
/// at the end of the directory and on an error, and only an error sets `errno`: it is cleared before each call, so
/// that a read that fails (an I/O error, say) makes the listing an error instead of a part of the directory that
/// looks whole.
///
/// # Safety
///
/// `dp` must be an open directory stream.
#[cfg(unix)]
unsafe fn read_names(dp: *mut libc::DIR) -> std::io::Result<Vec<std::ffi::CString>> {
    let mut names = Vec::new();
    loop {
        // SAFETY: the errno of this thread; dp is an open directory stream, and the entry is read before the next
        // call
        let ent = unsafe {
            *errno_location() = 0;
            libc::readdir(dp)
        };
        if ent.is_null() {
            // SAFETY: as above
            return match unsafe { *errno_location() } {
                0 => Ok(names),
                e => Err(std::io::Error::from_raw_os_error(e)),
            };
        }
        // SAFETY: readdir returned an entry, whose name is a C string
        let n = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        if n.to_bytes() != b"." && n.to_bytes() != b".." {
            names.push(n.to_owned());
        }
    }
}

/// The address of the `errno` of the calling thread.
#[cfg(unix)]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: each returns the address of the errno of the calling thread
    unsafe {
        #[cfg(any(target_os = "linux", target_os = "emscripten", target_os = "fuchsia"))]
        return libc::__errno_location();
        #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
        return libc::__errno();
        #[cfg(any(target_vendor = "apple", target_os = "freebsd", target_os = "dragonfly"))]
        return libc::__error();
        #[cfg(any(target_os = "solaris", target_os = "illumos"))]
        return libc::___errno();
    }
}

/// What [`BeneathDir::entries`] says an entry is.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Dir,
    File,
    /// A link, a named pipe, a socket or a device.
    Other,
}

#[cfg(unix)]
fn check_name(name: impl AsRef<OsStr>) -> std::io::Result<()> {
    let b = name.as_ref().as_bytes();
    if b.is_empty() || b == b"." || b == b".." || b.contains(&b'/') {
        let q = jactionlint_core::gofmt::go_quote(&name.as_ref().to_string_lossy());
        return Err(std::io::Error::other(format!("{q} is not a name in the directory")));
    }
    Ok(())
}

#[cfg(unix)]
fn c_name(s: impl AsRef<OsStr>) -> std::io::Result<std::ffi::CString> {
    std::ffi::CString::new(s.as_ref().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

/// The names of a `/`-separated path, as bytes, without the empty ones and `.`.
#[cfg(unix)]
fn path_names(rel: &OsStr) -> impl Iterator<Item = &OsStr> {
    rel.as_bytes().split(|b| *b == b'/').filter(|n| !n.is_empty() && *n != b".").map(OsStr::from_bytes)
}

/// `open` (no directory) or `openat`, close-on-exec.
#[cfg(unix)]
fn open_at(
    dir: Option<&std::os::fd::OwnedFd>,
    name: impl AsRef<OsStr>,
    flags: i32,
    mode: u32,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let c = c_name(name)?;
    // SAFETY: c is a valid C string and dir an open descriptor; the result is checked
    let fd = unsafe {
        match dir {
            Some(d) => libc::openat(d.as_raw_fd(), c.as_ptr(), flags | libc::O_CLOEXEC, mode as libc::c_uint),
            None => libc::open(c.as_ptr(), flags | libc::O_CLOEXEC, mode as libc::c_uint),
        }
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd was just opened and is owned by nothing else
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `strings.TrimSpace`.
pub(crate) fn trim_space(s: &str) -> &str {
    s.trim_matches(jactionlint_workflow::ast::go_space)
}

/// `strings.Fields`.
pub(crate) fn fields(s: &str) -> Vec<&str> {
    s.split(jactionlint_workflow::ast::go_space).filter(|f| !f.is_empty()).collect()
}

/// `strings.EqualFold`.
pub(crate) fn equal_fold(a: &str, b: &str) -> bool {
    jactionlint_core::gofmt::go_equal_fold(a, b)
}

/// `strings.ToLower`.
pub(crate) fn lower(s: &str) -> String {
    jactionlint_core::gofmt::go_to_lower(s)
}

/// `strings.ToUpper`.
pub(crate) fn upper(s: &str) -> String {
    jactionlint_core::gofmt::go_to_upper(s)
}

/// `%v` of a float64.
pub(crate) fn fmt_float(f: f64) -> String {
    jactionlint_core::gofmt::go_format_float(f)
}

/// `relPath`: the path relative to the root with slashes, or the path as it is when it is not under the root.
pub(crate) fn relpath(root: &str, p: &str) -> String {
    // filepath.Rel of the platform, then filepath.ToSlash: on Windows `\` separates too and the volumes are compared
    // without regard to case
    match jactionlint_config::gopath::rel(root, p) {
        Some(r) if !r.starts_with("..") => jactionlint_config::gopath::to_slash(&r),
        _ => p.to_string(),
    }
}

/// Makes a chain of `depth` directories named `d` under `root`, one inside the other, with a file `f` in the last
/// one, through directory handles (`mkdirat`), as a step can make it by changing directories: the path of the last
/// one is far longer than `PATH_MAX`.
#[cfg(all(test, unix))]
pub(crate) fn deep_tree(root: &Path, depth: usize) {
    let mut d = BeneathDir::open(&root.to_string_lossy(), "", false).unwrap();
    for _ in 0..depth {
        d.make_dir("d").unwrap();
        d = d.open_dir("d").unwrap();
    }
    d.create_file("f", 0o644, true).unwrap();
}

/// Runs `f` on a thread with a stack of 256 KiB, far less than a walk with one call for each level of [`deep_tree`]
/// needs. It makes sure first that the process may hold a directory open for each level.
#[cfg(all(test, unix))]
pub(crate) fn on_small_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a valid buffer. A limit that cannot be raised makes the walks fail with EMFILE, which the test reports.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_cur < 8192 {
            lim.rlim_cur = lim.rlim_max.min(8192);
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
        }
    }
    std::thread::scope(|s| {
        std::thread::Builder::new().stack_size(256 * 1024).spawn_scoped(s, f).unwrap().join().unwrap()
    })
}

/// The depth of the chains of directories that the tests of deep walks make.
#[cfg(all(test, unix))]
pub(crate) const DEEP: usize = 3000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(join(&["/a", "b/../c", ""]), "/a/c");
        assert_eq!(dir("/a/b"), "/a");
        assert_eq!(dir("a"), ".");
        assert_eq!(dir("/a"), "/");
        assert_eq!(base("/a/b/"), "b");
        assert_eq!(ext("a/b.yml"), ".yml");
        assert_eq!(ext("a.d/b"), "");
        assert_eq!(rel("/a/b", "/a/b/c/d").as_deref(), Some("c/d"));
        assert_eq!(rel("/a/b", "/a/x").as_deref(), Some("../x"));
        assert_eq!(rel("/a", "/a").as_deref(), Some("."));
        assert!(in_dir("/a", "/a/b"));
        assert!(in_dir("/a", "/a"));
        assert!(!in_dir("/a", "/ab"));
        assert!(!in_dir("/a/b", "/a"));
    }

    #[test]
    fn relpath_has_slashes() {
        // A native path under the root, as a user passes it (`run --list C:\repo\.github\workflows\ci.yml`)
        let (root, outside) = if cfg!(windows) { (r"C:\repo", r"C:\other\ci.yml") } else { ("/repo", "/other/ci.yml") };
        let sep = jactionlint_config::gopath::SEPARATOR;
        assert_eq!(relpath(root, &format!("{root}{sep}.github{sep}workflows{sep}ci.yml")), ".github/workflows/ci.yml");
        assert_eq!(relpath(root, &format!("{root}/.github/workflows/ci.yml")), ".github/workflows/ci.yml");
        assert_eq!(relpath(root, root), ".");
        assert_eq!(relpath(root, outside), outside);
        assert_eq!(relpath(root, "relative/ci.yml"), "relative/ci.yml");
    }

    #[cfg(unix)]
    #[test]
    fn write_new_file_does_not_follow_a_link() {
        let d = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let target = d.0.join("outside");
        std::fs::write(&target, "keep").unwrap();
        let script = d.0.join("step-2.sh");
        std::os::unix::fs::symlink(&target, &script).unwrap();
        write_new_file(&s(&script), b"echo hi", 0o600).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep", "the write went through the link");
        assert!(!std::fs::symlink_metadata(&script).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "echo hi");
        // a dangling link and a file left behind are replaced too
        std::fs::remove_file(&script).unwrap();
        std::os::unix::fs::symlink(d.0.join("missing"), &script).unwrap();
        write_new_file(&s(&script), b"x", 0o600).unwrap();
        assert!(!d.0.join("missing").exists());
        write_new_file(&s(&script), b"y", 0o600).unwrap();
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "y");
        // a directory is not removed
        let sub = d.0.join("dir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("f"), "f").unwrap();
        assert!(write_new_file(&s(&sub), b"z", 0o600).is_err());
        assert!(sub.join("f").exists());
    }

    /// A file under a root is read through the links that stay under it, and not through one that leads out: an
    /// absolute target, a `..` above the root (also through a linked directory), or a link to the root's parent.
    #[cfg(unix)]
    #[test]
    fn read_file_beneath_stays_under_the_root() {
        use std::os::unix::fs::symlink;
        let d = crate::fetch::tests::TempDir::new();
        let root = d.0.join("work");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(d.0.join("secret"), "SECRET").unwrap();
        std::fs::write(root.join("a/b/action.yml"), "inside").unwrap();
        symlink("a/b/action.yml", root.join("rel-link")).unwrap();
        symlink("../b/action.yml", root.join("a/b/up-link")).unwrap();
        symlink("a/b", root.join("dir-link")).unwrap();
        symlink("dir-link/../b/action.yml", root.join("through")).unwrap();
        symlink(d.0.join("secret"), root.join("abs-link")).unwrap();
        symlink("../secret", root.join("out-link")).unwrap();
        symlink("..", root.join("parent")).unwrap();
        symlink("loop-b", root.join("loop-a")).unwrap();
        symlink("loop-a", root.join("loop-b")).unwrap();
        let r = root.to_str().unwrap();
        let read = |rel: &str| read_file_beneath(r, rel).map(|b| String::from_utf8(b).unwrap());
        for rel in ["a/b/action.yml", "rel-link", "a/b/up-link", "dir-link/action.yml", "./a/../a/b/action.yml"] {
            assert_eq!(read(rel).unwrap(), "inside", "{rel}");
        }
        for rel in ["abs-link", "out-link", "parent/secret", "../secret", "a/../../secret", "dir-link/../../../secret"]
        {
            let e = read(rel).unwrap_err();
            assert!(leads_outside(&e), "{rel}: {e}");
        }
        // `dir-link/..` is the parent of `a/b` (a link is walked, not taken as text), so `through` reads `a/b/action.yml`
        assert_eq!(read("through").unwrap(), "inside");
        assert_eq!(read("loop-a").unwrap_err().raw_os_error(), Some(libc::ELOOP));
        assert_eq!(read("missing").unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert!(read("a").is_err(), "a directory was read");
        assert!(read("").is_err(), "the root was read");
        let fifo = std::ffi::CString::new(root.join("fifo").to_str().unwrap()).unwrap();
        // SAFETY: a valid C string
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read("fifo").is_err(), "a named pipe was read");
    }

    /// A directory that cannot be read to its end is an error, not a shorter listing: here the descriptor of the
    /// stream is made a regular file before the first read, so `readdir` fails (ENOTDIR on Linux).
    // Linux only: on macOS the stream keeps reading the directory after the dup2, so readdir does not fail.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_read_error_is_not_the_end_of_the_directory() {
        use std::os::fd::AsRawFd;
        let d = crate::fetch::tests::TempDir::new();
        std::fs::write(d.0.join("a"), "a").unwrap();
        let dir = BeneathDir::open(d.0.to_string_lossy().as_ref(), "", false).unwrap();
        assert_eq!(dir.names().unwrap(), vec![std::ffi::CString::new("a").unwrap()]);
        let file = std::fs::File::open(d.0.join("a")).unwrap();
        // SAFETY: the stream is opened on a copy of the descriptor, which dup2 replaces with a copy of the file's (no
        // other descriptor is closed or reused), and closedir closes it
        let r = unsafe {
            let dp = libc::fdopendir(libc::dup(dir.0.as_raw_fd()));
            assert!(!dp.is_null());
            assert!(libc::dup2(file.as_raw_fd(), libc::dirfd(dp)) >= 0);
            let r = read_names(dp);
            libc::closedir(dp);
            r
        };
        assert!(r.is_err(), "a failed read of the directory listed {r:?}");
        // the directory itself is still listed whole
        assert_eq!(dir.entries().unwrap().len(), 1);
    }

    /// A tree deeper than the stack is removed, by name in a directory and by path, without aborting the runner.
    #[cfg(unix)]
    #[test]
    fn removing_a_tree_deeper_than_the_stack() {
        let t = crate::fetch::tests::TempDir::new();
        let root = t.0.to_string_lossy().into_owned();
        std::fs::create_dir(t.0.join("a")).unwrap();
        deep_tree(&t.0.join("a"), DEEP);
        let d = BeneathDir::open(&root, "", false).unwrap();
        on_small_stack(|| d.remove_all("a")).unwrap();
        assert!(!t.0.join("a").exists());
        std::fs::create_dir(t.0.join("b")).unwrap();
        deep_tree(&t.0.join("b"), DEEP);
        on_small_stack(|| remove_tree(&join2(&root, "b"))).unwrap();
        assert!(!t.0.join("b").exists());
        assert!(remove_tree(&join2(&root, "b")).is_ok(), "a path that does not exist");
    }
}
