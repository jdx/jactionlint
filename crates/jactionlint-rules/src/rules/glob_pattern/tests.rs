//! The tests of glob_test.go.

use super::*;

#[test]
fn invalid_glob_pattern_message() {
    let err = InvalidGlobPattern { message: "this is message".to_string(), column: 42 };
    assert_eq!(err.to_string(), "42: this is message");
}

#[test]
fn validate_glob_ok() {
    for input in [
        "a",
        "abc/def",
        "[ab]",
        "[a-z]",
        "[a-zA-Z_]",
        "[xA-Zy0-9z]",
        "[xy][A-Z][yz][0-9][zx]",
        "xy[A-Z]yz[0-9]zx",
        "*",
        "**",
        "*/*",
        "*/**",
        "a?",
        "a+",
        r"\+",
        r"\\",
        r"\!",
        r"foo\!bar",
        r"\++\\?",
        "[a-z]+",
        "[a-z]?",
        "*.*.*-**",
        "!a",
        "a!",
        "a!+",
        "a!?",
        "!*",
        "feature/*",
        "feature/**",
        "main",
        "releases/mona-the-octcat",
        "*feature",
        "v2*",
        "v[12].[0-9]+.[0-9]+",
        ".foo.txt",
        "..foo.txt",
    ] {
        assert_eq!(validate_ref_glob(input), [], "ref glob {input:?}");
        assert_eq!(validate_path_glob(input), [], "path glob {input:?}");
    }
}

#[test]
fn validate_glob_path_only_ok() {
    for input in [
        "/foo",
        "/foo/",
        "/foo/bar",
        r"\[\?\*\+\\",
        "foo bar",
        "~/foo",
        "foo:bar",
        "foo^bar",
        "*.jsx?",
        "*.js",
        "**.js",
        "docs/*",
        "docs/**",
        "docs/**/*.md",
        "**/docs/**",
        "**/README.md",
        "**/*src/**",
        "*/*-post.md",
        "**/migrate-*.sql",
        "!README.md",
    ] {
        assert_eq!(validate_path_glob(input), [], "path glob {input:?}");
    }
}

fn check_all(errs: &[InvalidGlobPattern], expected: &[&str], what: &str) {
    assert_eq!(errs.len(), expected.len(), "{what}: {errs:?}");
    for (e, want) in errs.iter().zip(expected) {
        assert!(e.message.contains(want), "{what}: {:?} does not contain {want:?}", e.message);
    }
}

#[test]
fn validate_glob_syntax_error() {
    let special = "the preceding character must not be special character";
    let cases: &[(&str, &[&str])] = &[
        ("", &["glob pattern cannot be empty"]),
        ("!", &["at least one character must follow !"]),
        ("?", &[special]),
        ("*?", &[special]),
        ("a??", &[special]),
        ("+", &[special]),
        ("*+", &[special]),
        ("a++", &[special]),
        ("foo\nbar", &["newline cannot be contained"]),
        ("foo\rbar", &[r"'\r'"]),
        ("foo\r\nbar", &[r"'\n'"]),
        ("[]", &["character match must not be empty"]),
        ("[", &["missing ]"]),
        ("[a", &["missing ]"]),
        ("[a-c", &["missing ]"]),
        ("[a-]", &["end of range is missing"]),
        ("[a-", &["missing ]"]),
        ("[b-a]", &["start of range 'b' (98) is larger than end of range 'a' (97)"]),
        ("[x]", &["character match with single character is useless"]),
        (
            "+?[][a-]*+\n[b",
            &[
                special,
                special,
                "character match must not be empty",
                "end of range is missing",
                special,
                "newline cannot be contained",
                "missing ]",
            ],
        ),
        ("!?", &[special]),
        ("!+", &[special]),
    ];
    for (input, expected) in cases {
        check_all(&validate_ref_glob(input), expected, &format!("ref {input:?}"));
        check_all(&validate_path_glob(input), expected, &format!("path {input:?}"));
    }
}

#[test]
fn validate_glob_git_ref_name_invalid_character() {
    let cannot = "ref name cannot contain spaces, ~, ^, :, [, ?, *";
    let escape = "only special characters [, ?, +, *, \\, ! can be escaped with \\";
    let cases: &[(&str, &[&str])] = &[
        ("/foo", &["ref name must not start with /"]),
        ("foo/", &["ref name must not end with / and ."]),
        ("foo.", &["ref name must not end with / and ."]),
        (r"\[\?\*", &[cannot, cannot, cannot]),
        (r"\d", &[escape]),
        (" \t~^:", &[cannot, cannot, cannot, cannot, cannot]),
        (
            r"/^v\d+\.\d+\.(x|\d+)$/",
            &[
                "ref name must not start with /",
                cannot,
                escape,
                escape,
                escape,
                escape,
                escape,
                "ref name must not end with / and .",
            ],
        ),
    ];
    for (input, expected) in cases {
        check_all(&validate_ref_glob(input), expected, input);
    }
}

#[test]
fn validate_glob_error_column() {
    for (input, col) in [
        ("", 0),
        ("!", 1),
        ("?", 1),
        ("+", 1),
        ("*?", 2),
        ("a++", 3),
        ("a\n", 0),
        ("[]", 2),
        ("[0", 2),
        ("[0-]", 4),
        ("[0-", 3),
        ("[b-a]", 4),
        ("/foo", 1),
        ("foo/", 4),
        ("foo.", 4),
        (r"\[", 2),
        ("foo bar", 4),
    ] {
        let errs = validate_ref_glob(input);
        assert_eq!(errs.len(), 1, "{input:?}: {errs:?}");
        assert_eq!(errs[0].column, col, "{input:?}: {}", errs[0].message);
    }
}

#[test]
fn validate_glob_quote_character_in_error_message() {
    for (input, expected) in [("!", "'!'"), (r"\d", r"'\'"), ("\n", r"'\n'")] {
        let errs = validate_ref_glob(input);
        assert!(!errs.is_empty(), "{input:?}");
        assert!(errs[0].message.contains(expected), "{:?} does not contain {expected:?}", errs[0].message);
    }
}

#[test]
fn validate_invalid_path_glob_error() {
    for input in ["   foo.txt", "foo.txt\n", ".", "..", "!.", "./foo.txt", "../foo.txt", "!./foo.txt"] {
        assert_eq!(validate_path_glob(input).len(), 1, "{input:?}");
    }
}

#[test]
fn nul_character_is_an_error_of_the_scanner() {
    let errs = validate_path_glob("a\0b");
    assert_eq!(
        errs,
        [InvalidGlobPattern {
            message: "error while scanning glob pattern \"a\\x00b\": invalid character NUL".to_string(),
            column: 1,
        }]
    );
}

#[test]
fn only_the_first_nul_character_is_reported() {
    // Each scanner error quotes the whole pattern; one per NUL would grow with the square of the number of NULs.
    let errs = validate_path_glob("a\0b\0c");
    assert_eq!(
        errs,
        [InvalidGlobPattern {
            message: "error while scanning glob pattern \"a\\x00b\\x00c\": invalid character NUL".to_string(),
            column: 1,
        }]
    );
    let errs = validate_ref_glob(&"\0".repeat(10000));
    assert!(errs.iter().filter(|e| e.message.starts_with("error while scanning")).count() == 1);
}
