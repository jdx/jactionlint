//! The port of command.go: the command line of jactionlint. [`main`] runs what the options ask for and returns the
//! exit status.
//!
//! The subcommands `run`, `cache` and `update` stop with an error which says they are not ported, before their options
//! are read: their command lines come with their machinery. The options which the port does not have yet parse like v2
//! and then stop with such an error, at the point where v2 would start the work (docs/rust-port.md lists them): `--fix`
//! and `--diff`, the online checks (`--online`, `JACTIONLINT_ONLINE`, `--suggest-timeouts`, `--online-report`),
//! `--changed-since`, and the external tools named on the command line (`--shellcheck=CMD`, `--pyflakes=CMD`, `--ruff`,
//! `--shellcheck-rcfile`).

pub mod completion;
pub mod explain;
pub mod options;

use std::io::Read;

use jactionlint_config::gopath;
use jactionlint_config::online::{OnlineMode, OnlineOptions};
use jactionlint_config::registry::{Profile, lookup_rule};
use jactionlint_config::rules::suggest_rule_id;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Error, Severity};

use crate::format::summary::count_noun;
use crate::linter::hint::hints_disabled_by_env;
use crate::linter::{ColorOption, LintError, Linter, LinterOptions};
use crate::output::Output;
use options::{CommandFlags, FixMode, OptionalValue};

/// `ExitStatusSuccessNoProblem`.
pub const EXIT_OK: i32 = 0;
/// `ExitStatusSuccessProblemFound`.
pub const EXIT_PROBLEMS: i32 = 1;
/// `ExitStatusInvalidCommandOption`: the command line or the value of an option is invalid.
pub const EXIT_USAGE: i32 = 2;
/// `ExitStatusFailure`: a fatal error while checking (no project, an unreadable file or config).
pub const EXIT_FAILURE: i32 = 3;

/// The arguments of the process (the program name first) as text. Paths are text in the port, so an argument which is
/// not valid UTF-8 (on Unix) is refused with the error, a usage error, rather than changed into another name that can
/// be another file; v2 takes its bytes. The program name is only shown, so it is converted.
pub fn args_from_os<I: IntoIterator<Item = std::ffi::OsString>>(args: I) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (i, a) in args.into_iter().enumerate() {
        match a.into_string() {
            Ok(s) => out.push(s),
            Err(a) if i == 0 => out.push(a.to_string_lossy().into_owned()),
            Err(a) => return Err(format!("jactionlint: the argument {a:?} is not valid UTF-8 (try --help)")),
        }
    }
    Ok(out)
}

/// `installedFrom`.
const INSTALLED_FROM: &str = "installed by building from source";

/// `onlineEnvName`.
const ONLINE_ENV: &str = "JACTIONLINT_ONLINE";

/// The error of a feature which the Rust port does not have yet. Its exit status is [`EXIT_FAILURE`].
pub fn not_ported(what: &str) -> LintError {
    LintError::new(format!(
        "{what} is not ported to this version of jactionlint yet. use jactionlint v2 for it (see docs/rust-port.md)"
    ))
}

/// The OS and the architecture, with the names of Go (`runtime.GOOS` and `runtime.GOARCH`).
fn go_platform() -> (&'static str, &'static str) {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        a => a,
    };
    (os, arch)
}

/// `parseOnlineEnv`: the value of JACTIONLINT_ONLINE: whether it turns the online checks on, or off, and the mode.
fn parse_online_env(v: &str) -> Result<(bool, bool, OnlineMode), String> {
    let v = v.trim();
    match v.to_lowercase().as_str() {
        "" => return Ok((false, false, OnlineMode::Default)),
        "0" | "false" | "off" | "no" => return Ok((false, true, OnlineMode::Default)),
        _ => {}
    }
    let mode = OnlineMode::parse(v).map_err(|e| format!("invalid value for {ONLINE_ENV}: {e}"))?;
    // A value of separators only would turn the online checks on by accident, so a value needs at least one word
    if v.trim_matches([',', '+', ' ']).is_empty() {
        return Err(format!(
            "invalid value for {ONLINE_ENV}: {} has no mode. available values are \"1\", \"cache\", \"strict\", \"cache,strict\" and \"0\"",
            go_quote(v)
        ));
    }
    Ok((true, false, mode))
}

/// `exitStatusOf`: 1 when a finding is an error, or any finding with `strict`.
pub fn exit_status_of(errs: &[Error], strict: bool) -> i32 {
    if errs.iter().any(|e| strict || e.severity >= Severity::Error) { EXIT_PROBLEMS } else { EXIT_OK }
}

/// `displayPath`: the path relative to the working directory when it is inside it.
fn display_path(wd: &str, p: &str) -> String {
    let wd = if wd.is_empty() {
        std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        wd.to_string()
    };
    match gopath::rel(&wd, p) {
        Some(r) if !wd.is_empty() && !r.starts_with("..") => r,
        _ => p.to_string(),
    }
}

/// What the command asks of the linter after the options are read.
struct Run<'a> {
    args: Vec<String>,
    init_config: bool,
    migrate_config: bool,
    migrate_ignores: bool,
    export_facts: bool,
    suggest: bool,
    fix: FixMode,
    baseline_write: &'a OptionalValue,
    online: bool,
    changed_since: bool,
    tools: Option<&'static str>,
    online_report: bool,
    working_dir: String,
}

/// The command, with the streams it reads and writes.
pub struct Command<'a> {
    pub stdin: &'a mut dyn Read,
    pub stdout: Output,
    pub stderr: Output,
    /// The working directory, the one of the process when empty.
    pub working_dir: String,
}

impl Command<'_> {
    fn eprintln(&self, s: &str) {
        self.stderr.write_str(&format!("{s}\n"));
    }

    /// `runLinter`.
    fn run_linter(&mut self, opts: LinterOptions, r: Run) -> Result<Vec<Error>, LintError> {
        let format = opts.format.clone();
        let l = Linter::new(self.stdout.clone(), self.stderr.clone(), opts)?;
        let online_report = r.online_report;
        let res = self.run_with(&l, &format, r)?;
        // v2 writes the report when the work is done, whatever the work was, so this is where it stops
        if online_report {
            return Err(not_ported("--online-report"));
        }
        Ok(res)
    }

    fn run_with(&mut self, l: &Linter, format: &str, r: Run) -> Result<Vec<Error>, LintError> {
        let stdin_only = r.args.len() == 1 && r.args[0] == "-";

        if r.init_config {
            l.generate_default_config("")?;
            return Ok(Vec::new());
        }
        if r.migrate_config {
            l.migrate_config("")?;
            return Ok(Vec::new());
        }
        if r.export_facts {
            if r.suggest {
                return Err(LintError::usage(
                    "--export-facts and --suggest-timeouts print different documents, so they cannot be combined",
                ));
            }
            if stdin_only {
                return Err(LintError::usage(
                    "--export-facts cannot be used with stdin because the facts are about the files of a repository",
                ));
            }
            if r.fix != FixMode::None || r.baseline_write.set || r.migrate_ignores {
                return Err(LintError::usage(
                    "--export-facts cannot be combined with --fix, --diff, --baseline-write or --migrate-ignores: it only reads",
                ));
            }
            let facts = l.export_facts(&r.args, None)?;
            self.stdout.write_str(&facts.marshal());
            return Ok(Vec::new());
        }
        if r.suggest {
            if stdin_only {
                return Err(LintError::usage(
                    "--suggest-timeouts cannot be used with stdin because the report is about the workflows of a repository",
                ));
            }
            if r.fix != FixMode::None || r.baseline_write.set || r.migrate_ignores {
                return Err(LintError::usage(
                    "--suggest-timeouts cannot be combined with --fix, --diff, --baseline-write or --migrate-ignores: it only reads",
                ));
            }
            if !format.is_empty() && format != "text" && format != "json" {
                return Err(LintError::usage("--suggest-timeouts prints the formats text and json only"));
            }
            return Err(not_ported("--suggest-timeouts"));
        }
        // The tools run with the rules, so what does not lint (the config, the facts) does not need them, as in v2
        if let Some(t) = r.tools {
            return Err(not_ported(t));
        }
        if r.online {
            return Err(not_ported("the online checks (--online or JACTIONLINT_ONLINE)"));
        }
        if r.changed_since {
            return Err(not_ported("--changed-since"));
        }

        let mut args = r.args;
        if !args.is_empty() && !stdin_only && !r.migrate_ignores {
            // The lock file goes with the workflows of its repository, as it does when the whole repository is linted
            args = l.with_actions_lock_files(args)?;
        }

        if r.baseline_write.set {
            if stdin_only {
                return Err(LintError::usage(
                    "--baseline-write cannot be used with stdin because the baseline would not know the file",
                ));
            }
            if r.fix != FixMode::None {
                return Err(LintError::usage("--baseline-write cannot be combined with --fix"));
            }
            let res = l.write_baseline(&args, &r.baseline_write.value)?;
            let state = if res.changed { "Wrote" } else { "Baseline is up to date:" };
            self.stdout.write_str(&format!(
                "{state} {} for {} in {}\n",
                count_noun(res.entries, "entry"),
                count_noun(res.files, "file"),
                display_path(&r.working_dir, &res.path)
            ));
            if !res.applied {
                // A plain run does not read the baseline unless the configuration or --baseline says so
                self.stdout.write_str(&format!(
                    "A plain run does not use the baseline yet. Pass --baseline, or put this line in {} so that every run and hook does:\n\n  baseline: {}\n",
                    res.config_file, res.config_value
                ));
            }
            return Ok(Vec::new());
        }
        if r.migrate_ignores {
            l.migrate_ignores(&args)?;
            return Ok(Vec::new());
        }
        if r.fix != FixMode::None {
            if stdin_only {
                return Err(LintError::usage(
                    "--fix cannot be used with stdin because the fixed file would not be saved",
                ));
            }
            return Err(not_ported("--fix and --diff"));
        }
        if args.is_empty() {
            return l.lint_repository("");
        }
        if stdin_only {
            return l.lint_stdin(self.stdin);
        }
        l.lint_files(&args, None)
    }

    /// `Main`: runs the command with the arguments, the program name first, and returns the exit status.
    pub fn main(&mut self, args: &[String]) -> i32 {
        if let Some(sub) = args.get(1).filter(|a| matches!(a.as_str(), "run" | "cache" | "update")) {
            self.eprintln(&not_ported(&format!("the subcommand {}", go_quote(sub))).message);
            return EXIT_FAILURE;
        }
        let mut f = match CommandFlags::parse(&args[1.min(args.len())..]) {
            Ok(f) => f,
            Err(e) => {
                self.stderr.write_str(&format!("jactionlint: {e} (try --help)\n"));
                return EXIT_USAGE;
            }
        };
        if f.help {
            self.stdout.write_str(&options::help_text());
            return EXIT_OK;
        }
        if f.version {
            let (os, arch) = go_platform();
            self.stdout.write_str(&format!(
                "{}\n{INSTALLED_FROM}\nbuilt with rustc compiler for {os}/{arch}\n",
                crate::VERSION
            ));
            return EXIT_OK;
        }
        if f.list_rules {
            match jactionlint_config::select::rule_list_output(&f.format) {
                Ok(s) => self.stdout.write_str(&s),
                Err(e) => {
                    self.eprintln(&e);
                    return EXIT_USAGE;
                }
            }
            return EXIT_OK;
        }
        if f.print_config_schema || f.print_output_schema || f.print_facts_schema {
            let n = [f.print_config_schema, f.print_output_schema, f.print_facts_schema].iter().filter(|b| **b).count();
            if n > 1 {
                self.eprintln(
                    "--print-config-schema, --print-output-schema and --print-facts-schema cannot be combined",
                );
                return EXIT_USAGE;
            }
            let schema = if f.print_config_schema {
                jactionlint_config::schema::config_schema()
            } else if f.print_facts_schema {
                jactionlint_data::facts::FACTS_SCHEMA.to_string()
            } else {
                jactionlint_config::schema::output_schema()
            };
            let mut out = self.stdout.clone();
            if let Err(e) = std::io::Write::write_all(&mut out, schema.as_bytes()) {
                self.eprintln(&format!("could not write the schema: {}", gopath::errno_text(&e)));
                return EXIT_FAILURE;
            }
            return EXIT_OK;
        }
        if f.changed("completion") {
            match completion::write_completion(&f.completion) {
                Ok(s) => self.stdout.write_str(&s),
                Err(e) => {
                    self.eprintln(&e.message);
                    return EXIT_USAGE;
                }
            }
            return EXIT_OK;
        }
        if f.changed("explain") {
            match explain::explain_rule(&f.explain) {
                Ok(s) => self.stdout.write_str(&s),
                Err(e) => {
                    self.eprintln(&e.message);
                    return EXIT_USAGE;
                }
            }
            return EXIT_OK;
        }

        let mut opts = LinterOptions {
            verbose: f.verbose,
            debug: f.debug,
            oneline: f.oneline,
            show_rule_ids: f.rule_ids,
            show_doc_urls: f.show_doc_urls,
            show_fix_status: f.show_fix_status,
            finding_context: f.finding_context,
            config_file: f.config_file.clone(),
            format: f.format.clone(),
            stdin_file_name: f.stdin_file_name.clone(),
            working_dir: self.working_dir.clone(),
            baseline_check: f.baseline_check,
            sarif_hide_baselined: f.sarif_hide_baselined,
            ..Default::default()
        };

        match Severity::parse(&f.min_severity) {
            Some(s) if s != Severity::Off => opts.min_severity = s,
            _ => {
                self.eprintln(&format!(
                    "invalid value {} for --min-severity. available values are \"info\", \"warn\" and \"error\"",
                    go_quote(&f.min_severity)
                ));
                return EXIT_USAGE;
            }
        }
        if !f.profile.is_empty() {
            match Profile::parse(&f.profile) {
                Ok(p) => opts.profile = Some(p),
                Err(_) => {
                    self.eprintln(&format!(
                        "invalid value {} for --profile. available values are \"correctness\", \"default\" and \"pedantic\"",
                        go_quote(&f.profile)
                    ));
                    return EXIT_USAGE;
                }
            }
        }
        if f.baseline_write.set && (f.baseline.set || f.no_baseline || f.baseline_check) {
            self.eprintln(
                "--baseline-write cannot be combined with --baseline or --baseline-check: it records every finding",
            );
            return EXIT_USAGE;
        }
        if f.no_ignores {
            if f.baseline.set || f.baseline_check || f.baseline_write.set {
                self.eprintln(
                    "--no-ignores cannot be combined with --baseline, --baseline-check or --baseline-write: it turns the baseline off",
                );
                return EXIT_USAGE;
            }
            opts.no_ignores = true;
        }
        if f.changed("changed-scope") && f.changed_since.is_empty() {
            self.eprintln("--changed-scope can be used only with --changed-since");
            return EXIT_USAGE;
        }
        let mut changed_since = false;
        if f.changed("changed-since") {
            if f.changed_since.is_empty() {
                self.eprintln("--changed-since needs a revision, such as --changed-since origin/main");
                return EXIT_USAGE;
            }
            if !matches!(f.changed_scope.as_str(), "" | "lines" | "files") {
                self.eprintln(&format!(
                    "invalid value {} for --changed-scope. available values are \"lines\" and \"files\"",
                    go_quote(&f.changed_scope)
                ));
                return EXIT_USAGE;
            }
            if f.suggest_timeouts {
                self.eprintln(
                    "--changed-since filters findings and --suggest-timeouts prints no findings, so they cannot be combined",
                );
                return EXIT_USAGE;
            }
            if f.export_facts {
                self.eprintln(
                    "--changed-since filters findings and --export-facts prints no findings but the facts of the whole repository, so they cannot be combined",
                );
                return EXIT_USAGE;
            }
            if f.fix != FixMode::None
                || f.diff
                || f.baseline_write.set
                || f.migrate_ignores
                || f.init_config
                || f.migrate_config
            {
                self.eprintln(
                    "--changed-since only filters what is reported, so it cannot be combined with --fix, --diff, --baseline-write, --migrate-ignores, --init-config or --migrate-config",
                );
                return EXIT_USAGE;
            }
            if f.args.len() == 1 && f.args[0] == "-" {
                self.eprintln("--changed-since cannot be used with stdin because there is no file to compare");
                return EXIT_USAGE;
            }
            changed_since = true;
        }
        for v in &f.select {
            opts.select.extend(v.split(',').map(str::to_string));
        }
        if f.changed("select") && opts.select.is_empty() {
            self.eprintln("--select lists no rule ID");
            return EXIT_USAGE;
        }
        opts.baseline = f.baseline.set;
        opts.baseline_file = f.baseline.value.clone();
        opts.no_baseline = f.no_baseline;
        if f.baseline.set && f.no_baseline {
            self.eprintln("--baseline and --no-baseline cannot be combined");
            return EXIT_USAGE;
        }
        if f.online.set && f.no_online {
            self.eprintln("--online and --no-online cannot be combined");
            return EXIT_USAGE;
        }
        // JACTIONLINT_ONLINE is the default of --online and --no-online: the command line wins
        if !f.online.set && !f.no_online {
            match parse_online_env(&std::env::var(ONLINE_ENV).unwrap_or_default()) {
                Ok((set, off, mode)) => {
                    if set {
                        f.online = options::OnlineFlag { set: true, mode };
                    }
                    if off {
                        f.no_online = true;
                    }
                }
                Err(e) => {
                    self.eprintln(&e);
                    return EXIT_USAGE;
                }
            }
        }
        if f.suggest_timeouts {
            if f.no_online {
                self.eprintln(
                    "--suggest-timeouts reads the runs of the workflows from GitHub, so it cannot be combined with --no-online or JACTIONLINT_ONLINE=0",
                );
                return EXIT_USAGE;
            }
            if f.timeout_history_runs < 1 || f.timeout_history_runs > 100 {
                self.eprintln("--timeout-history-runs must be between 1 and 100");
                return EXIT_USAGE;
            }
            if f.timeout_buffer.is_nan() || f.timeout_buffer < 1.0 || f.timeout_buffer.is_infinite() {
                self.eprintln("--timeout-buffer must be a number of at least 1");
                return EXIT_USAGE;
            }
            f.online.set = true;
        } else if f.changed("timeout-history-runs") || f.changed("timeout-buffer") {
            self.eprintln("--timeout-history-runs and --timeout-buffer can be used only with --suggest-timeouts");
            return EXIT_USAGE;
        }
        opts.ignore_patterns = f.ignore.clone();
        opts.run_hints = !f.no_hints && !hints_disabled_by_env();

        // The online options are checked like v2 does, though the online checks are not ported
        let mut online_opts = OnlineOptions {
            api_url: f.online_api_url.clone(),
            token_env: f.online_token_env.clone(),
            token_file: f.online_token_file.clone(),
            github_com_token_env: f.online_github_com_token_env.clone(),
            github_com_token_file: f.online_github_com_token_file.clone(),
            ..Default::default()
        };
        if f.changed("online-cache-ttl") {
            online_opts.cache_ttl = Some(f.online_cache_ttl);
        }
        if f.changed("online-max-wait") {
            online_opts.max_rate_limit_wait = Some(f.online_max_wait);
        }
        if f.online.set {
            online_opts.mode = f.online.mode;
            online_opts.mode_raw = f.online.mode.as_str().to_string();
            online_opts.mode_set = true;
        }
        if !f.online_allow.is_empty() {
            online_opts.allow = Some(f.online_allow.clone());
        }
        if !f.online_deny.is_empty() {
            online_opts.deny = Some(f.online_deny.clone());
        }
        if let Err(e) = online_opts.validate() {
            self.eprintln(&format!("invalid online option: {e}"));
            return EXIT_USAGE;
        }
        opts.online_off = f.no_online;
        opts.online = f.online.set;

        if let Some(c) = f.color {
            opts.color = c;
        }
        if f.no_color {
            opts.color = ColorOption::Never;
        }

        let mut fix = f.fix;
        if f.diff && fix == FixMode::None {
            fix = FixMode::Safe;
        }
        if !f.fix_rules.is_empty() {
            if fix == FixMode::None {
                self.eprintln("--fix-rules can be used only with --fix or --diff");
                return EXIT_USAGE;
            }
            let mut n = 0;
            for id in f.fix_rules.split(',') {
                let id = id.trim();
                if id.is_empty() {
                    continue;
                }
                if lookup_rule(id).is_none() {
                    self.eprintln(&format!("unknown rule ID {} in --fix-rules{}", go_quote(id), suggest_rule_id(id)));
                    return EXIT_USAGE;
                }
                n += 1;
            }
            if n == 0 {
                self.eprintln(&format!("--fix-rules={} lists no rule ID", go_quote(&f.fix_rules)));
                return EXIT_USAGE;
            }
        }

        // The external tools are not ported: one named on the command line must exist in v2, so it is an error here
        let tools = if f.changed("shellcheck") && !f.shellcheck.is_empty() {
            Some("--shellcheck (the shellcheck integration)")
        } else if f.changed("pyflakes") && !f.pyflakes.is_empty() {
            Some("--pyflakes (the pyflakes integration)")
        } else if !f.shellcheck_rcfile.is_empty() {
            Some("--shellcheck-rcfile (the shellcheck integration)")
        } else if !f.ruff.is_empty() {
            Some("--ruff (the ruff integration)")
        } else {
            None
        };
        let run = Run {
            args: f.args.clone(),
            init_config: f.init_config,
            migrate_config: f.migrate_config,
            migrate_ignores: f.migrate_ignores,
            export_facts: f.export_facts,
            suggest: f.suggest_timeouts,
            fix,
            baseline_write: &f.baseline_write,
            online: f.online.set || online_opts.mode != OnlineMode::Default,
            changed_since,
            tools,
            online_report: !f.online_report.is_empty(),
            working_dir: self.working_dir.clone(),
        };
        match self.run_linter(opts, run) {
            Ok(errs) => exit_status_of(&errs, f.strict_exit),
            Err(e) => {
                self.eprintln(&e.message);
                if e.usage { EXIT_USAGE } else { EXIT_FAILURE }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> (i32, String, String) {
        let (out, ob) = Output::buffer();
        let (err, eb) = Output::buffer();
        let mut stdin = std::io::empty();
        let mut cmd = Command { stdin: &mut stdin, stdout: out, stderr: err, working_dir: String::new() };
        let mut a = vec!["jactionlint".to_string()];
        a.extend(args.iter().map(|s| s.to_string()));
        let code = cmd.main(&a);
        (code, ob.text(), eb.text())
    }

    #[test]
    fn usage_errors() {
        let (code, out, err) = run(&["--nope"]);
        assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
        assert_eq!(err, "jactionlint: unknown option --nope (try --help)\n");
        let (code, _, err) = run(&["--min-severity=off"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.starts_with("invalid value \"off\" for --min-severity"), "{err}");
        let (code, _, err) = run(&["--fix-rules=nope", "--fix"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.starts_with("unknown rule ID \"nope\" in --fix-rules"), "{err}");
    }

    #[test]
    fn print_and_exit() {
        let (code, out, _) = run(&["--help"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.starts_with("Usage: jactionlint"));
        let (code, out, _) = run(&["--version"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.starts_with(crate::VERSION));
        let (code, _, err) = run(&["--print-config-schema", "--print-output-schema"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("cannot be combined"));
    }

    #[test]
    fn not_ported_features_fail() {
        let (code, _, err) = run(&["update"]);
        assert_eq!(code, EXIT_FAILURE);
        assert!(err.contains("not ported"), "{err}");
        // A subcommand stops before its options are read, as docs/rust-port.md says: its help and its options come
        // with its machinery
        for args in [&["cache", "--help"][..], &["run", "-h"], &["cache", "--nope"], &["update", "--min-age=x"]] {
            let (code, out, err) = run(args);
            assert_eq!((code, out.as_str()), (EXIT_FAILURE, ""), "{args:?}");
            let sub = args[0];
            assert!(err.starts_with(&format!("the subcommand \"{sub}\" is not ported")), "{args:?}: {err}");
        }
    }

    /// An external tool or `--online-report` does not stop what runs no rule before it is done: v2 writes the config
    /// or prints the facts with them (the report once the work is done), so the port stops where that work would be.
    #[test]
    fn not_ported_options_stop_after_the_modes_before_them() {
        let d = std::env::temp_dir().join(format!("jactionlint-cli-not-ported-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
        std::fs::write(
            d.join(".github/workflows/ci.yml"),
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        )
        .unwrap();
        let dir = d.to_string_lossy().into_owned();
        let run_in = |args: &[&str]| {
            let (out, ob) = Output::buffer();
            let (err, eb) = Output::buffer();
            let mut stdin = std::io::empty();
            let mut cmd = Command { stdin: &mut stdin, stdout: out, stderr: err, working_dir: dir.clone() };
            let mut a = vec!["jactionlint".to_string()];
            a.extend(args.iter().map(|s| s.to_string()));
            let code = cmd.main(&a);
            (code, ob.text(), eb.text())
        };
        let config = d.join(".github/jactionlint.yaml");

        // A tool runs with the rules only
        for tool in ["--shellcheck=shellcheck", "--ruff=ruff"] {
            let (code, out, err) = run_in(&["--init-config", tool]);
            assert_eq!((code, err.as_str()), (EXIT_OK, ""), "{tool}: {out}");
            assert!(config.exists(), "{tool}");
            std::fs::remove_file(&config).unwrap();
            let (code, out, err) = run_in(&["--export-facts", tool]);
            assert_eq!((code, err.as_str()), (EXIT_OK, ""), "{tool}");
            assert!(out.contains(".github/workflows/ci.yml"), "{tool}: {out}");
            let (code, _, err) = run_in(&[tool]);
            assert_eq!(code, EXIT_FAILURE, "{tool}");
            assert!(err.contains("integration) is not ported"), "{tool}: {err}");
        }

        // The report is written when the work is done
        let (code, _, err) = run_in(&["--init-config", "--online-report=report.json"]);
        assert_eq!(code, EXIT_FAILURE);
        assert!(err.starts_with("--online-report is not ported"), "{err}");
        assert!(config.exists());
        let (code, out, err) = run_in(&["--export-facts", "--online-report=report.json"]);
        assert_eq!(code, EXIT_FAILURE);
        assert!(err.starts_with("--online-report is not ported"), "{err}");
        assert!(out.contains(".github/workflows/ci.yml"), "{out}");
        // A mistake of the command line is still told first
        let (code, _, err) = run_in(&["--export-facts", "--suggest-timeouts", "--online-report=report.json"]);
        assert_eq!(code, EXIT_USAGE, "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn args_which_are_not_utf8_are_refused() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let os = |b: &[u8]| OsString::from_vec(b.to_vec());
        assert_eq!(args_from_os([os(b"jactionlint"), os(b"ci.yml")]), Ok(vec!["jactionlint".into(), "ci.yml".into()]));
        assert_eq!(
            args_from_os([os(b"jactionlint"), os(b"bad\xff.yml")]),
            Err(r#"jactionlint: the argument "bad\xFF.yml" is not valid UTF-8 (try --help)"#.to_string())
        );
        assert_eq!(args_from_os([os(b"jaction\xfflint")]), Ok(vec!["jaction\u{FFFD}lint".into()]));
    }

    #[test]
    fn online_env() {
        assert_eq!(parse_online_env(" 0 "), Ok((false, true, OnlineMode::Default)));
        assert_eq!(parse_online_env("cache"), Ok((true, false, OnlineMode::Cache)));
        assert!(parse_online_env(",").unwrap_err().contains("has no mode"));
    }
}
