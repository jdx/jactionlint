//! The tests of matrix_survival_test.go.

use super::*;
use jactionlint_workflow::ast::Workflow;

/// `survivors`: parses a matrix and returns the values of the row `name` that certainly have a job, sorted.
fn survivors(matrix: &str, name: &str) -> Vec<String> {
    let src = format!(
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n{matrix}    steps:\n      - run: echo\n"
    );
    let w: Workflow = jactionlint_workflow::parse(&src).0.unwrap();
    let m = w.jobs.as_ref().unwrap()["a"].strategy.as_ref().unwrap().matrix.as_ref().unwrap();
    let row = &m.rows.as_ref().unwrap()[name];
    let mut out: Vec<String> = surviving_row_values(m, name)
        .into_iter()
        .map(|i| match &row.values[i] {
            RawYamlValue::String { value, .. } => value.clone(),
            v => panic!("{v:?}"),
        })
        .collect();
    out.sort();
    out
}

/// `TestSurvivingRowValues`.
#[test]
fn surviving_values() {
    for (what, matrix, want) in [
        ("no exclude", "        os: [a, b]\n", "a,b"),
        (
            "an entry with only the key removes the value",
            "        os: [a, b]\n        exclude:\n          - os: a\n",
            "b",
        ),
        (
            "an entry with another key removes only some combinations",
            "        os: [a, b]\n        n: [1, 2]\n        exclude:\n          - os: a\n            n: 1\n",
            "a,b",
        ),
        (
            "the entries together remove every combination",
            "        os: [a, b]\n        n: [1, 2]\n        exclude:\n          - os: a\n            n: 1\n          - os: a\n            n: 2\n",
            "b",
        ),
        (
            "a number is the same as its text",
            "        os: [a, b]\n        n: [1, 2]\n        exclude:\n          - os: a\n            n: 1\n          - os: a\n            n: '2'\n",
            "b",
        ),
        ("the case of a value is not told", "        os: [A, b]\n        exclude:\n          - os: a\n", "b"),
        (
            "an expression on the key may match any value",
            "        os: [a, b]\n        exclude:\n          - os: ${{ inputs.x }}\n",
            "",
        ),
        (
            "an expression on another key may match any value of it",
            "        os: [a, b]\n        n: [1, 2]\n        exclude:\n          - os: a\n            n: ${{ inputs.x }}\n",
            "b",
        ),
        (
            "an entry that is an expression may remove anything",
            "        os: [a, b]\n        exclude: ${{ fromJSON(inputs.x) }}\n",
            "",
        ),
        (
            "a row that is an expression stands for any value",
            "        os: [a, b]\n        n: ${{ fromJSON(inputs.x) }}\n        exclude:\n          - os: a\n            n: 1\n",
            "b",
        ),
        ("the row itself is an expression", "        os: ${{ fromJSON(inputs.x) }}\n", ""),
        ("an array never equals a string", "        os: [a, b]\n        exclude:\n          - os: [a]\n", "a,b"),
        (
            "an entry with a key that is not in the base cannot match",
            "        os: [a, b]\n        include:\n          - extra: 1\n        exclude:\n          - os: a\n            extra: 1\n",
            "a,b",
        ),
        (
            "a string filter never equals an object value",
            "        os: [a]\n        cfg:\n          - {x: 1}\n        exclude:\n          - os: a\n            cfg: x\n",
            "a",
        ),
        (
            "an object filter may equal an object value",
            "        os: [a]\n        cfg:\n          - {x: 1, y: 2}\n        exclude:\n          - os: a\n            cfg: {x: 1}\n",
            "",
        ),
        (
            "an object filter never equals a string value",
            "        os: [a]\n        cfg: [x]\n        exclude:\n          - os: a\n            cfg: {x: 1}\n",
            "a",
        ),
        (
            "an array filter never equals a string value",
            "        os: [a]\n        cfg: [x]\n        exclude:\n          - os: a\n            cfg: [x]\n",
            "a",
        ),
        (
            "an array filter may equal an array value",
            "        os: [a]\n        cfg:\n          - [x]\n        exclude:\n          - os: a\n            cfg: [x]\n",
            "",
        ),
        (
            "an object value and a string value in one row",
            "        os: [a]\n        cfg:\n          - {x: 1}\n          - y\n        exclude:\n          - os: a\n            cfg: y\n",
            "a",
        ),
        (
            "1 and 1.0 are the same number",
            "        os: [a]\n        n: [1]\n        exclude:\n          - os: a\n            n: 1.0\n",
            "",
        ),
        (
            "1 and the string 1 may be the same",
            "        os: [a]\n        n: [1]\n        exclude:\n          - os: a\n            n: '1'\n",
            "",
        ),
        (
            "1 and 2 are not",
            "        os: [a]\n        n: [1]\n        exclude:\n          - os: a\n            n: 2\n",
            "a",
        ),
        (
            "null is a value like the others",
            "        os: [a]\n        n: [null, 1]\n        exclude:\n          - os: a\n            n: null\n",
            "a",
        ),
        (
            "include does not bring a value back to the row",
            "        os: [a, b]\n        exclude:\n          - os: a\n        include:\n          - os: a\n",
            "b",
        ),
    ] {
        assert_eq!(survivors(matrix, "os").join(","), want, "{what}");
    }
}

/// `TestSurvivingRowValuesBound`: 13^4 combinations are more than the bound: nothing is certain when there is an
/// exclude.
#[test]
fn surviving_values_bound() {
    let mut m = String::from("        os: [a, b]\n");
    for k in ["p", "q", "r", "s"] {
        m += &format!("        {k}: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]\n");
    }
    m += "        exclude:\n          - os: a\n            p: 1\n";
    assert!(survivors(&m, "os").is_empty());
}

#[test]
fn scalars() {
    for (a, b, want) in [
        ("0x10", "16", true),
        ("0o20", "16.0", true),
        (".inf", "+.Inf", true),
        ("-.inf", ".inf", false),
        (".nan", "1", true),
        ("True", "true", true),
        ("TRUE", "false", false),
        ("null", "~", true),
        ("null", "", false),
        ("1e400", "2", true),
        ("abc", "ABC", true),
        ("abc", "abd", false),
        ("1", "x", false),
    ] {
        assert_eq!(scalars_may_be_equal(a, b), want, "{a} {b}");
    }
}
