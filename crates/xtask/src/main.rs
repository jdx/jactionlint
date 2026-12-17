//! `cargo xtask`: the tools of the jactionlint repository. They write the generated files of the repository and check
//! that those files are current. Run them from the root of the repository.

mod check_checks;
mod cli_doc;
mod generate;
mod rules_doc;
mod schema;

use std::process::ExitCode;

/// The error of a tool. A tool that only finds a stale file returns `Failed` with the status it exits with.
pub enum Error {
    /// A message for stderr, and status 1
    Message(String),
    /// Exit with this status; the tool printed its own message
    Status(u8),
}

impl<E: std::fmt::Display> From<E> for Error {
    fn from(e: E) -> Self {
        Error::Message(e.to_string())
    }
}

pub type Result<T = ()> = std::result::Result<T, Error>;

const USAGE: &str = "usage: cargo xtask <tool> [args...]

Tools:
  generate [names...]   write the generated data tables (all of them without names): popular-actions,
                        webhook-events, availability, event-payloads. Each fetches its data from GitHub
  popular-actions ...   generate-popular-actions with its flags (`cargo xtask popular-actions -h`)
  webhook-events ...    generate-webhook-events with its flags
  availability ...      generate-availability with its flags
  event-payloads ...    generate-event-payloads with its flags
  rules-doc [--check]   write docs/rules.md from the rule registry, or check that it is current
  schema [--check]      write schema/*.json, or check that they are current
  cli-doc [--check]     write the usage spec jactionlint.usage.kdl and docs/cli-reference.md, or check them
  check-checks [-fix] [-quiet] FILE
                        generate the outputs and playground links of the examples of FILE (docs/checks.md),
                        or check that they are current
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((tool, rest)) = args.split_first() else {
        eprint!("{USAGE}");
        return ExitCode::from(1);
    };
    let result = match tool.as_str() {
        "generate" => generate::all(rest),
        "popular-actions" => generate::popular_actions::main(rest),
        "webhook-events" => generate::webhook_events::main(rest),
        "availability" => generate::availability::main(rest),
        "event-payloads" => generate::event_payloads::main(rest),
        "rules-doc" => rules_doc::main(rest),
        "check-checks" => check_checks::main(rest),
        "schema" => schema::main(rest),
        "cli-doc" => cli_doc::main(rest),
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            Ok(())
        }
        _ => {
            eprint!("unknown tool {tool:?}\n\n{USAGE}");
            return ExitCode::from(1);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Error::Message(m)) => {
            eprintln!("{m}");
            ExitCode::from(1)
        }
        Err(Error::Status(s)) => ExitCode::from(s),
    }
}

/// Writes `data` to `path`, or with `check` compares the file with it (ignoring CRLF line endings of a Windows
/// checkout) and returns whether it is current.
pub fn write_or_check(path: &std::path::Path, data: &str, check: bool) -> std::io::Result<bool> {
    if check {
        let have = std::fs::read_to_string(path)?;
        return Ok(have.replace("\r\n", "\n") == data);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, data)?;
    Ok(true)
}
