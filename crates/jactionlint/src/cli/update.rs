//! update_command.go: the command line of `jactionlint update`. The work is [`Linter::update`].

use jactionlint_config::online::OnlineOptions;
use jactionlint_config::registry::Profile;
use jactionlint_core::Severity;
use jactionlint_core::gofmt::{go_atoi, go_quote};

use super::options::{CliOption, CommandFlags, FixMode, OnlineFlag};
use super::{Command, EXIT_FAILURE, EXIT_OK, EXIT_PROBLEMS, EXIT_USAGE, ONLINE_ENV, parse_online_env};
use crate::linter::update::{UpdateMode, UpdateOptions};
use crate::linter::{ColorOption, Linter, LinterOptions};

/// `isUpdateCommand`: whether the command line is `jactionlint update ...`.
pub fn is_update_command(args: &[String]) -> bool {
    args.len() > 1 && args[1] == "update"
}

const fn opt(long: &'static str, arg_name: &'static str) -> CliOption {
    CliOption { group: "update", long, short: "", arg_name, optional: false, replaces: "", help: "" }
}

/// The options of `update`, which v2 registers on the `FlagSet` of the linter's options.
static UPDATE_OPTIONS: &[CliOption] = &[
    opt("check", ""),
    opt("apply", ""),
    opt("min-age", "DAYS"),
    opt("freeze", ""),
    opt("pin-only", ""),
    opt("branch-to-tag", "REGEX"),
    opt("include-tag", "GLOB"),
    opt("exclude-tag", "GLOB"),
    opt("include-action", "REGEX"),
    opt("exclude-action", "REGEX"),
    opt("action-rule", "RULE"),
];

/// `printUpdateHelp`.
pub const UPDATE_HELP: &str = r#"Usage: jactionlint update [OPTIONS] [FILES...]

Checks the external actions and reusable workflows that the workflows and composite actions use, finds the latest
release the update policy allows, and reports, previews or writes the new references. It is separate from --fix: it
changes dependencies, not lint findings. Without FILES it reads the workflows and the action.yml and action.yaml files of
the repository. It reads releases from GitHub, so it needs the network (or --online=cache) and uses the GitHub options
and token of the other commands.

Modes (at most one; without one the updates are listed and nothing is changed):
      --check                 exit 1 when a reference has an update, violates the policy or cannot be verified
      --diff                  print the changes as a unified diff and write nothing
      --apply                 write the changes

Release selection (each overrides the "update" mapping of .github/jactionlint.yaml):
      --min-age=DAYS          use only releases at least this old (0 turns the cooldown off), update.cooldown-days
      --freeze                pin to the commit SHA of the release with a version comment, update.freeze
      --pin-only              pin the release that is referenced and do not upgrade it
      --branch-to-tag=REGEX   replace a branch whose name matches by the latest eligible release. Repeatable
      --include-tag=GLOB      use only tags that match, update.include-tags. Repeatable
      --exclude-tag=GLOB      never use tags that match, update.exclude-tags. Braces expand: '*-{alpha,beta,rc}*'. Repeatable

Which references:
      --include-action=REGEX  update only actions whose name (owner/repo[/path]) matches. Repeatable
      --exclude-action=REGEX  leave out actions whose name matches. Repeatable
      --action-rule=RULE      REGEX=ignore or REGEX=cooldown:DAYS, matched against 'owner/repo@ref # comment'. The first
                              rule that matches applies. Repeatable

Shared with the linter: --format (sarif and json included), --changed-since and --changed-scope, --config-file, --color,
--online=cache|strict, --no-online, --online-api-url, --online-token-env, --online-token-file, --online-github-com-fallback,
--online-allow, --online-deny, --online-cache-ttl, --online-max-wait.

Exit status: 0 no problem, 1 --check found a problem, 2 invalid command line, 3 failure.
"#;

impl Command<'_> {
    /// `updateMain`: runs `jactionlint update`. `args` are the arguments after "update".
    pub(crate) fn update_main(&mut self, args: &[String]) -> i32 {
        let f = match CommandFlags::parse_with(args, UPDATE_OPTIONS) {
            Ok(f) => f,
            Err(e) => {
                self.stderr.write_str(&format!("jactionlint update: {e} (try update --help)\n"));
                return EXIT_USAGE;
            }
        };
        if f.help {
            self.stdout.write_str(UPDATE_HELP);
            return EXIT_OK;
        }
        let fail = |msg: String| {
            self.stderr.write_str(&format!("jactionlint update: {msg}\n"));
            EXIT_USAGE
        };
        let (check, apply, freeze, pin_only) =
            (f.extra_bool("check"), f.extra_bool("apply"), f.extra_bool("freeze"), f.extra_bool("pin-only"));
        let branch_to_tag = f.extra_values("branch-to-tag");
        if f.fix != FixMode::None
            || f.baseline_write.set
            || f.init_config
            || f.migrate_config
            || f.migrate_ignores
            || f.export_facts
            || f.suggest_timeouts
        {
            return fail(
                "--fix, --baseline-write, --init-config, --migrate-config, --migrate-ignores, --export-facts and --suggest-timeouts belong to the linter, not to update".to_string(),
            );
        }
        if [check, f.diff, apply].iter().filter(|b| **b).count() > 1 {
            return fail("--check, --diff and --apply cannot be combined".to_string());
        }
        if f.no_online {
            return fail(
                "update reads the releases from GitHub, so it cannot be combined with --no-online".to_string(),
            );
        }
        if !f.online_report.is_empty() {
            return fail("--online-report is not supported by update".to_string());
        }
        if pin_only && (f.changed("min-age") || !branch_to_tag.is_empty()) {
            return fail(
                "--pin-only keeps the version, so --min-age and --branch-to-tag have nothing to do".to_string(),
            );
        }

        let some_if_given = |long: &str| f.changed(long).then(|| f.extra_values(long));
        let mut uo = UpdateOptions {
            pin_only,
            branch_to_tag,
            include_tags: some_if_given("include-tag"),
            exclude_tags: some_if_given("exclude-tag"),
            include_actions: f.extra_values("include-action"),
            exclude_actions: f.extra_values("exclude-action"),
            action_rules: f.extra_values("action-rule"),
            ..Default::default()
        };
        uo.mode = if check {
            UpdateMode::Check
        } else if f.diff {
            UpdateMode::Diff
        } else if apply {
            UpdateMode::Apply
        } else {
            UpdateMode::Report
        };
        if f.changed("min-age") {
            let min_age = f.extra_string("min-age");
            let t = min_age.trim();
            match go_atoi(t.strip_suffix('d').unwrap_or(t)) {
                Ok(n) if n >= 0 => uo.min_age = Some(n),
                _ => {
                    return fail(format!(
                        "invalid value {} for --min-age: write a number of days, 0 or more",
                        go_quote(&min_age)
                    ));
                }
            }
        }
        if f.changed("freeze") {
            uo.freeze = Some(freeze);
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
            shellcheck: f.shellcheck.clone(),
            pyflakes: f.pyflakes.clone(),
            ruff: f.ruff.clone(),
            shellcheck_rc_file: f.shellcheck_rcfile.clone(),
            ..Default::default()
        };
        match Severity::parse(&f.min_severity) {
            Some(s) if s != Severity::Off => opts.min_severity = s,
            _ => {
                return fail(format!(
                    "invalid value {} for --min-severity. available values are \"info\", \"warn\" and \"error\"",
                    go_quote(&f.min_severity)
                ));
            }
        }
        if !f.profile.is_empty() {
            match Profile::parse(&f.profile) {
                Ok(p) => opts.profile = Some(p),
                Err(_) => return fail(format!("invalid value {} for --profile", go_quote(&f.profile))),
            }
        }
        if f.changed("changed-scope") && f.changed_since.is_empty() {
            return fail("--changed-scope can be used only with --changed-since".to_string());
        }
        if f.changed("changed-since") {
            if f.changed_since.is_empty() {
                return fail("--changed-since needs a revision, such as --changed-since origin/main".to_string());
            }
            if let Err(e) = crate::linter::changed_since::ChangedScope::parse(&f.changed_scope) {
                return fail(e);
            }
            opts.changed_since = f.changed_since.clone();
            opts.changed_scope = f.changed_scope.clone();
        }
        opts.ignore_patterns = f.ignore.clone();
        opts.run_hints = false;

        let mut online = f.online;
        if !online.set {
            match parse_online_env(&std::env::var(ONLINE_ENV).unwrap_or_default()) {
                Err(e) => return fail(e),
                Ok((_, true, _)) => {
                    return fail(format!(
                        "update reads the releases from GitHub, so it cannot be combined with {ONLINE_ENV}=0"
                    ));
                }
                Ok((true, _, mode)) => online = OnlineFlag { set: true, mode },
                Ok(_) => {}
            }
        }
        // update always uses GitHub: the mode of --online only says how
        opts.online = true;
        let mut online_opts = OnlineOptions {
            api_url: f.online_api_url.clone(),
            token_env: f.online_token_env.clone(),
            token_file: f.online_token_file.clone(),
            github_com_token_env: f.online_github_com_token_env.clone(),
            github_com_token_file: f.online_github_com_token_file.clone(),
            ..Default::default()
        };
        if online.set {
            online_opts.mode = online.mode;
            online_opts.mode_raw = online.mode.as_str().to_string();
            online_opts.mode_set = true;
        }
        if f.changed("online-cache-ttl") {
            online_opts.cache_ttl = Some(f.online_cache_ttl);
        }
        if f.changed("online-github-com-fallback") {
            online_opts.github_com_fallback = Some(f.online_github_com_fallback);
        }
        if f.changed("online-max-wait") {
            online_opts.max_rate_limit_wait = Some(f.online_max_wait);
        }
        if !f.online_allow.is_empty() {
            online_opts.allow = Some(f.online_allow.clone());
        }
        if !f.online_deny.is_empty() {
            online_opts.deny = Some(f.online_deny.clone());
        }
        if let Err(e) = online_opts.validate() {
            return fail(format!("invalid online option: {e}"));
        }
        opts.online_options = online_opts;
        if let Some(c) = f.color {
            opts.color = c;
        }
        if f.no_color {
            opts.color = ColorOption::Never;
        }

        let l = match Linter::new(self.stdout.clone(), self.stderr.clone(), opts) {
            Ok(l) => l,
            Err(e) => {
                self.eprintln(&e.message);
                return if e.usage { EXIT_USAGE } else { EXIT_FAILURE };
            }
        };
        let mode = uo.mode;
        let res = match l.update(&f.args, uo) {
            Ok(r) => r,
            Err(e) => {
                self.eprintln(&e.message);
                return if e.usage { EXIT_USAGE } else { EXIT_FAILURE };
            }
        };
        if l.online_failed() {
            self.eprintln(&format!(
                "online=strict: {} GitHub lookups were skipped, so the update is incomplete",
                l.online_skipped()
            ));
            return EXIT_FAILURE;
        }
        if mode == UpdateMode::Check && (res.updates > 0 || res.violations > 0) {
            return EXIT_PROBLEMS;
        }
        EXIT_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<CommandFlags, String> {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        CommandFlags::parse_with(&a, UPDATE_OPTIONS)
    }

    #[test]
    fn options_parse_like_pflag() {
        let f = parse(&[
            "--min-age",
            "5",
            "--check=false",
            "--apply",
            "-v",
            "--action-rule=a=ignore",
            "--action-rule",
            "b=ignore",
            "x.yaml",
        ])
        .unwrap();
        assert_eq!(f.extra_string("min-age"), "5");
        assert!(f.changed("min-age") && f.changed("check"));
        assert!(!f.extra_bool("check") && f.extra_bool("apply") && f.verbose);
        assert_eq!(f.extra_values("action-rule"), vec!["a=ignore", "b=ignore"]);
        assert_eq!(f.args, vec!["x.yaml"]);
        assert!(!f.changed("freeze"));
        assert_eq!(parse(&["--min-age"]).unwrap_err(), "option requires a value: --min-age");
        assert_eq!(
            parse(&["--check=maybe"]).unwrap_err(),
            "invalid argument \"maybe\" for \"--check\" flag: strconv.ParseBool: parsing \"maybe\": invalid syntax"
        );
        assert_eq!(parse(&["--nope"]).unwrap_err(), "unknown option --nope");
        // the options of update are not options of the linter
        assert_eq!(CommandFlags::parse(&["--check".to_string()]).unwrap_err(), "unknown option --check");
    }
}
