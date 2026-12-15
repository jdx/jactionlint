//! The port of rule_insecure_url_scheme.go: URLs with a scheme that sends data in the clear or without authenticating
//! the server (`http://`, `ftp://` and `git://`) where a workflow fetches something from a remote host.

use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::go_quote;
use jactionlint_shell::runscript::{Command, Word};
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow, go_space};
use regex::Regex;

use super::download_util::{ShellScope, is_local_host, url_parts};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;

/// `RuleInsecureURLScheme`: reports the URLs that `curl`, `wget`, `git` and the package managers are given in a
/// `run:` script, and inputs of actions in `with:` whose whole value is such a URL. URLs of hosts that cannot be
/// reached over the internet are not reported, nor are URLs whose host is an expression or a variable. There is no
/// fix: whether the host serves the same content over HTTPS is not known.
pub struct RuleInsecureUrlScheme {
    base: RuleBase,
    shell: ShellScope,
}

impl RuleInsecureUrlScheme {
    pub fn new() -> RuleInsecureUrlScheme {
        RuleInsecureUrlScheme {
            base: RuleBase::new(
                "insecure-url-scheme",
                "Checks that downloads use https and not an unencrypted scheme like http, ftp or git",
            ),
            shell: ShellScope::default(),
        }
    }
}

impl Default for RuleInsecureUrlScheme {
    fn default() -> RuleInsecureUrlScheme {
        RuleInsecureUrlScheme::new()
    }
}

/// `insecureURL`: the value is a URL with an insecure scheme for a host on the internet. It returns the URL with the
/// secure scheme.
fn insecure_url(v: &str) -> Option<String> {
    let v = v.trim_matches(go_space);
    let (scheme, host) = url_parts(v)?;
    // insecureSchemes
    let secure = match scheme.as_str() {
        "http" | "ftp" | "git" => "https",
        _ => return None,
    };
    if host.is_empty() || is_local_host(&host) {
        return None;
    }
    // git+http://host is git+https://host
    let i = v.find("://").expect("url_parts found it");
    Some(format!("{}{secure}{}", &v[..i - scheme.len()], &v[i..]))
}

/// `timestampAuthorityInput`: the names of the inputs which hold the address of a timestamp authority
/// (timestamp-rfc3161, timestamp-server, timestamp-url, tsa-url). Other inputs which only mention a timestamp
/// (timestamp-mirror) are checked like every URL.
static TIMESTAMP_AUTHORITY_INPUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:timestamp|tsa)(?:-(?:rfc3161|server|url|authority|endpoint|tsa))*$").unwrap());

/// `fetchesFromURL`: the command takes locations to download from or to install from.
fn fetches_from_url(c: &Command) -> bool {
    if matches!(
        c.tool.as_str(),
        "curl"
            | "wget"
            | "pip"
            | "pipx"
            | "uv"
            | "uvx"
            | "npm"
            | "pnpm"
            | "yarn"
            | "bun"
            | "aube"
            | "aubx"
            | "cargo"
            | "gem"
            | "go"
            | "poetry"
    ) {
        return true;
    }
    match c.name.as_str() {
        "aria2c" | "axel" | "http" | "https" | "svn" => true,
        // `git config url.https://github.com/.insteadOf git://github.com/` rewrites the insecure URL: not a fetch
        "git" => c.positional.iter().any(|w| {
            matches!(w.value.as_str(), "clone" | "fetch" | "pull" | "push" | "remote" | "submodule" | "ls-remote")
        }),
        _ => false,
    }
}

/// `urlWords`: the words of the command that are a location: the arguments, and the values of options such as
/// --index-url=URL. The proxy options of curl and wget name a proxy and not a download.
fn url_words(c: &Command) -> Vec<Arc<Word>> {
    let mut out: Vec<Arc<Word>> = c.positional.clone();
    for f in &c.flags {
        let Some(v) = &f.value else { continue };
        if matches!(
            f.name.as_str(),
            "-x" | "--proxy"
                | "--preproxy"
                | "--noproxy"
                | "--proxy-header"
                | "--header"
                | "-H"
                | "-e"
                | "--referer"
                | "-d"
                | "--data"
                | "--data-raw"
                | "--data-binary"
                | "--data-urlencode"
                | "-F"
                | "--form"
                | "-w"
                | "--write-out"
                | "--post-data"
                | "--body-data"
                | "-u"
                | "--user"
        ) {
            continue;
        }
        out.push(v.clone());
    }
    out
}

impl Pass for RuleInsecureUrlScheme {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.shell.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.shell.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.shell.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        match &n.exec {
            Some(Exec::Action(e)) => {
                let Some(inputs) = &e.inputs else { return Ok(()) };
                let mut names: Vec<&String> = inputs.keys().collect();
                names.sort();
                for name in names {
                    let input = &inputs[name];
                    let v = &input.value;
                    if v.value.trim_matches(go_space).contains([' ', '\t', '\n']) {
                        continue;
                    }
                    if TIMESTAMP_AUTHORITY_INPUT.is_match(&name.replace('_', "-")) {
                        // The address of a timestamp authority (RFC 3161) is http by design: what it returns is
                        // signed, and the documented endpoints of the common authorities are http
                        continue;
                    }
                    if let Some(secure) = insecure_url(&v.value) {
                        self.base.report_id(
                            "insecure-url-scheme",
                            v.pos,
                            format!(
                                "the input {} is {}, which is fetched without encryption or authentication of the server, so anyone on the connection can read or replace what is transferred. use {}",
                                go_quote(name),
                                go_quote(v.value.trim_matches(go_space)),
                                go_quote(&secure)
                            ),
                        );
                    }
                }
            }
            Some(Exec::Run(e)) => {
                let Some(a) = self.shell.analyze(e) else { return Ok(()) };
                for c in &a.script.commands {
                    if !fetches_from_url(c) {
                        continue;
                    }
                    for w in url_words(c) {
                        if let Some(secure) = insecure_url(&w.value) {
                            self.base.report_id(
                                "insecure-url-scheme",
                                a.pos(w.loc.offset),
                                format!(
                                    "{} is fetched by {} without encryption or authentication of the server, so anyone on the connection can read or replace what is transferred. use {}",
                                    go_quote(&w.value),
                                    go_quote(&c.name),
                                    go_quote(&secure)
                                ),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleInsecureUrlScheme {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "insecure-url-scheme",
    ids: &["insecure-url-scheme"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "insecure-url-scheme") {
            return vec![];
        }
        vec![Box::new(RuleInsecureUrlScheme::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::super::download_util::testing::{DEFAULT_PROFILE, download_workflow, lines, lint};
    use super::*;

    fn check(src: &str, want: &[usize], what: &str) {
        let errs = lint(&FACTORY, src, Some(DEFAULT_PROFILE));
        assert_eq!(lines(&errs, "insecure-url-scheme"), want, "{what}");
    }

    #[test]
    fn scripts() {
        let tests: &[(&str, &str, &[usize])] = &[
            ("curl", "curl -fsSL http://example.com/x -o x", &[7]),
            ("wget", "wget http://example.com/x", &[7]),
            ("ftp", "wget ftp://ftp.example.com/x.tgz", &[7]),
            ("git clone", "git clone git://github.com/o/r", &[7]),
            ("git clone http", "git -C dir clone http://example.com/o/r.git", &[7]),
            ("git remote add", "git remote add up http://example.com/o/r.git", &[7]),
            ("pip vcs url", "pip install git+http://example.com/o/r.git", &[7]),
            ("svn vcs url", "pip install svn+http://example.com/o/r", &[7]),
            ("vcs url over https", "pip install git+https://example.com/o/r.git", &[]),
            ("pip index", "pip install --index-url http://pypi.example.com/simple pkg", &[7]),
            ("pip index equals", "pip install --index-url=http://pypi.example.com/simple pkg", &[7]),
            ("npm registry", "npm install --registry http://registry.example.com pkg", &[7]),
            ("pip url", "pip install http://example.com/pkg.whl", &[7]),
            ("in a pipeline", "curl -s http://example.com/x | tar xz", &[7]),
            ("command substitution", "X=$(curl -s http://example.com/x)", &[7]),
            ("upper case", "curl HTTP://example.com/x", &[7]),
            ("query", "curl 'http://example.com/x?a=b&c=d'", &[7]),
            ("https", "curl https://example.com/x", &[]),
            ("localhost", "curl http://localhost:8080/health", &[]),
            ("loopback", "curl http://127.0.0.1:3000/", &[]),
            ("loopback v6", "curl 'http://[::1]:3000/'", &[]),
            ("private", "curl http://192.168.1.10/x", &[]),
            ("metadata", "curl http://169.254.169.254/latest/meta-data", &[]),
            ("service name", "curl http://postgres:5432", &[]),
            ("container host", "curl http://host.docker.internal:8080", &[]),
            ("user info and port", "curl http://user:pw@example.com:8080/x", &[7]),
            ("user info localhost", "curl http://user:pw@localhost:8080/x", &[]),
            ("variable host", "curl http://$HOST/x", &[]),
            ("expression host", "curl http://${{ secrets.HOST }}/x", &[]),
            ("proxy", "curl -x http://proxy.example.com:3128 https://example.com", &[]),
            ("proxy long", "curl --proxy http://proxy.example.com:3128 https://example.com", &[]),
            ("header", "curl -H 'Referer: http://example.com' https://example.com", &[]),
            ("post data", "curl -d 'url=http://example.com' https://example.com", &[]),
            ("echo", "echo see http://example.com/docs", &[]),
            ("git config rewrite", "git config --global url.\"https://github.com/\".insteadOf git://github.com/", &[]),
            ("sed", "sed -i 's|http://example.com|https://example.com|' file", &[]),
            ("comment", "# curl http://example.com/x", &[]),
        ];
        for (what, script, want) in tests {
            check(&download_workflow(script), want, what);
        }
    }

    #[test]
    fn inputs() {
        let wf = |with: &str| {
            format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: octo/repo@v1\n        with:\n{with}"
            )
        };
        let tests: Vec<(&str, String, &[usize])> = vec![
            ("http", wf("          url: http://example.com/x\n"), &[8]),
            ("quoted", wf("          url: \"http://example.com/x\"\n"), &[8]),
            ("ftp", wf("          mirror: ftp://ftp.example.com/\n"), &[8]),
            ("https", wf("          url: https://example.com/x\n"), &[]),
            ("localhost", wf("          registry-url: http://localhost:4873\n"), &[]),
            ("text with a url", wf("          body: see http://example.com for details\n"), &[]),
            ("expression", wf("          url: ${{ inputs.url }}\n"), &[]),
            ("literal block", wf("          url: |\n            http://example.com/x\n"), &[8]),
            ("two inputs", wf("          a: http://example.com/a\n          b: http://example.com/b\n"), &[8, 9]),
            (
                "flow style",
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: octo/repo@v1\n        with: { url: 'http://example.com/x' }\n".to_string(),
                &[7],
            ),
            ("timestamp authority", wf("          timestamp-url: http://timestamp.example.com\n"), &[]),
            ("timestamp mirror", wf("          timestamp_mirror: http://mirror.example.com\n"), &[8]),
        ];
        for (what, src, want) in &tests {
            check(src, want, what);
        }
    }

    #[test]
    fn secure_url() {
        assert_eq!(insecure_url(" git+http://example.com/x ").as_deref(), Some("git+https://example.com/x"));
        assert_eq!(insecure_url("FTP://example.com/x").as_deref(), Some("https://example.com/x"));
        assert_eq!(insecure_url("https://example.com/x"), None);
    }
}
