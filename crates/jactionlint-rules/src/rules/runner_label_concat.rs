//! The port of rule_runner_label_concat.go: the labels of `runs-on` written as text and one matrix value, such as
//! `${{ matrix.os }}-latest`, which runner-label checks like the labels of a plain `${{ matrix.os }}`.

use std::collections::HashSet;

use jactionlint_core::gofmt::{go_format_float, go_parse_float, go_to_lower};
use jactionlint_expr::{ExprLexer, ExprNode, ExprParser};
use jactionlint_workflow::ast::{Matrix, RawYamlValue, Str, contains_expression};

use crate::support::matrix::{
    YAML_CORE_NUMBER_RE, YAML_CORE_SPECIAL_NUMBER_RE, overwritten_include_values, surviving_row_values,
};

/// A label that a matrix value gives to a label of `runs-on` with an expression, with the key of the matrix and the
/// value it is made of. Two labels made of different values of the same key are never in the same job.
#[derive(Debug, Clone)]
pub(crate) struct MatrixLabel {
    pub label: Str,
    /// The key of the matrix, in lower case.
    pub key: String,
    /// The text of the value of the key.
    pub value: String,
}

/// `concatenatedRunnerLabels`: resolves a label of `runs-on` which is text and one matrix value written together, such
/// as `${{ matrix.os }}-latest` or `ubuntu-${{ matrix.version }}`, into the labels that the jobs of the matrix get
/// (`linux-latest` for `os: linux`).
///
/// It is conservative: it returns nothing unless every `${{ }}` of the label is the same plain `matrix.<name>`. A
/// label made of several matrix values is not resolved because `exclude` and `include` decide which pairs run. A
/// value that is not a string without an expression, or a number that GitHub prints differently from the text of the
/// file (`20.10` is `20.1`), is skipped. A value of the row is used only when some job certainly has it, after
/// `exclude`; a value that `include` adds has a job unless later entries replace it in every job it is added to.
pub(crate) fn concatenated_matrix_labels(label: &Str, m: &Matrix) -> Vec<MatrixLabel> {
    if m.expression.is_some() || !label.value.contains("${{") {
        return Vec::new();
    }

    // Cut the label into text and expressions: `None` is the matrix value
    let mut pieces: Vec<Option<&str>> = Vec::new();
    let mut name = String::new();
    let mut rest = label.value.as_str();
    while !rest.is_empty() {
        let Some(s) = rest.find("${{") else {
            pieces.push(Some(rest));
            break;
        };
        if s > 0 {
            pieces.push(Some(&rest[..s]));
        }
        let Some(e) = rest[s..].find("}}") else { return Vec::new() };
        let e = e + s;
        match matrix_property_of_expression(&rest[s + "${{".len()..e + "}}".len()]) {
            Some(n) if name.is_empty() || name == n => name = n,
            _ => return Vec::new(),
        }
        pieces.push(None);
        rest = &rest[e + "}}".len()..];
    }
    if name.is_empty() {
        return Vec::new();
    }

    // The values of the row that certainly have a job, and the ones that `include` adds, which are a job whatever
    // `exclude` removed
    let survive = surviving_row_values(m, &name);
    let mut values: Vec<&RawYamlValue> = Vec::new();
    if let Some(row) = m.rows.as_ref().and_then(|r| r.get(&name))
        && row.expression.is_none()
    {
        for (i, v) in row.values.iter().enumerate() {
            if matches!(v, RawYamlValue::String { .. }) && survive.contains(&i) {
                values.push(v);
            }
        }
    }
    if let Some(inc) = &m.include {
        let replaced = overwritten_include_values(m, &name);
        for (i, c) in inc.combinations.iter().enumerate() {
            if let Some(a) = c.assigns.as_ref().and_then(|a| a.get(&name))
                && matches!(a.value, RawYamlValue::String { .. })
                && !replaced.contains(&i)
            {
                values.push(&a.value);
            }
        }
    }

    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    for v in values {
        let RawYamlValue::String { value, string_tag, pos, .. } = v else { continue };
        if !is_stable_matrix_string(value, *string_tag) {
            continue;
        }
        let l: String = pieces.iter().map(|p| p.unwrap_or(value)).collect();
        if !seen.insert(l.clone()) {
            continue;
        }
        labels.push(MatrixLabel {
            label: Str { value: l, pos: *pos, ..Default::default() },
            key: name.clone(),
            value: value.clone(),
        });
    }
    labels
}

/// `matrixPropertyOfExpression`: the name in a `matrix.<name>` expression, in lower case. The text is what follows
/// the `${{` of the expression, including its `}}`.
fn matrix_property_of_expression(text: &str) -> Option<String> {
    let expr = ExprParser::new().parse(&mut ExprLexer::new(text)).ok()?;
    let ExprNode::ObjectDeref { receiver, property } = &expr else { return None };
    let ExprNode::Variable { name, .. } = receiver.as_ref() else { return None };
    (name == "matrix").then(|| go_to_lower(property))
}

/// `isStableMatrixString`: whether the text of a matrix value is the string that GitHub makes of it when it is put
/// into another string: a scalar without an expression which is a string, or a number that is printed the same way.
/// `string_tag` is the `StringTag` of the `RawYAMLString`.
pub fn is_stable_matrix_string(value: &str, string_tag: bool) -> bool {
    if value.is_empty() || contains_expression(value) {
        return false;
    }
    if string_tag {
        return true;
    }
    let lower = go_to_lower(value);
    match lower.as_str() {
        "null" | "~" => return false, // an empty string when it is put into a string
        // A boolean (YAML 1.2 core: true, True and TRUE) is printed in lower case. yes, no, on and off are strings for
        // GitHub, which does not read YAML 1.1
        "true" | "false" => return value == lower,
        _ => {}
    }
    if YAML_CORE_NUMBER_RE.is_match(value) || YAML_CORE_SPECIAL_NUMBER_RE.is_match(value) {
        // A number (YAML 1.2 core, what GitHub reads) is printed again from its value: 22.04 stays, 1.10 is 1.1, 1e3
        // is 1000, 0x10 is 16, .5 is 0.5, 010 is 10. Only a text that is that printed form is the label
        return go_parse_float(value).is_ok_and(|f| value.len() <= 15 && format_float_f(f) == value);
    }
    // Anything else is a string, however much it looks like a version: 1.2.3, 22.04-arm, 1_000
    true
}

/// `strconv.FormatFloat(f, 'f', -1, 64)`: the shortest digits that read back as the float, without an exponent.
fn format_float_f(f: f64) -> String {
    if f.is_nan() || f.is_infinite() {
        return go_format_float(f);
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0");
    }
    let (digits, exp) = jactionlint_core::gofmt::shortest_digits(f.abs());
    let nd = digits.len() as i64;
    let dp = exp + 1;
    let mut s = String::from(sign);
    if dp <= 0 {
        s.push_str("0.");
        s.push_str(&"0".repeat((-dp) as usize));
        s.push_str(&digits);
    } else if dp >= nd {
        s.push_str(&digits);
        s.push_str(&"0".repeat((dp - nd) as usize));
    } else {
        s.push_str(&digits[..dp as usize]);
        s.push('.');
        s.push_str(&digits[dp as usize..]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_workflow::ast::{MatrixRow, Pos};

    #[test]
    fn stable_matrix_string() {
        let cases: &[(&str, bool, bool)] = &[
            ("linux", false, true),
            ("x64", false, true),
            ("22.04", false, true),
            ("22.04-arm", false, true),
            ("20.10", false, false), // GitHub prints 20.1
            ("1.2.3", false, true),
            ("10.15.7", false, true),
            ("1_000", false, true),
            ("22", false, true),
            ("-1", false, true),
            ("1.10", false, false),
            ("1e3", false, false),
            ("0x10", false, false),
            ("0o17", false, false),
            (".5", false, false),
            ("+1", false, false),
            ("010", false, false),
            (".inf", false, false),
            (".NaN", false, false),
            ("20.10", true, true),
            ("0x18", false, false),
            ("null", false, false),
            ("NULL", false, false),
            ("yes", false, true),
            ("off", false, true),
            ("true", false, true),
            ("True", false, false),
            ("FALSE", false, false),
            ("True", true, true),
            ("~", false, false),
            ("", false, false),
            ("${{ inputs.os }}", true, false),
        ];
        for (v, tag, want) in cases {
            assert_eq!(is_stable_matrix_string(v, *tag), *want, "{v:?} tag={tag}");
        }
    }

    #[test]
    fn needs_one_matrix_name() {
        let row = |vs: &[&str]| MatrixRow {
            name: None,
            values: vs
                .iter()
                .map(|v| RawYamlValue::String {
                    value: v.to_string(),
                    string_tag: false,
                    pos: Pos::default(),
                    str: None,
                })
                .collect(),
            expression: None,
        };
        let mut m = Matrix { rows: Some(Default::default()), ..Default::default() };
        m.rows.as_mut().unwrap().insert("os".to_string(), row(&["a", "b"]));
        m.rows.as_mut().unwrap().insert("arch".to_string(), row(&["x"]));
        let cases: &[(&str, &[&str])] = &[
            ("${{ matrix.os }}-latest", &["a-latest", "b-latest"]),
            ("${{matrix.OS}}-${{ matrix.os }}", &["a-a", "b-b"]),
            ("${{ matrix.os }}-${{ matrix.arch }}", &[]),
            ("${{ matrix.os }}-${{ github.ref }}", &[]),
            ("${{ matrix['os'] }}-latest", &[]),
            ("${{ matrix.os }-latest", &[]),
            ("${{ matrix.nothing }}-latest", &[]),
            ("-latest", &[]),
        ];
        for (label, want) in cases {
            let have: Vec<String> =
                concatenated_matrix_labels(&Str { value: label.to_string(), ..Default::default() }, &m)
                    .into_iter()
                    .map(|l| l.label.value)
                    .collect();
            assert_eq!(have, *want, "{label:?}");
        }
    }
}
