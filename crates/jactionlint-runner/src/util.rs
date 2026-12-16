//! Helpers of the runner for what Go's standard library gives it: `path/filepath` on paths held as strings, the home
//! directory, and the texts of OS errors.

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

/// `inDir`: whether `p` is `root` or inside it, lexically.
pub(crate) fn in_dir(root: &str, p: &str) -> bool {
    match rel(root, p) {
        Some(r) => r != ".." && !r.starts_with("../"),
        None => false,
    }
}

/// `filepath.EvalSymlinks` of a path that exists: the real path.
pub(crate) fn eval_symlinks(p: &str) -> Option<String> {
    std::fs::canonicalize(p).ok().map(|r| r.to_string_lossy().into_owned())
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
}
