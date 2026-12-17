//! `Glob` and `FilepathGlob` of github.com/bmatcuk/doublestar/v4 (v4.10.0, glob.go and utils.go), with the default
//! options that the shims use: errors of the file system are ignored, symbolic links to directories are followed,
//! hidden files are matched. The matching of a segment is `jactionlint_config::glob`, Go's `MatchUnvalidated`.
//!
//! Go runs `GlobWalk` instead of this for a pattern with `**` in the middle; both find the same paths, and the
//! callers keep them in a set, so the order and the duplicates of the alternatives do not show.

use std::ffi::{OsStr, OsString};

use jactionlint_config::glob::{match_unvalidated, validate_pattern};

use crate::util::join2;

/// `doublestar.ErrBadPattern`, which is `path.ErrBadPattern`.
pub(crate) const ERR_BAD_PATTERN: &str = "syntax error in pattern";

/// `os.DirFS`: the paths are slash-separated, relative to the root, and must be valid (`fs.ValidPath`).
struct DirFs<'a> {
    root: &'a str,
}

/// `fs.ValidPath`.
fn valid_path(name: &str) -> bool {
    if name == "." {
        return true;
    }
    name.split('/').all(|e| !e.is_empty() && e != "." && e != "..")
}

impl DirFs<'_> {
    /// `dirFS.join`; None where Go returns `ErrInvalid`.
    fn join(&self, name: &str) -> Option<String> {
        if self.root.is_empty() || !valid_path(name) || name.contains('\0') {
            return None;
        }
        if self.root.ends_with('/') {
            return Some(format!("{}{name}", self.root));
        }
        Some(format!("{}/{name}", self.root))
    }

    /// `fs.Stat`: follows links.
    fn stat(&self, name: &str) -> Option<std::fs::Metadata> {
        std::fs::metadata(self.join(name)?).ok()
    }

    /// `fs.ReadDir`: the entries sorted by name, with the type of each (a link is a link). The names are those of
    /// the file system, which on Unix need not be UTF-8: such a name can match, as in Go, but it is not a valid path
    /// to read or stat, so the glob does not go below it.
    fn read_dir(&self, name: &str) -> Option<Vec<(OsString, std::fs::FileType)>> {
        let rd = std::fs::read_dir(self.join(name)?).ok()?;
        let mut ents: Vec<(OsString, std::fs::FileType)> =
            rd.filter_map(|e| e.ok()).filter_map(|e| Some((e.file_name(), e.file_type().ok()?))).collect();
        ents.sort_by(|a, b| a.0.cmp(&b.0));
        Some(ents)
    }

    /// `glob.isDir`: whether the entry is a directory, or a link to one.
    fn is_dir(&self, dir: &str, name: &OsStr, ft: &std::fs::FileType) -> bool {
        if ft.is_symlink() {
            let Some(name) = name.to_str() else { return false }; // not a valid path: Stat fails
            let p = if dir.is_empty() { name.to_string() } else { path_join(dir, name) };
            return self.stat(&p).is_some_and(|m| m.is_dir());
        }
        ft.is_dir()
    }
}

/// `path.Join(dir, name)`.
fn path_join(dir: &str, name: &str) -> String {
    join2(dir, name)
}

/// `path.Join(dir, name)` of a name of the file system, which need not be UTF-8.
fn path_join_os(dir: &str, name: &OsStr) -> OsString {
    if let Some(n) = name.to_str() {
        return path_join(dir, n).into();
    }
    if dir.is_empty() || dir == "." {
        return name.to_owned();
    }
    let mut p = OsString::from(dir.trim_end_matches('/'));
    p.push("/");
    p.push(name);
    p
}

/// `doublestar.Glob(os.DirFS(root), pattern)`: the matching paths, relative to the root. A name that is not UTF-8
/// is kept as the file system has it.
pub(crate) fn glob(root: &str, pattern: &str) -> Result<Vec<OsString>, &'static str> {
    if !validate_pattern(pattern) {
        return Err(ERR_BAD_PATTERN);
    }
    let fs = DirFs { root };
    Ok(do_glob(&fs, pattern, Vec::new(), true, true))
}

/// `doublestar.FilepathGlob`: the matching paths of an absolute or relative pattern, as paths. A name that is not
/// UTF-8 is kept as the file system has it. The pattern is a path of the platform, cleaned by `filepath.Clean` and
/// then made `/`-separated (`filepath.ToSlash`), as Go does: on Windows `\` separates (`C:\work\src\**`), and is
/// no escape; the paths found have the separator of the platform again (`filepath.FromSlash`).
pub(crate) fn filepath_glob(pattern: &str) -> Result<Vec<OsString>, &'static str> {
    use jactionlint_config::gopath;
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = gopath::to_slash(&gopath::clean(pattern));
    let (base, f) = split_pattern(&pattern);
    if f.is_empty() || f == "." || f == ".." {
        if !validate_pattern(&pattern) {
            return Err(ERR_BAD_PATTERN);
        }
        let p = unescape_meta(&pattern);
        if std::fs::symlink_metadata(&p).is_err() {
            return Ok(Vec::new());
        }
        return Ok(vec![from_slash(p.into())]);
    }
    let matches = glob(&base, f)?;
    Ok(matches.iter().map(|m| from_slash(path_join_os(&base, m))).collect())
}

/// `filepath.FromSlash`: on Windows `/` becomes `\` (Windows names are Unicode; what is not is taken as text).
fn from_slash(p: OsString) -> OsString {
    if cfg!(windows) { p.to_string_lossy().replace('/', "\\").into() } else { p }
}

/// `SplitPattern`: the part before the last slash that comes before any meta character (unescaped), and the rest.
fn split_pattern(p: &str) -> (String, &str) {
    let b = p.as_bytes();
    let mut split: Option<usize> = None;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'/' => split = Some(i),
            b'*' | b'?' | b'[' | b'{' => break,
            _ => {}
        }
        i += 1;
    }
    match split {
        Some(0) => ("/".to_string(), &p[1..]),
        Some(i) => (unescape_meta(&p[..i]), &p[i + 1..]),
        None => (".".to_string(), p),
    }
}

/// `glob.doGlob`. `first_segment`: the right-most part of the pattern, which can match files; `before_meta`: no meta
/// character came before (unused with the default options, kept for the shape of the Go code).
fn do_glob(fs: &DirFs, pattern: &str, m: Vec<OsString>, first_segment: bool, before_meta: bool) -> Vec<OsString> {
    let mut matches = m;
    let Some(pattern_start) = index_meta(pattern) else {
        // no meta characters: does the path exist?
        let path = unescape_meta(pattern);
        if exists(fs, &path) {
            matches.push(path.into());
        }
        return matches;
    };
    let mut dir = ".".to_string();
    let mut pattern = pattern;
    let mut split = last_index_slash_or_alt(pattern);
    if let Some(si) = split {
        if pattern.as_bytes()[si] == b'}' {
            match index_matched_opening_alt(&pattern[..si]) {
                None => {
                    // an unmatched } is nothing special
                    split = last_index_slash(&pattern[..si]);
                    if let Some(s) = split {
                        dir = pattern[..s].to_string();
                        pattern = &pattern[s + 1..];
                    }
                }
                Some(opening) => return glob_alts(fs, pattern, opening, si, matches, first_segment, before_meta),
            }
        } else {
            dir = pattern[..si].to_string();
            pattern = &pattern[si + 1..];
        }
    }
    // Go compares the indices with -1 for "none"
    let split_i = split.map_or(-1, |s| s as isize);
    if split_i <= pattern_start as isize {
        return glob_dir(fs, &unescape_meta(&dir), pattern, matches, first_segment, before_meta);
    }
    let dirs = do_glob(fs, &dir, matches.clone(), false, before_meta);
    // a directory whose name is not UTF-8 is not a valid path to read, in Go as here
    for d in dirs.iter().filter_map(|d| d.to_str()) {
        matches = glob_dir(fs, d, pattern, matches, first_segment, false);
    }
    matches
}

/// `glob.globAlts`: `{...}` between `opening` and `closing`.
fn glob_alts(
    fs: &DirFs,
    pattern: &str,
    opening: usize,
    closing: usize,
    m: Vec<OsString>,
    first_segment: bool,
    before_meta: bool,
) -> Vec<OsString> {
    let mut matches = m;
    let mut start = 0;
    let after = closing + 1;
    let split = last_index_slash_or_alt(&pattern[..opening]);
    let dirs = match split {
        Some(s) if pattern.as_bytes()[s] != b'}' => {
            let d = do_glob(fs, &pattern[..s], matches.clone(), false, before_meta);
            start = s + 1;
            d
        }
        _ => vec![OsString::new()],
    };
    for d in dirs.iter().filter_map(|d| d.to_str()) {
        let mut pat = opening + 1;
        let alt_start = matches.len();
        let mut this_start = alt_start;
        while pat < closing {
            let next = match index_next_alt(&pattern[pat..closing]) {
                Some(n) => n + pat,
                None => closing,
            };
            let alt = build_alt(&escape_meta(d), pattern, start, opening, pat, next, after);
            matches = do_glob(fs, &alt, matches, first_segment, before_meta);
            let len = matches.len();
            if alt_start != this_start && this_start != len {
                matches = sort_and_remove_dups(matches, alt_start, this_start, len);
                this_start = matches.len();
            } else {
                this_start = len;
            }
            pat = next + 1;
        }
    }
    matches
}

/// `glob.globDir`: the entries of `dir` that match a segment of the pattern.
fn glob_dir(
    fs: &DirFs,
    dir: &str,
    pattern: &str,
    m: Vec<OsString>,
    can_match_files: bool,
    _before_meta: bool,
) -> Vec<OsString> {
    let mut m = m;
    if pattern.is_empty() {
        // the pattern ended in a slash: the directory itself, if it is one
        if fs.stat(dir).is_some_and(|st| st.is_dir()) {
            m.push(dir.into());
        }
        return m;
    }
    if pattern == "**" {
        return glob_double_star(fs, dir, m, can_match_files);
    }
    let Some(ents) = fs.read_dir(dir) else { return m };
    for (name, ft) in &ents {
        if match_unvalidated(pattern, &name.to_string_lossy()) {
            let matched = can_match_files || fs.is_dir(dir, name, ft);
            if matched {
                m.push(path_join_os(dir, name));
            }
        }
    }
    m
}

/// `glob.globDoubleStar`: the directory and everything under it (only the directories unless files can match). The
/// directories still to read are a work list and not calls, so a tree deeper than the stack does not abort the
/// runner; the paths come in the order of Go's recursion.
fn glob_double_star(fs: &DirFs, dir: &str, m: Vec<OsString>, can_match_files: bool) -> Vec<OsString> {
    /// What is left to add: a directory to read, or a file to add as it is. The next one is the last.
    enum Todo {
        Dir(String),
        File(OsString),
    }
    let mut matches = m;
    let mut todo = vec![Todo::Dir(dir.to_string())];
    while let Some(t) = todo.pop() {
        let dir = match t {
            Todo::File(p) => {
                matches.push(p);
                continue;
            }
            Todo::Dir(d) => d,
        };
        let Some(ents) = fs.read_dir(&dir) else { continue };
        let mut next = Vec::new();
        for (name, ft) in &ents {
            if fs.is_dir(&dir, name, ft) {
                // Go cannot read a directory whose name is not UTF-8 (not a valid path): it adds nothing
                if let Some(name) = name.to_str() {
                    next.push(Todo::Dir(path_join(&dir, name)));
                }
            } else if can_match_files {
                next.push(Todo::File(path_join_os(&dir, name)));
            }
        }
        matches.push(dir.into());
        todo.extend(next.into_iter().rev());
    }
    matches
}

/// `glob.exists`: Stat, without a trailing slash.
fn exists(fs: &DirFs, name: &str) -> bool {
    let name = if name.len() > 1 && name.ends_with('/') { &name[..name.len() - 1] } else { name };
    fs.stat(name).is_some()
}

/// `indexMeta`: the first unescaped meta character.
fn index_meta(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'*' | b'?' | b'[' | b'{' => return Some(i),
            b'\\' => i += 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn unescaped_at(b: &[u8], i: usize) -> bool {
    i == 0 || b[i - 1] != b'\\'
}

/// `lastIndexSlashOrAlt`.
fn last_index_slash_or_alt(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    (0..b.len()).rev().find(|&i| (b[i] == b'/' || b[i] == b'}') && unescaped_at(b, i))
}

/// `lastIndexSlash`.
fn last_index_slash(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    (0..b.len()).rev().find(|&i| b[i] == b'/' && unescaped_at(b, i))
}

/// `indexMatchedOpeningAlt`: the `{` that matches a `}` just after the end of `s`.
fn index_matched_opening_alt(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut alts = 1;
    for i in (0..b.len()).rev() {
        if b[i] == b'}' && unescaped_at(b, i) {
            alts += 1;
        } else if b[i] == b'{' && unescaped_at(b, i) {
            alts -= 1;
            if alts == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `indexNextAlt` with escaping: the next comma outside nested braces.
fn index_next_alt(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut alts = 1;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'{' => alts += 1,
            b'}' => alts -= 1,
            b',' if alts == 1 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// `buildAlt`: the prefix, the part before the braces, one alternative and what follows the braces.
fn build_alt(
    prefix: &str,
    pattern: &str,
    start: usize,
    opening: usize,
    current: usize,
    next: usize,
    after: usize,
) -> String {
    let mut buf = String::new();
    if !prefix.is_empty() && prefix != "." {
        buf.push_str(prefix);
        buf.push('/');
    }
    buf.push_str(&pattern[start..opening]);
    buf.push_str(&pattern[current..next]);
    if after < pattern.len() {
        buf.push_str(&pattern[after..]);
    }
    buf
}

/// `sortAndRemoveDups`: merges two sorted runs of the matches in place, dropping duplicates.
fn sort_and_remove_dups<T: Ord + Default>(mut matches: Vec<T>, mut idx1: usize, idx2: usize, l: usize) -> Vec<T> {
    let mut l = l;
    while idx1 < idx2 {
        if matches[idx1] < matches[idx2] {
            idx1 += 1;
            continue;
        } else if matches[idx1] > matches[idx2] {
            let tmp = std::mem::take(&mut matches[idx1]);
            matches[idx1] = std::mem::take(&mut matches[idx2]);
            let mut shft = idx2 + 1;
            while shft < l && matches[shft] < tmp {
                matches[shft - 1] = std::mem::take(&mut matches[shft]);
                shft += 1;
            }
            matches[shft - 1] = tmp;
        } else {
            for shft in idx2 + 1..l {
                matches[shft - 1] = std::mem::take(&mut matches[shft]);
            }
            l -= 1;
            if idx2 == l {
                break;
            }
        }
        idx1 += 1;
    }
    matches.truncate(l);
    matches
}

/// `escapeMeta`.
fn escape_meta(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for c in p.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `unescapeMeta`: `\*` and the like become the character.
fn unescape_meta(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut it = p.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\'
            && let Some(&n) = it.peek()
            && matches!(n, '*' | '?' | '[' | ']' | '{' | '}')
        {
            out.push(n);
            it.next();
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_like_doublestar() {
        let t = std::env::temp_dir().join(format!("jal-glob-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        for f in ["a/b/c.txt", "a/b/d.md", "a/e.txt", "x.txt", ".h/y.txt"] {
            let p = t.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let root = t.to_string_lossy().into_owned();
        let g = |p: &str| glob(&root, p).unwrap();
        assert_eq!(g("*.txt"), vec!["x.txt"]);
        assert_eq!(g("a/**/*.txt"), vec!["a/e.txt", "a/b/c.txt"]);
        assert_eq!(g("a/**"), vec!["a", "a/b", "a/b/c.txt", "a/b/d.md", "a/e.txt"]);
        assert_eq!(g("a/b/"), vec!["a/b/"]);
        assert_eq!(g("a/*/"), vec!["a/b"]);
        assert_eq!(g("{x,a/e}.txt"), vec!["a/e.txt", "x.txt"]);
        assert_eq!(g("a/{b/*,*}.txt"), vec!["a/b/c.txt", "a/e.txt"]);
        assert_eq!(g("*/y.txt"), vec![".h/y.txt"]);
        assert!(g("../x.txt").is_empty());
        assert!(g("a/./e.txt").is_empty());
        assert!(g("nope").is_empty());
        assert_eq!(glob(&root, "a[").unwrap_err(), ERR_BAD_PATTERN);
        // FilepathGlob gives paths of the platform: on Windows `\` separates them, also where the pattern had `/`
        let native = |p: String| OsString::from(if cfg!(windows) { p.replace('/', "\\") } else { p });
        assert_eq!(filepath_glob(&format!("{root}/a/*.txt")).unwrap(), vec![native(format!("{root}/a/e.txt"))]);
        assert_eq!(filepath_glob(&format!("{root}/x.txt")).unwrap(), vec![native(format!("{root}/x.txt"))]);
        assert_eq!(filepath_glob("/").unwrap(), vec![native("/".to_string())]);
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn splits_patterns() {
        assert_eq!(split_pattern("/a/b/c*/d"), ("/a/b".to_string(), "c*/d"));
        assert_eq!(split_pattern("/a"), ("/".to_string(), "a"));
        assert_eq!(split_pattern("a*"), (".".to_string(), "a*"));
        assert_eq!(split_pattern("/x\\*y/z"), ("/x*y".to_string(), "z"));
    }

    #[test]
    fn merges_alternatives() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(sort_and_remove_dups(v(&["a", "c", "b", "d"]), 0, 2, 4), v(&["a", "b", "c", "d"]));
        assert_eq!(sort_and_remove_dups(v(&["b", "c", "b", "d"]), 0, 2, 4), v(&["b", "c", "d"]));
        // as in Go, a duplicate that the merge moves is kept
        assert_eq!(sort_and_remove_dups(v(&["a", "c", "b", "c"]), 0, 2, 4), v(&["a", "b", "c", "c"]));
    }
}
