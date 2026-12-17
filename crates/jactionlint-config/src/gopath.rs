//! Paths handled like Go's `path/filepath`, so that the paths in messages match v2: `Join` and `Dir` clean their
//! result (`a/./b` is `a/b`), and `Rel` works on cleaned paths. On Windows they follow filepath on Windows: `\` and
//! `/` both separate, the separator they write is `\`, and volume names (`C:`, `\\host\share`) are kept.
//!
//! The functions of [`imp`] take the platform as an argument, so that the tests check both on any host.

use std::io;
use std::path::Path;

/// `filepath.Separator`.
pub const SEPARATOR: char = if cfg!(windows) { '\\' } else { '/' };

const WINDOWS: bool = cfg!(windows);

/// `filepath.Clean`.
pub fn clean(p: &str) -> String {
    imp::clean(p, WINDOWS)
}

/// `filepath.Join`: the non-empty elements joined with the separator and cleaned.
pub fn join(elems: &[&str]) -> String {
    imp::join(elems, WINDOWS)
}

/// `filepath.Dir`.
pub fn dir(p: &str) -> String {
    imp::dir(p, WINDOWS)
}

/// `filepath.IsAbs`.
pub fn is_abs(p: &str) -> bool {
    imp::is_abs(p, WINDOWS)
}

/// `filepath.ToSlash`.
pub fn to_slash(p: &str) -> String {
    if WINDOWS { p.replace('\\', "/") } else { p.to_string() }
}

/// `filepath.Abs`: the path joined to the working directory and cleaned. The path is returned as it is when there
/// is no working directory.
pub fn abs(p: &str) -> String {
    if WINDOWS {
        // syscall.FullPath, which is GetFullPathNameW, as std::path::absolute on Windows
        let p = if p.is_empty() { "." } else { p };
        return match std::path::absolute(p) {
            Ok(a) => clean(&a.to_string_lossy()),
            Err(_) => p.to_string(),
        };
    }
    if is_abs(p) {
        return clean(p);
    }
    match std::env::current_dir() {
        Ok(wd) => join(&[&wd.to_string_lossy(), p]),
        Err(_) => p.to_string(),
    }
}

/// `filepath.Rel`: the path of `target` relative to `base`. `None` when it cannot be made relative (one is absolute
/// and the other is not, they are on different volumes, or `base` has `..` which `target` cannot follow).
pub fn rel(base: &str, target: &str) -> Option<String> {
    imp::rel(base, target, WINDOWS)
}

/// `isPathInDir`: whether the path is the directory or inside it.
pub fn is_path_in_dir(dir: &str, path: &str) -> bool {
    match rel(dir, path) {
        Some(r) => r != ".." && !r.starts_with(&format!("..{SEPARATOR}")) && !is_abs(&r),
        None => false,
    }
}

/// `filepath.ToSlash(filepath.Rel(base, target))`: the relative path with `/` on every platform. Repository-relative
/// paths which are keys or are compared with `/`-separated references (call graphs, `uses: ./x`, lock files) are made
/// with this, while the paths shown to users keep the separator of the platform, as v2 shows them.
pub fn rel_slash(base: &str, target: &str) -> Option<String> {
    imp::rel_slash(base, target, WINDOWS)
}

/// [`rel_slash`] when `target` is `base` or inside it: `None` when it is outside (`..` or below it) or cannot be made
/// relative.
pub fn rel_slash_inside(base: &str, target: &str) -> Option<String> {
    imp::rel_slash_inside(base, target, WINDOWS)
}

/// `path.Dir`: the directory of a `/`-separated path, the same on every platform.
pub fn slash_dir(p: &str) -> String {
    imp::dir(p, false)
}

/// `path.Clean`: a `/`-separated path cleaned, the same on every platform.
pub fn slash_clean(p: &str) -> String {
    imp::clean(p, false)
}

/// `filepath.EvalSymlinks` of a path that exists: its real path. On Windows `canonicalize` returns a verbatim path
/// (`\\?\C:\...`, `\\?\UNC\host\share\...`), in which `/` does not separate and which Go never returns; the
/// path it names is returned instead (`C:\...`, `\\host\share\...`).
pub fn eval_symlinks(p: &str) -> io::Result<String> {
    let r = std::fs::canonicalize(p)?;
    Ok(imp::strip_verbatim(&r.to_string_lossy(), WINDOWS))
}

/// `filepath.IsLocal`: the path is relative, not empty, and stays below the directory it is evaluated in. On Windows
/// `\` separates too, a path rooted in the drive or with a colon is not local, and neither is a reserved device name
/// (`NUL`, `COM1`, ...).
pub fn is_local(p: &str) -> bool {
    imp::is_local(p, WINDOWS)
}

/// The functions of `internal/filepathlite` and `path/filepath`, for Unix (`win` false) or Windows (`win` true).
mod imp {
    use jactionlint_core::gofmt::go_equal_fold;

    fn separator(win: bool) -> u8 {
        if win { b'\\' } else { b'/' }
    }

    /// `IsPathSeparator`.
    fn is_sep(c: u8, win: bool) -> bool {
        c == b'/' || (win && c == b'\\')
    }

    /// `FromSlash`.
    fn from_slash(p: &str, win: bool) -> String {
        if win { p.replace('/', "\\") } else { p.to_string() }
    }

    /// `sameWord`: path elements compare without regard to case on Windows.
    fn same_word(a: &str, b: &str, win: bool) -> bool {
        if win { go_equal_fold(a, b) } else { a == b }
    }

    /// `volumeNameLen`: the length of the volume name at the start of the path, always 0 on Unix.
    pub(super) fn volume_name_len(path: &str, win: bool) -> usize {
        if !win {
            return 0;
        }
        let b = path.as_bytes();
        if b.len() >= 2 && b[1] == b':' {
            // a drive letter
            return 2;
        }
        if b.is_empty() || !is_sep(b[0], win) {
            return 0;
        }
        if has_prefix_fold(b, b"\\\\.") || has_prefix_fold(b, b"\\\\?") || has_prefix_fold(b, b"\\??") {
            // a device path: \\.\, \\?\ or \??\, with the next element (or the host and share of UNC)
            if b.len() == 3 {
                return 3;
            }
            if has_prefix_fold(&b[4..], b"UNC") {
                return valid_volume_name_len(b, unc_len(b, 8));
            }
            return match b[4..].iter().position(|&c| is_sep(c, true)) {
                None => valid_volume_name_len(b, b.len()),
                Some(i) => valid_volume_name_len(b, 4 + i),
            };
        }
        if b.len() >= 2 && is_sep(b[1], true) {
            // \\host\share
            return valid_volume_name_len(b, unc_len(b, 2));
        }
        0
    }

    /// `validVolumeNameLen`: n, or 0 when the volume name has a `..` element.
    fn valid_volume_name_len(b: &[u8], n: usize) -> usize {
        if b[..n].split(|&c| is_sep(c, true)).any(|part| part == b"..") { 0 } else { n }
    }

    /// `pathHasPrefixFold`.
    fn has_prefix_fold(s: &[u8], prefix: &[u8]) -> bool {
        if s.len() < prefix.len() {
            return false;
        }
        for (&c, &p) in s.iter().zip(prefix) {
            if is_sep(p, true) {
                if !is_sep(c, true) {
                    return false;
                }
            } else if !c.eq_ignore_ascii_case(&p) {
                return false;
            }
        }
        s.len() == prefix.len() || is_sep(s[prefix.len()], true)
    }

    /// `uncLen`: the length of the volume name of a UNC path whose host starts at `prefix_len`.
    fn unc_len(b: &[u8], prefix_len: usize) -> usize {
        let mut count = 0;
        for (i, &c) in b.iter().enumerate().skip(prefix_len) {
            if is_sep(c, true) {
                count += 1;
                if count == 2 {
                    return i;
                }
            }
        }
        b.len()
    }

    /// `lazybuf`: the output of `Clean`, which knows whether it still is a prefix of the input.
    struct LazyBuf<'a> {
        path: &'a [u8],
        buf: Vec<u8>,
        w: usize,
        diverged: bool,
    }

    impl LazyBuf<'_> {
        fn append(&mut self, c: u8) {
            if !self.diverged {
                if self.w < self.path.len() && self.path[self.w] == c {
                    self.buf.truncate(self.w);
                    self.buf.push(c);
                    self.w += 1;
                    return;
                }
                // Go allocates the buffer here, with the bytes written so far
                self.buf.truncate(self.w);
                self.diverged = true;
            }
            if self.w < self.buf.len() {
                self.buf[self.w] = c;
            } else {
                self.buf.push(c);
            }
            self.w += 1;
        }
    }

    /// `Clean`.
    pub(super) fn clean(path: &str, win: bool) -> String {
        let vol_len = volume_name_len(path, win);
        let p = &path.as_bytes()[vol_len..];
        if p.is_empty() {
            let b = path.as_bytes();
            if vol_len > 1 && is_sep(b[0], win) && is_sep(b[1], win) {
                // UNC
                return from_slash(path, win);
            }
            return format!("{path}.");
        }
        let sep = separator(win);
        let rooted = is_sep(p[0], win);
        let n = p.len();
        let mut out = LazyBuf { path: p, buf: Vec::new(), w: 0, diverged: false };
        let (mut r, mut dotdot) = (0, 0);
        if rooted {
            out.append(sep);
            (r, dotdot) = (1, 1);
        }
        while r < n {
            if is_sep(p[r], win) {
                // an empty element
                r += 1;
            } else if p[r] == b'.' && (r + 1 == n || is_sep(p[r + 1], win)) {
                // .
                r += 1;
            } else if p[r] == b'.' && p[r + 1] == b'.' && (r + 2 == n || is_sep(p[r + 2], win)) {
                // ..: back to the last separator
                r += 2;
                if out.w > dotdot {
                    out.w -= 1;
                    while out.w > dotdot && !is_sep(out.buf[out.w], win) {
                        out.w -= 1;
                    }
                } else if !rooted {
                    if out.w > 0 {
                        out.append(sep);
                    }
                    out.append(b'.');
                    out.append(b'.');
                    dotdot = out.w;
                }
            } else {
                if (rooted && out.w != 1) || (!rooted && out.w != 0) {
                    out.append(sep);
                }
                while r < n && !is_sep(p[r], win) {
                    out.append(p[r]);
                    r += 1;
                }
            }
        }
        if out.w == 0 {
            out.append(b'.');
        }
        if win && vol_len == 0 && out.diverged {
            // postClean: keep a relative path relative. A ':' in its first element would make a volume name of
            // it (a/../c: is .\c:), and \??\ would be a device path
            let first_colon = out.buf.iter().take_while(|&&c| !is_sep(c, win)).any(|&c| c == b':');
            if first_colon {
                out.buf.splice(0..0, [b'.', sep]);
                out.w += 2;
            } else if out.buf.len() >= 3 && is_sep(out.buf[0], win) && out.buf[1] == b'?' && out.buf[2] == b'?' {
                out.buf.splice(0..0, [sep, b'.']);
                out.w += 2;
            }
        }
        let mut s = path.as_bytes()[..vol_len].to_vec();
        s.extend_from_slice(&out.buf[..out.w]);
        // only whole elements were copied or dropped, at ASCII separators
        from_slash(&String::from_utf8(s).expect("valid UTF-8"), win)
    }

    /// `join`.
    pub(super) fn join(elems: &[&str], win: bool) -> String {
        if !win {
            return match elems.iter().position(|e| !e.is_empty()) {
                Some(i) => clean(&elems[i..].join("/"), win),
                None => String::new(),
            };
        }
        let mut b = String::new();
        let mut last = 0u8;
        for e in elems {
            let mut e: &str = e;
            if b.is_empty() {
                // the first non-empty element as it is
            } else if is_sep(last, win) {
                // no UNC path out of elements which are not
                e = e.trim_start_matches(['/', '\\']);
                if b.len() == 1 && e.starts_with("??") && (e.len() == 2 || is_sep(e.as_bytes()[2], win)) {
                    b.push_str(".\\");
                }
            } else if last == b':' {
                // C: and f is C:f, relative to the working directory of the drive
            } else {
                b.push('\\');
                last = b'\\';
            }
            if let Some(&l) = e.as_bytes().last() {
                b.push_str(e);
                last = l;
            }
        }
        if b.is_empty() { b } else { clean(&b, win) }
    }

    /// `Dir`.
    pub(super) fn dir(path: &str, win: bool) -> String {
        let vol_len = volume_name_len(path, win);
        let vol = from_slash(&path[..vol_len], win);
        let b = path.as_bytes();
        let mut i = b.len();
        while i > vol_len && !is_sep(b[i - 1], win) {
            i -= 1;
        }
        let d = clean(&path[vol_len..i], win);
        if d == "." && vol_len > 2 {
            // UNC
            return vol;
        }
        vol + &d
    }

    /// `IsAbs`.
    pub(super) fn is_abs(path: &str, win: bool) -> bool {
        let b = path.as_bytes();
        if !win {
            return b.first() == Some(&b'/');
        }
        let l = volume_name_len(path, win);
        if l == 0 {
            return false;
        }
        if is_sep(b[0], win) && is_sep(b[1], win) {
            return true;
        }
        b.get(l).is_some_and(|&c| is_sep(c, win))
    }

    /// `Rel`.
    pub(super) fn rel(base_path: &str, targ_path: &str, win: bool) -> Option<String> {
        let base_vol = from_slash(&base_path[..volume_name_len(base_path, win)], win);
        let targ_vol = from_slash(&targ_path[..volume_name_len(targ_path, win)], win);
        let base_clean = clean(base_path, win);
        let targ_clean = clean(targ_path, win);
        if same_word(&targ_clean, &base_clean, win) {
            return Some(".".to_string());
        }
        let sep = separator(win);
        let sep_str = if win { "\\" } else { "/" };
        let mut base = &base_clean[base_vol.len()..];
        let targ = &targ_clean[targ_vol.len()..];
        if base == "." {
            base = "";
        } else if base.is_empty() && volume_name_len(&base_vol, win) > 2 {
            // \\host\share is the root of the share
            base = sep_str;
        }
        // not IsAbs: \a and a are both relative on Windows
        let base_slashed = base.as_bytes().first() == Some(&sep);
        let targ_slashed = targ.as_bytes().first() == Some(&sep);
        if base_slashed != targ_slashed || !same_word(&base_vol, &targ_vol, win) {
            return None;
        }
        let (bb, tb) = (base.as_bytes(), targ.as_bytes());
        let (bl, tl) = (bb.len(), tb.len());
        let (mut b0, mut bi, mut t0, mut ti) = (0, 0, 0, 0);
        loop {
            while bi < bl && bb[bi] != sep {
                bi += 1;
            }
            while ti < tl && tb[ti] != sep {
                ti += 1;
            }
            if !same_word(&targ[t0..ti], &base[b0..bi], win) {
                break;
            }
            if bi < bl {
                bi += 1;
            }
            if ti < tl {
                ti += 1;
            }
            b0 = bi;
            t0 = ti;
        }
        if &base[b0..bi] == ".." {
            return None;
        }
        if b0 != bl {
            // up out of the rest of base, then down into the rest of targ
            let seps = bb[b0..].iter().filter(|&&c| c == sep).count();
            let mut buf = String::from("..");
            for _ in 0..seps {
                buf.push_str(sep_str);
                buf.push_str("..");
            }
            if t0 != tl {
                buf.push_str(sep_str);
                buf.push_str(&targ[t0..]);
            }
            return Some(clean(&buf, win));
        }
        Some(targ[t0..].to_string())
    }

    /// `ToSlash`.
    pub(super) fn to_slash(p: &str, win: bool) -> String {
        if win { p.replace('\\', "/") } else { p.to_string() }
    }

    /// `ToSlash(Rel(base, target))`.
    pub(super) fn rel_slash(base: &str, target: &str, win: bool) -> Option<String> {
        rel(base, target, win).map(|r| to_slash(&r, win))
    }

    /// `IsLocal`.
    pub(super) fn is_local(path: &str, win: bool) -> bool {
        if path.is_empty() || is_sep(path.as_bytes()[0], win) {
            return false;
        }
        // Windows: colons are only valid when marking a drive letter ("C:foo"), which is not local either
        if win && path.contains(':') {
            return false;
        }
        let mut has_dots = false;
        for part in path.split(|c: char| c.is_ascii() && is_sep(c as u8, win)) {
            if part == "." || part == ".." {
                has_dots = true;
            }
            if win && is_reserved_name(part) {
                return false;
            }
        }
        let path = if has_dots { clean(path, win) } else { path.to_string() };
        let up = if win { "..\\" } else { "../" };
        !(path == ".." || path.starts_with(up))
    }

    /// `isReservedName`: a Windows device name, with any extension. Go asks Windows whether a reserved name with an
    /// extension (`CON.txt`) is still reserved, which it no longer is since Windows 11; such a name is taken as
    /// reserved here, which only makes fewer paths local.
    fn is_reserved_name(name: &str) -> bool {
        let base = match name.find([':', '.']) {
            Some(i) => &name[..i],
            None => name,
        };
        is_reserved_base_name(base.trim_end_matches(' '))
    }

    /// `isReservedBaseName`.
    fn is_reserved_base_name(name: &str) -> bool {
        let b = name.as_bytes();
        let upper3 = || b[..3].to_ascii_uppercase();
        if b.len() == 3 && matches!(upper3().as_slice(), b"CON" | b"PRN" | b"AUX" | b"NUL") {
            return true;
        }
        if b.len() >= 4 && matches!(upper3().as_slice(), b"COM" | b"LPT") {
            return (b.len() == 4 && b[3].is_ascii_digit() && b[3] != b'0')
                || matches!(&name[3..], "\u{b2}" | "\u{b3}" | "\u{b9}");
        }
        name.eq_ignore_ascii_case("CONIN$") || name.eq_ignore_ascii_case("CONOUT$")
    }

    /// The path that a verbatim path of Windows (`\\?\C:\x`, `\\?\UNC\host\share\x`) names; any other path
    /// as it is.
    pub(super) fn strip_verbatim(p: &str, win: bool) -> String {
        if !win {
            return p.to_string();
        }
        if let Some(unc) = p.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        match p.strip_prefix(r"\\?\") {
            Some(d) if d.len() >= 2 && d.as_bytes()[0].is_ascii_alphabetic() && d.as_bytes()[1] == b':' => {
                d.to_string()
            }
            _ => p.to_string(),
        }
    }

    /// [`rel_slash`] when the target is not outside the base.
    pub(super) fn rel_slash_inside(base: &str, target: &str, win: bool) -> Option<String> {
        rel_slash(base, target, win).filter(|r| r != ".." && !r.starts_with("../"))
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
        // Cases of path/filepath on Unix, which these functions pass on any host (windows_like_go has the ones of
        // Windows)
        let u = false;
        assert_eq!(imp::clean("a/./b/../c/", u), "a/c");
        assert_eq!(imp::clean("/../a", u), "/a");
        assert_eq!(imp::clean("../../a", u), "../../a");
        assert_eq!(imp::join(&["a/b", "../c.yml"], u), "a/c.yml");
        assert_eq!(imp::join(&[".", "x"], u), "x");
        assert_eq!(imp::dir("a/b/c.yml", u), "a/b");
        assert_eq!(imp::dir("c.yml", u), ".");
        assert_eq!(imp::rel("/a/b", "/a/b/c/d", u), Some("c/d".to_string()));
        assert_eq!(imp::rel("/a/b", "/a/x", u), Some("../x".to_string()));
        assert_eq!(imp::rel("/a", "b", u), None);
        // The functions of the host write its separator
        let sep = SEPARATOR;
        assert_eq!(clean("a/./b/../c/"), format!("a{sep}c"));
        assert_eq!(join(&["a/b", "../c.yml"]), format!("a{sep}c.yml"));
        assert_eq!(dir("a/b/c.yml"), format!("a{sep}b"));
        assert_eq!(rel("/a/b", "/a/b/c/d"), Some(format!("c{sep}d")));
        assert_eq!(rel("/a", "b"), None);
        assert!(is_path_in_dir("/a", "/a/b"));
        assert!(!is_path_in_dir("/a", "/b"));
    }

    #[test]
    fn windows_like_go() {
        // Cases of the tests of path/filepath on Windows (Go 1.27), which these functions pass on any host
        let w = true;
        // the real path of canonicalize, as EvalSymlinks gives it
        assert_eq!(imp::strip_verbatim(r"\\?\C:\Users\x", w), r"C:\Users\x");
        assert_eq!(imp::strip_verbatim(r"\\?\UNC\host\share\x", w), r"\\host\share\x");
        assert_eq!(imp::strip_verbatim(r"\\?\Volume{1}\x", w), r"\\?\Volume{1}\x");
        assert_eq!(imp::strip_verbatim(r"C:\x", w), r"C:\x");
        assert_eq!(imp::strip_verbatim(r"\\?\C:\x", false), r"\\?\C:\x");
        assert_eq!(imp::clean(r"C:\a\..\b", w), r"C:\b");
        assert_eq!(imp::clean("a/b/", w), r"a\b");
        assert_eq!(imp::clean("c:", w), "c:.");
        assert_eq!(imp::clean(r"\\host\share\..\x", w), r"\\host\share\x");
        assert_eq!(imp::clean("a/../c:", w), r".\c:");
        assert_eq!(imp::clean(r"\a\..\??\c:\x", w), r"\.\??\c:\x");
        assert_eq!(imp::join(&[r"C:\repo\.github", "base.yaml"], w), r"C:\repo\.github\base.yaml");
        assert_eq!(imp::join(&["C:", "f"], w), "C:f");
        assert_eq!(imp::join(&[r"\", "??", "x"], w), r"\.\??\x");
        assert_eq!(imp::join(&["//", "host", "share"], w), r"\\host\share");
        assert_eq!(imp::dir(r"C:\repo\.github\jactionlint.yaml", w), r"C:\repo\.github");
        assert_eq!(imp::dir("C:/repo/x.yaml", w), r"C:\repo");
        assert_eq!(imp::dir("c:a", w), "c:.");
        assert_eq!(imp::dir(r"\\host\share\a", w), r"\\host\share\");
        for (p, abs) in [
            (r"C:\x", true),
            ("C:/x", true),
            (r"\\host\share\x", true),
            (r"\\?\c:\x", true),
            (r"\x", false),
            ("/x", false),
            ("C:x", false),
            ("x", false),
        ] {
            assert_eq!(imp::is_abs(p, w), abs, "{p}");
        }
        assert_eq!(imp::rel(r"C:\Projects", r"c:\projects\src", w), Some("src".to_string()));
        assert_eq!(imp::rel("C:/a/b", "C:/a/c/d", w), Some(r"..\c\d".to_string()));
        assert_eq!(imp::rel(r"C:\", r"D:\", w), None);
        assert_eq!(imp::rel(r"\\host\share", r"\\host\share\file.txt", w), Some("file.txt".to_string()));
        // and on Unix, a backslash is a character of a name
        assert_eq!(imp::clean(r"a\..\b", false), r"a\..\b");
        assert!(!imp::is_abs(r"C:\x", false));
        assert_eq!(imp::dir(r"C:\a\b", false), ".");
    }

    #[test]
    fn slash_paths() {
        // Windows: Rel gives `\`, the keys use `/`
        let w = true;
        assert_eq!(imp::to_slash(r".github\workflows\ci.yml", w), ".github/workflows/ci.yml");
        assert_eq!(
            imp::rel_slash(r"C:\repo", r"C:\repo\.github\workflows\ci.yml", w),
            Some(".github/workflows/ci.yml".to_string())
        );
        assert_eq!(
            imp::rel_slash(r"C:\repo", "C:/repo/.github/workflows/ci.yml", w),
            Some(".github/workflows/ci.yml".to_string())
        );
        assert_eq!(imp::rel_slash_inside(r"C:\repo", r"C:\repo\a\action.yml", w), Some("a/action.yml".to_string()));
        assert_eq!(imp::rel_slash_inside(r"C:\repo", r"C:\repo", w), Some(".".to_string()));
        assert_eq!(imp::rel_slash_inside(r"C:\repo", r"C:\other\ci.yml", w), None);
        assert_eq!(imp::rel_slash_inside(r"C:\repo\sub", r"C:\repo", w), None);
        assert_eq!(imp::rel_slash_inside(r"C:\repo", r"D:\repo\ci.yml", w), None);
        // `..x` is a name, not a parent
        assert_eq!(imp::rel_slash_inside(r"C:\repo", r"C:\repo\..x\ci.yml", w), Some("..x/ci.yml".to_string()));
        // Unix: a backslash is a character of a name and stays
        let u = false;
        assert_eq!(imp::to_slash(r"a\b", u), r"a\b");
        assert_eq!(imp::rel_slash("/repo", "/repo/a/b.yml", u), Some("a/b.yml".to_string()));
        assert_eq!(imp::rel_slash_inside("/repo", "/other/b.yml", u), None);
        assert_eq!(imp::rel_slash_inside("/repo", r"/repo/..\b.yml", u), Some(r"..\b.yml".to_string()));
        assert_eq!(rel_slash_inside("/repo", "/repo/x/y.yml"), Some("x/y.yml".to_string()));
        // path.Dir and path.Clean split on `/` only, on every platform
        assert_eq!(slash_dir("/repo/.github/dependabot.yml"), "/repo/.github");
        assert_eq!(slash_dir(".github/actions/a/action.yml"), ".github/actions/a");
        assert_eq!(slash_dir("action.yml"), ".");
        assert_eq!(slash_clean("./a//b/../c/"), "a/c");
    }

    #[test]
    fn is_local_like_go() {
        // islocaltests of path/filepath, on every platform
        for (p, want) in [
            ("", false),
            (".", true),
            ("..", false),
            ("../a", false),
            ("/", false),
            ("/a", false),
            ("/a/../..", false),
            ("a", true),
            ("a/../a", true),
            ("a/", true),
            ("a/.", true),
            ("a/./b/./c", true),
            ("a/../b:/../../c", false),
        ] {
            assert_eq!(imp::is_local(p, false), want, "unix {p:?}");
            assert_eq!(imp::is_local(p, true), want, "windows {p:?}");
        }
        // winislocaltests: local on Unix, where `\`, `:` and device names are characters of names
        for (p, want) in [
            ("NUL", false),
            ("nul", false),
            ("nul ", false),
            ("nul.", false),
            ("a/nul:", false),
            ("a/nul : a", false),
            ("com0", true),
            ("com1", false),
            ("com9", false),
            ("com\u{b9}", false),
            ("com\u{b2}", false),
            ("com\u{b3}", false),
            ("com\u{b9} : a", false),
            ("cOm1", false),
            ("lpt1", false),
            ("LPT1", false),
            ("lpt\u{b3}", false),
            ("./nul", false),
            (r"\", false),
            (r"\a", false),
            ("C:", false),
            (r"C:\a", false),
            (r"..\a", false),
            ("a/../c:", false),
            ("CONIN$", false),
            ("conin$", false),
            ("CONOUT$", false),
            ("conout$", false),
            ("dollar$", true),
        ] {
            assert_eq!(imp::is_local(p, true), want, "windows {p:?}");
            assert!(imp::is_local(p, false), "unix {p:?}");
        }
        assert!(!imp::is_local(r"a\..\..\b", true));
        assert!(imp::is_local(r"a\..\b", true));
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
