//! The port of command_options.go: the table of the options, their parser and the help text.
//!
//! v2 parses the command line with spf13/pflag. This parser reproduces what pflag accepts and the errors it gives
//! (after the rewording of `usageMessage`), so that a command line means the same and fails the same: `--long=value`
//! and `--long value`, short options which bundle (`-fq`) and take a value attached or separate (`-cfile`, `-c file`,
//! `-c=file`), options with an optional value which take it only after `=`, options mixed with the operands, `--`
//! which ends the options and a lone `-` operand.

use std::collections::BTreeMap;

use jactionlint_config::online::OnlineMode;
use jactionlint_core::gofmt::go_quote;

use crate::linter::ColorOption;

/// `optionalValueSentinel`: what a bare `--baseline` or `--baseline-write` stores.
const OPTIONAL_VALUE_SENTINEL: &str = "\x00default";

/// `cliOption`: one option, for the help text, the completion scripts and the tests.
#[derive(Debug, Clone, Copy)]
pub struct CliOption {
    /// The heading in the help output.
    pub group: &'static str,
    /// The name without the leading dashes.
    pub long: &'static str,
    /// One letter or empty.
    pub short: &'static str,
    /// The metavar of the value, empty for a boolean option.
    pub arg_name: &'static str,
    /// The value can only be given as `--long=VALUE`.
    pub optional: bool,
    /// The v1 spelling, empty for a new option.
    pub replaces: &'static str,
    /// The text of --help.
    pub help: &'static str,
}

const fn o(
    group: &'static str,
    long: &'static str,
    short: &'static str,
    arg_name: &'static str,
    optional: bool,
    replaces: &'static str,
    help: &'static str,
) -> CliOption {
    CliOption { group, long, short, arg_name, optional, replaces, help }
}

/// `cliGroups`: the headings of the help output in order.
pub const CLI_GROUPS: &[&str] = &[
    "General",
    "Output",
    "Rules and configuration",
    "Fixing",
    "Baseline",
    "GitHub API (online checks)",
    "External tools",
];

const BASELINE_HELP: &str = concat!(
    "Hide the findings recorded in the baseline (default ",
    ".github/jactionlint-baseline.json",
    "). --baseline=FILE reads another file"
);

/// `cliOptions`: every option in the order of the help output.
pub const CLI_OPTIONS: &[CliOption] = &[
    o("General", "help", "h", "", false, "-help", "Show this help and exit"),
    o(
        "General",
        "version",
        "V",
        "",
        false,
        "-version",
        "Show the version and how this binary was installed, then exit",
    ),
    o("General", "verbose", "v", "", false, "-verbose", "Print verbose logs to stderr"),
    o("General", "debug", "", "", false, "-debug", "Print debug logs to stderr (for development)"),
    o(
        "General",
        "completion",
        "",
        "SHELL",
        false,
        "",
        "Print the completion script of a shell (bash, zsh, fish or powershell) and exit. It completes the options, their values and the rule IDs",
    ),
    o(
        "General",
        "stdin-filename",
        "",
        "NAME",
        false,
        "-stdin-filename",
        "File name used in the output when reading stdin (default <stdin>)",
    ),
    o(
        "Output",
        "format",
        "f",
        "FORMAT",
        false,
        "-format",
        "Output format: text (default), oneline, json, jsonl, sarif, gcc, github, summary, or a Tera template containing {{ }} or {% %}",
    ),
    o("Output", "oneline", "", "", false, "-oneline", "One line per finding; same as --format oneline"),
    o(
        "Output",
        "rule-ids",
        "",
        "",
        false,
        "-rule-ids",
        "Accepted for compatibility. The text output always shows the rule ID at the end of each finding",
    ),
    o(
        "Output",
        "color",
        "",
        "WHEN",
        true,
        "-color",
        "Colorize the output: always, never or auto (default). Bare --color means always",
    ),
    o("Output", "no-color", "", "", false, "-no-color", "Same as --color=never"),
    o(
        "Output",
        "show-doc-urls",
        "",
        "",
        false,
        "",
        "Print the documentation URL of the rule of each finding: under the finding (text) or in the message (github)",
    ),
    o(
        "Output",
        "show-fix-status",
        "",
        "",
        false,
        "",
        "Print what the fix of each finding is, or why it has none: under the finding (text) or in the message (github)",
    ),
    o(
        "Output",
        "finding-context",
        "",
        "",
        false,
        "",
        "Add the events of the workflow and the permissions of the token of the job to each finding of json, jsonl and sarif",
    ),
    o(
        "Output",
        "no-hints",
        "",
        "",
        false,
        "-no-hints",
        "Do not print the hint line after a text run with many findings, nor the note that shellcheck or pyflakes was not found",
    ),
    o(
        "Output",
        "min-severity",
        "",
        "LEVEL",
        false,
        "-min-severity",
        "Hide findings less severe than LEVEL: info (default), warn or error",
    ),
    o(
        "Output",
        "changed-since",
        "",
        "REV",
        false,
        "",
        "Show only the findings on the lines that changed since the merge base of REV and HEAD (commits, index, working tree, and every line of an untracked file). Every file is still checked, so the findings are those of a full run",
    ),
    o(
        "Output",
        "changed-scope",
        "",
        "SCOPE",
        false,
        "",
        "With --changed-since: lines (default) shows the findings on the changed lines, files shows every finding of a changed file",
    ),
    o(
        "Output",
        "strict-exit",
        "",
        "",
        false,
        "-strict-exit",
        "Exit with status 1 also for findings of level warn and info",
    ),
    o(
        "Rules and configuration",
        "profile",
        "p",
        "NAME",
        false,
        "-profile",
        "Rule profile: correctness, default or pedantic. Overrides \"profile\" of the config file",
    ),
    o(
        "Rules and configuration",
        "config-file",
        "c",
        "FILE",
        false,
        "-config-file",
        "Use this config file instead of .github/jactionlint.yaml",
    ),
    o(
        "Rules and configuration",
        "ignore",
        "i",
        "PATTERN",
        false,
        "-ignore",
        "Ignore findings whose rule ID or message matches PATTERN (a rule ID or a regular expression). Repeatable",
    ),
    o(
        "Rules and configuration",
        "init-config",
        "",
        "",
        false,
        "-init-config",
        "Write a default config file .github/jactionlint.yaml and exit",
    ),
    o(
        "Rules and configuration",
        "migrate-config",
        "",
        "",
        false,
        "-migrate-config",
        "Rewrite the deprecated keys of the config file and exit",
    ),
    o(
        "Rules and configuration",
        "migrate-ignores",
        "",
        "",
        false,
        "-migrate-ignores",
        "Rewrite \"# zizmor: ignore[...]\" comments into \"# jactionlint ignore=...\" comments and exit",
    ),
    o(
        "Rules and configuration",
        "select",
        "",
        "RULES",
        false,
        "",
        "Report only these comma separated rule IDs, also those the profile does not enable. Repeatable",
    ),
    o(
        "Rules and configuration",
        "no-ignores",
        "",
        "",
        false,
        "",
        "Apply no ignore comment, no \"ignores\" or \"paths\" ignore of the config file and no baseline (--ignore still applies)",
    ),
    o(
        "Rules and configuration",
        "list-rules",
        "",
        "",
        false,
        "",
        "List every rule ID with its group, profile, level and summary, and exit. --format json prints it as JSON",
    ),
    o(
        "Rules and configuration",
        "print-config-schema",
        "",
        "",
        false,
        "",
        "Print the JSON Schema of the config file (rule IDs and options included) and exit",
    ),
    o(
        "Rules and configuration",
        "print-output-schema",
        "",
        "",
        false,
        "",
        "Print the JSON Schema of --format json and jsonl and exit",
    ),
    o(
        "Rules and configuration",
        "export-facts",
        "",
        "",
        false,
        "",
        "Print the facts of the workflows and actions (events, permissions, concurrency, calls and who calls them, inputs; with positions and explicit unknowns) as versioned JSON and exit. Nothing is checked",
    ),
    o(
        "Rules and configuration",
        "print-facts-schema",
        "",
        "",
        false,
        "",
        "Print the JSON Schema of --export-facts and exit",
    ),
    o(
        "Rules and configuration",
        "explain",
        "",
        "RULE",
        false,
        "",
        "Print the documentation of a rule ID (summary, group, profile, level, options, fixes and its section of the checks document) and exit",
    ),
    o(
        "Fixing",
        "fix",
        "",
        "unsafe",
        true,
        "-fix",
        "Apply the safe automatic fixes in place. --fix=unsafe also applies the fixes that may change behavior",
    ),
    o(
        "Fixing",
        "diff",
        "",
        "",
        false,
        "-diff",
        "Print what --fix would change as a unified diff and write nothing (implies --fix)",
    ),
    o(
        "Fixing",
        "fix-rules",
        "",
        "RULES",
        false,
        "-rules",
        "With --fix or --diff: apply only the fixes of these comma separated rule IDs",
    ),
    o("Baseline", "baseline", "", "FILE", true, "-baseline", BASELINE_HELP),
    o(
        "Baseline",
        "no-baseline",
        "",
        "",
        false,
        "-baseline=false",
        "Ignore the baseline even when the config file enables it",
    ),
    o(
        "Baseline",
        "baseline-write",
        "",
        "FILE",
        true,
        "-baseline-write",
        "Record the current findings as the baseline and exit 0. --baseline-write=FILE writes another file",
    ),
    o(
        "Baseline",
        "baseline-check",
        "",
        "",
        false,
        "-baseline-check",
        "Report baseline entries which match no finding any more (implies --baseline)",
    ),
    o(
        "Baseline",
        "sarif-hide-baselined",
        "",
        "",
        false,
        "-sarif-hide-baselined",
        "Leave baselined findings out of --format sarif instead of marking them suppressed",
    ),
    o(
        "GitHub API (online checks)",
        "online",
        "",
        "MODE",
        true,
        "-online",
        "Run the checks which query the GitHub API. MODE: cache (cache only, no network), strict (fail when a lookup is skipped) or cache,strict. The environment variable JACTIONLINT_ONLINE sets the default",
    ),
    o(
        "GitHub API (online checks)",
        "no-online",
        "",
        "",
        false,
        "-online=false",
        "Never use the network, even when the config file enables the online checks",
    ),
    o(
        "GitHub API (online checks)",
        "online-api-url",
        "",
        "URL",
        false,
        "-online-api-url",
        "REST API URL of a GitHub Enterprise Server, e.g. https://ghe.example.com/api/v3",
    ),
    o(
        "GitHub API (online checks)",
        "online-token-env",
        "",
        "NAME",
        false,
        "-online-token-env",
        "Name of the environment variable that holds the GitHub token",
    ),
    o(
        "GitHub API (online checks)",
        "online-token-file",
        "",
        "FILE",
        false,
        "-online-token-file",
        "File that holds the GitHub token",
    ),
    o(
        "GitHub API (online checks)",
        "online-github-com-fallback",
        "",
        "",
        false,
        "",
        "On a GitHub Enterprise Server, look up the repositories which the Server does not have on api.github.com (actions synced with GitHub Connect). The token for it is GITHUB_COM_TOKEN. Their names are sent to github.com",
    ),
    o(
        "GitHub API (online checks)",
        "online-github-com-token-env",
        "",
        "NAME",
        false,
        "",
        "With the fallback: name of the environment variable that holds the token for api.github.com, tried before --online-github-com-token-file, $GITHUB_COM_TOKEN and gh",
    ),
    o(
        "GitHub API (online checks)",
        "online-github-com-token-file",
        "",
        "FILE",
        false,
        "",
        "With the fallback: file that holds the token for api.github.com",
    ),
    o(
        "GitHub API (online checks)",
        "online-allow",
        "",
        "PATTERN",
        false,
        "-online-allow",
        "Look up only repositories matching owner/repo PATTERN (\"*\" is a wildcard). Repeatable",
    ),
    o(
        "GitHub API (online checks)",
        "online-deny",
        "",
        "PATTERN",
        false,
        "-online-deny",
        "Never look up repositories matching owner/repo PATTERN. Repeatable",
    ),
    o(
        "GitHub API (online checks)",
        "online-cache-ttl",
        "",
        "DURATION",
        false,
        "-online-cache-ttl",
        "How long a cached GitHub answer is used without revalidation (default 1h; 0 always revalidates)",
    ),
    o(
        "GitHub API (online checks)",
        "suggest-timeouts",
        "",
        "",
        false,
        "",
        "Report how long the jobs of the workflows really took in their latest successful runs, with a timeout-minutes to consider for each. Implies --online, writes nothing and suggests no value without enough runs. --format text or json",
    ),
    o(
        "GitHub API (online checks)",
        "timeout-history-runs",
        "",
        "N",
        false,
        "",
        "With --suggest-timeouts: how many of the latest successful runs of each workflow are read (1 to 100, default 20). Each run costs a request",
    ),
    o(
        "GitHub API (online checks)",
        "timeout-buffer",
        "",
        "FACTOR",
        false,
        "",
        "With --suggest-timeouts: the longest duration on record is multiplied by FACTOR (at least 1, default 2) and rounded up to whole minutes",
    ),
    o(
        "GitHub API (online checks)",
        "online-report",
        "",
        "FILE",
        false,
        "",
        "Write how complete the online checks were (checked, excluded, skipped lookups, cache age) to FILE as JSON, whatever the --format. The file always says whether they ran",
    ),
    o(
        "GitHub API (online checks)",
        "online-max-wait",
        "",
        "DURATION",
        false,
        "-online-max-wait",
        "The longest to wait for a GitHub rate limit to reset (default 30s; 0 never waits)",
    ),
    o(
        "External tools",
        "shellcheck",
        "",
        "CMD",
        false,
        "-shellcheck",
        "Command or path of shellcheck (default shellcheck). Empty disables the integration. A command given here must exist (exit status 3 otherwise)",
    ),
    o(
        "External tools",
        "pyflakes",
        "",
        "CMD",
        false,
        "-pyflakes",
        "Command or path of pyflakes (default pyflakes). Empty disables the integration. A command given here must exist (exit status 3 otherwise)",
    ),
    o(
        "External tools",
        "ruff",
        "",
        "CMD",
        false,
        "",
        "Check the Python scripts with ruff (its pyflakes rules F) instead of pyflakes. The command must exist (exit status 3 otherwise)",
    ),
    o(
        "External tools",
        "shellcheck-rcfile",
        "",
        "FILE",
        false,
        "",
        "Let shellcheck read this shellcheckrc instead of passing --norc. Overrides \"shellcheck.rcfile\" of the config file",
    ),
];

/// `legacyOptions`: every v1 single-dash long option with its replacement.
fn legacy_options() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for o in CLI_OPTIONS {
        let Some(r) = o.replaces.strip_prefix('-') else { continue };
        let name = r.split_once('=').map_or(r, |(n, _)| n);
        if name.len() < 2 {
            continue;
        }
        // -baseline=false and -online=false are rows of their own but the bare -baseline is --baseline
        m.entry(name.to_string()).or_insert_with(|| format!("--{}", o.long));
    }
    m.insert("help".to_string(), "--help".to_string());
    m
}

/// `legacyHint`: the message for an argument which is a v1 option, or `None`.
pub fn legacy_hint(arg: &str) -> Option<String> {
    let b = arg.as_bytes();
    if b.len() < 3 || b[0] != b'-' || b[1] == b'-' {
        return None;
    }
    let (name, val) = match arg[1..].split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (&arg[1..], None),
    };
    let mut repl = legacy_options().get(name)?.clone();
    if let Some(v) = val
        && (name == "baseline" || name == "online")
        && matches!(v.to_lowercase().as_str(), "false" | "off" | "0")
    {
        repl = format!("--no-{name}");
    }
    Some(format!("unknown option -{name}; did you mean {repl}?"))
}

/// `optionalValueFlag`: --baseline and --baseline-write, bare (the default file) or `=FILE`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionalValue {
    pub set: bool,
    pub value: String,
}

/// The value of --fix.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FixMode {
    #[default]
    None,
    Safe,
    Unsafe,
}

/// The value of --online.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OnlineFlag {
    pub set: bool,
    pub mode: OnlineMode,
}

/// `commandFlags`: the values of the command line.
#[derive(Debug, Clone)]
pub struct CommandFlags {
    pub help: bool,
    pub version: bool,
    pub verbose: bool,
    pub debug: bool,
    pub stdin_file_name: String,
    pub format: String,
    pub oneline: bool,
    pub rule_ids: bool,
    pub color: Option<ColorOption>,
    pub no_color: bool,
    pub no_hints: bool,
    pub show_doc_urls: bool,
    pub show_fix_status: bool,
    pub finding_context: bool,
    pub min_severity: String,
    pub strict_exit: bool,
    pub changed_since: String,
    pub changed_scope: String,
    pub profile: String,
    pub config_file: String,
    pub ignore: Vec<String>,
    pub init_config: bool,
    pub migrate_config: bool,
    pub migrate_ignores: bool,
    pub select: Vec<String>,
    pub no_ignores: bool,
    pub list_rules: bool,
    pub print_config_schema: bool,
    pub print_output_schema: bool,
    pub print_facts_schema: bool,
    pub export_facts: bool,
    pub completion: String,
    pub explain: String,
    pub fix: FixMode,
    pub diff: bool,
    pub fix_rules: String,
    pub baseline: OptionalValue,
    pub no_baseline: bool,
    pub baseline_write: OptionalValue,
    pub baseline_check: bool,
    pub sarif_hide_baselined: bool,
    pub online: OnlineFlag,
    pub no_online: bool,
    pub online_api_url: String,
    pub online_token_env: String,
    pub online_token_file: String,
    pub online_github_com_fallback: bool,
    pub online_github_com_token_env: String,
    pub online_github_com_token_file: String,
    pub online_allow: Vec<String>,
    pub online_deny: Vec<String>,
    /// In nanoseconds, like `time.Duration`.
    pub online_cache_ttl: i64,
    pub suggest_timeouts: bool,
    pub timeout_history_runs: i64,
    pub timeout_buffer: f64,
    pub online_report: String,
    pub online_max_wait: i64,
    pub shellcheck: String,
    pub pyflakes: String,
    pub ruff: String,
    pub shellcheck_rcfile: String,
    /// The operands.
    pub args: Vec<String>,
    /// The values of the options of a subcommand (see [`CommandFlags::parse_with`]) in the order they were given; a
    /// boolean one as "true" or "false".
    extra: Vec<(&'static str, String)>,
    /// The options which were set (`FlagSet.Changed`).
    changed: Vec<&'static str>,
}

/// `DefaultTimeoutHistoryRuns` and `DefaultTimeoutBuffer`.
pub const DEFAULT_TIMEOUT_HISTORY_RUNS: i64 = 20;
pub const DEFAULT_TIMEOUT_BUFFER: f64 = 2.0;
const SECOND: i64 = 1_000_000_000;

impl Default for CommandFlags {
    fn default() -> CommandFlags {
        CommandFlags {
            help: false,
            version: false,
            verbose: false,
            debug: false,
            stdin_file_name: "<stdin>".to_string(),
            format: String::new(),
            oneline: false,
            rule_ids: false,
            color: None,
            no_color: false,
            no_hints: false,
            show_doc_urls: false,
            show_fix_status: false,
            finding_context: false,
            min_severity: "info".to_string(),
            strict_exit: false,
            changed_since: String::new(),
            changed_scope: String::new(),
            profile: String::new(),
            config_file: String::new(),
            ignore: Vec::new(),
            init_config: false,
            migrate_config: false,
            migrate_ignores: false,
            select: Vec::new(),
            no_ignores: false,
            list_rules: false,
            print_config_schema: false,
            print_output_schema: false,
            print_facts_schema: false,
            export_facts: false,
            completion: String::new(),
            explain: String::new(),
            fix: FixMode::None,
            diff: false,
            fix_rules: String::new(),
            baseline: OptionalValue::default(),
            no_baseline: false,
            baseline_write: OptionalValue::default(),
            baseline_check: false,
            sarif_hide_baselined: false,
            online: OnlineFlag::default(),
            no_online: false,
            online_api_url: String::new(),
            online_token_env: String::new(),
            online_token_file: String::new(),
            online_github_com_fallback: false,
            online_github_com_token_env: String::new(),
            online_github_com_token_file: String::new(),
            online_allow: Vec::new(),
            online_deny: Vec::new(),
            online_cache_ttl: 3600 * SECOND,
            suggest_timeouts: false,
            timeout_history_runs: DEFAULT_TIMEOUT_HISTORY_RUNS,
            timeout_buffer: DEFAULT_TIMEOUT_BUFFER,
            online_report: String::new(),
            online_max_wait: 30 * SECOND,
            shellcheck: "shellcheck".to_string(),
            pyflakes: "pyflakes".to_string(),
            ruff: String::new(),
            shellcheck_rcfile: String::new(),
            args: Vec::new(),
            extra: Vec::new(),
            changed: Vec::new(),
        }
    }
}

/// How an option takes its value, as pflag sees it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A boolean: no value, or one after `=` (`NoOptDefVal` "true").
    Bool,
    /// A value which may follow in the next argument.
    Value,
    /// A value only after `=`; the bare option stores the default given.
    Optional(&'static str),
}

fn kind_of(o: &CliOption) -> Kind {
    match o.long {
        "color" => Kind::Optional("always"),
        "fix" => Kind::Optional("safe"),
        "baseline" | "baseline-write" => Kind::Optional(OPTIONAL_VALUE_SENTINEL),
        "online" => Kind::Optional("true"),
        _ if o.arg_name.is_empty() => Kind::Bool,
        _ => Kind::Value,
    }
}

/// The option of the name: one of [`CLI_OPTIONS`], else one of the options of a subcommand.
fn lookup_long(name: &str, extra: &'static [CliOption]) -> Option<&'static CliOption> {
    CLI_OPTIONS.iter().chain(extra).find(|o| o.long == name)
}

fn lookup_short(c: char) -> Option<&'static CliOption> {
    CLI_OPTIONS.iter().find(|o| !o.short.is_empty() && o.short.starts_with(c) && o.short.len() == c.len_utf8())
}

/// `strconv.ParseBool`.
fn parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err(format!("strconv.ParseBool: parsing {}: invalid syntax", go_quote(s))),
    }
}

/// `strconv.ParseInt(s, 0, 64)`: an integer with an optional sign and base prefix, and underscores after a prefix.
fn parse_int(s: &str) -> Result<i64, String> {
    let syntax = || format!("strconv.ParseInt: parsing {}: invalid syntax", go_quote(s));
    let range = || format!("strconv.ParseInt: parsing {}: value out of range", go_quote(s));
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if body.is_empty() {
        return Err(syntax());
    }
    let lower = body.to_ascii_lowercase();
    let (base, digits, prefixed) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d.to_string(), true)
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d.to_string(), true)
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d.to_string(), true)
    } else if lower.len() > 1 && lower.starts_with('0') {
        (8, lower[1..].to_string(), true)
    } else {
        (10, lower.clone(), false)
    };
    if digits.contains('_') && !prefixed {
        return Err(syntax());
    }
    // Underscores only between digits or after the prefix
    let mut last_us = base == 10;
    let mut v: u64 = 0;
    let mut any = false;
    for c in digits.chars() {
        if c == '_' {
            if last_us {
                return Err(syntax());
            }
            last_us = true;
            continue;
        }
        last_us = false;
        let d = c.to_digit(base).ok_or_else(syntax)?;
        any = true;
        v = v.checked_mul(u64::from(base)).and_then(|v| v.checked_add(u64::from(d))).ok_or_else(range)?;
    }
    if (!any && !(base == 8 && !lower.starts_with("0o"))) || last_us && digits.ends_with('_') {
        return Err(syntax());
    }
    let limit = if neg { 1u64 << 63 } else { (1u64 << 63) - 1 };
    if v > limit {
        return Err(range());
    }
    Ok(if neg { (v as i64).wrapping_neg() } else { v as i64 })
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

/// Splits a value of a repeatable list option (`stringListFlag`).
fn push_list(l: &mut Vec<String>, v: &str) {
    l.extend(v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string));
}

impl CommandFlags {
    /// `FlagSet.Changed`: the option was given.
    pub fn changed(&self, long: &str) -> bool {
        self.changed.contains(&long)
    }

    /// `Value.Set` of the option. The error is the one of the value, which [`CommandFlags::set`] wraps like pflag.
    fn set_value(&mut self, long: &str, v: &str) -> Result<(), String> {
        let b = |v: &str| parse_bool(v);
        match long {
            "help" => self.help = b(v)?,
            "version" => self.version = b(v)?,
            "verbose" => self.verbose = b(v)?,
            "debug" => self.debug = b(v)?,
            "stdin-filename" => self.stdin_file_name = v.to_string(),
            "format" => self.format = v.to_string(),
            "oneline" => self.oneline = b(v)?,
            "rule-ids" => self.rule_ids = b(v)?,
            "color" => {
                self.color = Some(match v.to_lowercase().as_str() {
                    "always" | "yes" | "true" => ColorOption::Always,
                    "never" | "no" | "false" => ColorOption::Never,
                    "auto" => ColorOption::Auto,
                    _ => return Err(format!("invalid value {}. use always, never or auto", go_quote(v))),
                })
            }
            "no-color" => self.no_color = b(v)?,
            "no-hints" => self.no_hints = b(v)?,
            "show-doc-urls" => self.show_doc_urls = b(v)?,
            "show-fix-status" => self.show_fix_status = b(v)?,
            "finding-context" => self.finding_context = b(v)?,
            "min-severity" => self.min_severity = v.to_string(),
            "strict-exit" => self.strict_exit = b(v)?,
            "changed-since" => self.changed_since = v.to_string(),
            "changed-scope" => self.changed_scope = v.to_string(),
            "profile" => self.profile = v.to_string(),
            "config-file" => self.config_file = v.to_string(),
            "ignore" => self.ignore.push(v.to_string()),
            "init-config" => self.init_config = b(v)?,
            "migrate-config" => self.migrate_config = b(v)?,
            "migrate-ignores" => self.migrate_ignores = b(v)?,
            "select" => self.select.push(v.to_string()),
            "no-ignores" => self.no_ignores = b(v)?,
            "list-rules" => self.list_rules = b(v)?,
            "print-config-schema" => self.print_config_schema = b(v)?,
            "print-output-schema" => self.print_output_schema = b(v)?,
            "print-facts-schema" => self.print_facts_schema = b(v)?,
            "export-facts" => self.export_facts = b(v)?,
            "completion" => self.completion = v.to_string(),
            "explain" => self.explain = v.to_string(),
            "fix" => {
                self.fix = match v.to_lowercase().as_str() {
                    "safe" => FixMode::Safe,
                    "unsafe" => FixMode::Unsafe,
                    _ => return Err(format!("invalid value {}. use --fix or --fix=unsafe", go_quote(v))),
                }
            }
            "diff" => self.diff = b(v)?,
            "fix-rules" => self.fix_rules = v.to_string(),
            "baseline" | "baseline-write" => {
                let f = if long == "baseline" { &mut self.baseline } else { &mut self.baseline_write };
                *f = match v {
                    OPTIONAL_VALUE_SENTINEL => OptionalValue { set: true, value: String::new() },
                    "" => return Err("the value must not be empty. omit it to use the default file".to_string()),
                    _ => OptionalValue { set: true, value: v.to_string() },
                };
            }
            "no-baseline" => self.no_baseline = b(v)?,
            "baseline-check" => self.baseline_check = b(v)?,
            "sarif-hide-baselined" => self.sarif_hide_baselined = b(v)?,
            "online" => self.online = OnlineFlag { set: true, mode: OnlineMode::parse(v)? },
            "no-online" => self.no_online = b(v)?,
            "online-api-url" => self.online_api_url = v.to_string(),
            "online-token-env" => self.online_token_env = v.to_string(),
            "online-token-file" => self.online_token_file = v.to_string(),
            "online-github-com-fallback" => self.online_github_com_fallback = b(v)?,
            "online-github-com-token-env" => self.online_github_com_token_env = v.to_string(),
            "online-github-com-token-file" => self.online_github_com_token_file = v.to_string(),
            "online-allow" => push_list(&mut self.online_allow, v),
            "online-deny" => push_list(&mut self.online_deny, v),
            "online-cache-ttl" => self.online_cache_ttl = parse_duration(v)?,
            "suggest-timeouts" => self.suggest_timeouts = b(v)?,
            "timeout-history-runs" => self.timeout_history_runs = parse_int(v)?,
            "timeout-buffer" => self.timeout_buffer = jactionlint_core::gofmt::go_parse_float(v)?,
            "online-report" => self.online_report = v.to_string(),
            "online-max-wait" => self.online_max_wait = parse_duration(v)?,
            "shellcheck" => self.shellcheck = v.to_string(),
            "pyflakes" => self.pyflakes = v.to_string(),
            "ruff" => self.ruff = v.to_string(),
            "shellcheck-rcfile" => self.shellcheck_rcfile = v.to_string(),
            _ => unreachable!("unknown option {long}"),
        }
        Ok(())
    }

    /// The value of a boolean option of a subcommand: the last one given, false when it was not.
    pub fn extra_bool(&self, long: &str) -> bool {
        self.extra.iter().rev().find(|(k, _)| *k == long).is_some_and(|(_, v)| v == "true")
    }

    /// The last value of an option of a subcommand, empty when it was not given.
    pub fn extra_string(&self, long: &str) -> String {
        self.extra.iter().rev().find(|(k, _)| *k == long).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    /// Every value of a repeatable option of a subcommand (pflag's `StringArray`), in order.
    pub fn extra_values(&self, long: &str) -> Vec<String> {
        self.extra.iter().filter(|(k, _)| *k == long).map(|(_, v)| v.clone()).collect()
    }

    /// `FlagSet.Set`: sets the option and words an invalid value like pflag.
    fn set(&mut self, o: &'static CliOption, v: &str) -> Result<(), String> {
        let r = if CLI_OPTIONS.iter().any(|c| c.long == o.long) {
            self.set_value(o.long, v)
        } else if o.arg_name.is_empty() {
            parse_bool(v).map(|b| self.extra.push((o.long, b.to_string())))
        } else {
            self.extra.push((o.long, v.to_string()));
            Ok(())
        };
        if let Err(e) = r {
            let name = if o.short.is_empty() { format!("--{}", o.long) } else { format!("-{}, --{}", o.short, o.long) };
            return Err(format!("invalid argument {} for {} flag: {e}", go_quote(v), go_quote(&name)));
        }
        if !self.changed.contains(&o.long) {
            self.changed.push(o.long);
        }
        Ok(())
    }

    /// `parse`: the arguments after the program name. The error is one line, worded like v2's.
    pub fn parse(args: &[String]) -> Result<CommandFlags, String> {
        CommandFlags::parse_with(args, &[])
    }

    /// [`CommandFlags::parse`] with the options of a subcommand too, which v2 registers on the same `FlagSet`: those
    /// with an `arg_name` take a string value each time they are given, the others are booleans. They have no short
    /// form.
    pub fn parse_with(args: &[String], extra: &'static [CliOption]) -> Result<CommandFlags, String> {
        let takes_separate_value = |o: &CliOption| kind_of(o) == Kind::Value;
        // v1 options are checked first: -fix would otherwise be read as the bundle -f -i -x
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
                let (name, has_val) = match rest.split_once('=') {
                    Some((n, _)) => (n, true),
                    None => (rest, false),
                };
                if !has_val && lookup_long(name, extra).is_some_and(takes_separate_value) {
                    i += 1; // the next argument is its value, whatever it looks like
                }
                continue;
            }
            if let Some(msg) = legacy_hint(a) {
                return Err(msg);
            }
            let shorts: Vec<char> = a[1..].chars().collect();
            for (j, c) in shorts.iter().enumerate() {
                let Some(o) = lookup_short(*c) else { continue };
                if !takes_separate_value(o) {
                    continue;
                }
                if j == shorts.len() - 1 {
                    i += 1;
                }
                break; // the rest of the argument is the value
            }
        }

        let mut f = CommandFlags::default();
        let mut i = 0;
        while i < args.len() {
            let s = &args[i];
            i += 1;
            if s.is_empty() || !s.starts_with('-') || s.len() == 1 {
                f.args.push(s.clone());
                continue;
            }
            if let Some(name) = s.strip_prefix("--") {
                if name.is_empty() {
                    f.args.extend(args[i..].iter().cloned());
                    break;
                }
                if name.starts_with(['-', '=']) {
                    return Err(format!("bad option syntax: {s}"));
                }
                let (name, val) = match name.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (name, None),
                };
                let Some(o) = lookup_long(name, extra) else { return Err(format!("unknown option --{name}")) };
                let v = match (val, kind_of(o)) {
                    (Some(v), _) => v.to_string(),
                    (None, Kind::Bool) => "true".to_string(),
                    (None, Kind::Optional(d)) => d.to_string(),
                    (None, Kind::Value) if i < args.len() => {
                        i += 1;
                        args[i - 1].clone()
                    }
                    (None, Kind::Value) => return Err(format!("option requires a value: {s}")),
                };
                f.set(o, &v)?;
                continue;
            }
            let mut shorts = &s[1..];
            while let Some(c) = shorts.chars().next() {
                let rest = &shorts[c.len_utf8()..];
                let Some(o) = lookup_short(c) else {
                    return Err(format!("unknown option {} in -{shorts}", jactionlint_core::gofmt::go_quote_rune(c)));
                };
                let (v, next) = if rest.len() > 1 && rest.starts_with('=') {
                    (rest[1..].to_string(), "") // '-f=arg'
                } else {
                    match kind_of(o) {
                        Kind::Bool => ("true".to_string(), rest),
                        Kind::Optional(d) => (d.to_string(), rest),
                        Kind::Value if !rest.is_empty() => (rest.to_string(), ""),
                        Kind::Value if i < args.len() => {
                            i += 1;
                            (args[i - 1].clone(), "")
                        }
                        Kind::Value => {
                            return Err(format!(
                                "option requires a value: {} in -{shorts}",
                                jactionlint_core::gofmt::go_quote_rune(c)
                            ));
                        }
                    }
                };
                f.set(o, &v)?;
                shorts = next;
            }
        }
        Ok(f)
    }
}

/// `printHelp`: the help text, which --help prints to stdout.
pub fn help_text() -> String {
    let mut out = String::from(
        r#"Usage: jactionlint [OPTIONS] [FILES...]
       jactionlint [OPTIONS] -

jactionlint is a linter for GitHub Actions workflow files and Dependabot configuration.

Without FILES it checks the repository: the workflows of the nearest '.github/workflows'
directory, the composite actions (action.yml and action.yaml in any directory, except
.git, node_modules, vendor, testdata and similar ones), '.github/dependabot.yml' and
'.github/dependabot.yaml', and the Actions lock file '.github/workflows/actions.lock'.
'-' reads stdin, and only as the sole operand. '--' ends the options.

Examples:
  jactionlint                               check the repository
  jactionlint ci.yaml release.yaml          check files
  jactionlint -                             check stdin
  jactionlint --fix                         apply the safe fixes
  jactionlint --format sarif                SARIF for code scanning and hk
  jactionlint --profile correctness         what actionlint checks
  jactionlint --online=cache                online checks from the cache only

Subcommands (each has its own --help):
  jactionlint run [WORKFLOW]                run the jobs of a workflow on this machine
  jactionlint cache ls|rm|prune|path        manage the cache that 'run' uses
  jactionlint update [--check|--diff|--apply]  update the external actions to the latest eligible release
"#,
    );
    for g in CLI_GROUPS {
        out.push_str(&format!("\n{g}:\n"));
        for o in CLI_OPTIONS.iter().filter(|o| o.group == *g) {
            write_option_help(&mut out, o);
        }
    }
    out.push_str(
        r#"
Options with an optional value (--color, --fix, --baseline, --baseline-write, --online) take it only as
--option=VALUE; '--option VALUE' treats VALUE as a file.

Exit status: 0 no problem, 1 problems found, 2 invalid command line, 3 failure.

Documents:
  Usage          https://jactionlint.jdx.dev/usage
  Checks         https://jactionlint.jdx.dev/checks
  Rule IDs       https://jactionlint.jdx.dev/rules
  Configuration  https://jactionlint.jdx.dev/config
"#,
    );
    out
}

/// `optionSyntax`: how the option is written in the help, e.g. "-c, --config-file=FILE".
pub fn option_syntax(o: &CliOption) -> String {
    let mut s = if o.short.is_empty() { format!("    --{}", o.long) } else { format!("  -{}, --{}", o.short, o.long) };
    if !o.arg_name.is_empty() {
        if o.optional {
            s += &format!("[={}]", o.arg_name);
        } else {
            s += &format!("={}", o.arg_name);
        }
    }
    s
}

const HELP_COLUMN: usize = 34;
const HELP_WIDTH: usize = 100;

fn write_option_help(out: &mut String, o: &CliOption) {
    let mut syn = option_syntax(o);
    let lines = wrap_words(o.help, HELP_WIDTH - HELP_COLUMN);
    if syn.len() >= HELP_COLUMN - 1 {
        out.push_str(&syn);
        out.push('\n');
        syn.clear();
    }
    for (i, l) in lines.iter().enumerate() {
        let head = if i == 0 { syn.as_str() } else { "" };
        out.push_str(&format!("{head:<HELP_COLUMN$}{l}\n"));
    }
}

/// `wrapWords`: the words in lines of at most `width` bytes, unless a word is longer.
fn wrap_words(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for w in s.split_whitespace() {
        if !cur.is_empty() && cur.len() + 1 + w.len() > width {
            lines.push(std::mem::take(&mut cur));
            cur = w.to_string();
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    lines.push(cur);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_config::baseline::DEFAULT_BASELINE_FILE;

    fn parse(args: &[&str]) -> Result<CommandFlags, String> {
        CommandFlags::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn baseline_help_names_the_default_file() {
        assert!(BASELINE_HELP.contains(DEFAULT_BASELINE_FILE));
    }

    #[test]
    fn format_help_names_tera_templates() {
        let f = CLI_OPTIONS.iter().find(|o| o.long == "format").unwrap();
        assert!(f.help.contains("Tera template") && !f.help.contains("Go template"), "{}", f.help);
    }

    #[test]
    fn options_parse_like_pflag() {
        let f = parse(&["-fjson", "x.yaml", "--ignore", "a", "-i=b", "-vc", "cfg.yaml", "--", "-y"]).unwrap();
        assert_eq!(f.format, "json");
        assert_eq!(f.ignore, ["a", "b"]);
        assert!(f.verbose);
        assert_eq!(f.config_file, "cfg.yaml");
        assert_eq!(f.args, ["x.yaml", "-y"]);
        assert!(f.changed("format") && !f.changed("profile"));

        let f = parse(&["--baseline", "x.yaml", "--color", "--fix=unsafe", "--online=cache"]).unwrap();
        assert!(f.baseline.set && f.baseline.value.is_empty());
        assert_eq!(f.args, ["x.yaml"]);
        assert_eq!(f.color, Some(ColorOption::Always));
        assert_eq!(f.fix, FixMode::Unsafe);
        assert_eq!(f.online.mode, OnlineMode::Cache);
        assert_eq!(parse(&["-"]).unwrap().args, ["-"]);
        assert!(!parse(&["--verbose=false"]).unwrap().verbose);
    }

    /// `TestFixFlag`: the values of --fix, in any case; a bare --fix is "safe".
    #[test]
    fn fix_flag() {
        assert_eq!(parse(&[]).unwrap().fix, FixMode::None);
        assert_eq!(parse(&["--fix"]).unwrap().fix, FixMode::Safe);
        assert_eq!(parse(&["--fix=safe"]).unwrap().fix, FixMode::Safe);
        assert_eq!(parse(&["--fix=UNSAFE"]).unwrap().fix, FixMode::Unsafe);
        for v in ["true", "false", ""] {
            let e = parse(&[&format!("--fix={v}")]).unwrap_err();
            assert!(e.contains("use --fix or --fix=unsafe"), "--fix={v}: {e}");
        }
    }

    #[test]
    fn errors_are_worded_like_v2() {
        let e = |a: &[&str]| parse(a).unwrap_err();
        assert_eq!(e(&["-format", "json"]), "unknown option -format; did you mean --format?");
        assert_eq!(e(&["-baseline=false"]), "unknown option -baseline; did you mean --no-baseline?");
        assert_eq!(e(&["--nope"]), "unknown option --nope");
        assert_eq!(e(&["-x"]), "unknown option 'x' in -x");
        assert_eq!(e(&["--format"]), "option requires a value: --format");
        assert_eq!(e(&["-vc"]), "option requires a value: 'c' in -c");
        assert_eq!(e(&["---x"]), "bad option syntax: ---x");
        assert_eq!(
            e(&["--color=pink"]),
            r#"invalid argument "pink" for "--color" flag: invalid value "pink". use always, never or auto"#
        );
        assert_eq!(
            e(&["-v=maybe"]),
            r#"invalid argument "maybe" for "-v, --verbose" flag: strconv.ParseBool: parsing "maybe": invalid syntax"#
        );
        assert_eq!(
            e(&["--online-max-wait=1x"]),
            r#"invalid argument "1x" for "--online-max-wait" flag: time: unknown unit "x" in duration "1x""#
        );
        assert_eq!(
            e(&["--baseline="]),
            r#"invalid argument "" for "--baseline" flag: the value must not be empty. omit it to use the default file"#
        );
    }

    #[test]
    fn ints_and_durations() {
        assert_eq!(parse_int("0x10"), Ok(16));
        assert_eq!(parse_int("010"), Ok(8));
        assert_eq!(parse_int("-5"), Ok(-5));
        assert!(parse_int("1_0").is_err());
        assert_eq!(parse_duration("1h30m"), Ok(5400 * SECOND));
        assert_eq!(parse_duration("1.5s"), Ok(1_500_000_000));
        assert_eq!(parse_duration("1"), Err(r#"time: missing unit in duration "1""#.to_string()));
    }

    #[test]
    fn help_lines_fit() {
        let h = help_text();
        assert!(h.contains("  -c, --config-file=FILE"));
        assert!(h.contains("    --baseline[=FILE]"));
    }
}
