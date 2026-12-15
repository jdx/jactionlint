//! The command line of `jactionlint run` (cli.go, run.go, sandbox_check.go).

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jactionlint_config::gopath;
use jactionlint_expr::eval::Value;

use crate::contexts::{Inputs, base_env, load_event, read_repo_info};
use crate::ctx::Context;
use crate::engine::{Config, Engine};
use crate::explain::{RUNNER_BEHAVIOR_VERSION, explain, explain_ref};
use crate::list::{listens_to, write_json, write_text};
use crate::netproxy::{Proxy, start_proxy};
use crate::plan::{Plan, build_plan};
use crate::printer::Out;
use crate::sandbox::{self, Net};
use crate::util::{abs, dir, ext, is_abs, join, join2, relpath, trim_space, upper};

pub const EXIT_OK: i32 = 0;
/// A step or job failed.
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
/// The run could not start.
pub const EXIT_ERROR: i32 = 3;

/// What lints a workflow before it runs: it writes the errors to the writer and returns whether there were none
/// (`lintWorkflow`). The linter lives in the jactionlint crate, which passes it in.
pub type LintFn<'a> = &'a dyn Fn(&str, &str, &mut dyn Write) -> bool;

/// `runOptions`: the flags of `run` that only matter when steps are executed.
#[derive(Debug, Default, Clone, usage_rs::Args)]
pub struct RunOptions {
    /// on: run every step in the OS sandbox; off: run without it
    #[usage(
        long,
        value_name = "MODE",
        default = "on",
        allow_hyphen_values,
        choices("on", "off"),
        choices_strict = false,
        hide_possible_values
    )]
    pub(crate) sandbox: String,
    /// network of the steps: open, none (no internet sockets), or proxy (only an allow-listed proxy and the cache
    /// service)
    #[usage(
        long,
        value_name = "MODE",
        default = "open",
        allow_hyphen_values,
        choices("open", "none", "proxy"),
        choices_strict = false,
        hide_possible_values
    )]
    pub(crate) net: String,
    /// work in your checkout instead of a copy (steps can change your files)
    #[usage(long, bool_value)]
    pub(crate) in_place: bool,
    /// let a variable of your environment reach the steps (repeatable)
    #[usage(long, value_name = "NAME", allow_hyphen_values)]
    pub(crate) pass_env: Vec<String>,
    /// let steps read and run files under this directory (repeatable)
    #[usage(long, value_name = "DIR", allow_hyphen_values, value_hint = usage_rs::ValueHint::DirPath)]
    pub(crate) allow_read: Vec<String>,
    /// let steps write under this directory (repeatable)
    #[usage(long, value_name = "DIR", allow_hyphen_values, value_hint = usage_rs::ValueHint::DirPath)]
    pub(crate) allow_write: Vec<String>,
    /// a secret as NAME=VALUE (repeatable)
    #[usage(long = "secret", value_name = "NAME=VALUE", allow_hyphen_values)]
    pub(crate) secrets: Vec<String>,
    /// a file of NAME=VALUE secrets
    #[usage(long, value_name = "FILE", default = "", hide_default_value, allow_hyphen_values, value_hint = usage_rs::ValueHint::FilePath)]
    pub(crate) secret_file: String,
    /// a configuration variable as NAME=VALUE for vars.NAME (repeatable)
    #[usage(long = "var", value_name = "NAME=VALUE", allow_hyphen_values)]
    pub(crate) vars: Vec<String>,
    /// a file of NAME=VALUE that sets the default env of the workflow
    #[usage(long, value_name = "FILE", default = "", hide_default_value, allow_hyphen_values, value_hint = usage_rs::ValueHint::FilePath)]
    pub(crate) env_file: String,
    /// show ::debug:: output and set RUNNER_DEBUG
    #[usage(long, bool_value, display_order = 1000)]
    pub(crate) debug: bool,
    /// show how long each step took
    #[usage(long, bool_value, display_order = 1001)]
    pub(crate) timings: bool,
    /// keep the run directory under .jactionlint/run
    #[usage(long, bool_value, display_order = 1002)]
    pub(crate) keep: bool,
    /// run actions that are not pinned to a commit SHA (tags and branches are resolved now)
    #[usage(long = "trust-actions", bool_value)]
    pub(crate) trust: bool,
    /// run the real action instead of the built-in replacement, such as actions/checkout (repeatable)
    #[usage(long, value_name = "ACTION", allow_hyphen_values)]
    pub(crate) no_shim: Vec<String>,
    /// the local actions cache: on, read-only (restore but never save) or off
    #[usage(
        long,
        value_name = "MODE",
        default = "on",
        allow_hyphen_values,
        choices("on", "read-only", "off"),
        choices_strict = false,
        hide_possible_values
    )]
    pub(crate) cache: String,
    /// same as --cache=off
    #[usage(long, bool_value)]
    pub(crate) no_cache: bool,
    /// where the actions cache lives (default ~/.cache/jactionlint/cache)
    #[usage(long, value_name = "DIR", default = "", hide_default_value, allow_hyphen_values, value_hint = usage_rs::ValueHint::DirPath)]
    pub(crate) cache_dir: String,
    /// size limit of the actions cache, such as 2G (default 10G)
    #[usage(long, value_name = "SIZE", default = "", hide_default_value, allow_hyphen_values)]
    pub(crate) cache_size: String,
    /// turn on a built-in replacement that is off by default, such as actions/cache (repeatable)
    #[usage(long = "shim", value_name = "ACTION", allow_hyphen_values)]
    pub(crate) shims: Vec<String>,
    /// with --net=proxy: hosts to allow, comma separated (repeatable)
    #[usage(long, value_name = "HOSTS", allow_hyphen_values)]
    pub(crate) allow_net: Vec<String>,
    /// with --net=proxy: allow everything and print the hosts the steps contacted
    #[usage(long, bool_value)]
    pub(crate) learn: bool,
    /// run this many matrix cells and independent jobs at once
    #[usage(long, value_name = "N", default = "1", allow_hyphen_values)]
    pub(crate) parallel: GoInt,
    /// print the commands that would run, with their expressions replaced, and run nothing
    #[usage(long, bool_value)]
    pub(crate) dry_run: bool,
    /// run Linux jobs in a container (with =IMAGE, in that image) instead of on this machine
    #[usage(long, value_name = "IMAGE", default_missing = "default", require_equals)]
    pub(crate) container: Option<String>,
    /// with --container: the image for a runs-on label, as LABEL=IMAGE (repeatable)
    #[usage(long = "image", value_name = "LABEL=IMAGE", allow_hyphen_values)]
    pub(crate) images: Vec<String>,
    /// platform of the containers, such as linux/amd64 (emulated when it is not this machine's)
    #[usage(long, value_name = "PLATFORM", default = "", hide_default_value, allow_hyphen_values)]
    pub(crate) platform: String,
    /// the container engine: docker or podman (default: the first one installed)
    #[usage(
        long = "container-engine",
        value_name = "ENGINE",
        default = "",
        hide_default_value,
        allow_hyphen_values,
        choices("docker", "podman"),
        choices_strict = false,
        hide_possible_values
    )]
    pub(crate) engine: String,
    /// skip every job and step that needs a container
    #[usage(long, bool_value)]
    pub(crate) no_containers: bool,
    /// pull images that are not pinned by digest
    #[usage(long, bool_value)]
    pub(crate) trust_images: bool,
    /// pass the options: of containers to the engine as they are (--privileged, -v, ...)
    #[usage(long, bool_value)]
    pub(crate) unsafe_container_options: bool,
}

impl RunOptions {
    /// Whether `--container` asks for containers: `--container=` is off, as when the option is not given.
    pub(crate) fn container_on(&self) -> bool {
        self.container.as_deref().is_some_and(|c| !c.is_empty())
    }

    /// The image of `--container=IMAGE`, empty for a bare `--container` or none.
    pub(crate) fn container_image(&self) -> &str {
        match self.container.as_deref() {
            Some("default") | None => "",
            Some(image) => image,
        }
    }
}

/// An integer as `strconv.ParseInt(s, 0, 64)` reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoInt(pub i64);

impl std::str::FromStr for GoInt {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        jactionlint_core::gofmt::go_parse_int(v).map(GoInt)
    }
}

/// `options`: the options and the operand of `jactionlint run`.
#[derive(Debug, Default, Clone, usage_rs::Args)]
pub struct Options {
    /// print the jobs and matrix cells that would run, without running them
    #[usage(short = 'l', long, bool_value)]
    pub(crate) list: bool,
    /// print --list as JSON
    #[usage(long, bool_value)]
    pub(crate) json: bool,
    /// run only this job and the jobs it needs (repeatable)
    #[usage(short = 'j', long = "job", value_name = "JOB", allow_hyphen_values)]
    pub(crate) jobs: Vec<String>,
    /// name of the event that triggers the workflow
    #[usage(short = 'e', long, value_name = "EVENT", default = "push", allow_hyphen_values)]
    pub(crate) event: String,
    /// JSON file with the event payload (github.event)
    #[usage(long, value_name = "FILE", default = "", hide_default_value, allow_hyphen_values, value_hint = usage_rs::ValueHint::FilePath)]
    pub(crate) event_file: String,
    /// workflow_dispatch input as NAME=VALUE (repeatable)
    #[usage(short = 'i', long = "input", value_name = "NAME=VALUE", allow_hyphen_values)]
    pub(crate) inputs: Vec<String>,
    /// run as if started in this directory
    #[usage(
        short = 'C',
        long = "directory",
        value_name = "DIR",
        default = "",
        hide_default_value,
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::DirPath
    )]
    pub(crate) dir: String,
    /// do not refuse a workflow that jactionlint reports errors for
    #[usage(long, bool_value)]
    pub(crate) no_lint: bool,
    #[usage(flatten)]
    pub(crate) ro: RunOptions,
    /// print the behavior version of the runner
    #[usage(long, bool_value, display_order = 1003)]
    pub(crate) version: bool,
    /// explain why jactionlint run skips, refuses or changes something (--explain list names the reasons)
    #[usage(long = "explain", value_name = "ID", allow_hyphen_values, display_order = 1004)]
    pub(crate) explain_id: Option<String>,
    /// report what the sandbox can do on this machine and test it
    #[usage(long, bool_value, display_order = 1005)]
    pub(crate) check_sandbox: bool,
    /// WORKFLOW is a path or the name of a file in .github/workflows (the extension is optional). It can be left out
    /// when the repository has one workflow, or with --list to show them all
    #[usage(arg, name = "WORKFLOW", value_hint = usage_rs::ValueHint::FilePath)]
    pub(crate) workflow: Vec<String>,
}

/// `jactionlint run` on its own, for the tests of this crate, which run it without the command line of jactionlint.
#[derive(usage_rs::Cli)]
#[usage(bin = "jactionlint run", unknown_flags = "error", disable_help_subcommand)]
struct RunCli {
    #[usage(flatten)]
    options: Options,
}

/// Writes to an output that several threads share.
pub(crate) fn out_write(o: &Out, s: &str) {
    let mut w = o.lock().unwrap_or_else(|e| e.into_inner());
    let _ = w.write_all(s.as_bytes());
    let _ = w.flush();
}

/// A writer over a shared output.
struct OutWriter(Out);

impl Write for OutWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).flush()
    }
}

/// Whether the results are colored: fatih/color colors when the standard output is a terminal, NO_COLOR is not set
/// and TERM is not dumb.
fn want_color() -> bool {
    if std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty()) || std::env::var("TERM").is_ok_and(|v| v == "dumb") {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: isatty only reads the descriptor
        unsafe { libc::isatty(1) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// `Main`: parses the arguments after "run" and runs `jactionlint run`. The command line of jactionlint parses them
/// itself and calls [`run`]; this is for the tests of this crate.
pub fn main(args: &[String], stdout: Out, stderr: Out, lint: LintFn) -> i32 {
    let argv: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
    match RunCli::parse_from(&argv) {
        Ok(cli) => run(cli.options, stdout, stderr, lint),
        Err(usage_rs::Error::Help { cmd, long }) => {
            let page = RunCli::render_help_styled(cmd, long, usage_rs::help::Style::PLAIN).unwrap_or_default();
            out_write(&stdout, &page);
            EXIT_OK
        }
        Err(e) => {
            out_write(
                &stderr,
                &usage_rs::diagnostic::render(RunCli::spec(), &argv, &e, usage_rs::diagnostic::Style::PLAIN),
            );
            EXIT_USAGE
        }
    }
}

/// Runs `jactionlint run` with the parsed options and returns the exit status.
pub fn run(mut o: Options, stdout: Out, stderr: Out, lint: LintFn) -> i32 {
    let errf = |s: String| out_write(&stderr, &s);
    let rest = std::mem::take(&mut o.workflow);
    if let Some(id) = &o.explain_id {
        return explain(&mut OutWriter(stdout.clone()), id);
    }
    if o.version {
        out_write(&stdout, &format!("jactionlint run, runner behavior version {RUNNER_BEHAVIOR_VERSION}\n"));
        return EXIT_OK;
    }
    if o.check_sandbox {
        return check_sandbox(&stdout, &stderr);
    }
    if o.json && !o.list {
        errf("jactionlint run: --json can only be used with --list\n".into());
        return EXIT_USAGE;
    }
    if rest.len() > 1 {
        errf("jactionlint run: give one workflow at a time\n".into());
        return EXIT_USAGE;
    }
    let mut cwd = o.dir.clone();
    if cwd.is_empty() {
        match std::env::current_dir() {
            Ok(d) => cwd = d.to_string_lossy().into_owned(),
            Err(e) => {
                errf(format!("jactionlint run: getwd: {}\n", crate::util::os_text(&e)));
                return EXIT_ERROR;
            }
        }
    }
    let cwd = match abs(&cwd) {
        Ok(c) => c,
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_ERROR;
        }
    };
    let root = find_repo_root(&cwd);

    let paths = if rest.len() == 1 {
        match resolve_workflow(&cwd, &root, &rest[0]) {
            Ok(p) => vec![p],
            Err(e) => {
                errf(format!("jactionlint run: {e}\n"));
                return EXIT_USAGE;
            }
        }
    } else {
        let paths = match list_workflows(&root) {
            Ok(p) => p,
            Err(e) => {
                errf(format!("jactionlint run: {e}\n"));
                return EXIT_ERROR;
            }
        };
        if paths.is_empty() {
            errf(format!("jactionlint run: no workflows in {}\n", join(&[&root, ".github", "workflows"])));
            return EXIT_ERROR;
        }
        if !o.list && paths.len() > 1 {
            errf(format!(
                "jactionlint run: the repository has {} workflows, name one (jactionlint run --list shows them)\n",
                paths.len()
            ));
            return EXIT_USAGE;
        }
        paths
    };

    if !o.list {
        return execute(&mut o, &paths[0], &root, &stdout, &stderr, lint);
    }

    let input = match o.inputs_for(&root) {
        Ok(i) => i,
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_USAGE;
        }
    };
    let mut plans = Vec::new();
    let mut status = EXIT_OK;
    let mut missing_job = false;
    for p in &paths {
        let mut buf: Vec<u8> = Vec::new();
        let r = load_plan(p, &root, &o, &input, &mut buf);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if paths.len() > 1 {
            // with -j and no workflow named, a workflow that lacks the job is not listed; the others are
            for line in text.split_inclusive('\n') {
                if line.contains("has no job") {
                    missing_job = true;
                } else {
                    out_write(&stderr, line);
                }
            }
        } else {
            out_write(&stderr, &text);
        }
        match r {
            Ok(plan) => plans.push(plan),
            Err(code) => {
                if paths.len() == 1 {
                    return code;
                }
                if code != EXIT_USAGE {
                    status = code;
                }
            }
        }
    }
    if plans.is_empty() && missing_job {
        errf(format!("jactionlint run: no workflow has the job {}\n", o.jobs.join(", ")));
        return EXIT_USAGE;
    }
    if o.json {
        let mut w = OutWriter(stdout.clone());
        if let Err(e) = write_json(&mut w, &plans, &root, &o) {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_ERROR;
        }
        return status;
    }
    for (i, plan) in plans.iter().enumerate() {
        if i > 0 {
            out_write(&stdout, "\n");
        }
        write_text(&mut OutWriter(stdout.clone()), plan, &root, &o);
    }
    status
}

/// `jactionlint.Parse`: the workflow in the bytes of a file, decoded as yaml.v4 decodes them (UTF-8, or UTF-16 with a
/// byte order mark), as the linter reads it.
pub(crate) fn parse_workflow_bytes(
    b: &[u8],
) -> (Option<jactionlint_workflow::ast::Workflow>, Vec<jactionlint_core::Error>) {
    match jactionlint_yaml::decode_first_document(b) {
        Ok(src) => jactionlint_workflow::parse(&src),
        Err(e) => (
            None,
            vec![jactionlint_core::Error::new(
                jactionlint_workflow::parse::SYNTAX_CHECK_KIND,
                "yaml-syntax",
                e.line,
                e.column,
                format!("could not parse as YAML: {}", e.message),
            )],
        ),
    }
}

/// Parses a workflow file, writing its errors as v2 does.
fn parse_workflow(path: &str, root: &str, stderr: &mut dyn Write) -> Result<jactionlint_workflow::ast::Workflow, i32> {
    let b = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(stderr, "jactionlint run: {}", crate::util::path_error("open", path, &e));
            return Err(EXIT_ERROR);
        }
    };
    let (w, errs) = parse_workflow_bytes(&b);
    match w {
        Some(w) if errs.is_empty() => Ok(w),
        _ => {
            for mut e in errs {
                e.filepath = relpath(root, path);
                let _ = writeln!(stderr, "{e}");
            }
            let _ = writeln!(stderr, "jactionlint run: {} is not a valid workflow", relpath(root, path));
            Err(EXIT_ERROR)
        }
    }
}

/// `loadPlan`.
fn load_plan(path: &str, root: &str, o: &Options, input: &Inputs, stderr: &mut dyn Write) -> Result<Plan, i32> {
    let w = parse_workflow(path, root, stderr)?;
    let mut wf = input.clone();
    wf.apply_dispatch(&w);
    wf.workflow_path = relpath(root, path);
    wf.workflow = wf.workflow_path.clone();
    if let Some(n) = &w.name {
        wf.workflow = n.value.clone();
    }
    match build_plan(Arc::new(w), path, &o.jobs, Some(&base_env(&wf))) {
        Ok(p) => Ok(p),
        Err(err) => {
            let _ = writeln!(stderr, "jactionlint run: {}: {err}", relpath(root, path));
            Err(if err.contains("has no job") { EXIT_USAGE } else { EXIT_ERROR })
        }
    }
}

/// `findRepoRoot`: walks up from dir to the first directory with a .git entry or a .github/workflows directory.
pub(crate) fn find_repo_root(d0: &str) -> String {
    let mut d = d0.to_string();
    loop {
        if std::fs::metadata(gopath::join(&[&d, ".git"])).is_ok() {
            return d;
        }
        if std::fs::metadata(gopath::join(&[&d, ".github", "workflows"])).is_ok_and(|m| m.is_dir()) {
            return d;
        }
        // filepath.Dir of the platform: on Windows `\` separates too, and the volume is kept
        let parent = gopath::dir(&d);
        if parent == d {
            return d0.to_string();
        }
        d = parent;
    }
}

/// `listWorkflows`.
fn list_workflows(root: &str) -> Result<Vec<String>, String> {
    let d = join(&[root, ".github", "workflows"]);
    let rd = match std::fs::read_dir(&d) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(crate::util::path_error("open", &d, &e)),
    };
    let mut paths = Vec::new();
    for e in rd.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let x = ext(&name);
        if x == ".yml" || x == ".yaml" {
            paths.push(join2(&d, &name));
        }
    }
    paths.sort();
    Ok(paths)
}

/// `resolveWorkflow`: finds the file that the argument names: a path as given, or a file of .github/workflows with or
/// without its extension.
fn resolve_workflow(cwd: &str, root: &str, arg: &str) -> Result<String, String> {
    let mut cands = vec![arg.to_string()];
    if !is_abs(arg) {
        cands = vec![join2(cwd, arg)];
        let base = join(&[root, ".github", "workflows", arg]);
        cands.push(base.clone());
        cands.push(format!("{base}.yml"));
        cands.push(format!("{base}.yaml"));
    }
    for c in cands {
        if std::fs::metadata(&c).is_ok_and(|m| !m.is_dir()) {
            return abs(&c);
        }
    }
    Err(format!(
        "no workflow {} (looked for the path and in .github/workflows)",
        jactionlint_core::gofmt::go_quote(arg)
    ))
}

impl Options {
    /// `inputsFor`: the inputs of the contexts from the options.
    pub(crate) fn inputs_for(&self, root: &str) -> Result<Inputs, String> {
        let mut input = Inputs {
            repo: read_repo_info(root),
            event: self.event.clone(),
            workspace: root.to_string(),
            ..Default::default()
        };
        if !self.event_file.is_empty() {
            input.event_data = load_event(&self.event_file)?;
        }
        if !self.inputs.is_empty() {
            let mut m: BTreeMap<String, Value> = BTreeMap::new();
            for kv in &self.inputs {
                let Some((k, v)) = kv.split_once('=').filter(|(k, _)| !k.is_empty()) else {
                    return Err(format!("--input {}: want NAME=VALUE", jactionlint_core::gofmt::go_quote(kv)));
                };
                m.insert(k.to_string(), Value::String(v.to_string()));
                input.passed.retain(|(pk, _)| pk != k);
                input.passed.push((k.to_string(), v.to_string()));
            }
            input.inputs = Some(m);
        }
        Ok(input)
    }
}

/// `parseKV`: turns NAME=VALUE flags into a map.
fn parse_kv(flag: &str, kvs: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut m = BTreeMap::new();
    for kv in kvs {
        let Some((k, v)) = kv.split_once('=').filter(|(k, _)| !k.is_empty()) else {
            return Err(format!("--{flag} {}: want NAME=VALUE", jactionlint_core::gofmt::go_quote(kv)));
        };
        m.insert(k.to_string(), v.to_string());
    }
    Ok(m)
}

/// `parseDotenv`: reads KEY=VALUE lines; blank lines and # comments are skipped, and a value may be quoted.
pub(crate) fn parse_dotenv(path: &str) -> Result<BTreeMap<String, String>, String> {
    let b = std::fs::read(path).map_err(|e| crate::util::path_error("open", path, &e))?;
    let text = String::from_utf8_lossy(&b);
    let mut m = BTreeMap::new();
    // bufio.Scanner: lines without their \n or \r\n
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    for (i, raw) in lines.iter().enumerate() {
        let n = i + 1;
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = trim_space(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=').filter(|(k, _)| !trim_space(k).is_empty()) else {
            return Err(format!("{path}:{n}: want KEY=VALUE"));
        };
        let mut v = trim_space(v);
        let bv = v.as_bytes();
        if bv.len() >= 2 && (bv[0] == b'"' && bv[bv.len() - 1] == b'"' || bv[0] == b'\'' && bv[bv.len() - 1] == b'\'') {
            v = &v[1..v.len() - 1];
        }
        m.insert(trim_space(k).to_string(), v.to_string());
    }
    Ok(m)
}

/// `parseSize`: reads sizes such as 500M, 2G or a number of bytes.
pub(crate) fn parse_size(s: &str) -> Result<i64, String> {
    let mut s = trim_space(&upper(s)).to_string();
    let mut mult: i64 = 1;
    for (suffix, m) in [("K", 1i64 << 10), ("M", 1 << 20), ("G", 1 << 30), ("T", 1 << 40)] {
        if s.ends_with(suffix) || s.ends_with(&format!("{suffix}B")) {
            let t = s.strip_suffix('B').unwrap_or(&s);
            s = t.strip_suffix(suffix).unwrap_or(t).to_string();
            mult = m;
            break;
        }
    }
    match scan_float(trim_space(&s)) {
        Some(n) if n >= 0.0 => Ok((n * mult as f64) as i64),
        _ => Err(format!("{} is not a size (use 500M, 2G or bytes)", jactionlint_core::gofmt::go_quote(&s))),
    }
}

/// `fmt.Sscanf(s, "%g", &n)`: the float at the start of the text, which may be followed by anything.
fn scan_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let st = *i;
        while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'_') {
            *i += 1;
        }
        *i > st
    };
    let mut any = digits(&mut i);
    if i < b.len() && b[i] == b'.' {
        i += 1;
        any |= digits(&mut i);
    }
    if !any {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if digits(&mut j) {
            i = j;
        }
    }
    s[..i].replace('_', "").parse().ok()
}

/// `reportProxy`: what the proxy saw: the hosts to allow (--learn) or the hosts that were refused.
fn report_proxy(w: &Out, p: &Proxy, learn: bool) {
    if learn {
        let hosts = p.hosts();
        if hosts.is_empty() {
            out_write(w, "\nnetwork: the steps contacted no host through the proxy\n");
            return;
        }
        let mut s = format!("\nnetwork: the steps contacted {} host(s) through the proxy:\n", hosts.len());
        for h in &hosts {
            s.push_str(&format!("  {h}\n"));
        }
        s.push_str(&format!("to run with --net=proxy and allow them: --allow-net {}\n", hosts.join(",")));
        out_write(w, &s);
        return;
    }
    let denied = p.denied();
    if !denied.is_empty() {
        out_write(
            w,
            &format!(
                "\nnetwork: --net=proxy refused {} host(s): {}\nallow them with --allow-net {}{}\n",
                denied.len(),
                denied.join(", "),
                denied.join(","),
                explain_ref("net-proxy-refused")
            ),
        );
    }
}

static SIGNALED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    SIGNALED.store(true, Ordering::SeqCst);
}

/// The type of a handler of `SetConsoleCtrlHandler`.
#[cfg(windows)]
type ConsoleHandler = unsafe extern "system" fn(u32) -> i32;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<ConsoleHandler>, add: i32) -> i32;
}

/// What Go turns into its signals on Windows: Ctrl+C and Ctrl+Break are `os.Interrupt`, and the closing of the
/// console, a logoff and a shutdown are SIGTERM, for which Go's handler then blocks, so that the program has the time
/// Windows leaves it before it ends the process.
#[cfg(windows)]
unsafe extern "system" fn on_console_ctrl(kind: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    const CTRL_CLOSE_EVENT: u32 = 2;
    const CTRL_LOGOFF_EVENT: u32 = 5;
    const CTRL_SHUTDOWN_EVENT: u32 = 6;
    match kind {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            SIGNALED.store(true, Ordering::SeqCst);
            1
        }
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
            SIGNALED.store(true, Ordering::SeqCst);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        _ => 0,
    }
}

/// `signal.NotifyContext(ctx, os.Interrupt, syscall.SIGTERM)`: a context that ends on SIGINT or SIGTERM (on Windows,
/// on the console events that Go turns into them), until the guard is dropped.
struct SignalGuard {
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    old: [libc::sighandler_t; 2],
}

fn notify_context(ctx: &Context) -> SignalGuard {
    SIGNALED.store(false, Ordering::SeqCst);
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let old = {
        let h = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler only stores to an atomic
        unsafe { [libc::signal(libc::SIGINT, h), libc::signal(libc::SIGTERM, h)] }
    };
    #[cfg(windows)]
    // SAFETY: the handler only stores to an atomic, or sleeps
    unsafe {
        SetConsoleCtrlHandler(Some(on_console_ctrl), 1)
    };
    let (c, s) = (ctx.clone(), stop.clone());
    std::thread::spawn(move || {
        while !s.load(Ordering::SeqCst) {
            if SIGNALED.load(Ordering::SeqCst) {
                c.cancel();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    SignalGuard {
        stop,
        #[cfg(unix)]
        old,
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        // SAFETY: restores the handlers that were there before
        unsafe {
            libc::signal(libc::SIGINT, self.old[0]);
            libc::signal(libc::SIGTERM, self.old[1]);
        }
        #[cfg(windows)]
        // SAFETY: removes the handler that notify_context added
        unsafe {
            SetConsoleCtrlHandler(Some(on_console_ctrl), 0)
        };
    }
}

/// `execute`: runs the selected jobs of one workflow.
fn execute(o: &mut Options, path: &str, root: &str, stdout: &Out, stderr: &Out, lint: LintFn) -> i32 {
    let errf = |s: String| out_write(stderr, &s);
    let ro = &mut o.ro;
    if ro.container_on() && ro.no_containers {
        errf("jactionlint run: --container and --no-containers contradict each other\n".into());
        return EXIT_USAGE;
    }
    if ro.parallel.0 < 1 {
        errf("jactionlint run: --parallel must be at least 1\n".into());
        return EXIT_USAGE;
    }
    let mut secrets = match parse_kv("secret", &ro.secrets) {
        Ok(m) => m,
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_USAGE;
        }
    };
    if !ro.secret_file.is_empty() {
        match parse_dotenv(&ro.secret_file) {
            Err(e) => {
                errf(format!("jactionlint run: --secret-file: {e}\n"));
                return EXIT_USAGE;
            }
            Ok(fm) => {
                for (k, v) in fm {
                    secrets.entry(k).or_insert(v);
                }
            }
        }
    }
    let vars = match parse_kv("var", &ro.vars) {
        Ok(m) => m,
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_USAGE;
        }
    };
    let mut env_file = BTreeMap::new();
    if !ro.env_file.is_empty() {
        match parse_dotenv(&ro.env_file) {
            Ok(m) => env_file = m,
            Err(e) => {
                errf(format!("jactionlint run: --env-file: {e}\n"));
                return EXIT_USAGE;
            }
        }
    }
    if ro.learn && ro.net != "proxy" && ro.net != "open" && !ro.net.is_empty() {
        errf("jactionlint run: --learn needs --net=proxy\n".into());
        return EXIT_USAGE;
    }
    if ro.learn {
        ro.net = "proxy".into();
    }
    if !ro.allow_net.is_empty() && ro.net != "proxy" {
        errf("jactionlint run: --allow-net only applies to --net=proxy\n".into());
        return EXIT_USAGE;
    }
    let net = match ro.net.as_str() {
        "open" | "" => Net::Open,
        "none" => Net::None,
        "proxy" => Net::Proxy,
        n => {
            errf(format!(
                "jactionlint run: --net must be open, none or proxy, not {}\n",
                jactionlint_core::gofmt::go_quote(n)
            ));
            return EXIT_USAGE;
        }
    };
    let use_sandbox = match ro.sandbox.as_str() {
        "on" | "" => true,
        "off" => false,
        s => {
            errf(format!(
                "jactionlint run: --sandbox must be on or off, not {}\n",
                jactionlint_core::gofmt::go_quote(s)
            ));
            return EXIT_USAGE;
        }
    };
    if use_sandbox
        && !ro.dry_run
        && let Err(err) = sandbox::available(net)
    {
        let r = if cfg!(windows) { explain_ref("windows") } else { explain_ref("sandbox-unavailable") };
        errf(format!("jactionlint run: steps cannot run isolated on this machine: {err}{r}\n"));
        errf("jactionlint run: nothing was run. To run without isolation (the steps get your environment and can read your files), pass --sandbox=off\n".into());
        return EXIT_ERROR;
    }
    if !o.no_lint {
        let mut buf: Vec<u8> = Vec::new();
        let ok = lint(path, root, &mut buf);
        out_write(stderr, &String::from_utf8_lossy(&buf));
        if !ok {
            return EXIT_ERROR;
        }
    }

    let mut input = match o.inputs_for(root) {
        Ok(i) => i,
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_USAGE;
        }
    };
    let ro = o.ro.clone();
    input.vars = Some(vars.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect());
    let mut perr: Vec<u8> = Vec::new();
    let w = parse_workflow(path, root, &mut perr);
    out_write(stderr, &String::from_utf8_lossy(&perr));
    let w = match w {
        Ok(w) => w,
        Err(code) => return code,
    };
    input.apply_dispatch(&w);
    let images = match parse_kv("image", &ro.images) {
        Ok(m) => m.into_iter().map(|(k, v)| (crate::util::lower(&k), v)).collect::<BTreeMap<_, _>>(),
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_USAGE;
        }
    };
    let container_image = ro.container_image().to_string();
    let mut cache_mode = ro.cache.clone();
    if ro.no_cache {
        cache_mode = "off".into();
    }
    match cache_mode.as_str() {
        "on" | "read-only" | "off" => {}
        "" => cache_mode = "on".into(),
        _ => {
            errf(format!(
                "jactionlint run: --cache must be on, read-only or off, not {}\n",
                jactionlint_core::gofmt::go_quote(&ro.cache)
            ));
            return EXIT_USAGE;
        }
    }
    let mut cache_size = 0;
    if !ro.cache_size.is_empty() {
        match parse_size(&ro.cache_size) {
            Ok(n) => cache_size = n,
            Err(e) => {
                errf(format!("jactionlint run: --cache-size: {e}\n"));
                return EXIT_USAGE;
            }
        }
    }
    input.workflow_path = relpath(root, path);
    input.workflow = input.workflow_path.clone();
    if let Some(n) = &w.name {
        input.workflow = n.value.clone();
    }
    let w = Arc::new(w);
    let plan = match build_plan(w.clone(), path, &o.jobs, Some(&base_env(&input))) {
        Ok(p) => p,
        Err(err) => {
            errf(format!("jactionlint run: {}: {err}\n", relpath(root, path)));
            return EXIT_USAGE;
        }
    };
    if !listens_to(&w, &o.event) {
        out_write(
            stdout,
            &format!(
                "note: the workflow has no {} trigger, GitHub would not run it for that event\n",
                jactionlint_core::gofmt::go_quote(&o.event)
            ),
        );
    }

    let mut proxy: Option<Arc<Proxy>> = None;
    if net == Net::Proxy {
        let hosts: Vec<String> = ro.allow_net.iter().flat_map(|h| h.split(',').map(str::to_string)).collect();
        match start_proxy(&hosts, ro.learn) {
            Ok(p) => proxy = Some(Arc::new(p)),
            Err(e) => {
                errf(format!("jactionlint run: cannot start the proxy: {e}\n"));
                return EXIT_ERROR;
            }
        }
    }

    let ctx = Context::background().child();
    let _signals = notify_context(&ctx);
    let cfg = Config {
        root: root.to_string(),
        input,
        secrets,
        env_file,
        sandbox: use_sandbox,
        net,
        in_place: ro.in_place,
        pass_env: ro.pass_env.clone(),
        allow_read: ro.allow_read.clone(),
        allow_write: ro.allow_write.clone(),
        container_engine: ro.engine.clone(),
        no_containers: ro.no_containers,
        container_mode: ro.container_on(),
        container_image,
        images,
        platform: ro.platform.clone(),
        trust_images: ro.trust_images,
        unsafe_container_options: ro.unsafe_container_options,
        proxy: proxy.clone(),
        trust_actions: ro.trust,
        no_shim: ro.no_shim.clone(),
        cache: cache_mode,
        cache_dir: ro.cache_dir.clone(),
        cache_size,
        enable_shim: ro.shims.clone(),
        parallel: ro.parallel.0 as usize,
        dry_run: ro.dry_run,
        debug: ro.debug,
        timings: ro.timings,
        keep: ro.keep,
        parent_env: std::env::vars_os()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect(),
        out: stdout.clone(),
        color: want_color(),
    };
    if !use_sandbox && !ro.dry_run {
        out_write(stdout, "note: running without the sandbox (--sandbox=off): steps can read and write what you can\n");
    }
    let eng = Engine::new(cfg, plan);
    let r = eng.run(&ctx);
    if let Some(p) = &proxy {
        report_proxy(stdout, p, ro.learn);
        p.close();
    }
    match r {
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            EXIT_ERROR
        }
        Ok(false) => EXIT_FAILURE,
        Ok(true) => EXIT_OK,
    }
}

/// `checkSandbox`: implements `run --check-sandbox`: it says what the sandbox can do on this machine and proves it by
/// running a command in it, once reading a file it may read and once reading one it may not.
fn check_sandbox(stdout: &Out, stderr: &Out) -> i32 {
    let errf = |s: String| out_write(stderr, &s);
    out_write(stdout, &format!("{}\n", sandbox::describe()));
    if let Err(err) = sandbox::available(Net::Open) {
        errf(format!("jactionlint run: the sandbox is not available: {err}\n"));
        return EXIT_ERROR;
    }
    let base = match crate::fetch::mkdir_temp(&std::env::temp_dir(), "jactionlint-check-") {
        Ok(b) => b.to_string_lossy().into_owned(),
        Err(e) => {
            errf(format!("jactionlint run: {e}\n"));
            return EXIT_ERROR;
        }
    };
    struct RemoveAll(String);
    impl Drop for RemoveAll {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveAll(base.clone());
    // The directory next to the work area is not allowed; the work area is.
    let work = join2(&base, "work");
    let home = std::env::var("HOME").unwrap_or_default();
    let forbidden = if home.is_empty() {
        join2(&dir(&base), ".jactionlint-check-secret")
    } else {
        join2(&home, ".jactionlint-check-secret")
    };
    if let Err(e) = crate::util::write_file(&forbidden, b"secret", 0o600) {
        errf(format!("jactionlint run: cannot create the probe file: {e}\n"));
        return EXIT_ERROR;
    }
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _rm = Remove(forbidden.clone());
    if let Err(e) = crate::util::mkdir_all(&work) {
        errf(format!("jactionlint run: {e}\n"));
        return EXIT_ERROR;
    }

    let run = |script: &str| -> (String, i32, Option<String>) {
        let mut pol = sandbox::default_policy(&sandbox::Options {
            workspace: work.clone(),
            home: work.clone(),
            temp: work.clone(),
            tool_cache: work.clone(),
            path_dirs: sandbox::path_dirs(&std::env::var("PATH").unwrap_or_default()),
            net: Net::Open,
            ..Default::default()
        });
        pol.argv = vec!["sh".into(), "-c".into(), script.into()];
        let parent: Vec<String> =
            std::env::vars_os().map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy())).collect();
        pol.env = sandbox::scrub_env(&parent, sandbox::DEFAULT_PASS_ENV, &BTreeMap::new());
        pol.dir = work.clone();
        let out: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let ctx = Context::background().with_timeout(Duration::from_secs(20));
        let r = sandbox::run(
            &ctx,
            &pol,
            sandbox::Io {
                stdin: None,
                stdout: Some(out.clone() as sandbox::Output),
                stderr: Some(out.clone() as sandbox::Output),
            },
        );
        let text = trim_space(&String::from_utf8_lossy(&out.lock().unwrap_or_else(|e| e.into_inner()))).to_string();
        match r {
            Ok(code) => (text, code, None),
            Err(e) => (text, 0, Some(e.to_string())),
        }
    };
    let nil = |e: &Option<String>| e.clone().unwrap_or_else(|| "<nil>".to_string());
    let (out, code, err) = run("echo hello > probe.txt && cat probe.txt");
    if err.is_some() || code != 0 || out != "hello" {
        errf(format!(
            "jactionlint run: a command could not run in the sandbox (status {code}, {}): {out}\n",
            nil(&err)
        ));
        return EXIT_ERROR;
    }
    out_write(stdout, "ok: a command can write to its workspace\n");
    let (out, code, err) = run(&format!("cat {forbidden}"));
    if err.is_some() || code == 0 {
        errf(format!(
            "jactionlint run: the sandbox did NOT stop a command from reading {forbidden} ({}): {out}\n",
            nil(&err)
        ));
        return EXIT_ERROR;
    }
    out_write(stdout, "ok: a command cannot read a file in your home directory that is outside the workspace\n");
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ctrl+C and Ctrl+Break in the console cancel the run, as SIGINT does on Unix: before, nothing handled them on
    /// Windows, so the process ended without the cancellation of the run, its post steps or the removal of its
    /// containers. The handler is called directly, since a real event reaches every process of the console.
    #[cfg(windows)]
    #[test]
    fn console_ctrl_cancels_the_run() {
        for kind in [0, 1] {
            let ctx = Context::background().child();
            let guard = notify_context(&ctx);
            // SAFETY: the handler only stores to an atomic for these events
            assert_eq!(unsafe { on_console_ctrl(kind) }, 1);
            assert!(ctx.wait(Duration::from_secs(10)), "event {kind} did not cancel the run");
            drop(guard);
        }
        // other events are left to the next handler
        // SAFETY: as above
        assert_eq!(unsafe { on_console_ctrl(4) }, 0);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("2G"), Ok(2 << 30));
        assert_eq!(parse_size("500mb"), Ok(500 << 20));
        assert_eq!(parse_size(" 1.5K "), Ok(1536));
        assert_eq!(parse_size("123"), Ok(123));
        assert_eq!(parse_size("2B"), Ok(2));
        assert_eq!(parse_size("x"), Err("\"X\" is not a size (use 500M, 2G or bytes)".to_string()));
        assert!(parse_size("-1").is_err());
    }

    /// The root is found from a subdirectory given as a native path: on Windows `C:\repo\sub`, whose parents the
    /// runner's `/`-only `dir` did not see, so `run --list` from a subdirectory found no workflows.
    #[test]
    fn repo_root_from_a_native_subdirectory() {
        let t = crate::fetch::tests::TempDir::new();
        std::fs::create_dir_all(t.0.join(".github").join("workflows")).unwrap();
        let sub = t.0.join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        let (root, sub) = (t.0.to_string_lossy().into_owned(), sub.to_string_lossy().into_owned());
        assert_eq!(find_repo_root(&sub), root);
        assert_eq!(find_repo_root(&root), root);
    }
}
