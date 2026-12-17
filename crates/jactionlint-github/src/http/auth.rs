//! The token of the GitHub API (github_auth.go): where it is looked for, how `gh auth token` is asked, and how it is
//! kept out of every message.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::util::Url;
use crate::client::Ctx;

/// `maxTokenFileBytes`: how much of a token file is read.
pub(crate) const MAX_TOKEN_FILE_BYTES: usize = 4096;

/// `ghCLITimeout`: how long `gh auth token` may take.
const GH_CLI_TIMEOUT: Duration = Duration::from_secs(5);

/// `getenv`.
pub(crate) type Getenv = Arc<dyn Fn(&str) -> String + Send + Sync>;
/// `readFile`: the bytes of a file, or the error without the path (`os.PathError.Err`).
pub(crate) type ReadFile = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;
/// `runGH`: the output of `gh auth token --hostname HOST`.
pub(crate) type RunGh = Arc<dyn Fn(&Ctx, &str) -> Result<String, String> + Send + Sync>;

/// `tokenDiscovery`: where to look for the token of the GitHub API.
#[derive(Clone)]
pub(crate) struct TokenDiscovery {
    /// The host the token is for (as `gh` knows it).
    pub host: String,
    /// api.github.com, not an Enterprise Server.
    pub dot_com: bool,
    /// False when the host came from the config file of a repository: no source is consulted.
    pub trusted: bool,
    pub token_env: String,
    pub token_file: String,
    pub use_gh: bool,
    /// Replaces the variables read after `token_env` and `token_file`.
    pub env_names: Option<Vec<String>>,
    pub getenv: Getenv,
    pub read_file: ReadFile,
    pub run_gh: Option<RunGh>,
}

/// `discoveredToken`: a token and where it came from (a name, never the token).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiscoveredToken {
    pub token: String,
    pub source: String,
}

/// `validToken`: printable ASCII without white space, at most 1024 bytes.
pub(crate) fn valid_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && s.bytes().all(|c| c.is_ascii_graphic())
}

impl TokenDiscovery {
    /// `discover`: the first token found, and the problems met on the way.
    pub fn discover(&self, ctx: &Ctx) -> (DiscoveredToken, Vec<String>) {
        let mut notices = Vec::new();
        if !self.trusted {
            return (
                DiscoveredToken::default(),
                vec!["the API URL comes from the config file of the repository, so no token is sent to it. pass --online-api-url, or set api-url in your user-global config or in the file of --config-file, to choose the host yourself (GITHUB_API_URL cannot replace it)".to_string()],
            );
        }
        if !self.token_env.is_empty() {
            let v = (self.getenv)(&self.token_env).trim().to_string();
            if v.is_empty() {
                notices.push(format!("the variable {} (token-env) is empty or not set", self.token_env));
            } else if !valid_token(&v) {
                notices.push(format!(
                    "the variable {} (token-env) does not hold a token (it has white space or control characters)",
                    self.token_env
                ));
            } else {
                return (DiscoveredToken { token: v, source: format!("${}", self.token_env) }, notices);
            }
        }
        if !self.token_file.is_empty() {
            match self.read_token_file() {
                Err(e) => notices.push(e),
                Ok(v) => {
                    return (DiscoveredToken { token: v, source: format!("the file {}", self.token_file) }, notices);
                }
            }
        }
        let names: Vec<String> = match &self.env_names {
            Some(n) => n.clone(),
            None => {
                let mut n = vec![];
                if !self.dot_com {
                    n.extend(["GITHUB_ENTERPRISE_TOKEN".to_string(), "GH_ENTERPRISE_TOKEN".to_string()]);
                }
                n.extend(["GITHUB_TOKEN".to_string(), "GH_TOKEN".to_string()]);
                n
            }
        };
        for n in &names {
            let v = (self.getenv)(n).trim().to_string();
            if v.is_empty() {
                continue;
            }
            if !valid_token(&v) {
                notices
                    .push(format!("the variable {n} does not hold a token (it has white space or control characters)"));
                continue;
            }
            return (DiscoveredToken { token: v, source: format!("${n}") }, notices);
        }
        if self.use_gh
            && let Some(run) = &self.run_gh
            // gh missing or not logged in is the normal case: nothing to say
            && let Ok(out) = run(ctx, &self.host)
        {
            let v = out.trim();
            if valid_token(v) {
                return (DiscoveredToken { token: v.to_string(), source: "gh auth token".to_string() }, notices);
            }
        }
        (DiscoveredToken::default(), notices)
    }

    fn read_token_file(&self) -> Result<String, String> {
        let b = (self.read_file)(&self.token_file)
            .map_err(|e| format!("could not read the token file {}: {e}", self.token_file))?;
        if b.len() > MAX_TOKEN_FILE_BYTES {
            return Err(format!("the token file {} is bigger than {MAX_TOKEN_FILE_BYTES} bytes", self.token_file));
        }
        let v = String::from_utf8_lossy(&b).trim().to_string();
        if !valid_token(&v) {
            return Err(format!("the token file {} does not hold exactly one token", self.token_file));
        }
        Ok(v)
    }
}

/// The text of an error of the file system as Go prints `os.PathError.Err`.
pub(crate) fn io_error_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "no such file or directory".to_string(),
        K::PermissionDenied => "permission denied".to_string(),
        K::IsADirectory => "is a directory".to_string(),
        _ => {
            let s = e.to_string();
            // "Permission denied (os error 13)" is "permission denied" in Go
            let s = s.split(" (os error").next().unwrap_or(&s).to_string();
            let mut c = s.chars();
            c.next().map(|f| f.to_lowercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// `readTokenFileLimited`: at most `MAX_TOKEN_FILE_BYTES + 1` bytes of a regular file.
pub(crate) fn read_token_file_limited(name: &str) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(name).map_err(|e| io_error_text(&e))?;
    let st = f.metadata().map_err(|e| io_error_text(&e))?;
    if !st.is_file() {
        return Err("not a regular file".to_string());
    }
    let mut buf = Vec::new();
    let _ = f.take(MAX_TOKEN_FILE_BYTES as u64 + 1).read_to_end(&mut buf);
    Ok(buf)
}

/// `exec.LookPath` in the directories of `path` (the value of `PATH`), with the text of Go's `*exec.Error`. As in Go,
/// the first executable found is an error when its path is relative (`ErrDot`), as from `.` or an empty entry, so
/// that a `gh` of the checked-out repository is never run. On Windows it is Go's lookup of Windows: the extensions
/// of `PATHEXT` before the bare name, and the current directory first unless `NoDefaultCurrentDirectoryInExePath`
/// is set.
pub(crate) fn look_path(name: &str, path: &str) -> Result<std::path::PathBuf, String> {
    #[cfg(windows)]
    {
        use jactionlint_config::golookpath::{WindowsLookEnv, look_path_windows};
        let env = WindowsLookEnv { path: path.to_string(), ..WindowsLookEnv::of_process() };
        look_path_windows(name, &env).map(std::path::PathBuf::from).map_err(|e| e.exec_text(name))
    }
    #[cfg(not(windows))]
    {
        for dir in std::env::split_paths(path) {
            let dir = if dir.as_os_str().is_empty() { std::path::PathBuf::from(".") } else { dir };
            let cand = dir.join(name);
            if is_executable(&cand) {
                if !cand.is_absolute() {
                    return Err(format!("exec: \"{name}\": cannot run executable found relative to current directory"));
                }
                return Ok(cand);
            }
        }
        Err(format!("exec: \"{name}\": executable file not found in $PATH"))
    }
}

#[cfg(not(windows))]
fn is_executable(p: &std::path::Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `runGHAuthToken` (`keyring_only`: `runGHAuthTokenOfTheKeyring`): runs `gh auth token --hostname host` found in the
/// directories of `path`, with the environment `env`, no stdin and stderr dropped (it may mention the token), for
/// at most five seconds. `keyring_only` removes the variables which gh takes as the token of github.com, which on
/// the machine of an Enterprise Server are the token of the Server.
pub(crate) fn run_gh_auth_token(
    ctx: &Ctx,
    host: &str,
    path: &str,
    env: &[(String, String)],
    keyring_only: bool,
) -> Result<String, String> {
    let gh = look_path("gh", path)?;
    let env: Vec<(String, String)> = if keyring_only { without_token_variables(env) } else { env.to_vec() };
    let mut cmd = Command::new(gh);
    cmd.args(["auth", "token", "--hostname", host])
        .env_clear()
        .envs(env)
        .envs([("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("NO_COLOR", "1")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stdout.read_to_end(&mut s);
        s
    });
    let deadline = Instant::now() + GH_CLI_TIMEOUT;
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if ctx.err().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("signal: killed".to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("exit status {}", status.code().unwrap_or(-1)));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `withoutTokenVariables`: the environment without GH_TOKEN and GITHUB_TOKEN, in any case.
pub(crate) fn without_token_variables(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(k, _)| !matches!(k.to_ascii_uppercase().as_str(), "GH_TOKEN" | "GITHUB_TOKEN"))
        .cloned()
        .collect()
}

/// `tokenIsSafeToSend`: over TLS, or to a loopback address.
pub(crate) fn token_is_safe_to_send(base: &Url) -> bool {
    if base.scheme == "https" {
        return true;
    }
    let h = base.hostname();
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `redactedText`.
pub(crate) const REDACTED_TEXT: &str = "[redacted]";

/// `redactor`: removes secrets from text which is printed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    pub fn add(&mut self, secret: &str) {
        if secret.len() >= 4 {
            self.secrets.push(secret.to_string());
        }
    }

    pub fn redact(&self, s: &str) -> String {
        let mut s = s.to_string();
        for sec in &self.secrets {
            s = s.replace(sec.as_str(), REDACTED_TEXT);
        }
        s
    }
}
