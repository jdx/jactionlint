//! The shell parser limits how deep a script nests (`syntax::MAX_NESTING`): a deeper script is a parse error, not a
//! stack overflow. mvdan.cc/sh has no limit, since Go's stacks grow. The tests run on a thread with the default stack
//! of a spawned thread (2 MiB) and parse, walk and drop the deepest script of each shape which the parser accepts.

use jactionlint_shell::syntax::{self, Node};

/// Parses `make(n)` with `n` past the limit, which must fail, then finds the largest `n` the parser accepts, which
/// must be at least `min`, and walks and drops its tree.
fn check_shape(name: &str, make: &dyn Fn(usize) -> String, limit: usize, min: usize) {
    let err = syntax::parse(&make(limit)).expect_err(name);
    assert!(err.to_string().contains("the script is nested too deeply"), "{name}: {err}");
    let (mut lo, mut hi) = (0, limit);
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if syntax::parse(&make(mid)).is_ok() { lo = mid } else { hi = mid }
    }
    assert!(lo >= min, "{name} accepts only {lo} levels");
    let f = syntax::parse(&make(lo)).unwrap();
    let mut nodes = 0;
    syntax::walk(Node::File(&f), &mut |_| {
        nodes += 1;
        true
    });
    assert!(nodes > lo, "{name}: {nodes} nodes");
    drop(f);
}

fn on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().spawn(f).unwrap().join().unwrap();
}

/// Each way of nesting, repeated: name, prefix, repeated part, middle, repeated end, suffix, and the fewest
/// repetitions a script of the shape must be able to have.
#[test]
fn deep_nesting_is_an_error() {
    type Shape = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str, usize);
    let shapes: &[Shape] = &[
        ("subshell", "", "( ", "a", " )", "", 95),
        ("command substitution", "", "$(", "a", ")", "", 45),
        ("block", "", "{ ", "a", "; }", "", 95),
        ("if", "", "if a; then ", "a", "; fi", "", 95),
        ("function", "", "f() { ", "a", "; }", "", 45),
        ("quoted substitution", "echo ", "\"$(", "x", ")\"", "", 30),
        ("parameter expansion", "echo ", "${a:-", "x", "}", "", 95),
        ("arithmetic", "echo ", "$((", "1", "))", "", 45),
        ("parentheses in arithmetic", "echo $((", "(", "1", ")", "))", 95),
        ("test", "[[ ", "! ", "a", "", " ]]", 95),
        ("parentheses in a test", "[[ ", "( ", "a", " )", " ]]", 95),
        ("and in a test", "[[ ", "a && ", "a", "", " ]]", 95),
        ("process substitution", "cat ", "<(", "a", ")", "", 45),
        ("while", "", "while a; do ", "a", "; done", "", 95),
        ("case", "", "case a in a) ", "a", ";; esac", "", 95),
        ("index in arithmetic", "echo $((", "a[", "1", "]", "))", 45),
        ("time", "", "time ", "a", "", "", 95),
        ("time -p", "", "time -p ", "a", "", "", 95),
        ("coproc", "", "coproc ", "a", "", "", 95),
        ("coproc of a block", "", "coproc { ", "a", "; }", "", 45),
        ("time in a pipeline", "a", " | time a", "", "", "", 85),
        ("and", "", "a && ", "a", "", "", 750),
        ("pipe", "", "a | ", "a", "", "", 750),
        ("pipe with a here-document", "", "a | ", "cat <<EOF", "", "\nx\nEOF\n", 750),
        ("elif", "if a; then b; ", "elif a; then b; ", "", "", "fi", 750),
        ("plus", "echo $((", "1+", "1", "", "))", 750),
        ("power", "echo $((", "2**", "1", "", "))", 750),
        ("assignment", "echo $((", "a=", "1", "", "))", 750),
        ("ternary", "echo $((", "a?1:", "1", "", "))", 750),
        ("unary", "echo $((", "- ", "1", "", "))", 750),
    ];
    on_small_stack(move || {
        for &(name, pre, part, mid, end, suf, min) in shapes {
            let make = |n: usize| format!("{pre}{}{mid}{}{suf}", part.repeat(n), end.repeat(n));
            check_shape(name, &make, syntax::MAX_NESTING * 20, min);
        }
    });
}

/// A link of a left-associative chain (`&&`, `||`, `|`, the operators of arithmetic) wraps the tree read before it,
/// so chains around chains nest as deep as all of them together, though the parser never reads deeper than one of
/// them.
#[test]
fn deep_trees_of_chains_are_an_error() {
    fn wrapped(n: usize, step: impl Fn(&str) -> String) -> String {
        (0..n).fold("a".to_string(), |s, _| step(&s))
    }
    type Shape = (&'static str, fn(usize) -> String, usize);
    let shapes: &[Shape] = &[
        ("and in blocks", |n| wrapped(n, |s| format!("{{ {s}; }}{}", " && a".repeat(50))), 12),
        ("pipes in subshells", |n| wrapped(n, |s| format!("( {s} ){}", " | a".repeat(50))), 12),
        ("pipes in and", |n| wrapped(n, |s| format!("{{ {s}; }}{}{}", " | a".repeat(25), " || a".repeat(25))), 12),
        ("and in substitutions", |n| wrapped(n, |s| format!("echo $({s}){}", " && a".repeat(50))), 10),
        ("pipes in time", |n| wrapped(n, |s| format!("time {s}{}", " | a".repeat(50))), 12),
        (
            "arithmetic in parentheses",
            |n| format!("echo $(({}))", wrapped(n, |s| format!("({s}){}", "+1".repeat(50)))),
            12,
        ),
        (
            "operators of arithmetic",
            |n| {
                let ops = ["*", "+", "<<", "<", "==", "&", "^", "|", "&&", "||", ","];
                let expr: String = ops.iter().map(|op| format!("{op}1").repeat(n)).collect();
                format!("echo $((1{expr}))")
            },
            65,
        ),
    ];
    on_small_stack(move || {
        for &(name, make, min) in shapes {
            check_shape(name, &make, 200, min);
        }
    });
}

/// A pipeline far longer than the limit is an error, not a stack overflow when the parser attaches the bodies of
/// here-documents to it or drops it.
#[test]
fn long_pipelines_are_an_error() {
    on_small_stack(|| {
        for script in ["a | ".repeat(100_000) + "a", "a | ".repeat(100_000) + "cat <<EOF\nx\nEOF\n"] {
            let err = syntax::parse(&script).unwrap_err();
            assert!(err.to_string().contains("the script is nested too deeply"), "{err}");
        }
    });
}

/// The body of a here-document is read after the newline, where the blocks and links around its operator have
/// closed, but it goes in the tree under the operator, so it nests from the operator's depth.
#[test]
fn here_document_bodies_nest_from_their_operator() {
    fn body(n: usize) -> String {
        format!("\n{}a{}\nEOF\n", "$(".repeat(n), ")".repeat(n))
    }
    type Shape = (&'static str, fn(usize) -> String, usize);
    let shapes: &[Shape] = &[
        ("in if", |n| format!("{}cat <<EOF{}{}", "if a; then ".repeat(n), "; fi".repeat(n), body(n)), 30),
        ("in substitutions", |n| format!("{}cat <<EOF{}{}", "echo $(".repeat(n), ")".repeat(n), body(n)), 20),
        ("before and in a block", |n| format!("{{ cat <<EOF{}; }}{}", " && a".repeat(8 * n), body(n)), 30),
        ("in a pipe", |n| format!("{}cat <<EOF{}", "a | ".repeat(8 * n), body(n)), 30),
    ];
    on_small_stack(move || {
        for &(name, make, min) in shapes {
            // Each half of 40 levels is within the limit, both together are not.
            check_shape(name, &make, 40, min);
        }
    });
}
