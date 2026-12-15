//! github_resilience_test.go: how the client behaves when GitHub or the network do not cooperate.

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use super::super::auth::run_gh_auth_token;
use super::super::auth::{MAX_TOKEN_FILE_BYTES, REDACTED_TEXT, TokenDiscovery, look_path, read_token_file_limited};
use super::super::client::{HttpGitHubClient, HttpGitHubOptions, gh_hostname};
use super::super::transport::{HttpRequest, TransportError};
use super::super::{DefaultClientOptions, Env, new_default_client_in, online_api_defaults};
use super::fake::{FakeGitHub, FnTransport, Gate, Resp, Server, TempDir, collector, env};
use crate::client::{Ctx, GitHubClient};
use crate::error::{NetFailure, Sentinel};
use crate::session::{FailureKind, classify_failure};

const HOUR: Duration = Duration::from_secs(3600);
const SECRET_TOKEN: &str = "ghp_SuperSecretTokenValue0123456789";

fn o() -> HttpGitHubOptions {
    HttpGitHubOptions::default()
}

fn ok_repo() -> Resp {
    Resp::ok(r#"{"default_branch":"main"}"#).header("ETag", "\"1\"")
}

fn unix_in(d: Duration) -> String {
    crate::time::unix(SystemTime::now() + d).0.to_string()
}

fn limit_exceeded(reset_in: Duration) -> Resp {
    Resp::with(403, r#"{"message":"API rate limit exceeded"}"#)
        .header("X-RateLimit-Remaining", "0")
        .header("X-RateLimit-Reset", unix_in(reset_in))
}

/// Answers `first` to the first request and `ok_repo` to the others.
fn first_then_ok(f: &FakeGitHub, path: &str, first: impl Fn() -> Resp + Send + Sync + 'static) -> Arc<AtomicI32> {
    let n = Arc::new(AtomicI32::new(0));
    let n2 = n.clone();
    f.handle(path, move |_| if n2.fetch_add(1, Ordering::SeqCst) == 0 { first() } else { ok_repo() });
    n
}

#[test]
fn rate_limit_within_bound_is_waited_for() {
    let f = FakeGitHub::new();
    let n = first_then_ok(&f, "/repos/o/r", || limit_exceeded(Duration::from_secs(5)));
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    c.repository(&Ctx::new(), "o", "r").expect("a limit which resets in 5 seconds must be waited for");
    let sl = f.slept_for();
    assert!(sl.len() == 1 && sl[0] >= Duration::from_secs(1) && sl[0] <= Duration::from_secs(8), "{sl:?}");
    assert_eq!(n.load(Ordering::SeqCst), 2);
}

#[test]
fn rate_limit_beyond_bound_is_skipped_with_the_reset_time() {
    let f = FakeGitHub::new();
    let reset = SystemTime::now() + Duration::from_secs(600);
    let reset_unix = crate::time::unix(reset).0;
    f.handle("/repos/o/r", move |_| {
        Resp::with(403, r#"{"message":"API rate limit exceeded"}"#)
            .header("X-RateLimit-Remaining", "0")
            .header("X-RateLimit-Reset", reset_unix.to_string())
    });
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    let e = c.repository(&Ctx::new(), "o", "r").unwrap_err();
    assert!(e.is(Sentinel::RateLimited), "{e}");
    let off = jactionlint_data::timezones::local().map_or(0, |l| l.lookup(reset_unix).0);
    let s = (reset_unix + off).rem_euclid(86400);
    let want = format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60);
    let t = e.text();
    assert!(
        t.contains(&format!("resets at {want}")) && (t.contains("in 9m") || t.contains("in 10m")),
        "the message must name the reset time {want} and the wait: {t}"
    );
    assert!(f.slept_for().is_empty(), "a limit far away must not be waited for");
    assert!(c.repository(&Ctx::new(), "o", "other").unwrap_err().is(Sentinel::RateLimited));
    assert_eq!(f.total(), 1, "later lookups fail without a request");
}

#[test]
fn max_wait_zero_never_waits() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |_| limit_exceeded(Duration::from_secs(3)));
    let c = f.client(HttpGitHubOptions { max_wait: Some(0), ..o() });
    assert!(c.repository(&Ctx::new(), "o", "r").unwrap_err().is(Sentinel::RateLimited));
    assert!(f.slept_for().is_empty(), "waited: {:?}", f.slept_for());
}

#[test]
fn secondary_rate_limit_honors_retry_after() {
    let f = FakeGitHub::new();
    first_then_ok(&f, "/repos/o/r", || {
        Resp::with(403, r#"{"message":"You have exceeded a secondary rate limit."}"#).header("Retry-After", "2")
    });
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    c.repository(&Ctx::new(), "o", "r").unwrap();
    let sl = f.slept_for();
    assert!(sl.len() == 1 && sl[0] >= Duration::from_secs(2) && sl[0] <= Duration::from_secs(4), "{sl:?}");
}

#[test]
fn secondary_rate_limit_without_hint_backs_off_then_gives_up() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/r", |_| Resp::with(429, r#"{"message":"slow down"}"#));
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    let e = c.repository(&Ctx::new(), "o", "r").unwrap_err();
    assert!(e.rate_limit_error().is_some_and(|rl| rl.reset.is_some()), "want a rate limit with a reset: {e}");
    assert_eq!(f.total(), 3, "one request and two retries");
    assert_eq!(f.slept_for(), vec![Duration::from_millis(500), Duration::from_secs(1)]);
}

#[test]
fn server_error_honors_retry_after_and_recovers() {
    let f = FakeGitHub::new();
    first_then_ok(&f, "/repos/o/r", || Resp::status(503).header("Retry-After", "1"));
    f.client(o()).repository(&Ctx::new(), "o", "r").unwrap();
    assert_eq!(f.slept_for(), vec![Duration::from_secs(1)]);
}

#[test]
fn statuses_which_are_not_retried() {
    for st in [404, 403, 501, 400] {
        let f = FakeGitHub::new();
        f.handle("/repos/o/r", move |_| Resp::with(st, r#"{"message":"no"}"#));
        let _ = f.client(o()).repository(&Ctx::new(), "o", "r");
        assert!(f.total() == 1 && f.slept_for().is_empty(), "{st}: {} requests, waits {:?}", f.total(), f.slept_for());
    }
}

#[test]
fn backoff_is_bounded_and_jittered() {
    let c = HttpGitHubClient::new(o()).unwrap();
    let ms = Duration::from_millis;
    for (attempt, ceiling) in
        [ms(500), ms(1000), ms(2000), ms(4000), ms(8000), ms(8000), ms(8000)].into_iter().enumerate()
    {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let d = c.backoff(attempt as i64);
            assert!(
                d >= ceiling / 2 && d <= ceiling,
                "attempt {attempt}: {d:?} is outside [{:?}, {ceiling:?}]",
                ceiling / 2
            );
            seen.insert(d);
        }
        assert!(seen.len() >= 10, "attempt {attempt}: the backoff has no jitter: {} distinct values", seen.len());
    }
}

#[test]
fn timeout_is_retried_once_then_classified() {
    let f = FakeGitHub::new();
    // The answers wait until the client has given up on both requests
    let gate = Gate::default();
    let g = gate.clone();
    f.handle("/repos/o/r", move |_| {
        g.wait();
        ok_repo()
    });
    let c = f.client(HttpGitHubOptions { timeout: Some(Duration::from_millis(30)), ..o() });
    let r = c.repository(&Ctx::new(), "o", "r");
    gate.open();
    let e = r.unwrap_err();
    assert_eq!(classify_failure(&e), FailureKind::Timeout, "want a timeout but got {e}");
    assert_eq!(f.total(), 2, "a timeout is repeated once");
}

fn failing(
    err: impl Fn(&HttpRequest) -> TransportError + Send + Sync + 'static,
    calls: Arc<AtomicUsize>,
) -> Arc<dyn super::super::transport::Transport> {
    Arc::new(FnTransport(move |r: &HttpRequest| {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(err(r))
    }))
}

#[test]
fn transport_errors_are_classified_and_retried_as_appropriate() {
    for (name, net, retryable, calls, kind) in [
        ("dns", NetFailure::Dns, false, 1, FailureKind::Network),
        ("refused", NetFailure::Refused, false, 1, FailureKind::Network),
        // A dropped connection is transient like a server error: it must not skip the rest of the run
        ("reset", NetFailure::Other, true, 2, FailureKind::Other),
        ("eof", NetFailure::Other, true, 2, FailureKind::Other),
    ] {
        let n = Arc::new(AtomicUsize::new(0));
        let t = failing(move |r| TransportError::new(r, &r.url, name, net, retryable), n.clone());
        let mut c = HttpGitHubClient::new(HttpGitHubOptions { transport: Some(t), ..o() }).unwrap();
        c.sleep = Arc::new(|_, _| Ok(()));
        let e = c.repository(&Ctx::new(), "o", "r").unwrap_err();
        assert_eq!(n.load(Ordering::SeqCst), calls, "{name}: {e}");
        assert_eq!(classify_failure(&e), kind, "{name}: {e}");
        assert!(e.text().contains("could not reach the GitHub API"), "{name}: the error should say what failed: {e}");
    }
}

#[test]
fn canceled_context_is_not_retried() {
    let n = Arc::new(AtomicUsize::new(0));
    let t = failing(TransportError::canceled, n.clone());
    let c = HttpGitHubClient::new(HttpGitHubOptions { transport: Some(t), ..o() }).unwrap();
    let ctx = Ctx::new();
    ctx.cancel();
    let e = c.repository(&ctx, "o", "r").unwrap_err();
    assert!(e.is(Sentinel::Canceled) && n.load(Ordering::SeqCst) <= 1, "{e} after {n:?} calls");
}

#[test]
fn token_is_never_printed() {
    let f = FakeGitHub::new();
    // Servers can echo what they got. Nothing of it may reach the output.
    f.handle("/repos/o/echo", |r| {
        let tok = r.header("Authorization").trim_start_matches("Bearer ").to_string();
        Resp::with(500, format!(r#"{{"message":"bad request {tok}"}}"#))
    });
    f.handle("/repos/o/unauth", |r| {
        if !r.header("Authorization").is_empty() {
            return Resp::with(401, format!(r#"{{"message":"Bad credentials {SECRET_TOKEN}"}}"#));
        }
        ok_repo()
    });
    f.handle("/repos/o/limit", |_| {
        Resp::with(403, format!(r#"{{"message":"secondary rate limit {SECRET_TOKEN}"}}"#)).header("Retry-After", "9999")
    });
    let out: Arc<Mutex<String>> = Arc::default();
    let o2 = out.clone();
    let say: crate::session::Notify = Arc::new(move |m: &str| o2.lock().unwrap().push_str(&format!("{m}\n")));
    let say2 = say.clone();
    let c = f.client(HttpGitHubOptions {
        token: SECRET_TOKEN.into(),
        token_source: "$GITHUB_TOKEN".into(),
        notify: Some(Arc::new(move |m: &str| say2(&format!("notice: {m}")))),
        debug: Some(say.clone()),
        ..o()
    });
    for repo in ["echo", "unauth", "limit", "missing"] {
        let r = c.repository(&Ctx::new(), "o", repo);
        say(&format!("error: {:?}", r.err().map(|e| e.text().to_string())));
    }
    // A transport error which carries the token (a proxy that logs the URL, or a custom transport)
    let t = failing(
        |r| {
            TransportError::new(
                r,
                &r.url,
                format!("connection to proxy failed (credentials {SECRET_TOKEN})"),
                NetFailure::Other,
                false,
            )
        },
        Arc::default(),
    );
    let c2 = HttpGitHubClient::new(HttpGitHubOptions {
        token: SECRET_TOKEN.into(),
        transport: Some(t),
        debug: Some(say.clone()),
        retries: Some(0),
        ..o()
    })
    .unwrap();
    let e = c2.repository(&Ctx::new(), "o", "r").unwrap_err();
    say(&format!("error: {e}"));
    assert!(e.text().contains(REDACTED_TEXT), "the token should be replaced: {e}");
    let out = out.lock().unwrap();
    assert!(!out.contains(SECRET_TOKEN), "the token was printed:\n{out}");
    assert!(out.contains("GET"), "the test printed nothing:\n{out}");
}

#[test]
fn api_url_with_credentials_is_refused_without_echoing_them() {
    for base in [format!("https://user:{SECRET_TOKEN}@ghe.example.com/api/v3"), format!("ftp://{SECRET_TOKEN}")] {
        match HttpGitHubClient::new(HttpGitHubOptions { base_url: base, ..o() }) {
            Ok(_) => panic!("want an error"),
            Err(e) => assert!(!e.contains(SECRET_TOKEN), "want an error without the secret: {e}"),
        }
    }
}

#[test]
fn token_goes_only_to_the_api_host() {
    let foreign: Arc<Mutex<Vec<String>>> = Arc::default();
    let f2 = foreign.clone();
    let other = Server::start(move |r| {
        f2.lock().unwrap().push(r.header("Authorization"));
        Resp::ok("")
    });
    let f = FakeGitHub::new();
    let to = format!("{}/repos/o/moved", other.url);
    f.handle("/repos/o/moved", move |_| Resp::redirect(&to, 301));
    let target = format!("{}/repos/o/target", f.url);
    f.handle("/repos/o/same", move |_| Resp::redirect(&target, 301));
    let lost = Arc::new(AtomicUsize::new(0));
    let l2 = lost.clone();
    f.handle("/repos/o/target", move |r| {
        if r.header("Authorization").is_empty() {
            l2.fetch_add(1, Ordering::SeqCst);
        }
        ok_repo()
    });
    let c = f.client(HttpGitHubOptions { token: SECRET_TOKEN.into(), ..o() });
    let ctx = Ctx::new();
    let e = c.repository(&ctx, "o", "moved").unwrap_err();
    assert!(e.text().contains("another host"), "a redirect to another host must be refused: {e}");
    c.repository(&ctx, "o", "same").expect("a redirect inside the host is fine");
    assert_eq!(lost.load(Ordering::SeqCst), 0, "a redirect inside the API host keeps the token");
    // An URL of another host is not requested at all, not even as a pagination link
    assert!(c.get(&ctx, &format!("{}/x", other.url)).is_err(), "an absolute URL of another host must be refused");
    assert!(c.get(&ctx, "https://api.github.com.evil.example/x").is_err(), "a look-alike host must be refused");
    assert!(foreign.lock().unwrap().is_empty(), "the other host received {:?}", foreign.lock().unwrap());
}

#[test]
fn token_is_not_sent_over_plain_http_to_a_remote_host() {
    let (ns, notify) = collector();
    let c = HttpGitHubClient::new(HttpGitHubOptions {
        base_url: "http://ghe.example.com/api/v3".into(),
        token: SECRET_TOKEN.into(),
        notify: Some(notify),
        ..o()
    })
    .unwrap();
    {
        let ns = ns.lock().unwrap();
        assert!(c.current_token().is_empty() && ns.len() == 1 && !ns[0].contains(SECRET_TOKEN), "{ns:?}");
    }
    for base in
        ["http://127.0.0.1:8080", "http://localhost:8080", "http://[::1]:8080", "https://ghe.example.com/api/v3"]
    {
        let c = HttpGitHubClient::new(HttpGitHubOptions { base_url: base.into(), token: SECRET_TOKEN.into(), ..o() })
            .unwrap();
        assert!(!c.current_token().is_empty(), "{base}: the token is fine here");
    }
}

#[test]
fn token_discovery() {
    let read: super::super::auth::ReadFile = Arc::new(|name: &str| match name {
        "/tok" => Ok(b"  filetoken\n".to_vec()),
        "/bad" => Ok(b"two words".to_vec()),
        "/empty" => Ok(b"\n".to_vec()),
        _ => Err(format!("open {name}: no such file or directory")),
    });
    let gh_calls = Arc::new(AtomicUsize::new(0));
    let bad_host = Arc::new(Mutex::new(Vec::<String>::new()));
    let gh = |out: &'static str, fail: bool| -> Option<super::super::auth::RunGh> {
        let (calls, bad) = (gh_calls.clone(), bad_host.clone());
        Some(Arc::new(move |_: &Ctx, host: &str| {
            calls.fetch_add(1, Ordering::SeqCst);
            if host != "github.com" && host != "ghe.example.com" {
                bad.lock().unwrap().push(host.to_string());
            }
            if fail { Err("not found".to_string()) } else { Ok(out.to_string()) }
        }))
    };
    let d = |host: &str,
             dot_com: bool,
             trusted: bool,
             token_env: &str,
             token_file: &str,
             use_gh: bool,
             e: &[(&str, &str)],
             run_gh| {
        TokenDiscovery {
            host: host.into(),
            dot_com,
            trusted,
            token_env: token_env.into(),
            token_file: token_file.into(),
            use_gh,
            env_names: None,
            getenv: env(e),
            read_file: read.clone(),
            run_gh,
        }
    };
    let cases: Vec<(&str, TokenDiscovery, &str, &str, &str, usize)> = vec![
        (
            "github token first",
            d("", true, true, "", "", false, &[("GITHUB_TOKEN", "a"), ("GH_TOKEN", "b")], None),
            "a",
            "$GITHUB_TOKEN",
            "",
            0,
        ),
        ("gh token", d("", true, true, "", "", false, &[("GH_TOKEN", "b")], None), "b", "$GH_TOKEN", "", 0),
        (
            "named variable wins",
            d("", true, true, "MY_PAT", "", false, &[("MY_PAT", "mine"), ("GITHUB_TOKEN", "a")], None),
            "mine",
            "$MY_PAT",
            "",
            0,
        ),
        (
            "named variable empty falls through",
            d("", true, true, "MY_PAT", "", false, &[("GITHUB_TOKEN", "a")], None),
            "a",
            "$GITHUB_TOKEN",
            "MY_PAT",
            0,
        ),
        (
            "file wins over GITHUB_TOKEN",
            d("", true, true, "", "/tok", false, &[("GITHUB_TOKEN", "a")], None),
            "filetoken",
            "the file /tok",
            "",
            0,
        ),
        (
            "file with two words",
            d("", true, true, "", "/bad", false, &[("GITHUB_TOKEN", "a")], None),
            "a",
            "$GITHUB_TOKEN",
            "exactly one token",
            0,
        ),
        ("empty file", d("", true, true, "", "/empty", false, &[], None), "", "", "exactly one token", 0),
        (
            "missing file",
            d("", true, true, "", "/nope", false, &[("GITHUB_TOKEN", "a")], None),
            "a",
            "$GITHUB_TOKEN",
            "could not read the token file /nope",
            0,
        ),
        (
            "enterprise variables for other hosts",
            d(
                "ghe.example.com",
                false,
                true,
                "",
                "",
                false,
                &[("GITHUB_ENTERPRISE_TOKEN", "e"), ("GITHUB_TOKEN", "a")],
                None,
            ),
            "e",
            "$GITHUB_ENTERPRISE_TOKEN",
            "",
            0,
        ),
        (
            "enterprise variables are for other hosts only",
            d("", true, true, "", "", false, &[("GITHUB_ENTERPRISE_TOKEN", "e")], None),
            "",
            "",
            "",
            0,
        ),
        (
            "control characters",
            d("", true, true, "", "", false, &[("GITHUB_TOKEN", "a\r\nX-Evil: 1")], None),
            "",
            "",
            "GITHUB_TOKEN does not hold a token",
            0,
        ),
        (
            "gh when nothing else",
            d("github.com", true, true, "", "", true, &[], gh("ghtoken\n", false)),
            "ghtoken",
            "gh auth token",
            "",
            1,
        ),
        (
            "gh not used with an env token",
            d("github.com", true, true, "", "", true, &[("GITHUB_TOKEN", "a")], gh("ghtoken", false)),
            "a",
            "$GITHUB_TOKEN",
            "",
            0,
        ),
        ("gh not installed", d("github.com", true, true, "", "", true, &[], gh("", true)), "", "", "", 1),
        (
            "gh output that is no token",
            d("github.com", true, true, "", "", true, &[], gh("You are not logged in", false)),
            "",
            "",
            "",
            1,
        ),
        ("gh disabled", d("github.com", true, true, "", "", false, &[], gh("ghtoken", false)), "", "", "", 0),
        (
            "gh for an enterprise host",
            d("ghe.example.com", false, true, "", "", true, &[], gh("ghe", false)),
            "ghe",
            "gh auth token",
            "",
            1,
        ),
        (
            "a host chosen by the repository gets nothing",
            d("", false, false, "", "", true, &[("GITHUB_TOKEN", "a")], gh("ghtoken", false)),
            "",
            "",
            "config file of the repository",
            0,
        ),
    ];
    for (name, d, want, source, notice, want_gh) in cases {
        gh_calls.store(0, Ordering::SeqCst);
        let (got, notices) = d.discover(&Ctx::new());
        assert!(got.token == want && got.source == source, "{name}: got {:?} from {:?}", got.token, got.source);
        let joined = notices.join("\n");
        if notice.is_empty() {
            assert!(notices.is_empty(), "{name}: notices {notices:?}");
        } else {
            assert!(joined.contains(notice), "{name}: notices {notices:?}. want one with {notice:?}");
        }
        assert_eq!(gh_calls.load(Ordering::SeqCst), want_gh, "{name}: gh calls");
        for n in &notices {
            assert!(!(got.token.len() > 3 && n.contains(&got.token)), "{name}: notice with the token: {n}");
        }
    }
    assert!(bad_host.lock().unwrap().is_empty(), "gh asked for {:?}", bad_host.lock().unwrap());
}

#[cfg(unix)]
#[test]
fn run_gh_auth_token_with_a_fake_gh() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let script = "#!/bin/sh\nif [ \"$1 $2 $3\" = \"auth token --hostname\" ] && [ \"$4\" = \"ghe.example.com\" ]; then echo ghp_fromgh; echo 'secret on stderr' >&2; exit 0; fi\nexit 1\n";
    let p = dir.join("gh");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ctx = Ctx::new();
    let out = run_gh_auth_token(&ctx, "ghe.example.com", &dir.path(), &[], false).unwrap();
    assert_eq!(out.trim(), "ghp_fromgh");
    assert!(run_gh_auth_token(&ctx, "other.example.com", &dir.path(), &[], false).is_err(), "a failing gh");
    let empty = TempDir::new();
    assert!(run_gh_auth_token(&ctx, "ghe.example.com", &empty.path(), &[], false).is_err(), "a missing gh");
}

/// As Go's `exec.LookPath`, a `gh` found through a relative entry of PATH (`.`, an empty one, or another relative
/// directory) is an error (`ErrDot`), even when a later entry has one, so that the `gh` of a checkout never runs.
#[cfg(unix)]
#[test]
fn look_path_refuses_a_relative_gh() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let p = dir.join("gh");
    std::fs::write(&p, "#!/bin/sh\necho ghp_fromgh\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ctx = Ctx::new();
    // the same directory, relative to the current one
    let cwd = std::env::current_dir().unwrap();
    let rel = "../".repeat(cwd.components().count() - 1) + dir.0.strip_prefix("/").unwrap().to_str().unwrap();
    let dot = "exec: \"gh\": cannot run executable found relative to current directory";
    assert_eq!(look_path("gh", &rel), Err(dot.to_string()));
    assert_eq!(look_path("gh", &format!("{rel}:{}", dir.path())), Err(dot.to_string()));
    assert_eq!(run_gh_auth_token(&ctx, "github.com", &rel, &[], false), Err(dot.to_string()));
    assert_eq!(look_path("gh", &format!("{}:{rel}", dir.path())), Ok(dir.0.join("gh")));
    assert_eq!(
        look_path("gh", "/this-directory-does-not-exist"),
        Err("exec: \"gh\": executable file not found in $PATH".to_string())
    );
}

/// On Windows `gh` is looked up as Go does there: `gh.exe` (an extension of PATHEXT) comes before a file named `gh`
/// without one, and a `gh` found through a relative entry of PATH is an error (`ErrDot`). The rules themselves are
/// tested on every host in `jactionlint_config::golookpath`.
#[cfg(windows)]
#[test]
fn look_path_of_windows() {
    let dir = TempDir::new();
    std::fs::write(dir.join("gh"), "not a program").unwrap();
    std::fs::write(dir.join("gh.exe"), "").unwrap();
    assert_eq!(look_path("gh", &dir.path()), Ok(std::path::PathBuf::from(dir.join("gh.exe"))));
    let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
    if let Some(rel) = jactionlint_config::gopath::rel(&cwd, &dir.path()) {
        let dot = "exec: \"gh\": cannot run executable found relative to current directory";
        assert_eq!(look_path("gh", &rel), Err(dot.to_string()));
        assert_eq!(look_path("gh", &format!("{rel};{}", dir.path())), Err(dot.to_string()));
    }
}

#[test]
fn read_token_file_is_limited() {
    let dir = TempDir::new();
    let p = dir.join("t");
    std::fs::write(&p, "a".repeat(3 * MAX_TOKEN_FILE_BYTES)).unwrap();
    let b = read_token_file_limited(&p).unwrap();
    assert_eq!(b.len(), MAX_TOKEN_FILE_BYTES + 1, "a big file is read only up to the limit");
    assert!(read_token_file_limited(&dir.path()).is_err(), "a directory is not a token file");
}

#[test]
fn online_api_defaults_of_the_environment() {
    for (name, e, want) in [
        ("nothing", vec![], ""),
        (
            "api url wins",
            vec![
                ("GITHUB_API_URL", "https://ghe.example.com/api/v3"),
                ("GITHUB_SERVER_URL", "https://other.example.com"),
                ("GH_HOST", "x.example.com"),
            ],
            "https://ghe.example.com/api/v3",
        ),
        ("server url", vec![("GITHUB_SERVER_URL", "https://ghe.example.com")], "https://ghe.example.com/api/v3"),
        (
            "server url with a port",
            vec![("GITHUB_SERVER_URL", "https://ghe.example.com:8443")],
            "https://ghe.example.com:8443/api/v3",
        ),
        ("server url of github.com", vec![("GITHUB_SERVER_URL", "https://github.com")], ""),
        ("data residency", vec![("GITHUB_SERVER_URL", "https://acme.ghe.com")], "https://api.acme.ghe.com"),
        ("gh host", vec![("GH_HOST", "ghe.example.com")], "https://ghe.example.com/api/v3"),
        ("gh host github.com", vec![("GH_HOST", "github.com")], ""),
    ] {
        assert_eq!(online_api_defaults(&*env(&e)), want, "{name}");
    }
}

#[test]
fn offline_mode_uses_only_the_cache() {
    let f = FakeGitHub::new();
    f.json("/repos/o/cached", r#"{"default_branch":"main"}"#);
    let dir = f.tempdir();
    let ctx = Ctx::new();
    f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() }).repository(&ctx, "o", "cached").unwrap();
    f.json("/repos/o/missing", "{}"); // exists on the server but was never cached
    let before = f.total();
    // A zero TTL would revalidate; the offline mode does not care about age
    let c = f.client(HttpGitHubOptions { cache_dir: dir, offline: true, ..o() });
    for _ in 0..3 {
        assert_eq!(c.repository(&ctx, "o", "cached").unwrap().default_branch, "main");
    }
    let e = c.repository(&ctx, "o", "missing").unwrap_err();
    assert!(e.is(Sentinel::NotCached) && classify_failure(&e) == FailureKind::NotCached, "{e}");
    assert!(!c.noticed_anon(), "no request is made, so there is nothing to say about the token");
    // Tags and the GraphQL scan do not reach the network either
    assert!(c.tags(&ctx, "o", "cached").unwrap_err().is(Sentinel::NotCached));
    let e = c.commit_on_any_branch(&ctx, "o", "cached", &"a".repeat(40), 10).unwrap_err();
    assert!(e.is(Sentinel::BranchScanUnavailable), "{e}");
    assert_eq!(f.total(), before, "the offline mode made requests");
}

#[test]
fn offline_mode_serves_cached_not_found() {
    let f = FakeGitHub::new(); // Everything is a 404
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let _ = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() }).repository(&ctx, "o", "gone");
    let c = f.client(HttpGitHubOptions { cache_dir: dir, offline: true, ..o() });
    let e = c.repository(&ctx, "o", "gone").unwrap_err();
    assert!(e.is(Sentinel::NotFound), "a cached 404 is a 404, not an uncached lookup: {e}");
}

#[test]
fn cache_is_keyed_by_host_and_token() {
    let f1 = FakeGitHub::new();
    f1.json("/repos/o/r", r#"{"default_branch":"one"}"#);
    let f2 = FakeGitHub::new();
    f2.json("/repos/o/r", r#"{"default_branch":"two"}"#);
    let dir = TempDir::new();
    let ctx = Ctx::new();
    let r1 =
        f1.client(HttpGitHubOptions { cache_dir: dir.path(), ttl: HOUR, ..o() }).repository(&ctx, "o", "r").unwrap();
    let r2 =
        f2.client(HttpGitHubOptions { cache_dir: dir.path(), ttl: HOUR, ..o() }).repository(&ctx, "o", "r").unwrap();
    assert!(r1.default_branch == "one" && r2.default_branch == "two", "two hosts must not share answers");

    // A private answer fetched with one token is not served to another token
    let f3 = FakeGitHub::new();
    f3.handle("/repos/o/private", |r| {
        if r.header("Authorization") == "Bearer tokA" { ok_repo() } else { Resp::not_found() }
    });
    let dir = f3.tempdir();
    let cl = |token: &str, offline: bool| {
        f3.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() })
    };
    cl("tokA", false).repository(&ctx, "o", "private").unwrap();
    let e = cl("tokB", false).repository(&ctx, "o", "private").unwrap_err();
    assert!(e.is(Sentinel::NotFound), "another token must not see the private answer: {e}");
    let e = cl("", true).repository(&ctx, "o", "private").unwrap_err();
    assert!(e.is(Sentinel::NotCached), "an anonymous client must not see the private answer: {e}");
}

#[test]
fn public_answer_of_anonymous_run_serves_a_client_with_a_token() {
    let f = FakeGitHub::new();
    f.json("/repos/o/pub", r#"{"default_branch":"main"}"#);
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let cl = |token: &str, offline: bool| {
        f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, token: token.into(), offline, ..o() })
    };
    cl("", false).repository(&ctx, "o", "pub").unwrap();
    let before = f.total();
    // GITHUB_TOKEN of a CI job changes on every run; the public answers should survive that
    assert_eq!(cl("fresh-token-of-this-job", false).repository(&ctx, "o", "pub").unwrap().default_branch, "main");
    assert_eq!(cl("another-token", true).repository(&ctx, "o", "pub").unwrap().default_branch, "main");
    assert_eq!(f.total(), before, "the public answer should come from the cache");

    // A "not found" of an anonymous run says nothing about what a token can see
    f.handle("/repos/o/hidden", |r| if r.header("Authorization").is_empty() { Resp::not_found() } else { ok_repo() });
    let _ = cl("", false).repository(&ctx, "o", "hidden");
    cl("t", false).repository(&ctx, "o", "hidden").expect("a client with a token must ask again");
}

#[test]
fn concurrency_option() {
    let f = FakeGitHub::new();
    let cur = Arc::new(AtomicI32::new(0));
    let peak = Arc::new(AtomicI32::new(0));
    let (c2, p2) = (cur.clone(), peak.clone());
    f.handle("/repos/o/r", move |_| {
        let n = c2.fetch_add(1, Ordering::SeqCst) + 1;
        p2.fetch_max(n, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        c2.fetch_sub(1, Ordering::SeqCst);
        ok_repo()
    });
    let mut c = f.client(HttpGitHubOptions { concurrency: 2, ..o() });
    c.cache = None;
    let c = Arc::new(c);
    let hs: Vec<_> = (0..12)
        .map(|_| {
            let c = c.clone();
            std::thread::spawn(move || {
                let _ = c.repository(&Ctx::new(), "o", "r");
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 2, "at most 2 requests at once");
}

/// The environment of a test: the variables given, no token file, no gh, a cache in `cache`.
fn test_env(vars: &[(&str, &str)]) -> Env {
    Env {
        getenv: env(vars),
        read_file: Arc::new(|n: &str| Err(format!("open {n}: no such file or directory"))),
        run_gh: None,
        run_gh_keyring: None,
        github_com_api_url: "https://api.github.invalid".into(),
        registry: Default::default(),
        owner_lookup_host: String::new(),
    }
}

#[test]
fn new_default_client_does_not_send_the_token_to_a_host_the_repository_chose() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r", r#"{"default_branch":"main"}"#);
    let (ns, notify) = collector();
    let mk = |trusted: bool| {
        let cache = f.tempdir();
        let e = test_env(&[("GITHUB_TOKEN", SECRET_TOKEN), ("XDG_CACHE_HOME", &cache)]);
        let mut opts =
            DefaultClientOptions { options_trusted: trusted, notify: Some(notify.clone()), ..Default::default() };
        opts.options.api_url = f.url.clone();
        new_default_client_in(opts, &e).unwrap().0
    };
    mk(false).repository(&Ctx::new(), "o", "r").unwrap();
    for a in f.auth() {
        assert!(a.is_empty(), "the token went to a host the repository chose: {a:?}");
    }
    assert!(ns.lock().unwrap().join("\n").contains("config file of the repository"), "the user should be told why");
    f.clear_auth();
    mk(true).repository(&Ctx::new(), "o", "r").unwrap();
    let auth = f.auth();
    assert!(!auth.is_empty() && auth[0] == format!("Bearer {SECRET_TOKEN}"), "a trusted host gets the token: {auth:?}");
}

#[test]
fn forbidden_for_the_token_is_retried_without_it() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/pub", |r| {
        if !r.header("Authorization").is_empty() {
            return Resp::with(403, r#"{"message":"Resource not accessible by personal access token"}"#);
        }
        ok_repo()
    });
    f.handle("/repos/o/blocked", |_| Resp::with(403, r#"{"message":"Repository access blocked"}"#));
    let c = f.client(HttpGitHubOptions { token: SECRET_TOKEN.into(), ..o() });
    let ctx = Ctx::new();
    assert_eq!(c.repository(&ctx, "o", "pub").unwrap().default_branch, "main");
    assert!(!c.current_token().is_empty(), "the token is kept for other requests");
    let e = c.repository(&ctx, "o", "blocked").unwrap_err();
    assert_eq!(e.status_code(), Some(403), "a repository which is blocked for everyone stays a 403: {e}");
}

#[test]
fn gh_hostname_of_the_api_host() {
    for (api, want) in [
        ("api.github.com", "github.com"),
        ("api.acme.ghe.com", "acme.ghe.com"),
        ("ghe.example.com", "ghe.example.com"),
        ("api.example.com", "api.example.com"),
        ("127.0.0.1:8080", "127.0.0.1:8080"),
    ] {
        assert_eq!(gh_hostname(api), want, "{api}");
    }
}

/// GraphQL requests wait for a rate limit and retry a server error like the REST requests do.
#[test]
fn graphql_retries_and_waits_like_rest() {
    let sha = "a".repeat(40);
    let body = r#"{"data":{"repository":{"refs":{"pageInfo":{"hasNextPage":false,"endCursor":""},"nodes":[{"name":"b","compare":{"status":"DIVERGED"}}]}}}}"#;
    type First = fn() -> Resp;
    let firsts: [(&str, First); 2] =
        [("server error", || Resp::status(502)), ("rate limit", || limit_exceeded(Duration::from_secs(5)))];
    for (name, first) in firsts {
        let f = FakeGitHub::new();
        let n = Arc::new(AtomicI32::new(0));
        let n2 = n.clone();
        f.handle("/graphql", move |_| if n2.fetch_add(1, Ordering::SeqCst) == 0 { first() } else { Resp::ok(body) });
        let r = f.client(HttpGitHubOptions { token: "tok".into(), ..o() }).commit_on_any_branch(
            &Ctx::new(),
            "o",
            "r",
            &sha,
            10,
        );
        assert!(r.as_ref().is_ok_and(|s| s.complete) && n.load(Ordering::SeqCst) == 2, "{name}: {r:?} after {n:?}");
        assert_eq!(f.slept_for().len(), 1, "{name}: want one wait");
    }
}

/// The anonymous request that asks again after a refused token has a rate limit of its own: it must not make the
/// client think that the token is limited.
#[test]
fn anonymous_probe_does_not_poison_the_rate_limit() {
    let f = FakeGitHub::new();
    f.handle("/repos/o/private", |r| {
        let mut resp = Resp::with(403, r#"{"message":"Resource not accessible by personal access token"}"#);
        if r.header("Authorization").is_empty() {
            resp = resp.header("X-RateLimit-Remaining", "0").header("X-RateLimit-Reset", unix_in(HOUR));
        }
        resp
    });
    f.handle("/repos/o/public", |_| ok_repo());
    let c = f.client(HttpGitHubOptions { token: SECRET_TOKEN.into(), ..o() });
    let ctx = Ctx::new();
    assert!(c.repository(&ctx, "o", "private").is_err(), "the private repository is refused");
    c.repository(&ctx, "o", "public").expect("the token still has quota");
}
