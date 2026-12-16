//! `exec.LookPath` of Go on Windows (`lookPath` and `lookPathExts` of os/exec), shared by the lookups of the external
//! tools and of `gh`. What it reads of the system is given in a [`WindowsLookEnv`], so that the tests run it on any
//! host.
//!
//! The current directory is looked at before `PATH` unless `NoDefaultCurrentDirectoryInExePath` is set, and a name
//! found relative to the current directory (there, or through a relative directory of `PATH`) is
//! [`LookPathError::Dot`] (Go's `exec.ErrDot`) unless `PATH` has the same file at an absolute path.

use jactionlint_core::gofmt::go_quote;

use crate::gopath;

/// `ErrNotFound` of os/exec on Windows.
pub const NOT_FOUND_WINDOWS: &str = "executable file not found in %PATH%";

/// The error of a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookPathError {
    /// `exec.ErrDot`: the name resolves to this path, which is relative to the current directory.
    Dot(String),
    /// Any other `*exec.Error`, with its text (`exec: "name": why`).
    Other(String),
}

impl LookPathError {
    /// The text of the `*exec.Error`: `ErrDot` is `exec: "name": cannot run executable found relative to current
    /// directory`.
    pub fn exec_text(&self, file: &str) -> String {
        match self {
            LookPathError::Dot(_) => {
                format!("exec: {}: cannot run executable found relative to current directory", go_quote(file))
            }
            LookPathError::Other(e) => e.clone(),
        }
    }

    /// The text of the error of `execabs.LookPath`, which turns `ErrDot` into its own error (`relError`).
    pub fn execabs_text(&self, file: &str) -> String {
        match self {
            LookPathError::Dot(p) => rel_error(file, p),
            LookPathError::Other(e) => e.clone(),
        }
    }
}

/// `relError` of execabs: the name resolves to a file relative to the current directory.
pub fn rel_error(file: &str, path: &str) -> String {
    format!("{file} resolves to executable in current directory (.{}{path})", gopath::SEPARATOR)
}

/// What the lookup of Windows reads of the system.
pub struct WindowsLookEnv<'a> {
    /// The extensions of `PATHEXT`, lower-cased with a leading dot ([`path_ext`]).
    pub exts: Vec<String>,
    /// `%PATH%`.
    pub path: String,
    /// The current directory is looked at first: `NoDefaultCurrentDirectoryInExePath` is not set.
    pub dot: bool,
    /// `os.Stat`: whether the file is a directory, or the text of the error.
    pub stat: &'a dyn Fn(&str) -> Result<bool, String>,
    /// `os.SameFile` of the two paths.
    pub same_file: &'a dyn Fn(&str, &str) -> bool,
}

impl WindowsLookEnv<'static> {
    /// The environment of this process and its file system. `os.SameFile` is approximated by comparing the canonical
    /// paths of the files.
    pub fn of_process() -> WindowsLookEnv<'static> {
        WindowsLookEnv {
            exts: path_ext(std::env::var("PATHEXT").ok().as_deref()),
            path: std::env::var("PATH").unwrap_or_default(),
            dot: std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_none(),
            stat: &|p| std::fs::metadata(p).map(|m| m.is_dir()).map_err(|e| gopath::errno_text(&e)),
            same_file: &|a, b| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            },
        }
    }
}

/// `pathExt` of os/exec on Windows, for the value of `PATHEXT`.
pub fn path_ext(v: Option<&str>) -> Vec<String> {
    match v {
        Some(x) if !x.is_empty() => x
            .to_lowercase()
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| if e.starts_with('.') { e.to_string() } else { format!(".{e}") })
            .collect(),
        _ => [".com", ".exe", ".bat", ".cmd"].map(String::from).to_vec(),
    }
}

/// `filepath.SplitList` of Windows: `;` separates, except inside double quotes, which are removed.
pub fn split_list_windows(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut list = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (i, c) in path.bytes().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                list.push(&path[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    list.push(&path[start..]);
    list.into_iter().map(|s| s.replace('"', "")).collect()
}

/// `exec.LookPath` of Windows. Paths are joined with [`gopath::join`], so the tests on another host use its
/// separator.
pub fn look_path_windows(file: &str, env: &WindowsLookEnv) -> Result<String, LookPathError> {
    let err = |why: &str| LookPathError::Other(format!("exec: {}: {why}", go_quote(file)));
    // validateLookPath
    if matches!(file, "" | "." | "..") {
        return Err(err(NOT_FOUND_WINDOWS));
    }
    // hasExt: the name has an extension, any one
    let has_ext = |f: &str| f.rfind('.').is_some_and(|i| f.rfind([':', '\\', '/']).is_none_or(|j| j < i));
    let chk_stat = |f: &str| -> Result<(), String> {
        match (env.stat)(f)? {
            true => Err("permission denied".to_string()),
            false => Ok(()),
        }
    };
    // findExecutable
    let find = |f: &str| -> Result<String, &'static str> {
        if env.exts.is_empty() {
            return chk_stat(f).map(|_| f.to_string()).map_err(|_| NOT_FOUND_WINDOWS);
        }
        if has_ext(f) && chk_stat(f).is_ok() {
            return Ok(f.to_string());
        }
        if let Some(c) = env.exts.iter().map(|e| format!("{f}{e}")).find(|c| chk_stat(c).is_ok()) {
            return Ok(c);
        }
        Err(if has_ext(f) { "file does not exist" } else { NOT_FOUND_WINDOWS })
    };
    if file.contains([':', '\\', '/']) {
        if env.exts.is_empty() {
            // chkStat's own error
            return match chk_stat(file) {
                Ok(()) => Ok(file.to_string()),
                Err(e) => Err(err(&e)),
            };
        }
        return find(file).map_err(err);
    }
    let mut dot: Option<String> = None;
    if env.dot
        && let Ok(f) = find(&gopath::join(&[".", file]))
    {
        dot = Some(f);
    }
    for dir in split_list_windows(&env.path) {
        if dir.is_empty() {
            continue; // as PowerShell does
        }
        let Ok(f) = find(&gopath::join(&[&dir, file])) else { continue };
        if let Some(d) = &dot
            && !(env.same_file)(d, &f)
        {
            return Err(LookPathError::Dot(d.clone()));
        }
        if !gopath::is_abs(&f) {
            dot.get_or_insert(f);
            continue;
        }
        return Ok(f);
    }
    match dot {
        Some(d) => Err(LookPathError::Dot(d)),
        None => Err(err(NOT_FOUND_WINDOWS)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn different(_: &str, _: &str) -> bool {
        false
    }

    fn same(_: &str, _: &str) -> bool {
        true
    }

    #[test]
    fn path_list_and_extensions() {
        assert_eq!(split_list_windows(r#"C:\a;"C:\b;c";;d"#), [r"C:\a", r"C:\b;c", "", "d"]);
        assert!(split_list_windows("").is_empty());
        assert_eq!(path_ext(None), [".com", ".exe", ".bat", ".cmd"]);
        assert_eq!(path_ext(Some("")), [".com", ".exe", ".bat", ".cmd"]);
        assert_eq!(path_ext(Some(".EXE;cmd;")), [".exe", ".cmd"]);
    }

    #[test]
    fn look_path_of_windows_like_go() {
        // A file system of names; paths are joined as on the host
        let abs_dir = if cfg!(windows) { r"C:\abs\bin" } else { "/abs/bin" };
        let other_dir = if cfg!(windows) { r"C:\other" } else { "/other" };
        let rel_dir = gopath::join(&["rel", "bin"]);
        let files: Vec<String> = vec![
            gopath::join(&[abs_dir, "shellcheck.exe"]),
            gopath::join(&[abs_dir, "gh"]),
            gopath::join(&[abs_dir, "gh.exe"]),
            gopath::join(&[abs_dir, "node.cmd"]),
            gopath::join(&[&rel_dir, "shellcheck.exe"]),
            gopath::join(&[&rel_dir, "pyflakes.exe"]),
            gopath::join(&[other_dir, "pyflakes.exe"]),
            "ruff.exe".to_string(), // in the current directory
        ];
        let stat = |p: &str| -> Result<bool, String> {
            if files.iter().any(|f| f == p) {
                Ok(false)
            } else if p == abs_dir {
                Ok(true)
            } else {
                Err("The system cannot find the file specified.".to_string())
            }
        };
        let env = |path: &str, dot: bool, same_file: &'static dyn Fn(&str, &str) -> bool| WindowsLookEnv {
            exts: path_ext(None),
            path: path.to_string(),
            dot,
            stat: &stat,
            same_file,
        };
        let in_abs = |f: &str| Ok(gopath::join(&[abs_dir, f]));
        let dot = |p: &str| Err(LookPathError::Dot(p.to_string()));
        let not_found = |file: &str| Err(LookPathError::Other(format!("exec: \"{file}\": {NOT_FOUND_WINDOWS}")));

        let e = env(abs_dir, true, &different);
        assert_eq!(look_path_windows("shellcheck", &e), in_abs("shellcheck.exe"));
        assert_eq!(look_path_windows("shellcheck.exe", &e), in_abs("shellcheck.exe"));
        // an extension of PATHEXT comes before the file without one
        assert_eq!(look_path_windows("gh", &e), in_abs("gh.exe"));
        assert_eq!(look_path_windows("node", &e), in_abs("node.cmd"));
        assert_eq!(look_path_windows("nope", &e), not_found("nope"));
        assert_eq!(look_path_windows("", &e), not_found(""));
        assert_eq!(look_path_windows("..", &e), not_found(".."));
        // a name with a separator is a path, looked up as it is
        assert_eq!(look_path_windows(&gopath::join(&[abs_dir, "gh"]), &e), in_abs("gh.exe"));
        let missing = gopath::join(&[abs_dir, "missing.exe"]);
        assert_eq!(
            look_path_windows(&missing, &e),
            Err(LookPathError::Other(format!("exec: {}: file does not exist", go_quote(&missing))))
        );
        assert_eq!(
            look_path_windows(abs_dir, &e),
            Err(LookPathError::Other(format!("exec: {}: {NOT_FOUND_WINDOWS}", go_quote(abs_dir))))
        );
        let rel_sc = gopath::join(&[&rel_dir, "shellcheck.exe"]);
        assert_eq!(look_path_windows(&gopath::join(&[&rel_dir, "shellcheck"]), &e), Ok(rel_sc.clone()));

        // a relative directory of PATH gives ErrDot, also when an absolute directory has the name later
        let e = env(&format!("{rel_dir};{abs_dir}"), true, &different);
        assert_eq!(look_path_windows("shellcheck", &e), dot(&rel_sc));
        let e = env(&format!("{rel_dir};{other_dir}"), false, &different);
        assert_eq!(look_path_windows("pyflakes", &e), dot(&gopath::join(&[&rel_dir, "pyflakes.exe"])));
        let e = env(&rel_dir, false, &different);
        assert_eq!(look_path_windows("shellcheck", &e), dot(&rel_sc));
        // unless it is the same file as the one of the absolute directory
        let e = env(&format!("{rel_dir};{abs_dir}"), false, &same);
        assert_eq!(look_path_windows("shellcheck", &e), in_abs("shellcheck.exe"));
        // an absolute directory before the relative one wins
        let e = env(&format!("{abs_dir};{rel_dir}"), false, &different);
        assert_eq!(look_path_windows("shellcheck", &e), in_abs("shellcheck.exe"));
        // quotes and empty entries of PATH
        let e = env(&format!(";\"{abs_dir}\""), false, &different);
        assert_eq!(look_path_windows("shellcheck", &e), in_abs("shellcheck.exe"));

        // the current directory is looked at first, unless NoDefaultCurrentDirectoryInExePath is set
        let e = env(abs_dir, true, &different);
        assert_eq!(look_path_windows("ruff", &e), dot("ruff.exe"));
        let e = env(abs_dir, false, &different);
        assert_eq!(look_path_windows("ruff", &e), not_found("ruff"));
        let ruff_dir = if cfg!(windows) { r"C:\ruff" } else { "/ruff" };
        let ruff = gopath::join(&[ruff_dir, "ruff.exe"]);
        let stat2 = |p: &str| if p == ruff || p == "ruff.exe" { Ok(false) } else { Err("no".to_string()) };
        let e = WindowsLookEnv {
            exts: path_ext(None),
            path: ruff_dir.to_string(),
            dot: true,
            stat: &stat2,
            same_file: &same,
        };
        assert_eq!(look_path_windows("ruff", &e), Ok(ruff.clone()));
        let e = WindowsLookEnv { same_file: &different, ..e };
        assert_eq!(look_path_windows("ruff", &e), dot("ruff.exe"));
    }

    #[test]
    fn error_texts() {
        let e = LookPathError::Dot(gopath::join(&["bin", "gh"]));
        assert_eq!(e.exec_text("gh"), "exec: \"gh\": cannot run executable found relative to current directory");
        let sep = gopath::SEPARATOR;
        assert_eq!(e.execabs_text("gh"), format!("gh resolves to executable in current directory (.{sep}bin{sep}gh)"));
        let e = LookPathError::Other("exec: \"gh\": executable file not found in %PATH%".to_string());
        assert_eq!(e.exec_text("gh"), e.execabs_text("gh"));
    }
}
