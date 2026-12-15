//! The jactionlint command. The options and what they do are in [`jactionlint::cli`].

use std::io::IsTerminal;
use std::process::ExitCode;

use jactionlint::Output;
use jactionlint::cli::Command;

fn main() -> ExitCode {
    // The sandbox of `jactionlint run` starts this program again as its helper: that must happen before anything else.
    jactionlint_runner::sandbox::maybe_helper();
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let stdout = Output::new(std::io::stdout(), std::io::stdout().is_terminal());
    let stderr = Output::new(std::io::stderr(), std::io::stderr().is_terminal());
    let mut stdin = std::io::stdin();
    let mut cmd = Command { stdin: &mut stdin, stdout: stdout.clone(), stderr, working_dir: String::new() };
    let code = cmd.main(&args);
    let _ = std::io::Write::flush(&mut stdout.clone());
    ExitCode::from(code as u8)
}
