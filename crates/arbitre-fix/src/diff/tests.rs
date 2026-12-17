//! The tests of fix_diff_test.go.

use super::*;

/// `TestUnifiedDiff`.
#[test]
fn unified() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("same", "a\nb\n", "a\nb\n", ""),
        ("replace", "a\nb\nc\n", "a\nB\nc\n", "--- x\n+++ y\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"),
        ("insert at the start", "a\n", "z\na\n", "--- x\n+++ y\n@@ -1 +1,2 @@\n+z\n a\n"),
        ("delete the last line", "a\nb\n", "a\n", "--- x\n+++ y\n@@ -1,2 +1 @@\n a\n-b\n"),
        (
            "no newline at the end appears",
            "a\nb\n",
            "a\nb",
            "--- x\n+++ y\n@@ -1,2 +1,2 @@\n a\n-b\n+b\n\\ No newline at end of file\n",
        ),
        ("from empty", "", "a\n", "--- x\n+++ y\n@@ -0,0 +1 @@\n+a\n"),
        ("crlf is shown", "a\r\nb\r\n", "a\r\nB\r\n", "--- x\n+++ y\n@@ -1,2 +1,2 @@\n a\r\n-b\r\n+B\r\n"),
        (
            "far apart changes make two hunks",
            "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n",
            "1\nX\n3\n4\n5\n6\n7\n8\n9\n10\n11\nY\n",
            "--- x\n+++ y\n@@ -1,5 +1,5 @@\n 1\n-2\n+X\n 3\n 4\n 5\n@@ -9,4 +9,4 @@\n 9\n 10\n 11\n-12\n+Y\n",
        ),
    ];
    for (name, old, new, want) in cases {
        assert_eq!(unified_diff("x", "y", old.as_bytes(), new.as_bytes()), *want, "{name}");
    }
}

/// `applyUnifiedDiff`: applies a diff made by [`unified_diff`], to check that it describes the change exactly.
fn apply_unified_diff(old: &str, diff: &str) -> String {
    let mark = std::str::from_utf8(NO_EOL_MARK).unwrap();
    let lines: Vec<String> =
        split_diff_lines(old.as_bytes()).into_iter().map(|l| String::from_utf8(l).unwrap()).collect();
    let mut out: Vec<String> = Vec::new();
    let mut pos = 0;
    let dl: Vec<&str> = diff.strip_suffix('\n').unwrap_or(diff).split('\n').collect();
    for i in 2..dl.len() {
        let l = dl[i];
        if let Some(rest) = l.strip_prefix("@@ -") {
            let rest = rest.split(" @@").next().unwrap();
            let parts: Vec<&str> = rest.split(" +").collect();
            let (os, oc) = parse_range(parts[0]);
            let start = if oc == 0 { os } else { os - 1 };
            out.extend_from_slice(&lines[pos..start]);
            pos = start;
        } else if l.starts_with(' ') {
            out.push(lines[pos].clone());
            pos += 1;
        } else if l.starts_with('-') {
            pos += 1;
        } else if let Some(added) = l.strip_prefix('+') {
            out.push(added.to_string());
        } else if l.starts_with('\\') {
            if !dl[i - 1].starts_with('-') {
                out.last_mut().unwrap().push_str(mark);
            }
        } else {
            panic!("bad diff line {l:?}");
        }
    }
    out.extend_from_slice(&lines[pos..]);
    join_diff_lines(&out)
}

fn parse_range(s: &str) -> (usize, usize) {
    match s.split_once(',') {
        Some((a, b)) => (a.parse().unwrap(), b.parse().unwrap()),
        None => (s.parse().unwrap(), 1),
    }
}

fn join_diff_lines(lines: &[String]) -> String {
    let mark = std::str::from_utf8(NO_EOL_MARK).unwrap();
    let mut b = String::new();
    for l in lines {
        match l.strip_suffix(mark) {
            Some(t) => b.push_str(t),
            None => {
                b.push_str(l);
                b.push('\n');
            }
        }
    }
    b
}

/// `TestUnifiedDiffRoundTrip`.
#[test]
fn round_trip() {
    let texts =
        ["", "a\n", "a", "a\nb\nc\n", "a\nX\nc\nd\ne\nf\ng\nh\ni\nj\nk\n", "x\ny\nz", "a\r\nb\r\n", "\n\n", "a\n\nb\n"];
    for a in texts {
        for b in texts {
            let d = unified_diff("x", "y", a.as_bytes(), b.as_bytes());
            if a == b {
                assert_eq!(d, "", "same text must give no diff");
                continue;
            }
            assert_eq!(apply_unified_diff(a, &d), b, "applying the diff of {a:?} -> {b:?}\n{d}");
        }
    }
}

/// `TestUnifiedDiffOfRepeatedBlocksHasOneHunkForEachChange`: a generated workflow has the same block over and over.
/// A change in each block must give a small hunk for each, as diff -u does, and not one for the run from the first
/// change to the last.
#[test]
fn repeated_blocks_have_one_hunk_for_each_change() {
    const BLOCKS: usize = 300;
    let body = "    run: x\n".repeat(12);
    let (mut old_src, mut new_src) = (String::new(), String::new());
    for _ in 0..BLOCKS {
        old_src.push_str(&format!("  - name: step\n    uses: actions/checkout@v4\n{body}"));
        new_src.push_str(&format!(
            "  - name: step\n    uses: actions/checkout@v4\n    with:\n      persist-credentials: false\n{body}"
        ));
    }
    let d = unified_diff("a/x", "b/x", old_src.as_bytes(), new_src.as_bytes());
    assert_eq!(d.matches("\n@@ ").count(), BLOCKS, "hunks");
    assert_eq!(d.matches("\n-").count(), 0, "removed lines");
    assert_eq!(apply_unified_diff(&old_src, &d), new_src, "the diff does not apply");

    // Lines added in many places of a file with repeated lines
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for i in 0..400 {
        a.push("same");
        b.push("same");
        if i % 20 == 0 {
            b.push("added");
        }
    }
    let d =
        unified_diff("a/x", "b/x", format!("{}\n", a.join("\n")).as_bytes(), format!("{}\n", b.join("\n")).as_bytes());
    assert_eq!(d.matches("\n+added").count(), 20, "added lines in the diff");
    assert_eq!(d.matches("\n-").count(), 0, "removed lines in the diff:\n{d}");
}

/// `TestUnifiedDiffHeaderNameWithSpaces`.
#[test]
fn header_name_with_spaces() {
    let d = unified_diff(
        "a/.github/workflows/Build, Release.yaml",
        "b/.github/workflows/Build, Release.yaml",
        b"a\n",
        b"b\n",
    );
    let want = "--- a/.github/workflows/Build, Release.yaml\t\n+++ b/.github/workflows/Build, Release.yaml\t\n";
    assert!(d.starts_with(want), "headers of a name with spaces must end in a tab for patch(1):\n{d}");
    let d = unified_diff("a/x.yaml", "b/x.yaml", b"a\n", b"b\n");
    assert!(d.starts_with("--- a/x.yaml\n+++ b/x.yaml\n"), "a name without spaces has no tab:\n{d}");
}
