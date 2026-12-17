//! The tests of rule_obfuscation_test.go.

use jactionlint_expr::{ExprLexer, ExprNode, ExprParser};

use super::*;
use crate::rules::triggers_test::{config, lint};

fn parse(expr: &str) -> ExprNode {
    let src = format!("{expr}}}}}");
    ExprParser::new().parse(&mut ExprLexer::new(&src)).unwrap()
}

#[test]
fn obfuscated_uses_path_cases() {
    // clean: "" is not obfuscated, "!" is obfuscated without a plain form
    let tests = [
        ("actions/checkout@v4", ""),
        ("actions/checkout/sub@v4", ""),
        ("actions/checkout/sub/@v4", ""),
        ("actions/checkout/./sub@v4", "actions/checkout/sub"),
        ("actions/checkout/a//b@v4", "actions/checkout/a/b"),
        ("actions/checkout/a/../b@v4", "actions/checkout/b"),
        ("actions/checkout/../b@v4", "!"),
        ("actions/checkout/a/./../b/.@v4", "actions/checkout/b"),
        ("./", ""),
        ("./.github/actions/x", ""),
        ("./.github/actions/x/", ""),
        ("./.github/./actions/x", "./.github/actions/x"),
        ("./a/../b", "./b"),
        ("./a//b", "./a/b"),
        ("./../other-checkout/x", ""),
        ("./../../x", ""),
        ("./a/../../x", "./../x"),
        ("$/x/./y", "$/x/y"),
        ("docker://alpine:3", ""),
        ("actions/${{ matrix.x }}/./y@v4", ""),
        ("actions//checkout@v4", ""), // invalid: reported by the action rule
    ];
    for (uses, want) in tests {
        let got = obfuscated_uses_path(uses);
        match want {
            "" => assert!(got.is_none(), "{uses}: unexpectedly obfuscated: {got:?}"),
            "!" => assert!(matches!(&got, Some((_, c)) if c.is_empty()), "{uses}: {got:?}"),
            w => assert_eq!(got.map(|(_, c)| c), Some(w.to_string()), "{uses}"),
        }
    }
}

/// `TestObfuscationUsesFix`: the fixes are unsafe, so the safe mode applies none; the unsafe mode fixes both paths and
/// the result is not reported.
#[test]
fn uses_fix() {
    use jactionlint_fix::engine::{FixMode, apply_fixes};
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/a/../b@v4\n      - uses: \"./.github/./actions/x\"\n";
    let cfg = || Some(config("rules:\n  obfuscation: warn\n"));
    let errs = lint(&[&FACTORY], cfg(), src);
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(errs.iter().all(|e| e.fix.as_ref().is_some_and(|f| f.unsafe_)));
    assert_eq!(apply_fixes(src.as_bytes(), &errs, FixMode::Safe), (src.as_bytes().to_vec(), 0), "the fix is unsafe");
    let (out, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
    let got = String::from_utf8(out).unwrap();
    let want = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/b@v4\n      - uses: \"./.github/actions/x\"\n";
    assert_eq!((n, got.as_str()), (2, want));
    let rest = lint(&[&FACTORY], cfg(), &got);
    assert!(rest.is_empty(), "still reported: {rest:?}");
    assert_eq!(
        errs[0].message,
        "path of \"actions/checkout/a/../b@v4\" has redundant or empty segments (\"//\", \".\" or \"..\"). write it as \"actions/checkout/b@v4\""
    );
}

#[test]
fn uses_without_plain_form() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/../b@v4\n";
    let errs = lint(&[&FACTORY], Some(config("rules:\n  obfuscation: warn\n")), src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].fix.is_none());
    assert_eq!(errs[0].no_fix.as_ref().map(|n| n.code), Some(NoFixCode::NeedsJudgment));
}

#[test]
fn format_of_literals_cases() {
    let tests = [
        ("format('{0}/{1}', 'a', 'b')", Some("a/b")),
        ("format('{1}{0}', 'a', 'b')", Some("ba")),
        ("format('{{0}} {0}', 1)", Some("{0} 1")),
        ("format('{0} {1} {2}', true, null, 'x')", Some("true  x")),
        ("format('plain')", Some("plain")),
        ("format('{0}', github.sha)", None),
        ("format('{2}', 'a')", None),
        ("format('{0', 'a')", None),
        ("format('}', 'a')", None),
        ("format('{0}', 1.5)", None),
    ];
    for (expr, want) in tests {
        let ExprNode::FuncCall { args, .. } = parse(expr) else { panic!("{expr}") };
        assert_eq!(format_of_literals(&args).as_deref(), want, "{expr}");
    }
}

// TestObfuscationOfExpressions on the function the expression rule calls, with the key of the env of a job.
#[test]
fn obfuscation_of_expressions() {
    let tests = [
        ("format('{0}', 'a')", 1),
        ("'literal'", 1),
        // the only way to write the characters that start an expression
        ("'${{'", 0),
        ("'${{ github.sha }}'", 0),
        ("format('{0}{1}', '$', '{{ github.sha }}')", 0),
        ("format('${{{{ {0} }}}}', 'github.sha')", 0),
        ("'x' && '${{'", 0),
        ("toJSON('${{ a }}')", 0),
        ("'$'", 0),
        ("'${'", 0),
        // the value of a constant decides, not the strings that are written in it
        ("true && '$'", 0),
        ("true && '${'", 0),
        ("'x' && '$'", 0),
        ("'' || '$'", 0),
        ("1 == 1 && '$'", 0),
        ("format('{0}{1}', format('{0}', '$'), '{{ a }}')", 0),
        ("format('{0}', true && '$')", 0),
        ("true && format('{0}{1}', '$', '{')", 0),
        ("join(fromJSON('[\"$\"]'))", 0),
        ("'$' && 'x'", 1),
        ("false && '${{'", 1),
        ("'a' || '$'", 1),
        ("1 == 1 && 'x'", 1),
        ("'$x'", 1),
        ("'{{'", 1),
        ("format('{0}', '$a')", 1),
        // a constant part is replaced by a literal inside the expression, where the characters are harmless
        ("github.x || toJSON('${{')", 1),
        ("1 == 1", 1),
        ("fromJSON(toJSON('[1]'))", 1),
        ("fromJSON(toJSON(github.event))", 0),
        ("vars[github.job]", 1),
        ("vars[format('X_{0}', github.job)]", 1),
        ("github['sha']", 0),
        ("github.event.commits[0]", 0),
        ("format('{0}', github.sha)", 0),
        ("github.sha", 0),
        // a constant part of an expression that is not constant as a whole
        ("fromJSON(format('{{\"group\":{0},\"labels\":{1}}}', toJSON(vars.GROUP), toJSON('ubuntu-24.04')))", 1),
        ("github.x || 'true' && 'false'", 1),
        ("github.ref == 'refs/heads/main' && startsWith('release/1', 'release/')", 1),
        ("vars.A || !true", 1),
        ("toJSON('a') == toJSON('b') && github.x", 1),
        ("fromJSON(toJSON('[1]')) && github.x", 1),
        ("github.ref == 'refs/heads/main' && 'a' || 'b'", 0),
        ("github.x || 'fallback'", 0),
        ("fromJSON('[\"a\",\"b\"]')", 0),
        ("fromJSON(vars.MATRIX || '[\"a\"]')", 0),
        ("toJSON(github.event)", 0),
        ("contains(github.ref, 'x') || contains(fromJSON('[\"a\"]'), 'a')", 0),
    ];
    for (expr, want) in tests {
        let got = expression_findings(&parse(expr), "jobs.<job_id>.env");
        assert_eq!(got.len(), want, "{expr}: {got:?}");
    }
}

// TestObfuscationLeavesConstantIfToConstantCondition, on the function the expression rule calls.
#[test]
fn leaves_constant_if_to_constant_condition() {
    let key = "jobs.<job_id>.steps.if";
    assert!(expression_findings(&parse("format('{0}', 'a')"), key).is_empty());
    // a constant part of a condition that is not constant as a whole is not reported by constant-condition
    for (cond, want) in [
        ("'shadow' == 'execute' && github.event_name == 'push'", 1),
        ("'shadow' == 'execute' && github.event_name != 'x'", 1),
        ("github.event_name == 'push' || 'a' == 'b'", 1),
        ("github.event_name == 'push' && !cancelled()", 0),
        ("github.ref_name == 'main'", 0),
    ] {
        let got = expression_findings(&parse(cond), key);
        assert_eq!(got.len(), want, "{cond}: {got:?}");
    }
}

#[test]
fn positions_and_messages() {
    let got = expression_findings(&parse("github.x || toJSON('a')"), "jobs.<job_id>.env");
    assert_eq!(
        got,
        vec![(
            1,
            13,
            "this part of the expression has a constant result, so it can be replaced by its value. write the value itself"
                .to_string()
        )]
    );
    let got = expression_findings(&parse("format('{0}', 'a')"), "jobs.<job_id>.env");
    assert_eq!(
        got,
        vec![(
            1,
            1,
            "format() is called with literal arguments only so its result is the constant \"a\". write the string itself"
                .to_string()
        )]
    );
}

// TestObfuscationOfNestedFormatIsBounded: each format('{0}{0}', ...) doubles its argument, so the values of nested
// calls are not computed past a size. Without a bound the value would be 16 MiB.
#[test]
fn nested_format_is_bounded() {
    let mut expr = "'x'".to_string();
    for _ in 0..24 {
        expr = format!("format('{{0}}{{0}}', {expr})");
    }
    let e = parse(&expr);
    assert!(constant_values(&e).is_none());
    assert!(!constant_opens_expression(&e));
}

// A format which repeats a long literal is not computed past MAX_CONSTANT_TEXT, where v2 builds the whole result:
// 60,000 placeholders and an argument of 60,000 bytes would make 3.6 GB, then copy it into the message.
#[test]
fn literal_format_is_bounded() {
    let call = |n: usize, arg: &str| format!("format('{}', '{arg}')", "{0}".repeat(n));
    let long = "a".repeat(60_000);
    let ExprNode::FuncCall { args, .. } = parse(&call(60_000, &long)) else { panic!() };
    assert_eq!(format_of_literals(&args), None);
    // The expression is still constant, and reported without its value
    let got = expression_findings(&parse(&call(60_000, &long)), "jobs.<job_id>.env");
    assert_eq!(
        got.iter().map(|(_, _, m)| m.as_str()).collect::<Vec<_>>(),
        ["the expression is constant so it can be replaced by its value. write the value itself"]
    );
    // Up to the limit the result is computed
    let ExprNode::FuncCall { args, .. } = parse(&call(2, &"a".repeat(MAX_CONSTANT_TEXT / 2))) else { panic!() };
    assert_eq!(format_of_literals(&args).map(|s| s.len()), Some(MAX_CONSTANT_TEXT));
    let ExprNode::FuncCall { args, .. } = parse(&call(3, &"a".repeat(MAX_CONSTANT_TEXT / 2))) else { panic!() };
    assert_eq!(format_of_literals(&args), None);
}
