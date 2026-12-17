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

/// The values of `name` of the `include` entries which no job has, in the order of the entries.
fn overwritten(matrix: &str, name: &str) -> Vec<String> {
    let src = format!(
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n{matrix}    steps:\n      - run: echo\n"
    );
    let w: Workflow = jactionlint_workflow::parse(&src).0.unwrap();
    let m = w.jobs.as_ref().unwrap()["a"].strategy.as_ref().unwrap().matrix.as_ref().unwrap();
    let set = overwritten_include_values(m, name);
    let mut out = Vec::new();
    for (i, c) in m.include.as_ref().unwrap().combinations.iter().enumerate() {
        if set.contains(&i) {
            match &c.assigns.as_ref().unwrap()[name].value {
                RawYamlValue::String { value, .. } => out.push(value.clone()),
                v => panic!("{v:?}"),
            }
        }
    }
    out
}

#[test]
fn overwritten_include_values_of_a_key() {
    let inc = "        include:\n";
    for (what, matrix, want) in [
        (
            "a later entry replaces what an earlier one added",
            format!("        os: [ubuntu]\n{inc}          - v: wrong\n          - v: latest\n"),
            "wrong",
        ),
        (
            "replaced in some combinations only",
            format!("        os: [a, b]\n{inc}          - v: x\n          - os: a\n            v: y\n"),
            "",
        ),
        (
            "replaced in every combination by two entries",
            format!(
                "        os: [a, b]\n{inc}          - v: x\n          - os: a\n            v: y\n          - os: b\n            v: z\n"
            ),
            "x",
        ),
        (
            "an entry which matches no combination is a new job",
            format!("        os: [a]\n{inc}          - os: b\n            v: x\n          - v: y\n"),
            "",
        ),
        (
            "an earlier entry does not replace a later one",
            format!("        os: [a]\n{inc}          - v: x\n          - v: y\n          - v: z\n"),
            "x,y",
        ),
        ("a row value is never replaced", format!("        v: [a]\n{inc}          - v: b\n          - v: c\n"), ""),
        ("without rows each entry is a job", format!("{inc}          - v: x\n          - v: y\n"), ""),
        (
            "an entry which may not be added does not replace",
            format!("        os: [a]\n{inc}          - v: x\n          - os: A\n            v: y\n"),
            "",
        ),
        (
            "an entry which may be added elsewhere is kept",
            format!(
                "        os: [a, b]\n{inc}          - os: ${{{{ x }}}}\n            v: x\n          - os: a\n            v: y\n"
            ),
            "",
        ),
        (
            "a string does not certainly match a number of the same text",
            format!("        n: [1]\n{inc}          - n: '1'\n            v: x\n          - v: y\n"),
            "",
        ),
        (
            "a number does not certainly match a string of the same text",
            format!("        n: ['1']\n{inc}          - n: 1\n            v: x\n          - v: y\n"),
            "",
        ),
        (
            "a quoted string matches a plain one",
            format!("        os: [ubuntu]\n{inc}          - os: 'ubuntu'\n            v: x\n          - v: y\n"),
            "x",
        ),
        (
            "a number matches the same number",
            format!("        n: [1]\n{inc}          - n: 1\n            v: x\n          - v: y\n"),
            "x",
        ),
        (
            "an exclude can leave an entry alone",
            format!("        os: [a]\n        exclude:\n          - os: a\n{inc}          - v: x\n          - v: y\n"),
            "",
        ),
    ] {
        assert_eq!(overwritten(&matrix, "v").join(","), want, "{what}");
    }
}
