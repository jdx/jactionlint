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
        let Ok(mut fh) = std::fs::File::open(crate::util::join2(root, f)) else { continue };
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
/// `filepath.WalkDir`, skipping `.git` directories, symbolic links and what cannot be read.
fn walk(root: &str, rel: &str, f: &mut dyn FnMut(&str)) {
    let dir = if rel.is_empty() { root.to_string() } else { crate::util::join2(root, rel) };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut ents: Vec<(String, std::fs::FileType)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?)))
        .collect();
    ents.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, ft) in ents {
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if ft.is_dir() {
            if name == ".git" {
                continue;
            }
            walk(root, &r, f);
        } else if ft.is_symlink() {
            continue;
        } else {
            f(&r);
        }
    }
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
}
