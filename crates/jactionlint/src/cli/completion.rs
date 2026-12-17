//! The completion scripts of `--completion=SHELL`, which usage-rs writes.
//!
//! A script holds no list of options or rule IDs: on each Tab it asks the jactionlint on `PATH` for the candidates
//! (`jactionlint __complete_word__ ...`), which answers from the declaration of the command line in
//! [`super::options`]. So the script of one version keeps completing what a later version accepts.

use jactionlint_core::gofmt::{go_quote, quotes};
use usage_rs::complete::Shell;

use super::options::Cli;
use crate::linter::LintError;

/// The values of `--completion`. usage-rs also accepts `pwsh` for `powershell` and `nushell` for `nu`.
pub const COMPLETION_SHELLS: &[&str] = &["bash", "zsh", "fish", "powershell", "elvish", "nu"];

/// `writeCompletion`: the completion script of the shell.
pub fn write_completion(shell: &str) -> Result<String, LintError> {
    match Shell::from_name(shell) {
        Some(sh) => Ok(Cli::completion_script(sh)),
        None => Err(LintError::usage(format!(
            "invalid value {} for --completion. available values are {}",
            go_quote(shell),
            quotes(COMPLETION_SHELLS)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_shell_is_a_usage_error() {
        let e = write_completion("tcsh").unwrap_err();
        assert!(e.usage);
        assert!(e.message.starts_with(r#"invalid value "tcsh" for --completion"#), "{}", e.message);
    }

    #[test]
    fn every_shell_has_a_script() {
        for sh in COMPLETION_SHELLS.iter().chain(&["pwsh", "nushell"]) {
            let s = write_completion(sh).unwrap();
            assert!(s.contains("jactionlint") && s.contains("__complete_word__"), "{sh}:\n{s}");
        }
    }

    /// The candidates that a shell gets for a command line.
    fn complete(line: &str) -> Vec<String> {
        let argv: Vec<std::ffi::OsString> =
            ["__complete_word__", "--shell", "fish", "--line", line].iter().map(std::ffi::OsString::from).collect();
        let answer = Cli::completion_request(&argv).expect("a completion request");
        answer.lines().map(|l| l.split('\t').next().unwrap_or_default().to_string()).collect()
    }

    #[test]
    fn completes_options_values_and_rule_ids() {
        assert!(complete("jactionlint --conf").contains(&"--config-file".to_string()));
        assert!(complete("jactionlint --profile ").contains(&"pedantic".to_string()));
        assert!(complete("jactionlint --explain expr").contains(&"expression-syntax".to_string()));
        assert!(complete("jactionlint --ignore ").contains(&"expression-syntax".to_string()));
        assert!(
            complete("jactionlint --select=action-syntax,exp")
                .contains(&"--select=action-syntax,expression-syntax".to_string())
        );
        assert!(complete("jactionlint update --app").contains(&"--apply".to_string()));
        assert!(complete("jactionlint run --sand").contains(&"--sandbox".to_string()));
    }
}
