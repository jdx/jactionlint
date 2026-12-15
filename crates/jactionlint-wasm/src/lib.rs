//! The playground of jactionlint: the linter compiled to WebAssembly (`wasm32-unknown-unknown`), with the JavaScript
//! glue of wasm-bindgen. It is the Rust counterpart of playground/main.go, which builds the Go playground of v2; the
//! page loads one or the other (docs/.vitepress/theme/playground/wasm.ts).
//!
//! `mise run docs:wasm-rust` builds it into docs/public/playground-rust. The page calls [`lint`] with the text of the
//! editor and gets the findings as JSON, the fields of `encodeErrorAsMap` in main.go.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::ignores::Date;
use jactionlint_core::Error;
use serde::Serialize;

/// The configuration which the examples of docs/checks.md are linted with, by `cargo xtask check-checks` (which
/// writes their outputs) and by the playground (which their links open). One source keeps the two outputs equal.
/// Every example is a minimal workflow showing one check, so it lacks what the rules of the default profile ask every
/// real workflow for (timeouts, permissions, pinned actions, a concurrency group): exampleconfig.yaml turns those
/// rules off. It was `exampleconfig.YAML` of internal/exampleconfig in v2.
pub const EXAMPLE_CONFIG: &str = include_str!("exampleconfig.yaml");

/// A finding as the page sees it.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Finding {
    pub id: String,
    pub message: String,
    pub line: usize,
    pub column: usize,
    /// "error", "warn" or "info"
    pub severity: String,
}

impl From<&Error> for Finding {
    fn from(e: &Error) -> Finding {
        Finding {
            id: e.id.clone(),
            message: e.message.clone(),
            line: e.line,
            column: e.column,
            severity: e.severity.as_str().to_string(),
        }
    }
}

/// `lint` of main.go: checks `source` as the workflow `test.yaml` with [`EXAMPLE_CONFIG`], as of `now`. The error
/// says what failed, as the text that main.go gives `showError`.
pub fn lint_source(source: &str, now: SystemTime) -> Result<Vec<Finding>, String> {
    let cfg = jactionlint_config::parse_config(EXAMPLE_CONFIG.as_bytes())
        .map_err(|e| format!("{e} on reading the configuration"))?;
    let opts = LinterOptions { config: Some(cfg), now: Some(now), working_dir: ".".to_string(), ..Default::default() };
    let linter = Linter::new(Output::discard(), Output::discard(), opts)
        .map_err(|e| format!("{} on creating linter instance", e.message))?;
    let errs = linter
        .lint("test.yaml", source.as_bytes(), None)
        .map_err(|e| format!("{} on applying lint rules", e.message))?;
    Ok(errs.iter().map(Finding::from).collect())
}

/// The time of `day` ("2006-01-02", midnight in UTC), as `time.Parse(time.DateOnly, day)` in main.go.
pub fn parse_day(day: &str) -> Result<SystemTime, String> {
    let d = Date::parse(day).ok_or_else(|| format!("parsing time {day:?} as \"2006-01-02\" on reading the day"))?;
    let secs = d.days() * 86400;
    Ok(if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    })
}

/// [`lint_source`] as of `day`, or as of `now` when `day` is empty, with the findings as a JSON array.
pub fn lint_json(source: &str, day: &str, now: SystemTime) -> Result<String, String> {
    let now = if day.is_empty() { now } else { parse_day(day)? };
    let findings = lint_source(source, now)?;
    serde_json::to_string(&findings).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::time::{Duration, UNIX_EPOCH};

    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        /// `Date.now()`: std has no clock on wasm32-unknown-unknown.
        #[wasm_bindgen(js_namespace = Date, js_name = now)]
        fn date_now() -> f64;
    }

    /// Lints the workflow `source` as of `day` ("2006-01-02"), or as of now when `day` is empty, and returns the
    /// findings as a JSON array of `{id, message, line, column, severity}`. Throws the text of an error.
    #[wasm_bindgen]
    pub fn lint(source: &str, day: &str) -> Result<String, String> {
        let now = UNIX_EPOCH + Duration::from_millis(date_now().max(0.0) as u64);
        super::lint_json(source, day, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lint(source: &str) -> Vec<Finding> {
        lint_source(source, parse_day("2026-12-01").unwrap()).unwrap()
    }

    // The cases of docs/tests/wasm.test.ts
    #[test]
    fn missing_runs_on() {
        let errs = lint("\non: push\n\njobs:\n  test:\n    steps:\n      - run: echo 'hi'");
        assert_eq!(
            errs,
            vec![Finding {
                id: "workflow-syntax".into(),
                message: "\"runs-on\" section is missing in job \"test\"".into(),
                line: 5,
                column: 3,
                severity: "error".into(),
            }]
        );
    }

    #[test]
    fn unknown_event() {
        let errs = lint("\non: foo\n\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo 'hi'");
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].message.contains("unknown Webhook event \"foo\""), "{errs:?}");
        assert_eq!((errs[0].line, errs[0].column, errs[0].id.as_str()), (2, 5, "unknown-event"));
    }

    #[test]
    fn valid_workflow() {
        assert_eq!(
            lint("\non: push\n\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo 'hi'"),
            []
        );
    }

    #[test]
    fn json() {
        let j =
            lint_json("on: push\njobs:\n  test:\n    steps:\n      - run: echo\n", "2026-12-01", UNIX_EPOCH).unwrap();
        assert_eq!(
            j,
            r#"[{"id":"workflow-syntax","message":"\"runs-on\" section is missing in job \"test\"","line":3,"column":3,"severity":"error"}]"#
        );
    }

    #[test]
    fn days() {
        assert_eq!(parse_day("1970-01-02").unwrap(), UNIX_EPOCH + Duration::from_secs(86400));
        assert_eq!(parse_day("1969-12-31").unwrap(), UNIX_EPOCH - Duration::from_secs(86400));
        assert!(parse_day("2026-02-30").is_err());
        assert!(lint_json("on: push", "tomorrow", UNIX_EPOCH).unwrap_err().contains("on reading the day"));
    }
}
