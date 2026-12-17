//! The command line of jactionlint, declared for [usage-rs](https://usage.jdx.dev): the commands, their options and
//! operands, which give the parser, the help pages, the completion scripts and the usage spec
//! (`jactionlint.usage.kdl`).
//!
//! The parser accepts `--long=value` and `--long value`, short options that bundle (`-vfjson`) and take a value
//! attached or separate (`-cfile`, `-c file`, `-c=file`), options with an optional value that take it only after `=`
//! (`--fix=unsafe`; `--fix unsafe` is `--fix` and the operand `unsafe`), options mixed with the operands, `--`, which
//! ends the options, and a lone `-` operand. A value is taken whatever it looks like (`--ignore -x`), as v2 did.
//!
//! The single-dash long options of actionlint 1 (`-format`) would read as bundles of short options, so
//! [`legacy_error`] looks for them before the parse.

use jactionlint_config::online::OnlineMode;
use jactionlint_config::registry::rules;
use jactionlint_core::gofmt::go_quote;
use usage_rs::complete::{Candidate, CompleteCtx};

use crate::linter::ColorOption;

/// The help headings of the linter's options, in the order of the help page.
pub const GENERAL: &str = "General";
pub const OUTPUT: &str = "Output";
pub const RULES: &str = "Rules and configuration";
pub const FIXING: &str = "Fixing";
pub const BASELINE: &str = "Baseline";
pub const ONLINE: &str = "GitHub API (online checks)";
pub const EXTERNAL: &str = "External tools";

/// jactionlint is a linter for GitHub Actions workflow files and Dependabot configuration.
///
/// Without FILES it checks the repository: the workflows of the nearest '.github/workflows' directory, the composite
/// actions (action.yml and action.yaml in any directory, except .git, node_modules, vendor, testdata and similar
/// ones), '.github/dependabot.yml' and '.github/dependabot.yaml', and the Actions lock file
/// '.github/workflows/actions.lock'. '-' reads stdin, and only as the sole operand. '--' ends the options.
#[derive(Debug, usage_rs::Cli)]
#[usage(
    bin = "jactionlint",
    completion,
    unknown_flags = "error",
    args_conflicts_with_subcommands,
    disable_help_subcommand,
    repository = "https://github.com/jdx/jactionlint",
    example("jactionlint", help = "check the repository"),
    example("jactionlint ci.yaml release.yaml", help = "check files"),
    example("jactionlint - < ci.yaml", help = "check stdin"),
    example("jactionlint --fix", help = "apply the safe fixes"),
    example("jactionlint --format sarif", help = "SARIF for code scanning and hk"),
    example("jactionlint --profile correctness", help = "what actionlint checks"),
    example("jactionlint --online=cache", help = "online checks from the cache only"),
    after_help = "Options with an optional value (--color, --fix, --baseline, --baseline-write, --online) take it only as --option=VALUE; '--option VALUE' treats VALUE as a file.

Exit status: 0 no problem, 1 problems found, 2 invalid command line, 3 failure.

Documents:
    Usage          https://jactionlint.jdx.dev/usage
    Checks         https://jactionlint.jdx.dev/checks
    Rule IDs       https://jactionlint.jdx.dev/rules
    Configuration  https://jactionlint.jdx.dev/config
    Command line   https://jactionlint.jdx.dev/cli"
)]
pub struct Cli {
    /// Show this help and exit
    #[usage(short = 'h', long, action = usage_rs::ArgAction::Help, help_heading = "General", display_order = 100)]
    pub help: bool,
    /// Show the version and how this binary was installed, then exit
    #[usage(short = 'V', long, bool_value, help_heading = "General", display_order = 101)]
    pub version: bool,
    #[usage(flatten)]
    pub common: Common,
    #[usage(flatten)]
    pub lint: LintOnly,
    /// The files to check: workflows, Dependabot configurations, composite actions and Actions lock files, or '-'
    /// for stdin
    #[usage(arg, name = "FILES", value_hint = usage_rs::ValueHint::FilePath)]
    pub files: Vec<String>,
    #[usage(subcommand)]
    pub command: Option<Commands>,
}

/// The subcommands. A file named like one of them is checked as `./run`, `./cache` or `./update`.
#[derive(Debug, usage_rs::Subcommands)]
pub enum Commands {
    /// Run the jobs of a workflow on this machine
    Run(Box<jactionlint_runner::cli::Options>),
    /// Manage the cache that 'run' uses
    Cache(jactionlint_runner::cachecmd::CacheArgs),
    /// Update the external actions to the latest eligible release
    Update(Box<super::update::UpdateArgs>),
}

/// The options of the linter that `jactionlint update` accepts too.
#[derive(Debug, usage_rs::Args)]
pub struct Common {
    /// Print verbose logs to stderr
    #[usage(short = 'v', long, bool_value, help_heading = "General", display_order = 102)]
    pub verbose: bool,
    /// Print debug logs to stderr (for development)
    #[usage(long, bool_value, help_heading = "General", display_order = 103)]
    pub debug: bool,
    /// File name used in the output when reading stdin (default <stdin>)
    #[usage(long, value_name = "NAME", allow_hyphen_values, help_heading = "General", display_order = 105)]
    pub stdin_filename: Option<String>,

    /// Output format: text (default), oneline, json, jsonl, sarif, gcc, github, summary, or a Tera template
    /// containing {{ }} or {% %}
    #[usage(
        short = 'f',
        long,
        value_name = "FORMAT",
        allow_hyphen_values,
        choices("text", "oneline", "json", "jsonl", "sarif", "gcc", "github", "summary"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Output",
        display_order = 106
    )]
    pub format: Option<String>,
    /// One line per finding; same as --format oneline
    #[usage(long, bool_value, help_heading = "Output", display_order = 107)]
    pub oneline: bool,
    /// Accepted for compatibility. The text output always shows the rule ID at the end of each finding
    #[usage(long, bool_value, help_heading = "Output", display_order = 108)]
    pub rule_ids: bool,
    /// Colorize the output: always, never or auto (default). Bare --color means always
    #[usage(
        long,
        value_name = "WHEN",
        default_missing = "always",
        require_equals,
        choices("always", "never", "auto"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Output",
        display_order = 109
    )]
    pub color: Option<ColorArg>,
    /// Same as --color=never
    #[usage(long, bool_value, help_heading = "Output", display_order = 110)]
    pub no_color: bool,
    /// Print the documentation URL of the rule of each finding: under the finding (text) or in the message (github)
    #[usage(long, bool_value, help_heading = "Output", display_order = 111)]
    pub show_doc_urls: bool,
    /// Print what the fix of each finding is, or why it has none: under the finding (text) or in the message (github)
    #[usage(long, bool_value, help_heading = "Output", display_order = 112)]
    pub show_fix_status: bool,
    /// Add the events of the workflow and the permissions of the token of the job to each finding of json, jsonl and
    /// sarif
    #[usage(long, bool_value, help_heading = "Output", display_order = 113)]
    pub finding_context: bool,
    /// Hide findings less severe than LEVEL: info (default), warn or error
    #[usage(
        long,
        value_name = "LEVEL",
        allow_hyphen_values,
        choices("info", "warn", "error"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Output",
        display_order = 115
    )]
    pub min_severity: Option<String>,
    /// Show only the findings on the lines that changed since the merge base of REV and HEAD (commits, index, working
    /// tree, and every line of an untracked file). Every file is still checked, so the findings are those of a full
    /// run
    #[usage(long, value_name = "REV", allow_hyphen_values, help_heading = "Output", display_order = 116)]
    pub changed_since: Option<String>,
    /// With --changed-since: lines (default) shows the findings on the changed lines, files shows every finding of a
    /// changed file
    #[usage(
        long,
        value_name = "SCOPE",
        allow_hyphen_values,
        choices("lines", "files"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Output",
        display_order = 117
    )]
    pub changed_scope: Option<String>,

    /// Rule profile: correctness, default or pedantic. Overrides "profile" of the config file
    #[usage(
        short = 'p',
        long,
        value_name = "NAME",
        allow_hyphen_values,
        choices("correctness", "default", "pedantic"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Rules and configuration",
        display_order = 119
    )]
    pub profile: Option<String>,
    /// Use this config file instead of .github/jactionlint.yaml
    #[usage(
        short = 'c',
        long,
        value_name = "FILE",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "Rules and configuration",
        display_order = 120
    )]
    pub config_file: Option<String>,
    /// Ignore findings whose rule ID or message matches PATTERN (a rule ID or a regular expression). Repeatable
    #[usage(
        short = 'i',
        long,
        value_name = "PATTERN",
        allow_hyphen_values,
        complete = complete_rule_id_common,
        help_heading = "Rules and configuration",
        display_order = 121
    )]
    pub ignore: Vec<String>,

    /// Report baseline entries which match no finding any more (implies --baseline)
    #[usage(long, bool_value, help_heading = "Baseline", display_order = 139)]
    pub baseline_check: bool,
    /// Leave baselined findings out of --format sarif instead of marking them suppressed
    #[usage(long, bool_value, help_heading = "Baseline", display_order = 140)]
    pub sarif_hide_baselined: bool,

    /// Run the checks which query the GitHub API. MODE: cache (cache only, no network), strict (fail when a lookup is
    /// skipped) or cache,strict. The environment variable JACTIONLINT_ONLINE sets the default
    #[usage(
        long,
        value_name = "MODE",
        default_missing = "true",
        require_equals,
        choices("cache", "strict", "cache,strict"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "GitHub API (online checks)",
        display_order = 141
    )]
    pub online: Option<OnlineArg>,
    /// REST API URL of a GitHub Enterprise Server, e.g. https://ghe.example.com/api/v3
    #[usage(
        long,
        value_name = "URL",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::Url,
        help_heading = "GitHub API (online checks)",
        display_order = 143
    )]
    pub online_api_url: Option<String>,
    /// Name of the environment variable that holds the GitHub token
    #[usage(
        long,
        value_name = "NAME",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 144
    )]
    pub online_token_env: Option<String>,
    /// File that holds the GitHub token
    #[usage(
        long,
        value_name = "FILE",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "GitHub API (online checks)",
        display_order = 145
    )]
    pub online_token_file: Option<String>,
    /// On a GitHub Enterprise Server, look up the repositories which the Server does not have on api.github.com
    /// (actions synced with GitHub Connect). The token for it is GITHUB_COM_TOKEN. Their names are sent to github.com
    #[usage(
        long,
        value_name = "BOOL",
        default_missing = "true",
        require_equals,
        hide_possible_values,
        help_heading = "GitHub API (online checks)",
        display_order = 146
    )]
    pub online_github_com_fallback: Option<GoBool>,
    /// With the fallback: name of the environment variable that holds the token for api.github.com, tried before
    /// --online-github-com-token-file, $GITHUB_COM_TOKEN and gh
    #[usage(
        long,
        value_name = "NAME",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 147
    )]
    pub online_github_com_token_env: Option<String>,
    /// With the fallback: file that holds the token for api.github.com
    #[usage(
        long,
        value_name = "FILE",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "GitHub API (online checks)",
        display_order = 148
    )]
    pub online_github_com_token_file: Option<String>,
    /// Look up only repositories matching owner/repo PATTERN ("*" is a wildcard). Repeatable
    #[usage(
        long,
        value_name = "PATTERN",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 149
    )]
    pub online_allow: Vec<String>,
    /// Never look up repositories matching owner/repo PATTERN. Repeatable
    #[usage(
        long,
        value_name = "PATTERN",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 150
    )]
    pub online_deny: Vec<String>,
    /// How long a cached GitHub answer is used without revalidation (default 1h; 0 always revalidates)
    #[usage(
        long,
        value_name = "DURATION",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 151
    )]
    pub online_cache_ttl: Option<GoDuration>,
    /// The longest to wait for a GitHub rate limit to reset (default 30s; 0 never waits)
    #[usage(
        long,
        value_name = "DURATION",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 156
    )]
    pub online_max_wait: Option<GoDuration>,

    /// Command or path of shellcheck (default shellcheck). Empty disables the integration. A command given here must
    /// exist (exit status 3 otherwise)
    #[usage(
        long,
        value_name = "CMD",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::CommandName,
        help_heading = "External tools",
        display_order = 157
    )]
    pub shellcheck: Option<String>,
    /// Command or path of pyflakes (default pyflakes). Empty disables the integration. A command given here must exist
    /// (exit status 3 otherwise)
    #[usage(
        long,
        value_name = "CMD",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::CommandName,
        help_heading = "External tools",
        display_order = 158
    )]
    pub pyflakes: Option<String>,
    /// Check the Python scripts with ruff (its pyflakes rules F) instead of pyflakes. The command must exist (exit
    /// status 3 otherwise)
    #[usage(
        long,
        value_name = "CMD",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::CommandName,
        help_heading = "External tools",
        display_order = 159
    )]
    pub ruff: Option<String>,
    /// Let shellcheck read this shellcheckrc instead of passing --norc. Overrides "shellcheck.rcfile" of the config
    /// file
    #[usage(
        long,
        value_name = "FILE",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "External tools",
        display_order = 160
    )]
    pub shellcheck_rcfile: Option<String>,
}

/// The options of the linter that `jactionlint update` does not accept.
#[derive(Debug, usage_rs::Args)]
pub struct LintOnly {
    /// Print the completion script of a shell (bash, zsh, fish, powershell, elvish or nu) and exit. It completes the
    /// options, their values and the rule IDs
    #[usage(
        long,
        value_name = "SHELL",
        allow_hyphen_values,
        choices("bash", "zsh", "fish", "powershell", "elvish", "nu"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "General",
        display_order = 104
    )]
    pub completion: Option<String>,

    /// Do not print the hint line after a text run with many findings, nor the note that shellcheck or pyflakes was
    /// not found
    #[usage(long, bool_value, help_heading = "Output", display_order = 114)]
    pub no_hints: bool,
    /// Exit with status 1 also for findings of level warn and info
    #[usage(long, bool_value, help_heading = "Output", display_order = 118)]
    pub strict_exit: bool,

    /// Write a default config file .github/jactionlint.yaml and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 122)]
    pub init_config: bool,
    /// Rewrite the deprecated keys of the config file and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 123)]
    pub migrate_config: bool,
    /// Rewrite "# zizmor: ignore[...]" comments into "# jactionlint ignore=..." comments and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 124)]
    pub migrate_ignores: bool,
    /// Report only these comma separated rule IDs, also those the profile does not enable. Repeatable
    #[usage(
        long,
        value_name = "RULES",
        allow_hyphen_values,
        complete = complete_rule_list,
        help_heading = "Rules and configuration",
        display_order = 125
    )]
    pub select: Vec<String>,
    /// Apply no ignore comment, no "ignores" or "paths" ignore of the config file and no baseline (--ignore still
    /// applies)
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 126)]
    pub no_ignores: bool,
    /// List every rule ID with its group, profile, level and summary, and exit. --format json prints it as JSON
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 127)]
    pub list_rules: bool,
    /// Print the JSON Schema of the config file (rule IDs and options included) and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 128)]
    pub print_config_schema: bool,
    /// Print the JSON Schema of --format json and jsonl and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 129)]
    pub print_output_schema: bool,
    /// Print the facts of the workflows and actions (events, permissions, concurrency, calls and who calls them,
    /// inputs; with positions and explicit unknowns) as versioned JSON and exit. Nothing is checked
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 130)]
    pub export_facts: bool,
    /// Print the JSON Schema of --export-facts and exit
    #[usage(long, bool_value, help_heading = "Rules and configuration", display_order = 131)]
    pub print_facts_schema: bool,
    /// Print the documentation of a rule ID (summary, group, profile, level, options, fixes and its section of the
    /// checks document) and exit
    #[usage(
        long,
        value_name = "RULE",
        allow_hyphen_values,
        complete = complete_rule_id_lint,
        help_heading = "Rules and configuration",
        display_order = 132
    )]
    pub explain: Option<String>,

    /// Apply the safe automatic fixes in place. --fix=unsafe also applies the fixes that may change behavior
    #[usage(
        long,
        value_name = "unsafe",
        default_missing = "safe",
        require_equals,
        choices("unsafe"),
        choices_strict = false,
        hide_possible_values,
        help_heading = "Fixing",
        display_order = 133
    )]
    pub fix: Option<FixArg>,
    /// Print what --fix would change as a unified diff and write nothing (implies --fix)
    #[usage(long, bool_value, help_heading = "Fixing", display_order = 134)]
    pub diff: bool,
    /// With --fix or --diff: apply only the fixes of these comma separated rule IDs
    #[usage(
        long,
        value_name = "RULES",
        allow_hyphen_values,
        complete = complete_rule_list,
        help_heading = "Fixing",
        display_order = 135
    )]
    pub fix_rules: Option<String>,

    /// Hide the findings recorded in the baseline (default .github/jactionlint-baseline.json). --baseline=FILE reads
    /// another file
    #[usage(
        long,
        value_name = "FILE",
        require_equals,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "Baseline",
        display_order = 136
    )]
    pub baseline: Option<Option<BaselineFile>>,
    /// Ignore the baseline even when the config file enables it
    #[usage(long, bool_value, help_heading = "Baseline", display_order = 137)]
    pub no_baseline: bool,
    /// Record the current findings as the baseline and exit 0. --baseline-write=FILE writes another file
    #[usage(
        long,
        value_name = "FILE",
        require_equals,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "Baseline",
        display_order = 138
    )]
    pub baseline_write: Option<Option<BaselineFile>>,

    /// Never use the network, even when the config file enables the online checks
    #[usage(long, bool_value, help_heading = "GitHub API (online checks)", display_order = 142)]
    pub no_online: bool,
    /// Report how long the jobs of the workflows really took in their latest successful runs, with a timeout-minutes
    /// to consider for each. Implies --online, writes nothing and suggests no value without enough runs. --format
    /// text or json
    #[usage(long, bool_value, help_heading = "GitHub API (online checks)", display_order = 152)]
    pub suggest_timeouts: bool,
    /// With --suggest-timeouts: how many of the latest successful runs of each workflow are read (1 to 100, default
    /// 20). Each run costs a request
    #[usage(
        long,
        value_name = "N",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 153
    )]
    pub timeout_history_runs: Option<GoInt>,
    /// With --suggest-timeouts: the longest duration on record is multiplied by FACTOR (at least 1, default 2) and
    /// rounded up to whole minutes
    #[usage(
        long,
        value_name = "FACTOR",
        allow_hyphen_values,
        help_heading = "GitHub API (online checks)",
        display_order = 154
    )]
    pub timeout_buffer: Option<GoFloat>,
    /// Write how complete the online checks were (checked, excluded, skipped lookups, cache age) to FILE as JSON,
    /// whatever the --format. The file always says whether they ran
    #[usage(
        long,
        value_name = "FILE",
        allow_hyphen_values,
        value_hint = usage_rs::ValueHint::FilePath,
        help_heading = "GitHub API (online checks)",
        display_order = 155
    )]
    pub online_report: Option<String>,
}

/// `DefaultTimeoutHistoryRuns` and `DefaultTimeoutBuffer`.
pub const DEFAULT_TIMEOUT_HISTORY_RUNS: i64 = 20;
pub const DEFAULT_TIMEOUT_BUFFER: f64 = 2.0;
const SECOND: i64 = 1_000_000_000;
/// The default of --online-cache-ttl and of --online-max-wait, in nanoseconds.
pub const DEFAULT_ONLINE_CACHE_TTL: i64 = 3600 * SECOND;
pub const DEFAULT_ONLINE_MAX_WAIT: i64 = 30 * SECOND;

/// The value of --color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorArg(pub ColorOption);

impl std::str::FromStr for ColorArg {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        Ok(ColorArg(match v.to_lowercase().as_str() {
            "always" | "yes" | "true" => ColorOption::Always,
            "never" | "no" | "false" => ColorOption::Never,
            "auto" => ColorOption::Auto,
            _ => return Err("use always, never or auto".to_string()),
        }))
    }
}

/// The value of --fix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FixMode {
    #[default]
    None,
    Safe,
    Unsafe,
}

/// The value of --fix: a bare --fix is "safe".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixArg(pub FixMode);

impl std::str::FromStr for FixArg {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        match v.to_lowercase().as_str() {
            "safe" => Ok(FixArg(FixMode::Safe)),
            "unsafe" => Ok(FixArg(FixMode::Unsafe)),
            _ => Err("use --fix or --fix=unsafe".to_string()),
        }
    }
}

/// The value of --online: a bare --online is the plain online mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnlineArg(pub OnlineMode);

impl std::str::FromStr for OnlineArg {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        OnlineMode::parse(v).map(OnlineArg)
    }
}

/// The file of --baseline=FILE and --baseline-write=FILE, which must not be empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineFile(pub String);

impl std::str::FromStr for BaselineFile {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        if v.is_empty() {
            return Err("the value must not be empty. omit it to use the default file".to_string());
        }
        Ok(BaselineFile(v.to_string()))
    }
}

/// A boolean value after `=`, as `strconv.ParseBool` reads it: `1`, `t`, `true`, `0`, `f`, `false` and their
/// capitalized forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoBool(pub bool);

impl std::str::FromStr for GoBool {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        match v {
            "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(GoBool(true)),
            "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(GoBool(false)),
            _ => Err("use true or false".to_string()),
        }
    }
}

/// A duration as Go writes it (`30s`, `1h30m`), in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoDuration(pub i64);

impl std::str::FromStr for GoDuration {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        parse_duration(v).map(GoDuration)
    }
}

/// An integer as `strconv.ParseInt(s, 0, 64)` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoInt(pub i64);

impl std::str::FromStr for GoInt {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        jactionlint_core::gofmt::go_parse_int(v).map(GoInt)
    }
}

/// A number as `strconv.ParseFloat(s, 64)` reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GoFloat(pub f64);

impl std::str::FromStr for GoFloat {
    type Err = String;

    fn from_str(v: &str) -> Result<Self, String> {
        jactionlint_core::gofmt::go_parse_float(v).map(GoFloat)
    }
}

/// The rule IDs, for the completion of `--ignore` and `--explain`.
fn rule_id_candidates(prefix: &str) -> Vec<Candidate<'static>> {
    let _ = prefix;
    rules().iter().map(|r| Candidate::described(r.id, r.summary)).collect()
}

/// The rule IDs after the last comma of a comma-separated list, for `--select` and `--fix-rules`. The shell replaces
/// the whole word, so each candidate repeats the IDs before the last comma.
fn rule_list_candidates(prefix: &str) -> Vec<Candidate<'static>> {
    let head = match prefix.rfind(',') {
        Some(i) => &prefix[..=i],
        None => "",
    };
    rules().iter().map(|r| Candidate::described(format!("{head}{}", r.id), r.summary)).collect()
}

fn complete_rule_id_common(
    _: &<Common as usage_rs::spec::CommandArgs>::Partial,
    ctx: &CompleteCtx<'_>,
) -> Vec<Candidate<'static>> {
    rule_id_candidates(ctx.prefix)
}

fn complete_rule_id_lint(
    _: &<LintOnly as usage_rs::spec::CommandArgs>::Partial,
    ctx: &CompleteCtx<'_>,
) -> Vec<Candidate<'static>> {
    rule_id_candidates(ctx.prefix)
}

fn complete_rule_list(
    _: &<LintOnly as usage_rs::spec::CommandArgs>::Partial,
    ctx: &CompleteCtx<'_>,
) -> Vec<Candidate<'static>> {
    rule_list_candidates(ctx.prefix)
}

/// The single-dash long options of actionlint 1 and the option of jactionlint which replaces each. `-baseline=false`
/// and `-online=false` are `--no-baseline` and `--no-online`.
pub const LEGACY_OPTIONS: &[(&str, &str)] = &[
    ("help", "--help"),
    ("version", "--version"),
    ("verbose", "--verbose"),
    ("debug", "--debug"),
    ("stdin-filename", "--stdin-filename"),
    ("format", "--format"),
    ("oneline", "--oneline"),
    ("rule-ids", "--rule-ids"),
    ("color", "--color"),
    ("no-color", "--no-color"),
    ("no-hints", "--no-hints"),
    ("min-severity", "--min-severity"),
    ("strict-exit", "--strict-exit"),
    ("profile", "--profile"),
    ("config-file", "--config-file"),
    ("ignore", "--ignore"),
    ("init-config", "--init-config"),
    ("migrate-config", "--migrate-config"),
    ("migrate-ignores", "--migrate-ignores"),
    ("fix", "--fix"),
    ("diff", "--diff"),
    ("rules", "--fix-rules"),
    ("baseline", "--baseline"),
    ("baseline-write", "--baseline-write"),
    ("baseline-check", "--baseline-check"),
    ("sarif-hide-baselined", "--sarif-hide-baselined"),
    ("online", "--online"),
    ("online-api-url", "--online-api-url"),
    ("online-token-env", "--online-token-env"),
    ("online-token-file", "--online-token-file"),
    ("online-allow", "--online-allow"),
    ("online-deny", "--online-deny"),
    ("online-cache-ttl", "--online-cache-ttl"),
    ("online-max-wait", "--online-max-wait"),
    ("shellcheck", "--shellcheck"),
    ("pyflakes", "--pyflakes"),
];

/// `legacyHint`: the replacement of an argument which is a single-dash long option of actionlint 1, or `None`.
pub fn legacy_replacement(arg: &str) -> Option<(String, String)> {
    let b = arg.as_bytes();
    if b.len() < 3 || b[0] != b'-' || b[1] == b'-' {
        return None;
    }
    let (name, val) = match arg[1..].split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (&arg[1..], None),
    };
    let (_, repl) = LEGACY_OPTIONS.iter().find(|(n, _)| *n == name)?;
    let mut repl = repl.to_string();
    if let Some(v) = val
        && (name == "baseline" || name == "online")
        && matches!(v.to_lowercase().as_str(), "false" | "off" | "0")
    {
        repl = format!("--no-{name}");
    }
    Some((format!("-{name}"), repl))
}

/// The error for a single-dash long option of actionlint 1 in the arguments of the linter or of `update`, which
/// usage-rs would read as a bundle of short options (`-format` is `-f ormat`). The values of the options are skipped,
/// so `--ignore -format` is not one.
pub fn legacy_error(args: &[String]) -> Option<String> {
    let cmd = Cli::command();
    let cmd = match args.first().map(String::as_str) {
        Some("update") => cmd.subcommands.iter().copied().find(|c| c.name == "update").unwrap_or(cmd),
        _ => cmd,
    };
    let takes_separate_value = |f: &usage_rs::Flag<'_>| f.takes_value && !f.require_equals;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            break;
        }
        if a.len() < 2 || !a.starts_with('-') {
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if !rest.contains('=') && cmd.flags.iter().any(|f| f.longs.contains(&rest) && takes_separate_value(f)) {
                i += 1; // the next argument is its value, whatever it looks like
            }
            continue;
        }
        if let Some((old, new)) = legacy_replacement(a) {
            return Some(format!(
                "error: unexpected argument {} found\n\n  tip: jactionlint spells long options with two dashes: {}\n\nFor more information, try '--help'.\n",
                quote(&old),
                quote(&new)
            ));
        }
        for (j, c) in a.bytes().enumerate().skip(1) {
            let Some(f) = cmd.flags.iter().find(|f| f.shorts.contains(&c)) else { continue };
            if !f.takes_value {
                continue;
            }
            if j == a.len() - 1 && takes_separate_value(f) {
                i += 1;
            }
            break; // the rest of the argument is the value
        }
    }
    None
}

/// A name quoted as usage-rs quotes it in its messages.
fn quote(s: &str) -> String {
    format!("'{s}'")
}

/// `time.ParseDuration`, in nanoseconds, with the errors of Go.
pub fn parse_duration(orig: &str) -> Result<i64, String> {
    let invalid = || format!("time: invalid duration {}", go_quote(orig));
    let mut s = orig;
    let mut neg = false;
    if let Some(c) = s.chars().next()
        && (c == '-' || c == '+')
    {
        neg = c == '-';
        s = &s[1..];
    }
    if s == "0" {
        return Ok(0);
    }
    if s.is_empty() {
        return Err(invalid());
    }
    let mut d: u64 = 0;
    while !s.is_empty() {
        let b = s.as_bytes();
        if !(b[0] == b'.' || b[0].is_ascii_digit()) {
            return Err(invalid());
        }
        let int_len = b.iter().take_while(|c| c.is_ascii_digit()).count();
        let mut v: u64 = 0;
        for &c in &b[..int_len] {
            if v > (1 << 63) / 10 {
                return Err(invalid());
            }
            v = v * 10 + u64::from(c - b'0');
            if v > 1 << 63 {
                return Err(invalid());
            }
        }
        let pre = int_len > 0;
        s = &s[int_len..];
        let (mut f, mut scale, mut post) = (0u64, 1f64, false);
        if let Some(rest) = s.strip_prefix('.') {
            s = rest;
            let n = s.bytes().take_while(|c| c.is_ascii_digit()).count();
            let mut overflow = false;
            for &c in &s.as_bytes()[..n] {
                if overflow || f > (1 << 63) / 10 {
                    overflow = true;
                    continue;
                }
                let y = f * 10 + u64::from(c - b'0');
                if y > 1 << 63 {
                    overflow = true;
                    continue;
                }
                f = y;
                scale *= 10.0;
            }
            post = n > 0;
            s = &s[n..];
        }
        if !pre && !post {
            return Err(invalid());
        }
        let ulen = s.bytes().take_while(|&c| c != b'.' && !c.is_ascii_digit()).count();
        if ulen == 0 {
            return Err(format!("time: missing unit in duration {}", go_quote(orig)));
        }
        let u = &s[..ulen];
        s = &s[ulen..];
        let unit: u64 = match u {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60_000_000_000,
            "h" => 3_600_000_000_000,
            _ => return Err(format!("time: unknown unit {} in duration {}", go_quote(u), go_quote(orig))),
        };
        if v > (1 << 63) / unit {
            return Err(invalid());
        }
        v *= unit;
        if f > 0 {
            v += (f as f64 * (unit as f64 / scale)) as u64;
            if v > 1 << 63 {
                return Err(invalid());
            }
        }
        d += v;
        if d > 1 << 63 {
            return Err(invalid());
        }
    }
    if neg {
        return Ok((d as i64).wrapping_neg());
    }
    if d > (1 << 63) - 1 {
        return Err(invalid());
    }
    Ok(d as i64)
}

/// Splits the values of a repeatable list option at the commas (`stringListFlag`).
pub fn split_list(values: &[String]) -> Vec<String> {
    values.iter().flat_map(|v| v.split(',')).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// What the command line parsed to, or what to print instead.
#[derive(Debug)]
pub enum Parsed {
    Cli(Box<Cli>),
    /// A help page, a usage spec or a completion answer for stdout: exit status 0
    Stdout(String),
    /// A usage error for stderr: exit status 2
    Stderr(String),
}

/// Whether text for a stream that is a terminal or not is colored, as usage-rs decides it for its own streams:
/// `NO_COLOR` turns color off and `CLICOLOR_FORCE` on.
fn colored(terminal: bool) -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    terminal || std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| v != "0")
}

/// Parses the arguments after the program name. `stdout_terminal` and `stderr_terminal` say whether the help page
/// and the error message may be colored.
pub fn parse(args: &[String], stdout_terminal: bool, stderr_terminal: bool) -> Parsed {
    let words: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
    let argv: Vec<&std::ffi::OsStr> = words.iter().map(|w| w.as_os_str()).collect();
    if let Some(spec) = Cli::spec_request(&argv) {
        return Parsed::Stdout(spec);
    }
    if let Some(answer) = Cli::completion_request(&words) {
        return Parsed::Stdout(answer);
    }
    // `run` and `cache` never had the options of actionlint 1
    if !matches!(args.first().map(String::as_str), Some("run" | "cache"))
        && let Some(msg) = legacy_error(args)
    {
        return Parsed::Stderr(msg);
    }
    match Cli::parse_from(&argv) {
        Ok(cli) => Parsed::Cli(Box::new(cli)),
        Err(usage_rs::Error::Help { cmd, long }) => {
            let style =
                if colored(stdout_terminal) { usage_rs::help::Style::COLOURED } else { usage_rs::help::Style::PLAIN };
            Parsed::Stdout(Cli::render_help_styled(cmd, long, style).unwrap_or_default())
        }
        Err(e) => {
            let style = if colored(stderr_terminal) {
                usage_rs::diagnostic::Style::COLOURED
            } else {
                usage_rs::diagnostic::Style::PLAIN
            };
            Parsed::Stderr(usage_rs::diagnostic::render(Cli::spec(), &argv, &e, style))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> Cli {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match parse(&a, false, false) {
            Parsed::Cli(c) => *c,
            Parsed::Stdout(s) | Parsed::Stderr(s) => panic!("{args:?}: {s}"),
        }
    }

    fn parse_err(args: &[&str]) -> String {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match parse(&a, false, false) {
            Parsed::Stderr(s) => s,
            Parsed::Cli(_) => panic!("{args:?} parsed"),
            Parsed::Stdout(s) => panic!("{args:?}: stdout {s}"),
        }
    }

    #[test]
    fn options_parse_like_v2() {
        let f = parse_ok(&["-fjson", "x.yaml", "--ignore", "a", "-i=b", "-vc", "cfg.yaml", "--", "-y"]);
        assert_eq!(f.common.format.as_deref(), Some("json"));
        assert_eq!(f.common.ignore, ["a", "b"]);
        assert!(f.common.verbose);
        assert_eq!(f.common.config_file.as_deref(), Some("cfg.yaml"));
        assert_eq!(f.files, ["x.yaml", "-y"]);
        assert!(f.common.profile.is_none());

        let f = parse_ok(&["--baseline", "x.yaml", "--color", "--fix=unsafe", "--online=cache"]);
        assert_eq!(f.lint.baseline, Some(None));
        assert_eq!(f.files, ["x.yaml"]);
        assert_eq!(f.common.color, Some(ColorArg(ColorOption::Always)));
        assert_eq!(f.lint.fix, Some(FixArg(FixMode::Unsafe)));
        assert_eq!(f.common.online, Some(OnlineArg(OnlineMode::Cache)));
        assert_eq!(parse_ok(&["-"]).files, ["-"]);
        assert!(!parse_ok(&["--verbose=false"]).common.verbose);
        // A value is taken whatever it looks like
        assert_eq!(parse_ok(&["--ignore", "-x", "--format", "--"]).common.ignore, ["-x"]);
        // A file named like a subcommand is a file after an option or another file
        assert!(parse_ok(&["x.yaml", "update"]).command.is_none());
    }

    /// `TestFixFlag`: the values of --fix, in any case; a bare --fix is "safe".
    #[test]
    fn fix_flag() {
        assert_eq!(parse_ok(&[]).lint.fix, None);
        assert_eq!(parse_ok(&["--fix"]).lint.fix, Some(FixArg(FixMode::Safe)));
        assert_eq!(parse_ok(&["--fix=safe"]).lint.fix, Some(FixArg(FixMode::Safe)));
        assert_eq!(parse_ok(&["--fix=UNSAFE"]).lint.fix, Some(FixArg(FixMode::Unsafe)));
        let f = parse_ok(&["--fix", "unsafe"]);
        assert_eq!((f.lint.fix, f.files.as_slice()), (Some(FixArg(FixMode::Safe)), &["unsafe".to_string()][..]));
        for v in ["true", "false", ""] {
            let e = parse_err(&[&format!("--fix={v}")]);
            assert!(e.contains("use --fix or --fix=unsafe"), "--fix={v}: {e}");
        }
    }

    #[test]
    fn errors() {
        let e = parse_err(&["-format", "json"]);
        assert!(e.starts_with("error: unexpected argument '-format' found"), "{e}");
        assert!(e.contains("'--format'"), "{e}");
        assert!(parse_err(&["-baseline=false"]).contains("'--no-baseline'"));
        assert!(parse_err(&["update", "-format", "json"]).contains("'--format'"));
        // the value of an option is not an option of actionlint 1
        assert_eq!(parse_ok(&["--ignore", "-format"]).common.ignore, ["-format"]);
        assert_eq!(parse_ok(&["-i", "-format"]).common.ignore, ["-format"]);
        let e = parse_err(&["--form"]);
        assert!(e.starts_with("error: unexpected argument '--form' found"), "{e}");
        assert!(parse_err(&["--format"]).contains("a value is required for '--format <FORMAT>'"));
        assert!(parse_err(&["-x"]).contains("unexpected argument '-x'"));
        assert!(parse_err(&["--color=pink"]).contains("use always, never or auto"));
        assert!(parse_err(&["--online-max-wait=1x"]).contains(r#"time: unknown unit "x" in duration "1x""#));
        assert!(parse_err(&["--baseline="]).contains("the value must not be empty"));
        assert!(parse_err(&["--timeout-history-runs=x"]).contains("strconv.ParseInt"));
        assert!(parse_err(&["-v", "update"]).contains("cannot be used with arguments"));
    }

    #[test]
    fn help_and_spec() {
        let a = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let Parsed::Stdout(h) = parse(&a(&["--help"]), false, false) else { panic!("no help") };
        assert!(h.contains("  -c, --config-file <FILE>"), "{h}");
        assert!(h.contains("      --baseline[=FILE]"), "{h}");
        let general = h.find("\nGeneral:").unwrap();
        let output = h.find("\nOutput:").unwrap();
        let external = h.find("\nExternal tools:").unwrap();
        assert!(general < output && output < external, "{h}");
        let Parsed::Stdout(s) = parse(&a(&["__usage_spec__"]), false, false) else { panic!("no spec") };
        assert!(s.contains("bin jactionlint"), "{s}");
    }

    #[test]
    fn rule_lists_complete_after_the_last_comma() {
        let c = rule_list_candidates("action-syntax,");
        assert!(c.iter().all(|c| c.value.starts_with("action-syntax,")));
        assert!(c.iter().any(|c| c.value == "action-syntax,expression-syntax"));
    }

    #[test]
    fn choices_are_the_native_formats() {
        let flag = Cli::spec().root.flags.iter().find(|f| f.flag.longs == ["format"]).unwrap();
        assert_eq!(flag.choices, crate::format::NATIVE_FORMATS);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("1h30m"), Ok(5400 * SECOND));
        assert_eq!(parse_duration("1.5s"), Ok(1_500_000_000));
        assert_eq!(parse_duration("1"), Err(r#"time: missing unit in duration "1""#.to_string()));
    }
}
