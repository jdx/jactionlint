//! The tests of scripts/check-checks/main_test.go, on the fixtures of scripts/check-checks/testdata.

use super::*;

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-checks/testdata")
}

/// The tool lints in the project of the working directory and reads testdata/online/github.json from it, so the tests
/// run it from the root of the repository, as hk does.
fn in_repo_root<T>(f: impl FnOnce() -> T) -> T {
    static CWD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = CWD.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    f()
}

fn run(args: &[&str]) -> crate::Result {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    in_repo_root(|| main(&args))
}

fn message(r: crate::Result) -> String {
    match r {
        Ok(()) => panic!("no error occurred"),
        Err(crate::Error::Message(m)) => m,
        Err(crate::Error::Status(s)) => format!("status {s}"),
    }
}

fn assert_err(r: crate::Result, want: &str) {
    let m = message(r);
    assert!(m.contains(want), "error message {m:?} does not contain {want:?}");
}

/// The page with every playground link replaced by the source it opens. v2 writes the zlib stream of a link with Go's
/// compress/zlib, and the port with miniz_oxide, so a generated link opens the same source with other bytes.
fn decode_links(page: &str) -> String {
    page.lines()
        .map(|l| match decode_link(l) {
            Some(src) => format!("[Playground]({})", String::from_utf8(src).unwrap()),
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

/// `TestMainGenerateOK`
#[test]
#[cfg_attr(windows, ignore = "check-checks does not support Windows")]
fn main_generate_ok() {
    let dir = TempDir::new().unwrap();
    let path = dir.0.join("minimal.in");
    std::fs::copy(testdata().join("ok/minimal.in"), &path).unwrap();
    run(&["-quiet", "--fix", path.to_str().unwrap()]).unwrap_or_else(|e| panic!("{}", message(Err(e))));
    assert_eq!(decode_links(&read(&path)), decode_links(&read(&testdata().join("ok/minimal.out"))));
}

/// `TestMainCheckOK`, `TestMainCheckQuietOK`
#[test]
#[cfg_attr(windows, ignore = "check-checks does not support Windows")]
fn main_check_ok() {
    let path = testdata().join("ok/minimal.out");
    for args in [vec!["-quiet"], vec!["--quiet"], vec!["-quiet=true"]] {
        let mut args = args;
        args.push(path.to_str().unwrap());
        if let Err(e) = run(&args) {
            panic!("{}", message(Err(e)));
        }
    }
}

/// `TestMainPrintHelp`
#[test]
fn main_print_help() {
    assert!(run(&["--help"]).is_ok());
    assert!(run(&["-h"]).is_ok());
}

/// `TestMainCheckError`
#[test]
#[cfg_attr(windows, ignore = "check-checks does not support Windows")]
fn main_check_error() {
    let path = testdata().join("ok/minimal.in");
    assert_err(run(&["-quiet", path.to_str().unwrap()]), "checks document has some update");
}

/// `TestMainFileNotFound`
#[test]
fn main_file_not_found() {
    assert_err(run(&["this-file-does-not-exist.md"]), "could not read the document file");
}

/// `TestMainTooManyArgs`
#[test]
fn main_too_many_args() {
    assert_err(run(&["a", "b", "c"]), "this command should take exact one file path but got [a b c]");
}

/// `TestMainInvalidCheckFlag`
#[test]
fn main_invalid_check_flag() {
    assert_err(run(&["-c", "foo.md"]), "flag provided but not defined");
}

/// `TestMainUpdateError`
#[test]
fn main_update_error() {
    let path = testdata().join("err/no_playground_link.md");
    assert!(run(&["-quiet", path.to_str().unwrap()]).is_err());
}

fn fixtures(dir: &str, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(testdata().join(dir))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    v.sort();
    assert!(!v.is_empty());
    v
}

/// `TestUpdateOK`: each `ok/*.in` becomes `ok/*.out`, but for the bytes of new playground links (see
/// [`decode_links`]). An `.out` is current as it is, links and all.
#[test]
#[cfg_attr(windows, ignore = "check-checks does not support Windows")]
fn update_ok() {
    for input in fixtures("ok", "in") {
        let out = input.with_extension("out");
        let want = read(&out);
        let have = in_repo_root(|| update(&read(&input), true)).unwrap_or_else(|e| panic!("{}: {e}", input.display()));
        assert_eq!(decode_links(&have), decode_links(&want), "{}", input.display());
        let again = in_repo_root(|| update(&want, true)).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
        assert_eq!(again, want, "{} is not current", out.display());
    }
}

/// `TestUpdateError`
#[test]
fn update_error() {
    for path in fixtures("err", "md") {
        assert!(in_repo_root(|| update(&read(&path), true)).is_err(), "{}: no error occurred", path.display());
    }
}

/// `TestStateString`
#[test]
fn state_string() {
    for (s, want) in [
        (State::Init, "init"),
        (State::Anchor, "anchor"),
        (State::Heading, "heading"),
        (State::InputHeader, "input header"),
        (State::InputBlock, "input block"),
        (State::AfterInput, "after input"),
        (State::OutputHeader, "output header"),
        (State::AfterOutput, "after output"),
        (State::OutputBlock, "output block"),
        (State::End, "end"),
    ] {
        assert_eq!(s.as_str(), want);
    }
}

/// `TestMergeConfig`
#[test]
fn merge_configs() {
    let base = "rules:\n  a: off\n  b:\n    pedantic: true\nprofile: default\n";
    let b = merge_config(base, "rules:\n  a: warn\n  c: error\nignores: []\n").unwrap();
    let have = parse_map(&b, "").unwrap();
    let mut want = BTreeMap::new();
    let mut rules = BTreeMap::new();
    rules.insert("a".to_string(), Value::Str("warn".into()));
    let mut bopts = BTreeMap::new();
    bopts.insert("pedantic".to_string(), Value::Plain("true".into()));
    rules.insert("b".to_string(), Value::Map(bopts));
    rules.insert("c".to_string(), Value::Str("error".into()));
    want.insert("rules".to_string(), Value::Map(rules));
    want.insert("profile".to_string(), Value::Str("default".into()));
    want.insert("ignores".to_string(), Value::Seq(vec![]));
    assert_eq!(have, want, "{b}");

    assert_eq!(merge_config(base, "  \n").unwrap(), base, "an empty config must leave the base alone");
    assert!(merge_config(base, "rules: [").is_err(), "an invalid config did not fail");
}

/// The merged configuration is read like the one v2 marshals: nested mappings, lists and quoted strings.
#[test]
fn merged_config_parses() {
    let over = "rules:\n  unpinned-uses: warn\n  forbidden-uses:\n    deny: ['a/b@*', \"c: d\"]\nprofile: pedantic\n";
    let b = merge_config(jactionlint_wasm::EXAMPLE_CONFIG, over).unwrap();
    jactionlint_config::parse_config(b.as_bytes()).unwrap_or_else(|e| panic!("{e}\n{b}"));
    let m = parse_map(&b, "").unwrap();
    let Some(Value::Map(rules)) = m.get("rules") else { panic!("{b}") };
    assert_eq!(rules.get("unpinned-uses"), Some(&Value::Str("warn".into())));
    assert_eq!(rules.get("artipacked"), Some(&Value::Str("off".into())));
}

/// `TestParseMarkers`
#[test]
fn markers() {
    let m = parse_markers(
        "# requires --online\n# select: a, b,c\n# profile: pedantic\n# file: .github/workflows/ci.yml\n# branches: main, develop\non: push\n# select: ignored\n",
    )
    .unwrap();
    assert_eq!(
        m,
        Markers {
            online: true,
            no_shell: false,
            select: vec!["a".into(), "b".into(), "c".into()],
            profile: "pedantic".into(),
            file: ".github/workflows/ci.yml".into(),
            branches: vec!["main".into(), "develop".into()],
        }
    );

    // A comment of the example is not a marker, and ends the head
    let m = parse_markers("# ERROR: oops\n# select: a\n").unwrap();
    assert!(m.select.is_empty(), "a comment of the example must end the head: {m:?}");

    for src in ["# select:\n", "# profile:\n", "# file: ../x\n", "# file:\n", "# branches: ,\n"] {
        assert!(parse_markers(src).is_err(), "{src:?} did not fail");
    }
}

#[test]
fn links() {
    let src = "# a comment\non: push\n  # indented comment\njobs: {}\n";
    let wanted = playground_source(src);
    assert_eq!(wanted, "on: push\njobs: {}");
    let link = format!("[Playground]({PLAYGROUND_URL}{})", encode_playground(&wanted));
    assert_eq!(decode_link(&link).unwrap(), wanted.as_bytes());
    let mut u = Updater::new(true);
    u.input = src.to_string();
    // A link of the same source is kept, whatever wrote it; another one is written again
    assert_eq!(u.playground_link(&link), link);
    assert_eq!(u.playground_link("[Playground](URL_WILL_BE_AUTO_GENERATED)"), link);
    // The link of v2 (Go's compress/zlib) of the input of the minimal fixture
    let go = "[Playground](https://jactionlint.jdx.dev/#eNokyjEOhSAQRdGeVbzit2yA3XwMCVEzQ5x5sSDs3YxWtzhXpWDQetq1WkmAN/MocFEsh7NSnPn8h71k3oZ9F5DjLGhbV/zmBOUQvQVrPQMASLkdHQ==)";
    let mut u = Updater::new(true);
    u.input =
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ unknown }}\n".into();
    assert_eq!(u.playground_link(go), go);
    assert!(decode_link("[Playground](https://example.com/#abc)").is_none());
}

#[test]
fn lines() {
    assert_eq!(scan_lines("").count(), 0);
    assert_eq!(scan_lines("\n").collect::<Vec<_>>(), [""]);
    assert_eq!(scan_lines("a\r\nb").collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(scan_lines("a\n\n").collect::<Vec<_>>(), ["a", ""]);
}

/// `TestChecksPageSkipsNoOutput`: the checks page has no hand-written output: nothing verifies one, and twenty of them
/// had gone stale. An example that needs another configuration, rules or files says so with the markers and the
/// blocks that the README of scripts/check-checks describes.
#[test]
fn checks_page_skips_no_output() {
    let page = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/checks.md")).replace("\r\n", "\n");
    for (i, l) in page.split('\n').enumerate() {
        assert!(
            l != "<!-- Skip update output -->",
            "docs/checks.md:{}: the output is written by hand, so nothing checks it. Use `# select:`, `Example config:` and `Example file:` instead (scripts/check-checks/README.md)",
            i + 1
        );
    }
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// The checks page is current: what `hk check` runs, as a test. The outputs of the page have the findings of
/// shellcheck and pyflakes, so it is skipped without them (`mise install` installs both).
#[test]
#[cfg_attr(windows, ignore = "check-checks does not support Windows")]
fn checks_page_is_current() {
    if !on_path("shellcheck") || !on_path("pyflakes") {
        eprintln!("skipped: shellcheck and pyflakes are needed on PATH");
        return;
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/checks.md");
    let have = read(&path);
    let want = in_repo_root(|| update(&have, true)).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        have == want,
        "docs/checks.md is outdated: run `cargo xtask check-checks -fix docs/checks.md`\n{}",
        jactionlint_fix::diff::unified_diff("docs/checks.md", "docs/checks.md", have.as_bytes(), want.as_bytes())
    );
}
