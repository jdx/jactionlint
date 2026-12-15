//! update_command.go: the command line of `jactionlint update`. The work is [`Linter::update`].

use jactionlint_core::gofmt::{go_atoi, go_quote};

use super::options::{Common, GoBool};
use super::{Command, EXIT_FAILURE, EXIT_OK, EXIT_PROBLEMS, EXIT_USAGE, ONLINE_ENV, parse_online_env};
use crate::linter::Linter;
use crate::linter::update::{UpdateMode, UpdateOptions};

/// Checks the external actions and reusable workflows that the workflows and composite actions use, finds the latest
/// release the update policy allows, and reports, previews or writes the new references.
///
/// It is separate from --fix: it changes dependencies, not lint findings. Without FILES it reads the workflows and the
/// action.yml and action.yaml files of the repository. It reads releases from GitHub, so it needs the network (or
/// --online=cache) and uses the GitHub options and token of the other commands. Without a mode the updates are
/// listed and nothing is changed.
#[derive(Debug, usage_rs::Args)]
#[usage(
    example("jactionlint update --check", help = "exit 1 when a reference has an update or breaks the policy"),
    example("jactionlint update --diff", help = "the changes as a unified diff, change nothing"),
    example("jactionlint update --apply", help = "write the changes"),
    after_help = "Exit status: 0 no problem, 1 --check found a problem, 2 invalid command line, 3 failure."
)]
pub struct UpdateArgs {
    /// Show this help and exit
    #[usage(short = 'h', long, action = usage_rs::ArgAction::Help, help_heading = "General", display_order = 100)]
    pub help: bool,
    /// Exit 1 when a reference has an update, violates the policy or cannot be verified
    #[usage(long, bool_value, help_heading = "Modes (at most one)", display_order = 1)]
    pub check: bool,
    /// Print the changes as a unified diff and write nothing
    #[usage(long, bool_value, help_heading = "Modes (at most one)", display_order = 2)]
    pub diff: bool,
    /// Write the changes
    #[usage(long, bool_value, help_heading = "Modes (at most one)", display_order = 3)]
    pub apply: bool,

    /// Use only releases at least this old (0 turns the cooldown off), update.cooldown-days
    #[usage(long, value_name = "DAYS", allow_hyphen_values, help_heading = "Release selection", display_order = 4)]
    pub min_age: Option<String>,
    /// Pin to the commit SHA of the release with a version comment, update.freeze
    #[usage(
        long,
        value_name = "BOOL",
        default_missing = "true",
        require_equals,
        hide_possible_values,
        help_heading = "Release selection",
        display_order = 5
    )]
    pub freeze: Option<GoBool>,
    /// Pin the release that is referenced and do not upgrade it
    #[usage(long, bool_value, help_heading = "Release selection", display_order = 6)]
    pub pin_only: bool,
    /// Replace a branch whose name matches by the latest eligible release. Repeatable
    #[usage(long, value_name = "REGEX", allow_hyphen_values, help_heading = "Release selection", display_order = 7)]
    pub branch_to_tag: Vec<String>,
    /// Use only tags that match, update.include-tags. Repeatable
    #[usage(long, value_name = "GLOB", allow_hyphen_values, help_heading = "Release selection", display_order = 8)]
    pub include_tag: Option<Vec<String>>,
    /// Never use tags that match, update.exclude-tags. Braces expand: '*-{alpha,beta,rc}*'. Repeatable
    #[usage(long, value_name = "GLOB", allow_hyphen_values, help_heading = "Release selection", display_order = 9)]
    pub exclude_tag: Option<Vec<String>>,

    /// Update only actions whose name (owner/repo[/path]) matches. Repeatable
    #[usage(long, value_name = "REGEX", allow_hyphen_values, help_heading = "Which references", display_order = 10)]
    pub include_action: Vec<String>,
    /// Leave out actions whose name matches. Repeatable
    #[usage(long, value_name = "REGEX", allow_hyphen_values, help_heading = "Which references", display_order = 11)]
    pub exclude_action: Vec<String>,
    /// REGEX=ignore or REGEX=cooldown:DAYS, matched against 'owner/repo@ref # comment'. The first rule that matches
    /// applies. Repeatable
    #[usage(long, value_name = "RULE", allow_hyphen_values, help_heading = "Which references", display_order = 12)]
    pub action_rule: Vec<String>,

    #[usage(flatten)]
    pub common: Common,

    /// The workflows and composite actions to update
    #[usage(arg, name = "FILES", value_hint = usage_rs::ValueHint::FilePath)]
    pub files: Vec<String>,
}

impl Command<'_> {
    /// `updateMain`: runs `jactionlint update`.
    pub(crate) fn update_main(&mut self, a: UpdateArgs) -> i32 {
        let fail = |msg: String| {
            self.stderr.write_str(&format!("jactionlint update: {msg}\n"));
            EXIT_USAGE
        };
        if [a.check, a.diff, a.apply].iter().filter(|b| **b).count() > 1 {
            return fail("--check, --diff and --apply cannot be combined".to_string());
        }
        if a.pin_only && (a.min_age.is_some() || !a.branch_to_tag.is_empty()) {
            return fail(
                "--pin-only keeps the version, so --min-age and --branch-to-tag have nothing to do".to_string(),
            );
        }

        let mut uo = UpdateOptions {
            pin_only: a.pin_only,
            branch_to_tag: a.branch_to_tag,
            include_tags: a.include_tag,
            exclude_tags: a.exclude_tag,
            include_actions: a.include_action,
            exclude_actions: a.exclude_action,
            action_rules: a.action_rule,
            freeze: a.freeze.map(|b| b.0),
            ..Default::default()
        };
        uo.mode = if a.check {
            UpdateMode::Check
        } else if a.diff {
            UpdateMode::Diff
        } else if a.apply {
            UpdateMode::Apply
        } else {
            UpdateMode::Report
        };
        if let Some(min_age) = &a.min_age {
            let t = min_age.trim();
            match go_atoi(t.strip_suffix('d').unwrap_or(t)) {
                Ok(n) if n >= 0 => uo.min_age = Some(n),
                _ => {
                    return fail(format!(
                        "invalid value {} for --min-age: write a number of days, 0 or more",
                        go_quote(min_age)
                    ));
                }
            }
        }

        let c = &a.common;
        let mut opts = match self.linter_options(c) {
            Ok(o) => o,
            Err(e) => return fail(e),
        };
        let changed_since = c.changed_since.clone().unwrap_or_default();
        if c.changed_scope.is_some() && changed_since.is_empty() {
            return fail("--changed-scope can be used only with --changed-since".to_string());
        }
        if c.changed_since.is_some() {
            if changed_since.is_empty() {
                return fail("--changed-since needs a revision, such as --changed-since origin/main".to_string());
            }
            let changed_scope = c.changed_scope.clone().unwrap_or_default();
            if let Err(e) = crate::linter::changed_since::ChangedScope::parse(&changed_scope) {
                return fail(e);
            }
            opts.changed_since = changed_since;
            opts.changed_scope = changed_scope;
        }
        opts.run_hints = false;

        let mut online = c.online.map(|m| m.0);
        if online.is_none() {
            match parse_online_env(&std::env::var(ONLINE_ENV).unwrap_or_default()) {
                Err(e) => return fail(e),
                Ok((_, true, _)) => {
                    return fail(format!(
                        "update reads the releases from GitHub, so it cannot be combined with {ONLINE_ENV}=0"
                    ));
                }
                Ok((true, _, mode)) => online = Some(mode),
                Ok(_) => {}
            }
        }
        // update always uses GitHub: the mode of --online only says how
        opts.online = true;
        let mut online_opts = Self::online_options(c);
        if let Some(mode) = online {
            online_opts.mode = mode;
            online_opts.mode_raw = mode.as_str().to_string();
            online_opts.mode_set = true;
        }
        if let Err(e) = online_opts.validate() {
            return fail(format!("invalid online option: {e}"));
        }
        opts.online_options = online_opts;

        let l = match Linter::new(self.stdout.clone(), self.stderr.clone(), opts) {
            Ok(l) => l,
            Err(e) => {
                self.eprintln(&e.message);
                return if e.usage { EXIT_USAGE } else { EXIT_FAILURE };
            }
        };
        let mode = uo.mode;
        let res = match l.update(&a.files, uo) {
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
    use super::super::options::{Cli, Commands, Parsed, parse};

    fn parse_update(args: &[&str]) -> Result<super::UpdateArgs, String> {
        let mut a = vec!["update".to_string()];
        a.extend(args.iter().map(|s| s.to_string()));
        match parse(&a, false, false) {
            Parsed::Cli(c) => match *c {
                Cli { command: Some(Commands::Update(u)), .. } => Ok(*u),
                _ => Err("not update".to_string()),
            },
            Parsed::Stdout(s) | Parsed::Stderr(s) => Err(s),
        }
    }

    #[test]
    fn options_parse() {
        let f = parse_update(&[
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
        assert_eq!(f.min_age.as_deref(), Some("5"));
        assert!(!f.check && f.apply && f.common.verbose);
        assert_eq!(f.action_rule, vec!["a=ignore", "b=ignore"]);
        assert_eq!(f.files, vec!["x.yaml"]);
        assert!(f.freeze.is_none() && f.include_tag.is_none());
        assert_eq!(parse_update(&["--freeze=false"]).unwrap().freeze.map(|b| b.0), Some(false));
        assert!(parse_update(&["--min-age"]).unwrap_err().contains("a value is required for '--min-age <DAYS>'"));
        assert!(parse_update(&["--check=maybe"]).unwrap_err().contains("'--check'"));
        assert!(parse_update(&["--nope"]).unwrap_err().contains("unexpected argument '--nope'"));
        // the options of the linter that update has no use for are not options of update
        assert!(parse_update(&["--fix"]).unwrap_err().contains("unexpected argument '--fix'"));
        // the options of update are not options of the linter
        let Parsed::Stderr(e) = parse(&["--check".to_string()], false, false) else { panic!("--check parsed") };
        assert!(e.contains("unexpected argument '--check'"), "{e}");
    }
}
