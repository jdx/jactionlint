//! Parity with the Go implementation on the golden files of testdata/examples and testdata/err.
//!
//! The Go test `TestLinterLintError` lints each workflow fixture as `test.yaml` and compares the findings with the
//! `.out` file next to it. The Rust port does not have every rule yet, so this test compares only the findings of
//! the kinds that `jactionlint::PORTED_KINDS` lists, on both sides. A fixture whose ported findings differ is a gap.
//!
//! crates/jactionlint/tests/golden_gaps.txt lists the known gaps. The test fails when a fixture outside the list differs (a
//! regression) and when a listed fixture matches (the list is out of date). Run with `UPDATE_GOLDEN_GAPS=1` to
//! rewrite the list after porting something; the diff of the list shows the progress.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const GAPS_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden_gaps.txt");

/// The testdata directory of the Go implementation, at the root of the repository.
fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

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

/// The kind in the brackets at the end of a line of a golden file.
fn kind_of(line: &str) -> Option<&str> {
    let l = line.trim_end_matches('/').trim_end_matches('$');
    // A regular expression escapes the brackets (`\[expression\]/`), so the escaped form must be tried first
    let l = l.strip_suffix(r"\]").or_else(|| l.strip_suffix(']'))?;
    let i = l.rfind('[')?;
    Some(l[i + 1..].trim_start_matches('\\'))
}

#[test]
fn kind_of_plain_and_regex_lines() {
    assert_eq!(kind_of("test.yaml:1:2: message [syntax-check]"), Some("syntax-check"));
    // From testdata/err/*.out: the kind of a regular expression line is escaped
    assert_eq!(kind_of(r"/test\.yaml:3:5: property .+ \[expression\]/"), Some("expression"));
    assert_eq!(kind_of(r"/runner label .+ config file \[runner-label\]/"), Some("runner-label"));
    assert_eq!(kind_of(r"/.+ \[expression\]$/"), Some("expression"));
    assert_eq!(kind_of("no kind here"), None);
}

fn matches(want: &str, have: &str) -> bool {
    if want.len() > 1 && want.starts_with('/') && want.ends_with('/') {
        regex::Regex::new(&want[1..want.len() - 1]).unwrap().is_match(have)
    } else {
        want == have
    }
}

/// Compares the ported findings of one fixture. Returns a description of the difference.
fn check(path: &Path) -> Option<String> {
    let src = std::fs::read(path).unwrap();
    let out = path.with_extension("out");
    // Like the Go test, a golden file that cannot be read stops the test: reading it as empty would let a fixture
    // without findings pass without any comparison
    let expected: Vec<String> = std::fs::read_to_string(&out)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", out.display()))
        .lines()
        .filter(|l| kind_of(l).is_some_and(|k| jactionlint::PORTED_KINDS.contains(&k)))
        .map(str::to_string)
        .collect();
    let mut errs = jactionlint::lint_bytes("test.yaml", &src);
    errs.sort_by(jactionlint::error::compare);
    let actual: Vec<String> =
        errs.iter().filter(|e| jactionlint::PORTED_KINDS.contains(&e.kind.as_str())).map(|e| e.to_string()).collect();
    if expected.len() == actual.len() && expected.iter().zip(&actual).all(|(w, h)| matches(w, h)) {
        return None;
    }
    Some(format!("  want:\n    {}\n  have:\n    {}", expected.join("\n    "), actual.join("\n    ")))
}

fn fixture_name(p: &Path) -> String {
    p.strip_prefix(testdata()).unwrap().with_extension("").to_string_lossy().replace('\\', "/")
}

#[test]
fn golden_parity() {
    let known: BTreeSet<String> = std::fs::read_to_string(GAPS_FILE)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();

    let all = fixtures();
    let mut gaps = BTreeSet::new();
    let mut regressions = Vec::new();
    for p in &all {
        let name = fixture_name(p);
        if let Some(diff) = check(p) {
            if !known.contains(&name) {
                regressions.push(format!("{name}:\n{diff}"));
            }
            gaps.insert(name);
        }
    }
    let fixed: Vec<&String> = known.difference(&gaps).collect();

    if std::env::var_os("UPDATE_GOLDEN_GAPS").is_some() {
        let mut s = String::from(
            "# Workflow fixtures whose ported findings differ from the Go golden files. See tests/golden.rs.\n\
             # Regenerate with: UPDATE_GOLDEN_GAPS=1 cargo test --test golden\n",
        );
        for g in &gaps {
            s.push_str(g);
            s.push('\n');
        }
        std::fs::write(GAPS_FILE, s).unwrap();
        eprintln!("{} of {} fixtures match ({} gaps)", all.len() - gaps.len(), all.len(), gaps.len());
        return;
    }

    let mut msg = String::new();
    if !regressions.is_empty() {
        msg.push_str(&format!(
            "{} fixtures differ from the Go golden files:\n{}\n",
            regressions.len(),
            regressions.join("\n")
        ));
    }
    if !fixed.is_empty() {
        msg.push_str(&format!(
            "{} fixtures in {GAPS_FILE} match now, remove them (UPDATE_GOLDEN_GAPS=1): {fixed:?}\n",
            fixed.len()
        ));
    }
    assert!(msg.is_empty(), "{msg}");
}
