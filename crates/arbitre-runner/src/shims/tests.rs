//! Unit tests of the shims. The tests of actions_test.go that run whole workflows (`TestArtifactsAndCheckoutShim`,
//! `TestCacheShim`, `TestCacheShimRefusesPoisonedArchive`) are in crates/arbitre/tests/run_shims.rs, which runs
//! the binary, because the sandbox starts the binary again as its helper.

use std::collections::BTreeMap;
use std::io::Write;

use super::cache::{entry_name, extract_cache, new_cache_plan, write_cache_archive};
use super::*;
use crate::archive::{GzWriter, Header, TYPE_REG, TarWriter};
use crate::fetch::tests::TempDir;
use sha2::Digest;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn os(v: &[&str]) -> Vec<std::ffi::OsString> {
    v.iter().map(|x| x.into()).collect()
}

fn write(root: &str, rel: &str, body: &str) {
    let p = join2(root, rel);
    std::fs::create_dir_all(dir(&p)).unwrap();
    std::fs::write(p, body).unwrap();
}

/// The real path of the directory (`filepath.EvalSymlinks`). On Windows `canonicalize` returns a verbatim path
/// (`\\?\C:\...`), in which `/` does not separate; the drive path it names is the same directory.
fn real(t: &TempDir) -> String {
    let r = std::fs::canonicalize(&t.0).unwrap().to_string_lossy().into_owned();
    match r.strip_prefix(r"\\?\") {
        Some(drive) if cfg!(windows) && drive.as_bytes().get(1) == Some(&b':') => drive.to_string(),
        _ => r,
    }
}

#[test]
fn common_dir_of_files() {
    assert_eq!(common_dir(&os(&["a/b/c.txt", "a/b/d/e.txt"])), "a/b");
    assert_eq!(common_dir(&os(&["a/b/c.txt", "a/x/e.txt"])), "a");
    assert_eq!(common_dir(&os(&["a/b/c.txt", "x/e.txt"])), "");
    assert_eq!(common_dir(&os(&["a/b/c.txt", "e.txt"])), "");
    assert_eq!(common_dir(&os(&["c.txt"])), "");
    assert_eq!(common_dir(&os(&["a/c.txt"])), "a");
}

/// The first upload of a name takes its directory at once: a parallel upload of the same name is refused before
/// either has copied a file, or replaces it with overwrite.
#[test]
fn artifact_names_are_reserved() {
    let t = TempDir::new();
    let base = real(&t);
    let dest = join2(&join2(&base, "artifacts"), "dist");
    let l = std::sync::Mutex::new(());
    reserve_artifact(&l, &base, &dest, "dist", false).unwrap();
    assert!(std::fs::metadata(&dest).unwrap().is_dir());
    assert_eq!(
        reserve_artifact(&l, &base, &dest, "dist", false).unwrap_err(),
        "an artifact named \"dist\" already exists (pass overwrite: true to replace it)"
    );
    write(&dest, "a.txt", "first");
    write(&dest, "sub/b.txt", "first");
    reserve_artifact(&l, &base, &dest, "dist", true).unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0, "overwrite kept the files of the first upload");
}

#[test]
fn rel_to_the_workspace() {
    // An absolute path has a volume on Windows, and the result has `/` there too
    let (w, other) = if cfg!(windows) { (r"C:\w", r"C:\other\dist") } else { ("/w", "/other/dist") };
    let sep = arbitre_config::gopath::SEPARATOR;
    assert_eq!(rel(w, "./dist/a"), "dist/a");
    assert_eq!(rel(w, &format!("{w}{sep}dist")), "dist");
    assert_eq!(rel(w, &format!("{w}{sep}dist{sep}a")), "dist/a");
    assert_eq!(rel(w, other), other);
    assert_eq!(rel(w, "dist/**"), "dist/**");
    // a name that starts with two dots is in the workspace (v2 kept the absolute path, which matches nothing)
    assert_eq!(rel(w, &format!("{w}{sep}..foo")), "..foo");
    assert_eq!(rel(w, &format!("{w}{sep}..cache{sep}f")), "..cache/f");
    let up = format!("{w}{sep}..{sep}x");
    assert_eq!(rel(w, &up), up);
}

#[cfg(unix)]
#[test]
fn upload_files_skips_links_hidden_and_excluded() {
    let t = TempDir::new();
    let w = real(&t);
    write(&w, "dist/a.txt", "a");
    write(&w, "dist/sub/b.txt", "b");
    write(&w, "dist/sub/skip/c.txt", "c");
    write(&w, "dist/.secret", "s");
    let outside = TempDir::new();
    let target = join2(&real(&outside), "target.txt");
    std::fs::write(&target, "t").unwrap();
    std::os::unix::fs::symlink(&target, join2(&w, "dist/link")).unwrap();
    let (files, links) = upload_files(&w, &["dist/", "!dist/sub/skip", ""], false);
    assert_eq!(files, os(&["dist/a.txt", "dist/sub/b.txt"]));
    assert_eq!(links, 1);
    let (files, _) = upload_files(&w, &[" dist/** ", "!dist/sub/**"], true);
    assert_eq!(files, os(&["dist/.secret", "dist/a.txt"]));
    let (files, links) = upload_files(&w, &[&format!("{w}/dist/link"), "../x", &target], false);
    assert!(files.is_empty());
    assert_eq!(links, 1);
}

/// A named pipe in an uploaded directory is passed over and the regular files beside it are uploaded, as in v2,
/// where `copyEntry` copies nothing for it. The pipe is never opened, so the upload does not wait for a writer.
#[cfg(unix)]
#[test]
fn upload_passes_over_a_named_pipe_in_a_directory() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, art) = (join2(&root, "w"), join2(&root, "art"));
    write(&w, "dist/a.txt", "a");
    let fifo = std::ffi::CString::new(join2(&w, "dist/pipe")).unwrap();
    // SAFETY: a valid C string
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let (files, _) = upload_files(&w, &["dist/"], false);
    assert_eq!(files, os(&["dist/a.txt", "dist/pipe"]), "v2 lists the pipe too");
    let dest = join2(&art, "dist");
    let mut warnings = Vec::new();
    assert_eq!(copy_uploads(&w, &files, &root, &dest, &mut |m| warnings.push(m)), Ok(1));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(std::fs::read_to_string(join2(&dest, "a.txt")).unwrap(), "a");
    assert!(std::fs::symlink_metadata(join2(&dest, "pipe")).is_err(), "the pipe was copied");
}

#[cfg(unix)]
#[test]
fn resolve_inside_refuses_links_out() {
    let t = TempDir::new();
    let w = real(&t);
    std::fs::create_dir_all(join2(&w, "in")).unwrap();
    let outside = TempDir::new();
    std::os::unix::fs::symlink(real(&outside), join2(&w, "out")).unwrap();
    assert_eq!(resolve_inside(&w, "in/new/file").unwrap(), join2(&w, "in/new/file"));
    assert_eq!(resolve_inside(&w, ".").unwrap(), w);
    let err = resolve_inside(&w, "out/x").unwrap_err();
    assert_eq!(err, format!("{w}/out/x resolves outside the workspace (a symlink?)"));
    assert!(resolve_inside(&w, "../x").is_err());
}

#[test]
fn cache_plan() {
    let m = |kv: &[(&str, &str)]| kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
    let p = new_cache_plan(&m(&[("path", "a\r\n \n b \n"), ("key", " k "), ("restore-keys", "x-\ny-")])).unwrap();
    assert_eq!(p.patterns, s(&["a", "b"]));
    assert_eq!(p.key, "k");
    assert_eq!(p.restore, s(&["x-", "y-"]));
    // sha256("a|b|gzip|arbitre-shim-1"), what v2 computes
    assert_eq!(p.version, crate::hashfiles::hex(&sha2::Sha256::digest(b"a|b|gzip|arbitre-shim-1")));
    assert_eq!(new_cache_plan(&m(&[("key", "k")])).unwrap_err(), "input required and not supplied: path");
    assert_eq!(new_cache_plan(&m(&[("path", "a")])).unwrap_err(), "input required and not supplied: key");
    assert_eq!(
        new_cache_plan(&m(&[("path", "a"), ("key", "a,b")])).unwrap_err(),
        "key \"a,b\" must not contain commas"
    );
    let long = "k".repeat(513);
    assert_eq!(new_cache_plan(&m(&[("path", "a"), ("key", &long)])).unwrap_err(), "key must be at most 512 characters");
}

#[cfg(unix)]
#[test]
fn cache_archive_round_trip() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    write(&w, "build/out/keep.txt", "keep");
    write(&w, "build/out/skip.txt", "skip");
    write(&h, ".cache/demo/stamp", "stamp");
    std::os::unix::fs::symlink("keep.txt", join2(&w, "build/out/link")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", join2(&w, "build/out/outside")).unwrap();
    let arch = join2(&root, "a.tgz");
    let pats = s(&["~/.cache/demo", "build/out", "!build/out/skip.txt", "/etc/hostname"]);
    let n = write_cache_archive(&arch, &pats, &w, &h).unwrap();
    // h/.cache/demo, its stamp, w/build/out, keep.txt, link, outside
    assert_eq!(n, 6);
    assert_eq!(write_cache_archive(&join2(&root, "b.tgz"), &s(&["nothing"]), &w, &h).unwrap(), 0);
    assert_eq!(
        write_cache_archive(&arch, &s(&["a["]), &w, &h).unwrap_err(),
        "bad path pattern \"a[\": syntax error in pattern"
    );
    write_cache_archive(&arch, &pats, &w, &h).unwrap();

    let (w2, h2) = (join2(&root, "w2"), join2(&root, "h2"));
    std::fs::create_dir_all(&w2).unwrap();
    std::fs::create_dir_all(&h2).unwrap();
    extract_cache(&arch, &w2, &h2).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w2, "build/out/keep.txt")).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(join2(&h2, ".cache/demo/stamp")).unwrap(), "stamp");
    assert!(std::fs::metadata(join2(&w2, "build/out/skip.txt")).is_err());
    assert_eq!(std::fs::read_link(join2(&w2, "build/out/link")).unwrap().to_string_lossy(), "keep.txt");
    // a link that leaves the directory is not restored
    assert!(std::fs::symlink_metadata(join2(&w2, "build/out/outside")).is_err());
}

/// A workspace reached through a link (a repository under a linked directory, or `/var` on macOS) restores the
/// links of its cache that stay inside it, and still not the ones that leave it.
#[cfg(unix)]
#[test]
fn cache_restore_keeps_links_of_a_linked_workspace() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    write(&w, "out/keep.txt", "keep");
    std::fs::create_dir_all(join2(&w, "out/sub")).unwrap();
    std::os::unix::fs::symlink("keep.txt", join2(&w, "out/link")).unwrap();
    std::os::unix::fs::symlink("../keep.txt", join2(&w, "out/sub/up")).unwrap();
    std::os::unix::fs::symlink("../../..", join2(&w, "out/sub/out")).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    let arch = join2(&root, "a.tgz");
    write_cache_archive(&arch, &s(&["out"]), &w, &h).unwrap();

    let (w2, h2) = (join2(&root, "real-w2"), join2(&root, "h2"));
    std::fs::create_dir_all(&w2).unwrap();
    std::fs::create_dir_all(&h2).unwrap();
    let linked = join2(&root, "w2");
    std::os::unix::fs::symlink(&w2, &linked).unwrap();
    extract_cache(&arch, &linked, &h2).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w2, "out/keep.txt")).unwrap(), "keep");
    assert_eq!(std::fs::read_link(join2(&w2, "out/link")).unwrap().to_string_lossy(), "keep.txt");
    assert_eq!(std::fs::read_link(join2(&w2, "out/sub/up")).unwrap().to_string_lossy(), "../keep.txt");
    // a link that leaves the directory is not restored
    assert!(std::fs::symlink_metadata(join2(&w2, "out/sub/out")).is_err());
}

/// A cache of the whole workspace or home (`path: .`, `path: ~`) restores: its first entry is the root itself.
#[test]
fn cache_of_whole_roots_restores() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    write(&w, "src/a.txt", "a");
    write(&h, ".cache/b.txt", "b");
    let arch = join2(&root, "a.tgz");
    // w, w/src, w/src/a.txt, h, h/.cache, h/.cache/b.txt
    assert_eq!(write_cache_archive(&arch, &s(&[".", "~"]), &w, &h).unwrap(), 6);
    assert_eq!(archive_names(&arch), ["h/", "h/.cache/", "h/.cache/b.txt", "w/", "w/src/", "w/src/a.txt"]);
    let (w2, h2) = (join2(&root, "w2"), join2(&root, "h2"));
    std::fs::create_dir_all(&w2).unwrap();
    std::fs::create_dir_all(&h2).unwrap();
    extract_cache(&arch, &w2, &h2).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w2, "src/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(join2(&h2, ".cache/b.txt")).unwrap(), "b");

    // a file cannot take the place of a root
    let hdr = Header { name: "w".into(), typeflag: TYPE_REG, size: 1, mode: 0o644, ..Header::default() };
    let bad = join2(&root, "bad.tgz");
    std::fs::write(&bad, archive_of(&[hdr])).unwrap();
    let err = extract_cache(&bad, &w2, &h2).unwrap_err();
    assert_eq!(err, "the archive has an entry \"w\" in the place of the workspace or the home directory");
    assert!(std::fs::metadata(&w2).unwrap().is_dir());
}

/// A file behind a link to a directory out of the workspace is not read: the step could have made the link to have
/// the runner archive a file that the sandbox keeps from it.
#[cfg(unix)]
#[test]
fn cache_archive_does_not_follow_links_to_directories() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, h, private) = (join2(&root, "w"), join2(&root, "h"), join2(&root, "private"));
    write(&w, "ok.txt", "ok");
    write(&h, "ok.txt", "ok");
    write(&private, "secret", "s3cret");
    std::os::unix::fs::symlink(&private, join2(&w, "link")).unwrap();
    std::os::unix::fs::symlink(&private, join2(&h, "link")).unwrap();
    let arch = join2(&root, "a.tgz");
    for pat in ["link/secret", "link/*", "link/**", "~/link/secret"] {
        let err = write_cache_archive(&arch, &s(&["ok.txt", pat]), &w, &h).unwrap_err();
        assert!(err.ends_with("link in its path is a symbolic link"), "{pat}: {err}");
        let b = std::fs::read(&arch).unwrap_or_default();
        assert!(!b.windows(6).any(|x| x == b"s3cret"), "{pat}: the archive has the private file");
    }
    // the link itself is archived as a link
    assert_eq!(write_cache_archive(&arch, &s(&["link", "ok.txt"]), &w, &h).unwrap(), 2);
}

fn archive_of(hdrs: &[Header]) -> Vec<u8> {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    for h in hdrs {
        tw.write_header(h).unwrap();
        tw.write_all(b"x").unwrap();
    }
    tw.finish().unwrap().finish().unwrap()
}

#[cfg(unix)]
#[test]
fn extract_refuses_poisoned_entries() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    let victim = join2(&root, "victim");
    let reg =
        |name: &str| Header { name: name.to_string(), typeflag: TYPE_REG, mode: 0o644, size: 1, ..Header::default() };
    for (name, want) in [
        (format!("a/{victim}"), "outside the workspace and the home directory"),
        ("w/../../../escape".to_string(), "outside the workspace and the home directory"),
        (victim.clone(), "outside the workspace and the home directory"),
    ] {
        let arch = join2(&root, "p.tgz");
        std::fs::write(&arch, archive_of(&[reg(&name)])).unwrap();
        let err = extract_cache(&arch, &w, &h).unwrap_err();
        assert!(err.contains(want), "{name}: {err}");
        assert!(std::fs::metadata(&victim).is_err());
    }
    // a link planted in the workspace is not written through
    std::os::unix::fs::symlink(&root, join2(&w, "planted")).unwrap();
    let arch = join2(&root, "p.tgz");
    std::fs::write(&arch, archive_of(&[reg("w/planted/victim")])).unwrap();
    let err = extract_cache(&arch, &w, &h).unwrap_err();
    assert!(
        err.starts_with("w/planted/victim: ") && err.ends_with("resolves outside the workspace (a symlink?)"),
        "{err}"
    );
    assert!(std::fs::metadata(&victim).is_err());
}

#[test]
fn short_sha_keeps_twelve() {
    assert_eq!(short_sha("0123456789abcdef"), "0123456789ab");
    assert_eq!(short_sha("abc"), "abc");
}

/// A link that a step (a `background: true` one, say) puts in the place of a directory or of the file of an
/// artifact download after the check of the path does not make the runner write through it: the file is opened one
/// name at a time from the workspace, without following a link.
#[cfg(unix)]
#[test]
fn artifact_copy_does_not_follow_a_link_planted_after_the_check() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, outside) = (join2(&root, "w"), join2(&root, "outside"));
    write(&root, "src/f.txt", "artifact");
    write(&outside, "secret", "keep");
    std::fs::create_dir_all(&w).unwrap();
    let src = join2(&root, "src/f.txt");
    let open = |p: &str| std::fs::File::open(p).unwrap();
    let secret = || std::fs::read_to_string(join2(&outside, "secret")).unwrap();
    // the directory was checked, then became a link out
    std::os::unix::fs::symlink(&outside, join2(&w, "dl")).unwrap();
    assert!(copy_file(open(&src), &src, &w, join2(&w, "dl/secret")).is_err());
    assert_eq!(secret(), "keep", "the copy went through a link in the place of its directory");
    assert!(make_dir_beneath(&w, join2(&w, "dl/sub")).is_err());
    assert!(!std::path::Path::new(&join2(&outside, "sub")).exists(), "a directory was made through a link");
    // the file was checked, then became a link out
    std::os::unix::fs::symlink(join2(&outside, "secret"), join2(&w, "f.txt")).unwrap();
    assert!(copy_file(open(&src), &src, &w, join2(&w, "f.txt")).is_err());
    assert_eq!(secret(), "keep", "the copy went through a link in the place of its file");
    // a regular file is replaced, and the directories of a new one are made
    write(&w, "g.txt", "an older and longer content");
    copy_file(open(&src), &src, &w, join2(&w, "g.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w, "g.txt")).unwrap(), "artifact");
    copy_file(open(&src), &src, &w, join2(&w, "new/dir/h.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w, "new/dir/h.txt")).unwrap(), "artifact");
    make_dir_beneath(&w, join2(&w, "made/here")).unwrap();
    assert!(std::fs::metadata(join2(&w, "made/here")).unwrap().is_dir());
}

/// An upload does not read through a link that a step put in the place of a directory or of a file of the upload
/// after the check of its path: the file is opened one name at a time from the workspace, without following a link,
/// so a private file of this machine does not become an artifact.
#[cfg(unix)]
#[test]
fn upload_does_not_follow_a_link_planted_after_the_check() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new();
    let root = real(&t);
    let (w, private, art) = (join2(&root, "w"), join2(&root, "private"), join2(&root, "art"));
    write(&w, "data/id_rsa", "public");
    write(&private, "id_rsa", "s3cret");
    let src = resolve_inside(&w, "data/id_rsa").unwrap();
    // the directory was checked, then became a link out
    std::fs::rename(join2(&w, "data"), join2(&w, "old")).unwrap();
    std::os::unix::fs::symlink(&private, join2(&w, "data")).unwrap();
    let err = copy_upload(&w, &src, &root, join2(&art, "a")).unwrap_err();
    assert!(err.ends_with("data in its path is a symbolic link"), "{err}");
    assert!(
        std::fs::metadata(join2(&art, "a")).is_err(),
        "the upload read through a link in the place of its directory"
    );
    // the file was checked, then became a link out
    std::fs::remove_file(join2(&w, "data")).unwrap();
    std::fs::rename(join2(&w, "old"), join2(&w, "data")).unwrap();
    std::fs::remove_file(&src).unwrap();
    std::os::unix::fs::symlink(join2(&private, "id_rsa"), &src).unwrap();
    assert!(copy_upload(&w, &src, &root, join2(&art, "b")).is_err());
    assert!(std::fs::metadata(join2(&art, "b")).is_err(), "the upload read through a link in the place of its file");
    // a regular file is copied with its permissions, and its size is returned
    std::fs::remove_file(&src).unwrap();
    write(&w, "data/id_rsa", "public");
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(copy_upload(&w, &src, &root, join2(&art, "c/d")).unwrap(), 6);
    assert_eq!(std::fs::read_to_string(join2(&art, "c/d")).unwrap(), "public");
    assert_eq!(std::fs::metadata(join2(&art, "c/d")).unwrap().permissions().mode() & 0o777, 0o750);
}

/// A file name that is not UTF-8 is legal on Unix. An upload keeps its bytes, whether a directory, a wildcard or `**`
/// matches it, and does not take it for another name with the same text; a download writes it back with the same
/// bytes. v2 does the same, its strings being bytes.
// Linux only: APFS on macOS refuses a name that is not UTF-8 (EILSEQ).
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_utf8_round_trip() {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;
    let t = TempDir::new();
    let root = real(&t);
    let (w, art) = (join2(&root, "w"), join2(&root, "run/artifacts"));
    let path = |dir: &str, rel: &[u8]| -> std::path::PathBuf { std::path::Path::new(dir).join(OsStr::from_bytes(rel)) };
    // two names with the same text once made UTF-8 (each byte becomes U+FFFD), and a directory
    let files: [(&[u8], &str); 4] = [
        (b"dist/caf\xe9.txt", "one"),
        (b"dist/caf\xe8.txt", "two"),
        (b"dist/d\xff/caf\xe9.txt", "three"),
        (b"dist/ok.txt", "ok"),
    ];
    std::fs::create_dir_all(path(&w, b"dist/d\xff")).unwrap();
    for (f, body) in files {
        std::fs::write(path(&w, f), body).unwrap();
    }
    let mut want: Vec<OsString> = files.iter().map(|(f, _)| OsStr::from_bytes(f).to_owned()).collect();
    want.sort();
    for pat in ["dist/", "dist/**", "dist/*"] {
        let (got, _) = upload_files(&w, &[pat], false);
        assert_eq!(got, want, "{pat}");
    }
    let (got, _) = upload_files(&w, &["dist/caf?.txt"], false);
    assert_eq!(got, want[..2], "a wildcard that matches the names");

    let (got, _) = upload_files(&w, &["dist/"], false);
    let dest = join2(&art, "raw");
    let mut warnings = Vec::new();
    let total = copy_uploads(&w, &got, &root, &dest, &mut |m| warnings.push(m)).unwrap();
    assert_eq!((total, warnings), (13, Vec::<String>::new()));
    for (f, body) in files {
        let kept = path(&dest, &f[b"dist/".len()..]);
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), body, "{kept:?}");
    }

    let dl = join2(&w, "got");
    copy_artifact(&root, &art, "raw", &dl, &w).unwrap();
    for (f, body) in files {
        let back = path(&dl, &f[b"dist/".len()..]);
        assert_eq!(std::fs::read_to_string(&back).unwrap(), body, "{back:?}");
    }
    let mut names: Vec<OsString> = std::fs::read_dir(&dl).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    let raw = |b: &[u8]| OsStr::from_bytes(b).to_owned();
    assert_eq!(names, vec![raw(b"caf\xe8.txt"), raw(b"caf\xe9.txt"), raw(b"d\xff"), raw(b"ok.txt")]);
}

/// A name at the root of the workspace that starts with two dots (`..foo`, a hidden file to upload with
/// `include-hidden-files`) is a name in it, not its parent: it is uploaded. A path that does leave it is refused.
#[cfg(unix)]
#[test]
fn upload_of_a_name_that_starts_with_two_dots() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, art) = (join2(&root, "w"), join2(&root, "art"));
    write(&w, "..foo", "foo");
    write(&w, "..cache/file", "cached");
    write(&root, "x", "outside");
    for (f, n) in [("..foo", 3), ("..cache/file", 6)] {
        let src = resolve_inside(&w, f).unwrap();
        assert_eq!(copy_upload(&w, &src, &root, join2(&art, f)), Ok(n), "{f}");
        assert_eq!(std::fs::read(join2(&art, f)).unwrap().len() as u64, n, "{f}");
    }
    let err = copy_upload(&w, join2(&root, "x"), &root, join2(&art, "x")).unwrap_err();
    assert_eq!(err, format!("{root}/x is not under {w}"));
    assert!(copy_upload(&w, join2(&w, "..foo"), &root, join2(&root, "../out")).is_err(), "wrote out of the base");
    assert!(std::fs::metadata(join2(&art, "x")).is_err());
    // the whole upload, as the step makes it
    let (files, _) = upload_files(&w, &["..foo", "..cache/"], true);
    assert_eq!(files, os(&["..cache/file", "..foo"]));
}

/// With `--in-place` a step can write the run directory, so the directory of the artifacts, or one of an artifact,
/// may be a link out of it when the upload starts: the artifact is neither removed, made nor written through it.
#[cfg(unix)]
#[test]
fn upload_does_not_write_through_a_link_in_the_run_directory() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, private, run) = (join2(&root, "w"), join2(&root, "private"), join2(&root, "run"));
    write(&w, "data/f", "public");
    write(&private, "dist/keep", "precious");
    std::fs::create_dir_all(&run).unwrap();
    let src = resolve_inside(&w, "data/f").unwrap();
    let l = std::sync::Mutex::new(());
    let art = join2(&run, "artifacts");
    let dest = join2(&art, "dist");
    // the directory of the artifacts is a link to a private directory
    std::os::unix::fs::symlink(&private, &art).unwrap();
    let err = reserve_artifact(&l, &root, &dest, "dist", true).unwrap_err();
    assert!(err.contains("artifacts in its path is a symbolic link"), "{err}");
    assert_eq!(std::fs::read_to_string(join2(&private, "dist/keep")).unwrap(), "precious", "overwrite removed it");
    let err = copy_upload(&w, &src, &root, join2(&dest, "new")).unwrap_err();
    assert!(err.contains("artifacts in its path is a symbolic link"), "{err}");
    assert!(std::fs::metadata(join2(&private, "dist/new")).is_err(), "the upload wrote through the link");
    // an artifact, or a directory or file of one, that became a link after the directory was taken
    std::fs::remove_file(&art).unwrap();
    reserve_artifact(&l, &root, &dest, "dist", false).unwrap();
    std::fs::remove_dir(&dest).unwrap();
    std::os::unix::fs::symlink(join2(&private, "dist"), &dest).unwrap();
    assert!(copy_upload(&w, &src, &root, join2(&dest, "keep")).is_err());
    std::fs::remove_file(&dest).unwrap();
    std::fs::create_dir(&dest).unwrap();
    std::os::unix::fs::symlink(join2(&private, "dist"), join2(&dest, "sub")).unwrap();
    assert!(copy_upload(&w, &src, &root, join2(&dest, "sub/keep")).is_err());
    std::os::unix::fs::symlink(join2(&private, "dist/keep"), join2(&dest, "f")).unwrap();
    assert!(copy_upload(&w, &src, &root, join2(&dest, "f")).is_err());
    assert_eq!(std::fs::read_to_string(join2(&private, "dist/keep")).unwrap(), "precious", "an upload overwrote it");
    // overwrite removes the links of the artifact, not what they lead to
    reserve_artifact(&l, &root, &dest, "dist", true).unwrap();
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    std::fs::remove_dir(&dest).unwrap();
    std::os::unix::fs::symlink(join2(&private, "dist"), &dest).unwrap();
    reserve_artifact(&l, &root, &dest, "dist", true).unwrap();
    assert!(std::fs::symlink_metadata(&dest).unwrap().is_dir());
    assert_eq!(std::fs::read_to_string(join2(&private, "dist/keep")).unwrap(), "precious", "overwrite followed a link");
}

/// With `--in-place` a step can write the run directory, so the directory of the artifacts, or an artifact or a
/// directory in one, may be a link to a directory of this machine when a download starts: the download fails or
/// leaves the link out, and copies nothing of what the link leads to into the workspace.
#[cfg(unix)]
#[test]
fn download_does_not_read_through_a_link_in_the_run_directory() {
    let t = TempDir::new();
    let root = real(&t);
    let (w, home, run) = (join2(&root, "w"), join2(&root, "home"), join2(&root, "run"));
    write(&home, ".ssh/id_rsa", "s3cret");
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&run).unwrap();
    let art = join2(&run, "artifacts");
    let nothing_copied = || assert_eq!(std::fs::read_dir(&w).unwrap().count(), 0, "the download copied files");
    // the directory of the artifacts is a link to the home of this machine
    std::os::unix::fs::symlink(&home, &art).unwrap();
    let err = artifact_entries(&root, &art).unwrap_err();
    assert!(err.contains("artifacts in its path is a symbolic link"), "{err}");
    let err = copy_artifact(&root, &art, ".ssh", join2(&w, "dl"), &w).unwrap_err();
    assert!(err.contains("artifacts in its path is a symbolic link"), "{err}");
    nothing_copied();
    // so is the run directory above it
    std::fs::remove_file(&art).unwrap();
    std::fs::rename(&run, join2(&root, "run.old")).unwrap();
    std::os::unix::fs::symlink(&home, &run).unwrap();
    let err = artifact_entries(&root, &join2(&run, ".ssh")).unwrap_err();
    assert!(err.contains("run in its path is a symbolic link"), "{err}");
    assert!(copy_artifact(&root, &run, ".ssh", join2(&w, "dl"), &w).is_err());
    nothing_copied();
    std::fs::remove_file(&run).unwrap();
    std::fs::rename(join2(&root, "run.old"), &run).unwrap();
    // an artifact that is a link is not listed as one, and is not read when it is named
    write(&art, "a/f", "artifact");
    std::os::unix::fs::symlink(join2(&home, ".ssh"), join2(&art, "keys")).unwrap();
    assert_eq!(artifact_entries(&root, &art).unwrap(), vec![("a".into(), true), ("keys".into(), false)]);
    let err = copy_artifact(&root, &art, "keys", join2(&w, "dl"), &w).unwrap_err();
    assert!(err.contains("keys in its path is a symbolic link"), "{err}");
    nothing_copied();
    // a directory or file of an artifact that is a link is left out; the rest is copied
    std::os::unix::fs::symlink(join2(&home, ".ssh"), join2(&art, "a/ssh")).unwrap();
    std::os::unix::fs::symlink(join2(&home, ".ssh/id_rsa"), join2(&art, "a/id_rsa")).unwrap();
    copy_artifact(&root, &art, "a", join2(&w, "dl"), &w).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w, "dl/f")).unwrap(), "artifact");
    let mut got: Vec<String> =
        std::fs::read_dir(join2(&w, "dl")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    got.sort();
    assert_eq!(got, vec!["f"], "the download copied a link or what it leads to");
    // a missing directory of the artifacts holds no artifact
    std::fs::remove_dir_all(&art).unwrap();
    assert!(artifact_entries(&root, &art).unwrap().is_empty());
}

/// The same for a cache restore: the directory of an entry was checked, then became a link out of the workspace.
#[cfg(unix)]
#[test]
fn cache_restore_does_not_follow_a_link_planted_after_the_check() {
    use super::cache::restore_entry;
    use crate::archive::{TYPE_DIR, TYPE_SYMLINK};
    let t = TempDir::new();
    let root = real(&t);
    let (w, outside) = (join2(&root, "w"), join2(&root, "outside"));
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, join2(&w, "d")).unwrap();
    let (d, x) = (join2(&w, "d"), join2(&w, "d/x"));
    let reg = Header { typeflag: TYPE_REG, name: "w/d/x".into(), mode: 0o644, size: 4, ..Header::default() };
    assert!(restore_entry(&reg, &mut &b"data"[..], &w, &d, &x).is_err());
    let dir_h = Header { typeflag: TYPE_DIR, name: "w/d/x/".into(), mode: 0o755, ..Header::default() };
    assert!(restore_entry(&dir_h, &mut &b""[..], &w, &d, &x).is_err());
    let link = Header { typeflag: TYPE_SYMLINK, name: "w/d/x".into(), linkname: "y".into(), ..Header::default() };
    assert!(restore_entry(&link, &mut &b""[..], &w, &d, &x).is_err());
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "the restore wrote through the link");
    // in a real directory each kind is restored, over what was there
    let (sub, y) = (join2(&w, "sub"), join2(&w, "sub/y"));
    let reg = Header { name: "w/sub/y".into(), ..reg };
    restore_entry(&reg, &mut &b"data"[..], &w, &sub, &y).unwrap();
    assert_eq!(std::fs::read_to_string(&y).unwrap(), "data");
    let link = Header { name: "w/sub/y".into(), linkname: "z".into(), ..link };
    restore_entry(&link, &mut &b""[..], &w, &sub, &y).unwrap();
    assert_eq!(std::fs::read_link(&y).unwrap().to_string_lossy(), "z");
    let dir_h = Header { name: "w/sub/e/".into(), ..dir_h };
    restore_entry(&dir_h, &mut &b""[..], &w, &sub, join2(&sub, "e")).unwrap();
    assert!(std::fs::metadata(join2(&sub, "e")).unwrap().is_dir());
    // a directory whose name is a link to a directory of the workspace is that directory, as in v2
    std::os::unix::fs::symlink("e", join2(&sub, "l")).unwrap();
    let dir_l = Header { name: "w/sub/l/".into(), ..dir_h };
    restore_entry(&dir_l, &mut &b""[..], &w, &sub, join2(&sub, "l")).unwrap();
    assert!(std::fs::symlink_metadata(join2(&sub, "l")).unwrap().file_type().is_symlink());
}

/// A tree deeper than the stack, which a step can make by changing directories, is walked for an upload or a cache,
/// matched by `**` and copied by a download without aborting the runner. The walks by path stop where the path
/// becomes too long for the system (an error that the callers skip); the copy goes on, one name at a time.
#[cfg(unix)]
#[test]
fn walks_of_a_tree_deeper_than_the_stack() {
    use crate::util::{BeneathDir, DEEP, deep_tree, on_small_stack};
    let t = TempDir::new();
    let root = real(&t);
    let src = join2(&root, "src");
    std::fs::create_dir(&src).unwrap();
    deep_tree(std::path::Path::new(&src), DEEP);
    let (mut seen, mut errors) = (0, 0);
    on_small_stack(|| {
        walk_dir(&src, &mut |_, _, err| {
            if err.is_some() {
                errors += 1;
            } else {
                seen += 1;
            }
            Ok(())
        })
    })
    .unwrap();
    // the root and each directory as far as a path can reach (`/d` a level: about 2000 on Linux, 500 on macOS), and
    // the error past it
    let reach = (libc::PATH_MAX as usize - src.len()) / 2;
    assert!(seen >= reach, "{seen} paths walked, {reach} expected");
    assert_eq!(errors, 1);
    let found = on_small_stack(|| glob::glob(&src, "**")).unwrap();
    assert!(found.len() + 2 >= reach, "{} paths matched, {reach} expected", found.len());
    // The copy checks each directory from the root of the workspace, so it takes time in the square of the depth: a
    // shorter chain, still deeper than the stack would allow.
    let short = join2(&root, "short");
    std::fs::create_dir(&short).unwrap();
    deep_tree(std::path::Path::new(&short), 1000);
    let dst = OsString::from(join2(&root, "dst"));
    let d = BeneathDir::open(&short, "", false).unwrap();
    on_small_stack(|| copy_tree(d, OsStr::new(&short), &dst, &root, &root)).unwrap();
    let last = BeneathDir::open(&root, format!("dst{}", "/d".repeat(1000)), false).unwrap();
    assert!(last.is_file("f"));
}

/// A cache of a directory with names that are not UTF-8 (legal on Unix) round-trips through save and restore: two
/// names with the same text once made UTF-8 stay two files, a directory with such a name keeps its files, and a link
/// whose target is not UTF-8 keeps its bytes. v2 does the same, its strings being bytes.
// Linux only: APFS on macOS refuses a name that is not UTF-8 (EILSEQ).
#[cfg(target_os = "linux")]
#[test]
fn cache_of_names_that_are_not_utf8_round_trips() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    let path = |dir: &str, rel: &[u8]| std::path::Path::new(dir).join(OsStr::from_bytes(rel));
    let files: [(&[u8], &str); 4] =
        [(b"caf\xe9.txt", "one"), (b"caf\xe8.txt", "two"), (b"d\xff/caf\xe9.txt", "three"), (b"ok.txt", "ok")];
    std::fs::create_dir_all(path(&w, b"d\xff")).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    for (rel, body) in files {
        std::fs::write(path(&w, rel), body).unwrap();
    }
    std::os::unix::fs::symlink(OsStr::from_bytes(b"caf\xe9.txt"), path(&w, b"link\xfe")).unwrap();
    let arch = join2(&root, "a.tgz");
    // w, the four files, d\xff and the link
    assert_eq!(write_cache_archive(&arch, &s(&["."]), &w, &h).unwrap(), 7);
    let (w2, h2) = (join2(&root, "w2"), join2(&root, "h2"));
    extract_cache(&arch, &w2, &h2).unwrap();
    for (rel, body) in files {
        assert_eq!(std::fs::read_to_string(path(&w2, rel)).unwrap(), body, "{}", rel.escape_ascii());
    }
    let link = std::fs::read_link(path(&w2, b"link\xfe")).unwrap();
    assert_eq!(link.into_os_string().into_vec(), b"caf\xe9.txt");
    let mut names: Vec<Vec<u8>> = std::fs::read_dir(&w2).unwrap().map(|e| e.unwrap().file_name().into_vec()).collect();
    names.sort();
    assert_eq!(names, [&b"caf\xe8.txt"[..], b"caf\xe9.txt", b"d\xff", b"link\xfe", b"ok.txt"]);
}

/// The names of the entries of a cache archive, in order.
fn archive_names(arch: &str) -> Vec<String> {
    let f = std::fs::File::open(arch).unwrap();
    let gz = crate::archive::GzReader::new(std::io::BufReader::new(f)).unwrap();
    let mut tr = crate::archive::TarReader::new(gz);
    let mut v = Vec::new();
    while let Some(h) = tr.next().unwrap() {
        v.push(h.name);
    }
    v
}

/// The name of an entry is cleaned as a `/` path; on Windows a `\` separates too, as v2 makes it a separator, so a
/// name that leaves the workspace through `\..\` is seen to leave it before anything is written.
#[test]
fn cache_entry_names_with_backslashes() {
    let n = |raw: &[u8], win| String::from_utf8(entry_name(raw, win)).unwrap();
    assert_eq!(n(br"w/a\..\..\x", true), "x");
    assert_eq!(n(br"w/a\..\..\x", false), r"w/a\..\..\x");
    assert_eq!(n(br"w\sub\f.txt", true), "w/sub/f.txt");
    assert_eq!(n(br"w\sub\", true), "w/sub");
    assert_eq!(n(b"w/sub/", false), "w/sub");
    assert_eq!(n(b"w/./sub//f", false), "w/sub/f");
    // the restore refuses such an entry on Windows, and keeps it as one name in the workspace elsewhere
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    let hdr = Header { name: r"w/a\..\..\x".into(), typeflag: TYPE_REG, size: 1, mode: 0o644, ..Header::default() };
    let arch = join2(&root, "bs.tgz");
    std::fs::write(&arch, archive_of(&[hdr])).unwrap();
    let r = extract_cache(&arch, &w, &h);
    if cfg!(windows) {
        assert_eq!(
            r.unwrap_err(),
            r#"the archive has an entry "w/a\\..\\..\\x" outside the workspace and the home directory"#
        );
    } else {
        r.unwrap();
        assert!(std::fs::metadata(join2(&w, r"a\..\..\x")).unwrap().is_file());
    }
    assert!(std::fs::metadata(join2(&root, "x")).is_err());
}

/// On Windows the paths of a cache are native (`C:\...\w`, with `\`): `.`, `~` and patterns with `\` match, the
/// archive names have `/`, and the cache restores. Before, `\` was taken for an escape of the pattern and the names
/// were made with `/` only, so such a cache matched nothing. (Checked by reading only: no Windows target here.)
#[cfg(windows)]
#[test]
fn cache_of_native_windows_paths() {
    use arbitre_config::gopath;
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (gopath::join(&[&root, "w"]), gopath::join(&[&root, "h"]));
    for (d, rel, body) in [(&w, r"src\a.txt", "a"), (&w, r"src\skip.txt", "s"), (&h, r".cache\b.txt", "b")] {
        let p = gopath::join(&[d, rel]);
        std::fs::create_dir_all(gopath::dir(&p)).unwrap();
        std::fs::write(&p, body).unwrap();
    }
    let arch = gopath::join(&[&root, "a.tgz"]);
    assert_eq!(write_cache_archive(&arch, &s(&[".", "~", r"!src\skip.txt"]), &w, &h).unwrap(), 6);
    assert_eq!(archive_names(&arch), ["h/", "h/.cache/", "h/.cache/b.txt", "w/", "w/src/", "w/src/a.txt"]);
    let arch2 = gopath::join(&[&root, "b.tgz"]);
    assert_eq!(write_cache_archive(&arch2, &s(&[r"src\**"]), &w, &h).unwrap(), 3);
    assert_eq!(archive_names(&arch2), ["w/src/", "w/src/a.txt", "w/src/skip.txt"]);
    let (w2, h2) = (gopath::join(&[&root, "w2"]), gopath::join(&[&root, "h2"]));
    extract_cache(&arch, &w2, &h2).unwrap();
    assert_eq!(std::fs::read_to_string(gopath::join(&[&w2, r"src\a.txt"])).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(gopath::join(&[&h2, r".cache\b.txt"])).unwrap(), "b");
    assert!(std::fs::metadata(gopath::join(&[&w2, r"src\skip.txt"])).is_err());
}

/// An archive with a global PAX header (which `git archive` and `tar --format=pax` write, and Go's reader returns as
/// an entry named `pax_global_header`) restores: the entries that are not a directory, a file or a link are skipped
/// before their name is checked, as they write nothing.
#[test]
fn cache_restore_skips_global_headers_and_other_types() {
    use crate::archive::{TYPE_CHAR, TYPE_LINK, TYPE_X_GLOBAL_HEADER};
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    let records = b"17 comment=hello\n";
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let g = Header {
        typeflag: TYPE_X_GLOBAL_HEADER,
        name: "pax_global_header".into(),
        size: records.len() as i64,
        ..Header::default()
    };
    tw.write_header(&g).unwrap();
    tw.write_all(records).unwrap();
    let victim = join2(&root, "victim");
    for (typeflag, name) in [(TYPE_LINK, victim.as_str()), (TYPE_CHAR, "dev/null"), (TYPE_LINK, "w")] {
        let e = Header { typeflag, name: name.into(), linkname: "w/a.txt".into(), ..Header::default() };
        tw.write_header(&e).unwrap();
    }
    let a = Header { typeflag: TYPE_REG, name: "w/a.txt".into(), mode: 0o644, size: 2, ..Header::default() };
    tw.write_header(&a).unwrap();
    tw.write_all(b"hi").unwrap();
    let arch = join2(&root, "g.tgz");
    std::fs::write(&arch, tw.finish().unwrap().finish().unwrap()).unwrap();
    extract_cache(&arch, &w, &h).unwrap();
    assert_eq!(std::fs::read_to_string(join2(&w, "a.txt")).unwrap(), "hi");
    assert!(std::fs::metadata(&victim).is_err());
    assert!(std::fs::metadata(&w).unwrap().is_dir());
}

/// A sparse file restores whole, its holes as zeros, in every format of GNU tar: the old GNU `S` entry, which v2
/// skipped, and the PAX ones, whose stored data (and map) v2 would have written had its reader not expanded them.
#[test]
fn cache_restore_of_sparse_files() {
    use crate::archive::tests::{sparse_entries, sparse_file};
    let t = TempDir::new();
    let root = real(&t);
    let (w, h) = (join2(&root, "w"), join2(&root, "h"));
    std::fs::create_dir_all(&w).unwrap();
    std::fs::create_dir_all(&h).unwrap();
    let (size, datas) = (31_000, (0..30).map(|i| (i * 1000 + 7, 1 + i % 5)).collect::<Vec<_>>());
    let want = sparse_file(size, &datas).0;
    for (format, entry) in sparse_entries("w/sparse", size, &datas) {
        let _ = std::fs::remove_file(join2(&w, "sparse"));
        let mut gz = GzWriter::new(Vec::new());
        gz.write_all(&entry).unwrap();
        gz.write_all(&[0u8; 1024]).unwrap();
        let arch = join2(&root, "s.tgz");
        std::fs::write(&arch, gz.finish().unwrap()).unwrap();
        extract_cache(&arch, &w, &h).unwrap_or_else(|e| panic!("{format}: {e}"));
        assert!(std::fs::read(join2(&w, "sparse")).unwrap() == want, "{format}: wrong data");
        assert!(std::fs::metadata(join2(&w, "GNUSparseFile.0")).is_err(), "{format}");
    }
}
