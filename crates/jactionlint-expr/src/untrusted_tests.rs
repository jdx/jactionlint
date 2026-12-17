//! The tests of expr_insecure_test.go.

use std::collections::BTreeSet;
use std::sync::Arc;

use regex::Regex;

use super::*;
use jactionlint_core::gofmt::go_quote;

// From https://securitylab.github.com/research/github-actions-untrusted-input/
const ALL_UNTRUSTED_INPUTS: &[&str] = &[
    "github.event.issue.title",
    "github.event.issue.body",
    "github.event.pull_request.title",
    "github.event.pull_request.body",
    "github.event.comment.body",
    "github.event.review.body",
    "github.event.review_comment.body",
    "github.event.pages.*.page_name",
    "github.event.commits.*.message",
    "github.event.head_commit.message",
    "github.event.head_commit.author.email",
    "github.event.head_commit.author.name",
    "github.event.commits.*.author.email",
    "github.event.commits.*.author.name",
    "github.event.pull_request.head.ref",
    "github.event.pull_request.head.label",
    "github.event.pull_request.head.repo.default_branch",
    "github.event.discussion.title",
    "github.event.discussion.body",
    "github.event.workflow_run.head_branch",
    "github.event.workflow_run.head_repository.owner.login",
    "github.head_ref",
    // Not in the security lab article but also controlled by the author of a pull request or a commit
    "github.event.pull_request.head.repo.description",
    "github.event.head_commit.committer.email",
    "github.event.head_commit.committer.name",
    "github.event.commits.*.committer.email",
    "github.event.commits.*.committer.name",
    "github.event.workflow_run.display_title",
    "github.event.workflow_run.head_commit.message",
    "github.event.workflow_run.head_commit.author.email",
    "github.event.workflow_run.head_commit.author.name",
    "github.event.workflow_run.head_commit.committer.email",
    "github.event.workflow_run.head_commit.committer.name",
    "github.event.workflow_run.pull_requests.*.head.ref",
    "github.event.workflow_run.head_repository.description",
];

fn builtin_checker() -> UntrustedInputChecker {
    UntrustedInputChecker::new(builtin_untrusted_inputs().clone())
}

/// `testRunTrustedInputsCheckerForNode`
fn run_checker(c: &mut UntrustedInputChecker, input: &str) {
    let (n, _) = parse_expression(&format!("{input}}}}}")).unwrap_or_else(|e| panic!("{input:?}: {e}"));
    visit_expr_node(&n, |n, _parent, entering| {
        if entering {
            c.on_visit_node_enter(n);
        } else {
            c.on_visit_node_leave(n);
        }
    });
    c.on_visit_end();
    // The counter of safe calls is private to the untrusted module; its derived Debug output shows it. It is the
    // last field of the struct.
    let dbg = format!("{c:?}");
    assert!(dbg.ends_with(", safe_calls: 0 }"), "{input:?} safe calls counter is not zero: {}", &dbg[dbg.len() - 20..]);
}

/// The paths quoted in an error message of the checker.
fn quoted_paths(msg: &str) -> Vec<String> {
    let re = Regex::new(r#""([^"]*)""#).unwrap();
    re.captures_iter(msg).map(|c| c[1].to_string()).collect()
}

/// Go walks the `BuiltinUntrustedInputs` maps. The Rust tree is private, so the test goes through the checker:
/// each input must be reported as an untrusted leaf, the object filters `github.*.*...` enumerate all the leaves
/// whose names are checked, and the derived Debug output shows the children of each node to check `*`.
#[test]
fn expr_insecure_builtin_untrusted_inputs() {
    // Each input matches the map and reaches its end (a leaf)
    for input in ALL_UNTRUSTED_INPUTS {
        let mut c = builtin_checker();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert_eq!(errs.len(), 1, "{input} does not match to builtin untrusted inputs map: {errs:?}");
        let want = format!("{} is potentially untrusted", go_quote(input));
        assert!(
            errs[0].message.starts_with(&want),
            "{input} does not reach end of builtin untrusted inputs map: {:?}",
            errs[0].message
        );
    }

    // Enumerate the leaves with object filters. When a node has `*`, the filter takes it as an array.
    let mut leaves = BTreeSet::new();
    for depth in 1..=10 {
        let input = format!("github{}", ".*".repeat(depth));
        let mut c = builtin_checker();
        run_checker(&mut c, &input);
        for e in c.errs() {
            leaves.extend(quoted_paths(&e.message));
        }
    }
    for input in ALL_UNTRUSTED_INPUTS {
        assert!(leaves.contains(*input), "{input} is not enumerated by object filters: {leaves:?}");
    }
    let re = Regex::new(r"^[a-z_]+$").unwrap();
    for leaf in &leaves {
        for k in leaf.split('.') {
            assert!(k == "*" || re.is_match(k), "{k} does not match to ^[a-z_]+$ in {leaf}");
        }
    }

    // A node which has `*` has no other child: its children print as `Some({"*": N})`
    let dbg = format!("{:?}", builtin_untrusted_inputs());
    let mut found = 0;
    for (i, _) in dbg.match_indices(r#""*": "#) {
        found += 1;
        let after = &dbg[i + r#""*": "#.len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        assert!(
            dbg[..i].ends_with("Some({") && after[digits..].starts_with("})"),
            "* key but it also has other keys: {}",
            &dbg[i.saturating_sub(80)..(i + 80).min(dbg.len())]
        );
    }
    assert_eq!(found, 3, "* keys in the builtin untrusted inputs: {dbg}");
}

#[test]
fn expr_insecure_detect_untrusted_value() {
    let mut tests: Vec<(String, Vec<&str>)> = Vec::new();
    for &input in ALL_UNTRUSTED_INPUTS {
        tests.push((input.to_string(), vec![input]));
        let props: Vec<&str> = input.split('.').collect();
        {
            // github.foo.*.bar -> github['foo'].*['bar']
            let mut b = props[0].to_string();
            for p in &props[1..] {
                if *p == "*" {
                    b.push_str(".*");
                } else {
                    b.push_str(&format!("['{p}']"));
                }
            }
            tests.push((b, vec![input]));
        }

        if input.contains(".*") {
            // Add both array dereference version and array index access version
            tests.push((input.replace(".*", "[0]"), vec![input]));
            {
                // github.foo.*.bar -> github['foo'][0]['bar']
                let mut b = props[0].to_string();
                for p in &props[1..] {
                    if *p == "*" {
                        b.push_str("[0]");
                    } else {
                        b.push_str(&format!("['{p}']"));
                    }
                }
                tests.push((b, vec![input]));
            }
        }
    }

    let extra: Vec<(&str, Vec<&str>)> = vec![
        (
            "github.event.issue.body || github.event.issue.title",
            vec!["github.event.issue.body", "github.event.issue.title"],
        ),
        (
            "matrix.foo[github.event.issue.title].bar[github.event.issue.body]",
            vec!["github.event.issue.body", "github.event.issue.title"],
        ),
        (
            "github.event.pages[github.event.issue.title].page_name",
            vec!["github.event.issue.title", "github.event.pages.*.page_name"],
        ),
        (
            "github.event.pages[foo[github.event.issue.title]].page_name",
            vec!["github.event.issue.title", "github.event.pages.*.page_name"],
        ),
        (
            "github.event.issue.body[github.event.issue.title][github.head_ref]",
            vec!["github.head_ref", "github.event.issue.title"],
        ),
        ("github.event.pages[format('0')].page_name", vec!["github.event.pages.*.page_name"]),
        ("github.event.pages[matrix.page_num].page_name", vec!["github.event.pages.*.page_name"]),
        (
            "github.event.pages[github.event.commits[github.event.issue.title].author.name].page_name",
            vec!["github.event.issue.title", "github.event.commits.*.author.name", "github.event.pages.*.page_name"],
        ),
        (
            "github.event.pages[format('{0}', github.event.issue.title)].page_name",
            vec!["github.event.issue.title", "github.event.pages.*.page_name"],
        ),
        (
            "format('{0} {1}', github.event.pages.*.page_name, github.event.issue.title)",
            vec!["github.event.pages.*.page_name", "github.event.issue.title"],
        ),
        ("format('{0} {1}', github.event.*.body, github.event.*.*)", vec!["github.event.", "github.event."]),
        ("contains(github.event.issue.body, 'foo') || github.event.issue.title", vec!["github.event.issue.title"]),
        ("github.event.issue.title && contains(github.event.issue.body, 'foo')", vec!["github.event.issue.title"]),
        (
            "format('{0}{1}{2}', github.event.issue.title, contains(github.event.issue.body, 'foo'), github.event.issue.title)",
            vec!["github.event.issue.title", "github.event.issue.title"],
        ),
    ];
    tests.extend(extra.into_iter().map(|(i, w)| (i.to_string(), w)));

    for (input, want) in &tests {
        let mut c = builtin_checker();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert_eq!(
            want.len(),
            errs.len(),
            "{input}: wanted {} error(s) but got {} error(s): {errs:?}",
            want.len(),
            errs.len()
        );
        for (err, want) in errs.iter().zip(want) {
            assert!(err.message.contains(want), "{input}: {want:?} is not contained in error message: {err}");
            assert_eq!(err.line, 1, "{input}: line should be 1 but got {}", err.line);
        }
    }
}

#[test]
fn expr_insecure_all_untrusted_values_at_once() {
    let mut args = Vec::with_capacity(ALL_UNTRUSTED_INPUTS.len());
    for i in ALL_UNTRUSTED_INPUTS {
        args.push(i.to_string());
        if i.contains(".*") {
            args.push(i.replace(".*", "[0]")); // also add index access version
        }
    }
    // Generate function call with all untrusted inputs as its arguments
    let expr = format!("someFunc({})", args.join(", "));

    let mut c = builtin_checker();
    run_checker(&mut c, &expr);
    let errs = c.errs();

    assert_eq!(errs.len(), args.len(), "# of args {} v.s. # of errs {}. errs: {errs:?}", args.len(), errs.len());

    let mut col = 0;
    for (err, arg) in errs.iter().zip(&args) {
        assert!(arg.contains("[0]") || err.message.contains(arg.as_str()), "{arg:?} is not contained in error: {err}");
        assert_eq!(err.line, 1, "line should be 1 but got {}", err.line);
        assert!(err.column > col, "column should be greater than {col} but got {}", err.column);
        col = err.column;
    }
}

#[test]
fn expr_insecure_init_state() {
    let mut c = builtin_checker();
    run_checker(&mut c, "github.event.issue.title");
    assert!(!c.errs().is_empty(), "no error occurred");

    c.init();
    assert!(c.errs().is_empty(), "{:?}", c.errs());

    run_checker(&mut c, "github.event.issue.title");
    assert!(!c.errs().is_empty(), "no error occurred");
}

#[test]
fn expr_insecure_no_untrusted_value() {
    let inputs = [
        "0",
        "true",
        "null",
        "'github.event.issue.title'",
        "matrix.foo",
        "matrix.github.event.issue.title",
        "matrix.event.issue.title",
        "github",
        "github.event",
        "github.event.issue",
        "github.event.commits.foo.message",
        "github.event.commits[0]",
        "github.event.commits.*",
        "github.event.commits.*.foo",
        "github.event.foo.body",
        "github[x].issue.title",
        "github.event[foo].title",
        "github.event.issue[0].title",
        "foo(github.event, pull_request.body)",
        "foo(github.event, github.pull_request.body)",
        "foo(github.event, bar().pull_request.body)",
        "github.event[pull_request.body]",
        "github[event.pull_request].body",
        "github[github.event.pull_request].body",
        "matrix.foo[github.event.pages].page_name",
        "github.event.issue.body.foo.bar",
        "github.event.issue.body[0]",
        "contains(github.event.issue.body, github.event.issue.title)",
        "startsWith(github.event.comment.body, 'LGTM')",
        "endsWith(github.event.pull_request.title, github.event.issue.title)",
        "contains(contains(github.event.issue.body, github.event.issue.title), github.event.issue.title)", // safe -> safe
        "contains(fromJSON(github.event.issue.body), github.event.issue.title)", // safe -> unsafe
        "fromJSON(contains(github.event.issue.body, github.event.issue.title))", // unsafe -> safe
    ];

    for input in inputs {
        let mut c = builtin_checker();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert!(errs.is_empty(), "{input:?} caused {} error(s): {errs:?}", errs.len());
    }
}

#[test]
fn expr_insecure_customized_untrusted_input_mapping() {
    let m = UntrustedInputMap::new;
    let l = UntrustedInputMap::leaf;
    let cases = vec![
        (l("foo"), "foo", r#""foo""#),
        (m("foo", vec![m("bar", vec![l("piyo")])]), "foo.bar.piyo", r#""foo.bar.piyo""#),
        (m("github", vec![m("foo", vec![l("*")])]), "github.foo[0]", r#""github.foo.*""#),
        (m("github", vec![m("foo", vec![l("*")])]), "github.foo.*", r#""github.foo.*""#),
        (m("foo", vec![m("bar", vec![l("piyo")])]), "foo.*.piyo", r#""foo.bar.piyo""#),
        (m("foo", vec![m("bar", vec![l("piyo")])]), "foo.*.piyo[0]", r#""foo.bar.piyo""#),
    ];

    for (mapping, input, want) in cases {
        let mut roots = UntrustedInputSearchRoots::new();
        roots.add_root(mapping);
        let mut c = UntrustedInputChecker::new(Arc::new(roots));
        run_checker(&mut c, input);
        let errs = c.errs();
        assert_eq!(errs.len(), 1, "{input}: 1 error was wanted but got {} error(s)", errs.len());
        let err = errs[0].to_string();
        assert!(err.contains(want), "{input}: {want:?} was wanted to be contained in error message {err:?}");
    }
}

#[test]
fn expr_insecure_detect_untrusted_object_filtering() {
    let bodies = vec![
        "github.event.issue.body",
        "github.event.comment.body",
        "github.event.review.body",
        "github.event.review_comment.body",
        "github.event.pull_request.body",
    ];
    let tests: Vec<(&str, Vec<&str>)> = vec![
        ("github.event.*.body", bodies.clone()),
        ("github.event.*.body[0]", bodies.clone()),
        ("github.event.*.*.email", vec!["github.event.head_commit.author.email"]),
        ("github.event.*.*.email[0]", vec!["github.event.head_commit.author.email"]),
        ("github['event'].*.body", bodies.clone()),
        ("github.event.*.*['email']", vec!["github.event.head_commit.author.email"]),
        ("github.event.*.*['email'][0]", vec!["github.event.head_commit.author.email"]),
        ("github.event.*.author.email", vec!["github.event.head_commit.author.email"]),
        ("github.event.*['author']['email']", vec!["github.event.head_commit.author.email"]),
        ("github.event.*.*.message", vec!["github.event.commits.*.message"]),
        (
            "github.event.*.*.*",
            vec![
                "github.event.commits.*.message",
                "github.event.head_commit.author.email",
                "github.event.head_commit.author.name",
            ],
        ),
        ("github.*", vec!["github.head_ref"]),
        ("github.*[0]", vec!["github.head_ref"]),
        ("github.*.*.body", bodies.clone()),
        (
            "github.*.commits.*.message",
            vec![
                "github.event.commits.*.message", // Second .* is for array
            ],
        ),
    ];

    for (input, detected) in &tests {
        let mut c = builtin_checker();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert_eq!(errs.len(), 1, "{input}: wanted 1 error but got {} error(s): {errs:?}", errs.len());
        let msg = errs[0].to_string();
        for want in detected {
            assert!(
                msg.contains(want),
                "error message did not include expected untrusted input {want:?}: {msg:?}. input was {input:?}"
            );
        }
    }

    // Check all inputs with one checker
    let mut c = builtin_checker();
    for (input, detected) in &tests {
        c.init();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert_eq!(errs.len(), 1, "{input:?}: wanted 1 error but got {} error(s): {errs:?}", errs.len());
        let msg = errs[0].to_string();
        for want in detected {
            assert!(
                msg.contains(want),
                "error message did not include expected untrusted input {want:?}: {msg:?}. input was {input:?}"
            );
        }
    }
}

#[test]
fn expr_insecure_no_untrusted_object_filtering() {
    let inputs = [
        "github.*.foo",
        "github.*['foo']",
        "github.event.*.body.foo",
        "github.event.*.body.*", // `['aaa', 'bbb'].*` is `[]`
        "github.*.*.foo",
        "github.*.commits.*.foo",
        "github.*['commits'].*.foo",
        "github.*.commits.*.message.foo",
        "a.*",
    ];

    for input in inputs {
        let mut c = builtin_checker();
        run_checker(&mut c, input);
        let errs = c.errs();
        assert!(errs.is_empty(), "{input}: unexpected {} error(s): {errs:?}", errs.len());
    }
}

// BenchmarkInsecureDetectUntrustedInputs is a benchmark, not a test, and is not ported.
