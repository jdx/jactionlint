//! `TestNodeInstallChecksum` of actions_test.go, and the pure functions of node.go.

use std::io::Write;
#[cfg(unix)]
use std::sync::{Mutex, MutexGuard};

use super::*;
use crate::archive::{GzWriter, Header, TarWriter};
use crate::fetch::tests::TempDir;
#[cfg(unix)]
use crate::fetch::tests::TestServer;
#[cfg(unix)]
use crate::platform::host_platform;

/// `node_version_of`, tried again while Linux refuses to run the script a test has just written ("text file busy"):
/// another test thread that forks in between holds the written file open until its child execs.
#[cfg(unix)]
fn node_version_of(bin: &Path) -> Result<String, String> {
    for _ in 0..100 {
        match super::node_version_of(bin) {
            Err(e) if e.to_lowercase().contains("text file busy") => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            r => return r,
        }
    }
    super::node_version_of(bin)
}

#[cfg(unix)]
struct Dist(#[allow(dead_code)] MutexGuard<'static, ()>);

#[cfg(unix)]
impl Dist {
    fn set(url: &str) -> Dist {
        static L: Mutex<()> = Mutex::new(());
        let g = L.lock().unwrap_or_else(|e| e.into_inner());
        set_node_dist(Some(url.to_string()));
        Dist(g)
    }
}

#[cfg(unix)]
impl Drop for Dist {
    fn drop(&mut self) {
        set_node_dist(None);
    }
}

#[test]
fn majors() {
    assert_eq!(major_of("node20"), Some(20));
    assert_eq!(major_of(" Node24 "), Some(24));
    assert_eq!(major_of("node"), None);
    assert_eq!(major_of("node0"), None);
    assert_eq!(major_of("composite"), None);
    assert_eq!(major_of("node20x"), None);
}

#[cfg(unix)]
fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `TestNodeInstallChecksum`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn node_install_checksum() {
    let ver = "20.99.0";
    let host = host_platform();
    let file = format!("node-v{ver}-{}-{}.tar.gz", host.node_os(), host.node_arch());
    let top = file.trim_end_matches(".tar.gz").to_string();
    let script = format!("#!/bin/sh\necho v{ver}\n");
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let reg = |name: String, size: usize, mode| Header {
        typeflag: archive::TYPE_REG,
        name,
        size: size as i64,
        mode,
        ..Header::default()
    };
    tw.write_header(&reg(format!("{top}/bin/node"), script.len(), 0o755)).unwrap();
    tw.write_all(script.as_bytes()).unwrap();
    tw.write_header(&reg(format!("{top}/lib/node_modules/npm/bin/npm-cli.js"), 2, 0o644)).unwrap();
    tw.write_all(b"//").unwrap();
    tw.write_header(&Header {
        typeflag: archive::TYPE_SYMLINK,
        name: format!("{top}/bin/npm"),
        linkname: "../lib/node_modules/npm/bin/npm-cli.js".into(),
        ..Header::default()
    })
    .unwrap();
    tw.write_header(&Header {
        typeflag: archive::TYPE_SYMLINK,
        name: format!("{top}/bin/out"),
        linkname: "../../../etc/passwd".into(),
        ..Header::default()
    })
    .unwrap();
    let tarball = tw.finish().unwrap().finish().unwrap();
    let good: String = Sha256::digest(&tarball).iter().map(|b| format!("{b:02x}")).collect();

    let serve = |listed: String| {
        let (file, tarball) = (file.clone(), tarball.clone());
        TestServer::new(move |r| {
            let p = r.path.as_str();
            if p == "/index.json" {
                let idx = format!(
                    r#"[{{"version":"v21.0.0"}},{{"version":"v{ver}","lts":false}},{{"version":"v20.1.0"}},{{"version":"v18.0.0"}}]"#
                );
                (200, vec![], idx.into_bytes())
            } else if p == format!("/v{ver}/SHASUMS256.txt") {
                (200, vec![], format!("{listed}  {file}\n{}  other.tar.gz\n", "0".repeat(64)).into_bytes())
            } else if p == format!("/v{ver}/{file}") {
                (200, vec![], tarball.clone())
            } else {
                (404, vec![], vec![])
            }
        })
    };
    let ctx = Context::background();
    let tools = TempDir::new();
    let target = |tools: &Path| NodeTarget { tools: tools.to_path_buf(), plat: host.clone(), host: true };
    let no_path: [&Path; 0] = [];
    let bin = {
        let srv = serve(good.clone());
        let _d = Dist::set(&srv.url);
        let mut said = Vec::new();
        let bin = NodeProvider::new()
            .ensure(&ctx, &target(&tools.0), 20, &no_path, &mut node_version_of, &mut |s: &str| {
                said.push(s.to_string())
            })
            .unwrap();
        assert!(said.first().is_some_and(|s| s.contains("downloading")), "no note about the download: {said:?}");
        assert_eq!(latest_node(&ctx, 20).unwrap(), ver);
        assert_eq!(latest_node(&ctx, 19).unwrap_err(), "no Node.js release with the major version 19");
        // a release that is installed already (by another job or run) is kept: a job may be running it
        let dest = bin.parent().unwrap().parent().unwrap();
        fs::write(dest.join("in-use"), "").unwrap();
        assert_eq!(install_node(&ctx, &tools.0, ver, &host.node_os(), &host.node_arch()).unwrap(), bin);
        assert!(dest.join("in-use").exists(), "the second download replaced the installed release");
        let left: Vec<_> = fs::read_dir(dest.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.iter().all(|n| n == ".lock" || n == host.node_arch().as_str()), "left behind: {left:?}");
        bin
    };
    assert_eq!(bin, tools.0.join("node").join(ver).join(host.node_arch()).join("bin/node"));
    assert_eq!(node_version_of(&bin).unwrap(), format!("v{ver}"));
    let dest = bin.parent().unwrap().parent().unwrap();
    assert!(fs::symlink_metadata(dest.join("bin/npm")).is_ok(), "the link inside was dropped");
    assert!(fs::symlink_metadata(dest.join("bin/out")).is_err(), "the link outside was kept");
    // only the installed release is left in node/
    assert_eq!(fs::read_dir(tools.0.join("node")).unwrap().count(), 1);

    // the second time, from the tool cache, without a server
    let bin2 = NodeProvider::new()
        .ensure(&ctx, &target(&tools.0), 20, &no_path, &mut node_version_of, &mut |_: &str| {})
        .unwrap();
    assert_eq!(bin2, bin);

    // a wrong checksum is refused and nothing is installed
    let srv = serve("f".repeat(64));
    let d = Dist::set(&srv.url);
    let tools2 = TempDir::new();
    let err = NodeProvider::new()
        .ensure(&ctx, &target(&tools2.0), 20, &no_path, &mut node_version_of, &mut |_: &str| {})
        .unwrap_err();
    assert!(err.contains("checksum"), "want a checksum error, got {err}");
    assert!(!tools2.0.join("node").join(ver).join(host.node_arch()).exists());
    assert_eq!(fs::read_dir(tools2.0.join("node").join(ver)).unwrap().count(), 0, "temporary files are left");
    let err = install_node(&ctx, &tools2.0, ver, "plan9", "mips").unwrap_err();
    assert_eq!(err, format!("node.js {ver} has no build node-v{ver}-plan9-mips.tar.gz"));
    let err = install_node(&ctx, &tools2.0, "1.2.3", "linux", "x64").unwrap_err();
    assert_eq!(err, "cannot read the checksums of Node.js 1.2.3: 404 Not Found");
    drop(d);

    // PATH wins when its node has the right major version
    let dir = TempDir::new();
    write_script(&dir.0.join("node"), "#!/bin/sh\necho v22.1.0\n");
    let got = NodeProvider::new()
        .ensure(&ctx, &target(&TempDir::new().0), 22, &[dir.0.as_path()], &mut node_version_of, &mut |_: &str| {})
        .unwrap();
    assert_eq!(got, dir.0.join("node"));
}

/// A node that one job's PATH found, such as one a step installed under its workspace, is not handed to a later job
/// whose PATH has another: each call looks at its own PATH.
#[cfg(unix)]
#[test]
fn path_node_is_not_shared_between_jobs() {
    let ctx = Context::background();
    let tools = TempDir::new();
    let target = NodeTarget { tools: tools.0.clone(), plat: host_platform(), host: true };
    let (a, b) = (TempDir::new(), TempDir::new());
    write_script(&a.0.join("node"), "#!/bin/sh\necho v22.1.0\n");
    write_script(&b.0.join("node"), "#!/bin/sh\necho v22.2.0\n");
    let p = NodeProvider::new();
    let ensure = |dir: &Path| p.ensure(&ctx, &target, 22, &[dir], &mut node_version_of, &mut |_: &str| {});
    assert_eq!(ensure(&a.0).unwrap(), a.0.join("node"));
    assert_eq!(ensure(&b.0).unwrap(), b.0.join("node"), "job B got the node of job A");
}

/// `unpackNode` refuses entries that leave the directory.
#[test]
fn unpack_node_refuses_escapes() {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    tw.write_header(&Header { typeflag: archive::TYPE_REG, name: "../evil".into(), size: 1, ..Header::default() })
        .unwrap();
    tw.write_all(b"x").unwrap();
    let z = tw.finish().unwrap().finish().unwrap();
    let dst = TempDir::new();
    assert_eq!(unpack_node(&z[..], &dst.0).unwrap_err(), r#"unsafe path "../evil" in the Node.js archive"#);
}

/// Steps can write the tool cache, so a link that one put in the place of `node`, `node/<ver>` or `node/<ver>/<arch>`
/// must not make an installation write into, or remove, a directory of this machine: a link above `<arch>` makes it
/// fail, and a link at `<arch>` is replaced, not followed.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn node_install_does_not_follow_links_in_the_tool_cache() {
    let ver = "20.98.0";
    let host = host_platform();
    let arch = host.node_arch();
    let file = format!("node-v{ver}-{}-{arch}.tar.gz", host.node_os());
    let top = file.trim_end_matches(".tar.gz").to_string();
    let script = format!("#!/bin/sh\necho v{ver}\n");
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let h = Header {
        typeflag: archive::TYPE_REG,
        name: format!("{top}/bin/node"),
        size: script.len() as i64,
        mode: 0o755,
        ..Header::default()
    };
    tw.write_header(&h).unwrap();
    tw.write_all(script.as_bytes()).unwrap();
    let tarball = tw.finish().unwrap().finish().unwrap();
    let sum: String = Sha256::digest(&tarball).iter().map(|b| format!("{b:02x}")).collect();
    let srv = {
        let file = file.clone();
        TestServer::new(move |r| {
            let p = r.path.as_str();
            if p == format!("/v{ver}/SHASUMS256.txt") {
                (200, vec![], format!("{sum}  {file}\n").into_bytes())
            } else if p == format!("/v{ver}/{file}") {
                (200, vec![], tarball.clone())
            } else {
                (404, vec![], vec![])
            }
        })
    };
    let _d = Dist::set(&srv.url);
    let ctx = Context::background();
    // a directory of this machine, with a directory of the name of the architecture and no marker in it
    let host_dir = TempDir::new();
    fs::create_dir_all(host_dir.0.join(&arch)).unwrap();
    fs::write(host_dir.0.join(&arch).join("precious"), "keep").unwrap();
    let untouched = || {
        assert_eq!(fs::read_to_string(host_dir.0.join(&arch).join("precious")).unwrap(), "keep");
        let names: Vec<_> = fs::read_dir(&host_dir.0).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from(&arch)], "the installation wrote into the directory");
    };
    let install = |tools: &Path| install_node(&ctx, tools, ver, &host.node_os(), &arch);

    // node/<ver> is a link
    let tools = TempDir::new();
    fs::create_dir_all(tools.0.join("node")).unwrap();
    std::os::unix::fs::symlink(&host_dir.0, tools.0.join("node").join(ver)).unwrap();
    let err = install(&tools.0).unwrap_err();
    assert!(err.contains("is a symbolic link"), "{err}");
    untouched();

    // node is a link
    let tools = TempDir::new();
    fs::create_dir_all(host_dir.0.join(&arch).join(ver)).unwrap();
    std::os::unix::fs::symlink(host_dir.0.join(&arch), tools.0.join("node")).unwrap();
    let err = install(&tools.0).unwrap_err();
    assert!(err.contains("is a symbolic link"), "{err}");
    fs::remove_dir(host_dir.0.join(&arch).join(ver)).unwrap();
    untouched();

    // node/<ver>/<arch> is a link: the link is replaced by the installation
    let tools = TempDir::new();
    fs::create_dir_all(tools.0.join("node").join(ver)).unwrap();
    let dest = tools.0.join("node").join(ver).join(&arch);
    std::os::unix::fs::symlink(host_dir.0.join(&arch), &dest).unwrap();
    let bin = install(&tools.0).unwrap();
    untouched();
    assert!(fs::symlink_metadata(&dest).unwrap().is_dir(), "the link was not replaced");
    assert_eq!(node_version_of(&bin).unwrap(), format!("v{ver}"));
}

/// A directory being unpacked that a step replaced by a link is not written through.
#[cfg(unix)]
#[test]
fn unpack_node_does_not_write_through_a_link() {
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let h = Header { typeflag: archive::TYPE_REG, name: "top/bin/node".into(), size: 1, ..Header::default() };
    tw.write_header(&h).unwrap();
    tw.write_all(b"x").unwrap();
    let z = tw.finish().unwrap().finish().unwrap();
    let (dst, outside) = (TempDir::new(), TempDir::new());
    std::os::unix::fs::symlink(&outside.0, dst.0.join("bin")).unwrap();
    let err = unpack_node(&z[..], &dst.0).unwrap_err();
    assert!(err.contains("bin in its path is a symbolic link"), "{err}");
    assert_eq!(fs::read_dir(&outside.0).unwrap().count(), 0, "the unpacking wrote through the link");
}
