//! The port of linter.go: the [`Linter`], which checks files with the parsers and the rules, applies the ignores, the
//! baseline and the minimum severity, and prints the findings.
//!
//! The files of a run are checked in parallel, each by one thread from the parse to the findings; what the files share
//! (the projects, the configurations, the call graphs, the state of the ignores and of the baseline) is behind locks.

mod baseline;
pub mod changed_since;
pub(crate) mod context;
mod dependabot;
pub mod fix;
mod generated;
pub mod hint;
mod ignores;
pub mod image_pin;
mod immutable;
pub mod online;
pub mod pin;
mod required_checks;
pub mod timeouts;
pub mod update;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use arbitre_config::baseline::BaselineFlags;
use arbitre_config::ignores::ScopeIndex;
use arbitre_config::inline_ignore::{InlineIgnores, drop_fixes_changing_yaml};
use arbitre_config::registry::{Profile, RuleGroup, lookup_rule};
use arbitre_config::select::{parse_select, select_rules};
use arbitre_config::{
    Config, IgnorePattern, PathConfig, gopath, ignore_patterns_match, load_global_config, read_config_file,
};
use arbitre_core::gofmt::go_quote;
use arbitre_core::time::Instant;
use arbitre_core::{Error, Severity, error};
use arbitre_rules::external::{ConcurrentProcess, ExternalEnv, ExternalTools};
use arbitre_rules::support::action_metadata::{LocalActionsCache, LocalActionsCacheFactory};
use arbitre_rules::support::reusable_workflow::{LocalReusableWorkflowCache, LocalReusableWorkflowCacheFactory};
use arbitre_rules::{DebugLog, Rule, RuleEnv, Visitor, new_builtin_rules, ported_rule_ids};
use arbitre_workflow::ast::Workflow;
use arbitre_workflow::graph::{CallGraph, project_workflow_files};

pub use baseline::WriteBaselineResult;
use baseline::{LinterBaseline, SharedBaseline};
use context::FindingContext;
use ignores::IgnoreRun;
use required_checks::RequiredChecksRun;

use crate::diagnostic::{fill_region, source_lines};
use crate::format::{FileResult, PrintError, Printer, PrinterOptions, RunInfo};
use crate::output::Output;
use crate::project::{Project, Projects, is_actions_lock_path, is_dependabot_path};

/// `LogLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LogLevel {
    #[default]
    None,
    Verbose,
    Debug,
}

/// `ColorOptionKind`: when the text formats have colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ColorOption {
    /// On a terminal, unless `NO_COLOR` is set or `TERM` is `dumb`.
    #[default]
    Auto,
    Always,
    Never,
}

/// What the rules of a file are handed to before they run (`OnRulesCreated`), to add or remove rules.
pub type RulesHook = Box<dyn Fn(Vec<Box<dyn Rule>>) -> Vec<Box<dyn Rule>> + Send + Sync>;

/// What the rules of a Dependabot configuration are handed to before they run (`OnDependabotRulesCreated`).
pub type DependabotRulesHook = Box<
    dyn Fn(
            Vec<Box<dyn arbitre_rules::dependabot::DependabotRule>>,
        ) -> Vec<Box<dyn arbitre_rules::dependabot::DependabotRule>>
        + Send
        + Sync,
>;

/// `LinterOptions`: what the command line asks of the linter. The default value is a run with the defaults.
#[derive(Default)]
pub struct LinterOptions {
    pub verbose: bool,
    pub debug: bool,
    pub color: ColorOption,
    /// One line per finding, as `--format oneline`.
    pub oneline: bool,
    /// Accepted for compatibility: the text format always ends a finding with its rule ID.
    pub show_rule_ids: bool,
    /// `--select`: report only these rule IDs, also those the profile does not run.
    pub select: Vec<String>,
    /// `--no-ignores`: apply no ignore comment, no ignore of the configuration and no baseline.
    pub no_ignores: bool,
    pub show_doc_urls: bool,
    pub show_fix_status: bool,
    /// `--finding-context`: the events and the permissions of the token on each finding.
    pub finding_context: bool,
    /// `--ignore`: patterns of the findings to ignore.
    pub ignore_patterns: Vec<String>,
    /// `--config-file`.
    pub config_file: String,
    /// A configuration to use instead of reading one. `config_file` wins.
    pub config: Option<Config>,
    pub format: String,
    /// The name of the input read from stdin; `<stdin>` when empty.
    pub stdin_file_name: String,
    /// The working directory; the one of the process when empty.
    pub working_dir: String,
    /// Hide the findings less severe than this. `Off` shows every finding.
    pub min_severity: Severity,
    /// `--online` turns the online checks on: the rules which ask GitHub (see [`LinterOptions::github_client`]).
    pub online: bool,
    /// `--no-online`: the configuration cannot turn the online checks on. It wins over `online`.
    pub online_off: bool,
    /// `GitHubClient`: replaces the built-in client of the GitHub API (the fixture client of the tests). It implies
    /// nothing by itself: the online rules need `online` or the configuration.
    pub github_client: Option<Arc<dyn arbitre_github::GitHubClient>>,
    /// `OnlineCacheTTL` in nanoseconds: how long the built-in client uses a cached answer without asking again.
    /// Zero means one hour, a negative value revalidates every answer.
    pub online_cache_ttl: i64,
    /// `OnlineOptions`: the online options of the command line, over the "online-options" of the configuration. A
    /// mode other than the default turns the online checks on.
    pub online_options: arbitre_config::online::OnlineOptions,
    /// `Context`: stops the online lookups when it is canceled.
    pub online_ctx: Option<arbitre_github::Ctx>,
    /// `--profile`: the profile of every file, whatever the configuration says.
    pub profile: Option<Profile>,
    /// The current time, for the expiry of the ignores; the clock when `None`.
    pub now: Option<SystemTime>,
    pub on_rules_created: Option<RulesHook>,
    /// `OnDependabotRulesCreated`: like `on_rules_created`, for the rules of Dependabot configurations.
    pub on_dependabot_rules_created: Option<DependabotRulesHook>,
    /// `--baseline`.
    pub baseline: bool,
    /// `--baseline=FILE`, relative to the working directory.
    pub baseline_file: String,
    pub no_baseline: bool,
    pub baseline_check: bool,
    pub sarif_hide_baselined: bool,
    /// Print the hint after a run with many findings, when stderr is read by a person.
    pub run_hints: bool,
    /// The command of shellcheck: a name, a path or a command line. Empty turns the rule off.
    pub shellcheck: String,
    /// The command of pyflakes. Empty turns the rule off.
    pub pyflakes: String,
    /// `--shellcheck` or `--pyflakes` was given: the linter fails when the command cannot be found.
    pub shellcheck_required: bool,
    pub pyflakes_required: bool,
    /// `--shellcheck-rcfile`: a shellcheckrc to read instead of `--norc`, relative to the working directory.
    pub shellcheck_rc_file: String,
    /// `--ruff`: the command of ruff, which checks the Python scripts instead of pyflakes.
    pub ruff: String,
    /// `--changed-since`: report only the findings on what changed since the revision.
    pub changed_since: String,
    /// `--changed-scope`: "lines" (the default) or "files".
    pub changed_scope: String,
}

/// The online part of the options, for [`online::OnlineSettings::new`].
fn opts_online_part(o: &LinterOptions) -> LinterOptions {
    LinterOptions {
        online: o.online,
        online_off: o.online_off,
        github_client: o.github_client.clone(),
        online_cache_ttl: o.online_cache_ttl,
        online_ctx: o.online_ctx.clone(),
        ..Default::default()
    }
}

/// An error which stops the run. `usage` is set when the value of an option is the cause (exit status 2 instead of 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintError {
    pub message: String,
    pub usage: bool,
}

impl LintError {
    pub fn new(message: impl Into<String>) -> LintError {
        LintError { message: message.into(), usage: false }
    }

    pub fn usage(message: impl Into<String>) -> LintError {
        LintError { message: message.into(), usage: true }
    }
}

impl std::fmt::Display for LintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LintError {}

impl From<String> for LintError {
    fn from(message: String) -> LintError {
        LintError::new(message)
    }
}

/// A Go template of v2 in `--format` which Tera parses but cannot run is a wrong option (status 2), as one which Tera
/// does not parse is; any other failure to print stops the run (status 3), as in v2.
impl From<PrintError> for LintError {
    fn from(e: PrintError) -> LintError {
        if e.go_template() { LintError::usage(e.0) } else { LintError::new(e.0) }
    }
}

/// The configuration of a file, `None` for the defaults. Configurations are told apart by their address, like the
/// `*Config` keys of the maps of v2.
type Cfg = Option<Arc<Config>>;

fn cfg_key(c: &Cfg) -> usize {
    c.as_ref().map_or(0, |c| Arc::as_ptr(c) as usize)
}

/// The configuration that stands for none: the default profile and no rule settings.
fn default_config() -> &'static Config {
    static D: OnceLock<Config> = OnceLock::new();
    D.get_or_init(Config::default)
}

fn or_default(c: &Cfg) -> &Config {
    match c {
        Some(c) => c,
        None => default_config(),
    }
}

/// `Linter`: checks workflow files, prints the findings and returns them.
pub struct Linter {
    projects: Mutex<Projects>,
    out: Output,
    log_out: Output,
    log_level: LogLevel,
    printer: Printer,
    finding_ctx: bool,
    ignore_pats: Vec<IgnorePattern>,
    now: Option<SystemTime>,
    ignore_run: Mutex<IgnoreRun>,
    stdin: String,
    default_config: Cfg,
    global_config: Cfg,
    cwd: String,
    on_rules_created: Option<RulesHook>,
    on_dependabot_rules_created: Option<DependabotRulesHook>,
    config_file: String,
    min_severity: Severity,
    /// Set when a configuration which a linted file uses has `strict-exit: true`.
    strict_exit_by_config: std::sync::atomic::AtomicBool,
    online: online::OnlineSettings,
    baseline: LinterBaseline,
    warned_once: Mutex<BTreeSet<String>>,
    profile: Option<Profile>,
    profiled: Mutex<HashMap<usize, Arc<Config>>>,
    selected: Mutex<HashMap<usize, Arc<Config>>>,
    select_ids: Option<BTreeSet<String>>,
    no_ignores: bool,
    warned: Mutex<HashSet<usize>>,
    graphs: Mutex<HashMap<String, Arc<OnceLock<CallGraph>>>>,
    /// The Actions lock files of the repositories, by root (`locks`).
    locks: Mutex<HashMap<String, dependabot::LockSlot>>,
    run_hints: bool,
    hint_baseline: AtomicBool,
    hint_beyond_correctness: AtomicBool,
    notes: Arc<Mutex<Vec<String>>>,
    /// The ID and the message of the findings which describe a thing many files share (`sharedFindings`).
    shared: Mutex<HashSet<(String, String)>>,
    /// The rule IDs which the port does not report yet. They count as rules which did not run, so that an ignore or
    /// a baseline entry of one is not reported as unused.
    unported: BTreeSet<String>,
    /// The workflows of each repository, read once per run for unreachable-required-check (`checkWorkflows`, see
    /// `check_workflows_of`).
    check_workflows: Mutex<CheckWorkflowsByRoot>,
    /// The configurations which declare "required-checks" in the run (`requiredChecks`).
    required_checks: Mutex<RequiredChecksRun>,
    /// The commands of shellcheck, pyflakes and ruff, after `--select`.
    shellcheck: String,
    pyflakes: String,
    ruff: String,
    shellcheck_rc: String,
    /// Whether shellcheck, pyflakes and node ran in this run (`tools`).
    tools: Arc<ExternalTools>,
    /// The notes about the tools were printed (`toolNoted`).
    tool_noted: AtomicBool,
    /// `--changed-since`, `None` when it is off.
    changed: Option<changed_since::ChangedFilter>,
}

/// The workflows of the repositories by their root, read once.
type CheckWorkflowsByRoot =
    HashMap<String, Arc<OnceLock<Arc<arbitre_rules::rules::required_checks::CheckWorkflowFiles>>>>;

/// Whether the colors of the text formats are on, as fatih/color decides: `--color=always` forces them, and otherwise
/// `NO_COLOR`, `TERM=dumb` and an output which is not a terminal turn them off.
fn colors_on(opt: ColorOption, out: &Output) -> bool {
    match opt {
        ColorOption::Never => false,
        ColorOption::Always => true,
        ColorOption::Auto => {
            !(std::env::var("NO_COLOR").is_ok_and(|v| !v.is_empty())
                || std::env::var("TERM").is_ok_and(|t| t == "dumb")
                || !out.is_terminal())
        }
    }
}

impl Linter {
    /// `NewLinter`: the linter which prints the findings to `out` and its log to `log`.
    pub fn new(out: Output, log: Output, opts: LinterOptions) -> Result<Linter, LintError> {
        let level = if opts.verbose {
            LogLevel::Verbose
        } else if opts.debug {
            LogLevel::Debug
        } else {
            LogLevel::None
        };

        let mut online_options = opts.online_options.clone();
        online_options.validate().map_err(|e| LintError::usage(format!("invalid online options: {e}")))?;
        let online = online::OnlineSettings::new(&LinterOptions { online_options, ..opts_online_part(&opts) });

        let mut cfg: Cfg = None;
        if !opts.config_file.is_empty() {
            let mut c = read_config_file(&opts.config_file).map_err(|e| LintError::new(e.message))?;
            c.set_user_owned(true);
            cfg = Some(Arc::new(c));
        } else if let Some(mut c) = opts.config {
            c.set_user_owned(true);
            cfg = Some(Arc::new(c));
        }

        // The user-global configuration is the fallback for the repositories without one. --config-file wins over it
        let mut global: Cfg = None;
        let mut global_path = String::new();
        if cfg.is_none()
            && let Some((mut c, p)) = load_global_config().map_err(|e| LintError::new(e.message))?
        {
            c.set_user_owned(true);
            global = Some(Arc::new(c));
            global_path = p;
        }

        let mut ignore = Vec::with_capacity(opts.ignore_patterns.len());
        for s in &opts.ignore_patterns {
            let r = IgnorePattern::parse(s).map_err(|e| {
                LintError::usage(format!("invalid regular expression for ignore pattern {}: {e}", go_quote(s)))
            })?;
            ignore.push(r);
        }

        let popts = PrinterOptions {
            oneline: opts.oneline,
            hide_baselined: opts.sarif_hide_baselined,
            doc_urls: opts.show_doc_urls,
            fix_status: opts.show_fix_status,
            color: colors_on(opts.color, &out),
            version: crate::VERSION.to_string(),
        };
        let printer = Printer::new(&opts.format, &popts).map_err(|e| LintError::usage(e.message))?;

        let cwd = if !opts.working_dir.is_empty() {
            opts.working_dir.clone()
        } else {
            std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|_| ".".to_string())
        };
        let stdin = if opts.stdin_file_name.is_empty() { "<stdin>".to_string() } else { opts.stdin_file_name.clone() };

        let ported = ported_rule_ids();
        let unported = arbitre_config::rules()
            .iter()
            .map(|r| r.id)
            .filter(|id| !ported.contains(id) && !crate::LINTER_RULE_IDS.contains(id))
            .map(str::to_string)
            .collect();

        let mut l = Linter {
            projects: Mutex::new(Projects::new()),
            out,
            log_out: log,
            log_level: level,
            printer,
            finding_ctx: opts.finding_context,
            ignore_pats: ignore,
            now: opts.now,
            ignore_run: Mutex::new(IgnoreRun::default()),
            stdin,
            default_config: cfg,
            global_config: global,
            cwd,
            on_rules_created: opts.on_rules_created,
            on_dependabot_rules_created: opts.on_dependabot_rules_created,
            config_file: opts.config_file.clone(),
            min_severity: opts.min_severity,
            strict_exit_by_config: std::sync::atomic::AtomicBool::new(false),
            online,
            baseline: LinterBaseline::default(),
            warned_once: Mutex::new(BTreeSet::new()),
            profile: None,
            profiled: Mutex::new(HashMap::new()),
            selected: Mutex::new(HashMap::new()),
            select_ids: None,
            no_ignores: opts.no_ignores,
            warned: Mutex::new(HashSet::new()),
            graphs: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            run_hints: opts.run_hints,
            hint_baseline: AtomicBool::new(false),
            hint_beyond_correctness: AtomicBool::new(false),
            notes: Arc::new(Mutex::new(Vec::new())),
            shared: Mutex::new(HashSet::new()),
            unported,
            check_workflows: Mutex::new(HashMap::new()),
            required_checks: Mutex::new(RequiredChecksRun::default()),
            shellcheck: opts.shellcheck.clone(),
            pyflakes: opts.pyflakes.clone(),
            ruff: opts.ruff.clone(),
            shellcheck_rc: opts.shellcheck_rc_file.clone(),
            tools: Arc::new(ExternalTools::new(
                &opts.shellcheck,
                opts.shellcheck_required,
                &opts.pyflakes,
                opts.pyflakes_required,
                &opts.ruff,
            )),
            tool_noted: AtomicBool::new(false),
            changed: None,
        };
        if !opts.select.is_empty() {
            let sel = parse_select(&opts.select).map_err(LintError::usage)?;
            // A tool which no selected rule needs is not run at all
            if !sel.contains("shellcheck") {
                l.shellcheck.clear();
            }
            if !sel.contains("pyflakes") {
                l.pyflakes.clear();
                l.ruff.clear(); // ruff checks the same scripts, in the rule of pyflakes
            }
            l.select_ids = Some(sel);
        }
        if !opts.changed_since.is_empty() {
            let scope = changed_since::ChangedScope::parse(&opts.changed_scope).map_err(LintError::usage)?;
            l.changed = Some(changed_since::ChangedFilter::new(&opts.changed_since, scope));
        }
        l.tools.check_required()?;
        arbitre_config::shellcheck::shellcheck_rc_file(&opts.shellcheck_rc_file, &l.cwd, None, "")?;
        if !opts.ruff.is_empty()
            && let Err(e) = arbitre_rules::external::resolve_external_command(&opts.ruff)
        {
            return Err(LintError::new(format!(
                "--ruff={}: the command was not found or is not executable ({e})",
                opts.ruff
            )));
        }
        let pats = l.ignore_pats.clone();
        l.warn_retired_ignores(&pats);
        l.profile = opts.profile;
        l.baseline.flags = BaselineFlags {
            on: opts.baseline,
            file: String::new(),
            off: opts.no_baseline || opts.no_ignores,
            check: opts.baseline_check,
            writing: false,
        };
        l.baseline.hide_in_sarif = opts.sarif_hide_baselined;
        if !opts.baseline_file.is_empty() {
            let f = &opts.baseline_file;
            l.baseline.flags.file = if gopath::is_abs(f) { f.clone() } else { gopath::join(&[&l.cwd, f]) };
            l.baseline.flags.on = true;
        }
        l.debug("Create a Linter instance");
        if !global_path.is_empty() {
            l.debug(&format!("Loaded user-global config from {}", go_quote(&global_path)));
        }
        Ok(l)
    }

    /// The working directory of the linter.
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// The printer of the format of the run.
    pub fn printer(&self) -> &Printer {
        &self.printer
    }

    /// `log`: a line of the verbose log, `verbose: ` and the words.
    fn log(&self, msg: &str) {
        if self.log_level >= LogLevel::Verbose {
            self.log_out.write_str(&format!("verbose: {msg}\n"));
        }
    }

    /// `debug`: a line of the debug log.
    fn debug(&self, msg: &str) {
        if self.log_level >= LogLevel::Debug {
            self.log_out.write_str(&format!("[Linter] {msg}\n"));
        }
    }

    fn debug_log(&self) -> Option<DebugLog> {
        if self.log_level < LogLevel::Debug {
            return None;
        }
        let out = self.log_out.clone();
        Some(Arc::new(move |s: &str| out.write_str(s)))
    }

    /// `absFilePath`: the absolute form of a path given to the linter, which is relative to its working directory.
    pub(crate) fn abs_file_path(&self, path: &str) -> String {
        if gopath::is_abs(path) {
            return gopath::clean(path);
        }
        crate::project::abs_path(&gopath::join(&[&self.cwd, path]))
    }

    /// The path shown for a file: relative to the working directory when possible (`filepath.Rel`).
    fn rel_to_cwd(&self, path: &str) -> String {
        if self.cwd.is_empty() {
            return path.to_string();
        }
        gopath::rel(&self.cwd, path).unwrap_or_else(|| path.to_string())
    }

    /// `projects.At`.
    pub(crate) fn project_at(&self, path: &str) -> Result<Option<Arc<Project>>, LintError> {
        self.projects.lock().unwrap().at(path).map_err(|e| LintError::new(e.message))
    }

    /// `callGraphOf`: the call graph of the repository, built once when it is first needed.
    pub(crate) fn call_graph_of(&self, p: &Project) -> Arc<OnceLock<CallGraph>> {
        let cell = self.graphs.lock().unwrap().entry(p.root_dir().to_string()).or_default().clone();
        cell.get_or_init(|| {
            CallGraph::with_groups(p.root_dir(), Some(arbitre_rules::rules::concurrency_deadlock::groups_of_workflow))
        });
        cell
    }

    /// The configuration of the project before --profile and --select apply: --config-file, else the one of the
    /// repository, else the user-global one.
    fn source_config_for(&self, project: Option<&Arc<Project>>) -> Cfg {
        if self.default_config.is_some() {
            self.default_config.clone()
        } else if let Some(c) = project.and_then(|p| p.config()) {
            Some(c.clone())
        } else {
            self.global_config.clone()
        }
    }

    /// `profiledConfigFor`: the configuration of the project with the profile of --profile.
    fn profiled_config_for(&self, project: Option<&Arc<Project>>) -> Cfg {
        let cfg = self.source_config_for(project);
        let Some(profile) = self.profile else { return cfg };
        if cfg.as_ref().is_some_and(|c| c.profile == Some(profile)) {
            return cfg;
        }
        let key = cfg_key(&cfg);
        let mut m = self.profiled.lock().unwrap();
        let c = m.entry(key).or_insert_with(|| {
            let mut c = cfg.as_deref().cloned().unwrap_or_default();
            c.profile = Some(profile);
            Arc::new(c)
        });
        Some(c.clone())
    }

    /// `configFor`: the configuration of the files of the project: --config-file, else the configuration of the
    /// repository, else the user-global one, with --profile and --select applied.
    pub(crate) fn config_for(&self, project: Option<&Arc<Project>>) -> Cfg {
        let cfg = self.profiled_config_for(project);
        let Some(ids) = &self.select_ids else { return cfg };
        let key = cfg_key(&cfg);
        let mut m = self.selected.lock().unwrap();
        let c = m.entry(key).or_insert_with(|| Arc::new(select_rules(cfg.as_deref(), ids)));
        Some(c.clone())
    }

    pub(crate) fn reset_strict_exit_by_config(&self) {
        self.strict_exit_by_config.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether a configuration used by a linted file asked for `strict-exit`.
    pub fn strict_exit_by_config(&self) -> bool {
        self.strict_exit_by_config.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The rules which did not run for a file: the ones the port has not got yet, and the ones a factory skipped.
    fn skipped_rules(&self, skipped: &BTreeSet<String>) -> BTreeSet<String> {
        let mut s = self.unported.clone();
        s.extend(skipped.iter().cloned());
        s
    }

    /// `warnDeprecations`: the deprecated keys of the configuration, once per configuration.
    fn warn_deprecations(&self, cfg: &Config, key: usize) {
        let mut notices = cfg.notices.clone();
        if self.profile.is_none() {
            // --profile decides the profile, so a note about the profile of a config file that sets none is wrong then
            notices.extend(cfg.profile_notices.iter().cloned());
        }
        if cfg.deprecations.is_empty() && notices.is_empty() {
            return;
        }
        if !self.warned.lock().unwrap().insert(key) {
            return;
        }
        {
            let mut n = self.notes.lock().unwrap();
            n.extend(cfg.deprecations.iter().cloned());
            n.extend(notices.iter().cloned());
        }
        if self.printer.structured() {
            return; // The warnings are in the output document
        }
        for d in &cfg.deprecations {
            self.log_out.write_str(&format!("warning: {d}\n"));
        }
        for n in &notices {
            self.log_out.write_str(&format!("note: {n}\n"));
        }
    }

    /// `warnOnce`: a warning about the run, once however many files cause it.
    fn warn_once(&self, msg: String) {
        if !self.warned_once.lock().unwrap().insert(msg.clone()) {
            return;
        }
        let structured = self.printer.structured();
        if !structured {
            self.log_out.write_str(&format!("warning: {msg}\n"));
        }
        self.notes.lock().unwrap().push(msg);
    }

    /// `warnRetiredIgnores`: the ignore patterns written with a retired rule ID.
    fn warn_retired_ignores(&self, pats: &[IgnorePattern]) {
        for p in pats {
            if let Some(m) = p.deprecation() {
                self.warn_once(m);
            }
        }
    }

    /// The ignore comments written `# jactionlint ignore=`, with the name of arbitre before v3: they still work, with
    /// a warning for each.
    fn warn_legacy_ignore_comments(&self, path: &str, lines: &[usize]) {
        for l in lines {
            self.warn_once(format!(
                "{path}:{l}: \"# jactionlint ignore=\" has the name of jactionlint, which is now arbitre. write \"# arbitre ignore=\" instead: the comment still works in v3, but v4 will stop reading it"
            ));
        }
    }

    /// `warnKindPatterns`: an ignore pattern which is the legacy kind of some findings instead of a rule ID.
    fn warn_kind_patterns(&self, errs: &[Error], pats: &[&IgnorePattern]) {
        for p in pats {
            let Some(re) = &p.regexp else { continue };
            let kind = re.as_str();
            let is_word = kind.starts_with(|c: char| c.is_ascii_lowercase())
                && kind.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !is_word {
                continue;
            }
            let mut ids: Vec<&str> = Vec::new();
            for e in errs {
                if e.kind == kind && !e.id.is_empty() && e.id != kind && !ids.contains(&e.id.as_str()) {
                    ids.push(&e.id);
                }
            }
            if ids.is_empty() {
                continue;
            }
            ids.sort_unstable();
            self.warn_once(format!(
                "the ignore pattern {} is a legacy kind, not a rule ID, so it is a regular expression on the messages, and it matches only a message that contains this text. use a rule ID: {}",
                go_quote(kind),
                ids.join(", ")
            ));
        }
    }

    /// `notifications`: the warnings about the run, sorted and without duplicates.
    fn notifications(&self) -> Vec<String> {
        let mut v = self.notes.lock().unwrap().clone();
        v.sort();
        v.dedup();
        v
    }

    /// `runInfo`: what the printers know about the run itself.
    fn run_info(&self) -> RunInfo {
        let mut notes = self.notifications();
        if self.run_hints {
            notes.extend(self.tools.notes());
        }
        RunInfo {
            notes,
            tools: self.external_tools(),
            changed: self.changed_info(),
            online: self.online_coverage().map(|c| c.to_json()),
        }
    }

    /// `ExternalTools`: whether shellcheck, pyflakes and node ran in this run, for the tools which some checked file
    /// needed. A tool which was not found checked nothing: `skipped_scripts` is the number of scripts it would have
    /// checked.
    pub fn external_tools(&self) -> BTreeMap<String, crate::format::ExternalToolStatus> {
        self.tools
            .statuses()
            .into_iter()
            .map(|(k, s)| {
                let v = crate::format::ExternalToolStatus {
                    status: s.status,
                    command: s.command,
                    scripts: s.scripts,
                    skipped_scripts: s.skipped_scripts,
                };
                (k, v)
            })
            .collect()
    }

    /// The notes about the external tools which were not found (`tools.notes`).
    pub fn tool_notes(&self) -> Vec<String> {
        self.tools.notes()
    }

    /// `reportToolNotes`: one line on the log for each external linter which was not found, once per run, when the
    /// caller asked for the hints and the format is not structured (which has the notes itself).
    fn report_tool_notes(&self) {
        if !self.run_hints || self.printer.structured() || self.tool_noted.swap(true, Ordering::Relaxed) {
            return;
        }
        for n in self.tools.notes() {
            self.log_out.write_str(&format!("note: {n}\n"));
        }
    }

    /// `GenerateDefaultConfig`: writes `.github/arbitre.yaml` in the repository of the directory.
    pub fn generate_default_config(&self, dir: &str) -> Result<(), LintError> {
        let dir = if dir.is_empty() { self.cwd.clone() } else { dir.to_string() };
        self.log(&format!("Generating default arbitre.yaml in repository: {dir}"));
        let Some(proj) = self.project_at(&dir)? else {
            return Err(LintError::new(
                "project is not found. check current project is initialized as Git repository and \".github/workflows\" directory exists",
            ));
        };
        let d = gopath::join(&[proj.root_dir(), ".github"]);
        for f in arbitre_config::CONFIG_FILE_NAMES {
            let p = gopath::join(&[&d, f]);
            if std::fs::metadata(&p).is_ok() {
                return Err(LintError::new(format!("config file already exists at {}", go_quote(&p))));
            }
        }
        let p = gopath::join(&[&d, "arbitre.yaml"]);
        arbitre_config::write_default_config_file(&p)?;
        self.out.write_str(&format!("Config file was generated at {}\n", go_quote(&p)));
        Ok(())
    }

    /// `MigrateConfig`: rewrites the deprecated keys of the config file of --config-file or of the repository.
    pub fn migrate_config(&self, dir: &str) -> Result<(), LintError> {
        let mut path = self.config_file.clone();
        if path.is_empty() {
            let dir = if dir.is_empty() { self.cwd.clone() } else { dir.to_string() };
            let Some(proj) = self.project_at(&dir)? else {
                return Err(LintError::new(
                    "project is not found. check current project is initialized as Git repository and \".github/workflows\" directory exists",
                ));
            };
            for f in arbitre_config::CONFIG_FILE_NAMES {
                let p = gopath::join(&[proj.root_dir(), ".github", f]);
                if std::fs::metadata(&p).is_ok() {
                    path = p;
                    break;
                }
            }
            if path.is_empty() {
                return Err(LintError::new(format!(
                    "no config file was found in {}",
                    go_quote(&gopath::join(&[proj.root_dir(), ".github"]))
                )));
            }
        }
        self.log(&format!("Migrating config file: {path}"));
        let migrated = arbitre_config::migrate::migrate_config_file(&path)?;
        if migrated.is_empty() {
            self.out
                .write_str(&format!("Config file {} has no deprecated key. Nothing was changed\n", go_quote(&path)));
            return Ok(());
        }
        self.out.write_str(&format!(
            "Config file {} was migrated. Replaced the deprecated keys with \"rules\": {}\n",
            go_quote(&path),
            migrated.join(", ")
        ));
        Ok(())
    }

    /// `MigrateIgnores`: rewrites the zizmor ignore comments of the files, or of the workflows and the root action of
    /// the repository, into ignore comments of arbitre.
    pub fn migrate_ignores(&self, paths: &[String]) -> Result<(), LintError> {
        let mut paths = paths.to_vec();
        if paths.is_empty() {
            let Some(p) = self.project_at(&self.cwd)? else {
                return Err(LintError::new(format!(
                    "no project was found in any parent directories of {}. check workflows directory is put correctly in your Git repository",
                    go_quote(&self.cwd)
                )));
            };
            paths = match project_workflow_files(&p.workflows_dir()) {
                Ok(v) => v,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(LintError::new(workflow_dir_error(&p.workflows_dir(), &e))),
            };
            for name in arbitre_workflow::action::ACTION_FILE_NAMES {
                let a = gopath::join(&[p.root_dir(), name]);
                if std::fs::metadata(&a).is_ok_and(|m| !m.is_dir()) {
                    paths.push(a);
                }
            }
            if paths.is_empty() {
                return Err(LintError::new(format!("no YAML file was found in {}", go_quote(&p.workflows_dir()))));
            }
        }
        let (res, skips) = arbitre_config::zizmor::migrate_zizmor_ignore_files(&paths, &mut |p, b| {
            baseline::write_file_keeping_mode(p, b).map_err(|e| e.message)
        })?;
        if res.is_empty() {
            self.out.write_str("No zizmor ignore comment could be migrated. Nothing was changed\n");
        }
        for p in &paths {
            if let Some(names) = res.get(p) {
                self.out.write_str(&format!("{p}: migrated zizmor ignore comments: {}\n", names.join(", ")));
            }
            for s in skips.get(p).into_iter().flatten() {
                if s.line > 0 {
                    self.out.write_str(&format!("{p}:{}: not migrated: {}\n", s.line, s.reason));
                } else {
                    self.out.write_str(&format!("{p}: not migrated: {}\n", s.reason));
                }
            }
        }
        Ok(())
    }

    /// `LintRepository`: the files of the repository of the directory (the working directory when empty).
    pub fn lint_repository(&self, dir: &str) -> Result<Vec<Error>, LintError> {
        let dir = if dir.is_empty() { self.cwd.clone() } else { dir.to_string() };
        self.log(&format!("Linting all workflow files and Dependabot configuration in repository: {dir}"));
        let (files, p) = self.repository_files(&dir)?;
        self.log(&format!("Collected {} YAML files", files.len()));
        self.lint_files(&files, Some(p))
    }

    /// `repositoryFiles`: the files of the nearest repository of the directory which a run without files checks: the
    /// workflows, the Dependabot configuration, the Actions lock file and the actions.
    pub(crate) fn repository_files(&self, dir: &str) -> Result<(Vec<String>, Arc<Project>), LintError> {
        let Some(p) = self.project_at(dir)? else {
            return Err(LintError::new(format!(
                "no project was found in any parent directories of {}. check workflows directory is put correctly in your Git repository",
                go_quote(dir)
            )));
        };
        self.log(&format!("Detected project: {}", p.root_dir()));
        let mut files = match project_workflow_files(&p.workflows_dir()) {
            Ok(v) => v,
            // a repository with only actions has no workflows directory
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(LintError::new(workflow_dir_error(&p.workflows_dir(), &e))),
        };
        files.extend(p.dependabot_files());
        files.extend(p.actions_lock_files());
        let graph = self.call_graph_of(&p);
        // v2 lints an action whose path is not valid UTF-8; paths are text in the port, so it is an error, as for a
        // workflow file of such a name, rather than an action which is skipped
        if let Some(f) = graph.get().and_then(|g| g.not_utf8_action_paths().into_iter().next()) {
            return Err(LintError::new(format!(
                "could not read actions in {}: {}: the path is not valid UTF-8",
                go_quote(p.root_dir()),
                go_quote(&f)
            )));
        }
        files.extend(graph.get().map(|g| g.action_paths()).unwrap_or_default());
        if files.is_empty() {
            return Err(LintError::new(format!("no YAML file was found in {}", go_quote(&p.workflows_dir()))));
        }
        Ok((files, p))
    }

    /// `LintDir`: every YAML file in the directory, recursively.
    pub fn lint_dir(&self, dir: &str, project: Option<Arc<Project>>) -> Result<Vec<Error>, LintError> {
        let files = collect_workflow_files(dir)?;
        self.log(&format!("Collected {} YAML files", files.len()));
        self.lint_files(&files, project)
    }

    /// `LintFiles`: checks the files and prints the findings. Without a project, each file's is found from its path.
    pub fn lint_files(&self, paths: &[String], project: Option<Arc<Project>>) -> Result<Vec<Error>, LintError> {
        match paths.len() {
            0 => {
                self.strict_exit_by_config.store(false, std::sync::atomic::Ordering::Relaxed);
                return Ok(Vec::new());
            }
            1 => return self.lint_file(&paths[0], project),
            _ => {}
        }
        let results = self.lint_files_quietly(paths, project)?;
        let results = self.finish_run(results);
        self.changed_error()?;
        let total: usize = results.iter().map(|r| r.errs.len()).sum();
        let all: Vec<Error> = results.iter().flat_map(|r| r.errs.iter().cloned()).collect();
        self.print(&results)?;
        self.log(&format!("Found {total} errors in {} files", paths.len()));
        Ok(all)
    }

    /// Prints the results with the notes which follow them on the log.
    fn print(&self, results: &[FileResult]) -> Result<(), LintError> {
        let mut out = self.out.clone();
        self.printer.print(&mut out, results, &self.run_info()).map_err(LintError::from)?;
        self.report_baseline_note(results);
        self.report_changed_note();
        self.report_run_hint(results);
        self.report_tool_notes();
        Ok(())
    }

    /// The start of a run: the state of the previous run is dropped, also what a run which failed before
    /// `finish_run` (a file it could not read) recorded. The workflows which unreachable-required-check reads for each
    /// repository are read once in the run, so that a linter used again sees the files as they are now, also the ones
    /// it does not lint. `--changed-since` asks git again for the same reason.
    fn begin_run(&self) {
        self.begin_ignore_run();
        self.strict_exit_by_config.store(false, std::sync::atomic::Ordering::Relaxed);
        self.check_workflows.lock().unwrap().clear();
        *self.required_checks.lock().unwrap() = RequiredChecksRun::default();
        if let Some(c) = &self.changed {
            c.begin_run();
        }
    }

    /// `finishRun`: the results which belong to the run and not to a file: the problems of the ignores of the config
    /// files and the unused entries of the baselines.
    fn finish_run(&self, results: Vec<FileResult>) -> Vec<FileResult> {
        self.filter_changed(
            self.with_baseline_results(self.finish_ignore_run(self.finish_required_checks_run(results))),
        )
    }

    /// `lintFilesQuietly`: checks the files in parallel and returns their results, in the order of the paths, without
    /// printing them.
    fn lint_files_quietly(
        &self,
        paths: &[String],
        project: Option<Arc<Project>>,
    ) -> Result<Vec<FileResult>, LintError> {
        self.log(&format!("Linting {} files", paths.len()));
        self.begin_run();
        // The projects are found first: finding one changes the state of the linter
        let mut projs = Vec::with_capacity(paths.len());
        for p in paths {
            projs.push(match &project {
                Some(pr) => Some(pr.clone()),
                None => self.project_at(p)?,
            });
        }
        // One cache of the metadata of local actions per repository (#173)
        let mut acf = LocalActionsCacheFactory::new(self.debug_log());
        let mut rwcf = LocalReusableWorkflowCacheFactory::new(&self.cwd, self.debug_log());
        let proc = Arc::new(ConcurrentProcess::per_cpu());
        let caches: Vec<Caches> = projs
            .iter()
            .map(|p| {
                let root = p.as_ref().map(|p| p.root_dir());
                Caches { actions: acf.get_cache(root), workflows: rwcf.get_cache(root), proc: proc.clone() }
            })
            .collect();
        let results: Vec<Mutex<Option<Result<FileResult, String>>>> = paths.iter().map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(paths.len());
        // With the stack that a deeply nested file needs, as the main thread of the command
        arbitre_core::stack::run_workers(workers, || {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= paths.len() {
                    break;
                }
                let r = self.lint_one_quietly(&paths[i], projs[i].as_ref(), &caches[i]);
                *results[i].lock().unwrap() = Some(r);
            }
        });
        // Every process started for the files has finished, with its callback
        proc.wait();
        let mut ws = Vec::with_capacity(paths.len());
        for r in results {
            ws.push(r.into_inner().unwrap().expect("every file is checked")?);
        }
        // --changed-since first: of the copies of a shared finding the one that is shown is the first of those that
        // are left, not the first of all (which may be in a file that did not change)
        let mut ws = self.filter_changed(ws);
        self.drop_repeated_in_files(&mut ws);
        Ok(ws)
    }

    fn lint_one_quietly(&self, file: &str, proj: Option<&Arc<Project>>, caches: &Caches) -> Result<FileResult, String> {
        let src = gopath::read_file(file).map_err(|(_, msg)| format!("could not read {}: {msg}", go_quote(file)))?;
        let path = self.rel_to_cwd(file);
        let errs =
            self.check(&path, &src, proj, caches).map_err(|e| format!("fatal error while checking {path}: {e}"))?;
        Ok(new_file_result(file, &path, src, errs))
    }

    /// `LintFile`: checks one file and prints its findings.
    pub fn lint_file(&self, path: &str, project: Option<Arc<Project>>) -> Result<Vec<Error>, LintError> {
        self.reset_strict_exit_by_config();
        let project = match project {
            Some(p) => Some(p),
            None => self.project_at(path)?,
        };
        let src = gopath::read_file(path).map_err(|(_, msg)| format!("could not read {}: {msg}", go_quote(path)))?;
        let shown = self.rel_to_cwd(path);
        self.begin_run();
        let caches = self.local_caches(project.as_ref());
        let errs = self.check(&shown, &src, project.as_ref(), &caches);
        caches.proc.wait();
        self.print_one(new_file_result(path, &shown, src, errs?))
    }

    /// `LintStdin`: checks what stdin holds, named by `--stdin-filename`.
    pub fn lint_stdin(&self, stdin: &mut dyn std::io::Read) -> Result<Vec<Error>, LintError> {
        self.log("Reading the input from stdin");
        let mut b = Vec::new();
        stdin.read_to_end(&mut b).map_err(|e| format!("could not read stdin: {}", gopath::errno_text(&e)))?;
        let name = self.stdin.clone();
        self.lint(&name, &b, None)
    }

    /// `Lint`: checks the content as the file at the path and prints the findings. Without a project, it is found
    /// from the path when the file exists.
    pub fn lint(&self, path: &str, content: &[u8], project: Option<Arc<Project>>) -> Result<Vec<Error>, LintError> {
        self.reset_strict_exit_by_config();
        let mut project = project;
        if project.is_none()
            && path != "<stdin>"
            && !std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            project = self.project_at(path)?;
        }
        self.begin_run();
        let caches = self.local_caches(project.as_ref());
        let errs = self.check(path, content, project.as_ref(), &caches);
        caches.proc.wait();
        self.print_one(new_file_result(path, path, content.to_vec(), errs?))
    }

    /// Checks the content as the file at the path, like [`Linter::lint`], without looking for the repository of the
    /// path: no configuration, baseline or call graph of a repository applies.
    pub(crate) fn lint_content(&self, path: &str, content: &[u8]) -> Result<Vec<Error>, LintError> {
        self.begin_run();
        let caches = self.local_caches(None);
        let errs = self.check(path, content, None, &caches)?;
        self.print_one(new_file_result(path, path, content.to_vec(), errs))
    }

    /// `printOne`: prints the result of one file with the results of the run, and returns the findings to report.
    fn print_one(&self, r: FileResult) -> Result<Vec<Error>, LintError> {
        let results = self.finish_run(vec![r]);
        self.changed_error()?;
        self.print(&results)?;
        Ok(results.iter().flat_map(|x| x.errs.iter().cloned()).collect())
    }

    /// `isActionFile`: the path is the metadata of an action, resolved against the working directory.
    pub(crate) fn is_action_file(&self, p: &str) -> bool {
        let p = if p != self.stdin { self.abs_file_path(p) } else { p.to_string() };
        arbitre_workflow::is_action_path(&p)
    }

    fn resolve_for_kind(&self, p: &str) -> String {
        if p != self.stdin && !gopath::is_abs(p) { gopath::join(&[&self.cwd, p]) } else { p.to_string() }
    }

    /// `isDependabotFile`.
    pub(crate) fn is_dependabot_file(&self, p: &str) -> bool {
        is_dependabot_path(&self.resolve_for_kind(p))
    }

    /// `isActionsLockFile`.
    pub(crate) fn is_actions_lock_file(&self, p: &str) -> bool {
        is_actions_lock_path(&self.resolve_for_kind(p))
    }

    /// `withActionsLockFiles`: the files with the Actions lock file of the repository of each workflow among them.
    pub fn with_actions_lock_files(&self, files: Vec<String>) -> Result<Vec<String>, LintError> {
        let mut have: HashSet<String> =
            files.iter().filter(|f| **f != self.stdin && *f != "-").map(|f| self.abs_file_path(f)).collect();
        let mut out = files.clone();
        for f in &files {
            if *f == self.stdin || f == "-" {
                continue;
            }
            let abs = self.abs_file_path(f);
            let ext_ok = abs.ends_with(".yml") || abs.ends_with(".yaml");
            if !ext_ok || self.is_action_file(&abs) {
                continue;
            }
            let Some(p) = self.project_at(&abs)? else { continue };
            if !gopath::is_path_in_dir(&p.workflows_dir(), &abs) {
                continue;
            }
            for lock in p.actions_lock_files() {
                let a = crate::project::abs_path(&lock);
                if have.insert(a) {
                    out.push(lock);
                }
            }
        }
        Ok(out)
    }

    /// `NewLocalActionsCache` and `NewLocalReusableWorkflowCache`: the caches of the metadata of local actions and
    /// reusable workflows for a file linted alone.
    fn local_caches(&self, project: Option<&Arc<Project>>) -> Caches {
        let dbg = self.debug_log();
        match project {
            Some(p) => Caches {
                actions: Arc::new(LocalActionsCache::new(p.root_dir(), dbg.clone())),
                workflows: Arc::new(LocalReusableWorkflowCache::new(p.root_dir(), &self.cwd, dbg)),
                proc: Arc::new(ConcurrentProcess::per_cpu()),
            },
            None => Caches {
                actions: Arc::new(LocalActionsCache::null(dbg.clone())),
                workflows: Arc::new(LocalReusableWorkflowCache::null(dbg)),
                proc: Arc::new(ConcurrentProcess::per_cpu()),
            },
        }
    }

    /// `check`: the findings of one file, after the ignores and the baseline. The path is the one shown.
    fn check(
        &self,
        path: &str,
        content: &[u8],
        project: Option<&Arc<Project>>,
        caches: &Caches,
    ) -> Result<Vec<Error>, String> {
        let start = Instant::now();
        self.log(&format!("Linting {path}"));
        if let Some(p) = project {
            self.log(&format!("Using project at {}", p.root_dir()));
        }

        // Config priority: --config-file, then the configuration of the repository, then the user-global one
        let cfg = self.config_for(project);
        // Read from the source configuration: the caches of the profiled ones are keyed by address
        if self.source_config_for(project).as_deref().is_some_and(|c| c.strict_exit) {
            self.strict_exit_by_config.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        match &cfg {
            Some(c) => self.warn_deprecations(c, cfg_key(&cfg)),
            None => self.debug("No config was found"),
        }

        let bl = self.baseline_for(project, &cfg)?;

        if self.is_dependabot_file(path) {
            return self.check_dependabot(path, content, project, &cfg, bl.as_ref(), start);
        }
        if self.is_actions_lock_file(path) {
            return self.check_actions_lock(path, content, project, &cfg, bl.as_ref(), start);
        }

        let is_action = self.is_action_file(path);
        let (mut w, mut all): (Option<Workflow>, Vec<Error>) = match arbitre_yaml::decode_first_document(content) {
            Ok(text) => {
                if is_action {
                    arbitre_workflow::parse_action(&text)
                } else {
                    arbitre_workflow::parse(&text)
                }
            }
            Err(e) => (
                None,
                vec![Error::new(
                    "syntax-check",
                    "yaml-syntax",
                    e.line,
                    e.column,
                    format!("could not parse as YAML: {}", e.message),
                )],
            ),
        };
        // v2's `Workflow.Source` is the bytes of the file, with the byte order mark which the decoded text has not:
        // the offsets of the fixes which read it count the mark
        if let (Some(w), Ok(raw)) = (w.as_mut(), std::str::from_utf8(content))
            && raw.len() != w.source.len()
        {
            w.source = raw.to_string();
        }

        let graph = project.map(|p| self.call_graph_of(p));
        let graph_ref = graph.as_ref().and_then(|g| g.get());
        if let (Some(w), Some(p), Some(g)) = (w.as_mut(), project, graph_ref) {
            let rel = project_rel(p, &self.abs_file_path(path));
            if is_action {
                if let (Some(a), Some(rel)) = (w.action.as_mut(), &rel) {
                    a.callers = Some(g.callers_of(&gopath::slash_dir(rel)));
                }
            } else if let Some(rel) = &rel {
                w.inherited_secrets = g.all_callers_inherit_secrets(rel);
                w.caller_events = Some(g.caller_events_of(rel));
                w.caller_jobs = g.caller_jobs_of(rel);
                w.callee_groups = g.callee_groups_of(rel);
            }
        }

        self.log(&format!("Found {} parse errors in {} ms for {path}", all.len(), start.elapsed().as_millis()));

        let mut skipped = BTreeSet::new();
        if let Some(w) = &w {
            let dbg = self.debug_log();
            let cwd = self.cwd.clone();
            let log = |s: &str| self.log(s);
            let sess = self.online_session(&cfg)?;
            let mut env = RuleEnv::new(path, content, &cwd);
            env.online = sess;
            env.debug = dbg.clone();
            env.action = is_action;
            env.project_root = project.map(|p| p.root_dir());
            env.graph = graph_ref;
            env.local_actions = caches.actions.clone();
            env.local_reusable_workflows = caches.workflows.clone();
            env.external = ExternalEnv {
                shellcheck: self.shellcheck.clone(),
                pyflakes: self.pyflakes.clone(),
                ruff: self.ruff.clone(),
                shellcheck_rc_file: self.shellcheck_rc.clone(),
                tools: Arc::new(self.tools.for_check()),
                proc: caches.proc.clone(),
            };
            if let Some(p) = project {
                env.actions_lock = self.actions_lock_of(p);
                if is_action {
                    env.lock_workflows = self.lock_workflows_of(p, graph_ref, path);
                }
            }
            env.config = cfg.clone();
            env.now = self.now;
            if self.log_level >= LogLevel::Verbose {
                env.log = Some(&log);
                let out = self.log_out.clone();
                env.verbose_log = Some(Arc::new(move |s: &str| out.write_str(&format!("verbose: {s}\n"))));
            }
            if let (false, Some(p), Some(c)) = (is_action, project, &cfg)
                && !c.required_checks.is_empty()
                && (c.rule_enabled(arbitre_rules::rules::unreachable_required_check::ID)
                    || c.rule_enabled(arbitre_rules::rules::skipped_required_check::ID))
            {
                env.check_workflows = Some(self.check_workflows_of(p));
                env.check_rel = arbitre_rules::rules::unreachable_required_check::check_workflow_rel(
                    p.root_dir(),
                    &self.abs_file_path(path),
                )
                .unwrap_or_default();
                self.track_required_checks(
                    c,
                    p,
                    &env.check_rel,
                    Some(w),
                    c.rule_enabled(arbitre_rules::rules::unreachable_required_check::ID),
                );
            }
            let created = new_builtin_rules(&mut env);
            // The scripts which were counted are in the totals also when the visit fails (a command of shellcheck
            // that fails ends it with an error): the note and the SARIF log say what was found
            struct Record<'a>(&'a ExternalTools, &'a str, Arc<ExternalTools>);
            impl Drop for Record<'_> {
                fn drop(&mut self) {
                    self.0.record(self.1, &self.2);
                }
            }
            let _record = Record(&self.tools, path, env.external.tools.clone());
            if let Some(e) = env.err.take() {
                return Err(e);
            }
            skipped = std::mem::take(&mut env.skipped);
            let late_skipped = env.late_skipped.clone();
            let mut observers = std::mem::take(&mut env.observers);
            let (factories, mut rules): (Vec<_>, Vec<Box<dyn Rule>>) = created.into_iter().unzip();
            let mut factories: Vec<Option<&arbitre_rules::RuleFactory>> = factories.into_iter().map(Some).collect();
            if let Some(hook) = &self.on_rules_created {
                rules = hook(rules);
                // The hook may add, remove and reorder rules: the factory of a rule is then found by its name
                factories = rules
                    .iter()
                    .map(|r| arbitre_rules::factories().iter().copied().find(|f| f.name == r.base().name()))
                    .collect();
            }
            for r in rules.iter_mut() {
                r.base_mut().enable_debug(dbg.clone());
                if let Some(c) = &cfg {
                    r.base_mut().set_config(c.clone());
                }
            }
            {
                let mut v = Visitor::new();
                for r in rules.iter_mut() {
                    let p: &mut dyn arbitre_rules::Pass = r.as_mut();
                    v.add_pass(p);
                }
                for p in observers.iter_mut() {
                    v.add_pass(p.as_mut());
                }
                if let Some(d) = &dbg {
                    v.enable_debug(d.clone());
                }
                if let Err(e) = v.visit(w) {
                    self.debug(&format!("Error occurred while visiting workflow syntax tree: {e}"));
                    return Err(e);
                }
            }
            // A rule which learned during the visit that it could not check the file (`skipLater`)
            skipped.extend(late_skipped.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned());
            for (r, f) in rules.iter_mut().zip(&factories) {
                self.mark_shared(&r.shared_errs());
                let errs = r.base_mut().take_errs();
                // A reusable workflow which cannot be loaded is a problem of that file, which every call reports
                self.mark_shared(
                    &errs.iter().filter(|e| e.id == "invalid-local-workflow").cloned().collect::<Vec<_>>(),
                );
                self.debug(&format!("{} found {} errors", r.base().name(), errs.len()));
                if let Some(t) = self.printer.template() {
                    t.register_kind(r.base().name(), r.base().description());
                }
                for e in errs {
                    if is_action && f.is_some_and(|f| f.drops_on_actions(&e.id)) {
                        continue;
                    }
                    all.push(e);
                }
            }
        }

        let scopes = match (&w, std::str::from_utf8(content)) {
            (Some(w), Ok(s)) => Some(ScopeIndex::new(w, s)),
            (Some(w), Err(_)) => Some(ScopeIndex::new(w, &String::from_utf8_lossy(content))),
            _ => None,
        };
        let finding = if self.finding_ctx { FindingContext::new(w.as_ref()) } else { None };
        let ic = IgnoreContext { project: project.cloned(), scopes, skipped, finding };
        Ok(self.finish_check(path, content, all, &cfg, bl.as_ref(), start, w.is_some(), Some(&ic)))
    }

    /// `finishCheck`: the findings of one file with the fields derived from their rule IDs, without what the ignores,
    /// the configuration and the minimum severity drop, sorted.
    #[allow(clippy::too_many_arguments)]
    fn finish_check(
        &self,
        path: &str,
        content: &[u8],
        mut all: Vec<Error>,
        cfg: &Cfg,
        bl: Option<&Arc<SharedBaseline>>,
        start: Instant,
        is_workflow: bool,
        ic: Option<&IgnoreContext>,
    ) -> Vec<Error> {
        self.note_run_profile(cfg);
        all.extend(arbitre_rules::check_source_rules(content, or_default(cfg)));
        if let Some(sc) = ic.and_then(|ic| ic.scopes.as_ref()) {
            drop_unreachable(&mut all, sc);
        }
        let all = self.accept_immutable_releases(cfg, content, all);
        let all = self.annotate_errors(all, content, cfg);

        let src_text = String::from_utf8_lossy(content);
        let skipped = self.skipped_rules(ic.map(|ic| &ic.skipped).unwrap_or(&BTreeSet::new()));

        // The ignores of the config file are matched first, without removing anything, so that the inline ignores see
        // every finding as well and neither is reported as unused for covering the same finding
        let mut cfg_hit: Vec<bool> = Vec::new();
        if let Some(ic) = ic
            && !self.no_ignores
        {
            self.track_ignore_config(cfg, ic.project.as_ref(), path, &skipped);
            cfg_hit = self.match_config_ignores(&all, cfg, ic.project.as_ref(), path, ic.scopes.as_ref());
        }

        // Inline ignores are applied first so that every pattern sees all findings, which tells whether it is used
        let mut inline = if self.no_ignores { InlineIgnores::default() } else { InlineIgnores::parse(&src_text) };
        let ignore_errs = std::mem::take(&mut inline.errors);
        let pats: Vec<IgnorePattern> = inline.entries.iter().map(|e| e.pat.clone()).collect();
        self.warn_retired_ignores(&pats);
        self.warn_legacy_ignore_comments(path, &inline.legacy);
        let inline_pats: Vec<&IgnorePattern> =
            inline.ignores.iter().flat_map(|ig| ig.entries.iter().map(|&i| &inline.entries[i].pat)).collect();
        self.warn_kind_patterns(&all, &inline_pats);
        if !self.no_ignores {
            inline.add_zizmor(&src_text);
        }
        // The findings the config ignores suppress are dropped after the inline ignores saw them
        let mut tagged: Vec<(Error, bool)> =
            all.into_iter().enumerate().map(|(i, e)| (e, cfg_hit.get(i).copied().unwrap_or(false))).collect();
        if !inline.ignores.is_empty() {
            let mut kept = Vec::with_capacity(tagged.len());
            for (e, hit) in tagged {
                let msg = if self.log_level >= LogLevel::Debug { go_quote(&e.message) } else { String::new() };
                match inline.filter(vec![e]).pop() {
                    Some(e) => kept.push((e, hit)),
                    None => self.debug(&format!("Error {msg} is ignored due to the inline ignore comment")),
                }
            }
            tagged = kept;
        }
        let mut all: Vec<Error> = tagged.into_iter().filter(|(_, hit)| !hit).map(|(e, _)| e).collect();
        let mut unused = inline.unused(or_default(cfg), self.online_on(cfg), &skipped);
        drop_fixes_changing_yaml(&src_text, &mut unused, &apply_fixes);
        all.extend(self.annotate_errors(unused, content, cfg));

        let path_configs: Vec<PathConfig> = if self.no_ignores {
            Vec::new()
        } else {
            cfg.as_ref().map(|c| c.path_configs(path).into_iter().cloned().collect()).unwrap_or_default()
        };
        let mut all = self.filter_errors(all, &path_configs);
        all.extend(self.annotate_errors(ignore_errs, content, cfg));
        // The findings which nobody can act on in a generated file are dropped last: an ignore comment for a dropped
        // rule is not unused, and "skip" reports nothing, also nothing about the ignore comments
        if generated::is_generated_source(content) {
            let mode = cfg
                .as_ref()
                .and_then(|c| c.generated_files.clone())
                .unwrap_or_else(|| arbitre_config::GENERATED_FILES_SKIP_POLICY.to_string());
            all = generated::drop_for_generated_file(all, &mode);
        }
        // The fixes which need the online checks; without them the findings get the reason why they have no fix. A
        // session which cannot be created is the same as none, as in v2
        let sess = self.online_session(cfg).ok().flatten();
        self.attach_image_fixes(sess.as_deref(), content, &mut all);
        if is_workflow {
            let locked = ic.is_some_and(|ic| {
                arbitre_rules::support::unpinned_uses::reads_actions_lock(cfg.as_deref())
                    && self.lock_lists_workflow(ic.project.as_deref(), path)
            });
            self.attach_pin_fixes(sess.as_deref(), cfg, content, &mut all, locked);
        }

        for e in all.iter_mut() {
            e.filepath = path.to_string();
            if let Some(f) = ic.and_then(|ic| ic.finding.as_ref()) {
                f.apply(e, ic.and_then(|ic| ic.scopes.as_ref()));
            }
        }

        all.sort_by(error::compare);
        // An alias may duplicate errors
        all.dedup_by(|a, b| {
            a.filepath == b.filepath && a.line == b.line && a.column == b.column && a.message == b.message
        });
        self.drop_repeated(&mut all);

        // The baseline identifies findings by their order among identical ones, so it sees all of them, also those
        // below the minimum severity
        self.baseline_stage(path, content, ic.and_then(|ic| ic.project.as_ref()), bl, &mut all);

        if self.min_severity > Severity::Info {
            all.retain(|e| e.severity >= self.min_severity);
        }
        self.log(&format!("Found total {} errors in {} ms for {path}", all.len(), start.elapsed().as_millis()));
        all
    }

    /// `filterErrors`: without the findings which --ignore or the "ignore" of "paths" ignore.
    fn filter_errors(&self, errs: Vec<Error>, cfgs: &[PathConfig]) -> Vec<Error> {
        if self.ignore_pats.is_empty() && cfgs.is_empty() {
            return errs;
        }
        self.warn_kind_patterns(&errs, &self.ignore_pats.iter().collect::<Vec<_>>());
        for c in cfgs {
            self.warn_kind_patterns(&errs, &c.ignore.iter().collect::<Vec<_>>());
        }
        let n = errs.len();
        let filtered: Vec<Error> = errs
            .into_iter()
            .filter(|e| {
                if ignore_patterns_match(&self.ignore_pats, e) {
                    self.debug(&format!(
                        "Error {} is ignored due to --ignore command line option",
                        go_quote(&e.message)
                    ));
                    return false;
                }
                if cfgs.iter().any(|c| ignore_patterns_match(&c.ignore, e)) {
                    self.debug(&format!(
                        "Error {} is ignored due to the \"ignore\" config in the config file",
                        go_quote(&e.message)
                    ));
                    return false;
                }
                true
            })
            .collect();
        if filtered.len() != n {
            self.log(&format!(
                "Filtered {} error(s) due to \"--ignore\" command line option and \"ignore\" configuration",
                n - filtered.len()
            ));
        }
        filtered
    }

    /// `annotateErrors`: the level, the documentation and the region of each finding, without the findings of the
    /// rules which the configuration turns off.
    fn annotate_errors(&self, errs: Vec<Error>, src: &[u8], cfg: &Cfg) -> Vec<Error> {
        let lines = source_lines(src);
        let c = or_default(cfg);
        let mut kept = Vec::with_capacity(errs.len());
        for mut e in errs {
            if e.id.is_empty() {
                e.id = e.kind.clone();
            }
            e.severity = c.rule_level(&e.id);
            if e.severity == Severity::Off {
                self.debug(&format!(
                    "Error {} is dropped because rule {} is off",
                    go_quote(&e.message),
                    go_quote(&e.id)
                ));
                continue;
            }
            if let Some(info) = lookup_rule(&e.id) {
                e.doc_url = info.doc_url();
            }
            fill_region(&mut e, &lines);
            kept.push(e);
        }
        kept
    }

    /// `sharedFindings.mark`.
    fn mark_shared(&self, errs: &[Error]) {
        if errs.is_empty() {
            return;
        }
        let mut s = self.shared.lock().unwrap();
        for e in errs {
            s.insert((e.id.clone(), e.message.clone()));
        }
    }

    /// `dropRepeated`: the repeats of a shared finding in the sorted findings of one file.
    fn drop_repeated(&self, errs: &mut Vec<Error>) {
        let s = self.shared.lock().unwrap();
        if s.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        errs.retain(|e| {
            let k = (e.id.clone(), e.message.clone());
            !s.contains(&k) || seen.insert(k)
        });
    }

    /// `dropRepeatedInFiles`: only the first shared finding of all files, in the order of the results. A finding
    /// which the baseline accepts counts as the first too.
    fn drop_repeated_in_files(&self, ws: &mut [FileResult]) {
        let s = self.shared.lock().unwrap();
        if s.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        for w in ws.iter_mut() {
            for v in [&mut w.baselined, &mut w.errs] {
                v.retain(|e| {
                    let k = (e.id.clone(), e.message.clone());
                    !s.contains(&k) || seen.insert(k)
                });
            }
        }
    }
}

/// The caches of the metadata of local actions and reusable workflows which the files of one repository share.
struct Caches {
    actions: Arc<LocalActionsCache>,
    workflows: Arc<LocalReusableWorkflowCache>,
    /// Bounds how many external commands run at once (`concurrentProcess`).
    proc: Arc<ConcurrentProcess>,
}

/// What `finishCheck` needs to match the ignores of a file (`ignoreContext`).
struct IgnoreContext {
    project: Option<Arc<Project>>,
    scopes: Option<ScopeIndex>,
    /// The rules which a factory could not create for the file
    skipped: BTreeSet<String>,
    finding: Option<FindingContext>,
}

/// The path of the file relative to the root of the project with `/`, or `None` when it is outside.
fn project_rel(p: &Project, abs: &str) -> Option<String> {
    gopath::rel_slash_inside(&crate::project::abs_path(p.root_dir()), abs)
}

/// The error of reading the workflows directory, as v2 words it.
fn workflow_dir_error(dir: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::InvalidData {
        // A workflow file whose name is not UTF-8, as in the walk of a directory (`collect_workflow_files`)
        return format!("could not read files in {}: {e}", go_quote(dir));
    }
    format!("could not read files in {}: {}", go_quote(dir), gopath::path_error("open", dir, e))
}

/// `dropUnreachable`: without the findings of the rules other than correctness in the jobs and the steps which never
/// run.
fn drop_unreachable(errs: &mut Vec<Error>, idx: &ScopeIndex) {
    errs.retain(|e| {
        let Some(info) = lookup_rule(&e.id) else { return true };
        // skipped-required-check is about a job that never runs for an event, so its finding sits in a dead job
        if e.id == "skipped-required-check" {
            return true;
        }
        !(info.group != RuleGroup::Correctness && e.line > 0 && idx.unreachable_at(e.line))
    });
}

/// `applyFixes` in the unsafe mode, for [`drop_fixes_changing_yaml`]: the fixes which `planFixes` chooses, applied to
/// the source. It returns the result and how many fixes were applied.
pub(crate) fn apply_fixes(src: &str, errs: &[&Error]) -> (String, usize) {
    let errs: Vec<Error> = errs.iter().map(|e| (*e).clone()).collect();
    let (out, n) = arbitre_fix::apply_fixes(src.as_bytes(), &errs, arbitre_fix::FixMode::Unsafe);
    (String::from_utf8_lossy(&out).into_owned(), n)
}

/// `newFileResult`: the result of one file, with the findings the baseline accepts kept apart.
fn new_file_result(file: &str, path: &str, src: Vec<u8>, errs: Vec<Error>) -> FileResult {
    let (errs, baselined) = arbitre_config::baseline::split_baselined(errs);
    FileResult { file: file.to_string(), path: path.to_string(), src, errs, baselined, ..Default::default() }
}

/// `collectWorkflowFiles`: every YAML file in the directory, recursively, sorted. No file is an error.
///
/// The walk is `filepath.Walk`'s: it lstats the root, opens and reads each directory, and lstats each entry, and the
/// first of these which fails ends it with that operation and path (`open .github/workflows/sub: permission
/// denied`). Paths are text in the port, so a YAML file whose path is not valid UTF-8, which v2 lints, is an error
/// rather than a file whose name is changed.
pub fn collect_workflow_files(dir: &str) -> Result<Vec<String>, LintError> {
    use std::path::Path;

    /// The op of `*fs.PathError` for a directory whose entries could not be read after it was opened
    const READDIR: &str = if cfg!(windows) { "readdir" } else { "readdirent" };

    fn is_yaml(name: &[u8]) -> bool {
        name.ends_with(b".yml") || name.ends_with(b".yaml")
    }

    /// Walks the directory at `fs`, whose path as Go writes it is `shown`. `utf8` is whether the names of `shown`
    /// are all valid UTF-8, so that it is the real path.
    fn walk(fs: &Path, shown: &str, utf8: bool, out: &mut Vec<String>) -> Result<(), String> {
        let rd = std::fs::read_dir(fs).map_err(|e| gopath::path_error("open", shown, &e))?;
        let mut names = Vec::new();
        for e in rd {
            names.push(e.map_err(|e| gopath::path_error(READDIR, shown, &e))?.file_name());
        }
        names.sort();
        for name in names {
            let child = fs.join(&name);
            let child_utf8 = utf8 && name.to_str().is_some();
            let child_shown = gopath::join(&[shown, &name.to_string_lossy()]);
            // filepath.Walk follows no links: a link to a directory is a file for it
            let m = std::fs::symlink_metadata(&child).map_err(|e| gopath::path_error("lstat", &child_shown, &e))?;
            if m.is_dir() {
                walk(&child, &child_shown, child_utf8, out)?;
            } else if is_yaml(name.as_encoded_bytes()) {
                if !child_utf8 {
                    return Err(format!("{}: the path is not valid UTF-8", go_quote(&child_shown)));
                }
                out.push(child_shown);
            }
        }
        Ok(())
    }

    let read_error = |msg: String| LintError::new(format!("could not read files in {}: {msg}", go_quote(dir)));
    let mut files = Vec::new();
    // filepath.Walk lstats the root: a link to a directory given as the root is a file, and is not walked
    let m = std::fs::symlink_metadata(dir).map_err(|e| read_error(gopath::path_error("lstat", dir, &e)))?;
    if m.is_dir() {
        walk(Path::new(dir), dir, true, &mut files).map_err(read_error)?;
    } else if is_yaml(dir.as_bytes()) {
        files.push(dir.to_string());
    }
    files.sort();
    if files.is_empty() {
        return Err(LintError::new(format!("no YAML file was found in {}", go_quote(dir))));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under the temporary directory, removed by the test.
    #[cfg(unix)]
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("arbitre-linter-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn go_template_which_fails_while_it_runs_is_a_usage_error() {
        // `{{ getVersion | json }}` parses as Tera, so Linter::new takes it; the run fails while printing and the
        // command exits with status 2, as it does for a v2 template which Tera does not parse
        let lint = |format: &str| {
            let opts = LinterOptions { format: format.into(), config: Some(Config::default()), ..Default::default() };
            let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
            l.lint(
                "test.yaml",
                b"on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
                None,
            )
            .unwrap_err()
        };
        let e = lint("{{ getVersion | json }}");
        assert!(e.usage, "{e}");
        assert!(e.message.contains("may be a Go template of jactionlint v2"), "{e}");
        // A Tera template which fails while it runs and does not look like v2 stops the run with status 3
        let e = lint("{{ nope }}");
        assert!(!e.usage, "{e}");
    }

    #[test]
    fn project_rel_uses_slashes() {
        // The keys of the call graph use `/`; on Windows Rel gives `\`, which must not reach them
        let root = if cfg!(windows) { r"C:\repo" } else { "/repo" };
        let p = Project::with_config(root, None);
        let wf = gopath::join(&[root, ".github", "workflows", "ci.yml"]);
        assert_eq!(project_rel(&p, &wf).as_deref(), Some(".github/workflows/ci.yml"));
        let action = gopath::join(&[root, ".github", "actions", "a", "action.yml"]);
        let rel = project_rel(&p, &action).unwrap();
        assert_eq!(gopath::slash_dir(&rel), ".github/actions/a");
        // outside the project
        let outside = gopath::join(&[root, "..", "other", "ci.yml"]);
        assert_eq!(project_rel(&p, &outside), None);
        assert_eq!(project_rel(&p, &gopath::dir(root)), None);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_root_is_not_walked() {
        // filepath.Walk lstats the root, so a link to a directory is a file and nothing is found in it
        let d = temp_dir("symlink-root");
        let real = d.join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("ci.yml"), "on: push\n").unwrap();
        let link = d.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real_s = real.to_string_lossy().into_owned();
        let link_s = link.to_string_lossy().into_owned();
        assert_eq!(collect_workflow_files(&real_s).unwrap(), [gopath::join(&[&real_s, "ci.yml"])]);
        let err = collect_workflow_files(&link_s).unwrap_err();
        assert_eq!(err.to_string(), format!("no YAML file was found in {}", go_quote(&link_s)));
        // a link to a YAML file given as the root is the one file, as filepath.Walk calls back for it
        let file_link = d.join("link.yml");
        std::os::unix::fs::symlink(real.join("ci.yml"), &file_link).unwrap();
        let file_link_s = file_link.to_string_lossy().into_owned();
        assert_eq!(collect_workflow_files(&file_link_s).unwrap(), std::slice::from_ref(&file_link_s));
        let missing = d.join("missing").to_string_lossy().into_owned();
        assert!(collect_workflow_files(&missing).unwrap_err().to_string().contains("lstat"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The error of the walk has the operation and the path which failed, as the one of filepath.Walk
    #[cfg(unix)]
    #[test]
    fn walk_errors_name_the_path_which_failed() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp_dir("walk-errors");
        let ds = d.to_string_lossy().into_owned();
        let missing = gopath::join(&[&ds, "missing"]);
        assert_eq!(
            collect_workflow_files(&missing).unwrap_err().to_string(),
            format!("could not read files in {}: lstat {missing}: no such file or directory", go_quote(&missing))
        );
        std::fs::write(d.join("ci.yml"), "on: push\n").unwrap();
        let sub = d.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        // root reads the directory anyway
        if std::fs::read_dir(&sub).is_err() {
            assert_eq!(
                collect_workflow_files(&ds).unwrap_err().to_string(),
                format!(
                    "could not read files in {}: open {}: permission denied",
                    go_quote(&ds),
                    gopath::join(&[&ds, "sub"])
                )
            );
        }
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(collect_workflow_files(&ds).unwrap(), [gopath::join(&[&ds, "ci.yml"])]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A name which is not UTF-8 is not changed into another one: what is not YAML is skipped as in v2, and a YAML
    /// file, which the port cannot name, is an error
    #[cfg(unix)]
    #[test]
    fn walk_names_which_are_not_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = temp_dir("walk-non-utf8");
        let ds = d.to_string_lossy().into_owned();
        // macOS does not allow such names
        if std::fs::write(d.join(OsStr::from_bytes(b"notes\xff.txt")), "").is_err() {
            std::fs::remove_dir_all(&d).unwrap();
            return;
        }
        std::fs::write(d.join("ci.yml"), "on: push\n").unwrap();
        // the lossy name of the file below, which must not be taken for it
        std::fs::write(d.join("a\u{FFFD}.yml"), "on: push\n").unwrap();
        let other = d.join(OsStr::from_bytes(b"other\xff"));
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("README"), "").unwrap();
        assert_eq!(
            collect_workflow_files(&ds).unwrap(),
            [gopath::join(&[&ds, "a\u{FFFD}.yml"]), gopath::join(&[&ds, "ci.yml"])]
        );
        std::fs::write(other.join("x.yaml"), "on: push\n").unwrap();
        let shown = gopath::join(&[&ds, "other\u{FFFD}", "x.yaml"]);
        assert_eq!(
            collect_workflow_files(&ds).unwrap_err().to_string(),
            format!("could not read files in {}: {}: the path is not valid UTF-8", go_quote(&ds), go_quote(&shown))
        );
        std::fs::remove_file(other.join("x.yaml")).unwrap();
        std::fs::write(d.join(OsStr::from_bytes(b"a\xff.yml")), "on: push\n").unwrap();
        let err = collect_workflow_files(&ds).unwrap_err().to_string();
        assert!(err.ends_with(": the path is not valid UTF-8"), "{err}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A run of the repository stops at a workflow whose name is not UTF-8, with the error of the walk of a
    /// directory, rather than lint the file of the replaced name (twice) or fail to read a file of that name
    #[cfg(unix)]
    #[test]
    fn repository_run_rejects_names_which_are_not_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = temp_dir("repo-non-utf8");
        let wf = d.join(".github").join("workflows");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::create_dir_all(d.join(".git")).unwrap();
        // macOS does not allow such names
        if std::fs::write(wf.join(OsStr::from_bytes(b"a\xff.yml")), "on: push\n").is_err() {
            std::fs::remove_dir_all(&d).unwrap();
            return;
        }
        std::fs::write(wf.join("a\u{FFFD}.yml"), "on: push\n").unwrap();
        let ds = d.to_string_lossy().into_owned();
        let opts = LinterOptions { working_dir: ds.clone(), config: Some(Config::default()), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let wfs = gopath::join(&[&ds, ".github", "workflows"]);
        let shown = gopath::join(&[&wfs, "a\u{FFFD}.yml"]);
        let want =
            format!("could not read files in {}: {}: the path is not valid UTF-8", go_quote(&wfs), go_quote(&shown));
        assert_eq!(l.lint_repository("").unwrap_err().message, want);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A run of the repository stops at an action whose directory is not UTF-8, which v2 lints, rather than pass
    /// without checking it or check the directory of the replaced name in its place. Linux only: macOS does not allow
    /// such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn repository_run_rejects_actions_which_are_not_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let d = temp_dir("repo-action-non-utf8");
        let wf = d.join(".github").join("workflows");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::create_dir_all(d.join(".git")).unwrap(); // not a work tree git can list, so the tree is walked
        std::fs::write(wf.join("ci.yml"), "on: push\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n")
            .unwrap();
        let action = "name: a\nruns:\n  using: composite\n  steps: []\n";
        for name in [&b"a\xff"[..], "a\u{FFFD}".as_bytes()] {
            let dir = d.join(OsStr::from_bytes(name));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("action.yml"), action).unwrap();
        }
        let ds = d.to_string_lossy().into_owned();
        let opts = LinterOptions { working_dir: ds.clone(), config: Some(Config::default()), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let shown = gopath::join(&[&ds, "a\u{FFFD}", "action.yml"]);
        let want =
            format!("could not read actions in {}: {}: the path is not valid UTF-8", go_quote(&ds), go_quote(&shown));
        assert_eq!(l.lint_repository("").unwrap_err().message, want);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
