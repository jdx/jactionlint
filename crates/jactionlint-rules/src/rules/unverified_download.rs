//! The port of rule_unverified_download.go: code that a `run:` script downloads and runs without checking it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::go_quote;
use jactionlint_shell::runscript::{Command, ShellPipe, Word};
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};
use regex::Regex;

use super::download_util::{ShellScope, is_local_host, matches_allowed_url, url_parts};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::run_context::AnalyzedRun;

/// `RuleUnverifiedDownload`: reports
///
/// - a download piped into a shell or an interpreter (`curl ... | sh`, `bash <(curl ...)`, `curl ... | python3 -`);
/// - a downloaded file that the same script makes executable or runs (or installs with dpkg, rpm or apt) without a
///   checksum or signature check in between;
/// - a download made with TLS certificate verification turned off.
///
/// A URL that names a full git commit, a loopback or private host, or a URL accepted by the "allow" option is not
/// reported.
pub struct RuleUnverifiedDownload {
    base: RuleBase,
    shell: ShellScope,
}

impl RuleUnverifiedDownload {
    pub fn new() -> RuleUnverifiedDownload {
        RuleUnverifiedDownload {
            base: RuleBase::new(
                "unverified-download",
                "Checks that scripts do not run what they download without verifying it",
            ),
            shell: ShellScope::default(),
        }
    }
}

impl Default for RuleUnverifiedDownload {
    fn default() -> RuleUnverifiedDownload {
        RuleUnverifiedDownload::new()
    }
}

const DOWNLOAD_REMEDY: &str = "if it installs a tool, mise can install it and record its checksum in mise.lock (jdx/mise-action in CI). otherwise check the checksum or signature (sha256sum -c, gpg --verify, cosign verify-blob or gh attestation verify) before running the file";

/// `download`: a curl or wget command whose file is followed.
struct Download {
    cmd: usize,
    url: Option<Arc<Word>>,
    verified: bool,
    reported: bool,
}

/// `downloadAnalysis`.
struct DownloadAnalysis<'r, 'a> {
    base: &'r mut RuleBase,
    a: &'r AnalyzedRun<'a>,
    allow: Vec<String>,
    /// The offsets of the downloaders already reported.
    seen: HashSet<usize>,
}

/// `reOwnRepositoryAtCommit`: a file of the repository that runs the workflow at the commit that runs it, with the
/// shell variables or the expressions. On raw.githubusercontent.com the commit follows the repository at once: after
/// "raw/" it would be a branch called raw. `\s` is ASCII, as in Go.
static RE_OWN_REPOSITORY_AT_COMMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^https://(?:github\.com/(?:\$\{?GITHUB_REPOSITORY\}?|\$\{\{[\t\n\f\r ]*github\.repository[\t\n\f\r ]*\}\})/(?:(?:raw|blob)/)?|raw\.githubusercontent\.com/(?:\$\{?GITHUB_REPOSITORY\}?|\$\{\{[\t\n\f\r ]*github\.repository[\t\n\f\r ]*\}\})/)(?:\$\{?GITHUB_(?:WORKFLOW_)?SHA\}?|\$\{\{[\t\n\f\r ]*github\.(?:workflow_)?sha[\t\n\f\r ]*\}\})(?:/|$|\?|#)",
    )
    .unwrap()
});

static RE_COMMIT_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/[0-9a-f]{40}(/|$|\?|#)").unwrap());

static RE_PYTHON_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(python|py)[0-9.]*$").unwrap());

static RE_EXEC_MODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+=][rwXst]*x").unwrap());

/// `isCommitPinnedURL`: the URL names a full commit on a code hosting site, so that its content cannot change.
fn is_commit_pinned_url(u: &str, host: &str) -> bool {
    matches!(
        host,
        "github.com"
            | "raw.githubusercontent.com"
            | "gist.githubusercontent.com"
            | "gitlab.com"
            | "codeberg.org"
            | "bitbucket.org"
    ) && RE_COMMIT_PATH.is_match(u)
}

fn url_text(u: Option<&Arc<Word>>) -> &str {
    u.map_or("an unknown URL", |u| u.value.as_str())
}

fn shell_pipe_text(c: &Command, sp: &ShellPipe) -> String {
    if sp.form == "subst" {
        return format!("\"{}\" through a command substitution", c.name);
    }
    format!("\"{}\"", c.name)
}

/// `isScriptInterpreter`: the command is an interpreter other than a shell.
fn is_script_interpreter(c: &Command) -> bool {
    if !c.tool.is_empty() || c.name.is_empty() {
        return false;
    }
    RE_PYTHON_NAME.is_match(&c.name) || matches!(c.name.as_str(), "perl" | "ruby" | "node" | "php")
}

/// `hasExactFlag`: the command has one of the flags as a word of its own. `has_flag` also finds a letter inside a
/// cluster such as -Werror.
fn has_exact_flag(c: &Command, names: &[&str]) -> bool {
    c.flags.iter().any(|f| names.contains(&f.name.as_str()))
}

/// `interpreterRunsAScript`: the options of the interpreter leave the operand as the script to run: with -c, -m, -e
/// and the like the program is given in the options.
fn interpreter_runs_a_script(c: &Command) -> bool {
    if RE_PYTHON_NAME.is_match(&c.name) {
        return !c.has_flag(&["-c", "-m"]);
    }
    match c.name.as_str() {
        "perl" => !c.has_flag(&["-e", "-E"]),
        "ruby" => !c.has_flag(&["-e"]) && !has_exact_flag(c, &["-c"]), // -c only checks the syntax
        "node" => !c.has_flag(&["-e", "--eval", "-p", "--print"]) && !has_exact_flag(c, &["-c", "--check"]),
        "php" => !c.has_flag(&["-r"]),
        _ => false,
    }
}

/// `readsScriptFromStdin`: the command is an interpreter (other than the shells, which `shell_pipes` covers) that
/// runs the script it reads from its standard input.
fn reads_script_from_stdin(c: &Command) -> bool {
    if !c.tool.is_empty() || c.name.is_empty() {
        return false;
    }
    if RE_PYTHON_NAME.is_match(&c.name) {
        if c.has_flag(&["-c", "-m"]) {
            return false;
        }
    } else if matches!(c.name.as_str(), "perl" | "ruby" | "node" | "php") {
        if !c.flags.is_empty() {
            return false;
        }
    } else {
        return false;
    }
    // "-" in the script position runs the program from stdin even when more arguments follow
    c.positional.first().is_none_or(|w| w.value == "-")
}

/// `downloadURLOf`: the URL a curl or wget command fetches.
fn download_url_of(c: &Command) -> Option<Arc<Word>> {
    if let Some(v) = c.flag_values(&["--url"]).into_iter().next() {
        return Some(v);
    }
    c.positional.first().cloned()
}

/// Go's `path.Base`.
fn go_path_base(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    t.rfind('/').map_or(t, |i| &t[i + 1..])
}

/// `urlBase`: the name of the file of a URL.
fn url_base(u: &str) -> String {
    let mut u = u;
    if let Some(i) = u.find(['?', '#']) {
        u = &u[..i];
    }
    if let Some(i) = u.find("://") {
        u = &u[i + 3..];
        match u.find('/') {
            Some(j) => u = &u[j..],
            None => return String::new(),
        }
    }
    let b = go_path_base(u);
    if b == "/" || b == "." {
        return String::new();
    }
    b.to_string()
}

/// `normPath`.
fn norm_path(p: &str) -> &str {
    let mut p = p;
    while let Some(r) = p.strip_prefix("./") {
        p = r;
    }
    p
}

/// `hasExecMode`: a chmod mode (or install -m mode) sets an execute bit.
fn has_exec_mode(m: &str) -> bool {
    let b = m.as_bytes();
    if b.is_empty() {
        return false;
    }
    if (b'0'..=b'7').contains(&b[0]) {
        if !b.iter().all(|c| (b'0'..=b'7').contains(c)) {
            return false;
        }
        let n = b.len();
        let last = b[n - 1];
        let mid = if n >= 2 { b[n - 2] } else { b'0' };
        let first = if n >= 3 { b[n - 3] } else { b'0' };
        return (last - b'0') & 1 == 1 || (mid - b'0') & 1 == 1 || (first - b'0') & 1 == 1;
    }
    RE_EXEC_MODE.is_match(m)
}

/// `isVerification`: the command checks a checksum or a signature.
fn is_verification(c: &Command) -> bool {
    match c.name.as_str() {
        // Without -c these only print the hash
        "sha256sum" | "sha512sum" | "sha1sum" | "sha224sum" | "sha384sum" | "b2sum" | "b3sum" | "shasum" | "sha256"
        | "sha512" => c.has_flag(&["-c"]) || c.has_flag(&["--check"]),
        "minisign" | "slsa-verifier" | "gpgv" | "gpgv2" | "signify" | "rekor-cli" | "notation" => true,
        "gpg" | "gpg2" => c.has_flag(&["--verify"]),
        "cosign" => c.verb().starts_with("verify"),
        // Hashing alone prints the digest; a signature is checked with -verify
        "openssl" => c.verb() == "dgst" && c.has_flag(&["-verify"]),
        "gh" => (c.sub(0) == "attestation" || c.sub(0) == "release") && c.sub(1) == "verify",
        "ssh-keygen" => c.has_flag(&["-Y"]),
        _ => false,
    }
}

/// `installOperands`: the mode given to install(1), its operands (sources and destination) and the directory given
/// with -t, which is then the destination of all the operands.
fn install_operands(c: &Command) -> (String, Vec<Arc<Word>>, String) {
    let (mut mode, mut args, mut target) = (String::new(), Vec::new(), String::new());
    let mut i = 0;
    while i < c.args.len() {
        let v = c.args[i].value.as_str();
        // value takes the value of an option: the rest of the cluster, or the next word
        let value = |rest: &str, i: &mut usize| -> String {
            if !rest.is_empty() {
                return rest.to_string();
            }
            if *i + 1 < c.args.len() {
                *i += 1;
                return c.args[*i].value.clone();
            }
            String::new()
        };
        if v == "--mode" {
            mode = value("", &mut i);
        } else if v == "--target-directory" {
            target = value("", &mut i);
        } else if let Some(m) = v.strip_prefix("--mode=") {
            mode = m.to_string();
        } else if let Some(t) = v.strip_prefix("--target-directory=") {
            target = t.to_string();
        } else if v.starts_with("--owner") || v.starts_with("--group") {
            if !v.contains('=') {
                i += 1;
            }
        } else if v.starts_with("--") {
        } else if v.starts_with('-') && v != "-" {
            // A cluster of short options such as -Dm755 or -m 755 -t dir
            for (j, &ch) in v.as_bytes().iter().enumerate().skip(1) {
                match ch {
                    b'm' => {
                        mode = value(&v[j + 1..], &mut i);
                        break;
                    }
                    b't' => {
                        target = value(&v[j + 1..], &mut i);
                        break;
                    }
                    b'o' | b'g' | b'S' => {
                        value(&v[j + 1..], &mut i);
                        break;
                    }
                    _ => {}
                }
            }
        } else {
            args.push(c.args[i].clone());
        }
        i += 1;
    }
    (mode, args, target)
}

impl DownloadAnalysis<'_, '_> {
    fn report(&mut self, offset: usize, msg: String) {
        if !self.seen.insert(offset) {
            return;
        }
        self.base.report_id("unverified-download", self.a.pos(offset), msg);
    }

    fn run(&mut self) {
        self.pipes();
        self.insecure_tls();
        self.files();
    }

    /// `trusted`: the URL is one the rule does not judge.
    fn trusted(&self, u: Option<&Arc<Word>>) -> bool {
        let Some(u) = u else { return false };
        if matches_allowed_url(&self.allow, &u.value) {
            return true;
        }
        let Some((_, host)) = url_parts(&u.value) else { return false };
        if !host.is_empty() && is_local_host(&host) {
            return true;
        }
        is_commit_pinned_url(&u.value, &host) || RE_OWN_REPOSITORY_AT_COMMIT.is_match(&u.value)
    }

    fn pipes(&mut self) {
        let ar = self.a;
        let sc = &ar.script;
        for sp in sc.shell_pipes() {
            if self.trusted(sp.url.as_ref()) {
                continue;
            }
            let what = shell_pipe_text(&sc.commands[sp.shell], &sp);
            let msg = format!(
                "the script downloaded from {} is run by {what} without being verified, so whoever controls that server or the connection to it controls this job. {DOWNLOAD_REMEDY}",
                go_quote(url_text(sp.url.as_ref()))
            );
            self.report(sc.commands[sp.downloader].loc.offset, msg);
        }
        // downloads piped into an interpreter other than a shell
        for (pi, p) in sc.pipelines.iter().enumerate() {
            for i in 1..p.stages.len() {
                for &ci in &p.stages[i].commands {
                    let c = &sc.commands[ci];
                    if c.pipeline != Some(pi) || c.stage != i || !reads_script_from_stdin(c) {
                        continue;
                    }
                    for st in &p.stages[..i] {
                        for &di in &st.commands {
                            let d = &sc.commands[di];
                            if d.tool != "curl" && d.tool != "wget" {
                                continue;
                            }
                            let u = download_url_of(d);
                            if self.trusted(u.as_ref()) {
                                continue;
                            }
                            let msg = format!(
                                "the script downloaded from {} is run by {} without being verified, so whoever controls that server or the connection to it controls this job. {DOWNLOAD_REMEDY}",
                                go_quote(url_text(u.as_ref())),
                                go_quote(&c.name)
                            );
                            self.report(d.loc.offset, msg);
                        }
                    }
                }
            }
        }
    }

    fn insecure_tls(&mut self) {
        let ar = self.a;
        let sc = &ar.script;
        for c in &sc.commands {
            let f = match c.tool.as_str() {
                "curl" => c.flag(&["-k", "--insecure", "--proxy-insecure", "--doh-insecure"]),
                "wget" => c.flag(&["--no-check-certificate"]),
                _ => None,
            };
            let Some(f) = f else { continue };
            let mut name = f.name.as_str();
            let b = name.as_bytes();
            if b.len() > 2 && b[0] == b'-' && b[1] != b'-' {
                name = "-k"; // a cluster such as -fsSLk: only -k disables the verification
            }
            let msg = format!(
                "{} disables the verification of the TLS certificate of the server, so the download can be replaced by anyone on the connection and nothing proves who sent it. remove {} and make the runner trust the certificate (for a private CA, \"--cacert\" of curl or \"--ca-certificate\" of wget)",
                go_quote(name),
                go_quote(name)
            );
            self.report(f.word.loc.offset, msg);
        }
    }

    /// `destinations`: the files that the curl or wget command writes, normalized.
    fn destinations(&self, ci: usize) -> Vec<String> {
        let sc = &self.a.script;
        let c = &sc.commands[ci];
        let mut out = Vec::new();
        let mut add = |p: &str| {
            let p = norm_path(p);
            if !p.is_empty() && p != "-" && p != "/dev/stdout" && p != "/dev/null" && !p.ends_with('/') {
                out.push(p.to_string());
            }
        };
        match c.tool.as_str() {
            "curl" => {
                for w in c.flag_values(&["-o", "--output"]) {
                    add(&w.value);
                }
                if c.has_flag(&["-O", "--remote-name", "--remote-name-all"]) {
                    for w in &c.positional {
                        add(&url_base(&w.value));
                    }
                }
            }
            "wget" => {
                let outs = c.flag_values(&["-O", "--output-document"]);
                for w in &outs {
                    add(&w.value);
                }
                if outs.is_empty() {
                    let dir = c
                        .flag_values(&["-P", "--directory-prefix"])
                        .first()
                        .map(|d| format!("{}/", d.value.strip_suffix('/').unwrap_or(&d.value)))
                        .unwrap_or_default();
                    for w in &c.positional {
                        let b = url_base(&w.value);
                        if !b.is_empty() {
                            add(&format!("{dir}{b}"));
                        }
                    }
                }
            }
            _ => {}
        }
        for r in &sc.redirects {
            let (Some(t), Some(rc)) = (&r.target, r.cmd) else { continue };
            if !r.write || (!r.fd.is_empty() && r.fd != "1") {
                continue;
            }
            if rc == ci || (r.tee && sc.commands[rc].pipeline.is_some() && sc.commands[rc].pipeline == c.pipeline) {
                add(&t.value);
            }
        }
        out
    }

    /// Downloaded files: `files`.
    fn files(&mut self) {
        let ar = self.a;
        let mut t = FileTracker { tracked: HashMap::new(), downloads: Vec::new() };
        let mut all = Vec::new();
        for (ci, c) in ar.script.commands.iter().enumerate() {
            if c.tool == "curl" || c.tool == "wget" {
                let u = download_url_of(c);
                if self.trusted(u.as_ref()) {
                    continue;
                }
                let d = t.downloads.len();
                t.downloads.push(Download { cmd: ci, url: u, verified: false, reported: false });
                all.push(d);
                for dest in self.destinations(ci) {
                    t.tracked.insert(dest, d);
                }
            } else if is_verification(c) {
                for &d in &all {
                    t.downloads[d].verified = true;
                }
            } else {
                t.event(self, ci);
            }
        }
    }
}

/// `fileTracker`: the files of the downloads, by their normalized path.
struct FileTracker {
    tracked: HashMap<String, usize>,
    downloads: Vec<Download>,
}

const SHELL_NAMES: [&str; 6] = ["sh", "bash", "zsh", "dash", "ash", "ksh"];

impl FileTracker {
    fn matched(&self, w: &Word) -> Option<usize> {
        self.tracked.get(norm_path(&w.value)).copied()
    }

    /// Records that `dst` (a file, or a directory with or without a trailing slash) is a copy of the file `src`.
    fn track_copy(&mut self, dst: &str, src: &str, d: usize) {
        self.tracked.insert(norm_path(dst).to_string(), d);
        let joined = format!("{}/{}", dst.strip_suffix('/').unwrap_or(dst), go_path_base(src));
        self.tracked.insert(norm_path(&joined).to_string(), d);
    }

    /// `interpreterScript`: reports a downloaded file that the interpreter runs as its script. With -r the first
    /// operand may be the module to load (node -r mod script.js), so every operand is looked at.
    fn interpreter_script(&mut self, a: &mut DownloadAnalysis<'_, '_>, c: &Command) {
        let mut ops: &[Arc<Word>] = &c.positional;
        if ops.len() > 1 && !has_exact_flag(c, &["-r", "--require"]) {
            ops = &ops[..1];
        }
        for w in ops {
            if let Some(d) = self.matched(w) {
                self.report(a, d, &w.value, &format!("is run by {}", c.name));
                return;
            }
        }
    }

    /// `event`: a command that may use a downloaded file.
    fn event(&mut self, a: &mut DownloadAnalysis<'_, '_>, ci: usize) {
        let ar = a.a;
        let c = &ar.script.commands[ci];
        if self.tracked.is_empty() {
            return;
        }
        let Some(name_word) = &c.name_word else { return };
        if c.name == "mv" || c.name == "cp" {
            if c.positional.len() < 2 {
                return;
            }
            let (dst, srcs) = c.positional.split_last().unwrap();
            for w in srcs {
                if let Some(d) = self.matched(w) {
                    // dst may be an existing directory, with or without a trailing slash
                    self.track_copy(&dst.value, &w.value, d);
                }
            }
        } else if c.name == "chmod" {
            if c.positional.len() < 2 || !has_exec_mode(&c.positional[0].value) {
                return;
            }
            for w in &c.positional[1..] {
                if let Some(d) = self.matched(w) {
                    self.report(a, d, &w.value, "is made executable");
                }
            }
        } else if c.name == "install" {
            // install is not a tool the analyzer knows, so its option values are positional words
            let (mode, args, mut dst) = install_operands(c);
            let mut srcs: &[Arc<Word>] = &args;
            if dst.is_empty() {
                if args.len() < 2 {
                    return;
                }
                dst = args[args.len() - 1].value.clone();
                srcs = &args[..args.len() - 1];
            }
            for w in srcs {
                if let Some(d) = self.matched(w) {
                    self.track_copy(&dst, &w.value, d);
                    if has_exec_mode(&mode) {
                        self.report(a, d, &w.value, "is installed as an executable");
                    }
                }
            }
        } else if name_word.value.contains('/') {
            if let Some(d) = self.matched(name_word) {
                self.report(a, d, &name_word.value, "is run");
            } else if is_script_interpreter(c) && interpreter_runs_a_script(c) {
                self.interpreter_script(a, c); // /usr/bin/python3 install.py
            }
        } else if is_script_interpreter(c) && interpreter_runs_a_script(c) {
            self.interpreter_script(a, c);
        } else if SHELL_NAMES.contains(&c.name.as_str()) && !c.has_flag(&["-c"]) {
            if let Some(w) = c.positional.first()
                && let Some(d) = self.matched(w)
            {
                self.report(a, d, &w.value, &format!("is run by {}", c.name));
            }
        } else if c.tool == "source" || c.tool == "." {
            if let Some(w) = c.positional.first()
                && let Some(d) = self.matched(w)
            {
                self.report(a, d, &w.value, "is sourced");
            }
        } else if (c.name == "dpkg" && c.has_flag(&["-i", "--install"]))
            || (c.name == "rpm" && c.has_flag(&["-i", "-U", "--install", "--upgrade"]))
            || (c.tool == "apt" && c.verb() == "install")
        {
            for w in &c.positional {
                if let Some(d) = self.matched(w) {
                    self.report(a, d, &w.value, &format!("is installed with {}", c.name));
                }
            }
        }
    }

    fn report(&mut self, a: &mut DownloadAnalysis<'_, '_>, d: usize, file: &str, what: &str) {
        let dl = &mut self.downloads[d];
        if dl.verified || dl.reported {
            return;
        }
        dl.reported = true;
        let ar = a.a;
        let offset = ar.script.commands[dl.cmd].loc.offset;
        let msg = format!(
            "the file {} downloaded from {} {what} without a checksum or signature check in this script, so whatever the server (or anyone on the connection) sends is trusted. {DOWNLOAD_REMEDY}",
            go_quote(file),
            go_quote(url_text(dl.url.as_ref()))
        );
        a.report(offset, msg);
    }
}

impl Pass for RuleUnverifiedDownload {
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
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(a) = self.shell.analyze(run) else { return Ok(()) };
        let allow =
            self.base.config().and_then(|c| c.rule_option_strings("unverified-download", "allow")).unwrap_or_default();
        let mut an = DownloadAnalysis { base: &mut self.base, a: &a, allow, seen: HashSet::new() };
        an.run();
        Ok(())
    }
}

impl Rule for RuleUnverifiedDownload {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unverified-download",
    ids: &["unverified-download"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "unverified-download") {
            return vec![];
        }
        vec![Box::new(RuleUnverifiedDownload::new())]
    },
};

#[cfg(test)]
mod tests;
