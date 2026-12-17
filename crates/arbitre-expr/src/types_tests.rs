//! The tests of expr_type_test.go.

use std::collections::BTreeMap;

use super::json::{JsonResult, type_of_json};
use super::*;

fn props(ps: Vec<(&str, ExprType)>) -> BTreeMap<String, ExprType> {
    ps.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// `NewObjectType`
fn loose(ps: Vec<(&str, ExprType)>) -> ExprType {
    ExprType::Object(ObjectType::new(props(ps)))
}

/// `NewStrictObjectType`
fn strict(ps: Vec<(&str, ExprType)>) -> ExprType {
    ExprType::Object(ObjectType::new_strict(props(ps)))
}

/// `NewMapObjectType`
fn map(t: ExprType) -> ExprType {
    ExprType::Object(ObjectType::new_map(t))
}

/// `NewEmptyObjectType`
fn empty() -> ExprType {
    ExprType::Object(ObjectType::new_empty())
}

/// `NewEmptyStrictObjectType`
fn empty_strict() -> ExprType {
    ExprType::Object(ObjectType::new_empty_strict())
}

/// `&ArrayType{Elem: t}`
fn arr(t: ExprType) -> ExprType {
    ExprType::array(t)
}

/// `&ArrayType{t, deref}`
fn arr_d(t: ExprType, deref: bool) -> ExprType {
    ExprType::Array(ArrayType { elem: Box::new(t), deref })
}

use ExprType::{Any, Bool, Null, Number, String as Str};

#[test]
fn expr_new_map_object_type() {
    let o = ObjectType::new_map(Str);
    assert!(o.props.is_empty(), "props should be nil but {:?}", o.props);
    assert_eq!(o.mapped.as_deref(), Some(&Str), "mapped type is not string: {:?}", o.mapped);
    assert!(!o.is_strict(), "map object is not strict object but got {o:?}");
}

#[test]
fn expr_object_type_set_strict() {
    let mut o = ObjectType::new_empty();
    assert!(!o.is_strict() && o.is_loose(), "should be loose");
    o.set_strict();
    assert!(o.is_strict() && !o.is_loose(), "should be strict");
    o.set_loose();
    assert!(!o.is_strict() && o.is_loose(), "should be loose");
}

#[test]
fn expr_assignable_simple() {
    let cases =
        vec![Any, Null, Number, Bool, Str, loose(vec![("n", Number)]), strict(vec![("b", Bool)]), map(Null), arr(Str)];

    for ty in cases {
        assert!(ty.assignable(&ty), "{ty} is not self-assignable");
        if !matches!(ty, Null | Any) {
            assert!(!Null.assignable(&ty), "{ty} is assignable to null");
        }
        assert!(Any.assignable(&ty), "{ty} is not assignable to any");
    }
}

#[test]
fn expr_assignable_object() {
    // (from, to, no)
    let cases = vec![
        (map(Number), map(Str), false),
        (empty(), map(Str), false),
        (map(Str), empty(), false),
        (strict(vec![("a", Number), ("b", Str)]), map(Str), false),
        (strict(vec![("a", Null)]), map(Str), true),
        (map(Number), strict(vec![("a", Any), ("b", Str)]), false),
        (map(Number), strict(vec![("a", Null), ("b", Str)]), true),
        (strict(vec![("a", Number)]), strict(vec![("a", Str)]), false),
        (strict(vec![("a", Str)]), strict(vec![("b", Str)]), true),
        (strict(vec![("a", Null)]), strict(vec![("a", Str)]), true),
    ];

    for (from, to, no) in cases {
        let (l, r) = (to.to_string(), from.to_string());
        let not = if no { " not" } else { "" };
        assert_ne!(to.assignable(&from), no, "{l} := {r}: {r} should{not} be assignable to {l}");
    }
}

#[test]
fn expr_equal_types() {
    struct Case {
        what: &'static str,
        ty: ExprType,
        neq: Option<ExprType>,
        eq: Option<ExprType>,
    }
    let c = |what, ty, neq, eq| Case { what, ty, neq, eq };

    let cases = vec![
        c("null", Null, Some(Str), None),
        c("number", Number, Some(Str), None),
        c("bool", Bool, Some(Str), None),
        c("string", Str, Some(Bool), None),
        c("object", empty(), Some(arr(Any)), None),
        c("strict props object", empty_strict(), Some(arr(Any)), None),
        c("nested object", loose(vec![("foo", loose(vec![("bar", Str)]))]), Some(arr(Any)), None),
        c("nested strict props object", strict(vec![("foo", strict(vec![("bar", Str)]))]), Some(arr(Any)), None),
        c("nested object prop name", strict(vec![("foo", Str)]), Some(strict(vec![("bar", Str)])), None),
        c("nested object prop type", strict(vec![("foo", Str)]), Some(strict(vec![("foo", Bool)])), None),
        c("strict props object and loose object", strict(vec![("foo", Null)]), None, Some(loose(vec![("foo", Null)]))),
        c("loose object and strict props object", loose(vec![("foo", Null)]), None, Some(loose(vec![("foo", Null)]))),
        c("map objects", map(Null), Some(map(Number)), Some(map(Null))),
        c("map object equals loose object", map(Str), None, Some(empty())),
        c("loose object equals map object", empty(), None, Some(map(Str))),
        c(
            "map object equals strict object",
            map(Str),
            Some(strict(vec![("foo", Null)])),
            Some(strict(vec![("foo", Str)])),
        ),
        c(
            "map object equals strict object including any prop",
            map(Str),
            Some(strict(vec![("foo", Null), ("bar", Any)])),
            Some(strict(vec![("foo", Str), ("bar", Any)])),
        ),
        c("strict object equals map object", strict(vec![("foo", Str)]), Some(map(Null)), Some(map(Str))),
        c("array", arr(Str), Some(empty()), None),
        c("array element type", arr(Str), Some(arr(Bool)), None),
        c("nested array", arr(arr(Str)), Some(arr(arr(Bool))), None),
    ];

    for tc in cases {
        let what = tc.what;
        let (l, r) = (&tc.ty, &tc.ty);
        assert!(equal_types(l, r), "{what}: {l} should equal to {r}");
        if let Some(neq) = &tc.neq {
            let (l, r) = (&tc.ty, neq);
            assert!(!equal_types(l, r), "{what}: {l} should not equal to {r}");
        }
        if let Some(eq) = &tc.eq {
            let (l, r) = (&tc.ty, eq);
            assert!(equal_types(l, r), "{what}: {l} should equal to {r}");
        }
        let (l, r) = (&tc.ty, &Any);
        assert!(equal_types(l, r), "{what}: {l} should equal to {r}");
        let (l, r) = (&Any, &tc.ty);
        assert!(equal_types(l, r), "{what}: {l} should equal to {r}");
    }
}

#[test]
fn expr_type_stringize() {
    let cases = vec![
        ("any", Any, "any"),
        ("null", Null, "null"),
        ("number", Number, "number"),
        ("bool", Bool, "bool"),
        ("string", Str, "string"),
        ("empty object", empty(), "object"),
        ("empty strict props object", empty_strict(), "{}"),
        ("strict object", strict(vec![("foo", Str)]), "{foo: string}"),
        ("loose object", loose(vec![("foo", Str)]), "object"),
        ("strict object", strict(vec![("foo", Str)]), "{foo: string}"),
        ("multiple props object", strict(vec![("foo", Str), ("bar", Number)]), "{bar: number; foo: string}"),
        (
            "nested objects",
            strict(vec![("foo", Str), ("nested", strict(vec![("foo", Str), ("bar", Number)]))]),
            "{foo: string; nested: {bar: number; foo: string}}",
        ),
        ("array", arr(Any), "array<any>"),
        ("nested arrays", arr(arr_d(Bool, true)), "array<array<bool>>"),
        (
            "array nested in object",
            strict(vec![("foo", arr(strict(vec![("bar", arr(Str))])))]),
            "{foo: array<{bar: array<string>}>}",
        ),
        ("map object", map(Number), "{string => number}"),
    ];

    for (what, ty, want) in cases {
        let have = ty.to_string();
        assert_eq!(have, want, "{what}: wanted {want:?} but got {have:?}");
    }
}

#[test]
fn expr_type_merge_simple() {
    let cases = vec![Any, Null, Number, Bool, Str, empty(), empty_strict(), map(Null), arr(Str)];

    for ty in &cases {
        let have = ty.clone().merge(Any);
        assert_eq!(have, Any, "any/{ty}: any type merged with {ty} was {have} while expecting any");

        let have = Any.merge(ty.clone());
        assert_eq!(have, Any, "any/{ty}: {ty} merged with any type was {have} while expecting any");
    }

    for ty in &cases {
        // null is compatible with null so use string instead
        let input = if *ty == Null { Str } else { Null };
        let have = ty.clone().merge(input.clone());
        assert_eq!(
            have, Any,
            "incompatible/{ty}: incompatible {input} type merged with {ty} was {have} while expecting any"
        );
    }

    for ty in &cases {
        let have = ty.clone().merge(ty.clone());
        assert_eq!(&have, ty, "self/{ty}: {ty} merged with {ty} was {have} while expecting {ty}");
    }
}

#[test]
fn expr_type_merge_complicated() {
    // (what, ty, with, want)
    let cases = vec![
        ("number merges with string", Number, Str, Str),
        ("string is merged by number", Str, Number, Str),
        ("bool merges with string", Bool, Str, Str),
        ("string is merged by bool", Str, Bool, Str),
        (
            "object props",
            loose(vec![("foo", Number)]),
            loose(vec![("bar", Str)]),
            loose(vec![("foo", Number), ("bar", Str)]),
        ),
        (
            "loose object with strict object",
            loose(vec![("foo", Number)]),
            strict(vec![("bar", Str)]),
            loose(vec![("foo", Number), ("bar", Str)]),
        ),
        (
            "strict object with strict object",
            strict(vec![("foo", Number)]),
            strict(vec![("bar", Str)]),
            strict(vec![("foo", Number), ("bar", Str)]),
        ),
        ("compatible prop", loose(vec![("foo", Number)]), loose(vec![("foo", Str)]), loose(vec![("foo", Str)])),
        ("any prop with prop", loose(vec![("foo", Any)]), loose(vec![("foo", Str)]), loose(vec![("foo", Any)])),
        ("prop with any prop", loose(vec![("foo", Str)]), loose(vec![("foo", Any)]), loose(vec![("foo", Any)])),
        ("incompatible prop", loose(vec![("foo", Null)]), loose(vec![("foo", Str)]), loose(vec![("foo", Any)])),
        ("compatible array element", arr(Number), arr(Str), arr(Str)),
        ("incompatible array element", arr(Null), arr(Str), arr(Any)),
        ("any array element with element", arr(Any), arr(Str), arr(Any)),
        ("array element with any element", arr(Str), arr(Any), arr(Any)),
        ("array with array deref", arr_d(Str, false), arr_d(Str, true), arr_d(Str, false)),
        ("array deref with array", arr_d(Str, true), arr_d(Str, false), arr_d(Str, false)),
        ("array deref with array deref", arr_d(Str, true), arr_d(Str, true), arr_d(Str, false)),
        ("object no prop at left hand side", empty(), loose(vec![("foo", Str)]), loose(vec![("foo", Str)])),
        ("object no prop at right hand side", loose(vec![("foo", Str)]), empty(), loose(vec![("foo", Str)])),
        ("any elem array at left hand side", arr_d(Any, false), arr_d(Str, false), arr_d(Any, false)),
        ("any elem array at right hand side", arr_d(Str, false), arr_d(Any, false), arr_d(Any, false)),
        ("nested array", arr(arr(Number)), arr(arr(Str)), arr(arr(Str))),
        (
            "nested objects",
            loose(vec![("foo", loose(vec![("foo", Number), ("piyo", Number)])), ("aaa", Number), ("ccc", Number)]),
            loose(vec![("foo", loose(vec![("bar", Str), ("piyo", Str)])), ("bbb", Str), ("ccc", Str)]),
            loose(vec![
                ("foo", loose(vec![("foo", Number), ("bar", Str), ("piyo", Str)])),
                ("aaa", Number),
                ("bbb", Str),
                ("ccc", Str),
            ]),
        ),
        ("map object with compatible map object", map(Number), map(Str), map(Str)),
        ("map object with incompatible map object", map(Number), map(Null), empty()),
        ("map object with compatible object", map(Number), loose(vec![("foo", Number)]), loose(vec![("foo", Number)])),
        ("map object with incompatible object", map(Number), loose(vec![("foo", Bool)]), loose(vec![("foo", Bool)])),
    ];

    for (what, ty, with, want) in cases {
        let have = with.clone().merge(ty.clone());
        assert_eq!(
            have, want,
            "{what}: {ty} was merged with {with} as {have} while expecting {want}\nhave: {have:?}\nwant: {want:?}"
        );
    }
}

/// In Go, `Merge` must return a new instance and must not modify the receiver. In Rust `merge` takes the value,
/// so the intent is that merging a clone leaves the original as it was.
#[test]
fn expr_type_merge_create_new_instance() {
    {
        let ty = arr(Number);
        let ty2 = ty.clone().merge(arr(Str));
        assert_ne!(ty, ty2, "did not make a new instance ({ty} => {ty2})");
        let ExprType::Array(a) = &ty else { unreachable!() };
        assert_eq!(*a.elem, Number, "original element type was modified: {ty}");
    }

    {
        let ty = ObjectType::new(props(vec![("foo", Number)]));
        let ty2 = ty.clone().merge(ObjectType::new(props(vec![("foo", Str), ("bar", Bool)])));
        assert_ne!(ty, ty2, "did not make a new instance ({ty} => {ty2})");
        assert_eq!(ty.props.len(), 1, "new prop was added: {ty:?}");
        assert_eq!(ty.props.get("foo"), Some(&Number), "prop type was modified: {ty:?}");
    }
}

/// `DeepCopy` is `Clone` in Rust.
#[test]
fn expr_type_deep_copy() {
    for ty in [Any, Null, Bool, Str, Number] {
        let copied = ty.clone();
        assert_eq!(ty, copied, "{ty:?} and cloned {copied:?} must be equal");
    }

    {
        let nested = ObjectType::new(props(vec![("piyo", Str)]));
        let o = ObjectType::new(props(vec![("foo", Number), ("bar", ExprType::Object(nested.clone()))]));

        let mut o2 = o.clone();
        assert_eq!(o2.props.get("foo"), Some(&Number), "o2.foo is not number {:?}", o2.props.get("foo"));
        {
            let Some(ExprType::Object(nested2)) = o2.props.get("bar") else { panic!("o2.bar is not object") };
            assert_eq!(nested2.props.get("piyo"), Some(&Str), "o2.bar.piyo is not string {:?}", nested2.props);
        }
        assert_eq!(o2.mapped.as_deref(), Some(&Any), "key of o2 is not any {:?}", o2.mapped);

        o2.props.insert("foo".to_string(), Bool);
        o2.mapped = Some(Box::new(Number));
        let Some(ExprType::Object(nested2)) = o2.props.get_mut("bar") else { panic!("o2.bar is not object") };
        nested2.props.insert("piyo".to_string(), Null);

        assert_eq!(o.props.get("foo"), Some(&Number), "o.foo is not number {:?}", o.props.get("foo"));
        let Some(ExprType::Object(nested_of_o)) = o.props.get("bar") else { panic!("o.bar is not object") };
        assert_eq!(nested_of_o.props.get("piyo"), Some(&Str), "o.bar.piyo is not string {:?}", nested_of_o.props);
        assert_eq!(nested.props.get("piyo"), Some(&Str), "o.bar.piyo is not string {:?}", nested.props);
        assert_eq!(o.mapped.as_deref(), Some(&Any), "key of o is not any {:?}", o2.mapped);
    }

    {
        let nested = ArrayType { elem: Box::new(Str), deref: false };
        let arr = ArrayType { elem: Box::new(ExprType::Array(nested.clone())), deref: false };

        let mut arr2 = arr.clone();
        let ExprType::Array(nested2) = &mut *arr2.elem else { panic!("arr2[] is not array") };
        assert_eq!(*nested2.elem, Str, "arr2[][] is not string type {:?}", nested2.elem);

        *nested2.elem = Null;
        let ExprType::Array(nested_of_arr) = &*arr.elem else { panic!("arr[] is not array") };
        assert_eq!(*nested_of_arr.elem, Str, "arr[][] is not string type {:?}", nested_of_arr.elem);
        assert_eq!(*nested.elem, Str, "arr[][] is not string type {:?}", nested.elem);
    }
}

/// `typeOfJSONValue` takes the value decoded by `json.Unmarshal` in Go. The Rust port computes the type from the
/// JSON text, so each Go value is written as JSON.
#[test]
fn expr_type_type_of_json_value() {
    let cases = vec![
        ("null", "null", Null),
        ("num", "1.0", Number),
        ("string", r#""hello""#, Str),
        ("bool", "true", Bool),
        ("empty array", "[]", arr(Any)),
        ("array", r#"["hello", "world"]"#, arr(Str)),
        ("nested array", r#"[[[["hi"]]]]"#, arr(arr(arr(arr(Str))))),
        ("merged array element", r#"["hello", 1.0, true]"#, arr(Str)),
        ("recursively merged array element", r#"[["hello"], [1.0], [true]]"#, arr(arr(Str))),
        ("array element fallback to any", r#"["hello", null]"#, arr(Any)),
        ("empty object", "{}", empty_strict()),
        ("object", r#"{"hello": 1.0, "world": true}"#, strict(vec![("hello", Number), ("world", Bool)])),
        (
            "nested object",
            r#"{"hello": [1.0], "world": {"foo": true, "bar": "x"}}"#,
            strict(vec![("hello", arr(Number)), ("world", strict(vec![("foo", Bool), ("bar", Str)]))]),
        ),
    ];

    for (what, value, want) in cases {
        let have = type_of_json(value);
        assert_eq!(have, JsonResult::Type(want), "{what}: {value}");
    }
}

// TestExprTypePanicTypeOfJSONValue is not ported: it checks that `typeOfJSONValue` panics on a Go value which
// `json.Unmarshal` never produces (`struct{}{}`). The Rust `type_of_json` takes JSON text, so such a value cannot
// be passed; invalid text is a syntax error, tested in json.rs.
