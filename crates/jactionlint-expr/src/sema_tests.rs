//! The tests of the semantic checker, ported from expr_sema_test.go.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use ExprType::{Any, Bool, Null, Number, String as Str};

/// The contexts which the Go tests make available by default.
const DEFAULT_CONTEXTS: &[&str] =
    &["github", "job", "jobs", "matrix", "steps", "needs", "env", "inputs", "secrets", "vars", "runner"];

/// Parses the expression as the Go tests do: the input followed by `}}`.
fn parse(input: &str) -> ExprNode {
    match parse_expression(&format!("{input}}}}}")) {
        Ok((node, _)) => node,
        Err(err) => panic!("Parse error: {input}: {err}"),
    }
}

fn props(pairs: &[(&str, ExprType)]) -> BTreeMap<String, ExprType> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// `NewStrictObjectType`
fn strict(pairs: &[(&str, ExprType)]) -> ObjectType {
    ObjectType::new_strict(props(pairs))
}

/// `NewObjectType`
fn loose(pairs: &[(&str, ExprType)]) -> ObjectType {
    ObjectType::new(props(pairs))
}

/// `NewEmptyObjectType`
fn empty() -> ObjectType {
    ObjectType::new_empty()
}

/// `NewEmptyStrictObjectType`
fn empty_strict() -> ObjectType {
    ObjectType::new_empty_strict()
}

/// `NewMapObjectType`
fn map_of(t: ExprType) -> ObjectType {
    ObjectType::new_map(t)
}

fn obj(o: ObjectType) -> ExprType {
    ExprType::Object(o)
}

/// `&ArrayType{Elem: t}`
fn arr(t: ExprType) -> ExprType {
    ExprType::array(t)
}

/// `&ArrayType{t, true}`: an array made by an object filter.
fn deref_arr(t: ExprType) -> ExprType {
    ExprType::Array(ArrayType { elem: Box::new(t), deref: true })
}

/// A function signature with only a name and a return type, as `{Name: name, Ret: ret}` in Go.
fn ret_only(name: &str, ret: ExprType) -> FuncSignature {
    FuncSignature { name: name.to_string(), ret, params: vec![], variable_length_params: false, is_const_func: false }
}

/// A function table whose functions take no parameter and return the types.
fn funcs(entries: &[(&str, ExprType)]) -> FuncTable {
    entries.iter().map(|(n, t)| (n.to_string(), vec![ret_only(n, t.clone())])).collect()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The names of all the special functions (`SpecialFunctionNames`).
fn all_special_funcs() -> Vec<&'static str> {
    special_function_names().iter().map(|(n, _)| *n).collect()
}

/// The table of the special functions is a copy of the one of jactionlint-data, which TestRustData keeps in step
/// with availability.go. A dev-dependency checks it, so that the type checker does not wait for the data to build.
#[test]
fn special_function_names_are_the_ones_of_availability_go() {
    assert_eq!(special_function_names(), jactionlint_data::availability::special_function_names());
}

/// Checks the expression, which must have no error, and returns its type.
fn check_type(c: &mut ExprSemanticsChecker, input: &str) -> ExprType {
    let (ty, errs) = c.check(&parse(input));
    assert!(errs.is_empty(), "semantics check of {input:?} failed: {errs:?}");
    ty
}

/// A case of `TestExprSemanticsCheckOK`.
struct OkCase {
    what: &'static str,
    input: &'static str,
    expected: ExprType,
    funcs: Option<FuncTable>,
    matrix: Option<ObjectType>,
    steps: Option<ObjectType>,
    needs: Option<ObjectType>,
    inputs: Option<ObjectType>,
    secrets: Option<ObjectType>,
    jobs: Option<ObjectType>,
    avail_contexts: Vec<&'static str>,
    avail_sp_funcs: Vec<&'static str>,
    config_vars: Option<Vec<String>>,
    config_secrets: Option<Vec<String>>,
}

fn ok(what: &'static str, input: &'static str, expected: ExprType) -> OkCase {
    OkCase {
        what,
        input,
        expected,
        funcs: None,
        matrix: None,
        steps: None,
        needs: None,
        inputs: None,
        secrets: None,
        jobs: None,
        avail_contexts: vec![],
        avail_sp_funcs: vec![],
        config_vars: None,
        config_secrets: None,
    }
}

impl OkCase {
    fn funcs(mut self, f: FuncTable) -> Self {
        self.funcs = Some(f);
        self
    }
    fn matrix(mut self, t: ObjectType) -> Self {
        self.matrix = Some(t);
        self
    }
    fn steps(mut self, t: ObjectType) -> Self {
        self.steps = Some(t);
        self
    }
    fn needs(mut self, t: ObjectType) -> Self {
        self.needs = Some(t);
        self
    }
    fn inputs(mut self, t: ObjectType) -> Self {
        self.inputs = Some(t);
        self
    }
    fn secrets(mut self, t: ObjectType) -> Self {
        self.secrets = Some(t);
        self
    }
    fn jobs(mut self, t: ObjectType) -> Self {
        self.jobs = Some(t);
        self
    }
    fn avail_contexts(mut self, v: &[&'static str]) -> Self {
        self.avail_contexts = v.to_vec();
        self
    }
    fn avail_sp_funcs(mut self, v: &[&'static str]) -> Self {
        self.avail_sp_funcs = v.to_vec();
        self
    }
    fn config_vars(mut self, v: &[&str]) -> Self {
        self.config_vars = Some(strings(v));
        self
    }
    fn config_secrets(mut self, v: &[&str]) -> Self {
        self.config_secrets = Some(strings(v));
        self
    }
}

fn steps_foo_typed() -> ObjectType {
    strict(&[("foo", obj(strict(&[("outputs", obj(empty())), ("conclusion", Str), ("outcome", Str)])))])
}

fn needs_foo_typed() -> ObjectType {
    strict(&[("foo", obj(strict(&[("outputs", obj(strict(&[("out1", Str), ("out2", Str)]))), ("result", Str)])))])
}

#[test]
fn expr_semantics_check_ok() {
    let test_bar_piyo = || funcs(&[("test", obj(loose(&[("bar", obj(loose(&[("piyo", Bool)])))])))]);
    let mut contains_funcs = funcs(&[("test", arr(obj(loose(&[("x", Number)]))))]);
    contains_funcs.insert("contains".to_string(), builtin_func_signatures()["contains"].clone());
    let coerce_objects = || funcs(&[("foo", obj(strict(&[("foo", Number)]))), ("bar", obj(strict(&[("bar", Bool)])))]);

    let cases = vec![
        ok("null", "null", Null),
        ok("bool", "true", Bool),
        ok("integer", "42", Number),
        ok("float", "-3.14e16", Number),
        ok("string", "'this is string'", Str),
        ok("variable", "github", builtin_global_variable_types()["github"].clone()),
        ok("object property dereference", "test().bar.piyo", Bool).funcs(test_bar_piyo()),
        ok("object property dereference of global variable", "job.container.network", Str),
        ok("job context workflow_repository property", "job.workflow_repository", Str),
        ok("job context workflow_ref property", "job.workflow_ref", Str),
        ok("job context workflow_sha property", "job.workflow_sha", Str),
        ok("job context workflow_file_path property", "job.workflow_file_path", Str),
        ok("object property dereference for any type", "github.event.labels", Any),
        ok("array element dereference", "test().bar.*", deref_arr(Bool))
            .funcs(funcs(&[("test", obj(loose(&[("bar", arr(Bool))])))])),
        ok("filter object property by array element dereference", "test().foo.*.bar.piyo", deref_arr(Str)).funcs(
            funcs(&[("test", obj(loose(&[("foo", arr(obj(loose(&[("bar", obj(loose(&[("piyo", Str)])))]))))])))]),
        ),
        ok("filter strict object property by array element dereference", "test().foo.*.bar.piyo", deref_arr(Str))
            .funcs(funcs(&[(
                "test",
                obj(strict(&[("foo", arr(obj(strict(&[("bar", obj(strict(&[("piyo", Str)])))]))))])),
            )])),
        ok("array element dereference with any type", "github.event.labels.*.name", deref_arr(Any)),
        ok("nested array element dereference", "github.event.issues.*.labels.*.name", deref_arr(Any)),
        ok("array element dereference with object type", "github.*.name", deref_arr(Any)),
        ok("function call", "contains('hello', 'll')", Bool),
        ok("function call overload", "contains(github.event.labels, 'foo')", Bool),
        ok("function call zero arguments", "always()", Bool),
        ok("function call variable length parameters", "format('hello {0} {1}', 42, true)", Str),
        ok("object property index access", "test()['bar']['piyo']", Bool).funcs(test_bar_piyo()),
        ok("object property index access with any type", "github.event['FOOO']", Any),
        ok("array element dereference", "test()[0]", Bool).funcs(funcs(&[("test", arr(Bool))])),
        ok("array element index access with any type fallback", "github.event.labels[0]", Any),
        ok("index access to dereferenced array", "test().foo.*.bar[0]", Str)
            .funcs(funcs(&[("test", obj(loose(&[("foo", arr(obj(loose(&[("bar", Str)]))))])))])),
        ok("coerce array dereference into array at function parameter", "contains(test().*.x, 10)", Bool)
            .funcs(contains_funcs),
        ok("index access to dereferenced array with any type fallback", "github.event.labels.*.name[0]", Any),
        ok("! operator", "!true", Bool),
        ok("! operator with non-bool operand", "!null", Bool),
        ok("< operator", "0 < 1", Bool),
        ok("<= operator", "0 <= 1", Bool),
        ok("> operator", "0 > 1", Bool),
        ok(">= operator", "0 >= 1", Bool),
        ok("== operator", "0 == 1", Bool),
        ok("!= operator", "0 != 1", Bool),
        ok("&& operator", "true && false", Bool),
        ok("|| operator", "true || false", Bool),
        ok("&& operator with non-bool operands", "10 && 'foo'", Str),
        ok("|| operator with non-bool operands", "'foo' || 42", Str),
        ok("coercing two objects on && operator", "foo() && bar()", obj(strict(&[("foo", Number), ("bar", Bool)])))
            .funcs(coerce_objects()),
        ok("coercing two objects on || operator", "foo() || bar()", obj(strict(&[("foo", Number), ("bar", Bool)])))
            .funcs(coerce_objects()),
        ok("== operator with loose equality check", "true == 1.1", Bool),
        ok(
            "arguments of format() is not checked when first argument is not a literal",
            "format(github.action, 1, 2, 3)",
            Str,
        ),
        ok("matrix value with typed matrix values", "matrix.foooo", Str).matrix(strict(&[("foooo", Str)])),
        ok("step output value with typed steps outputs", "steps.foo.outputs", obj(empty())).steps(steps_foo_typed()),
        ok("step conclusion with typed steps outputs", "steps.foo.conclusion", Str).steps(steps_foo_typed()),
        ok("needs context object", "needs", obj(empty_strict())),
        ok("output string in needs context object", "needs.foo.outputs.out1", Str).needs(needs_foo_typed()),
        ok("result in needs context object", "needs.foo.result", Str).needs(needs_foo_typed()),
        ok("number is coerced into string", "startsWith('42foo', 42)", Bool),
        ok("string is coerced into bool", "!'hello'", Bool),
        ok("coerce number into bool", "!42", Bool),
        ok("coerce null into bool", "!null", Bool),
        ok("coerce string into bool", "!'hello'", Bool),
        ok("case insensitive comparison for object property", "test().foo-Bar_PIYO", Null)
            .funcs(funcs(&[("test", obj(loose(&[("foo-bar_piyo", Null)])))])),
        ok("case insensitive comparison for function name", "toJSON(fromjson(toJson(github)))", Str),
        ok("case insensitive comparison for context name", "JOB.CONTAINER.NETWORK", Str),
        ok(
            "format() function arguments validation",
            "format('{0}{0}{0} {1}{2}{1} {1}{2}{1}{2} {0} {1}{1}{1} {2}{2}{2} {0}{0}{0}{0} {0}', 1, 'foo', true)",
            Str,
        ),
        ok("braces not for placeholders in format string of format() call", "format('{0} {} {x} {', 1)", Str),
        ok("map object dereference", "env.FOO", Str),
        ok("map object dreference on array filter", "test().*.foo", deref_arr(Number))
            .funcs(funcs(&[("test", arr(obj(map_of(Number))))])),
        ok("map object dreference on object filter", "test().*.foo", deref_arr(Number))
            .funcs(funcs(&[("test", obj(map_of(obj(map_of(Number)))))])),
        ok("loose object at object filter", "github.event.*.foo", deref_arr(Any)),
        ok("strict object which has at least one object element at object filter", "github.*.foo", deref_arr(Any)),
        ok("map object index access with string literal", "env['FOO']", Str),
        ok("map object index access with dynamic value", "env[github.action]", Str),
        ok("nested object in map object", "job.services.my_service.network", Str),
        ok("narrowed inputs object", "inputs.hello", Number).inputs(strict(&[("hello", Number)])),
        ok("narrowed secrets object", "secrets.token", Str).secrets(strict(&[("token", Str)])),
        ok("default secrets object", "secrets.any_value", Str),
        ok("automatically supplied secret", "secrets.github_token", Str).secrets(strict(&[("foo", Str)])),
        ok("automatically supplied secret", "secrets.ACTIONS_STEP_DEBUG", Str).secrets(strict(&[("foo", Str)])),
        ok("automatically supplied secret", "secrets.ACTIONS_RUNNER_DEBUG", Str).secrets(strict(&[("foo", Str)])),
        ok("jobs object", "jobs.some_job", obj(empty())).jobs(strict(&[("some_job", obj(empty()))])),
        ok("available context", "strategy.fail-fast", Bool).avail_contexts(&["strategy"]),
        ok("available contexts", "strategy.fail-fast", Bool).avail_contexts(&["matrix", "strategy"]),
        ok("special function", "success()", Bool).avail_sp_funcs(&["success"]),
        ok("non-special function", "contains('hello, world', 'o, w')", Bool).avail_sp_funcs(&["always"]),
        ok("case-insensitive special function name", "hashFiles('aaa.txt')", Str).avail_sp_funcs(&["hashfiles"]),
        ok("configuration variable", "vars.SOME_VARIABLE", Str),
        ok("known configuration variable", "vars.SOME_VARIABLE", Str).config_vars(&["SOME_VARIABLE"]),
        ok("configuration variable name is case insensitive", "vars.SOME_VARIABLE", Str)
            .config_vars(&["some_variable"]),
        ok("secret", "secrets.MY_SECRET", Str),
        ok("known secret", "secrets.MY_SECRET", Str).config_secrets(&["MY_SECRET"]),
        ok("secret name is case insensitive", "secrets.MY_SECRET", Str).config_secrets(&["my_secret"]),
        ok("narrow type of && operator by assumed value (#384)", "('foo' && 10) || 20", Number),
        ok("narrow type of || operator by assumed value (#384)", "('foo' || 10) && 20", Number),
        ok("narrow type of nested && operator", "((('foo' && true) || false) && 10) || 20", Number),
        ok("narrow type of nested || operator", "((('foo' || true) && false) || 10) && 20", Number),
        ok("don't narrow type on nested && operator", "('foo' && 10) && 20", Str),
        ok("don't narrow type on nested || operator", "('foo' || 10) || 20", Str),
        ok("narrowed || operator at LHS and && operator at RHS", "('foo' || 10) && (('foo' && 10) || 20)", Number),
        ok("narrowed && operator at LHS and || operator at RHS", "('foo' && 10) || (('foo' || 10) && 20)", Number),
        // The value of ! is a boolean, so the result is a boolean or a number
        ok("not operator negates && operator type narrowing", "!('foo' && 10) && 20", Any),
        ok("not operator negates || operator type narrowing", "!('foo' || 10) || 20", Any),
        ok("double not operators does nothing on type narrowing", "!!('foo' || 10) && 20", Any),
        ok("not operator is boolean whatever its operand is", "!github.event_name && github.event_name != 'x'", Bool),
        ok("escaped braces in format string", "format('hello {{1}} {0}', 42)", Str),
        // First {{ is escaped. {0} is not escaped
        ok("format specifier is escaped", "format('hello {{{0}', 'world')", Str),
        ok(
            "fromJSON with JSON constant value",
            r#"fromJSON('{"foo":true,"bar":["foo", 12.3],"piyo":null}')"#,
            // The element type of bar was merged
            obj(strict(&[("foo", Bool), ("bar", arr(Str)), ("piyo", Null)])),
        ),
        ok("case() with single predicate", "case(true, 'a', 'b')", Any),
        ok("case() with multiple predicates", "case(true, 1, false, 2, 3)", Any),
        ok("case() with number predicate (coerced to bool)", "case(1, 'a', 'b')", Any),
        ok("case() with string predicate (coerced to bool)", "case('yes', 'a', 'b')", Any),
        ok("case() with null predicate (coerced to bool)", "case(null, 'a', 'b')", Any),
        ok("case() case insensitivity", "CASE(true, 1, 2)", Any),
        ok("case() with expression as predicate", "case(startsWith('hello', 'he'), 'yes', 'no')", Any),
        ok("case() with many predicates", "case(false, 'a', false, 'b', false, 'c', true, 'd', 'default')", Any),
    ];

    let all_sp_funcs = all_special_funcs();
    let mut failures = vec![];
    for tc in cases {
        let e = parse(tc.input);

        let mut c = ExprSemanticsChecker::new(false, tc.config_vars, tc.config_secrets);
        c.set_context_availability(DEFAULT_CONTEXTS);
        if let Some(f) = tc.funcs {
            c.set_functions(f);
        }
        if let Some(t) = tc.matrix {
            c.update_matrix(t);
        }
        if let Some(t) = tc.steps {
            c.update_steps(t);
        }
        if let Some(t) = tc.needs {
            c.update_needs(t);
        }
        if let Some(t) = tc.inputs {
            c.update_inputs(t);
        }
        if let Some(t) = tc.secrets {
            c.update_secrets(t);
        }
        if let Some(t) = tc.jobs {
            c.update_jobs(t);
        }
        if !tc.avail_contexts.is_empty() {
            c.set_context_availability(&tc.avail_contexts);
        }
        if !tc.avail_sp_funcs.is_empty() {
            c.set_special_function_availability(&tc.avail_sp_funcs);
        } else {
            c.set_special_function_availability(&all_sp_funcs);
        }

        let (ty, errs) = c.check(&e);
        if !errs.is_empty() {
            failures.push(format!("{}: semantics check of {:?} failed: {errs:?}", tc.what, tc.input));
            continue;
        }
        if ty != tc.expected {
            failures.push(format!(
                "{}: input {:?}\nwanted: {}\nbut got: {}\nwanted: {:?}\nbut got: {:?}",
                tc.what, tc.input, tc.expected, ty, tc.expected, ty
            ));
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n\n"));
}

/// A case of `TestExprSemanticsCheckError`.
struct ErrCase {
    what: &'static str,
    input: &'static str,
    expected: Vec<&'static str>,
    funcs: Option<FuncTable>,
    matrix: Option<ObjectType>,
    steps: Option<ObjectType>,
    needs: Option<ObjectType>,
    avail_ctx: Option<Vec<&'static str>>,
    avail_sp: Option<Vec<&'static str>>,
    config_vars: Option<Vec<String>>,
    config_secrets: Option<Vec<String>>,
}

fn err(what: &'static str, input: &'static str, expected: &[&'static str]) -> ErrCase {
    ErrCase {
        what,
        input,
        expected: expected.to_vec(),
        funcs: None,
        matrix: None,
        steps: None,
        needs: None,
        avail_ctx: None,
        avail_sp: None,
        config_vars: None,
        config_secrets: None,
    }
}

impl ErrCase {
    fn funcs(mut self, f: FuncTable) -> Self {
        self.funcs = Some(f);
        self
    }
    fn matrix(mut self, t: ObjectType) -> Self {
        self.matrix = Some(t);
        self
    }
    fn steps(mut self, t: ObjectType) -> Self {
        self.steps = Some(t);
        self
    }
    fn needs(mut self, t: ObjectType) -> Self {
        self.needs = Some(t);
        self
    }
    fn avail_ctx(mut self, v: &[&'static str]) -> Self {
        self.avail_ctx = Some(v.to_vec());
        self
    }
    fn avail_sp(mut self, v: &[&'static str]) -> Self {
        self.avail_sp = Some(v.to_vec());
        self
    }
    fn config_vars(mut self, v: &[&str]) -> Self {
        self.config_vars = Some(strings(v));
        self
    }
    fn config_secrets(mut self, v: &[&str]) -> Self {
        self.config_secrets = Some(strings(v));
        self
    }
}

fn steps_bar_typed() -> ObjectType {
    strict(&[("bar", obj(strict(&[("outputs", obj(empty())), ("conclusion", Str), ("outcome", Str)])))])
}

#[test]
fn expr_semantics_check_error() {
    let cases = vec![
        err("undefined variable", "fooooo", &["undefined variable \"fooooo\""]),
        err(
            "receiver of object dereference is not an object",
            "true.foo",
            &["receiver of object dereference \"foo\" must be type of object but got \"bool\""],
        ),
        err("strict prop check", "github.foo", &["property \"foo\" is not defined in object type"]),
        err(
            "strict prop check at object property filter for array dereference",
            "test().*.bar",
            &["property \"bar\" is not defined in object type"],
        )
        .funcs(funcs(&[("test", arr(obj(strict(&[("foo", Bool)]))))])),
        err(
            "array element is not object for filtering array dereference",
            "test().*.bar",
            &["property filtered by \"bar\" at object filtering must be type of object but got \"string\""],
        )
        .funcs(funcs(&[("test", arr(Str))])),
        err(
            "receiver of array dereference is not an array",
            "true.*",
            &["receiver of object filtering `.*` must be type of array or object but got \"bool\""],
        ),
        err(
            "receiver of object filter is not an object which has object element",
            "env.*",
            &[
                "elements of object at receiver of object filtering `.*` must be type of object but got \"string\". the type of receiver was \"{string => string}\"",
            ],
        ),
        err(
            "receiver of object filter is an object which has no object element",
            "runner.*",
            &["cannot be filtered by object filtering `.*` since it has no object element"],
        ),
        err(
            "index access to invalid value (number)",
            "true[0]",
            &["index access operand must be type of object or array but got \"bool\""],
        ),
        err(
            "index access to invalid value (string)",
            "true['hello']",
            &["index access operand must be type of object or array but got \"bool\""],
        ),
        err(
            "index access to array with not a number",
            "test()['hi']",
            &["index access of array must be type of number but got \"string\""],
        )
        .funcs(funcs(&[("test", arr(Str))])),
        err(
            "index access to array dereference with not a number",
            "test().*['hi']",
            &["index access of array must be type of number but got \"string\""],
        )
        .funcs(funcs(&[("test", arr(Str))])),
        err(
            "index access to object with not a string",
            "env[0]",
            &["property access of object must be type of string but got \"number\""],
        ),
        err(
            "strict prop check with string literal index access to object",
            "github['fooooo']",
            &["property \"fooooo\" is not defined in object type"],
        ),
        err("undefined function", "foooo()", &["undefined function \"foooo\""]),
        err(
            "wrong number of arguments at function call",
            "contains('foo')",
            &[
                "number of arguments is wrong. function \"contains(string, string) -> bool\" takes 2 parameters but 1 arguments are given",
            ],
        ),
        err(
            "wrong number of arguments at function call for variable length parameters",
            "hashFiles()",
            &[
                "number of arguments is wrong. function \"hashFiles(string...) -> string\" takes at least 1 parameters but 0 arguments are given",
            ],
        ),
        err(
            "wrong type at parameter",
            "startsWith('foo', null)",
            &["2nd argument of function call is not assignable. \"null\" cannot be assigned to \"string\""],
        ),
        err(
            "wrong type at parameter of overloaded function",
            "contains('foo', null)",
            &["2nd argument of function call is not assignable. \"null\" cannot be assigned to \"string\""],
        ),
        err(
            "one finding for a call that fits no overload",
            "contains(true, 'a')",
            &["1st argument of function call is not assignable. \"bool\" cannot be assigned to \"string\""],
        ),
        err(
            "wrong type at rest parameter",
            "hashFiles(null)",
            &["1st argument of function call is not assignable. \"null\" cannot be assigned to \"string\""],
        ),
        err(
            "wrong type at rest parameter part2",
            "hashFiles('foo', null)",
            &["2nd argument of function call is not assignable. \"null\" cannot be assigned to \"string\""],
        ),
        err(
            "less arguments for format() builtin function call",
            "format('format {0} {1}', 'foo')",
            &["format string \"format {0} {1}\" contains placeholder {1} but only 1 arguments are given to format"],
        ),
        err(
            "more arguments for format() builtin function call",
            "format('format {0} {1} {2}', 'foo', 1, true, null)",
            &[
                "format string \"format {0} {1} {2}\" does not contain placeholder {3}. remove argument which is unused in the format string",
            ],
        ),
        err(
            "unused placeholder in format string of format()",
            "format('format {0} {2}', 1, 2, 3)",
            &[
                "format string \"format {0} {2}\" does not contain placeholder {1}. remove argument which is unused in the format string",
            ],
        ),
        err(
            "missing placeholder and less argument at the same time in format string of format()",
            "format('format {0} {2}', 1, 2)",
            &[
                "format string \"format {0} {2}\" does not contain placeholder {1}. remove argument which is unused in the format string",
                "format string \"format {0} {2}\" contains placeholder {2} but only 2 arguments are given to format",
            ],
        ),
        err(
            "zero format arguments for format() call",
            "format('hi')",
            &["takes at least 2 parameters but 1 arguments are given"],
        ),
        err(
            "function name of format() call check is case insensitive",
            "Format('{0}', 1, 2)",
            &[r#"format string "{0}" does not contain placeholder {1}"#],
        ),
        err("format specifier is escaped", "format('hello {{0}}', 'world')", &["does not contain placeholder {0}"]),
        // First {{ is escaped. {{0}} is still escaped
        err(
            "format specifier is still escaped",
            "format('hello {{{{0}}', 'world')",
            &["does not contain placeholder {0}"],
        ),
        err("undefined matrix value", "matrix.bar", &["property \"bar\" is not defined in object type {foo: any}"])
            .matrix(strict(&[("foo", Any)])),
        err(
            "type mismatch in matrix value",
            "startsWith('hello', matrix.foo)",
            &["2nd argument of function call is not assignable. \"null\" cannot be assigned to \"string\""],
        )
        .matrix(strict(&[("foo", Null)])),
        err(
            "matrix value with untyped matrix values",
            "matrix.foooo",
            &["property \"foooo\" is not defined in object type {}"],
        ),
        // The Go test cannot check the whole type because the order of the properties is random there
        err("undefined step id", "steps.foo", &["property \"foo\" is not defined in object type {bar: "])
            .steps(steps_bar_typed()),
        err("invalid property in step object", "steps.bar.foo", &["property \"foo\" is not defined in object type {"])
            .steps(steps_bar_typed()),
        err(
            "step output value without typed steps outputs",
            "steps.foo.outputs",
            &["property \"foo\" is not defined in object type {}"],
        ),
        err("undefined job id in needs context", "needs.bar", &["property \"bar\" is not defined in object type "])
            .needs(needs_foo_typed()),
        err(
            "undefined output in needs context",
            "needs.foo.outputs.out3",
            &["property \"out3\" is not defined in object type "],
        )
        .needs(needs_foo_typed()),
        err("undefined prop in needs context", "needs.foo.bar", &["property \"bar\" is not defined in object type "])
            .needs(needs_foo_typed()),
        err(
            "undefined prop in untyped needs context",
            "needs.foo",
            &["property \"foo\" is not defined in object type "],
        ),
        err("bool literal in upper case", "TRUE", &["undefined variable \"TRUE\""]),
        err("null literal in upper case", "NULL", &["undefined variable \"NULL\""]),
        err(
            "inputs context accepts nothing by default",
            "inputs.hello",
            &["property \"hello\" is not defined in object type {}"],
        ),
        err("available context", "env.FOO", &["context \"env\" is not allowed here. available context is \"github\""])
            .avail_ctx(&["github"]),
        err(
            "available contexts",
            "github.event.labels",
            &["context \"github\" is not allowed here. available contexts are \"env\", \"matrix\""],
        )
        .avail_ctx(&["env", "matrix"]),
        err("no available context", "github", &["context \"github\" is not allowed here. no context is available"])
            .avail_ctx(&[]),
        err(
            "no special function allowed",
            "success()",
            &["calling function \"success\" is not allowed here. \"success\" is only available in "],
        )
        .avail_sp(&[]),
        err(
            "special function",
            "always()",
            &["calling function \"always\" is not allowed here. \"always\" is only available in "],
        )
        .avail_sp(&["fail", "success"]),
        err(
            "case-insensitive special function name",
            "hashFiles('aaa.txt')",
            &["calling function \"hashFiles\" is not allowed here. \"hashFiles\" is only available in "],
        )
        .avail_sp(&["fail"]),
        err(
            "no configuration variable is allowed",
            "vars.UNKNOWN_VARIABLE",
            &["no configuration variable is allowed since the variables list is empty"],
        )
        .config_vars(&[]),
        err(
            "unknown configuration variable",
            "vars.UNKNOWN_VARIABLE",
            &["undefined configuration variable \"unknown_variable\"."],
        )
        .config_vars(&["FOO_BAR"]),
        err(
            "config variable naming convention",
            "vars.FOO-BAR",
            &["configuration variable name \"foo-bar\" can only contain alphabets, decimal numbers, and '_'."],
        ),
        err(
            "config variable name cannot start with GITHUB_",
            "vars.GITHUB_FOOOOOOOO",
            &["must not start with the GITHUB_ prefix"],
        ),
        err(
            "no secret is allowed",
            "secrets.UNKNOWN_SECRET",
            &["no secret is allowed since the secrets list is empty"],
        )
        .config_secrets(&[]),
        err("unknown secret", "secrets.UNKNOWN_SECRET", &["undefined secret \"unknown_secret\"."])
            .config_secrets(&["MY_SECRET"]),
        err(
            "broken JSON value at fromJSON argument",
            r#"fromJSON('{"foo": true')"#,
            &["broken JSON string is passed to fromJSON() at offset 12"],
        ),
        err(
            "invalid JSON escape before a character of more than one byte",
            r#"fromJSON('"a\é"') || fromJSON('"a\日b"') || fromJSON('"a\qb"')"#,
            &[
                r#"broken JSON string is passed to fromJSON() at offset 4: invalid escape sequence "\\\xc3" in string"#,
                r#"broken JSON string is passed to fromJSON() at offset 4: invalid escape sequence "\\\xe6" in string"#,
                "broken JSON string is passed to fromJSON() at offset 4: invalid escape sequence `\\q` in string",
            ],
        ),
        err(
            "case() with too few arguments",
            "case() || case(true) || case(true, 'a')",
            &[
                "at least 3 parameters but 0 arguments are given",
                "at least 3 parameters but 1 arguments are given",
                "at least 3 parameters but 2 arguments are given",
            ],
        ),
        err(
            "case() with even number of arguments",
            "case(true, 'a', false, 'b') || case(true, 'a', false, 'b', true, 'c')",
            &[
                "case() requires an odd number of arguments (pred/value pairs + default) but got 4",
                "case() requires an odd number of arguments (pred/value pairs + default) but got 6",
            ],
        ),
    ];

    let all_sp = all_special_funcs();
    let mut failures = vec![];
    for tc in cases {
        let e = parse(tc.input);

        let mut c = ExprSemanticsChecker::new(false, tc.config_vars, tc.config_secrets);
        if let Some(f) = tc.funcs {
            c.set_functions(f); // Set functions for testing
        }
        if let Some(t) = tc.matrix {
            c.update_matrix(t);
        }
        if let Some(t) = tc.steps {
            c.update_steps(t);
        }
        if let Some(t) = tc.needs {
            c.update_needs(t);
        }
        match &tc.avail_ctx {
            Some(v) => c.set_context_availability(v),
            None => c.set_context_availability(DEFAULT_CONTEXTS),
        }
        match &tc.avail_sp {
            Some(v) => c.set_special_function_availability(v),
            None => c.set_special_function_availability(&all_sp),
        }

        let (_, errs) = c.check(&e);
        let msgs: Vec<String> = errs.iter().map(ToString::to_string).collect();
        if msgs.len() != tc.expected.len() {
            failures.push(format!(
                "{}: semantics check should report {} errors but got {} errors: {msgs:?}",
                tc.what,
                tc.expected.len(),
                msgs.len()
            ));
            continue;
        }
        // Go only checks that each error matches some expected message. Each expected message is matched once
        // here, so that a duplicated error cannot hide a missing one.
        let mut unused: Vec<&str> = tc.expected.to_vec();
        for msg in &msgs {
            match unused.iter().position(|want| msg.contains(want)) {
                Some(i) => {
                    unused.remove(i);
                }
                None => {
                    failures.push(format!(
                        "{}: error {msg:?} did not match any unmatched expected error messages {unused:?}",
                        tc.what
                    ));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Go sets the table of contexts of the checker (`c.vars = ...`) to contexts named after their types. The Rust
/// checker has no such setter, so the operands are properties of the `matrix` context with the same types, and
/// `null` is the literal as in Go. The messages are the same since they show the types of the operands.
#[test]
fn expr_compare_operands_check() {
    // Matrix of operator -> lhs type -> rhs type -> result
    // Result `true` means the comparison is allowed. `false` means the comparison causes an error.
    type Row = (&'static str, &'static [(&'static str, bool)]);
    let matrix: &[(&str, &[Row])] = &[
        (
            "==",
            &[
                (
                    "number",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", true),
                        ("null", true),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "string",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", true),
                        ("null", true),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "bool",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", true),
                        ("null", true),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "null",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", true),
                        ("null", true),
                        ("object", true),
                        ("array", true),
                    ],
                ),
                (
                    "object",
                    &[
                        ("any", true),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", true),
                        ("object", true),
                        ("array", false),
                    ],
                ),
                (
                    "array",
                    &[
                        ("any", true),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", true),
                        ("object", false),
                        ("array", true),
                        ("array_2d", false),
                    ],
                ),
                (
                    "array_2d",
                    &[
                        ("any", true),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", true),
                        ("object", false),
                        ("array", false),
                        ("array_2d", true),
                    ],
                ),
                (
                    "any",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", true),
                        ("null", true),
                        ("object", true),
                        ("array", true),
                    ],
                ),
            ],
        ),
        (
            "<",
            &[
                (
                    "number",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "string",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "bool",
                    &[
                        ("any", false),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "null",
                    &[
                        ("any", false),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "any",
                    &[
                        ("any", true),
                        ("number", true),
                        ("string", true),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "object",
                    &[
                        ("any", false),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                    ],
                ),
                (
                    "array",
                    &[
                        ("any", false),
                        ("number", false),
                        ("string", false),
                        ("bool", false),
                        ("null", false),
                        ("object", false),
                        ("array", false),
                        ("array_2d", false),
                    ],
                ),
            ],
        ),
    ];

    let vars = strict(&[
        ("number", Number),
        ("string", Str),
        ("bool", Bool),
        ("object", obj(empty())),
        ("array", arr(Number)),
        ("array_2d", arr(arr(Number))),
        ("any", Any),
    ]);
    let operand = |n: &str| if n == "null" { n.to_string() } else { format!("matrix.{n}") };
    let to_type = |n: &str| match n {
        "array" => "array<number>".to_string(),
        "array_2d" => "array<array<number>>".to_string(),
        _ => n.to_string(),
    };

    let mut count = 0;
    let mut failures = vec![];
    for (op, expr) in matrix {
        for (lhs, rest) in *expr {
            for (rhs, ok) in *rest {
                count += 1;
                let name = format!("{lhs} {op} {rhs}");
                let input = format!("{} {op} {}", operand(lhs), operand(rhs));
                let e = parse(&input);

                let mut c = ExprSemanticsChecker::new(false, None, None);
                c.update_matrix(vars.clone());
                c.set_context_availability(&["matrix"]);

                let (ty, errs) = c.check(&e);
                if *ok {
                    if !errs.is_empty() {
                        failures.push(format!("{name}: semantics check failed: {errs:?}"));
                    } else if ty != Bool {
                        failures.push(format!("{name}: wanted bool type but have {:?}", ty.to_string()));
                    }
                } else if errs.len() != 1 {
                    failures.push(format!("{name}: more than one error occurred {errs:?}"));
                } else {
                    let msg = errs[0].to_string();
                    let want = format!(
                        "{:?} value cannot be compared to {:?} value with {op:?} operator",
                        to_type(lhs),
                        to_type(rhs)
                    );
                    if !msg.contains(&want) {
                        failures
                            .push(format!("{name}: error message {msg:?} doesn't contain expected message {want:?}"));
                    }
                }
            }
        }
    }
    assert_eq!(count, 108);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn expr_builtin_function_signatures() {
    for (name, sigs) in builtin_func_signatures() {
        assert!(!sigs.is_empty(), "overload candidates of {name:?} should not be empty");
        assert!(
            name.chars().all(char::is_lowercase),
            "name of function must be in lower case to check in case insensitive: {name:?}"
        );
        for (i, sig) in sigs.iter().enumerate() {
            assert_eq!(
                *name,
                sig.name.to_lowercase(),
                "name of {}th overload is different from its key: name={:?} vs key={name:?}",
                i + 1,
                sig.name
            );
            assert!(
                !(sig.variable_length_params && sig.params.is_empty()),
                "number of arguments of {}th overload of {name:?} must not be empty because VariableLengthParams is set to true",
                i + 1
            );
        }
    }
}

/// Go checks that the table of contexts is copied by the first update and not by the next one, which are internals.
/// The observable intent: the update is seen by the checker, the built-in table and other checkers do not change,
/// and a second update works.
#[test]
fn expr_semantics_checker_update_matrix() {
    let builtin = builtin_global_variable_types()["matrix"].clone();
    let mut c = ExprSemanticsChecker::new(false, None, None);
    c.set_context_availability(&["matrix"]);
    let ty = empty();
    c.update_matrix(ty.clone());
    assert_eq!(check_type(&mut c, "matrix"), obj(ty.clone()), "matrix was not updated");
    assert_eq!(builtin_global_variable_types()["matrix"], builtin, "global matrix was changed");
    c.update_matrix(ty.clone());
    assert_eq!(check_type(&mut c, "matrix"), obj(ty), "matrix was not updated again");
    let ty = strict(&[("foo", Str)]);
    c.update_matrix(ty.clone());
    assert_eq!(check_type(&mut c, "matrix"), obj(ty), "second update was not applied");

    assert_eq!(builtin_global_variable_types()["matrix"], builtin, "global matrix was changed");
    let mut fresh = ExprSemanticsChecker::new(false, None, None);
    fresh.set_context_availability(&["matrix"]);
    assert_eq!(check_type(&mut fresh, "matrix"), builtin, "matrix of another checker was changed");
}

/// See `expr_semantics_checker_update_matrix`.
#[test]
fn expr_semantics_checker_update_steps() {
    let builtin = builtin_global_variable_types()["steps"].clone();
    let mut c = ExprSemanticsChecker::new(false, None, None);
    c.set_context_availability(&["steps"]);
    let ty = empty();
    c.update_steps(ty.clone());
    assert_eq!(check_type(&mut c, "steps"), obj(ty.clone()), "steps was not updated");
    assert_eq!(builtin_global_variable_types()["steps"], builtin, "global steps was changed");
    c.update_steps(ty.clone());
    assert_eq!(check_type(&mut c, "steps"), obj(ty), "steps was not updated again");
    let ty = strict(&[("foo", obj(empty()))]);
    c.update_steps(ty.clone());
    assert_eq!(check_type(&mut c, "steps"), obj(ty), "second update was not applied");

    assert_eq!(builtin_global_variable_types()["steps"], builtin, "global steps was changed");
    let mut fresh = ExprSemanticsChecker::new(false, None, None);
    fresh.set_context_availability(&["steps"]);
    assert_eq!(check_type(&mut fresh, "steps"), builtin, "steps of another checker was changed");
}

/// The properties of `github.event` in the built-in table.
fn builtin_github_event_props() -> &'static BTreeMap<String, ExprType> {
    let github = builtin_global_variable_types()["github"].as_object().expect("github is an object");
    &github.props["event"].as_object().expect("github.event is an object").props
}

#[test]
fn expr_sematincs_checker_update_dispatch_inputs_var_type() {
    let ty = strict(&[("foo", Null)]);
    let mut c = ExprSemanticsChecker::new(false, None, None);
    c.update_dispatch_inputs(ty);
    c.set_context_availability(&["github"]);
    let ExprType::Object(o) = check_type(&mut c, "github.event.inputs") else {
        panic!("github.event.inputs is not an object");
    };
    assert!(o.props.contains_key("foo"), "Local github.event.inputs is not updated {o:?}");
    assert!(o.is_strict(), "Local github.event.inputs is not strict");
    for (n, ty) in &o.props {
        assert_eq!(*ty, Str, "Type of {n:?} input is not string: {ty}");
    }

    // Check global value is not polluted
    assert!(!builtin_github_event_props().contains_key("inputs"), "Global github.event.inputs exists");
}

/// Go checks that the github context is copied once per checker, along the path to github.event.inputs, and not
/// again by the next update, which are internals. The observable intent: the updates are applied to the checker
/// only, and a second update works.
#[test]
fn expr_semantics_checker_update_dispatch_inputs_copies_github_once() {
    let global = builtin_global_variable_types()["github"].clone();
    let mut c = ExprSemanticsChecker::new(false, None, None);
    c.set_context_availability(&["github"]);
    c.update_dispatch_inputs(strict(&[("a", Str)]));
    let first = check_type(&mut c, "github");
    assert_ne!(first, global, "github context was not updated");
    assert_eq!(builtin_global_variable_types()["github"], global, "global github context was changed");

    c.update_dispatch_inputs(strict(&[("b", Str)]));
    let ExprType::Object(inputs) = check_type(&mut c, "github.event.inputs") else {
        panic!("github.event.inputs is not an object");
    };
    assert!(inputs.props.contains_key("b"), "second update was not applied");
    assert!(!builtin_github_event_props().contains_key("inputs"), "global github.event.inputs was set");

    let mut fresh = ExprSemanticsChecker::new(false, None, None);
    fresh.set_context_availability(&["github"]);
    assert_eq!(check_type(&mut fresh, "github"), global, "github context of another checker was changed");
}

#[test]
fn expr_semantics_checker_update_inputs_multiple_times() {
    let tests = [
        (strict(&[("foo", Str)]), strict(&[("bar", Number)]), strict(&[("foo", Str), ("bar", Number)])),
        (strict(&[("foo", Str)]), strict(&[("foo", Str)]), strict(&[("foo", Str)])),
        (strict(&[("foo", Bool)]), strict(&[("foo", Number)]), strict(&[("foo", Any)])),
    ];

    for (first, second, want) in tests {
        let name = format!("{first} then {second}");
        let mut c = ExprSemanticsChecker::new(false, None, None);
        c.update_inputs(first);
        c.update_dispatch_inputs(second);
        c.set_context_availability(&["inputs"]);
        let have = check_type(&mut c, "inputs");
        assert_eq!(have, obj(want), "{name}");
    }
}

fn object_properties_are_in_lower_case(ty: &ExprType, errs: &mut Vec<String>) {
    match ty {
        ExprType::Object(o) => {
            for (n, ty) in &o.props {
                if n.chars().any(|r| r.is_ascii_uppercase()) {
                    errs.push(format!(
                        "Property of object must not contain uppercase character because comparison is case insensitive but got {n:?}"
                    ));
                }
                object_properties_are_in_lower_case(ty, errs);
            }
        }
        ExprType::Array(a) => object_properties_are_in_lower_case(&a.elem, errs),
        _ => {}
    }
}

#[test]
fn builtin_global_variable_types_validation() {
    let mut errs = vec![];
    for (ctx, ty) in builtin_global_variable_types() {
        if ctx.chars().any(|r| r.is_ascii_uppercase()) {
            errs.push(format!(
                "Context name must not contain uppercase character because comparison is case insensitive but got {ctx:?}"
            ));
        }
        object_properties_are_in_lower_case(ty, &mut errs);
    }
    assert!(errs.is_empty(), "{}", errs.join("\n"));
}

#[test]
fn parse_format_specifiers() {
    let tests: &[(&str, &str, &[i64])] = &[
        ("empty input", "", &[]),
        ("no specifier", "hello, world!", &[]),
        ("single specifier", "Hello{0}specifier", &[0]),
        ("multiple specifiers", "{0} {1}{2}x{3}_{4}!", &[0, 1, 2, 3, 4]),
        ("many specifiers", "{0}{1}{2}{3}{4}{5}{6}{7}{8}{9}{10}!", &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
        ("unordered", "{2}foo{4} {0}{3}", &[2, 4, 0, 3]),
        ("uncontiguous", "{0} {2}foo{42} {1}", &[0, 2, 42, 1]),
        ("unclosed", "{12foo", &[]),
        ("missing closing brace", "{0", &[]),
        ("not digit", "{hello}", &[]),
        ("space in digits", "{1 2}", &[]),
        ("empty", "{}", &[]),
        ("opening brace only", "{", &[]),
        ("specifier inside specifier", "{1{0}2}", &[0]),
        ("escaped single", "{{0}}", &[]),
        ("complicated escaped format", "{{hello{{0}{{{{1}world}}", &[]),
        ("placeholders inside escape", "{{{0} {1} {2}}}", &[0, 1, 2]),
        ("no extra brace", "{0}", &[0]),
        ("closing brace 1", "{0}}", &[]),
        ("closing brace 2", "{0}}}", &[0]),
        ("closing brace 3", "{0}}}}", &[]),
        ("closing brace 4", "{0}}}}}", &[0]),
        ("closing brace 1 with trailing character", "{0}}x", &[]),
        ("closing brace 2 with trailing character", "{0}}}x", &[0]),
        ("closing brace 3 with trailing character", "{0}}}}x", &[]),
        ("closing brace 4 with trailing character", "{0}}}}}x", &[0]),
        ("opening brace 1", "{{0}", &[]),
        ("opening brace 2", "{{{0}", &[0]),
        ("opening brace 3", "{{{{0}", &[]),
        ("opening brace 4", "{{{{{0}", &[0]),
        ("opening brace after escaped closing brace", "{1}}{2}", &[2]),
        ("escaped opening brace after escaped closing brace", "{1}}{{2}", &[]),
        ("escaped opening brace after closing brace", "{1}{{2}", &[1]),
        ("kuma-", "{\u{30fb}{\u{1d25}}\u{30fb}}", &[]),
        ("multi byte", "\u{3042}{0}\u{3044}{1}\u{3046}{2}\u{3048}{3}\u{304a}", &[0, 1, 2, 3]),
        (
            "emoji",
            "\u{1f436}{0}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f466}\u{200d}\u{1f466}{1}\u{1f1fa}\u{1f1f8}{2}\u{1f426}\u{200d}\u{1f525}",
            &[0, 1, 2],
        ),
    ];

    for (what, input, want) in tests {
        let want: BTreeSet<i64> = want.iter().copied().collect();
        let have = super::sema::parse_format_func_specifiers(input);
        assert_eq!(have, want, "{what}: {input:?}");
    }
}

#[test]
fn expr_is_constant() {
    let tests = [
        ("true", true),
        ("42", true),
        ("3.14", true),
        ("null", true),
        ("'hello'", true),
        ("foo", false),
        ("foo.bar", false),
        ("foo.*", false),
        ("foo[0]", false),
        ("!true", true),
        ("!null", true),
        ("!foo", false),
        ("1 == 2", true),
        ("'foo' != 'bar'", true),
        ("foo == 2", false),
        ("1 == foo", false),
        ("true && 42 || 13", true),
        ("foo && 42 || 13", false),
        ("true && foo || 13", false),
        ("true && 42 || foo", false),
        ("true && ('foo' == 'bar') && null", true),
        ("false || (3.14 != null) || !null", true),
        ("startsWith('foo', 'f')", true),
        ("startsWith(foo, 'f')", false),
        ("format('{0}{1}', 1.0, true)", true),
        ("format('{0}{1}', startsWith('foo', 'f'), 1.0 == !null)", true),
        ("toJSON(true)", true),
        ("toJSON(foo)", false),
        ("success()", false),
        ("failure()", false),
        ("hashFiles('foo', 'bar')", false),
        ("contains(fromJSON('[\"foo\"]'), 'foo')", false),
        ("unknownFunc(1, 2, 3)", false),
    ];

    for (input, is_const) in tests {
        let e = parse(input);
        let c = ExprSemanticsChecker::new(false, None, None);
        assert_eq!(c.is_constant(&e), is_const, "wanted {is_const} for input {input:?}");
    }
}

/// Without `set_context_availability`, and with an empty slice (what `WorkflowKeyAvailability` returns for a key
/// without contexts), every context is rejected.
#[test]
fn context_availability_defaults_to_none() {
    for (name, set) in [("not called", false), ("empty slice", true)] {
        let e = parse("github.event_name");
        let mut c = ExprSemanticsChecker::new(false, None, None);
        if set {
            c.set_context_availability::<&str>(&[]);
        }
        let (_, errs) = c.check(&e);
        assert!(
            errs.len() == 1 && errs[0].message.contains("no context is available here"),
            "{name}: want one error saying no context is available, have {errs:?}"
        );
    }
}

/// A JSON value nested as deep as fromJSON accepts is checked, and its type reported, without exhausting a
/// small thread stack: the type of what is nested deeper than [`MAX_JSON_TYPE_DEPTH`] is any.
#[test]
fn deep_from_json_is_checked_on_a_small_stack() {
    let depth = 10000;
    let input = format!("startsWith(fromJSON('{}1{}'), 'a')", "[".repeat(depth), "]".repeat(depth));
    let errs = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let mut c = ExprSemanticsChecker::new(false, None, None);
            let (_, errs) = c.check(&parse(&input));
            errs.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        })
        .unwrap()
        .join()
        .expect("checking the deep JSON value did not finish");
    let levels = crate::json::MAX_JSON_TYPE_DEPTH + 1;
    let want = format!("{}any{}", "array<".repeat(levels), ">".repeat(levels));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains(&want), "{}", errs[0]);
}
