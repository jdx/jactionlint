//! online.go: how the linter reaches GitHub. The session is created when the first file which needs it is checked
//! and is shared by all files, so that the answers about a repository are asked for once per run. The online options
//! of that first file's configuration, over those of [`LinterOptions`], apply to the whole run.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
#[cfg(feature = "http")]
use std::time::Duration;

use jactionlint_config::Config;
use jactionlint_config::online::{OnlineMode, OnlineOptions};
use jactionlint_github::session::SessionOptions;
use jactionlint_github::{Ctx, GitHubClient, OnlineSession};

use super::{Cfg, LintError, Linter, LinterOptions};
use crate::format::json::{Encoding, Json, Object, encode, sorted_map};

/// `defaultOnlineCacheTTL`: one hour.
pub const DEFAULT_ONLINE_CACHE_TTL_NANOS: i64 = 3600 * 1_000_000_000;

/// `onlineSettings`.
#[derive(Default)]
pub(crate) struct OnlineSettings {
    pub(crate) enabled: bool,
    /// `--no-online`: the configuration cannot turn the online checks on.
    pub(crate) off: bool,
    client: Option<Arc<dyn GitHubClient>>,
    /// `OnlineCacheTTL` in nanoseconds: 0 is the default, a negative value revalidates every answer.
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    ttl: i64,
    ctx: Ctx,
    /// The command line, which wins over the configuration.
    opts: OnlineOptions,
    sess: OnceLock<Result<Arc<OnlineSession>, String>>,
    mode: OnceLock<OnlineMode>,
}

impl OnlineSettings {
    pub(crate) fn new(opts: &LinterOptions) -> OnlineSettings {
        OnlineSettings {
            enabled: !opts.online_off && (opts.online || opts.online_options.mode != OnlineMode::Default),
            off: opts.online_off,
            client: opts.github_client.clone(),
            ttl: opts.online_cache_ttl,
            ctx: opts.online_ctx.clone().unwrap_or_default(),
            opts: opts.online_options.clone(),
            sess: OnceLock::new(),
            mode: OnceLock::new(),
        }
    }

    /// `enabledBy`: the configuration turns the online checks on: "online: true", or a "mode" in "online-options". An
    /// explicit "online: false" wins over the mode.
    pub(crate) fn enabled_by(&self, cfg: Option<&Config>) -> bool {
        let Some(cfg) = cfg else { return false };
        if self.off || (cfg.has_key("online") && !cfg.online) {
            return false;
        }
        cfg.online || cfg.online_options.mode != OnlineMode::Default
    }

    fn mode(&self) -> OnlineMode {
        self.mode.get().copied().unwrap_or_default()
    }
}

/// `OnlineCoverage`: how complete the online checks of a run were.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OnlineCoverage {
    /// "complete" or "incomplete" ("disabled" in the report when the checks were off).
    pub status: String,
    pub mode: String,
    pub skipped_lookups: usize,
    pub excluded_repositories: usize,
    pub evidence: String,
    pub skipped_by: BTreeMap<String, usize>,
    pub answers: Option<jactionlint_github::client::OnlineAnswers>,
}

impl OnlineCoverage {
    /// The JSON of v2, in the order of the fields of the struct.
    pub fn to_json(&self) -> Json {
        let mut o = Object::new()
            .field("status", self.status.as_str())
            .field_unless(self.mode.is_empty(), "mode", self.mode.as_str())
            .field("skippedLookups", self.skipped_lookups)
            .field("excludedRepositories", self.excluded_repositories)
            .field_unless(self.evidence.is_empty(), "evidence", self.evidence.as_str());
        if !self.skipped_by.is_empty() {
            o = o.field("skippedBy", sorted_map(self.skipped_by.iter().map(|(k, v)| (k.as_str(), *v))));
        }
        if let Some(a) = &self.answers {
            let ans = Object::new()
                .field("network", a.network)
                .field("cache", a.cache)
                .field("stale", a.stale)
                .field_unless(a.immutable == 0, "immutable", a.immutable)
                .field_unless(a.oldest_fetched.is_empty(), "oldestFetched", a.oldest_fetched.as_str())
                .field_unless(a.cache_ttl_seconds == 0, "cacheTtlSeconds", a.cache_ttl_seconds);
            o = o.field("answers", ans.build());
        }
        o.build()
    }
}

impl Linter {
    /// `onlineOn`: whether the online checks run for a file linted with the configuration.
    pub(crate) fn online_on(&self, cfg: &Cfg) -> bool {
        self.online.enabled || self.online.enabled_by(cfg.as_deref())
    }

    /// `onlineSession`: the session of the online rules, or `None` when the online checks are off for the
    /// configuration. The error says the checks were asked for in a build that cannot make them.
    pub(crate) fn online_session(&self, cfg: &Cfg) -> Result<Option<Arc<OnlineSession>>, String> {
        let o = &self.online;
        if !o.enabled && !o.enabled_by(cfg.as_deref()) {
            return Ok(None);
        }
        let r = o.sess.get_or_init(|| {
            let cfg_opts = cfg.as_ref().map(|c| c.online_options.clone()).unwrap_or_default();
            let eff = cfg_opts.overlay(&o.opts);
            let _ = o.mode.set(eff.mode);
            let (client, images) = match &o.client {
                Some(c) => (c.clone(), None),
                // The playground (crates/jactionlint-wasm) is built without the HTTP client, as github_http_js.go
                #[cfg(not(feature = "http"))]
                None => {
                    return Err(format!(
                        "\"online: true\" in the configuration cannot be used: {}",
                        jactionlint_github::Sentinel::OnlineUnsupported.text()
                    ));
                }
                #[cfg(feature = "http")]
                None => {
                    let ttl = if let Some(t) = o.opts.cache_ttl {
                        t
                    } else if o.ttl > 0 {
                        o.ttl
                    } else if o.ttl < 0 {
                        0
                    } else if let Some(t) = cfg_opts.cache_ttl {
                        t
                    } else {
                        DEFAULT_ONLINE_CACHE_TTL_NANOS
                    };
                    // A host named on the command line, in the environment or by a config of the user is the user's
                    // choice. The config file of a repository is not: it gets no token.
                    let trusted = !o.opts.api_url.is_empty()
                        || eff.api_url.is_empty()
                        || cfg.as_ref().is_some_and(|c| c.user_owned());
                    let warn = self.online_notify("warning:");
                    let note = self.online_notify("note:");
                    let dopts = jactionlint_github::http::DefaultClientOptions {
                        options: eff.clone(),
                        options_trusted: trusted,
                        ttl: Duration::from_nanos(ttl.max(0) as u64),
                        notify: Some(warn),
                        note: Some(note),
                        debug: self.debug_notify(),
                        verbose: self.verbose_notify(),
                        ctx: o.ctx.clone(),
                        version: crate::VERSION.to_string(),
                    };
                    jactionlint_github::http::new_default_client(dopts)?
                }
            };
            let sess = OnlineSession::new(
                client,
                SessionOptions {
                    ctx: o.ctx.clone(),
                    warn: Some(self.online_notify("warning:")),
                    detail: self.verbose_notify(),
                    allow: eff.allow.clone().unwrap_or_default(),
                    deny: eff.deny.clone().unwrap_or_default(),
                    images,
                    offline: eff.mode.offline(),
                },
            );
            Ok(Arc::new(sess))
        });
        r.clone().map(Some)
    }

    /// The session when it was created, `None` before any file needed it or when the checks are off.
    pub(crate) fn online_session_created(&self) -> Option<Arc<OnlineSession>> {
        self.online.sess.get().and_then(|r| r.as_ref().ok().cloned())
    }

    /// `reportOnline` as a callback: tells the user something about the online checks once per run.
    fn online_notify(&self, prefix: &'static str) -> jactionlint_github::session::Notify {
        let notes = self.notes.clone();
        let structured = self.printer.structured();
        let out = self.log_out.clone();
        Arc::new(move |msg: &str| {
            {
                let mut n = notes.lock().unwrap();
                if n.iter().any(|x| x == msg) {
                    return;
                }
                n.push(msg.to_string());
            }
            if !structured {
                out.write_str(&format!("{prefix} {msg}\n"));
            }
        })
    }

    /// `logf` as a callback: a line of the verbose log.
    fn verbose_notify(&self) -> Option<jactionlint_github::session::Notify> {
        if self.log_level < super::LogLevel::Verbose {
            return None;
        }
        let out = self.log_out.clone();
        Some(Arc::new(move |msg: &str| out.write_str(&format!("verbose: {msg}\n"))))
    }

    /// `debug` as a callback.
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    fn debug_notify(&self) -> Option<jactionlint_github::session::Notify> {
        if self.log_level < super::LogLevel::Debug {
            return None;
        }
        let out = self.log_out.clone();
        Some(Arc::new(move |msg: &str| out.write_str(&format!("[Linter] {msg}\n"))))
    }

    /// `OnlineSkipped`: how many lookups of the online checks were skipped because they failed.
    pub fn online_skipped(&self) -> usize {
        self.online_session_created().map_or(0, |s| s.skipped_lookups())
    }

    /// `OnlineCoverage`: the coverage of the online checks, `None` when they were not turned on.
    pub fn online_coverage(&self) -> Option<OnlineCoverage> {
        let Some(sess) = self.online_session_created() else {
            if self.online.enabled {
                // nothing needed a lookup
                return Some(OnlineCoverage { status: "complete".into(), mode: "online".into(), ..Default::default() });
            }
            return None;
        };
        let mode = self.online.mode();
        let mut c = OnlineCoverage {
            status: "complete".into(),
            mode: if mode.as_str().is_empty() { "online".into() } else { mode.as_str().into() },
            skipped_lookups: sess.skipped_lookups(),
            excluded_repositories: sess.excluded_repos(),
            evidence: if mode.offline() { "cache".into() } else { "network".into() },
            ..Default::default()
        };
        if c.skipped_lookups > 0 {
            c.status = "incomplete".into();
            c.skipped_by = sess.skipped_by_kind();
        }
        if sess.client().supports(jactionlint_github::Capability::AnswerStats) {
            c.answers = Some(sess.client().answer_stats());
        }
        Some(c)
    }

    /// `writeOnlineReport`: the `OnlineReport` of the run (`--online-report`). It never changes the findings or the
    /// exit status.
    pub fn write_online_report(&self, path: &str) -> Result<(), LintError> {
        let c = self.online_coverage().unwrap_or(OnlineCoverage { status: "disabled".into(), ..Default::default() });
        let Json::Object(fields) = c.to_json() else { unreachable!("the coverage is an object") };
        let mut all = vec![("version".to_string(), Json::Int(1))];
        all.extend(fields);
        let s = encode(&Json::Object(all), Encoding { escape_html: true, indent: true });
        std::fs::write(path, s)
            .map_err(|e| LintError::new(format!("open {path}: {}", jactionlint_config::gopath::errno_text(&e))))
    }

    /// `OnlineFailed`: the run was asked to fail (the "strict" online mode) and a lookup was skipped.
    pub fn online_failed(&self) -> bool {
        self.online.mode().strict() && self.online_skipped() > 0
    }
}
