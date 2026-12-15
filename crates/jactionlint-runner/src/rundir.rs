//! The scratch area of a run (rundir.go): the copy of the workspace the steps work in, the fake home, the temp
//! directories and the files the steps use to talk to the runner.

use std::collections::BTreeMap;
use std::io;

use sha2::{Digest, Sha256};

use crate::util::{base, dir, join, join2, mkdir_all, path_error};

/// `RunDir`: the scratch area of one run, under `<repo>/.jactionlint/run/<id>`, or of one job of it.
#[derive(Debug, Clone, Default)]
pub struct RunDir {
    /// `.jactionlint/run/<id>`.
    pub root: String,
    /// The copy of the repository (GITHUB_WORKSPACE).
    pub work: String,
    /// HOME of the steps.
    pub home: String,
    /// RUNNER_TEMP, also TMPDIR.
    pub temp: String,
    /// Holds GITHUB_ENV, GITHUB_PATH, GITHUB_OUTPUT, GITHUB_STATE and GITHUB_STEP_SUMMARY of each step.
    pub files: String,
    /// Persistent and shared between runs (RUNNER_TOOL_CACHE).
    pub tool_cache: String,
    /// The persistent place of the fake home of this repository. The home is emptied before each job, but its path
    /// stays the same from run to run, because the version of a cache entry is computed from the paths that it
    /// holds: a home somewhere new every time would never hit.
    pub home_base: String,
}

/// `StateDir`: the persistent directory of jactionlint (the cache service, the tool cache, action checkouts):
/// `$JACTIONLINT_CACHE_DIR`, or `os.UserCacheDir()/jactionlint`.
pub fn state_dir() -> Result<String, String> {
    if let Ok(d) = std::env::var("JACTIONLINT_CACHE_DIR")
        && !d.is_empty()
    {
        return Ok(d);
    }
    Ok(join2(&user_cache_dir()?, "jactionlint"))
}

/// `os.UserCacheDir`.
fn user_cache_dir() -> Result<String, String> {
    if cfg!(target_os = "macos") {
        let h = std::env::var("HOME").unwrap_or_default();
        if h.is_empty() {
            return Err("$HOME is not defined".to_string());
        }
        return Ok(format!("{h}/Library/Caches"));
    }
    if cfg!(windows) {
        let d = std::env::var("LocalAppData").unwrap_or_default();
        if d.is_empty() {
            return Err("%LocalAppData% is not defined".to_string());
        }
        return Ok(d);
    }
    if let Ok(d) = std::env::var("XDG_CACHE_HOME")
        && !d.is_empty()
    {
        if !crate::util::is_abs(&d) {
            return Err("path in $XDG_CACHE_HOME is relative".to_string());
        }
        return Ok(d);
    }
    let h = std::env::var("HOME").unwrap_or_default();
    if h.is_empty() {
        return Err("neither $XDG_CACHE_HOME nor $HOME are defined".to_string());
    }
    Ok(format!("{h}/.cache"))
}

/// The local time as `time.Now().Format("20060102-150405-")`.
fn timestamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    #[cfg(unix)]
    {
        let t: libc::time_t = secs as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: localtime_r writes into the tm that we own
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return format!(
                "{:04}{:02}{:02}-{:02}{:02}{:02}-",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec
            );
        }
    }
    // UTC from the days since the epoch
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}-", rem / 3600, rem / 60 % 60, rem % 60)
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `os.MkdirTemp(dir, prefix + "*")`.
fn mkdir_temp(d: &str, prefix: &str) -> Result<String, String> {
    crate::fetch::mkdir_temp(std::path::Path::new(d), prefix).map(|p| p.to_string_lossy().into_owned())
}

fn home_dirs(home: &str) -> [String; 4] {
    [join2(home, ".config"), join2(home, ".cache"), join(&[home, ".local", "share"]), join(&[home, ".local", "state"])]
}

impl RunDir {
    /// `NewRunDir`: creates the scratch area for a run of the repository at `repo_root`.
    pub fn new(repo_root: &str) -> Result<RunDir, String> {
        let state = state_dir()?;
        let b = join2(repo_root, ".jactionlint");
        mkdir_all(&join2(&b, "run"))?;
        // Keep the area out of git without touching the repository's own ignore files.
        crate::util::write_file(&join2(&b, ".gitignore"), b"*\n", 0o644)?;
        let root = mkdir_temp(&join2(&b, "run"), &timestamp())?;
        let p = crate::platform::host_platform();
        let rd = RunDir {
            home_base: join(&[
                &state,
                "home",
                &format!("{}-{}", crate::engine::sanitize_name(&base(repo_root)), short_hash(repo_root)),
            ]),
            work: join2(&root, "work"),
            home: join2(&root, "home"),
            temp: join2(&root, "temp"),
            files: join2(&root, "files"),
            tool_cache: join(&[&state, "toolcache", &format!("{}-{}", p.os, p.arch)]),
            root,
        };
        for d in [&rd.work, &rd.home, &rd.temp, &rd.files, &rd.tool_cache] {
            mkdir_all(d)?;
        }
        for d in home_dirs(&rd.home) {
            mkdir_all(&d)?;
        }
        Ok(rd)
    }

    /// `Remove`: deletes the scratch area (not the tool cache).
    pub fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// `BaseEnv`: the environment every step starts from, before the GITHUB_* variables and the step's own env.
    pub fn base_env(&self) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        let [config, cache, data, state] = home_dirs(&self.home);
        for (k, v) in [
            ("HOME", self.home.clone()),
            ("XDG_CONFIG_HOME", config),
            ("XDG_CACHE_HOME", cache),
            ("XDG_DATA_HOME", data),
            ("XDG_STATE_HOME", state),
            ("TMPDIR", self.temp.clone()),
            ("RUNNER_TEMP", self.temp.clone()),
            ("RUNNER_TOOL_CACHE", self.tool_cache.clone()),
            ("AGENT_TOOLSDIRECTORY", self.tool_cache.clone()),
            ("CI", "true".to_string()),
            ("GITHUB_ACTIONS", "true".to_string()),
        ] {
            env.insert(k.to_string(), v);
        }
        // The workspace copy lies inside the checkout it was copied from (.jactionlint/run/<id>), and mise reads the
        // config files of every parent directory. On GitHub the parents of the workspace hold no such files, so mise
        // stops at the directory above the copy here. mise splits the variable at the path list separator and has no
        // way to quote one, so a checkout whose path contains it gets no ceiling rather than one that names other
        // directories. A step that sets MISE_CEILING_PATHS itself overrides this.
        let ceiling = dir(&self.work);
        let sep = if cfg!(windows) { ';' } else { ':' };
        if !ceiling.contains(sep) {
            env.insert("MISE_CEILING_PATHS".to_string(), ceiling);
        }
        env
    }

    /// `Job`: the scratch area of one job: its own workspace and temp directories and an empty home, like a fresh
    /// machine. The home is shared with the other jobs of this repository, one at a time: the lock gives it back
    /// when it is dropped.
    pub fn job(&self, n: usize, slot: usize) -> Result<(RunDir, crate::cache::DirLock), String> {
        let root = join(&[&self.root, "jobs", &n.to_string()]);
        // Cells that run at once each have a home of their own; the first slot keeps the path that caches were saved
        // with.
        let hb = if slot > 0 { format!("{}-{slot}", self.home_base) } else { self.home_base.clone() };
        let lock = match crate::cache::lock_dir(std::path::Path::new(&hb)) {
            Ok(l) => l,
            Err(_) => {
                mkdir_all(&hb)?;
                crate::cache::lock_dir(std::path::Path::new(&hb))
                    .map_err(|e| path_error("open", &join2(&hb, ".lock"), &e))?
            }
        };
        let home = join2(&hb, "home");
        if let Err(e) = std::fs::remove_dir_all(&home)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("cannot empty {home}: {}", path_error("unlinkat", &home, &e)));
        }
        let j = RunDir {
            work: join2(&root, "work"),
            home,
            temp: join2(&root, "temp"),
            files: join2(&root, "files"),
            tool_cache: self.tool_cache.clone(),
            home_base: self.home_base.clone(),
            root,
        };
        for d in [&j.work, &j.home, &j.temp, &j.files] {
            mkdir_all(d)?;
        }
        for d in home_dirs(&j.home) {
            mkdir_all(&d)?;
        }
        Ok((j, lock))
    }
}

/// `CopyWorkspace`: fills dst with what a fresh checkout of the repository at src plus its working changes would hold:
/// the tracked files and the untracked files that git does not ignore, and the .git directory. Without git it copies
/// everything. The .jactionlint directory is never copied. Files are cloned where the file system can (btrfs, xfs,
/// APFS) and copied otherwise; they are never hard-linked, because a step that writes to a link would change the
/// original.
pub fn copy_workspace(src: &str, dst: &str) -> Result<(), String> {
    for rel in list_workspace_files(src)? {
        if let Err(e) = copy_entry(&join2(src, &rel), &join2(dst, &rel))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.to_string());
        }
    }
    let git = join2(src, ".git");
    if let Ok(st) = std::fs::metadata(&git)
        && st.is_dir()
    {
        return copy_tree(&git, &join2(dst, ".git")).map_err(|e| e.to_string());
    }
    // A .git file (a linked work tree or a submodule) points outside the repository; the copy is a plain directory.
    Ok(())
}

fn list_workspace_files(src: &str) -> Result<Vec<String>, String> {
    if std::fs::symlink_metadata(join2(src, ".git")).is_ok() {
        let out = std::process::Command::new("git")
            .args(["-C", src, "ls-files", "-z", "--cached", "--others", "--exclude-standard"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(out) = out
            && out.status.success()
        {
            let mut seen = std::collections::HashSet::new();
            let mut files = Vec::new();
            for f in String::from_utf8_lossy(&out.stdout).split('\0') {
                if f.is_empty() || f == ".jactionlint" || f.starts_with(".jactionlint/") || !seen.insert(f.to_string())
                {
                    continue;
                }
                files.push(f.to_string());
            }
            return Ok(files);
        }
    }
    let mut files = Vec::new();
    walk_files(src, "", &mut files).map_err(|e| e.to_string())?;
    Ok(files)
}

/// The files under the directory in lexical order, without .jactionlint and .git (`filepath.WalkDir`).
fn walk_files(root: &str, rel: &str, out: &mut Vec<String>) -> Result<(), WalkError> {
    let d = if rel.is_empty() { root.to_string() } else { join2(root, rel) };
    let rd = std::fs::read_dir(&d).map_err(|e| WalkError(path_error("open", &d, &e)))?;
    let mut ents: Vec<(String, std::fs::FileType)> = Vec::new();
    for e in rd {
        let e = e.map_err(|e| WalkError(path_error("readdirent", &d, &e)))?;
        let ft = e.file_type().map_err(|e| WalkError(path_error("lstat", &d, &e)))?;
        ents.push((e.file_name().to_string_lossy().into_owned(), ft));
    }
    ents.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, ft) in ents {
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if r == ".jactionlint" || r == ".git" {
            continue;
        }
        if ft.is_dir() {
            walk_files(root, &r, out)?;
        } else {
            out.push(r);
        }
    }
    Ok(())
}

#[derive(Debug)]
struct WalkError(String);

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `copyTree`.
fn copy_tree(src: &str, dst: &str) -> io::Result<()> {
    let st = std::fs::symlink_metadata(src)?;
    if st.is_dir() {
        crate::util::create_dir_all(dst)?;
        let mut names: Vec<String> = std::fs::read_dir(src)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            copy_tree(&join2(src, &n), &join2(dst, &n))?;
        }
        return Ok(());
    }
    copy_entry(src, dst)
}

/// `copyEntry`: copies a file, a symlink (as a link) or skips anything else (sockets, devices).
pub(crate) fn copy_entry(src: &str, dst: &str) -> io::Result<()> {
    let st = std::fs::symlink_metadata(src)?;
    crate::util::create_dir_all(dir(dst))?;
    let ft = st.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(src)?;
        let _ = std::fs::remove_file(dst);
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, dst);
        #[cfg(not(unix))]
        {
            let _ = target;
            return Ok(());
        }
    }
    if ft.is_file() {
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            st.permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let mode = 0o644;
        if clone_file(src, dst).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode))?;
            }
            return Ok(());
        }
        let mut input = std::fs::File::open(src)?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(mode);
        }
        let mut out = o.open(dst)?;
        std::io::copy(&mut input, &mut out).map_err(|e| io::Error::new(e.kind(), format!("copy {src}: {e}")))?;
    }
    Ok(())
}

/// `cloneFile`: makes dst a copy-on-write clone of src (FICLONE), which btrfs, xfs and others support.
#[cfg(target_os = "linux")]
fn clone_file(src: &str, dst: &str) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    // _IOW(0x94, 9, int)
    #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64", target_arch = "mips", target_arch = "mips64"))]
    const FICLONE: libc::c_ulong = 0x8004_9409;
    #[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64", target_arch = "mips", target_arch = "mips64")))]
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let input = std::fs::File::open(src)?;
    let out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(dst)?;
    // SAFETY: both descriptors are open files that we own
    if unsafe { libc::ioctl(out.as_raw_fd(), FICLONE as _, input.as_raw_fd()) } != 0 {
        let e = io::Error::last_os_error();
        drop(out);
        let _ = std::fs::remove_file(dst);
        return Err(e);
    }
    Ok(())
}

/// `cloneFile`: makes dst a copy-on-write clone of src (clonefile on APFS).
#[cfg(target_os = "macos")]
fn clone_file(src: &str, dst: &str) -> io::Result<()> {
    let s = std::ffi::CString::new(src).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let d = std::ffi::CString::new(dst).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: two NUL-terminated paths
    if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `cloneFile`: this OS has no clones.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn clone_file(_src: &str, _dst: &str) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// `shortHash`.
fn short_hash(s: &str) -> String {
    crate::hashfiles::hex(&Sha256::digest(s.as_bytes())[..4])
}
