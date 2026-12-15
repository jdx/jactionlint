//! Paths handled like Go's `path/filepath` on Unix, so that the paths in messages match v2: `Join` and `Dir` clean
//! their result (`a/./b` is `a/b`), and `Rel` works on cleaned paths.

use std::io;
use std::path::Path;

/// `filepath.Clean`.
pub fn clean(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// `filepath.Join`: the non-empty elements joined with `/` and cleaned.
pub fn join(elems: &[&str]) -> String {
    let parts: Vec<&str> = elems.iter().copied().filter(|e| !e.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    clean(&parts.join("/"))
}

/// `filepath.Dir`.
pub fn dir(p: &str) -> String {
    let i = p.rfind('/').map(|i| i + 1).unwrap_or(0);
    clean(&p[..i])
}

/// `filepath.IsAbs`.
pub fn is_abs(p: &str) -> bool {
    p.starts_with('/')
}

/// `filepath.Abs`: the path joined to the working directory and cleaned. The path is returned cleaned when there is
/// no working directory.
pub fn abs(p: &str) -> String {
    if is_abs(p) {
        return clean(p);
    }
    match std::env::current_dir() {
        Ok(wd) => join(&[&wd.to_string_lossy(), p]),
        Err(_) => p.to_string(),
    }
}

/// `filepath.Rel`: the path of `target` relative to `base`. `None` when it cannot be made relative (one is absolute
/// and the other is not, or `base` has `..` which `target` cannot follow).
pub fn rel(base: &str, target: &str) -> Option<String> {
    let base = clean(base);
    let targ = clean(target);
    if targ == base {
        return Some(".".to_string());
    }
    let base = if base == "." { String::new() } else { base };
    let targ_s = if targ == "." { String::new() } else { targ.clone() };
    if base.starts_with('/') != targ_s.starts_with('/') {
        return None;
    }
    let bl: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    let tl: Vec<&str> = targ_s.split('/').filter(|s| !s.is_empty()).collect();
    let mut i = 0;
    while i < bl.len() && i < tl.len() && bl[i] == tl[i] {
        i += 1;
    }
    if bl[i..].contains(&"..") {
        return None;
    }
    let mut out: Vec<&str> = vec![".."; bl.len() - i];
    out.extend_from_slice(&tl[i..]);
    Some(if out.is_empty() { ".".to_string() } else { out.join("/") })
}

/// `isPathInDir`: whether the path is the directory or inside it.
pub fn is_path_in_dir(dir: &str, path: &str) -> bool {
    match rel(dir, path) {
        Some(r) => r != ".." && !r.starts_with("../") && !is_abs(&r),
        None => false,
    }
}

/// `os.UserHomeDir`: `%USERPROFILE%` on Windows, `$HOME` elsewhere. `None` when it is not set or empty.
pub fn user_home_dir() -> Option<String> {
    user_home_dir_from(|k| std::env::var(k).ok())
}

fn user_home_dir_from(getenv: impl Fn(&str) -> Option<String>) -> Option<String> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(h) = getenv(var).filter(|h| !h.is_empty()) {
        return Some(h);
    }
    if cfg!(target_os = "android") {
        Some("/sdcard".to_string())
    } else if cfg!(target_os = "ios") {
        Some("/".to_string())
    } else {
        None
    }
}

/// The text of an error of a file operation as Go's `*fs.PathError` prints it: `open a.yml: no such file or
/// directory`.
pub fn path_error(op: &str, path: &str, err: &io::Error) -> String {
    format!("{op} {path}: {}", errno_text(err))
}

/// The message of the error number as Go's `syscall.Errno` words it.
pub fn errno_text(err: &io::Error) -> String {
    let known = match err.raw_os_error() {
        Some(1) => Some("operation not permitted"),
        Some(2) => Some("no such file or directory"),
        Some(5) => Some("input/output error"),
        Some(13) => Some("permission denied"),
        Some(20) => Some("not a directory"),
        Some(21) => Some("is a directory"),
        Some(36) => Some("file name too long"),
        Some(40) => Some("too many levels of symbolic links"),
        _ => None,
    };
    if let Some(k) = known {
        return k.to_string();
    }
    let s = err.to_string();
    let s = match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    };
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => s,
    }
}

/// `os.ReadFile` with the error of Go: `open <path>: ...`, or `read <path>: is a directory`.
pub fn read_file(path: &str) -> Result<Vec<u8>, (io::Error, String)> {
    match std::fs::read(path) {
        Ok(b) => Ok(b),
        Err(e) => {
            let op = if e.raw_os_error() == Some(21) || Path::new(path).is_dir() { "read" } else { "open" };
            let msg = path_error(op, path, &e);
            Err((e, msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_go() {
        assert_eq!(clean("a/./b/../c/"), "a/c");
        assert_eq!(clean("/../a"), "/a");
        assert_eq!(clean("../../a"), "../../a");
        assert_eq!(join(&["a/b", "../c.yml"]), "a/c.yml");
        assert_eq!(join(&[".", "x"]), "x");
        assert_eq!(dir("a/b/c.yml"), "a/b");
        assert_eq!(dir("c.yml"), ".");
        assert_eq!(rel("/a/b", "/a/b/c/d"), Some("c/d".to_string()));
        assert_eq!(rel("/a/b", "/a/x"), Some("../x".to_string()));
        assert_eq!(rel("/a", "b"), None);
        assert!(is_path_in_dir("/a", "/a/b"));
        assert!(!is_path_in_dir("/a", "/b"));
    }

    #[test]
    fn home_like_go() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        let (home, other) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
        let both: &'static [(&'static str, &'static str)] =
            if cfg!(windows) { &[("USERPROFILE", "h"), ("HOME", "x")] } else { &[("HOME", "h"), ("USERPROFILE", "x")] };
        assert_eq!(user_home_dir_from(env(both)), Some("h".to_string()));
        let only_other: &'static [(&'static str, &'static str)] =
            if cfg!(windows) { &[("HOME", "x")] } else { &[("USERPROFILE", "x")] };
        assert_eq!(user_home_dir_from(env(only_other)), None, "{other} is not the home of {home}");
        assert_eq!(user_home_dir_from(env(&[("HOME", ""), ("USERPROFILE", "")])), None);
    }
}
