use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;

fn lint(src: &str) -> Vec<Error> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleMacosGnuFlags::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs()
}

/// TestMacosGnuFlagsOKFixture: the workflow of testdata/ok, which the golden test does not run the rule on because
/// the rule is pedantic.
#[test]
fn ok_fixture() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/ok/macos_gnu_flags.yaml");
    let src = std::fs::read_to_string(p).unwrap();
    let errs = lint(&src);
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn finding() {
    let src = "on: push\njobs:\n  a:\n    runs-on: macos-latest\n    steps:\n      - run: sed -i 's/a/b/' f\n";
    let errs = lint(src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    let e = &errs[0];
    assert_eq!((e.line, e.column, e.end_line, e.end_column), (6, 18, 6, 20));
    assert_eq!(
        e.message,
        "\"sed -i\" without a suffix takes the script as the suffix of the backup on macOS, so the file is read as the script (\"invalid command code\"). The job runs on macOS (macos-latest), whose sed is the BSD one. Use \"sed -i.bak\" (and remove the backup), which both seds understand, or \"sed -i ''\" on macOS only."
    );
}

#[test]
fn macos_runner_labels() {
    for (l, want) in [
        ("macos-latest", true),
        ("xcode-27", true),
        ("xcode-27-xlarge", true),
        ("macos-15", true),
        ("macOS-14", true),
        ("macos-15-intel", true),
        ("macos-26-xlarge", true),
        // Labels of runners of the owner, and other systems
        ("macOS-ARM64", false),
        ("macos", false),
        ("macos-custom", false),
        ("ubuntu-latest", false),
        ("windows-latest", false),
        ("self-hosted", false),
    ] {
        assert_eq!(is_macos_runner_label(l), want, "{l:?}");
    }
}

#[test]
fn macos_label_of_several_labels() {
    for (runs_on, want) in [
        ("macos-14", "macos-14"),
        ("[macos-14]", "macos-14"),
        ("[macos-14, ARM64]", "macos-14"),
        ("[macos-latest, macOS, X64]", "macos-latest"),
        ("[macos-14, my-own-runner]", ""), // a label of GitHub does not give this one: the runner of the owner
        ("[macos-14, gpu]", ""),
        ("[self-hosted, macos-14]", ""),
        ("[self-hosted, macOS, ARM64]", ""),
        ("[ubuntu-latest, macos-14]", ""), // no runner has both labels
        ("ubuntu-latest", ""),
        ("[xcode-27, ARM64]", "xcode-27"),
        ("[xcode-27, some-pool]", ""),
        // A label that is not known makes the runner unknown
        ("[macos-latest, '${{ inputs.extra }}']", ""),
        ("[macos-latest, '${{ fromJSON(vars.X) }}']", ""),
        ("'${{ fromJSON(vars.X) }}'", ""),
        ("'${{ inputs.runner }}'", ""),
    ] {
        let src = format!(
            "on:\n  workflow_dispatch:\n    inputs:\n      extra:\n        type: string\n      runner:\n        type: string\njobs:\n  a:\n    runs-on: {runs_on}\n    steps:\n      - run: echo\n"
        );
        let (w, _) = jactionlint_workflow::parse(&src);
        let w = w.unwrap();
        let j = &w.jobs.as_ref().unwrap()["a"];
        assert_eq!(macos_label_of(j), want, "runs-on {runs_on}");
    }
}

#[test]
fn gnu_options_are_read_left_to_right() {
    for (w, want) in [
        ("-c", true),
        ("-c%s", true),
        ("-Lc", true),
        ("-Lc%s", true),
        ("-cf", true),
        ("-fc", false),
        ("-tc", false),
        ("-f", false),
        ("-L", false),
        ("--format", false),
        ("-xyc", false),
        ("c", false),
        ("-", false),
    ] {
        assert_eq!(has_stat_format_option(w), want, "has_stat_format_option({w:?})");
    }
    for (w, want) in [
        ("-d", true),
        ("-d@1", true),
        ("-ud", true),
        ("-jd", true),
        ("-rd", false),
        ("-fd", false),
        ("-vd", false),
        ("-u", false),
        ("--date", false),
        ("-I", false),
        ("-", false),
    ] {
        assert_eq!(has_date_option(w), want, "has_date_option({w:?})");
    }
}

#[test]
fn grep_cluster_that_takes_the_next_word() {
    let take = |w: &str| cluster_takes_next_word(w, GREP_NO_VALUE_LETTERS, GREP_VALUE_LETTERS, GREP_VALUE_FLAGS);
    for (w, want) in [
        ("-e", true),
        ("-ne", true),
        ("-rnf", true),
        ("-m", true),
        ("-nA", true),
        ("--regexp", true),
        ("--file", true),
        ("-A3", false),
        ("-nA3", false),
        ("-ePATTERN", false),
        ("-n", false),
        ("-P", false),
        ("-nP", false),
        ("--regexp=x", false),
        ("--", false),
        ("x", false),
        ("-", false),
    ] {
        assert_eq!(take(w), want, "{w:?}");
    }
    for (w, want) in [
        ("-P", true),
        ("-nP", true),
        ("-oP", true),
        ("-rnP", true),
        ("-nA3P", false),
        ("-eP", false),
        ("-A3", false),
        ("-n", false),
        ("-nePattern", false),
        ("--perl-regexp", false),
    ] {
        assert_eq!(option_cluster_has_any(w, GREP_NO_VALUE_LETTERS, GREP_VALUE_LETTERS, "P"), want, "P in {w:?}");
    }
}

#[test]
fn option_cluster_has_any_cases() {
    let stat = |w: &str| option_cluster_has_any(w, "FlLnqrsx", "ft", "fxsrFlnq");
    let date = |w: &str| option_cluster_has_any(w, "jnRu", "frvzI", "jvz");
    for (w, want) in [
        ("-f", true),
        ("-Lf", true),
        ("-nf", true),
        ("-x", true),
        ("-s", true),
        ("-r", true),
        ("-L", false),
        ("-c", false),
        ("-Lc", false),
        ("-cf", false),
        ("-tf", false),
        ("--format", false),
        ("-xyc", true),
        ("-yc", false),
        ("c", false),
        ("-", false),
    ] {
        assert_eq!(stat(w), want, "stat {w:?}");
    }
    // -f is an option of GNU date too (--file), so it does not show the form of macOS
    for (w, want) in [
        ("-j", true),
        ("-jf", true),
        ("-uj", true),
        ("-v1d", true),
        ("-v-1H", true),
        ("-z", true),
        ("-f", false),
        ("-fj", false),
        ("-u", false),
        ("-d", false),
        ("-ud", false),
        ("-rd", false),
        ("--date", false),
    ] {
        assert_eq!(date(w), want, "date {w:?}");
    }
}
