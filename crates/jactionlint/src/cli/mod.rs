//! The port of command.go: the command line of jactionlint. [`Command::main`] parses the arguments with usage-rs
//! ([`options`] declares them), runs what they ask for and returns the exit status.

pub mod completion;
pub mod explain;
pub mod options;
mod run;
pub mod update;

use std::io::Read;

use jactionlint_config::gopath;
use jactionlint_config::online::{OnlineMode, OnlineOptions};
use jactionlint_config::registry::{Profile, lookup_rule};
use jactionlint_config::rules::suggest_rule_id;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Error, Severity};

use crate::format::summary::count_noun;
use crate::linter::fix::{FixOptions, FixResult};
use crate::linter::hint::hints_disabled_by_env;
use crate::linter::timeouts::TimeoutOptions;
use crate::linter::{ColorOption, LintError, Linter, LinterOptions};
use crate::output::Output;
use options::{Cli, Commands, FixMode, Parsed};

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

/// `installedFrom`, which v2 sets with `-ldflags -X`: the release workflow (release-v3.yaml) builds with
/// `JACTIONLINT_INSTALLED_FROM` set to "installed by downloading from release page" or "installed from PyPI".
const INSTALLED_FROM: &str = match option_env!("JACTIONLINT_INSTALLED_FROM") {
    Some(s) => s,
    None => "installed by building from source",
};

/// `onlineEnvName`.
const ONLINE_ENV: &str = "JACTIONLINT_ONLINE";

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
    suggest: Option<TimeoutOptions>,
    fix: FixMode,
    /// `--diff`: the fixes are printed as a diff, not written
    diff: bool,
    /// `--fix-rules`
    fix_rules: Vec<String>,
    /// `--baseline-write`, with its file when one is given
    baseline_write: Option<&'a str>,
    online_report: String,
    working_dir: String,
}

/// The command, with the streams it reads and writes.
pub struct Command<'a> {
    pub stdin: &'a mut dyn Read,
    pub stdout: Output,
    pub stderr: Output,
    /// The working directory, the one of the process when empty.
    pub working_dir: String,
    /// `onRulesCreated`: passed to [`LinterOptions::on_rules_created`]. Tests use it to add rules with fixes.
    pub on_rules_created: Option<CommandRulesHook>,
}

/// The hook of [`Command::on_rules_created`], which every run of the command shares.
pub type CommandRulesHook = std::sync::Arc<
    dyn Fn(Vec<Box<dyn jactionlint_rules::Rule>>) -> Vec<Box<dyn jactionlint_rules::Rule>> + Send + Sync,
>;

impl Command<'_> {
    fn eprintln(&self, s: &str) {
        self.stderr.write_str(&format!("{s}\n"));
    }

    /// `runLinter`, with the number of the lookups which were skipped when `--online=strict` fails the run.
    fn run_linter(
        &mut self,
        opts: LinterOptions,
        r: Run,
        fixed: &mut Option<FixResult>,
    ) -> (Result<Vec<Error>, LintError>, usize) {
        let format = opts.format.clone();
        let l = match Linter::new(self.stdout.clone(), self.stderr.clone(), opts) {
            Ok(l) => l,
            Err(e) => return (Err(e), 0),
        };
        let report = r.online_report.clone();
        let res = self.run_with(&l, &format, r, fixed);
        let failed = if l.online_failed() { l.online_skipped() } else { 0 };
        if !report.is_empty()
            && let Err(e) = l.write_online_report(&report)
        {
            self.eprintln(&format!("could not write --online-report: {}", e.message));
        }
        (res, failed)
    }

    fn run_with(
        &mut self,
        l: &Linter,
        format: &str,
        r: Run,
        fixed: &mut Option<FixResult>,
    ) -> Result<Vec<Error>, LintError> {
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
            if r.suggest.is_some() {
                return Err(LintError::usage(
                    "--export-facts and --suggest-timeouts print different documents, so they cannot be combined",
                ));
            }
            if stdin_only {
                return Err(LintError::usage(
                    "--export-facts cannot be used with stdin because the facts are about the files of a repository",
                ));
            }
            if r.fix != FixMode::None || r.baseline_write.is_some() || r.migrate_ignores {
                return Err(LintError::usage(
                    "--export-facts cannot be combined with --fix, --diff, --baseline-write or --migrate-ignores: it only reads",
                ));
            }
            let facts = l.export_facts(&r.args, None)?;
            self.stdout.write_str(&facts.marshal());
            return Ok(Vec::new());
        }
        if let Some(suggest) = r.suggest {
            if stdin_only {
                return Err(LintError::usage(
                    "--suggest-timeouts cannot be used with stdin because the report is about the workflows of a repository",
                ));
            }
            if r.fix != FixMode::None || r.baseline_write.is_some() || r.migrate_ignores {
                return Err(LintError::usage(
                    "--suggest-timeouts cannot be combined with --fix, --diff, --baseline-write or --migrate-ignores: it only reads",
                ));
            }
            if !format.is_empty() && format != "text" && format != "json" {
                return Err(LintError::usage("--suggest-timeouts prints the formats text and json only"));
            }
            let rep = l.suggest_timeouts(&r.args, None, suggest)?;
            self.stdout.write_str(&if format == "json" { rep.json() } else { rep.text() });
            return Ok(Vec::new());
        }

        let mut args = r.args;
        if !args.is_empty() && !stdin_only && !r.migrate_ignores {
            // The lock file goes with the workflows of its repository, as it does when the whole repository is linted
            args = l.with_actions_lock_files(args)?;
        }

        if let Some(baseline_file) = r.baseline_write {
            if stdin_only {
                return Err(LintError::usage(
                    "--baseline-write cannot be used with stdin because the baseline would not know the file",
                ));
            }
            if r.fix != FixMode::None {
                return Err(LintError::usage("--baseline-write cannot be combined with --fix"));
            }
            let res = l.write_baseline(&args, baseline_file)?;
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
            let mode = if r.fix == FixMode::Unsafe {
                jactionlint_fix::FixMode::Unsafe
            } else {
                jactionlint_fix::FixMode::Safe
            };
            let fo = FixOptions { mode, rules: r.fix_rules, dry_run: r.diff, max_passes: 0 };
            let res = if args.is_empty() { l.fix_repository("", &fo)? } else { l.fix_files(&args, None, &fo)? };
            let errs = res.errors.clone();
            *fixed = Some(res);
            return Ok(errs);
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
        let cli = match options::parse(
            args.get(1..).unwrap_or_default(),
            self.stdout.is_terminal(),
            self.stderr.is_terminal(),
        ) {
            Parsed::Cli(cli) => cli,
            Parsed::Stdout(s) => {
                self.stdout.write_str(&s);
                return EXIT_OK;
            }
            Parsed::Stderr(s) => {
                self.stderr.write_str(&s);
                return EXIT_USAGE;
            }
        };
        let Cli { version, common, lint, files, command, .. } = *cli;
        match command {
            Some(Commands::Run(o)) => return run::run(*o, &self.stdout, &self.stderr),
            Some(Commands::Cache(o)) => return run::cache(o, &self.stdout, &self.stderr),
            Some(Commands::Update(o)) => return self.update_main(*o),
            None => {}
        }
        if version {
            let (os, arch) = go_platform();
            self.stdout.write_str(&format!(
                "{}\n{INSTALLED_FROM}\nbuilt with rustc compiler for {os}/{arch}\n",
                crate::VERSION
            ));
            return EXIT_OK;
        }
        self.lint_main(common, lint, files)
    }

    /// The options of the linter that `update` shares, as [`LinterOptions`]. The error is the message of an invalid
    /// value, a usage error.
    fn linter_options(&self, c: &options::Common) -> Result<LinterOptions, String> {
        let mut opts = LinterOptions {
            verbose: c.verbose,
            debug: c.debug,
            oneline: c.oneline,
            show_rule_ids: c.rule_ids,
            show_doc_urls: c.show_doc_urls,
            show_fix_status: c.show_fix_status,
            finding_context: c.finding_context,
            config_file: c.config_file.clone().unwrap_or_default(),
            format: c.format.clone().unwrap_or_default(),
            stdin_file_name: c.stdin_filename.clone().unwrap_or_else(|| "<stdin>".to_string()),
            working_dir: self.working_dir.clone(),
            baseline_check: c.baseline_check,
            sarif_hide_baselined: c.sarif_hide_baselined,
            shellcheck: c.shellcheck.clone().unwrap_or_else(|| "shellcheck".to_string()),
            pyflakes: c.pyflakes.clone().unwrap_or_else(|| "pyflakes".to_string()),
            ruff: c.ruff.clone().unwrap_or_default(),
            shellcheck_rc_file: c.shellcheck_rcfile.clone().unwrap_or_default(),
            ..Default::default()
        };
        // A command the user named must exist: the default is looked up on PATH and a missing one only costs a note
        opts.shellcheck_required = c.shellcheck.is_some() && !opts.shellcheck.is_empty();
        opts.pyflakes_required = c.pyflakes.is_some() && !opts.pyflakes.is_empty();
        let min_severity = c.min_severity.as_deref().unwrap_or("info");
        match Severity::parse(min_severity) {
            Some(s) if s != Severity::Off => opts.min_severity = s,
            _ => {
                return Err(format!(
                    "invalid value {} for --min-severity. available values are \"info\", \"warn\" and \"error\"",
                    go_quote(min_severity)
                ));
            }
        }
        if let Some(p) = c.profile.as_deref().filter(|p| !p.is_empty()) {
            match Profile::parse(p) {
                Ok(p) => opts.profile = Some(p),
                Err(_) => {
                    return Err(format!(
                        "invalid value {} for --profile. available values are \"correctness\", \"default\" and \"pedantic\"",
                        go_quote(p)
                    ));
                }
            }
        }
        opts.ignore_patterns = c.ignore.clone();
        if let Some(o) = c.color {
            opts.color = o.0;
        }
        if c.no_color {
            opts.color = ColorOption::Never;
        }
        Ok(opts)
    }

    /// The online options of the command line that `update` shares, and the mode of `--online`.
    fn online_options(c: &options::Common) -> OnlineOptions {
        let mut online_opts = OnlineOptions {
            api_url: c.online_api_url.clone().unwrap_or_default(),
            token_env: c.online_token_env.clone().unwrap_or_default(),
            token_file: c.online_token_file.clone().unwrap_or_default(),
            github_com_token_env: c.online_github_com_token_env.clone().unwrap_or_default(),
            github_com_token_file: c.online_github_com_token_file.clone().unwrap_or_default(),
            ..Default::default()
        };
        online_opts.cache_ttl = c.online_cache_ttl.map(|d| d.0);
        online_opts.github_com_fallback = c.online_github_com_fallback.map(|b| b.0);
        online_opts.max_rate_limit_wait = c.online_max_wait.map(|d| d.0);
        let allow = options::split_list(&c.online_allow);
        if !allow.is_empty() {
            online_opts.allow = Some(allow);
        }
        let deny = options::split_list(&c.online_deny);
        if !deny.is_empty() {
            online_opts.deny = Some(deny);
        }
        online_opts
    }

    /// Runs the linter, or the option that prints and exits, and returns the exit status.
    fn lint_main(&mut self, c: options::Common, f: options::LintOnly, files: Vec<String>) -> i32 {
        if f.list_rules {
            match jactionlint_config::select::rule_list_output(c.format.as_deref().unwrap_or_default()) {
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
        if let Some(shell) = &f.completion {
            match completion::write_completion(shell) {
                Ok(s) => self.stdout.write_str(&s),
                Err(e) => {
                    self.eprintln(&e.message);
                    return EXIT_USAGE;
                }
            }
            return EXIT_OK;
        }
        if let Some(id) = &f.explain {
            match explain::explain_rule(id) {
                Ok(s) => self.stdout.write_str(&s),
                Err(e) => {
                    self.eprintln(&e.message);
                    return EXIT_USAGE;
                }
            }
            return EXIT_OK;
        }

        let mut opts = match self.linter_options(&c) {
            Ok(o) => o,
            Err(e) => {
                self.eprintln(&e);
                return EXIT_USAGE;
            }
        };
        if let Some(h) = self.on_rules_created.clone() {
            opts.on_rules_created = Some(Box::new(move |rules| h(rules)));
        }
        let baseline = f.baseline.as_ref().map(|v| v.as_ref().map(|b| b.0.as_str()).unwrap_or_default());
        let baseline_write = f.baseline_write.as_ref().map(|v| v.as_ref().map(|b| b.0.as_str()).unwrap_or_default());
        if baseline_write.is_some() && (baseline.is_some() || f.no_baseline || c.baseline_check) {
            self.eprintln(
                "--baseline-write cannot be combined with --baseline or --baseline-check: it records every finding",
            );
            return EXIT_USAGE;
        }
        if f.no_ignores {
            if baseline.is_some() || c.baseline_check || baseline_write.is_some() {
                self.eprintln(
                    "--no-ignores cannot be combined with --baseline, --baseline-check or --baseline-write: it turns the baseline off",
                );
                return EXIT_USAGE;
            }
            opts.no_ignores = true;
        }
        let fix_mode = f.fix.map_or(FixMode::None, |m| m.0);
        let changed_since = c.changed_since.clone().unwrap_or_default();
        let changed_scope = c.changed_scope.clone().unwrap_or_default();
        if c.changed_scope.is_some() && changed_since.is_empty() {
            self.eprintln("--changed-scope can be used only with --changed-since");
            return EXIT_USAGE;
        }
        if c.changed_since.is_some() {
            if changed_since.is_empty() {
                self.eprintln("--changed-since needs a revision, such as --changed-since origin/main");
                return EXIT_USAGE;
            }
            if !matches!(changed_scope.as_str(), "" | "lines" | "files") {
                self.eprintln(&format!(
                    "invalid value {} for --changed-scope. available values are \"lines\" and \"files\"",
                    go_quote(&changed_scope)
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
            if fix_mode != FixMode::None
                || f.diff
                || baseline_write.is_some()
                || f.migrate_ignores
                || f.init_config
                || f.migrate_config
            {
                self.eprintln(
                    "--changed-since only filters what is reported, so it cannot be combined with --fix, --diff, --baseline-write, --migrate-ignores, --init-config or --migrate-config",
                );
                return EXIT_USAGE;
            }
            if files.len() == 1 && files[0] == "-" {
                self.eprintln("--changed-since cannot be used with stdin because there is no file to compare");
                return EXIT_USAGE;
            }
            opts.changed_since = changed_since;
            opts.changed_scope = changed_scope;
        }
        for v in &f.select {
            opts.select.extend(v.split(',').map(str::to_string));
        }
        if !f.select.is_empty() && opts.select.is_empty() {
            self.eprintln("--select lists no rule ID");
            return EXIT_USAGE;
        }
        opts.baseline = baseline.is_some();
        opts.baseline_file = baseline.unwrap_or_default().to_string();
        opts.no_baseline = f.no_baseline;
        if baseline.is_some() && f.no_baseline {
            self.eprintln("--baseline and --no-baseline cannot be combined");
            return EXIT_USAGE;
        }
        let mut online = c.online.map(|m| m.0);
        let mut no_online = f.no_online;
        if online.is_some() && no_online {
            self.eprintln("--online and --no-online cannot be combined");
            return EXIT_USAGE;
        }
        // JACTIONLINT_ONLINE is the default of --online and --no-online: the command line wins
        if online.is_none() && !no_online {
            match parse_online_env(&std::env::var(ONLINE_ENV).unwrap_or_default()) {
                Ok((set, off, mode)) => {
                    if set {
                        online = Some(mode);
                    }
                    if off {
                        no_online = true;
                    }
                }
                Err(e) => {
                    self.eprintln(&e);
                    return EXIT_USAGE;
                }
            }
        }
        let timeout_history_runs = f.timeout_history_runs.map_or(options::DEFAULT_TIMEOUT_HISTORY_RUNS, |n| n.0);
        let timeout_buffer = f.timeout_buffer.map_or(options::DEFAULT_TIMEOUT_BUFFER, |n| n.0);
        if f.suggest_timeouts {
            if no_online {
                self.eprintln(
                    "--suggest-timeouts reads the runs of the workflows from GitHub, so it cannot be combined with --no-online or JACTIONLINT_ONLINE=0",
                );
                return EXIT_USAGE;
            }
            if !(1..=100).contains(&timeout_history_runs) {
                self.eprintln("--timeout-history-runs must be between 1 and 100");
                return EXIT_USAGE;
            }
            if timeout_buffer.is_nan() || timeout_buffer < 1.0 || timeout_buffer.is_infinite() {
                self.eprintln("--timeout-buffer must be a number of at least 1");
                return EXIT_USAGE;
            }
            online.get_or_insert(OnlineMode::Default);
        } else if f.timeout_history_runs.is_some() || f.timeout_buffer.is_some() {
            self.eprintln("--timeout-history-runs and --timeout-buffer can be used only with --suggest-timeouts");
            return EXIT_USAGE;
        }
        opts.run_hints = !f.no_hints && !hints_disabled_by_env();

        let mut online_opts = Self::online_options(&c);
        if let Some(mode) = online {
            online_opts.mode = mode;
            online_opts.mode_raw = mode.as_str().to_string();
            online_opts.mode_set = true;
        }
        if let Err(e) = online_opts.validate() {
            self.eprintln(&format!("invalid online option: {e}"));
            return EXIT_USAGE;
        }
        opts.online_off = no_online;
        opts.online = online.is_some();
        opts.online_options = online_opts;

        let mut fix = fix_mode;
        if f.diff && fix == FixMode::None {
            fix = FixMode::Safe;
        }
        let mut fix_rules = Vec::new();
        if let Some(list) = &f.fix_rules
            && !list.is_empty()
        {
            if fix == FixMode::None {
                self.eprintln("--fix-rules can be used only with --fix or --diff");
                return EXIT_USAGE;
            }
            for id in list.split(',') {
                let id = id.trim();
                if id.is_empty() {
                    continue;
                }
                if lookup_rule(id).is_none() {
                    self.eprintln(&format!("unknown rule ID {} in --fix-rules{}", go_quote(id), suggest_rule_id(id)));
                    return EXIT_USAGE;
                }
                fix_rules.push(id.to_string());
            }
            if fix_rules.is_empty() {
                self.eprintln(&format!("--fix-rules={} lists no rule ID", go_quote(list)));
                return EXIT_USAGE;
            }
        }

        let run = Run {
            args: files,
            init_config: f.init_config,
            migrate_config: f.migrate_config,
            migrate_ignores: f.migrate_ignores,
            export_facts: f.export_facts,
            suggest: f
                .suggest_timeouts
                .then_some(TimeoutOptions { runs: timeout_history_runs as usize, buffer: timeout_buffer }),
            fix,
            diff: f.diff,
            fix_rules,
            baseline_write,
            online_report: f.online_report.clone().unwrap_or_default(),
            working_dir: self.working_dir.clone(),
        };
        let mut fixed = None;
        let (res, online_failed) = self.run_linter(opts, run, &mut fixed);
        let errs = match res {
            Ok(errs) => errs,
            Err(e) => {
                self.eprintln(&e.message);
                return if e.usage { EXIT_USAGE } else { EXIT_FAILURE };
            }
        };
        if online_failed > 0 {
            // Printed before the early return of a refused fix: the lookups were skipped either way
            self.eprintln(&format!(
                "online=strict: {online_failed} GitHub lookups were skipped, so the online checks are incomplete"
            ));
        }
        if fixed.as_ref().is_some_and(|r| !r.failures.is_empty()) {
            return EXIT_FAILURE;
        }
        if online_failed > 0 {
            return EXIT_FAILURE;
        }
        if f.diff && fixed.as_ref().is_some_and(|r| !r.diff.is_empty()) {
            return EXIT_PROBLEMS;
        }
        exit_status_of(&errs, f.strict_exit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> (i32, String, String) {
        let (out, ob) = Output::buffer();
        let (err, eb) = Output::buffer();
        let mut stdin = std::io::empty();
        let mut cmd =
            Command { stdin: &mut stdin, stdout: out, stderr: err, working_dir: String::new(), on_rules_created: None };
        let mut a = vec!["jactionlint".to_string()];
        a.extend(args.iter().map(|s| s.to_string()));
        let code = cmd.main(&a);
        (code, ob.text(), eb.text())
    }

    #[test]
    fn usage_errors() {
        let (code, out, err) = run(&["--nope"]);
        assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
        assert!(err.starts_with("error: unexpected argument '--nope' found\n"), "{err}");
        assert!(err.ends_with("For more information, try '--help'.\n"), "{err}");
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
        assert!(out.starts_with("jactionlint is a linter"), "{out}");
        assert!(out.contains("Usage: jactionlint"), "{out}");
        let (code, out, _) = run(&["--version"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.starts_with(crate::VERSION));
        let (code, _, err) = run(&["--print-config-schema", "--print-output-schema"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("cannot be combined"));
    }

    /// `--online-report` does not change what runs no rule: v2 writes the config or prints the facts with it, and
    /// writes the report once that work is done. (A tool named on the command line is looked up first, as in v2.)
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
            let mut cmd = Command {
                stdin: &mut stdin,
                stdout: out,
                stderr: err,
                working_dir: dir.clone(),
                on_rules_created: None,
            };
            let mut a = vec!["jactionlint".to_string()];
            a.extend(args.iter().map(|s| s.to_string()));
            let code = cmd.main(&a);
            (code, ob.text(), eb.text())
        };
        let config = d.join(".github/jactionlint.yaml");

        // The report is written when the work is done, whatever the work was
        let report = d.join("report.json");
        let report_arg = format!("--online-report={}", report.display());
        let (code, _, err) = run_in(&["--init-config", &report_arg]);
        assert_eq!((code, err.as_str()), (EXIT_OK, ""));
        assert!(config.exists());
        assert!(report.exists());
        std::fs::remove_file(&report).unwrap();
        let (code, out, err) = run_in(&["--export-facts", &report_arg]);
        assert_eq!((code, err.as_str()), (EXIT_OK, ""));
        assert!(out.contains(".github/workflows/ci.yml"), "{out}");
        assert!(report.exists());
        // A mistake of the command line is still told first, and the report written after it, as in v2
        std::fs::remove_file(&report).unwrap();
        let (code, _, err) = run_in(&["--export-facts", "--suggest-timeouts", &report_arg]);
        assert_eq!(code, EXIT_USAGE, "{err}");
        assert!(report.exists());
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
