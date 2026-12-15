//! The port of rule_download_util.go: the helpers which the download and credential rules (unverified-download,
//! insecure-ssh-keyscan, insecure-url-scheme, checkout-static-credentials) share.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_workflow::ast::{ExecRun, Job, Workflow, go_space};

use crate::rule::RuleEnv;
use crate::support::run_context::{AnalyzedRun, analyze_script};

/// `env.config.RuleEnabled(id)` of a factory: without a configuration, the rule runs as with the default one.
pub(crate) fn rule_enabled(env: &RuleEnv<'_>, id: &str) -> bool {
    match &env.config {
        Some(c) => c.rule_enabled(id),
        None => Config::default().rule_enabled(id),
    }
}

/// `shellScope`: tracks the shell that a `run:` step uses, so that a rule analyzes only the scripts that are written
/// for bash or sh. The default shell of Windows runners is pwsh, and the analyzer does not understand it, so such
/// scripts are skipped.
#[derive(Debug, Clone, Default)]
pub struct ShellScope {
    workflow_shell: String,
    job_shell: String,
    windows: bool,
}

impl ShellScope {
    pub fn enter_workflow(&mut self, w: &Workflow) {
        self.workflow_shell = w
            .defaults
            .as_ref()
            .and_then(|d| d.run.as_ref())
            .and_then(|r| r.shell.as_ref())
            .map(|s| s.value.clone())
            .unwrap_or_default();
    }

    pub fn enter_job(&mut self, j: &Job) {
        self.job_shell = j
            .defaults
            .as_ref()
            .and_then(|d| d.run.as_ref())
            .and_then(|r| r.shell.as_ref())
            .map(|s| s.value.clone())
            .unwrap_or_default();
        self.windows = false;
        if let Some(labels) = j.runs_on.as_ref().and_then(|r| r.labels.as_ref()) {
            for l in labels {
                let v = go_to_lower(&l.value);
                if v == "windows" || v.starts_with("windows-") {
                    self.windows = true;
                }
            }
        }
    }

    pub fn leave_job(&mut self) {
        self.job_shell.clear();
        self.windows = false;
    }

    /// `analyze`: the analyzed script of the step. `None` when the script is not written for bash or sh, or does not
    /// parse.
    pub fn analyze<'s>(&self, run: &'s ExecRun) -> Option<AnalyzedRun<'s>> {
        let r = run.run.as_ref()?;
        let shell = if let Some(s) = &run.shell {
            s.value.as_str()
        } else if !self.job_shell.is_empty() {
            &self.job_shell
        } else if !self.workflow_shell.is_empty() {
            &self.workflow_shell
        } else if self.windows {
            return None;
        } else {
            ""
        };
        if shell.contains("${{") {
            return None;
        }
        let script = analyze_script(r, shell).ok()?;
        Some(AnalyzedRun { script, run: r })
    }
}

/// `urlParts`: splits a URL which starts with a scheme. `None` when `v` is not such a URL. The host is lower case,
/// without the user information and the port, and empty when it is not known statically (it contains an expression
/// or a variable).
pub fn url_parts(v: &str) -> Option<(String, String)> {
    let i = v.find("://")?;
    if i == 0 {
        return None;
    }
    let mut scheme = go_to_lower(&v[..i]);
    // git+http and svn+http fetch over the scheme after the plus
    if let Some(j) = scheme.rfind('+') {
        scheme = scheme[j + 1..].to_string();
    }
    let mut rest = &v[i + 3..];
    if let Some(j) = rest.find(['/', '?', '#']) {
        rest = &rest[..j];
    }
    if let Some(j) = rest.rfind('@') {
        rest = &rest[j + 1..];
    }
    if rest.starts_with('[') {
        // IPv6
        if let Some(j) = rest.find(']') {
            rest = &rest[1..j];
        }
    } else if let Some(j) = rest.rfind(':') {
        rest = &rest[..j];
    }
    if rest.contains(['$', '{', '}', '`', '\\', '"', '\'', ' ']) {
        return Some((scheme, String::new()));
    }
    Some((scheme, go_to_lower(rest.strip_suffix('.').unwrap_or(rest))))
}

/// `netip.ParseAddr`: an IPv4 address in dotted decimal or an IPv6 address, which may have a zone.
fn parse_addr(s: &str) -> Option<IpAddr> {
    if s.contains(':') {
        let a = match s.split_once('%') {
            Some((_, "")) => return None,
            Some((a, _)) => a,
            None => s,
        };
        return a.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    if s.contains('.') {
        return s.parse::<Ipv4Addr>().ok().map(IpAddr::V4);
    }
    None
}

/// `IsLoopback() || IsPrivate() || IsLinkLocalUnicast() || IsUnspecified()` of `netip.Addr`; the first three look at
/// the IPv4 address of an IPv4-mapped IPv6 address.
fn is_local_addr(a: IpAddr) -> bool {
    if a.is_unspecified() {
        return true;
    }
    let a = match a {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(a, IpAddr::V4),
        _ => a,
    };
    match a {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 127
                || o[0] == 10
                || (o[0] == 172 && o[1] & 0xf0 == 16)
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6 == Ipv6Addr::LOCALHOST || s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfe80
        }
    }
}

/// `isLocalHost`: the host cannot be reached over the internet, so that a plain text protocol to it does not cross an
/// untrusted network: loopback and private addresses, `localhost`, the names of containers and services (a host
/// without a dot) and the reserved local domains.
pub fn is_local_host(host: &str) -> bool {
    if host.is_empty() {
        return true;
    }
    if let Some(a) = parse_addr(host) {
        return is_local_addr(a);
    }
    if !host.contains('.') {
        return true;
    }
    [".localhost", ".local", ".internal", ".svc", ".lan", ".test", ".home.arpa", ".invalid"]
        .iter()
        .any(|s| host.ends_with(s))
}

/// `matchesAllowedURL`: the URL is accepted by an entry of the "allow" option of a rule: an entry with "://" is a
/// prefix of the URL, any other entry is a host name.
pub fn matches_allowed_url(allow: &[String], url: &str) -> bool {
    let host = url_parts(url).map(|(_, h)| h).unwrap_or_default();
    for a in allow {
        let a = a.trim_matches(go_space);
        if a.is_empty() {
            continue;
        }
        if a.contains("://") {
            // The prefix ends at a boundary of the URL: https://github.com is not https://github.com.evil.net
            let (lu, la) = (go_to_lower(url), go_to_lower(a));
            if let Some(rest) = lu.strip_prefix(la.as_str())
                && (rest.is_empty() || la.ends_with('/') || matches!(rest.as_bytes()[0], b'/' | b'?' | b'#'))
            {
                return true;
            }
        } else if !host.is_empty() && go_equal_fold(a, &host) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parts_split() {
        let tests: &[(&str, &str, &str, bool)] = &[
            ("http://example.com/x", "http", "example.com", true),
            ("HTTP://Example.COM:8080/x?y=z", "http", "example.com", true),
            ("http://user:pw@example.com/x", "http", "example.com", true),
            ("http://[::1]:8080/x", "http", "::1", true),
            ("http://example.com.", "http", "example.com", true),
            ("http://$HOST/x", "http", "", true),
            ("http://${{ secrets.HOST }}/x", "http", "", true),
            ("git://github.com/o/r", "git", "github.com", true),
            ("example.com/x", "", "", false),
            ("://x", "", "", false),
        ];
        for (input, scheme, host, ok) in tests {
            let got = url_parts(input);
            let want = ok.then(|| (scheme.to_string(), host.to_string()));
            assert_eq!(got, want, "{input}");
        }
    }

    #[test]
    fn local_hosts() {
        for h in [
            "localhost",
            "127.0.0.1",
            "::1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "db",
            "a.localhost",
            "x.local",
            "x.internal",
            "x.svc",
            "x.cluster.local",
            "",
            "::ffff:127.0.0.1",
            "fe80::1%eth0",
            "fd00::1",
        ] {
            assert!(is_local_host(h), "{h:?} must be local");
        }
        for h in ["example.com", "8.8.8.8", "172.32.0.1", "localhost.example.com", "github.com", "2001:db8::1"] {
            assert!(!is_local_host(h), "{h:?} must not be local");
        }
    }

    #[test]
    fn allowed_url_ends_at_a_url_boundary() {
        let allow = vec!["https://github.com".to_string(), "https://get.example.com/".to_string()];
        for (url, want) in [
            ("https://github.com", true),
            ("https://github.com/o/r", true),
            ("https://github.com?x=1", true),
            ("https://github.com.evil.net/install.sh", false),
            ("https://github.comx/o", false),
            ("https://get.example.com/install", true),
            ("https://get.example.com.evil.net/x", false),
            ("HTTPS://GITHUB.COM/o", true),
        ] {
            assert_eq!(matches_allowed_url(&allow, url), want, "{url}");
        }
    }
}

/// The linting of a workflow by one rule, for the tests of the rules of this family.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Arc;

    use jactionlint_core::Error;

    use crate::pass::Visitor;
    use crate::rule::{RuleEnv, RuleFactory};

    /// The findings of the rules of the factory for the workflow, with the configuration (YAML) if any.
    pub fn lint(factory: &RuleFactory, src: &str, cfg: Option<&str>) -> Vec<Error> {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let w = w.unwrap();
        let cfg = cfg.map(|c| Arc::new(jactionlint_config::parse_config(c.as_bytes()).unwrap()));
        let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), ".");
        env.config = cfg.clone();
        let mut rules = (factory.new)(&mut env);
        for r in &mut rules {
            if let Some(c) = &cfg {
                r.base_mut().set_config(c.clone());
            }
        }
        let mut v = Visitor::new();
        for r in &mut rules {
            v.add_pass(r.as_mut());
        }
        v.visit(&w).unwrap();
        drop(v);
        let mut out = Vec::new();
        for r in &mut rules {
            out.extend(r.base_mut().take_errs());
        }
        out
    }

    /// The lines of the findings with the ID.
    pub fn lines(errs: &[Error], id: &str) -> Vec<usize> {
        errs.iter().filter(|e| e.id == id).map(|e| e.line).collect()
    }

    /// `downloadWorkflow`: the script in a one step workflow. Line 7 of the result is the first line of the script.
    pub fn download_workflow(script: &str) -> String {
        let mut s = String::from("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n");
        for l in script.trim_end_matches('\n').split('\n') {
            s.push_str("          ");
            s.push_str(l);
            s.push('\n');
        }
        s
    }

    /// `defaultProfileConfig`.
    pub const DEFAULT_PROFILE: &str = "profile: default\n";
}
