//! `hashFiles()` of the expressions of a job (hashfiles.go).

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use sha2::{Digest, Sha256};

use arbitre_config::glob::{match_unvalidated, validate_pattern};

/// `doublestar.Match`: false for a pattern that is not well formed.
pub(crate) fn glob_match(pattern: &str, name: &str) -> bool {
    validate_pattern(pattern) && match_unvalidated(pattern, name)
}

/// `hashFiles`: implements hashFiles() for the files under root: the SHA-256 of the SHA-256 digests of the files
/// that the patterns match, in path order. A pattern that starts with ! removes files. No match gives "".
pub fn hash_files(root: &str, patterns: &[String]) -> Result<String, String> {
    let mut include: Vec<&str> = Vec::new();
    let mut exclude: Vec<&str> = Vec::new();
    for p in patterns {
        let p = crate::util::trim_space(p);
        if p.is_empty() {
            continue;
        }
        match p.strip_prefix('!') {
            Some(x) => exclude.push(x),
            None => include.push(p),
        }
    }
    // The paths are those of the file system, which on Unix need not be UTF-8: they are kept as they are to open
    // the file and to order the digests (by their bytes, as v2 sorts them), and matched as text, as v2 matches them.
    let mut matched: BTreeSet<OsString> = BTreeSet::new();
    walk(root, &mut |rel: &OsStr| {
        let text = go_text(rel);
        let mut ok = include.iter().any(|p| glob_match(p.strip_prefix("./").unwrap_or(p), &text));
        if exclude.iter().any(|p| glob_match(p.strip_prefix("./").unwrap_or(p), &text)) {
            ok = false;
        }
        if ok {
            matched.insert(rel.to_owned());
        }
    });
    if matched.is_empty() {
        return Ok(String::new());
    }
    let mut all = Sha256::new();
    for f in &matched {
        let Some(mut fh) = open_regular(&Path::new(root).join(f)) else { continue };
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut failed = false;
        loop {
            match std::io::Read::read(&mut fh, &mut buf) {
                Ok(0) => break,
                Ok(k) => h.update(&buf[..k]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            continue;
        }
        all.update(h.finalize());
    }
    Ok(hex(&all.finalize()))
}

/// A path as Go's doublestar reads it when it matches: a byte that is not part of a UTF-8 sequence is one U+FFFD
/// (`utf8.DecodeRuneInString`), so `?` matches it. On Windows the names are UTF-16, and one that is not valid has
/// U+FFFD in its place, as Go converts it.
fn go_text(p: &OsStr) -> Cow<'_, str> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut b = p.as_bytes();
        if let Ok(s) = std::str::from_utf8(b) {
            return Cow::Borrowed(s);
        }
        let mut out = String::with_capacity(b.len() + 8);
        while !b.is_empty() {
            match std::str::from_utf8(b) {
                Ok(s) => {
                    out.push_str(s);
                    break;
                }
                Err(e) => {
                    let (ok, rest) = b.split_at(e.valid_up_to());
                    // SAFETY: from_utf8 checked these bytes
                    out.push_str(unsafe { std::str::from_utf8_unchecked(ok) });
                    out.push(char::REPLACEMENT_CHARACTER);
                    b = &rest[1..];
                }
            }
        }
        Cow::Owned(out)
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy()
    }
}

/// Calls `f` with the slash-separated path of each regular file under the directory, in lexical order like
/// `filepath.WalkDir`, skipping `.git` directories, symbolic links, special files and what cannot be read (v2 passes
/// over the errors of its walk too). The names are those of the file system. The directories still to read are a
/// work list and not calls, so a tree deeper than the stack, which a step can make by changing directories, does not
/// abort the runner.
fn walk(root: &str, f: &mut dyn FnMut(&OsStr)) {
    /// What is left: a directory to read, or a file to give to `f`. The next one is the last.
    enum Todo {
        Dir(OsString),
        File(OsString),
    }
    let mut todo = vec![Todo::Dir(OsString::new())];
    while let Some(t) = todo.pop() {
        let rel = match t {
            Todo::File(r) => {
                f(&r);
                continue;
            }
            Todo::Dir(r) => r,
        };
        let dir = if rel.is_empty() { Path::new(root).to_path_buf() } else { Path::new(root).join(&rel) };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut ents: Vec<(OsString, std::fs::FileType)> =
            rd.filter_map(|e| e.ok()).filter_map(|e| Some((e.file_name(), e.file_type().ok()?))).collect();
        ents.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ft) in ents.into_iter().rev() {
            let r = if rel.is_empty() {
                name.clone()
            } else {
                let mut r = rel.clone();
                r.push("/");
                r.push(&name);
                r
            };
            if ft.is_dir() {
                if name != ".git" {
                    todo.push(Todo::Dir(r));
                }
            } else if ft.is_file() {
                // Only regular files: a named pipe a step made would block the read for ever, outside the
                // cancellation of the job, and a device such as /dev/zero would never end (v2 reads them).
                todo.push(Todo::File(r));
            }
        }
    }
}

/// Opens a file for reading only if it is a regular file. On Unix the open does not block and does not follow a
/// symbolic link, so a named pipe put in the place of a file after the walk is skipped too.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let fh = o.open(path).ok()?;
    fh.metadata().ok()?.is_file().then_some(fh)
}

/// `hex.EncodeToString`.
pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestHashFiles`.
    #[test]
    fn test_hash_files() {
        let dir = std::env::temp_dir().join(format!("arbitre-hash-{}", std::process::id()));
        let d = dir.to_string_lossy().into_owned();
        let _ = std::fs::remove_dir_all(&dir);
        let write = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        write("a/go.sum", "one");
        write("b/go.sum", "two");
        write("c/skip.txt", "x");
        write(".git/go.sum", "ignored");
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sum = |s: &str| Sha256::digest(s.as_bytes());
        let mut want = Sha256::new();
        want.update(sum("one"));
        want.update(sum("two"));
        assert_eq!(hash_files(&d, &p(&["**/go.sum"])), Ok(hex(&want.finalize())));
        let mut only = Sha256::new();
        only.update(sum("two"));
        assert_eq!(hash_files(&d, &p(&["**/go.sum", "!a/**"])), Ok(hex(&only.finalize())), "negation");
        assert_eq!(hash_files(&d, &p(&["**/nothing"])), Ok(String::new()), "no match");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Names that are not UTF-8 (legal on Linux) are hashed as the files they name, two names with the same text
    /// once made UTF-8 are two files, and the digests come in the byte order of the paths, as v2 sorts them (`a.txt`
    /// before `a/b`). A pattern matches such a name as doublestar does, one U+FFFD for each byte that is not UTF-8.
    // Linux only: APFS on macOS refuses a name that is not UTF-8 (EILSEQ).
    #[cfg(target_os = "linux")]
    #[test]
    fn test_hash_files_of_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let t = crate::fetch::tests::TempDir::new();
        let files: [(&[u8], &str); 5] = [
            (b"caf\xe9.txt", "one"),
            (b"caf\xe8.txt", "two"),
            (b"a/b", "three"),
            (b"a.txt", "four"),
            (b"x\xf0\x9f.txt", "five"),
        ];
        std::fs::create_dir(t.0.join("a")).unwrap();
        for (f, body) in files {
            std::fs::write(t.0.join(OsStr::from_bytes(f)), body).unwrap();
        }
        let root = t.0.to_str().unwrap();
        // v2: the SHA-256 of the SHA-256 of each file, the paths sorted as Go strings (bytes)
        let v2 = |names: &[&[u8]]| {
            let mut names = names.to_vec();
            names.sort();
            let mut all = Sha256::new();
            for n in names {
                let body = files.iter().find(|(f, _)| *f == n).unwrap().1;
                all.update(Sha256::digest(body.as_bytes()));
            }
            hex(&all.finalize())
        };
        let hash = |p: &str| hash_files(root, &[p.to_string()]).unwrap();
        assert_eq!(hash("caf?.txt"), v2(&[b"caf\xe9.txt", b"caf\xe8.txt"]));
        assert_eq!(hash("**"), v2(&files.map(|(f, _)| f)));
        // what hashFiles of v2 printed for these files
        assert_eq!(hash("**"), "464fe52bd1bb8a0d9506451cb210c68c56cb58d4cc4614711e8d1b617c691582");
        assert_eq!(hash("x??.txt"), v2(&[b"x\xf0\x9f.txt"]), "a byte that is not UTF-8 is one character");
        assert_eq!(hash("x?.txt"), "");
    }

    /// A named pipe under the workspace is not hashed: opening it would wait for ever for a writer.
    #[cfg(unix)]
    #[test]
    fn test_hash_files_skips_fifo() {
        let dir = std::env::temp_dir().join(format!("jal-hash-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        let fifo = std::ffi::CString::new(dir.join("pipe").to_string_lossy().into_owned()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let d = dir.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(hash_files(&d, &["**".to_string()])));
        let got = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("hashFiles blocked on a named pipe");
        let mut want = Sha256::new();
        want.update(Sha256::digest(b"one"));
        assert_eq!(got, Ok(hex(&want.finalize())));
        // The open itself refuses a pipe, for one put in the place of a file after the walk.
        assert!(open_regular(&dir.join("pipe")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tree deeper than the stack, which a step can make by changing directories, is walked as far as a path can
    /// reach without aborting the runner.
    #[cfg(unix)]
    #[test]
    fn test_hash_files_of_a_tree_deeper_than_the_stack() {
        use crate::util::{DEEP, deep_tree, on_small_stack};
        let t = crate::fetch::tests::TempDir::new();
        std::fs::write(t.0.join("a.txt"), "one").unwrap();
        std::fs::create_dir(t.0.join("deep")).unwrap();
        deep_tree(&t.0.join("deep"), DEEP);
        let d = t.0.to_string_lossy().into_owned();
        let got = on_small_stack(|| hash_files(&d, &["*.txt".to_string()]));
        let mut want = Sha256::new();
        want.update(Sha256::digest(b"one"));
        assert_eq!(got, Ok(hex(&want.finalize())));
    }
}
