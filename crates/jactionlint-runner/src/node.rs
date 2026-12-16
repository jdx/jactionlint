//! The Node.js that JavaScript actions run on (`internal/runner/node.go`): the one on PATH when its major version
//! matches, otherwise a release of nodejs.org, checked against its SHA256SUMS and unpacked into the tool cache.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, RwLock};

use jactionlint_core::gofmt::{go_atoi, go_quote, go_to_lower};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::archive::{self, GzReader, TarReader};
use crate::ctx::Context;
use crate::fetch::{
    CtxReader, RemoveOnDrop, absolute, clean_path, copy_to_file, create_file, get, http_client, in_dir, is_abs_link,
    link_inside, make_parent, mkdir_temp, os_text, path_error, random_suffix, status_text, symlink,
};
use crate::platform::Platform;

/// `nodeDist`: where Node.js is downloaded from.
pub const DEFAULT_NODE_DIST: &str = "https://nodejs.org/dist";

static NODE_DIST: RwLock<Option<String>> = RwLock::new(None);

/// Points the downloads of Node.js at another server, as the Go tests do with `nodeDist`; `None` goes back to
/// nodejs.org.
pub fn set_node_dist(url: Option<String>) {
    *NODE_DIST.write().unwrap_or_else(|e| e.into_inner()) = url;
}

/// `nodeDist`.
pub fn node_dist() -> String {
    NODE_DIST.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| DEFAULT_NODE_DIST.to_string())
}

/// `nodeKey` tells apart the binaries of one major version: each tool cache holds the builds of one platform, and a
/// binary found on the PATH of this machine is only good for jobs on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct NodeKey {
    tools: PathBuf,
    major: i64,
    host: bool,
}

/// `nodeTarget` is where the binary has to run: the tool cache of the job and the platform of its programs, and
/// whether that is this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeTarget {
    pub tools: PathBuf,
    pub plat: Platform,
    pub host: bool,
}

/// `nodeProvider` finds or installs the Node.js that a JavaScript action needs.
#[derive(Debug, Default)]
pub struct NodeProvider {
    found: Mutex<HashMap<NodeKey, PathBuf>>,
}

/// `majorOf` maps `runs.using` to a Node.js major version: node20 is 20.
pub fn major_of(using: &str) -> Option<i64> {
    let u = go_to_lower(using.trim());
    let n = go_atoi(u.strip_prefix("node")?).ok()?;
    (n > 0).then_some(n)
}

/// `nodeVersionOf`: what `node --version` prints.
pub fn node_version_of(bin: &Path) -> Result<String, String> {
    let out = Command::new(bin)
        .arg("--version")
        .output()
        .map_err(|e| format!("fork/exec {}: {}", bin.display(), os_text(&e)))?;
    if !out.status.success() {
        return Err(match out.status.code() {
            Some(c) => format!("exit status {c}"),
            None => "signal: killed".to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl NodeProvider {
    pub fn new() -> NodeProvider {
        NodeProvider::default()
    }

    /// `ensure` returns the path of a node binary of the major version for the target: the one on PATH when it
    /// matches, otherwise one downloaded into the target's tool cache (and checked against the SHASUMS256.txt of that
    /// release). `version` runs a node on PATH for its version (`nodeVersionOf`); the runner runs it as the step
    /// would, since a step may have put it there.
    ///
    /// Only the binaries of the tool cache are remembered between calls. The PATH is that of the step, and a step
    /// may have put a node there (GITHUB_PATH) under its workspace or home, which other jobs cannot run and the next
    /// job on the same run directory empties, so it is looked at again on every call. v2 remembers that binary for
    /// every later job.
    pub fn ensure<P: AsRef<Path>>(
        &self,
        ctx: &Context,
        t: &NodeTarget,
        major: i64,
        path_dirs: &[P],
        version: &mut dyn FnMut(&Path) -> Result<String, String>,
        say: &mut dyn FnMut(&str),
    ) -> Result<PathBuf, String> {
        for d in path_dirs {
            let bin = d.as_ref().join("node");
            if fs::metadata(&bin).map_or(true, |m| m.is_dir()) {
                continue;
            }
            if let Ok(v) = version(&bin)
                && v.starts_with(&format!("v{major}."))
            {
                return Ok(bin);
            }
            break; // the first node on PATH is the one that a step would find
        }
        let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        let key = NodeKey { tools: t.tools.clone(), major, host: t.host };
        if let Some(p) = found.get(&key) {
            return Ok(p.clone());
        }
        // the tool cache layout of setup-node: node/<version>/<arch>
        let arch = t.plat.node_arch();
        if let Some(bin) = cached_node(&t.tools, major, &arch)
            && bin.parent().and_then(Path::parent).is_some_and(|d| d.join(".jactionlint-complete").exists())
        {
            found.insert(key, bin.clone());
            return Ok(bin);
        }
        say(&format!("no Node.js {major} on PATH, downloading it into the tool cache"));
        let ver = latest_node(ctx, major)?;
        let bin = install_node(ctx, &t.tools, &ver, &t.plat.node_os(), &arch)?;
        found.insert(key, bin.clone());
        Ok(bin)
    }
}

/// `filepath.Glob(<tools>/node/<major>.*/<arch>/bin/node)`, the last match in Go's (lexical) order.
fn cached_node(tools: &Path, major: i64, arch: &str) -> Option<PathBuf> {
    let prefix = format!("{major}.");
    let mut matches: Vec<PathBuf> = fs::read_dir(tools.join("node"))
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path().join(arch).join("bin").join("node"))
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .collect();
    matches.sort();
    matches.pop()
}

#[derive(Deserialize)]
struct Release {
    #[serde(default)]
    version: String,
}

/// `latestNode` returns the newest release (such as "20.18.1") of the major version.
pub fn latest_node(ctx: &Context, major: i64) -> Result<String, String> {
    let resp = get(ctx, http_client()?, &format!("{}/index.json", node_dist()), &[])
        .map_err(|e| format!("cannot list Node.js releases: {e}"))?;
    if resp.status() != 200 {
        return Err(format!("cannot list Node.js releases: {}", status_text(resp.status())));
    }
    let mut body = Vec::new();
    CtxReader { ctx, r: resp.take(16 << 20) }
        .read_to_end(&mut body)
        .map_err(|e| format!("cannot read the Node.js release list: {e}"))?;
    // json.Decoder reads the first value and leaves what follows
    let rel: Vec<Release> = serde_json::Deserializer::from_slice(&body)
        .into_iter::<Vec<Release>>()
        .next()
        .unwrap_or_else(|| Err(serde::de::Error::custom("EOF")))
        .map_err(|e| format!("cannot read the Node.js release list: {e}"))?;
    let prefix = format!("v{major}.");
    for r in rel {
        // newest first
        if r.version.starts_with(&prefix) {
            return Ok(r.version[1..].to_string());
        }
    }
    Err(format!("no Node.js release with the major version {major}"))
}

/// `installNode` downloads node-v<ver>-<os>-<arch>.tar.gz, verifies its SHA-256 against SHASUMS256.txt of the
/// release, and unpacks it to <tools>/node/<ver>/<arch>.
pub fn install_node(ctx: &Context, tools: &Path, ver: &str, goos: &str, arch: &str) -> Result<PathBuf, String> {
    let file = format!("node-v{ver}-{goos}-{arch}.tar.gz");
    let dist = node_dist();
    let sums = http_get(ctx, &format!("{dist}/v{ver}/SHASUMS256.txt"), 1 << 20)
        .map_err(|e| format!("cannot read the checksums of Node.js {ver}: {e}"))?;
    let mut want = String::new();
    for line in String::from_utf8_lossy(&sums).split('\n') {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() == 2 && f[1] == file {
            want = f[0].to_string();
        }
    }
    if want.is_empty() {
        return Err(format!("node.js {ver} has no build {file}"));
    }
    let dest = clean_path(&tools.join("node").join(ver).join(arch));
    let parent = dest.parent().unwrap_or(Path::new(".")).to_path_buf();
    crate::util::create_dir_all(&parent).map_err(|e| path_error("mkdir", &parent, &e))?;
    let (tmp_path, mut tmp) = loop {
        let p = parent.join(format!(".download-{}", random_suffix()));
        match fs::OpenOptions::new().read(true).write(true).create_new(true).open(&p) {
            Ok(f) => break (p, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(path_error("open", &p, &e)),
        }
    };
    let _remove_tmp = RemoveFileOnDrop(tmp_path.clone());
    let resp = get(ctx, http_client()?, &format!("{dist}/v{ver}/{file}"), &[])
        .map_err(|e| format!("cannot download {file}: {e}"))?;
    if resp.status() != 200 {
        return Err(format!("cannot download {file}: {}", status_text(resp.status())));
    }
    let mut h = Sha256::new();
    let mut body = CtxReader { ctx, r: resp.take(512 << 20) };
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("cannot download {file}: {e}")),
        };
        h.update(&buf[..n]);
        tmp.write_all(&buf[..n])
            .map_err(|e| format!("cannot download {file}: {}", path_error("write", &tmp_path, &e)))?;
    }
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!(
            "the checksum of {file} is {got}, not the {want} that nodejs.org lists: refusing to run it"
        ));
    }
    tmp.seek(std::io::SeekFrom::Start(0)).map_err(|e| path_error("seek", &tmp_path, &e))?;
    let stage = RemoveOnDrop(mkdir_temp(&parent, ".unpack-")?);
    unpack_node(&mut tmp, &stage.0)?;
    if fs::metadata(stage.0.join("bin").join("node")).is_err() {
        return Err("the Node.js archive has no bin/node".to_string());
    }
    let marker = stage.0.join(".jactionlint-complete");
    fs::write(&marker, b"").map_err(|e| path_error("open", &marker, &e))?;
    // The tool cache is shared between jobs and runs: a release that another one installed meanwhile is kept, since
    // a job may be running it, and this download is dropped.
    crate::fetch::publish(&stage.0, &dest, &parent)?;
    Ok(dest.join("bin").join("node"))
}

struct RemoveFileOnDrop(PathBuf);

impl Drop for RemoveFileOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// `httpGet`: the body of a URL, up to `limit` bytes. A status other than 200 is the error, as `404 Not Found`.
pub fn http_get(ctx: &Context, url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let resp = get(ctx, http_client()?, url, &[])?;
    if resp.status() != 200 {
        return Err(status_text(resp.status()));
    }
    let mut body = Vec::new();
    CtxReader { ctx, r: resp.take(limit) }.read_to_end(&mut body).map_err(|e| e.to_string())?;
    Ok(body)
}

/// `unpackNode` extracts the release tarball without its top-level directory. Symlinks (npm, npx, corepack) stay
/// inside.
pub fn unpack_node(r: impl Read, dst: &Path) -> Result<(), String> {
    let gz = GzReader::new(r).map_err(|e| e.to_string())?;
    let mut tr = TarReader::new(gz);
    let root = absolute(dst);
    while let Some(h) = tr.next().map_err(|e| e.to_string())? {
        let unsafe_path = || format!("unsafe path {} in the Node.js archive", go_quote(&h.name));
        let name = crate::sandbox::go_clean(&h.name);
        if Path::new(&name).is_absolute() || name.starts_with('/') || name == ".." || name.starts_with("../") {
            return Err(unsafe_path());
        }
        let Some(i) = name.find('/') else {
            continue;
        };
        let name = &name[i + 1..];
        let target = clean_path(&root.join(name));
        if !in_dir(&root, &target) {
            return Err(unsafe_path());
        }
        match h.typeflag {
            archive::TYPE_DIR => crate::util::create_dir_all(&target).map_err(|e| path_error("mkdir", &target, &e))?,
            archive::TYPE_REG => {
                make_parent(&target)?;
                let mode = if h.mode & 0o111 != 0 { 0o755 } else { 0o644 };
                let mut f = create_file(&target, mode)?;
                copy_to_file(&mut tr, &mut f, &target)?;
            }
            archive::TYPE_SYMLINK => {
                if is_abs_link(&h.linkname) || !link_inside(&root, &target, &h.linkname) {
                    continue;
                }
                make_parent(&target)?;
                let _ = fs::remove_file(&target);
                symlink(&h.linkname, &target)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
