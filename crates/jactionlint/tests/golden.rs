//! Parity with the Go implementation on the golden files of testdata/examples and testdata/err (`TestLinterLintError`).
//!
//! Each workflow fixture is linted by the linter as `test.yaml` in the repository of its directory, with the
//! configuration of the Go test, and the findings of the ported rules are compared with the `.out` file next to it
//! (see tests/common/mod.rs for the filter of the rules and the gaps). crates/jactionlint/tests/golden_gaps.txt lists
//! the fixtures whose compared findings still differ. Run with `UPDATE_GOLDEN_GAPS=1` to rewrite it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use common::{compare, fixture_config, testdata, with_fixture_rules};
use jactionlint::project::Project;
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::Config;

const GAPS_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden_gaps.txt");

fn fixtures() -> Vec<PathBuf> {
    let mut v = Vec::new();
    for dir in ["examples", "err"] {
        for e in std::fs::read_dir(testdata().join(dir)).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            // Dependabot configurations and action metadata have their own Go tests
            if name.starts_with("dependabot_") || name.starts_with("composite_") {
                continue;
            }
            if name.ends_with(".yaml") || name.ends_with(".yml") {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}

#[test]
fn kind_of_plain_and_regex_lines() {
    use common::kind_of;
    assert_eq!(kind_of("test.yaml:1:2: message [syntax-check]"), Some("syntax-check"));
    // From testdata/err/*.out: the kind of a regular expression line is escaped
    assert_eq!(kind_of(r"/test\.yaml:3:5: property .+ \[expression\]/"), Some("expression"));
    assert_eq!(kind_of(r"/runner label .+ config file \[runner-label\]/"), Some("runner-label"));
    assert_eq!(kind_of(r"/.+ \[expression\]$/"), Some("expression"));
    assert_eq!(kind_of("no kind here"), None);
}

/// The days since the Unix epoch of a date `YYYY_MM_DD`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The file next to the fixture with the extension: the base name may have dots (`macos_10.15`).
fn sibling(base: &Path, ext: &str) -> PathBuf {
    PathBuf::from(format!("{}.{ext}", base.display()))
}

/// The configuration of a fixture, as `TestLinterLintError` chooses it.
fn config_of(base: &Path, name: &str) -> Config {
    let mut cfg = fixture_config(&[]);
    if name.ends_with("_security") {
        cfg = fixture_config(&["unpinned-uses"]);
    }
    if name.ends_with("_require_permissions") {
        cfg = fixture_config(&["missing-permissions"]);
    }
    if name.ends_with("_checkout") {
        cfg = fixture_config(&["local-action-checkout"]);
    }
    // A fixture can have the configuration it needs in a file next to it
    if let Ok(b) = std::fs::read(sibling(base, "config")) {
        let c = jactionlint_config::parse_config(&b)
            .unwrap_or_else(|e| panic!("invalid configuration {}.config: {e}", base.display()));
        cfg = with_fixture_rules(c);
    }
    // The example of a rule which the profile of the tests does not enable runs with the rule on
    let id = name.strip_suffix("_example").unwrap_or(name).replace('_', "-");
    if let Some(info) = jactionlint_config::lookup_rule(&id)
        && !info.online
        && !cfg.rules.contains_key(&id)
    {
        cfg.rules.insert(id, jactionlint_config::RuleConfig::with_level(jactionlint_core::Severity::Error));
    }
    cfg
}

/// Lints one fixture and compares its ported findings.
fn check(path: &Path) -> Option<String> {
    let src = std::fs::read(path).unwrap();
    let base = path.with_extension("");
    let name = base.file_name().unwrap().to_string_lossy().to_string();
    let mut opts = LinterOptions {
        working_dir: common::root().to_string_lossy().into_owned(),
        config: Some(config_of(&base, &name)),
        ..Default::default()
    };
    // The fixtures of the external tools run with them, and are skipped without them, as in the Go test
    if name.contains("shellcheck") {
        let p = common::tool("shellcheck")?;
        opts.shellcheck = p;
    }
    if name.contains("pyflakes") {
        let p = common::tool("pyflakes")?;
        opts.pyflakes = p;
    }
    if name.contains("github_script") && !common::have_node() {
        return None;
    }
    // A fixture named ..._asof_YYYY_MM_DD is linted on that day
    if let Some(i) = name.rfind("_asof_") {
        let d: Vec<i64> = name[i + 6..].split('_').map(|s| s.parse().unwrap()).collect();
        let secs = days_from_civil(d[0], d[1], d[2]) * 86400;
        opts.now = Some(UNIX_EPOCH + Duration::from_secs(secs as u64));
    }
    if name.ends_with("_online") {
        // The online checks with the fixtures of the GitHub API, as TestLinterLintError runs them. v2 fixes the clock
        // of the release cooldown (`releaseNow`) at a day around the dates of testdata/online/github.json
        opts.online = true;
        opts.github_client = Some(common::online_fixture_client());
        opts.now = Some(UNIX_EPOCH + Duration::from_secs(days_from_civil(2026, 10, 13) as u64 * 86400 + 12 * 3600));
    }
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let dir = path.parent().unwrap().to_string_lossy().into_owned();
    let proj = Arc::new(Project::with_config(&dir, None));
    let errs = l.lint("test.yaml", &src, Some(proj)).unwrap();
    compare(&sibling(&base, "out"), &errs)
}

#[test]
fn golden_parity() {
    common::set_online_repository();
    let all = fixtures();
    let mut diffs = Vec::new();
    for p in &all {
        let name = p
            .strip_prefix(testdata())
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".yaml")
            .trim_end_matches(".yml")
            .replace('\\', "/");
        if let Some(d) = check(p) {
            diffs.push((name, d));
        }
    }
    common::check_gaps(
        GAPS_FILE,
        "# Workflow fixtures whose findings of the ported rules differ from the Go golden files. See tests/golden.rs.\n\
         # Regenerate with: UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint --test golden\n",
        diffs,
        all.len(),
    );
}
