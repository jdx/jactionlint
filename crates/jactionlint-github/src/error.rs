//! The errors of the GitHub clients and of the online session.
//!
//! v2 wraps errors with `fmt.Errorf("...: %w", err)` and tells them apart with `errors.Is` (the sentinels such as
//! `ErrGitHubNotFound`) and `errors.As` (the structs such as `GitHubStatusError`). A [`GhError`] keeps the text of the
//! whole chain, which is what v2 prints, and the causes found along it, which is what `errors.Is` and `errors.As`
//! look at: [`GhError::wrap`] is `%w`.

use std::fmt;
use std::time::SystemTime;

/// The sentinel errors of v2 that callers test with `errors.Is`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sentinel {
    /// `ErrGitHubNotFound`: "not found on GitHub".
    NotFound,
    /// `ErrGitHubRateLimited`: "GitHub API rate limit exceeded".
    RateLimited,
    /// `ErrGitHubNotCached`: "not in the cache of GitHub answers".
    NotCached,
    /// `ErrGitHubBranchScanUnavailable`: "branch scan unavailable".
    BranchScanUnavailable,
    /// `ErrGitHubListTruncated`: "the list has more pages than are read".
    ListTruncated,
    /// `errAdvisoryListUnavailable`.
    AdvisoryListUnavailable,
    /// `errOnlineExcluded`: "excluded by the online allow or deny list".
    Excluded,
    /// `errOnlineNoFiles`: "the GitHub client cannot read files".
    NoFiles,
    /// `errNoOwnerLookup`.
    NoOwnerLookup,
    /// `errInvalidGitHubName`: a name which the HTTP client refuses to put in a request.
    InvalidGitHubName,
    /// `errInvalidOwnerName`.
    InvalidOwnerName,
    /// `errNoEnvironmentLookup`.
    NoEnvironmentLookup,
    /// `errInvalidEnvironmentName`.
    InvalidEnvironmentName,
    /// `errNoReleaseLookup`.
    NoReleaseLookup,
    /// `errInvalidReleaseName`.
    InvalidReleaseName,
    /// `errReleaseDatesUnsupported`.
    ReleaseDatesUnsupported,
    /// `errNoRunsLookup`.
    NoRunsLookup,
    /// `ErrImageNotFound`: "image not found in the registry".
    ImageNotFound,
    /// `errImagesOffline`.
    ImagesOffline,
    /// `errImagesUnsupported`.
    ImagesUnsupported,
    /// `errRegistryRateLimited`: "rate limit of the registry reached".
    RegistryRateLimited,
    /// `errOnlineUnsupported`: the build has no HTTP client (the WebAssembly playground).
    OnlineUnsupported,
    /// `context.Canceled`: "context canceled".
    Canceled,
    /// `context.DeadlineExceeded`: "context deadline exceeded".
    DeadlineExceeded,
}

impl Sentinel {
    /// The text of the Go error.
    pub fn text(self) -> &'static str {
        match self {
            Sentinel::NotFound => "not found on GitHub",
            Sentinel::RateLimited => "GitHub API rate limit exceeded",
            Sentinel::NotCached => "not in the cache of GitHub answers",
            Sentinel::BranchScanUnavailable => "branch scan unavailable",
            Sentinel::ListTruncated => "the list has more pages than are read",
            Sentinel::AdvisoryListUnavailable => "the client cannot list the advisories of the actions",
            Sentinel::Excluded => "excluded by the online allow or deny list",
            Sentinel::NoFiles => "the GitHub client cannot read files",
            Sentinel::NoOwnerLookup => "the GitHub client cannot look up owners",
            Sentinel::InvalidGitHubName => "not a valid GitHub name",
            Sentinel::InvalidOwnerName => "not a valid GitHub user or organization name",
            Sentinel::NoEnvironmentLookup => "the GitHub client cannot look up environments",
            Sentinel::InvalidEnvironmentName => "not a valid environment name",
            Sentinel::NoReleaseLookup => "the GitHub client cannot look up releases",
            Sentinel::InvalidReleaseName => "not a tag name that can be looked up",
            Sentinel::ReleaseDatesUnsupported => "the GitHub client cannot look up the date of a release",
            Sentinel::NoRunsLookup => "the GitHub client cannot look up workflow runs",
            Sentinel::ImageNotFound => "image not found in the registry",
            Sentinel::ImagesOffline => "an image is not looked up in the cache mode, which never uses the network",
            Sentinel::ImagesUnsupported => "the online client cannot look up the digest of an image",
            Sentinel::RegistryRateLimited => "rate limit of the registry reached",
            Sentinel::OnlineUnsupported => {
                "online checks need network access to the GitHub API, which is not available in the WebAssembly build (the playground)"
            }
            Sentinel::Canceled => "context canceled",
            Sentinel::DeadlineExceeded => "context deadline exceeded",
        }
    }
}

/// `GitHubRateLimitError`: the API refused a request because of its rate limit. Its text is made by
/// [`RateLimitError::text`], which needs the clock; the error keeps the text it had when it was made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateLimitError {
    /// When the limit resets, `None` when unknown.
    pub reset: Option<SystemTime>,
    /// Whether the request carried a token.
    pub authenticated: bool,
    /// Where to set the token which raises the limit when it is not GITHUB_TOKEN or GH_TOKEN.
    pub token_hint: String,
}

/// The kind of a failure of the network (`net.Error`), which `classifyFailure` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetFailure {
    /// The request timed out.
    Timeout,
    /// The host does not resolve (`*net.DNSError`).
    Dns,
    /// The connection was refused (`ECONNREFUSED`).
    Refused,
    /// Any other failure of the network: a reset, a dropped connection.
    Other,
}

/// What `errors.As` finds in the chain of an error.
#[derive(Clone, Debug, PartialEq)]
pub enum Cause {
    /// A sentinel, for `errors.Is`.
    Is(Sentinel),
    /// `*GitHubRateLimitError`.
    RateLimit(RateLimitError),
    /// `*GitHubStatusError`: the API answered with a failure status which is neither "not found" nor "rate limited".
    Status { status: u16, message: String },
    /// `*registryStatusError`.
    RegistryStatus { token: bool, registry: String, status: u16, message: String },
    /// A `net.Error`.
    Net(NetFailure),
    /// `*hostScopedError`: the failure of one of the two hosts of the fallback to github.com.
    HostScoped(String),
}

/// An error of a GitHub client or of the online session: the text v2 prints and the causes in its chain.
#[derive(Clone, Debug, PartialEq)]
pub struct GhError {
    text: String,
    causes: Vec<Cause>,
}

impl GhError {
    /// An error with a text and no cause (`errors.New`, `fmt.Errorf` without `%w`).
    pub fn msg(text: impl Into<String>) -> GhError {
        GhError { text: text.into(), causes: Vec::new() }
    }

    /// The sentinel itself (`return ErrGitHubNotFound`).
    pub fn sentinel(s: Sentinel) -> GhError {
        GhError { text: s.text().to_string(), causes: vec![Cause::Is(s)] }
    }

    /// `fmt.Errorf("<prefix>: %w", sentinel)`.
    pub fn with(prefix: impl AsRef<str>, s: Sentinel) -> GhError {
        GhError::sentinel(s).wrap(prefix)
    }

    /// An error of a cause, with its text.
    pub fn of(text: impl Into<String>, cause: Cause) -> GhError {
        let mut e = GhError { text: text.into(), causes: vec![cause.clone()] };
        if let Cause::RateLimit(_) = cause {
            e.causes.push(Cause::Is(Sentinel::RateLimited));
        }
        e
    }

    /// `*GitHubStatusError`.
    pub fn status(status: u16, message: impl Into<String>) -> GhError {
        let message = message.into();
        let text = if message.is_empty() {
            format!("GitHub API returned status {status}")
        } else {
            format!("GitHub API returned status {status}: {message}")
        };
        GhError::of(text, Cause::Status { status, message })
    }

    /// `*GitHubRateLimitError`, with its text at the time `now`.
    pub fn rate_limit(e: RateLimitError, text: impl Into<String>) -> GhError {
        GhError::of(text, Cause::RateLimit(e))
    }

    /// `fmt.Errorf("<prefix>: %w", e)`: the same causes, with the prefix in the text.
    pub fn wrap(mut self, prefix: impl AsRef<str>) -> GhError {
        self.text = format!("{}: {}", prefix.as_ref(), self.text);
        self
    }

    /// Adds a cause to the chain without changing the text, as a wrapper struct whose `Error` is the inner text
    /// (`hostScopedError`, `redactedError`).
    pub fn with_cause(mut self, c: Cause) -> GhError {
        self.causes.push(c);
        self
    }

    /// Replaces the text, keeping the causes (a wrapper whose `Error()` says something else).
    pub fn with_text(mut self, text: impl Into<String>) -> GhError {
        self.text = text.into();
        self
    }

    /// The text of the error, `err.Error()`.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The causes in the chain.
    pub fn causes(&self) -> &[Cause] {
        &self.causes
    }

    /// `errors.Is(err, sentinel)`.
    pub fn is(&self, s: Sentinel) -> bool {
        self.causes.contains(&Cause::Is(s))
    }

    /// `errors.As(err, &*GitHubRateLimitError)`.
    pub fn rate_limit_error(&self) -> Option<&RateLimitError> {
        self.causes.iter().find_map(|c| match c {
            Cause::RateLimit(r) => Some(r),
            _ => None,
        })
    }

    /// `errors.As(err, &*GitHubStatusError)`: the status.
    pub fn status_code(&self) -> Option<u16> {
        self.causes.iter().find_map(|c| match c {
            Cause::Status { status, .. } => Some(*status),
            _ => None,
        })
    }

    /// `errors.As(err, &*registryStatusError)`: the status.
    pub fn registry_status(&self) -> Option<u16> {
        self.causes.iter().find_map(|c| match c {
            Cause::RegistryStatus { status, .. } => Some(*status),
            _ => None,
        })
    }

    /// `errors.As(err, &net.Error)`.
    pub fn net_failure(&self) -> Option<NetFailure> {
        self.causes.iter().find_map(|c| match c {
            Cause::Net(n) => Some(*n),
            _ => None,
        })
    }

    /// `hostOf`: the host whose failure the error is, or "" for a failure of the whole session.
    pub fn host(&self) -> &str {
        self.causes
            .iter()
            .find_map(|c| match c {
                Cause::HostScoped(h) => Some(h.as_str()),
                _ => None,
            })
            .unwrap_or("")
    }

    /// `isNotFound`.
    pub fn is_not_found(&self) -> bool {
        self.is(Sentinel::NotFound)
    }
}

impl fmt::Display for GhError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for GhError {}

/// The result of a lookup.
pub type GhResult<T> = Result<T, GhError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_keeps_the_causes() {
        let e = GhError::with("o/r", Sentinel::NotFound).wrap("could not look up o/r");
        assert_eq!(e.text(), "could not look up o/r: o/r: not found on GitHub");
        assert!(e.is(Sentinel::NotFound));
        assert!(!e.is(Sentinel::RateLimited));
        let s = GhError::status(502, "");
        assert_eq!(s.to_string(), "GitHub API returned status 502");
        assert_eq!(s.status_code(), Some(502));
        let h = s.with_cause(Cause::HostScoped("api.github.com".into()));
        assert_eq!(h.host(), "api.github.com");
        assert_eq!(h.to_string(), "GitHub API returned status 502");
    }
}
