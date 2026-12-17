//! Writing a fixed file (`writeFileUnchanged` and `writeFileKeepingMode` of fix.go).

use std::io::Write;
use std::path::{Path, PathBuf};

use jactionlint_core::gofmt::go_quote;

use jactionlint_config::gopath::{errno_text, path_error};

/// `writeFileUnchanged`: writes the new text of the file unless the file changed since it was read.
pub fn write_file_unchanged(path: &str, old: &[u8], new: &[u8]) -> Result<(), String> {
    let cur = jactionlint_config::gopath::read_file(path)
        .map_err(|(_, msg)| format!("could not write {}: {msg}", go_quote(path)))?;
    if cur != old {
        return Err(format!("could not write {}: the file changed while it was being fixed", go_quote(path)));
    }
    write_file_keeping_mode(path, new)
}

/// `writeFileKeepingMode`: overwrites the file with the content atomically: it writes a temporary file in the same
/// directory and renames it over the file, so a crash leaves the old or the new content and never half of it. It
/// keeps the permission bits and writes the bytes as they are, so line breaks (CRLF) are kept. A symbolic link is
/// followed, so the link stays a link.
pub fn write_file_keeping_mode(path: &str, b: &[u8]) -> Result<(), String> {
    // The target of a link is kept as a path, which need not be UTF-8: a link must not be replaced by a regular file
    // because the name of its target is not text
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let path = real.as_path();
    let q = quote_path(path);
    let shown = path.to_string_lossy();
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644)
    };
    let dir = path.parent().map(|d| if d.as_os_str().is_empty() { Path::new(".") } else { d });
    let dir = dir.unwrap_or(Path::new("."));
    let (mut tmp, name) = match create_temp(dir) {
        Ok(t) => t,
        Err(e) => {
            // Writing in place would truncate the file first, and a failure in the middle (a full disk) loses it
            return Err(format!(
                "could not write {q}: no temporary file can be made in its directory, so the file was left as it was: {}",
                path_error("open", &dir.join(".jactionlint-fix-*").to_string_lossy(), &e)
            ));
        }
    };
    struct Remove<'a>(&'a Path);
    impl Drop for Remove<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0); // nothing after the rename
        }
    }
    let _remove = Remove(&name);
    let tn = name.to_string_lossy().into_owned();
    tmp.write_all(b).map_err(|e| format!("could not write {q}: {}", path_error("write", &tn, &e)))?;
    tmp.sync_all().map_err(|e| format!("could not write {q}: {}", path_error("sync", &tn, &e)))?;
    drop(tmp);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("could not write {q}: {}", path_error("chmod", &tn, &e)))?;
    }
    std::fs::rename(&name, path).map_err(|e| {
        format!("could not write {q}, which was left as it was: rename {tn} {shown}: {}", errno_text(&e))
    })?;
    Ok(())
}

/// `%q` of a path, whose bytes need not be UTF-8 on Unix: Go quotes the bytes of a string which are not.
fn quote_path(p: &Path) -> String {
    #[cfg(unix)]
    {
        jactionlint_core::gofmt::go_quote_bytes(std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()))
    }
    #[cfg(not(unix))]
    {
        go_quote(&p.to_string_lossy())
    }
}

/// `os.CreateTemp(dir, ".jactionlint-fix-*")`: a new file that only its owner may read (0600, as in Go), so that the
/// content of a private file is not readable by others before its mode is restored.
fn create_temp(dir: &Path) -> std::io::Result<(std::fs::File, std::path::PathBuf)> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut last = None;
    for i in 0..10000u128 {
        let n =
            (seed.wrapping_mul(6364136223846793005).wrapping_add(i) ^ u128::from(std::process::id())) % 1_000_000_000;
        let name = dir.join(format!(".jactionlint-fix-{n}"));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        match o.open(&name) {
            Ok(f) => return Ok((f, name)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no temporary file name")))
}

#[cfg(test)]
mod tests {
    /// The temporary file is private from the start, whatever the umask, as `os.CreateTemp` makes it.
    #[cfg(unix)]
    #[test]
    fn temp_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("jactionlint-fix-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (f, name) = super::create_temp(&dir).unwrap();
        let mode = f.metadata().unwrap().permissions().mode() & 0o777;
        drop(f);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(name.file_name().unwrap().to_str().unwrap().starts_with(".jactionlint-fix-"), "{name:?}");
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    /// A link is followed to its target even when the path of the target is not UTF-8, so the link stays a link.
    #[cfg(unix)]
    #[test]
    fn follows_link_to_non_utf8_target() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("jactionlint-fix-write-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let target_dir = dir.join(std::ffi::OsStr::from_bytes(b"t\xff"));
        if let Err(e) = std::fs::create_dir_all(&target_dir) {
            let _ = std::fs::remove_dir_all(&dir);
            // A file system which takes only UTF-8 names (APFS on macOS) refuses the name with EILSEQ, so no such
            // target can exist there
            assert_eq!(e.raw_os_error(), Some(libc::EILSEQ), "{e}");
            eprintln!("skipped: the file system refuses a name which is not UTF-8: {e}");
            return;
        }
        let target = target_dir.join("ci.yaml");
        std::fs::write(&target, "old\n").unwrap();
        let link = dir.join("link.yaml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let res = super::write_file_keeping_mode(link.to_str().unwrap(), b"new\n");
        let is_link = std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink();
        let content = std::fs::read(&target).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        res.unwrap();
        assert!(is_link, "the link was replaced by a regular file");
        assert_eq!(content, b"new\n");
    }
}
