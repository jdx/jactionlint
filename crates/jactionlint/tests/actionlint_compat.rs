//! `TestCorrectnessProfileKeepsEveryErrorOfActionlint` of v2: the original fixtures of rhysd/actionlint
//! (testdata/actionlint_originals.txt) linted with `profile: correctness` and no other setting report every error
//! their .out file expects. The profile may report more (the bug detectors of jactionlint), so findings that are not
//! expected are not looked at. This is the promise of "Coming from actionlint" in docs/actionlint.md.

mod common;

use std::sync::Arc;

use common::{matches, root, with_fixture_rules};
use jactionlint::project::Project;
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_config::Config;
use jactionlint_config::registry::Profile;

/// The expected errors of the original fixtures that the correctness profile does not report the same way: the
/// fixture, a prefix of the expected line and the reason. Nothing is in it because it was hard: every entry is a
/// decision.
const EXCEPTIONS: &[(&str, &str, &str)] = &[];

#[test]
fn correctness_profile_keeps_every_error_of_actionlint() {
    let list = std::fs::read_to_string(root().join("testdata/actionlint_originals.txt")).unwrap();
    let files: Vec<&str> = list.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert!(files.len() >= 100, "the list of the original fixtures is too short: {}", files.len());
    let shellcheck = common::tool("shellcheck");
    let pyflakes = common::tool("pyflakes");
    let mut errors = vec![];
    for name in files {
        let base = name.strip_suffix(".yaml").unwrap_or(name);
        let mut opts = LinterOptions { working_dir: root().to_string_lossy().into_owned(), ..Default::default() };
        if base.contains("shellcheck") {
            let Some(p) = &shellcheck else { continue };
            opts.shellcheck = p.clone();
        }
        if base.contains("pyflakes") {
            let Some(p) = &pyflakes else { continue };
            opts.pyflakes = p.clone();
        }
        let path = root().join(name);
        let src = std::fs::read(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        // What an actionlint config of that fixture says (labels, variables) is not a profile setting
        let mut cfg = Config::default();
        cfg.profile = Some(Profile::Correctness);
        if let Ok(b) = std::fs::read(root().join(format!("{base}.config"))) {
            let c = jactionlint_config::parse_config(&b)
                .unwrap_or_else(|e| panic!("invalid configuration {base}.config: {e}"));
            cfg = with_fixture_rules(c);
            cfg.profile = Some(Profile::Correctness);
        }
        opts.config = Some(cfg);
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let dir = path.parent().unwrap().to_string_lossy().into_owned();
        let errs = l.lint("test.yaml", &src, Some(Arc::new(Project::with_config(&dir, None)))).unwrap();
        let have: Vec<String> = errs.iter().map(|e| e.to_string()).collect();
        let out = std::fs::read_to_string(root().join(format!("{base}.out"))).unwrap();
        for want in out.lines().filter(|l| !l.is_empty()) {
            if EXCEPTIONS.iter().any(|(f, prefix, _)| *f == name && want.starts_with(prefix)) {
                continue;
            }
            if !have.iter().any(|h| matches(want, h)) {
                errors.push(format!(
                    "{name}: the correctness profile does not report what actionlint does\n  want: {want}\n  have: {have:?}"
                ));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}
