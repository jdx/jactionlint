//! The tests of fix_verify_test.go.

use super::*;
use crate::engine::apply_edits;

fn edit(start: usize, end: usize, new_text: &str) -> TextEdit {
    TextEdit { start, end, new_text: new_text.to_string() }
}

/// `TestVerifyFix`.
#[test]
fn verify() {
    const BASE: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo one\n      - run: echo two\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let cases: &[(&str, &str, &str, &str)] = &[
        ("change a value", "echo one", "echo 1", ""),
        ("change the quoting only", "echo one", "echo one", ""),
        (
            "add a key",
            "    runs-on: ubuntu-latest\n    steps:\n      - run: echo one",
            "    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo one",
            "",
        ),
        ("insert a step before another", "      - run: echo two", "      - run: echo 1.5\n      - run: echo two", ""),
        ("remove a step", "      - run: echo two\n", "", ""),
        ("add a comment", "on: push", "on: push # trigger", ""),
        ("invalid yaml", "echo one", "echo one\n  broken: [", "not valid YAML"),
        ("add a sibling key", "echo one", "echo one\n        env: x", ""),
        (
            "a dedent which takes the following lines with it",
            "      - run: echo two\n  b:",
            "    - run: echo two\n  b:",
            "not valid YAML",
        ),
        ("a new top level key", "on: push", "on: push\nx: true", ""),
    ];
    for (name, from, to, want_err) in cases {
        let i = BASE.find(from).unwrap_or_else(|| panic!("{from:?} not found"));
        let out = format!("{}{to}{}", &BASE[..i], &BASE[i + from.len()..]);
        let edits = [edit(i, i + from.len(), to)];
        match verify_fix(BASE.as_bytes(), out.as_bytes(), &edits) {
            Ok(()) => assert!(want_err.is_empty(), "{name}: want an error containing {want_err:?}"),
            Err(e) => assert!(!want_err.is_empty() && e.contains(want_err), "{name}: unexpected error: {e}"),
        }
    }
}

/// `TestVerifyFixRefusesChangesAwayFromEdits`: a change which is not where the edits are is refused, though the edits
/// themselves are fine.
#[test]
fn refuses_changes_away_from_edits() {
    let old = b"a: 1\nb: 2\nc: 3\nd:\n  - x\n  - y\n";
    // The edits claim to change a, but the text changes c
    let new_src = b"a: 1\nb: 2\nc: 4\nd:\n  - x\n  - y\n";
    let err = verify_fix(old, new_src, &[edit(3, 4, "1")]);
    assert!(
        err.as_ref().is_err_and(|e| e.contains("away from the edits")),
        "want a difference away from the edits: {err:?}"
    );
    // The same text with the right edit passes
    assert_eq!(verify_fix(old, new_src, &[edit(13, 14, "4")]), Ok(()));
    // 'true' is a string and true is a boolean
    assert!(verify_fix(b"a: 'true'\nb: 1\n", b"a: true\nb: 1\n", &[edit(0, 0, "")]).is_err(), "a change of the type");
    assert_eq!(
        verify_fix(b"a: 'true'\nb: 1\n", b"a: \"true\"\nb: 1\n", &[edit(3, 9, "\"true\"")]),
        Ok(()),
        "only the quoting differs"
    );
    // Keys may move, comments may change
    assert_eq!(
        verify_fix(b"a: 1\nb: 2\n", b"b: 2 # x\na: 1\n", &[edit(0, 10, "b: 2 # x\na: 1\n")]),
        Ok(()),
        "reordering inside an edit is fine"
    );
    // Documents
    assert!(verify_fix(b"a: 1\n", b"a: 1\n---\nb: 2\n", &[edit(5, 5, "---\nb: 2\n")]).is_err(), "a new document");
}

/// `TestVerifyFixFlowAndMultiline`.
#[test]
fn flow_and_multiline() {
    let old = "on: [push, pull_request]\njobs:\n  a:\n    steps:\n      - run: |\n          echo ${{ github.x }}\n          echo done\n";
    let new_src = "on: [push, pull_request]\njobs:\n  a:\n    steps:\n      - run: |\n          echo \"${X}\"\n          echo done\n        env:\n          X: ${{ github.x }}\n";
    let i = old.find("${{").unwrap();
    let j = old.find("}}").unwrap() + 2;
    let edits = [edit(i, j, "\"${X}\""), edit(old.len(), old.len(), "        env:\n          X: ${{ github.x }}\n")];
    assert_eq!(String::from_utf8(apply_edits(old.as_bytes(), &edits)).unwrap(), new_src, "test setup");
    assert_eq!(verify_fix(old.as_bytes(), new_src.as_bytes(), &edits), Ok(()));
}

/// A scalar with the non-specific tag `!` is a string, as yaml.v4's `ShortTag` says: dropping the tag of `! 1` for
/// quotes, or of `! x`, changes nothing (found by comparing with v2 on generated inputs).
#[test]
fn non_specific_tag_is_a_string() {
    let no_edit = [edit(0, 0, "")];
    assert_eq!(verify_fix(b"a: ! 1\n", b"a: '1'\n", &no_edit), Ok(()));
    assert_eq!(verify_fix(b"a: ! 1\n", b"a: \"1\"\n", &no_edit), Ok(()));
    assert_eq!(verify_fix(b"a: ! x\n", b"a: x\n", &no_edit), Ok(()));
    assert_eq!(verify_fix(b"- ! '1'\n", b"- '1'\n", &no_edit), Ok(()));
    assert!(verify_fix(b"a: ! 1\n", b"a: 1\n", &no_edit).is_err(), "1 is an integer");
}
