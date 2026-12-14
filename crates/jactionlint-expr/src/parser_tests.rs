//! Ports of expr_parser_test.go.

use super::parser::Parser;
use super::*;

/// A token for the expected trees, whose tokens are not compared.
fn t() -> Token {
    Token { kind: TokenKind::Unknown, value: String::new(), offset: 0, line: 0, column: 0 }
}

fn null() -> ExprNode {
    ExprNode::Null { tok: t() }
}
fn boolean(value: bool) -> ExprNode {
    ExprNode::Bool { value, tok: t() }
}
fn int(value: i64) -> ExprNode {
    ExprNode::Int { value, tok: t() }
}
fn float(value: f64) -> ExprNode {
    ExprNode::Float { value, tok: t() }
}
fn string(value: &str) -> ExprNode {
    ExprNode::String { value: value.to_string(), tok: t() }
}
fn var(name: &str) -> ExprNode {
    ExprNode::Variable { name: name.to_string(), tok: t() }
}
fn call(callee: &str, args: Vec<ExprNode>) -> ExprNode {
    ExprNode::FuncCall { callee: callee.to_string(), args, tok: t() }
}
fn index(operand: ExprNode, index: ExprNode) -> ExprNode {
    ExprNode::IndexAccess { operand: Box::new(operand), index: Box::new(index) }
}
fn deref(receiver: ExprNode, property: &str) -> ExprNode {
    ExprNode::ObjectDeref { receiver: Box::new(receiver), property: property.to_string() }
}
fn array(receiver: ExprNode) -> ExprNode {
    ExprNode::ArrayDeref { receiver: Box::new(receiver) }
}
fn not(operand: ExprNode) -> ExprNode {
    ExprNode::NotOp { operand: Box::new(operand), tok: t() }
}
fn compare(kind: CompareOpKind, left: ExprNode, right: ExprNode) -> ExprNode {
    ExprNode::CompareOp { kind, left: Box::new(left), right: Box::new(right) }
}
fn logical(kind: LogicalOpKind, left: ExprNode, right: ExprNode) -> ExprNode {
    ExprNode::LogicalOp { kind, left: Box::new(left), right: Box::new(right) }
}

/// Compares two syntax trees ignoring their tokens, as cmpopts.IgnoreUnexported does in the Go tests.
fn same_tree(a: &ExprNode, b: &ExprNode) -> bool {
    use ExprNode as N;
    match (a, b) {
        (N::Variable { name: x, .. }, N::Variable { name: y, .. }) => x == y,
        (N::Null { .. }, N::Null { .. }) => true,
        (N::Bool { value: x, .. }, N::Bool { value: y, .. }) => x == y,
        (N::Int { value: x, .. }, N::Int { value: y, .. }) => x == y,
        (N::Float { value: x, .. }, N::Float { value: y, .. }) => x == y,
        (N::String { value: x, .. }, N::String { value: y, .. }) => x == y,
        (N::ObjectDeref { receiver: r1, property: p1 }, N::ObjectDeref { receiver: r2, property: p2 }) => {
            p1 == p2 && same_tree(r1, r2)
        }
        (N::ArrayDeref { receiver: r1 }, N::ArrayDeref { receiver: r2 }) => same_tree(r1, r2),
        (N::IndexAccess { operand: o1, index: i1 }, N::IndexAccess { operand: o2, index: i2 }) => {
            same_tree(o1, o2) && same_tree(i1, i2)
        }
        (N::NotOp { operand: o1, .. }, N::NotOp { operand: o2, .. }) => same_tree(o1, o2),
        (N::CompareOp { kind: k1, left: l1, right: r1 }, N::CompareOp { kind: k2, left: l2, right: r2 }) => {
            k1 == k2 && same_tree(l1, l2) && same_tree(r1, r2)
        }
        (N::LogicalOp { kind: k1, left: l1, right: r1 }, N::LogicalOp { kind: k2, left: l2, right: r2 }) => {
            k1 == k2 && same_tree(l1, l2) && same_tree(r1, r2)
        }
        (N::FuncCall { callee: c1, args: a1, .. }, N::FuncCall { callee: c2, args: a2, .. }) => {
            c1 == c2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| same_tree(x, y))
        }
        _ => false,
    }
}

fn parse(src: &str) -> Result<ExprNode, ExprError> {
    ExprParser::new().parse(&mut ExprLexer::new(src))
}

#[test]
fn test_parse_expression_syntax_ok() {
    use CompareOpKind as C;
    use LogicalOpKind as L;

    let cases: Vec<(&str, &str, ExprNode)> = vec![
        // simple expressions
        ("null literal", "null", null()),
        ("boolean literal true", "true", boolean(true)),
        ("boolean literal false", "false", boolean(false)),
        ("integer literal", "711", int(711)),
        ("negative integer literal", "-10", int(-10)),
        ("zero integer literal", "0", int(0)),
        ("hex integer literal", "0x1f", int(0x1f)),
        ("negative hex integer literal", "-0xaf", int(-0xaf)),
        ("hex integer zero", "0x0", int(0x0)),
        ("float literal", "1234.567", float(1234.567)),
        ("float literal smaller than 1", "0.567", float(0.567)),
        ("float literal zero", "0.0", float(0.0)),
        ("negative float literal", "-1234.567", float(-1234.567)),
        ("float literal with exponent part", "12e3", float(12e3)),
        ("float literal with negative exponent part", "-99e-1", float(-99e-1)),
        ("float literal with fraction and exponent part", "1.2e3", float(1.2e3)),
        ("float literal with fraction and negative exponent part", "-0.123e-12", float(-0.123e-12)),
        ("float zero value with exponent part", "0e3", float(0e3)),
        ("string literal", "'hello, world'", string("hello, world")),
        ("empty string literal", "''", string("")),
        ("string literal with escapes", "'''hello''world'''", string("'hello'world'")),
        ("string literal with non-ascii chars", "'こんにちは＼(^o^)／世界😊'", string("こんにちは＼(^o^)／世界😊")),
        ("variable", "github", var("github")),
        ("variable with uppercase name", "GITHUB", var("github")),
        ("func call", "success()", call("success", vec![])),
        ("func call with 1 argument", "fromJSON(object)", call("fromJSON", vec![var("object")])),
        (
            "func call with multiple arguments",
            "contains('hello, world', 'o, w')",
            call("contains", vec![string("hello, world"), string("o, w")]),
        ),
        ("index access", "obj['key']", index(var("obj"), string("key"))),
        ("index access with variable", "obj[a.b]", index(var("obj"), deref(var("a"), "b"))),
        ("< operator", "0 < 1", compare(C::Less, int(0), int(1))),
        ("! operator", "!true", not(boolean(true))),
        ("! operator twice", "!!true", not(not(boolean(true)))),
        ("<= operator", "0 <= 1", compare(C::LessEq, int(0), int(1))),
        ("> operator", "0 > 1", compare(C::Greater, int(0), int(1))),
        (">= operator", "0 >= 1", compare(C::GreaterEq, int(0), int(1))),
        ("== operator", "0 == 1", compare(C::Eq, int(0), int(1))),
        ("!= operator", "0 != 1", compare(C::NotEq, int(0), int(1))),
        ("&& operator", "true && false", logical(L::And, boolean(true), boolean(false))),
        ("|| operator", "true || false", logical(L::Or, boolean(true), boolean(false))),
        ("nested value", "(42)", int(42)),
        ("very nested value", "((((((((((((((((((42))))))))))))))))))", int(42)),
        ("object property dereference", "a.b", deref(var("a"), "b")),
        ("object property dereference with uppercase name", "github.EVENT", deref(var("github"), "event")),
        ("nested object property dereference", "a.b.c.d", deref(deref(deref(var("a"), "b"), "c"), "d")),
        ("property includes uppercase character", "a.doSomething", deref(var("a"), "dosomething")),
        ("property includes -", "a.foo-bar", deref(var("a"), "foo-bar")),
        ("array element dereference", "a.*", array(var("a"))),
        ("nested array element dereference", "a.*.*.*", array(array(array(var("a"))))),
        // compound expressions
        (
            "logical expressions",
            "0 == 0.1 && a < b || x >= !y && true != false",
            logical(
                L::Or,
                logical(L::And, compare(C::Eq, int(0), float(0.1)), compare(C::Less, var("a"), var("b"))),
                logical(
                    L::And,
                    compare(C::GreaterEq, var("x"), not(var("y"))),
                    compare(C::NotEq, boolean(true), boolean(false)),
                ),
            ),
        ),
        (
            "logical expressions with nested expressions",
            "(0 == 0.1) && (a < b || x >= !y) && (true != false)",
            logical(
                L::And,
                compare(C::Eq, int(0), float(0.1)),
                logical(
                    L::And,
                    logical(
                        L::Or,
                        compare(C::Less, var("a"), var("b")),
                        compare(C::GreaterEq, var("x"), not(var("y"))),
                    ),
                    compare(C::NotEq, boolean(true), boolean(false)),
                ),
            ),
        ),
        (
            "logical expressions with more nested expressions",
            "((0 == 0.1) && (a < b || x >= !y)) && (true != false)",
            logical(
                L::And,
                logical(
                    L::And,
                    compare(C::Eq, int(0), float(0.1)),
                    logical(
                        L::Or,
                        compare(C::Less, var("a"), var("b")),
                        compare(C::GreaterEq, var("x"), not(var("y"))),
                    ),
                ),
                compare(C::NotEq, boolean(true), boolean(false)),
            ),
        ),
        (
            "nested function calls",
            "!contains(some.value, 'foo') && endsWith(join(x.*.y, ', '), 'bar')",
            logical(
                L::And,
                not(call("contains", vec![deref(var("some"), "value"), string("foo")])),
                call("endsWith", vec![call("join", vec![deref(array(var("x")), "y"), string(", ")]), string("bar")]),
            ),
        ),
        (
            "nested function calls with nested expressions",
            "!((contains((some.value), ('foo'))) && (endsWith((join((x.*.y), (', '))), ('bar'))))",
            not(logical(
                L::And,
                call("contains", vec![deref(var("some"), "value"), string("foo")]),
                call("endsWith", vec![call("join", vec![deref(array(var("x")), "y"), string(", ")]), string("bar")]),
            )),
        ),
        (
            "nested dereferences",
            "contains(github.event['issue'].labels.*.name, 'bug')",
            call(
                "contains",
                vec![
                    deref(array(deref(index(deref(var("github"), "event"), string("issue")), "labels")), "name"),
                    string("bug"),
                ],
            ),
        ),
        (
            "nested dereferences with nested expressions",
            "(((((github.event)['issue']).labels).*).name)",
            deref(array(deref(index(deref(var("github"), "event"), string("issue")), "labels")), "name"),
        ),
    ];

    for (what, input, expected) in &cases {
        let n = match parse(&format!("{input}}}}}")) {
            Ok(n) => n,
            Err(e) => panic!("{what}: Parse error: {e}"),
        };
        assert!(same_tree(expected, &n), "{what}: wanted:\n{expected:#?}\n\nbut got:\n{n:#?}");
    }
}

#[test]
fn test_parse_expression_syntax_error() {
    let cases: &[(&str, &str, &str)] = &[
        ("remaining inputs", "42 foo bar", "2 remaining token(s) in the input: \"IDENT\", \"IDENT\""),
        ("missing operand in || operator", "true ||", "unexpected end of input"),
        ("missing operand in && operator", "true &&", "unexpected end of input"),
        ("missing operand in < operator", "0 <", "unexpected end of input"),
        ("missing operand in <= operator", "0 <=", "unexpected end of input"),
        ("missing operand in > operator", "0 >", "unexpected end of input"),
        ("missing operand in >= operator", "0 >=", "unexpected end of input"),
        ("missing operand in == operator", "0 ==", "unexpected end of input"),
        ("missing operand in != operator", "0 !=", "unexpected end of input"),
        ("missing operand after ! operator", "!", "unexpected end of input"),
        ("missing operand after . operator", "foo.", "unexpected end of input"),
        ("ident must come after .", "foo.42", "unexpected token \"INTEGER\" while parsing object property dereference"),
        ("broken index access part1", "foo[0", "unexpected end of input"),
        ("broken index access part2", "foo[", "unexpected end of input"),
        (
            "unexpected closing at index access",
            "foo[0)",
            "unexpected token \")\" while parsing closing bracket ']' for index access",
        ),
        (
            "starting with invalid token",
            "[",
            "unexpected token \"[\" while parsing variable access, function call, null, bool, int, float or string",
        ),
        ("missing closing ) for nested expression", "(a", "unexpected end of input"),
        ("invalid token at closing nested expression", "(a]", "unexpected token \"]\" while parsing closing ')'"),
        ("unexpected end of input while function call part1", "foo(", "unexpected end of input"),
        ("unexpected end of input while function call part2", "foo(0", "unexpected end of input"),
        ("unexpected end of input while function call part3", "foo(0,", "unexpected end of input"),
        ("unexpected end of input while function call part4", "foo(0, a", "unexpected end of input"),
        (
            "unexpected closing at function call",
            "foo(0]",
            "unexpected token \"]\" while parsing arguments of function call",
        ),
        ("error while parsing nested expression", "([", "unexpected token \"[\""),
        ("empty expression", "", "unexpected end of input while parsing"),
    ];

    for &(what, input, expected) in cases {
        let Err(err) = parse(&format!("{input}}}}}")) else {
            panic!("{what}: Parse error did not occur: {input}");
        };
        let msg = err.to_string();
        assert!(msg.contains(expected), "{what}: error message {msg:?} does not contain expected string {expected:?}");
    }
}

#[test]
fn test_parse_expression_number_literals_error() {
    type ParseFn = fn(&mut Parser) -> Option<ExprNode>;
    let cases: &[(&str, TokenKind, ParseFn)] = &[
        ("integer literal", TokenKind::Int, |p| p.parse_int()),
        ("float literal", TokenKind::Float, |p| p.parse_float()),
    ];

    for &(what, kind, parse) in cases {
        // This depends on the internal structure of the parser. It is necessary because parsing an int/float
        // token never fails. To check the error handling, an invalid token is injected.
        let mut lexer = ExprLexer::new("}}");
        let cur = Token { kind, value: "abc".to_string(), offset: 0, line: 0, column: 0 };
        let mut p = Parser { cur, lexer: &mut lexer, err: None, depth: 0 };
        parse(&mut p);
        let Some(err) = &p.err else {
            panic!("{what}: Parse error did not occur: abc");
        };
        let want = format!("parsing invalid {what}");
        let msg = err.to_string();
        assert!(msg.contains(&want), "{what}: error message {msg:?} does not contain {want:?}");
    }
}

#[test]
fn test_parse_expression_large_integer_literals() {
    // A number literal is "any number format supported by JSON" and is evaluated as a float64, so an integer
    // literal is not limited to what fits in an int. Whether such a literal is represented as Int or Float
    // depends on its size, so assert the value, not the node type.
    let cases: &[(&str, &str, f64)] = &[
        ("max int32", "2147483647", 2147483647.0),
        ("one past max int32", "2147483648", 2147483648.0),
        ("one below min int32", "-2147483649", -2147483649.0),
        ("max uint32", "4294967295", 4294967295.0),
        ("hex above max int32", "0xffffffff", 0xffffffffu32 as f64),
        ("milliseconds since the epoch", "1700000000000", 1700000000000.0),
        ("max safe integer in JSON", "9007199254740991", 9007199254740991.0),
        ("one past max int64", "9223372036854775808", 9223372036854775808.0),
    ];

    for &(what, input, want) in cases {
        let n = match parse(&format!("{input}}}}}")) {
            Ok(n) => n,
            Err(e) => panic!("{what}: {e}"),
        };
        let have = match n {
            ExprNode::Int { value, .. } => value as f64,
            ExprNode::Float { value, .. } => value,
            n => panic!("{what}: wanted a number literal node but have {n:?}"),
        };
        assert_eq!(have, want, "{what}");
    }
}

#[test]
fn test_parse_expression_token_position() {
    let cases: &[(&str, &str, usize)] = &[
        ("null", "null", 0),
        ("bool literal", "true", 0),
        ("variable", "foo", 0),
        ("function call", "foo(1, 2, 3)", 0),
        ("nested expression", "(42)", 1),
        ("int", "-10", 0),
        ("float", "-1.0e3", 0),
        ("object property dereference", "github.issue.label.name", 0),
        ("array element dereference", "labels.*", 0),
        ("index access", "arr[idx]", 0),
        ("! op", "!true", 0),
        ("< op", "0 < 1", 0),
        ("<= op", "0 <= 1", 0),
        ("> op", "0 > 1", 0),
        ("== op", "0 == 1", 0),
        ("!= op", "0 != 1", 0),
        ("&& op", "true && false", 0),
        ("|| op", "true || false", 0),
    ];

    for &(what, input, offset) in cases {
        // Add 2 spaces so the start position of the token must be offset 2
        let e = match parse(&format!("  {input}}}}}")) {
            Ok(e) => e,
            Err(err) => panic!("{what}: Parse error: {err}"),
        };

        let offset = offset + "  ".len();

        let got = e.token();
        // Offset is 0-based
        assert_eq!(got.offset, offset, "{what}: offset of token of parsed node: {got}");
        // Line is 1-based
        assert_eq!(got.line, 1, "{what}: line of token of parsed node: {got}");
        // Column is 1-based
        assert_eq!(got.column, offset + 1, "{what}: column of token of parsed node: {got}");
    }
}

/// The Go test parses `.}}`, then reports another error with the same parser and checks that `Err` still returns
/// the first one. The Rust `ExprParser` keeps no state between parses: the state is in the internal `Parser`, so
/// this sets up a `Parser` whose first error is the one of parsing `.}}` and reports more errors on it.
#[test]
fn test_parse_return_first_error_on_multiple_errors() {
    let want = parse(".}}").expect_err("error did not occur");

    let mut lexer = ExprLexer::new(".}}");
    let cur = lexer.next_token();
    let mut p = Parser { cur, lexer: &mut lexer, err: Some(want.clone()), depth: 0 };
    p.error("foo".to_string());
    p.parse_int(); // fails on the '.' token
    let have = p.take_err();
    assert_eq!(have.as_ref(), Some(&want), "first error {want} was expected but got {have:?}");
}

/// Each way of nesting is limited by one counter: deeper input is an error, not a stack overflow. The test runs on a
/// thread with the default stack of a spawned thread (2 MiB), smaller than the one of the main thread, and also checks
/// and drops the deepest tree the parser accepts. In a debug build 256 levels of parentheses overflowed this stack,
/// which is why the limit is 128.
#[test]
fn deep_nesting_is_an_error() {
    type Shape = (&'static str, fn(usize) -> String);
    let shapes: Vec<Shape> = vec![
        ("not", |n| format!("{}true }}}}", "!".repeat(n))),
        ("parens", |n| format!("{}true{} }}}}", "(".repeat(n), ")".repeat(n))),
        ("or", |n| format!("{}true }}}}", "true || ".repeat(n))),
        ("and", |n| format!("{}true }}}}", "true && ".repeat(n))),
        ("compare", |n| format!("{}1 }}}}", "1 == ".repeat(n))),
        ("call", |n| format!("{}1{} }}}}", "toJSON(".repeat(n), ")".repeat(n))),
        ("index", |n| format!("{}0{} }}}}", "github[".repeat(n), "]".repeat(n))),
        ("mixed", |n| format!("{}true{} }}}}", "!(".repeat(n), ")".repeat(n))),
        ("property chain", |n| format!("github{} }}}}", ".a".repeat(n))),
        ("index chain", |n| format!("github{} }}}}", "[0]".repeat(n))),
        ("deref chain", |n| format!("github{} }}}}", ".*".repeat(n))),
        ("chain in index", |n| format!("{}0{} }}}}", "github.a.a.a[".repeat(n), "]".repeat(n))),
    ];
    std::thread::Builder::new()
        .spawn(move || {
            for (name, make) in &shapes {
                let deep = make(MAX_NESTING * 4);
                let err = parse_expression(&deep).expect_err(name);
                assert_eq!(err.id, "expression-syntax", "{name}");
                assert!(err.message.contains("nested too deeply"), "{name}: {}", err.message);

                // The deepest accepted input: the levels each shape takes per repetition differ, so find it by search
                let (mut lo, mut hi) = (0, MAX_NESTING * 4);
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    if parse_expression(&make(mid)).is_ok() { lo = mid } else { hi = mid }
                }
                // A repetition of a shape takes up to five levels (`github.a.a.a[`)
                assert!(lo >= MAX_NESTING / 8, "{name} accepts only {lo} levels");
                let (node, _) = parse_expression(&make(lo)).unwrap();
                let mut checker = crate::ExprSemanticsChecker::new(true, None, None);
                checker.set_context_availability(&["github"]);
                let _ = checker.check(&node);
                drop(node);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
