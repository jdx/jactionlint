//! `jactionlint run` and `jactionlint cache`, which live in the jactionlint-runner crate. Like v2, the command line
//! hands the arguments after the subcommand to the runner before it parses any option of its own.

use std::io::Write;
use std::sync::{Arc, Mutex};

use jactionlint_config::registry::Profile;
use jactionlint_core::Severity;
use jactionlint_runner::printer::Out;

use crate::linter::{Linter, LinterOptions};
use crate::output::Output;
use crate::project::Project;

/// Runs `run` or `cache` when the first argument names one, and returns its exit status.
pub(super) fn main(args: &[String], stdout: &Output, stderr: &Output) -> Option<i32> {
    let sub = args.get(1)?;
    let out: Out = Arc::new(Mutex::new(stdout.clone()));
    let err: Out = Arc::new(Mutex::new(stderr.clone()));
    match sub.as_str() {
        "run" => Some(jactionlint_runner::cli::main(&args[2..], out, err, &lint_workflow)),
        "cache" => Some(jactionlint_runner::cachecmd::main(&args[2..], out, err)),
        _ => None,
    }
}

/// `relPath` of the runner.
fn rel_path(root: &str, p: &str) -> String {
    match std::path::Path::new(p).strip_prefix(root) {
        Ok(r) if !r.as_os_str().is_empty() => r.to_string_lossy().replace('\\', "/"),
        _ => p.to_string(),
    }
}

/// `lintWorkflow`: refuses a workflow that has the errors actionlint reports, with the diagnostics of the linter.
fn lint_workflow(path: &str, root: &str, w: &mut dyn Write) -> bool {
    let project = match Project::new(root) {
        Ok(p) => Arc::new(p),
        Err(e) => {
            let _ = writeln!(w, "jactionlint run: {e}");
            return false;
        }
    };
    let opts =
        LinterOptions { profile: Some(Profile::Correctness), min_severity: Severity::Error, ..Default::default() };
    let l = match Linter::new(Output::discard(), Output::discard(), opts) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(w, "jactionlint run: {}", e.message);
            return false;
        }
    };
    let errs = match l.lint_file(path, Some(project)) {
        Ok(errs) => errs,
        Err(e) => {
            let _ = writeln!(w, "jactionlint run: {}", e.message);
            return false;
        }
    };
    let mut bad = 0;
    for mut e in errs {
        if e.severity == Severity::Error {
            e.filepath = rel_path(root, path);
            let _ = writeln!(w, "{e}");
            bad += 1;
        }
    }
    if bad > 0 {
        let _ = writeln!(
            w,
            "jactionlint run: {} has {bad} error(s), so it would not run on GitHub either. Fix them, or pass --no-lint",
            rel_path(root, path)
        );
        return false;
    }
    true
}
