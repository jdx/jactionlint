//! The tests of fix_test.go and fix_engine_test.go which plan and apply fixes without the linter.

use super::*;

fn edit(start: usize, end: usize, new_text: &str) -> TextEdit {
    TextEdit { start, end, new_text: new_text.to_string() }
}

fn fix(unsafe_: bool, edits: &[TextEdit]) -> Option<Fix> {
    Some(Fix { description: String::new(), unsafe_, edits: edits.to_vec() })
}

fn with_fix(f: Option<Fix>) -> Error {
    Error { fix: f, ..Default::default() }
}

/// `TestApplyFixes`.
#[test]
fn apply() {
    use FixMode::*;
    const SRC: &[u8] = b"0123456789";
    let cases: Vec<(&str, Vec<Error>, FixMode, &str, usize)> = vec![
        ("no error", vec![], Safe, "0123456789", 0),
        ("no fix", vec![Error::default()], Safe, "0123456789", 0),
        ("one fix", vec![with_fix(fix(false, &[edit(2, 4, "xx-")]))], Safe, "01xx-456789", 1),
        ("insert and delete", vec![with_fix(fix(false, &[edit(0, 0, "<"), edit(9, 10, "")]))], Safe, "<012345678", 1),
        (
            "edits of several errors in any order",
            vec![with_fix(fix(false, &[edit(6, 7, "S")])), with_fix(fix(false, &[edit(1, 2, "F")]))],
            Safe,
            "0F2345S789",
            2,
        ),
        ("unsafe is not applied by default", vec![with_fix(fix(true, &[edit(2, 4, "xx")]))], Safe, "0123456789", 0),
        ("unsafe is applied on request", vec![with_fix(fix(true, &[edit(2, 4, "xx")]))], Unsafe, "01xx456789", 1),
        (
            "a conflicting fix is skipped as a whole",
            vec![
                with_fix(fix(false, &[edit(2, 5, "A")])),
                with_fix(fix(false, &[edit(7, 8, "B"), edit(4, 6, "C")])),
                with_fix(fix(false, &[edit(8, 9, "D")])),
            ],
            Safe,
            "01A567D9",
            2,
        ),
        (
            "identical edits are applied once",
            vec![with_fix(fix(false, &[edit(2, 3, "X")])), with_fix(fix(false, &[edit(2, 3, "X")]))],
            Safe,
            "01X3456789",
            2,
        ),
        (
            "insertions at the same place conflict",
            vec![with_fix(fix(false, &[edit(2, 2, "a")])), with_fix(fix(false, &[edit(2, 2, "b")]))],
            Safe,
            "01a23456789",
            1,
        ),
        (
            "invalid fix is skipped",
            vec![with_fix(fix(false, &[edit(2, 99, "X")])), with_fix(fix(false, &[edit(0, 1, "Y")]))],
            Safe,
            "Y123456789",
            1,
        ),
    ];
    for (name, errs, mode, want, n) in cases {
        let (got, got_n) = apply_fixes(SRC, &errs, mode);
        assert_eq!((String::from_utf8(got).unwrap().as_str(), got_n), (want, n), "{name}");
    }
}

/// `TestPlanFixesIsDeterministic`.
#[test]
fn plan_is_deterministic() {
    const SRC: &[u8] = b"0123456789";
    let mk = |id: &str, unsafe_: bool, edits: &[TextEdit]| Error {
        id: id.to_string(),
        line: 1,
        message: id.to_string(),
        fix: fix(unsafe_, edits),
        ..Default::default()
    };
    let errs = [
        mk("unused-ignore", false, &[edit(2, 5, "U")]),
        mk("anonymous-definition", false, &[edit(4, 6, "N")]),
        mk("template-injection", false, &[edit(3, 4, "T")]),
        mk("zz-custom", false, &[edit(3, 4, "Z")]),
        mk("aa-custom", true, &[edit(3, 4, "A")]),
        mk("missing-timeout", false, &[edit(8, 8, "M")]),
    ];
    let none = HashSet::new();
    let mut want = String::new();
    for shuffle in 0..24 {
        // A deterministic permutation: rotate and reverse
        let mut input = errs.clone();
        for (i, e) in errs.iter().enumerate() {
            input[(i + shuffle) % errs.len()] = e.clone();
        }
        if shuffle % 2 == 1 {
            input.reverse();
        }
        let (chosen, dropped) = plan_fixes(SRC, &input, FixMode::Unsafe, &none, &none);
        let ids = |v: &[PlannedFix]| v.iter().map(|p| p.id.as_str()).collect::<Vec<_>>().join(",");
        let got = format!("{} | {}", ids(&chosen), ids(&dropped));
        if want.is_empty() {
            want = got;
        } else {
            assert_eq!(got, want, "the choice depends on the order of the errors");
        }
    }
    // template-injection wins over zz-custom (same bytes, same priority class: the rule ID decides), and
    // unused-ignore [2,5) overlaps template-injection [3,4) and anonymous-definition [4,6), so it loses; the
    // unsafe aa-custom comes after every safe fix
    assert_eq!(want, "template-injection,missing-timeout,anonymous-definition | zz-custom,unused-ignore,aa-custom");

    // An unsafe fix never beats a safe one
    let errs = [mk("template-injection", true, &[edit(3, 4, "T")]), mk("zz-custom", false, &[edit(3, 4, "Z")])];
    let (chosen, _) = plan_fixes(SRC, &errs, FixMode::Unsafe, &none, &none);
    assert_eq!(chosen.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["zz-custom"], "a safe fix must come first");
}
