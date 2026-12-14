use std::process::ExitCode;

use clap::Parser;

/// jactionlint is a linter for GitHub Actions workflow files and Dependabot configuration.
///
/// This is an alpha of the Rust rewrite: it checks only the YAML and workflow syntax of workflow files so far.
#[derive(Debug, Parser)]
#[command(name = "jactionlint", version)]
struct Cli {
    /// Workflow files to check. '-' reads stdin
    ///
    /// Required until the port finds the workflows of the repository by itself, as v2 does without arguments: an
    /// invocation without files would otherwise check nothing and succeed.
    #[arg(required = true)]
    files: Vec<String>,
    /// File name used in the output when reading stdin
    #[arg(long, default_value = "<stdin>")]
    stdin_filename: String,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut errors = Vec::new();
    for path in &cli.files {
        // Bytes, not a string: the linter reports a file which is not valid text as a YAML syntax error, as v2 does
        let (name, src) = if path == "-" {
            let mut b = Vec::new();
            if let Err(e) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut b) {
                eprintln!("could not read stdin: {e}");
                return ExitCode::from(3);
            }
            (cli.stdin_filename.clone(), b)
        } else {
            match std::fs::read(path) {
                Ok(b) => (path.clone(), b),
                Err(e) => {
                    eprintln!("could not read {path:?}: {e}");
                    return ExitCode::from(3);
                }
            }
        };
        errors.extend(jactionlint::lint_bytes(&name, &src));
    }
    errors.sort_by(jactionlint::error::compare);
    for e in &errors {
        // The rule ID, like the output of v2, not the kind of the golden files
        println!("{}:{}:{}: {} [{}]", e.filepath, e.line, e.column, e.message, e.label());
    }
    if errors.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
