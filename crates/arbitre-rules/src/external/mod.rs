//! The external commands which rules run: the runner of process.go ([`process`]), the tracking of the tools of
//! external_tools.go ([`tools`]), and the split of a command line of go-shellwords ([`shellwords`]). The rules which
//! use them are shellcheck, pyflakes (and ruff) and github-script-syntax.

pub mod process;
pub mod shellwords;
pub mod tools;

use std::sync::Arc;

pub use process::{ConcurrentProcess, ExternalCommand, Outcome, look_path, resolve_external_command};
pub use tools::{ExternalTool, ExternalTools, ToolStatus};

/// What the factories of the rules which run external commands get from the linter (the `shellcheck`, `pyflakes`,
/// `ruff`, `tools`, `shellcheckRCFile` and `proc` fields of `RuleEnv`).
#[derive(Clone)]
pub struct ExternalEnv {
    /// The command of shellcheck; empty turns the rule off.
    pub shellcheck: String,
    /// The command of pyflakes; empty turns the rule off.
    pub pyflakes: String,
    /// The command of ruff, which checks the Python scripts instead of pyflakes when it is set.
    pub ruff: String,
    /// `--shellcheck-rcfile`, relative to the working directory.
    pub shellcheck_rc_file: String,
    /// The tracking of the tools for the check of the file.
    pub tools: Arc<ExternalTools>,
    /// Bounds how many commands run at once.
    pub proc: Arc<ConcurrentProcess>,
}

impl Default for ExternalEnv {
    /// No external command: shellcheck and pyflakes are off, as with the defaults of `LinterOptions`.
    fn default() -> ExternalEnv {
        ExternalEnv {
            shellcheck: String::new(),
            pyflakes: String::new(),
            ruff: String::new(),
            shellcheck_rc_file: String::new(),
            tools: Arc::new(ExternalTools::default()),
            proc: Arc::new(ConcurrentProcess::per_cpu()),
        }
    }
}
