//! The source rules (`checkSourceRules`) in the linter: invisible-characters checks every file the linter checks,
//! with the default configuration, and its findings go through the ignores like the others.

fn invisible(path: &str, src: &str) -> Vec<jactionlint::Error> {
    jactionlint::lint_bytes(path, src.as_bytes()).into_iter().filter(|e| e.id == "invisible-characters").collect()
}

#[test]
fn invisible_characters_in_the_linter() {
    let wf = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \u{200b}\n";
    let errs = invisible("ci.yaml", wf);
    assert!(errs.len() == 1 && errs[0].line == 6 && errs[0].fix.is_some(), "on by default: {errs:?}");

    let ign = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      # jactionlint ignore=invisible-characters\n      - run: echo \u{200b}\n";
    assert!(invisible("ci.yaml", ign).is_empty(), "an inline ignore comment above silences the finding");

    let errs = invisible("ci.yaml", "on: [push\n# \u{202e}\n");
    assert!(errs.len() == 1 && errs[0].line == 2, "a file which does not parse: {errs:?}");

    let dep = "version: 2\nupdates:\n  - package-ecosystem: \"github-actions\u{200b}\"\n    directory: \"/\"\n    schedule:\n      interval: weekly\n";
    let errs = invisible(".github/dependabot.yml", dep);
    assert!(errs.len() == 1 && errs[0].line == 3, "a Dependabot configuration: {errs:?}");
}
