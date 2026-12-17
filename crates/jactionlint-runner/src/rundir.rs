//! The scratch area of a run (rundir.go): the copy of the workspace the steps work in, the fake home, the temp
//! directories and the files the steps use to talk to the runner.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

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
    /// `<root>/client`, with the mode 0o700: the env files that the engine's client (docker or podman on this
    /// machine) is given for a container. No container mounts it and no step can write it, so a step that runs
    /// meanwhile (`background: true`) cannot change such a file before the client has read it: a bare `NAME` line
    /// would have the client copy that variable from its own environment, the one of this machine. Empty in the area
    /// of a run.
    pub client: String,
    /// Persistent and shared between runs (RUNNER_TOOL_CACHE).
    pub tool_cache: String,
    /// The persistent place of the fake home of this repository. The home is emptied before each job, but its path
    /// stays the same from run to run, because the version of a cache entry is computed from the paths that it
    /// holds: a home somewhere new every time would never hit.
    pub home_base: String,
    /// Where the scratch areas of the jobs are made: `<root>/jobs`, or with `--in-place` a new directory under the
    /// state directory. A step of an in-place run can write the checkout, and with it `.jactionlint/run`, so it could
    /// put a link in the place of `RUNNER_TEMP` or of the directory of the step files, and the runner would then write
    /// the scripts, mount the directories and grant the sandbox of the next step whatever the link leads to, such as
    /// the user's home. Empty in the area of a job.
    pub jobs: String,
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
#[cfg(not(unix))]
fn mkdir_temp(d: &str, prefix: &str) -> Result<String, String> {
    crate::fetch::mkdir_temp(std::path::Path::new(d), prefix).map(|p| p.to_string_lossy().into_owned())
}

/// Makes `.jactionlint/run` in the checkout, keeps `.jactionlint` out of git (its own `.gitignore`, so the
/// repository's ignore files are not touched), and makes the directory of this run in it; its path. The checkout can
/// hold links there, from the repository or from a step of an earlier run with `--in-place`, and nothing has run in
/// the sandbox yet: a `.jactionlint` or `run` that is a link or not a directory is refused, and the ignore file is
/// replaced, not written through a link, so a link cannot make the setup write a file of this machine. On Unix the
/// names are opened one at a time from the checkout without following a link. v2 follows them, so a checkout whose
/// `.jactionlint/.gitignore` was a link had the file it led to overwritten with `*`.
#[cfg(unix)]
fn make_run_area(repo_root: &str) -> Result<String, String> {
    let b = join2(repo_root, ".jactionlint");
    let run = join2(&b, "run");
    let jd = crate::util::BeneathDir::open(repo_root, ".jactionlint", true).map_err(|e| path_error("mkdir", &b, &e))?;
    let rd = jd.open_beneath("run", true).map_err(|e| path_error("mkdir", &run, &e))?;
    let gi = join2(&b, ".gitignore");
    jd.replace_file(".gitignore", b"*\n", 0o644).map_err(|e| path_error("open", &gi, &e))?;
    let prefix = timestamp();
    let name = rd.make_temp_dir(&prefix).map_err(|e| path_error("mkdir", &join2(&run, &format!("{prefix}*")), &e))?;
    Ok(join2(&run, &name))
}

/// [`make_run_area`] where there are no directory handles: each directory is checked once made, and the ignore file
/// is made anew after whatever was at its name is removed ([`crate::util::write_new_file`]).
#[cfg(not(unix))]
fn make_run_area(repo_root: &str) -> Result<String, String> {
    let b = join2(repo_root, ".jactionlint");
    let run = join2(&b, "run");
    for d in [&b, &run] {
        if let Err(e) = std::fs::create_dir(d)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(path_error("mkdir", d, &e));
        }
        match std::fs::symlink_metadata(d) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            Ok(_) => return Err(format!("mkdir {d}: it is a symbolic link or not a directory")),
            Err(e) => return Err(path_error("lstat", d, &e)),
        }
    }
    crate::util::write_new_file(&join2(&b, ".gitignore"), b"*\n", 0o644)?;
    mkdir_temp(&run, &timestamp())
}

/// Makes the directory `p` with the mode 0o700 (less the umask). One that is there already is kept only when it is a
/// directory and not a link.
fn make_private_dir(p: &str) -> Result<(), String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    match b.create(p) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => Ok(()),
            Ok(_) => Err(format!("mkdir {p}: it is a symbolic link or not a directory")),
            Err(e) => Err(path_error("lstat", p, &e)),
        },
        r => r.map_err(|e| path_error("mkdir", p, &e)),
    }
}

fn home_dirs(home: &str) -> [String; 4] {
    [join2(home, ".config"), join2(home, ".cache"), join(&[home, ".local", "share"]), join(&[home, ".local", "state"])]
}

impl RunDir {
    /// `NewRunDir`: creates the scratch area for a run of the repository at `repo_root`. With `in_place` the steps
    /// work in the checkout, and the areas of the jobs are made outside it, where the steps cannot write.
    pub fn new(repo_root: &str, in_place: bool) -> Result<RunDir, String> {
        RunDir::new_in(repo_root, &state_dir()?, in_place)
    }

    /// [`RunDir::new`] with the state directory given.
    fn new_in(repo_root: &str, state: &str, in_place: bool) -> Result<RunDir, String> {
        let state = state.to_string();
        let root = make_run_area(repo_root)?;
        let jobs = if in_place {
            let runs = join2(&state, "run");
            mkdir_all(&runs)?;
            match crate::fetch::mkdir_temp(Path::new(&runs), &timestamp()) {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(e) => {
                    let _ = crate::util::remove_tree(&root);
                    return Err(e);
                }
            }
        } else {
            join2(&root, "jobs")
        };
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
            client: String::new(),
            tool_cache: join(&[&state, "toolcache", &format!("{}-{}", p.os, p.arch)]),
            root,
            jobs,
        };
        for d in [&rd.work, &rd.home, &rd.temp, &rd.files, &rd.tool_cache] {
            mkdir_all(d)?;
        }
        for d in home_dirs(&rd.home) {
            mkdir_all(&d)?;
        }
        Ok(rd)
    }

    /// `Remove`: deletes the scratch area (not the tool cache), with the areas of the jobs.
    pub fn remove(&self) {
        let _ = crate::util::remove_tree(&self.root);
        if let Some(d) = self.jobs_outside() {
            let _ = crate::util::remove_tree(d);
        }
    }

    /// The directory of the areas of the jobs when it is not in the run directory (`--in-place`).
    pub fn jobs_outside(&self) -> Option<&str> {
        Some(self.jobs.as_str()).filter(|j| !j.is_empty() && *j != join2(&self.root, "jobs"))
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
        let root = join2(&self.jobs, &n.to_string());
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
        if let Err(e) = crate::util::remove_tree(&home)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("cannot empty {home}: {}", path_error("unlinkat", &home, &e)));
        }
        let j = RunDir {
            work: join2(&root, "work"),
            home,
            temp: join2(&root, "temp"),
            files: join2(&root, "files"),
            client: join2(&root, "client"),
            tool_cache: self.tool_cache.clone(),
            home_base: self.home_base.clone(),
            root,
            jobs: String::new(),
        };
        for d in [&j.work, &j.home, &j.temp, &j.files] {
            mkdir_all(d)?;
        }
        make_private_dir(&j.client)?;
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
    let (src, dst) = (Path::new(src), Path::new(dst));
    for rel in list_workspace_files(src)? {
        if let Err(e) = copy_entry(&src.join(&rel), &dst.join(&rel))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.to_string());
        }
    }
    let git = src.join(".git");
    if let Ok(st) = std::fs::metadata(&git)
        && st.is_dir()
    {
        return copy_tree(&git, &dst.join(".git")).map_err(|e| e.to_string());
    }
    // A .git file (a linked work tree or a submodule) points outside the repository; the copy is a plain directory.
    Ok(())
}

/// The files to copy, relative to src. They are names of the file system, which on Unix need not be UTF-8, so they
/// are kept as bytes, from `git ls-files -z` and from the walk alike, as v2 keeps them: a name made text would no
/// longer name the file, which would then be missing from the copy.
fn list_workspace_files(src: &Path) -> Result<Vec<OsString>, String> {
    if std::fs::symlink_metadata(src.join(".git")).is_ok() {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(src)
            .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(out) = out
            && out.status.success()
        {
            let mut seen = std::collections::HashSet::new();
            let mut files = Vec::new();
            for f in out.stdout.split(|b| *b == 0) {
                if f.is_empty() || f == b".jactionlint" || f.starts_with(b".jactionlint/") || !seen.insert(f) {
                    continue;
                }
                files.push(os_from_bytes(f));
            }
            return Ok(files);
        }
    }
    let mut files = Vec::new();
    walk_files(src, &mut files).map_err(|e| e.to_string())?;
    Ok(files)
}

/// A path that git printed: its bytes on Unix; git for Windows prints UTF-8.
fn os_from_bytes(b: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b).to_owned()
    }
    #[cfg(not(unix))]
    {
        OsString::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// The files under the directory in lexical order, without .jactionlint and .git (`filepath.WalkDir`). The
/// directories still to read are a work list and not calls, so a tree deeper than the stack does not abort the runner.
fn walk_files(root: &Path, out: &mut Vec<OsString>) -> Result<(), WalkError> {
    // a directory to read (true) or a file to list, the next one last
    let mut todo: Vec<(PathBuf, bool)> = vec![(PathBuf::new(), true)];
    while let Some((rel, is_dir)) = todo.pop() {
        if !is_dir {
            out.push(rel.into_os_string());
            continue;
        }
        let d = if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(&rel) };
        let shown = d.to_string_lossy();
        let rd = std::fs::read_dir(&d).map_err(|e| WalkError(path_error("open", &shown, &e)))?;
        let mut ents: Vec<(OsString, std::fs::FileType)> = Vec::new();
        for e in rd {
            let e = e.map_err(|e| WalkError(path_error("readdirent", &shown, &e)))?;
            let ft = e.file_type().map_err(|e| WalkError(path_error("lstat", &shown, &e)))?;
            ents.push((e.file_name(), ft));
        }
        ents.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ft) in ents.into_iter().rev() {
            if rel.as_os_str().is_empty() && (name == ".jactionlint" || name == ".git") {
                continue;
            }
            todo.push((rel.join(name), ft.is_dir()));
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

/// `copyTree`. The paths still to copy are a work list and not calls, so a tree deeper than the stack does not abort
/// the runner. The names are those of the file system, not made text, and a directory that cannot be read to its end
/// stops the copy, as in v2, instead of leaving a part of the tree out.
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    // the next pair to copy is the last
    let mut todo = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((src, dst)) = todo.pop() {
        let st = std::fs::symlink_metadata(&src)?;
        if !st.is_dir() {
            copy_entry(&src, &dst)?;
            continue;
        }
        crate::util::create_dir_all(&dst)?;
        let mut names = dir_names(std::fs::read_dir(&src)?)?;
        names.sort();
        todo.extend(names.iter().rev().map(|n| (src.join(n), dst.join(n))));
    }
    Ok(())
}

/// The names of a directory that `read_dir` opened. An entry that cannot be read is an error, not the end of the
/// listing.
fn dir_names(rd: std::fs::ReadDir) -> io::Result<Vec<OsString>> {
    rd.map(|e| e.map(|e| e.file_name())).collect()
}

/// `copyEntry`: copies a file, a symlink (as a link) or skips anything else (sockets, devices).
pub(crate) fn copy_entry(src: &Path, dst: &Path) -> io::Result<()> {
    let st = std::fs::symlink_metadata(src)?;
    if let Some(parent) = dst.parent() {
        crate::util::create_dir_all(parent)?;
    }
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
        std::io::copy(&mut input, &mut out)
            .map_err(|e| io::Error::new(e.kind(), format!("copy {}: {e}", src.to_string_lossy())))?;
    }
    Ok(())
}

/// `cloneFile`: makes dst a copy-on-write clone of src (FICLONE), which btrfs, xfs and others support.
#[cfg(target_os = "linux")]
fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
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
fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let s = c(src).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let d = c(dst).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: two NUL-terminated paths
    if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `cloneFile`: this OS has no clones.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn clone_file(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// `shortHash`.
fn short_hash(s: &str) -> String {
    crate::hashfiles::hex(&Sha256::digest(s.as_bytes())[..4])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::process::Command;

    fn temp_dir(tag: &str) -> String {
        let d = std::env::temp_dir().join(format!("jal-rundir-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.to_string_lossy().into_owned()
    }

    fn write(root: &str, rel: &str, body: &str, mode: u32) {
        let p = join2(root, rel);
        std::fs::create_dir_all(dir(&p)).unwrap();
        crate::util::write_file(&p, body.as_bytes(), mode).unwrap();
    }

    /// `TestCopyWorkspaceGit`.
    #[cfg(unix)]
    #[test]
    fn copy_workspace_git() {
        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("skipped: git is needed");
            return;
        }
        let src = temp_dir("git-src");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-C", &src, "-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        write(&src, "tracked.txt", "tracked", 0o644);
        write(&src, "bin/run.sh", "#!/bin/sh\n", 0o755);
        write(&src, ".gitignore", "target/\n*.log\n", 0o644);
        write(&src, "gone.txt", "will be deleted", 0o644);
        std::os::unix::fs::symlink("tracked.txt", join2(&src, "link")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::remove_file(join2(&src, "gone.txt")).unwrap();
        write(&src, "untracked.txt", "new", 0o644);
        write(&src, "target/big.bin", "ignored", 0o644);
        write(&src, "debug.log", "ignored", 0o644);
        write(&src, ".jactionlint/run/old/work/x", "never copied", 0o644);

        let dst = join2(&temp_dir("git-dst"), "work");
        copy_workspace(&src, &dst).unwrap();
        for (rel, want) in [
            ("tracked.txt", true),
            ("untracked.txt", true),
            ("bin/run.sh", true),
            (".gitignore", true),
            ("link", true),
            ("gone.txt", false),
            ("target/big.bin", false),
            ("debug.log", false),
            (".jactionlint/run/old/work/x", false),
            (".git/HEAD", true),
        ] {
            let exists = std::fs::symlink_metadata(join2(&dst, rel)).is_ok();
            assert_eq!(exists, want, "{rel}: exists = {exists}, want {want}");
        }
        use std::os::unix::fs::PermissionsExt;
        let st = std::fs::metadata(join2(&dst, "bin/run.sh")).unwrap();
        assert!(st.permissions().mode() & 0o100 != 0, "the executable bit was lost");
        assert_eq!(std::fs::read_link(join2(&dst, "link")).unwrap().to_string_lossy(), "tracked.txt");
        // a write in the copy must not reach the original
        std::fs::write(join2(&dst, "tracked.txt"), "changed").unwrap();
        assert_eq!(std::fs::read_to_string(join2(&src, "tracked.txt")).unwrap(), "tracked", "the original changed");
        // and the copy is a working repository
        let out = Command::new("git").args(["-C", &dst, "status", "--porcelain"]).output().unwrap();
        assert!(out.status.success(), "git status in the copy");
        assert!(!out.stdout.is_empty(), "expected the changes to show in the copy");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(dir(&dst));
    }

    /// A name that is not UTF-8 is legal on Linux: a tracked file, an untracked one and an entry of .git with such a
    /// name are copied under the same bytes, as v2 copies them, and so are the files of a directory without git. Two
    /// names with the same text once made UTF-8 stay two files.
    // Linux only: APFS on macOS refuses a name that is not UTF-8 (EILSEQ).
    #[cfg(target_os = "linux")]
    #[test]
    fn copy_workspace_keeps_names_that_are_not_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("skipped: git is needed");
            return;
        }
        let t = crate::fetch::tests::TempDir::new();
        let (src, dst) = (t.0.join("src"), t.0.join("dst"));
        let path = |d: &Path, rel: &[u8]| d.join(OsStr::from_bytes(rel));
        std::fs::create_dir_all(path(&src, b"d\xff")).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&src)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        let tracked: [(&[u8], &str); 3] =
            [(b"caf\xe9.txt", "one"), (b"caf\xe8.txt", "two"), (b"d\xff/caf\xe9.txt", "three")];
        for (f, body) in tracked {
            std::fs::write(path(&src, f), body).unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(path(&src, b"new\xfe.txt"), "untracked").unwrap();
        std::fs::write(path(&src, b".git/extra\xfd"), "in .git").unwrap();
        let s = |p: &Path| p.to_str().unwrap().to_string();
        copy_workspace(&s(&src), &s(&dst)).unwrap();
        for (f, body) in tracked.into_iter().chain([(&b"new\xfe.txt"[..], "untracked"), (b".git/extra\xfd", "in .git")])
        {
            let got = std::fs::read_to_string(path(&dst, f));
            assert_eq!(got.ok().as_deref(), Some(body), "{}", f.escape_ascii());
        }

        // without git: the walk of the directory
        std::fs::remove_dir_all(src.join(".git")).unwrap();
        let plain = t.0.join("plain");
        copy_workspace(&s(&src), &s(&plain)).unwrap();
        for (f, body) in tracked.into_iter().chain([(&b"new\xfe.txt"[..], "untracked")]) {
            let got = std::fs::read_to_string(path(&plain, f));
            assert_eq!(got.ok().as_deref(), Some(body), "{}", f.escape_ascii());
        }
    }

    /// A directory of .git that cannot be read to its end fails the copy, as in v2, instead of a copy that lacks the
    /// rest of it. Here the descriptor of the stream that `read_dir` opened is made a regular file before the first
    /// read, so `readdir` fails (ENOTDIR).
    // Linux only: /proc/self/fd finds the descriptor, and on macOS the stream keeps reading after the dup2.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_directory_that_cannot_be_read_fails_the_copy() {
        use std::os::fd::AsRawFd;
        let t = crate::fetch::tests::TempDir::new();
        let d = t.0.join("objects");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("a"), "a").unwrap();
        assert_eq!(dir_names(std::fs::read_dir(&d).unwrap()).unwrap(), vec![OsString::from("a")]);
        let real = std::fs::canonicalize(&d).unwrap();
        let rd = std::fs::read_dir(&d).unwrap();
        // the descriptor of the stream: the only one open on this directory, which no other test opens
        let fds: Vec<i32> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|e| {
                let e = e.ok()?;
                (std::fs::read_link(e.path()).ok()? == real).then(|| e.file_name().to_str()?.parse().ok())?
            })
            .collect();
        assert_eq!(fds.len(), 1, "{fds:?}");
        let file = std::fs::File::open(d.join("a")).unwrap();
        // SAFETY: dup2 replaces the descriptor of the stream with a copy of the file's; no other descriptor is closed
        // or reused, and the stream closes it when it is dropped
        assert!(unsafe { libc::dup2(file.as_raw_fd(), fds[0]) } >= 0);
        let r = dir_names(rd);
        assert!(r.is_err(), "a failed read of the directory listed {r:?}");
    }

    /// `TestCopyWorkspacePlain`.
    #[test]
    fn copy_workspace_plain() {
        let src = temp_dir("plain-src");
        write(&src, "a/b.txt", "b", 0o644);
        write(&src, ".jactionlint/run/x", "skip", 0o644);
        let dst = join2(&temp_dir("plain-dst"), "w");
        copy_workspace(&src, &dst).unwrap();
        assert!(std::fs::metadata(join2(&dst, "a/b.txt")).is_ok());
        assert!(std::fs::metadata(join2(&dst, ".jactionlint")).is_err(), ".jactionlint was copied");
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(dir(&dst));
    }

    /// `TestNewRunDir`.
    #[test]
    fn new_run_dir() {
        let state = temp_dir("state");
        let repo = temp_dir("repo");
        let rd = RunDir::new_in(&repo, &state, false).unwrap();
        for d in [&rd.work, &rd.home, &rd.temp, &rd.files, &rd.tool_cache, &join2(&rd.home, ".config")] {
            assert!(std::fs::metadata(d).is_ok_and(|m| m.is_dir()), "{d}");
        }
        assert_eq!(std::fs::read_to_string(join(&[&repo, ".jactionlint", ".gitignore"])).unwrap(), "*\n");
        let env = rd.base_env();
        assert_eq!(env["HOME"], rd.home);
        assert_eq!(env["RUNNER_TEMP"], rd.temp);
        assert_eq!(env["CI"], "true");
        let ceiling = dir(&rd.work);
        if !ceiling.contains(':') {
            assert_eq!(env.get("MISE_CEILING_PATHS"), Some(&ceiling));
        }
        rd.remove();
        assert!(std::fs::metadata(&rd.root).is_err(), "run dir not removed");
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// With `--in-place` the steps write the checkout, so the areas of the jobs (RUNNER_TEMP, the step files) are made
    /// in the state directory, and removed with the run.
    #[test]
    fn in_place_jobs_are_outside_the_checkout() {
        let state = temp_dir("inplace-state");
        let repo = temp_dir("inplace-repo");
        let rd = RunDir::new_in(&repo, &state, true).unwrap();
        let (j, lock) = rd.job(1, 0).unwrap();
        for d in [&j.root, &j.temp, &j.files, &j.home] {
            assert!(!Path::new(d).starts_with(&repo), "{d} is in the checkout");
            assert!(Path::new(d).starts_with(&state), "{d}");
        }
        assert!(std::fs::metadata(&j.temp).is_ok_and(|m| m.is_dir()));
        let jobs = rd.jobs_outside().unwrap().to_string();
        drop(lock);
        rd.remove();
        assert!(std::fs::metadata(&rd.root).is_err() && std::fs::metadata(&jobs).is_err(), "not removed");
        // Without it they stay in the run directory
        let rd = RunDir::new_in(&repo, &state, false).unwrap();
        let (j, _lock) = rd.job(1, 0).unwrap();
        assert!(j.temp.starts_with(&rd.root) && rd.jobs_outside().is_none(), "{}", j.temp);
        rd.remove();
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// The env files of the engine's client go in a directory of the job's own, with the mode 0o700, outside every
    /// directory that a container mounts (the workspace, the home, the temp directory, the step files, the tool
    /// cache): a step running meanwhile cannot add a bare `NAME` line that the client would fill in from the
    /// environment of this machine.
    #[test]
    fn client_env_files_are_outside_the_mounts() {
        let state = temp_dir("client-state");
        let repo = temp_dir("client-repo");
        for in_place in [false, true] {
            let rd = RunDir::new_in(&repo, &state, in_place).unwrap();
            let (j, _lock) = rd.job(1, 0).unwrap();
            let (args, _) = crate::containers::env_args(&j.client, "exec-1.env", &["A=1".to_string()]).unwrap();
            assert_eq!(args[0], "--env-file");
            let f = Path::new(&args[1]);
            assert_eq!(std::fs::read_to_string(f).unwrap(), "A=1\n");
            let mut mounted = vec![&j.home, &j.temp, &j.files, &j.tool_cache, &j.work];
            if in_place {
                mounted.push(&repo);
            }
            for m in mounted {
                assert!(!f.starts_with(m), "{} is under {m}", f.display());
            }
            assert!(f.starts_with(&j.root), "{}", f.display());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let m = std::fs::symlink_metadata(&j.client).unwrap();
                assert!(m.is_dir() && m.permissions().mode() & 0o077 == 0, "{:o}", m.permissions().mode());
            }
            rd.remove();
        }
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Links that a checkout holds in its `.jactionlint` do not make the setup of a run write outside the checkout:
    /// a `.jactionlint` or `.jactionlint/run` that is a link to a directory outside is refused, and a
    /// `.jactionlint/.gitignore` that is a link to a file outside is replaced, not written through. v2 follows them.
    #[cfg(unix)]
    #[test]
    fn new_run_dir_does_not_follow_links() {
        use std::os::unix::fs::symlink;
        let state = temp_dir("links-state");
        let base = temp_dir("links");
        let (repo, outside) = (join2(&base, "repo"), join2(&base, "outside"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let b = join2(&repo, ".jactionlint");
        let listing = || {
            let mut v: Vec<_> = std::fs::read_dir(&outside).unwrap().map(|e| e.unwrap().file_name()).collect();
            v.sort();
            v
        };

        symlink(&outside, &b).unwrap();
        let err = RunDir::new_in(&repo, &state, false).unwrap_err();
        assert!(err.contains("symbolic link or not a directory"), "{err}");
        assert!(listing().is_empty(), "the setup wrote through .jactionlint: {:?}", listing());
        std::fs::remove_file(&b).unwrap();

        std::fs::create_dir(&b).unwrap();
        symlink(&outside, join2(&b, "run")).unwrap();
        let err = RunDir::new_in(&repo, &state, false).unwrap_err();
        assert!(err.contains("symbolic link or not a directory"), "{err}");
        assert!(listing().is_empty(), "the setup wrote through .jactionlint/run: {:?}", listing());
        std::fs::remove_file(join2(&b, "run")).unwrap();

        let target = join2(&outside, "keep");
        std::fs::write(&target, "the user's file\n").unwrap();
        symlink(&target, join2(&b, ".gitignore")).unwrap();
        let rd = RunDir::new_in(&repo, &state, false).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "the user's file\n", "written through the link");
        let gi = join2(&b, ".gitignore");
        assert!(std::fs::symlink_metadata(&gi).unwrap().file_type().is_file());
        assert_eq!(std::fs::read_to_string(&gi).unwrap(), "*\n");
        assert!(rd.root.starts_with(&join2(&b, "run/")), "{}", rd.root);
        assert_eq!(listing().len(), 1, "{:?}", listing());
        // a second run replaces the file again, and leaves no temporary file behind
        let rd2 = RunDir::new_in(&repo, &state, false).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(&b).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, [".gitignore", "run"]);
        rd.remove();
        rd2.remove();
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `TestBaseEnvMiseCeilingPathsSkipsListSeparator`.
    #[test]
    fn base_env_mise_ceiling_paths_skips_list_separator() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let work = join(&["/tmp", &format!("a{sep}b"), ".jactionlint", "run", "x", "work"]);
        let rd = RunDir { work, ..Default::default() };
        assert_eq!(rd.base_env().get("MISE_CEILING_PATHS"), None);
    }

    /// A tree deeper than the stack in the checkout is listed and copied as far as a path can reach, without
    /// aborting the runner.
    #[cfg(unix)]
    #[test]
    fn walks_of_a_tree_deeper_than_the_stack() {
        use crate::util::{DEEP, deep_tree, on_small_stack};
        let t = crate::fetch::tests::TempDir::new();
        let root = t.0.to_string_lossy().into_owned();
        std::fs::create_dir(t.0.join("src")).unwrap();
        deep_tree(&t.0.join("src"), DEEP);
        let src = join2(&root, "src");
        let mut files = Vec::new();
        let r = on_small_stack(|| walk_files(Path::new(&src), &mut files));
        assert!(r.is_err_and(|e| e.0.contains("too long")), "the walk past the longest path");
        let r = on_small_stack(|| copy_tree(Path::new(&src), Path::new(&join2(&root, "dst"))));
        assert!(r.is_err(), "the copy past the longest path");
        assert!(std::fs::metadata(join2(&root, "dst/d/d/d/d")).unwrap().is_dir());
    }
}
