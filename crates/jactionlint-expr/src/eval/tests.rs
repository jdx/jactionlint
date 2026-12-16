//! The tests of eval_test.go.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn arr(items: Vec<Value>) -> Value {
    Value::array(items)
}

fn s(v: &str) -> Value {
    Value::from(v)
}

fn n(v: f64) -> Value {
    Value::Number(v)
}

pub(super) fn test_env() -> Env {
    let mut contexts = BTreeMap::new();
    contexts.insert(
        "github".to_string(),
        obj(vec![
            ("event_name", s("push")),
            ("ref", s("refs/heads/Main")),
            ("actor", s("Octocat")),
            (
                "event",
                obj(vec![
                    (
                        "commits",
                        arr(vec![
                            obj(vec![("message", s("first")), ("id", s("a1"))]),
                            obj(vec![("message", s("second")), ("id", s("b2"))]),
                            obj(vec![("id", s("c3"))]),
                        ]),
                    ),
                    ("labels", obj(vec![("b", s("bug")), ("a", s("area"))])),
                ]),
            ),
        ]),
    );
    contexts.insert("env".to_string(), obj(vec![("MODE", s("fast")), ("EMPTY", s(""))]));
    contexts.insert(
        "matrix".to_string(),
        obj(vec![
            ("os", s("ubuntu")),
            ("node", n(20.0)),
            ("cfg", obj(vec![("go", s("1.23"))])),
            ("list", arr(vec![s("x"), s("y"), n(3.0)])),
        ]),
    );
    contexts.insert(
        "needs".to_string(),
        obj(vec![(
            "build",
            obj(vec![
                ("result", s("success")),
                ("outputs", obj(vec![("matrix", s(r#"{"include":[{"os":"linux"}]}"#))])),
            ]),
        )]),
    );
    Env { contexts, ..Env::default() }
}

#[test]
fn eval() {
    let t = Value::Bool(true);
    let f = Value::Bool(false);
    let cases: Vec<(&str, Value)> = vec![
        // literals
        ("true", t.clone()),
        ("false", f.clone()),
        ("null", Value::Null),
        ("711", n(711.0)),
        ("-9.2", n(-9.2)),
        ("0xff", n(255.0)),
        ("1.5e2", n(150.0)),
        ("'it''s'", s("it's")),
        ("'Mona the Octocat'", s("Mona the Octocat")),
        // contexts and access, case-insensitive
        ("github.event_name", s("push")),
        ("GITHUB.EVENT_NAME", s("push")),
        ("github['event_name']", s("push")),
        ("github.nothing", Value::Null),
        ("nothing.at.all", Value::Null),
        ("matrix.cfg.go", s("1.23")),
        ("matrix.list[1]", s("y")),
        ("matrix.list[5]", Value::Null),
        ("matrix.list['1']", s("y")),
        ("env.mode", s("fast")),
        // filters
        ("github.event.commits.*.message", arr(vec![s("first"), s("second")])),
        ("github.event.labels.*", arr(vec![s("area"), s("bug")])),
        ("join(github.event.commits.*.message, '+')", s("first+second")),
        // ! && ||
        ("!true", f.clone()),
        ("!''", t.clone()),
        ("!'x'", f.clone()),
        ("!null", t.clone()),
        ("!0", t.clone()),
        ("!1", f.clone()),
        ("1 && 'a'", s("a")),
        ("0 && 'a'", n(0.0)),
        ("'' || 'b'", s("b")),
        ("'x' || 'b'", s("x")),
        ("null || false", f.clone()),
        // comparison and coercion
        ("1 == 1", t.clone()),
        ("'ABC' == 'abc'", t.clone()),
        ("'abc' != 'abd'", t.clone()),
        ("null == 0", t.clone()),
        ("null == ''", t.clone()),
        ("true == 1", t.clone()),
        ("false == ''", t.clone()),
        ("'1' == 1", t.clone()),
        ("'abc' == 1", f.clone()),
        ("'' == 0", t.clone()),
        ("' 12 ' == 12", t.clone()),
        ("'0x10' == 16", t.clone()),
        ("matrix.cfg == matrix.cfg", t.clone()),
        ("matrix.cfg == github.event", f.clone()),
        ("matrix.list == matrix.list", t.clone()),
        ("1 < 2", t.clone()),
        ("2 <= 2", t.clone()),
        ("3 > 2", t.clone()),
        ("2 >= 3", f.clone()),
        ("'a' < 'B'", t.clone()),
        ("'abc' < 1", f.clone()),
        ("'abc' >= 1", f.clone()),
        ("null < 1", t.clone()),
        ("matrix.cfg < 1", f.clone()),
        ("'1.0' == 1", t.clone()),
        ("true > false", t.clone()),
        // grouping and precedence
        ("(1 == 2) || (2 == 2)", t.clone()),
        ("1 == 2 || 2 == 2", t.clone()),
        ("true || false && false", t.clone()),
        ("!(1 == 2) && true", t.clone()),
        // functions
        ("contains('Hello world', 'llo')", t.clone()),
        ("contains('Hello world', 'LLO')", t.clone()),
        ("contains('abc', 'z')", f.clone()),
        ("contains(matrix.list, 'y')", t.clone()),
        ("contains(matrix.list, 3)", t.clone()),
        ("contains(matrix.list, 'z')", f.clone()),
        ("contains(github.event, 'x')", f.clone()),
        ("contains(fromJSON('[\"push\",\"pull_request\"]'), github.event_name)", t.clone()),
        ("contains(12345, 34)", t.clone()),
        ("startsWith('Hello world', 'He')", t.clone()),
        ("startsWith('Hello', 'hE')", t.clone()),
        ("startsWith('Hello', 'x')", f.clone()),
        ("endsWith('Hello world', 'ld')", t.clone()),
        ("endsWith(github.ref, 'MAIN')", t.clone()),
        ("format('Hello {0} {1} {2}', 'Mona', 'the', 'Octocat')", s("Hello Mona the Octocat")),
        ("format('{{Hello {0} {1} {2}!}}', 'Mona', 'the', 'Octocat')", s("{Hello Mona the Octocat!}")),
        ("format('{0}{0}', 1.5)", s("1.51.5")),
        ("format('{0}', null)", s("")),
        ("format('{0}', true)", s("true")),
        ("join(matrix.list, ', ')", s("x, y, 3")),
        ("join(matrix.list)", s("x,y,3")),
        ("join('solo', ',')", s("solo")),
        ("toJSON(matrix.list)", s("[\n  \"x\",\n  \"y\",\n  3\n]")),
        ("toJSON('a')", s("\"a\"")),
        ("toJSON(null)", s("null")),
        ("toJSON(matrix.cfg)", s("{\n  \"go\": \"1.23\"\n}")),
        ("fromJSON('{\"a\":[1,2]}').a[1]", n(2.0)),
        ("fromJSON('true')", t.clone()),
        ("fromJSON('\"s\"')", s("s")),
        ("fromJSON('null')", Value::Null),
        ("fromJSON('1.5')", n(1.5)),
        ("fromJSON(needs.build.outputs.matrix).include[0].os", s("linux")),
        ("success()", t.clone()),
        ("always()", t.clone()),
        ("failure()", f.clone()),
        ("cancelled()", f.clone()),
        ("SUCCESS()", t.clone()),
        // interop
        ("matrix.node == 20", t.clone()),
        ("matrix.node == '20'", t.clone()),
        ("format('{0}', matrix.node)", s("20")),
        ("format('{0}', 3.10)", s("3.1")),
        ("format('{0}', 1e21)", s("1E+21")),
        ("format('{0}', 100000)", s("100000")),
    ];
    let env = test_env();
    for (expr, want) in cases {
        let got = env.eval(expr).unwrap_or_else(|e| panic!("{expr}: {e}"));
        assert_eq!(to_json(&got), to_json(&want), "{expr}: got {got:?}");
    }
}

#[test]
fn eval_errors() {
    let cases = [
        ("nope(1)", "unknown function"),
        ("contains('a')", "wrong number of arguments"),
        ("format('{1}', 'a')", "only 1 argument"),
        ("format('{', 'a')", "unterminated"),
        ("format('}', 'a')", "unmatched"),
        ("fromJSON('{bad')", "invalid JSON"),
        ("fromJSON('')", "empty input"),
        ("fromJSON('1 2')", "unexpected data"),
        ("hashFiles('x')", "not available"),
        ("1 +", ""),
        ("github.event_name ==", ""),
        ("success(1)", "wrong number of arguments"),
        ("format('{0}x', 1, 2) )", ""),
        ("format('{abc}', 'a')", "invalid placeholder"),
        ("toJSON()", "wrong number of arguments"),
        ("startsWith('a')", "wrong number of arguments"),
        ("join()", "wrong number of arguments"),
        ("join('a', 'b', 'c')", "wrong number of arguments"),
        ("fromJSON('[1,2')", "invalid JSON"),
        ("contains('a', 'b', 'c')", "wrong number of arguments"),
    ];
    for (expr, msg) in cases {
        match test_env().eval(expr) {
            Err(e) => assert!(e.to_string().contains(msg), "{expr}: err = {e}, want {msg:?}"),
            Ok(v) => panic!("{expr}: got {v:?}, want an error with {msg:?}"),
        }
    }
}

#[test]
fn numbers() {
    let cases: [(&str, f64); 12] = [
        ("", 0.0),
        ("  ", 0.0),
        ("12", 12.0),
        (" 12\n", 12.0),
        ("-3.5", -3.5),
        ("+4", 4.0),
        ("0x1F", 31.0),
        ("0o17", 15.0),
        ("1e3", 1000.0),
        (".5", 0.5),
        ("Infinity", f64::INFINITY),
        ("-Infinity", f64::NEG_INFINITY),
    ];
    for (input, want) in cases {
        assert_eq!(to_number(&s(input)), want, "ToNumber({input:?})");
    }
    for input in ["abc", "1 2", "--1", "0x", "12abc", "1,5", "NaN", "e5", "0x+1", "0x_1"] {
        assert!(to_number(&s(input)).is_nan(), "ToNumber({input:?}) must be NaN");
    }
    assert!(to_number(&arr(vec![])).is_nan() && to_number(&obj(vec![])).is_nan(), "containers are NaN");
    let formats: [(f64, &str); 9] = [
        (0.0, "0"),
        (1.0, "1"),
        (-2.0, "-2"),
        (3.1, "3.1"),
        (0.1, "0.1"),
        (1e21, "1E+21"),
        (1e-7, "1E-07"),
        (123456789.0, "123456789"),
        (f64::INFINITY, "Infinity"),
    ];
    for (f, want) in formats {
        assert_eq!(format_number(f), want, "FormatNumber({f})");
    }
}

#[test]
fn status_functions() {
    let failed = Env { status: Some(Arc::new(|n: &str| n == "failure")), ..Env::default() };
    let cancelled = Env { status: Some(Arc::new(|n: &str| n == "cancelled" || n == "always")), ..Env::default() };
    let te = test_env();
    let cases: [(&Env, &str, bool); 17] = [
        (&te, "", true),
        (&te, "true", true),
        (&te, "${{ false }}", false),
        (&te, "github.event_name == 'push'", true),
        (&te, "${{ github.event_name == 'push' }}", true),
        (&failed, "", false),
        (&failed, "true", false), // implicit success() is false
        (&failed, "failure()", true),
        (&failed, "failure() && true", true),
        (&failed, "${{ always() }}", false),
        (&cancelled, "always()", true),
        (&cancelled, "cancelled()", true),
        (&cancelled, "!cancelled()", false),
        (&cancelled, "github.event_name == 'push'", false),
        (&te, "  ${{ !cancelled() }}  ", true),
        (&te, "prefix ${{ 'x' }}", true), // a string with text around a placeholder is a non-empty string
        (&te, "${{ '' }}", false),
    ];
    for (env, cond, want) in cases {
        assert_eq!(env.condition(cond), Ok(want), "Condition({cond:?})");
    }
}

#[test]
fn interpolate() {
    let e = test_env();
    let cases = [
        ("plain", "plain"),
        ("os: ${{ matrix.os }}", "os: ubuntu"),
        ("${{matrix.os}}-${{ matrix.node }}", "ubuntu-20"),
        ("${{ 'a}}b' }}", "a}}b"),
        ("${{ 'it''s' }}", "it's"),
        ("x${{ null }}y", "xy"),
        ("${{ matrix.cfg }}", "{\n  \"go\": \"1.23\"\n}"),
        ("${{ true }}${{ false }}", "truefalse"),
    ];
    for (input, want) in cases {
        assert_eq!(e.interpolate(input).as_deref(), Ok(want), "Interpolate({input:?})");
    }
    assert!(e.interpolate("${{ matrix.os ").is_err(), "unterminated placeholder must fail");
    let v = e.value_of("${{ fromJSON(needs.build.outputs.matrix) }}").unwrap();
    assert!(matches!(v, Value::Object(_)), "Value = {v:?}");
    assert_eq!(e.value_of("a-${{ matrix.os }}").unwrap().as_str(), Some("a-ubuntu"));
}

#[test]
fn contexts_of_string() {
    let got = string_contexts("${{ github.ref }} ${{ needs.a.outputs.b && matrix.x || github.sha }}").unwrap();
    assert_eq!(got.join(","), "github,needs,matrix");
}

#[test]
fn hash_files() {
    let mut e = test_env();
    e.hash_files = Some(Arc::new(|p: &[String]| Ok(format!("h:{}", p.join(",")))));
    assert_eq!(e.eval("hashFiles('**/go.sum', 'x')").unwrap().as_str(), Some("h:**/go.sum,x"));
}

#[test]
fn refs_and_can_eval() {
    let got =
        refs("${{ secrets.A }} ${{ secrets['b'] && vars.c }} ${{ SECRETS.a }} ${{ secrets[matrix.x] }}", "secrets");
    assert_eq!(got, vec!["a", "b"]);
    let e = test_env();
    assert!(e.can_eval("${{ matrix.os }} ${{ GITHUB.ref }}"));
    assert!(!e.can_eval("${{ steps.x.outputs.y }}"));
    assert!(!e.can_eval("${{ 1 + }}"));
}

/// The cases of testdata/corpus.json of internal/runner/eval (TestCorpus).
#[test]
fn corpus() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../internal/runner/eval/testdata/corpus.json");
    let text = std::fs::read_to_string(path).unwrap();
    let cases = match from_json(&text).unwrap() {
        Value::Array(ref a) => a.clone(),
        v => panic!("{v:?}"),
    };
    assert!(cases.len() >= 40, "corpus too small: {}", cases.len());
    for c in cases.iter() {
        let Value::Object(c) = c else { panic!("{c:?}") };
        let expr = c["expr"].as_str().unwrap();
        let mut env = Env::default();
        if let Some(Value::Object(ctx)) = c.get("context") {
            env.contexts = (**ctx).clone();
        }
        let got = env.eval(expr);
        if c.get("error").is_some_and(truthy) {
            assert!(got.is_err(), "{expr}: want an error, got {got:?}");
            continue;
        }
        let got = got.unwrap_or_else(|e| panic!("{expr}: {e}"));
        let want = c.get("want").cloned().unwrap_or(Value::Null);
        assert_eq!(to_json(&got), to_json(&want), "{expr} ({:?})", c.get("source"));
    }
}

/// FuzzEval with its seeds, and a deterministic stream of random expressions: an expression may fail but never
/// panic or hang.
#[test]
fn fuzz_seeds() {
    let seeds = [
        "1 == 1",
        "github.event.commits.*.message",
        "format('{0}{1}', 1)",
        "fromJSON('{')",
        "a[b[c]]",
        "'",
        "((((1))))",
        "!!!x",
        "contains(a,b)||c&&d",
        "x.*.*.y",
    ];
    let e = test_env();
    let run = |expr: &str| {
        let v = e.eval(expr).unwrap_or(Value::Null);
        let _ = to_string(&v);
        let _ = e.interpolate(expr);
        let _ = e.condition(expr);
    };
    for s in seeds {
        run(s);
    }
    let atoms = [
        "github",
        ".event",
        ".*",
        "[0]",
        "['a']",
        "(",
        ")",
        "!",
        "==",
        "<",
        "&&",
        "||",
        "'x'",
        "1",
        "-2.5e3",
        "null",
        "fromJSON('[1,{}]')",
        "format('{0}{1}', ",
        ",",
        "toJSON(",
        "${{",
        "}}",
        "matrix.list",
        "' '",
        "0x1f",
        "true",
    ];
    let mut seed: u64 = 0x9e3779b97f4a7c15;
    for _ in 0..3000 {
        let mut expr = String::new();
        for _ in 0..(seed % 9 + 1) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            expr.push_str(atoms[(seed % atoms.len() as u64) as usize]);
        }
        run(&expr);
    }
}

#[test]
fn identity_of_arrays() {
    let e = test_env();
    let b = |expr: &str| e.eval(expr).map(|v| truthy(&v)).unwrap();
    // every empty array of v2 that is not nil is one instance; `.*` of an empty array is the nil slice
    assert!(b("fromJSON('[]') == fromJSON('[]')"));
    assert!(b("nothing.* == fromJSON('{}').*"));
    assert!(b("fromJSON('[]').* == fromJSON('[]').*"));
    assert!(!b("fromJSON('[]').* == fromJSON('[]')"));
    assert!(!b("fromJSON('[1]') == fromJSON('[1]')"));
    assert!(!b("fromJSON('{}') == fromJSON('{}')"));
}

/// A value whose levels each hold the level below twice has few containers and an exponential number of paths: the
/// search for a non-finite number visits each container once.
#[test]
fn shared_containers_are_searched_once() {
    let nested = |bottom: Value| {
        let mut v = arr(vec![bottom]);
        for _ in 0..64 {
            v = arr(vec![v.clone(), obj(vec![("a", v.clone()), ("b", v)])]);
        }
        v
    };
    let finite = nested(n(1.0));
    let Value::Array(ref a) = finite else { unreachable!() };
    assert!(!value::has_non_finite(a));
    let nan = nested(n(f64::NAN));
    let Value::Array(ref a) = nan else { unreachable!() };
    assert!(value::has_non_finite(a));
    let mut e = Env::default();
    e.contexts.insert("v".to_string(), nan);
    assert_eq!(to_json(&e.eval("v.*").unwrap()), "null", "a filter with a NaN is null, as in v2");
    e.contexts.insert("v".to_string(), finite);
    assert!(matches!(e.eval("v.*").unwrap(), Value::Array(ref a) if a.len() == 2));
}

#[test]
fn deep_json() {
    // The deepest value of encoding/json, through the evaluator and back. Go's stacks grow; here a thread with a
    // small stack shows that no step (decoding, toJSON, dropping) takes one call per level.
    std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(|| {
            let deep = format!("{}{}", "[".repeat(10000), "]".repeat(10000));
            let v = from_json(&deep).unwrap();
            assert!(matches!(&v, Value::Array(a) if a.len() == 1));
            drop(v);
            let v = Env::default().eval(&format!("fromJSON('{}{}')", "[".repeat(2000), "]".repeat(2000))).unwrap();
            let text = to_json(&v);
            assert!(text.starts_with("[\n  [\n    [\n") && text.ends_with("\n  ]\n]"), "{}", &text[..40]);
            assert_eq!(text.matches('[').count(), 2000);
            assert_eq!(from_json(&text).map(|w| to_json(&w)), Ok(text));
            let too_deep = format!("{}{}", "[".repeat(10001), "]".repeat(10001));
            assert_eq!(from_json(&too_deep).unwrap_err(), "invalid JSON: exceeded max depth");
            let nan = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
            let Value::Array(ref a) = from_json(&nan).unwrap() else { unreachable!() };
            assert!(!value::has_non_finite(a));
        })
        .unwrap()
        .join()
        .unwrap();
}
