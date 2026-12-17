//! The "online-options" mapping of the configuration (the configuration part of online_options.go). The clients
//! which use them come with the online checks.

use jactionlint_core::gofmt::go_quote;
use jactionlint_yaml::Node;

use crate::construct::Ctor;

/// `OnlineMode`: how the online checks use the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnlineMode {
    /// Ask GitHub, use the cache while it is fresh.
    #[default]
    Default,
    /// Never use the network: answer from the disk cache.
    Cache,
    /// Fail (exit status 3) when a lookup is skipped.
    Strict,
    CacheStrict,
}

impl OnlineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            OnlineMode::Default => "",
            OnlineMode::Cache => "cache",
            OnlineMode::Strict => "strict",
            OnlineMode::CacheStrict => "cache,strict",
        }
    }

    pub fn offline(self) -> bool {
        matches!(self, OnlineMode::Cache | OnlineMode::CacheStrict)
    }

    pub fn strict(self) -> bool {
        matches!(self, OnlineMode::Strict | OnlineMode::CacheStrict)
    }

    /// `ParseOnlineMode`: words separated by `,`, `+` or spaces, of "true", "on", "1", "cache" and "strict".
    pub fn parse(s: &str) -> Result<OnlineMode, String> {
        let (mut cache, mut strict) = (false, false);
        for w in s.to_lowercase().split([',', '+', ' ']).filter(|w| !w.is_empty()) {
            match w {
                "true" | "on" | "1" => {}
                "cache" => cache = true,
                "strict" => strict = true,
                _ => {
                    return Err(format!(
                        "invalid online mode {}. available values are \"true\", \"cache\", \"strict\" and \"cache,strict\"",
                        go_quote(s)
                    ));
                }
            }
        }
        Ok(match (cache, strict) {
            (true, true) => OnlineMode::CacheStrict,
            (true, false) => OnlineMode::Cache,
            (false, true) => OnlineMode::Strict,
            _ => OnlineMode::Default,
        })
    }
}

pub const DEFAULT_ONLINE_RETRIES: i64 = 2;
pub const DEFAULT_ONLINE_IN_FLIGHT: i64 = 6;
pub const MAX_ONLINE_IN_FLIGHT: i64 = 32;
pub const MAX_ONLINE_RETRIES: i64 = 10;

/// The "online-options" mapping (`OnlineOptions`). Durations are in nanoseconds, like `time.Duration`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OnlineOptions {
    /// The mode as written. It is checked by [`OnlineOptions::validate`].
    pub mode_raw: String,
    pub mode: OnlineMode,
    /// Whether the mode was given explicitly (by a flag), which an empty mode of an overlay does not undo.
    pub mode_set: bool,
    pub api_url: String,
    pub token_env: String,
    pub token_file: String,
    pub allow: Option<Vec<String>>,
    pub deny: Option<Vec<String>>,
    pub cache_ttl: Option<i64>,
    pub max_rate_limit_wait: Option<i64>,
    pub retries: Option<i64>,
    pub concurrency: i64,
    pub gh_cli: Option<bool>,
    pub github_com_fallback: Option<bool>,
    pub github_com_token_env: String,
    pub github_com_token_file: String,
}

pub(crate) const ONLINE_OPTIONS_KEYS: &[&str] = &[
    "mode",
    "api-url",
    "token-env",
    "token-file",
    "allow",
    "deny",
    "cache-ttl",
    "max-rate-limit-wait",
    "retries",
    "concurrency",
    "gh-cli",
    "github-com-fallback",
    "github-com-token-env",
    "github-com-token-file",
];

impl OnlineOptions {
    /// Decodes the mapping as yaml.v4 decodes it into the struct.
    pub(crate) fn decode(c: &mut Ctor, n: &Node, into: &mut OnlineOptions) {
        let Some(pairs) = c.mapping(n, "jactionlint.OnlineOptions") else { return };
        for (k, v) in pairs {
            let Some(key) = c.key(k) else { continue };
            match key.as_str() {
                "mode" => {
                    if let Some(s) = c.string(v, "jactionlint.OnlineMode") {
                        into.mode_raw = s;
                    }
                }
                "api-url" => set(&mut into.api_url, c.string(v, "string")),
                "token-env" => set(&mut into.token_env, c.string(v, "string")),
                "token-file" => set(&mut into.token_file, c.string(v, "string")),
                "allow" => into.allow = c.strings(v),
                "deny" => into.deny = c.strings(v),
                "cache-ttl" => into.cache_ttl = c.duration(v).or(if v.is_null() { None } else { Some(0) }),
                "max-rate-limit-wait" => {
                    into.max_rate_limit_wait = c.duration(v).or(if v.is_null() { None } else { Some(0) })
                }
                "retries" => into.retries = c.int(v).or(if v.is_null() { None } else { Some(0) }),
                "concurrency" => {
                    if let Some(i) = c.int(v) {
                        into.concurrency = i;
                    }
                }
                "gh-cli" => into.gh_cli = c.bool(v).or(if v.is_null() { None } else { Some(false) }),
                "github-com-fallback" => {
                    into.github_com_fallback = c.bool(v).or(if v.is_null() { None } else { Some(false) })
                }
                "github-com-token-env" => set(&mut into.github_com_token_env, c.string(v, "string")),
                "github-com-token-file" => set(&mut into.github_com_token_file, c.string(v, "string")),
                _ => {}
            }
        }
    }

    /// `validate`. It also sets the mode from the text of "mode".
    pub fn validate(&mut self) -> Result<(), String> {
        let m = OnlineMode::parse(&self.mode_raw)?;
        if m.as_str() != self.mode_raw {
            return Err(format!(
                "invalid online mode {}. available values are \"cache\", \"strict\" and \"cache,strict\"",
                go_quote(&self.mode_raw)
            ));
        }
        self.mode = m;
        if !self.api_url.is_empty() {
            parse_api_url(&self.api_url)?;
        }
        for (key, pats) in [("allow", &self.allow), ("deny", &self.deny)] {
            for p in pats.iter().flatten() {
                validate_repo_pattern(p)
                    .map_err(|e| format!("invalid pattern {} in \"online-options.{key}\": {e}", go_quote(p)))?;
            }
        }
        if self.cache_ttl.is_some_and(|d| d < 0) {
            return Err("\"online-options.cache-ttl\" must not be negative".to_string());
        }
        if self.max_rate_limit_wait.is_some_and(|d| d < 0) {
            return Err("\"online-options.max-rate-limit-wait\" must not be negative".to_string());
        }
        if self.retries.is_some_and(|r| !(0..=MAX_ONLINE_RETRIES).contains(&r)) {
            return Err(format!("\"online-options.retries\" must be between 0 and {MAX_ONLINE_RETRIES}"));
        }
        if !(0..=MAX_ONLINE_IN_FLIGHT).contains(&self.concurrency) {
            return Err(format!(
                "\"online-options.concurrency\" must be 0 (the default) or between 1 and {MAX_ONLINE_IN_FLIGHT}"
            ));
        }
        Ok(())
    }

    /// `overlay`: the options of `over` which are set, on top of these.
    pub fn overlay(&self, over: &OnlineOptions) -> OnlineOptions {
        let mut o = self.clone();
        if over.mode != OnlineMode::Default || over.mode_set {
            o.mode = over.mode;
            o.mode_raw = over.mode_raw.clone();
            o.mode_set = o.mode_set || over.mode_set;
        }
        macro_rules! take_str {
            ($($f:ident),*) => {$(if !over.$f.is_empty() { o.$f = over.$f.clone(); })*};
        }
        take_str!(api_url, token_env, token_file, github_com_token_env, github_com_token_file);
        macro_rules! take_opt {
            ($($f:ident),*) => {$(if over.$f.is_some() { o.$f = over.$f.clone(); })*};
        }
        take_opt!(allow, deny, cache_ttl, max_rate_limit_wait, retries, gh_cli, github_com_fallback);
        if over.concurrency != 0 {
            o.concurrency = over.concurrency;
        }
        o
    }
}

fn set(dst: &mut String, v: Option<String>) {
    if let Some(v) = v {
        *dst = v;
    }
}

/// The checks of `parseAPIURL`: an http or https URL with a host and no credentials.
pub fn parse_api_url(s: &str) -> Result<String, String> {
    let s = s.trim().trim_end_matches('/');
    let invalid = || "invalid GitHub API URL: it must be like https://api.github.com".to_string();
    let Some((scheme, rest)) = s.split_once("://") else { return Err(invalid()) };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(invalid());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.rsplit_once('@') {
        Some((_, h)) => h,
        None => authority,
    };
    if host.is_empty() || authority.contains(char::is_whitespace) {
        return Err(invalid());
    }
    if authority.contains('@') {
        return Err("invalid GitHub API URL: it must not contain credentials".to_string());
    }
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    Ok(format!("{scheme}://{}", &rest[..end]))
}

/// `validateRepoPattern`: `owner/repo` with `*` as the only wildcard.
pub fn validate_repo_pattern(p: &str) -> Result<(), String> {
    if p.matches('/').count() != 1 || p.starts_with('/') || p.ends_with('/') {
        return Err("it must be like \"owner/repo\", \"owner/*\" or \"*/repo\"".to_string());
    }
    if p.contains(['?', '[', ']', '\\']) {
        return Err("only \"*\" is a wildcard".to_string());
    }
    Ok(())
}

/// `matchRepoPattern`: whether the `owner/repo` matches the pattern, without regard to case.
pub fn match_repo_pattern(pat: &str, slug: &str) -> bool {
    let (pat, slug) = (pat.to_lowercase(), slug.to_lowercase());
    let (Some((po, pr)), Some((so, sr))) = (pat.split_once('/'), slug.split_once('/')) else { return false };
    if sr.contains('/') {
        return false;
    }
    crate::uses::wildcard_match(po, so) && crate::uses::wildcard_match(pr, sr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(OnlineMode::parse("cache+strict"), Ok(OnlineMode::CacheStrict));
        assert_eq!(OnlineMode::parse("TRUE"), Ok(OnlineMode::Default));
        assert!(OnlineMode::parse("x").is_err());
    }

    #[test]
    fn api_urls() {
        assert!(parse_api_url("https://ghe.example.com/api/v3/").is_ok());
        assert!(parse_api_url("ftp://x").is_err());
        assert_eq!(
            parse_api_url("https://u:p@x").unwrap_err(),
            "invalid GitHub API URL: it must not contain credentials"
        );
        assert!(match_repo_pattern("Owner/*", "owner/repo"));
        assert!(!match_repo_pattern("owner/*", "other/repo"));
    }
}
