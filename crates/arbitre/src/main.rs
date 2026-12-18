//! The arbitre command. The options and what they do are in [`arbitre::cli`].

use std::io::IsTerminal;
use std::process::ExitCode;

use arbitre::Output;
use arbitre::cli::Command;

// musl's allocator has one global lock, which the threads that check files in parallel fight over (more time in the
// kernel than in the linter on a many-core machine). The static Linux binaries are built for musl: see Cargo.toml.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    // The sandbox of `arbitre run` starts this program again as its helper: that must happen before anything else.
    arbitre_runner::sandbox::maybe_helper();
    // Off the main thread, whose stack is too small for the walkers of a deeply nested YAML file (only 1 MiB on
    // Windows): see arbitre_core::stack
    arbitre_core::stack::run(command)
}

fn command() -> ExitCode {
    let args = match arbitre::cli::args_from_os(std::env::args_os()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(arbitre::cli::EXIT_USAGE as u8);
        }
    };
    let stdout = Output::new(std::io::stdout(), std::io::stdout().is_terminal());
    let stderr = Output::new(std::io::stderr(), std::io::stderr().is_terminal());
    let mut stdin = std::io::stdin();
    let mut cmd = Command {
        stdin: &mut stdin,
        stdout: stdout.clone(),
        stderr,
        working_dir: String::new(),
        on_rules_created: None,
    };
    let code = cmd.main(&args);
    let _ = std::io::Write::flush(&mut stdout.clone());
    ExitCode::from(code as u8)
}
