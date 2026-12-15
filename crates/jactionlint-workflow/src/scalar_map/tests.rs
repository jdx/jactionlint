//! The tests of scalar_positions_test.go which test the map alone.

use crate::ast::Str;

const HEAD: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    env:\n      K: ";

fn value_of_k(src: &str) -> Option<Str> {
    let (w, _) = crate::parse(src);
    let w = w?;
    let j = w.jobs.as_ref()?.get("j")?;
    Some(j.env.as_ref()?.vars.as_ref()?.get("k")?.value.clone())
}

/// The text of the file at the line and the column (counted in characters).
fn text_at(src: &str, line: usize, col: usize) -> &str {
    let l = src.split('\n').nth(line - 1).unwrap();
    let i = l.char_indices().nth(col - 1).map(|(i, _)| i).unwrap_or(l.len());
    &l[i..]
}

/// `TestScalarMapBlocks`: the place of every byte of a block scalar is the byte in the line, after the indentation.
#[test]
fn blocks() {
    for hdr in ["|", "|-", "|+", ">", ">-", ">+"] {
        for body in
            ["one two\n  three\n", "é ✓ 😀\n\n  next line\n  \n  last\n\n", "a\n\n\n  b\n    more indented\n  c\n"]
        {
            let src = format!(
                "{HEAD}{hdr}\n        {}\n      L: x\n",
                body.trim_end_matches('\n').replace("\n  ", "\n        ")
            );
            let s = value_of_k(&src).unwrap_or_else(|| panic!("{src}"));
            for (off, c) in s.value.char_indices() {
                if c == ' ' || c == '\n' {
                    continue;
                }
                let (l, col) = s.value_at(off).unwrap_or_else(|| panic!("no place for byte {off} of {:?}", s.value));
                assert_eq!(text_at(&src, l, col).chars().next(), Some(c), "{hdr}: byte {off} at {l}:{col} in\n{src}");
            }
        }
    }
}

/// Flow scalars: each character of the value written as it is is found at its place, and a folded line break is at
/// the end of the line before it.
#[test]
fn flow_scalars() {
    for (scalar, line_of_x, col_of_x) in [
        ("plain x", 6, 16),
        ("\"dq x\"", 6, 14),
        ("'it''s x'", 6, 17),
        ("\"\\u00e9 x\"", 6, 18),
        ("a\n        x", 7, 9),
        ("\"a\n        x\"", 7, 9),
        ("\"a\\\n        x\"", 7, 9),
    ] {
        let src = format!("{HEAD}{scalar}\n");
        let s = value_of_k(&src).unwrap_or_else(|| panic!("{src}"));
        let off = s.value.find('x').unwrap();
        assert_eq!(s.value_at(off), Some((line_of_x, col_of_x)), "{scalar:?} {:?}", s.value);
        assert_eq!(s.value_at(0).map(|p| p.0), Some(6), "{scalar:?}");
    }
    // a folded line break is at the end of the line before it
    let s = value_of_k(&format!("{HEAD}a b\n        c\n")).unwrap();
    assert_eq!(s.value, "a b c");
    assert_eq!(s.value_at(3), Some((6, 13)));
    // the end of a quoted value is the closing quote, and the end position is after it
    let s = value_of_k(&format!("{HEAD}\"ab\"\n")).unwrap();
    assert_eq!(s.value_at(2), Some((6, 13)));
    assert_eq!(s.end_pos().map(|p| (p.line, p.col)), Some((6, 14)));
}

/// `FuzzScalarPositions` with its seeds: the place of a byte of the value of any scalar is inside the file, and the
/// places do not go back.
#[test]
fn positions_are_in_the_file() {
    for scalar in [
        "plain",
        "\"a\\nb\"",
        "'it''s'",
        ">\n  a\n  b",
        "|-\n  a\n\n  b",
        "a\n   b",
        "\"x\\\n   y\"",
        "\"\\u00e9\\x41\"",
    ] {
        let src = format!("{HEAD}{}\n", scalar.replace('\n', "\n        "));
        let Some(s) = value_of_k(&src) else { continue };
        let lines: Vec<&str> = src.split('\n').collect();
        let (mut prev_l, mut prev_c) = (0, 0);
        for off in 0..=s.value.len() {
            let Some((l, c)) = s.value_at(off) else { break };
            assert!(l >= 1 && l <= lines.len() && c >= 1 && c <= lines[l - 1].chars().count() + 1, "{scalar:?} {off}");
            if off > 0 && off < s.value.len() && s.value.is_char_boundary(off) {
                assert!((l, c) >= (prev_l, prev_c), "{scalar:?}: byte {off} at {l}:{c} is before the byte before it");
            }
            (prev_l, prev_c) = (l, c);
        }
    }
}

#[test]
fn a_string_without_source_has_no_place() {
    let s = Str { value: "x".into(), ..Default::default() };
    assert_eq!(s.value_at(0), None);
    assert_eq!(s.end_pos(), None);
}

/// The map of a string is decoded once, and a string at the same place with another value has a map of its own.
#[test]
fn maps_are_cached_by_place_and_value() {
    let src = format!("{HEAD}'it''s'\n");
    let s = value_of_k(&src).unwrap();
    let cache = s.src.clone().unwrap();
    let m = cache.map_of(&s).unwrap();
    assert!(std::sync::Arc::ptr_eq(&m, &cache.map_of(&s.clone()).unwrap()), "the map is cached");

    let mut other = s.clone();
    other.value = "its".to_string();
    assert!(cache.map_of(&other).is_none(), "the text of the file is not \"its\"");
    assert!(std::sync::Arc::ptr_eq(&m, &cache.map_of(&s).unwrap()), "the first map is kept");
}
