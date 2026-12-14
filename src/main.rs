use std::process::ExitCode;

use clap::Parser;

/// jactionlint is a linter for GitHub Actions workflow files and Dependabot configuration.
///
/// This is the Rust port, which does not check everything that the Go version checks yet.
#[derive(Debug, Parser)]
#[command(name = "jactionlint", version)]
struct Cli {
    /// Workflow files to check. '-' reads stdin
    files: Vec<String>,
    /// File name used in the output when reading stdin
    #[arg(long, default_value = "<stdin>")]
    stdin_filename: String,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut errors = Vec::new();
    for path in &cli.files {
        let (name, src) = if path == "-" {
            let mut s = String::new();
            if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut s) {
                eprintln!("could not read stdin: {e}");
                return ExitCode::from(3);
            }
            (cli.stdin_filename.clone(), s)
        } else {
            match std::fs::read_to_string(path) {
                Ok(s) => (path.clone(), s),
                Err(e) => {
                    eprintln!("could not read {path:?}: {e}");
                    return ExitCode::from(3);
                }
            }
        };
        errors.extend(jactionlint::lint(&name, &src));
    }
    errors.sort_by(jactionlint::error::compare);
    for e in &errors {
        println!("{e}");
    }
    if errors.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
