//! The port of rule_deprecated_commands.go: the workflow commands `set-output`, `save-state`, `set-env` and `add-path`
//! in `run:` scripts.
//!
//! - <https://github.blog/changelog/2020-10-01-github-actions-deprecating-set-env-and-add-path-commands/>
//! - <https://github.blog/changelog/2022-10-11-github-actions-deprecating-save-state-and-set-output-commands/>

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::{Exec, Step};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `deprecatedCommandsPattern`. `\s` and `\S` are Go's ASCII classes.
static DEPRECATED_COMMANDS_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:::(save-state|set-output|set-env)[\t\n\f\r ]+name=[a-zA-Z][a-zA-Z_-]*::[^\t\n\f\r ]+|::(add-path)::[^\t\n\f\r ]+)",
    )
    .unwrap()
});

/// `RuleDeprecatedCommands`: detects the deprecated workflow commands.
pub struct RuleDeprecatedCommands {
    base: RuleBase,
}

impl RuleDeprecatedCommands {
    pub fn new() -> RuleDeprecatedCommands {
        RuleDeprecatedCommands {
            base: RuleBase::new(
                "deprecated-commands",
                "Checks for deprecated \"set-output\", \"save-state\", \"set-env\", and \"add-path\" commands at \"run:\"",
            ),
        }
    }
}

impl Default for RuleDeprecatedCommands {
    fn default() -> RuleDeprecatedCommands {
        RuleDeprecatedCommands::new()
    }
}

impl Pass for RuleDeprecatedCommands {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(r)) = &n.exec else { return Ok(()) };
        let Some(run) = &r.run else { return Ok(()) };
        for m in DEPRECATED_COMMANDS_PATTERN.captures_iter(&run.value) {
            let c = m.get(1).or_else(|| m.get(2)).map_or("", |c| c.as_str());
            let a = match c {
                "set-output" => r#"echo "{name}={value}" >> $GITHUB_OUTPUT"#,
                "save-state" => r#"echo "{name}={value}" >> $GITHUB_STATE"#,
                "set-env" => r#"echo "{name}={value}" >> $GITHUB_ENV"#,
                "add-path" => r#"echo "{path}" >> $GITHUB_PATH"#,
                _ => unreachable!("the pattern has no other command"),
            };
            self.base.report_id(
                "deprecated-commands",
                run.pos,
                format!(
                    "workflow command {} was deprecated. use `{a}` instead: https://docs.github.com/en/actions/using-workflows/workflow-commands-for-github-actions",
                    go_quote(c)
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleDeprecatedCommands {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "deprecated-commands",
    ids: &["deprecated-commands"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleDeprecatedCommands::new())],
};

#[cfg(test)]
mod tests {
    use jactionlint_workflow::ast::{ExecRun, Str};

    use super::*;

    /// `TestRuleDeprecatedCommandsDetectTargetCommands`.
    #[test]
    fn detect_target_commands() {
        let tests: &[(&str, &str, &[&str])] = &[
            ("save-state", "::save-state name=foo::42", &["save-state"]),
            ("set-output", "::set-output name=foo::42", &["set-output"]),
            ("set-env", "::set-env name=foo::42", &["set-env"]),
            ("add-path", "::add-path::/path/to/foo", &["add-path"]),
            ("submatch", "hello::set-output name=foo::42 world", &["set-output"]),
            (
                "multiple same commands",
                "::set-output name=foo::42 ::set-output name=bar::xxx",
                &["set-output", "set-output"],
            ),
            (
                "multiple different commands",
                "::set-output name=foo::42 ::add-path::/path/to/foo ::save-state name=foo::42",
                &["set-output", "add-path", "save-state"],
            ),
            (
                "multiple submatches",
                "hello::set-output name=foo::42 how ::add-path::/path/to/foo are ::save-state name=foo::42 you",
                &["set-output", "add-path", "save-state"],
            ),
            ("something between command and arguments", "::set-output hello name=foo::42", &[]),
            ("multiple spaces", "::set-output    \t\t    name=foo::42", &["set-output"]),
            ("empty string", "", &[]),
            ("no command", "echo 'do not use set-output!'", &[]),
            ("hyphen and underscore in name", "::save-state name=foo_bar-woo::42", &["save-state"]),
            ("invalid name", "::save-state name=-foo::42", &[]),
            ("different argument", "::save-state myname=foo::42", &[]),
        ];
        let re = Regex::new(r#"^workflow command "([a-z-]+)" was deprecated\."#).unwrap();
        for (what, run, want) in tests {
            let run = ExecRun {
                run: Some(Str { value: run.to_string(), ..Default::default() }),
                shell: None,
                working_directory: None,
                run_pos: None,
            };
            let mut s = Step::default();
            s.exec = Some(Exec::Run(run));
            let mut r = RuleDeprecatedCommands::new();
            r.visit_step(&s).unwrap();
            let have: Vec<String> = r
                .base
                .errs()
                .iter()
                .map(|e| re.captures(&e.message).unwrap_or_else(|| panic!("{what}: {:?}", e.message))[1].to_string())
                .collect();
            assert_eq!(have, *want, "{what}");
        }
    }
}
