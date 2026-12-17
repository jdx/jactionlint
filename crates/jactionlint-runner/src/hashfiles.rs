//! `hashFiles()` of the expressions of a job (hashfiles.go).

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use jactionlint_config::glob::{match_unvalidated, validate_pattern};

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
    let mut matched: BTreeSet<String> = BTreeSet::new();
    walk(root, "", &mut |rel: &str| {
        let mut ok = include.iter().any(|p| glob_match(p.strip_prefix("./").unwrap_or(p), rel));
        if exclude.iter().any(|p| glob_match(p.strip_prefix("./").unwrap_or(p), rel)) {
            ok = false;
        }
        if ok {
            matched.insert(rel.to_string());
        }
    });
    if matched.is_empty() {
        return Ok(String::new());
    }
    let mut all = Sha256::new();
    for f in &matched {
        let Some(mut fh) = open_regular(&crate::util::join2(root, f)) else { continue };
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

/// Calls `f` with the slash-separated path of each regular file under the directory, in lexical order like
/// `filepath.WalkDir`, skipping `.git` directories, symbolic links, special files and what cannot be read. The
/// directories still to read are a work list and not calls, so a tree deeper than the stack, which a step can make by
/// changing directories, does not abort the runner.
fn walk(root: &str, rel: &str, f: &mut dyn FnMut(&str)) {
    /// What is left: a directory to read, or a file to give to `f`. The next one is the last.
    enum Todo {
        Dir(String),
        File(String),
    }
    let mut todo = vec![Todo::Dir(rel.to_string())];
    while let Some(t) = todo.pop() {
        let rel = match t {
            Todo::File(r) => {
                f(&r);
                continue;
            }
            Todo::Dir(r) => r,
        };
        let dir = if rel.is_empty() { root.to_string() } else { crate::util::join2(root, &rel) };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut ents: Vec<(String, std::fs::FileType)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?)))
            .collect();
        ents.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ft) in ents.into_iter().rev() {
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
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
fn open_regular(path: &str) -> Option<std::fs::File> {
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
        let dir = std::env::temp_dir().join(format!("jal-hash-{}", std::process::id()));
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
        assert!(open_regular(&dir.join("pipe").to_string_lossy()).is_none());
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
