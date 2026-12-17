//! The tests of the rule action. Most of its behavior is in the golden files of testdata; these are the parts which
//! the golden files do not show.

use super::*;
use crate::pass::Visitor;

fn lint_with(src: &str, cfg: Option<&str>, cache: Arc<LocalActionsCache>) -> Vec<String> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleAction::new(cache);
    if let Some(c) = cfg {
        r.base.set_config(Arc::new(jactionlint_config::parse_config(c.as_bytes()).unwrap()));
    }
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs().iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
}

fn steps(uses: &[&str]) -> String {
    let mut s = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n".to_string();
    for u in uses {
        s += &format!("      - uses: {u}\n");
    }
    s
}

const SHA: &str = "08c6903cd8c0fde910a37f88322edcfb5dd907a8";

/// The errors of Go's `url.Parse`, taken from Go.
#[test]
fn url_parse_errors_like_go() {
    for (s, want) in [
        ("docker://alpine", None),
        ("docker://host:abc/img", Some(r#"invalid port ":abc" after host"#)),
        ("docker://a b", Some(r#"invalid character " " in host name"#)),
        ("docker://a%zz", Some(r#"invalid URL escape "%zz""#)),
        ("docker://a/b%zz", Some(r#"invalid URL escape "%zz""#)),
        ("docker://a/b%", Some(r#"invalid URL escape "%""#)),
        ("docker://a%41b", Some(r#"invalid URL escape "%41""#)),
        ("docker://a%e2%82b", None),
        ("docker://u:p@host/img", None),
        ("docker://u^@host", Some("net/url: invalid userinfo")),
        ("docker://[::1]:5000/img", None),
        ("docker://[::1/img", Some("missing ']' in host")),
        ("docker://a[b", Some("invalid IP-literal")),
        ("docker://a#b%zz", Some(r#"invalid URL escape "%zz""#)),
        ("docker://a?x%zz", None),
        ("docker://a|b", Some(r#"invalid character "|" in host name"#)),
        ("docker://h:1:2/x", None),
        ("docker://\x01", Some("net/url: invalid control character in URL")),
        ("docker://a{b}/c", Some(r#"invalid character "{" in host name"#)),
        ("docker://ghcr.io/o/i", None),
        ("docker://localhost:5000/img", None),
        ("docker://a/b c", None),
        ("docker://", None),
        ("docker:// x", Some(r#"invalid character " " in host name"#)),
    ] {
        let want = want.map(|w| format!("parse {}: {w}", go_quote(s)));
        assert_eq!(go_url_parse_error(s), want, "{s:?}");
    }
}

#[test]
fn docker_actions() {
    let have = lint_with(
        &steps(&[
            "docker://host:abc/img:1",
            "'docker://alpine:'",
            &format!("docker://alpine@sha256:{}", "a".repeat(64)),
        ]),
        Some("rules:\n  unpinned-uses: off\n"),
        Arc::new(LocalActionsCache::null(None)),
    );
    assert_eq!(
        have,
        [
            r#"6:15: URI for Docker container "docker://host:abc/img" is invalid: parse "docker://host:abc/img": invalid port ":abc" after host (tag=1) [invalid-uses]"#,
            r#"7:15: tag of Docker action should not be empty: "docker://alpine" [invalid-uses]"#,
        ]
    );
}

/// `TestURLUsesOnForgejo` and `TestURLUsesStaysAnErrorOnGitHub` of platform_uses_test.go.
#[test]
fn url_uses() {
    let uses = [
        format!("https://code.forgejo.org/actions/checkout@{SHA}"),
        format!("https://code.forgejo.org/actions/checkout/sub/dir@{SHA}"),
        "https://example.com:3000/owner/repo@v1".to_string(),
    ];
    let uses: Vec<&str> = uses.iter().map(String::as_str).collect();
    for platform in ["forgejo", "gitea"] {
        let have =
            lint_with(&steps(&uses), Some(&format!("platform: {platform}\n")), Arc::new(LocalActionsCache::null(None)));
        assert_eq!(have.len(), 1, "{have:?}");
        assert!(
            have[0].starts_with(
                "8:15: action \"https://example.com:3000/owner/repo@v1\" must be pinned to a full-length commit SHA"
            ),
            "{have:?}"
        );
    }

    let have = lint_with(
        &steps(&["https:///owner/repo@v1", "https://host@x/o/r@v1", "https://host", "https://host/owner"]),
        Some("platform: forgejo\n"),
        Arc::new(LocalActionsCache::null(None)),
    );
    let formats = r#"available formats are "{owner}/{repo}@{ref}", "{owner}/{repo}/{path}@{ref}" or, with the platform "forgejo", "https://{host}/{owner}/{repo}[/{path}]@{ref}" [invalid-uses]"#;
    assert_eq!(
        have,
        [
            format!(
                r#"6:15: specifying action "https:///owner/repo@v1" in invalid format because host is missing. {formats}"#
            ),
            format!(
                r#"7:15: specifying action "https://host@x/o/r@v1" in invalid format because host is missing. {formats}"#
            ),
            format!(r#"8:15: specifying action "https://host" in invalid format because owner is missing. {formats}"#),
            format!(
                r#"9:15: specifying action "https://host/owner" in invalid format because ref is missing. {formats}"#
            ),
        ]
    );

    // On GitHub a URL is an invalid value
    let have = lint_with(&steps(&[&format!("https://code.forgejo.org/actions/checkout@{SHA}")]), None, Arc::default());
    assert_eq!(have.len(), 1, "{have:?}");
    assert!(have[0].ends_with("[invalid-uses]"), "{have:?}");
}

/// A temporary repository with the files.
fn repo(files: &[(&str, &str)]) -> (std::path::PathBuf, Arc<LocalActionsCache>) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "jal-action-test-{}-{:?}-{}",
        std::process::id(),
        std::thread::current().id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    for (p, c) in files {
        let p = dir.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, c).unwrap();
    }
    let root = dir.to_string_lossy().into_owned();
    (dir, Arc::new(LocalActionsCache::new(&root, None)))
}

#[test]
fn local_actions() {
    let (dir, cache) = repo(&[
        (
            "a/action.yml",
            "name: A\ndescription: d\nbranding:\n  icon: Edit\n  color: pink\ninputs:\n  old:\n    deprecationMessage: ''\n  x:\n    required: true\nruns:\n  using: node20\n  main: index.js\n  pre-if: always()\n",
        ),
        ("broken/action.yaml", "name: B\ninputs: 1\n"),
        ("sub/x/action.yml", "name: X\ndescription: d\nruns:\n  using: composite\n  steps: []\n"),
        (".gitmodules", "[submodule \"m\"]\n\tpath = mod\n\turl = https://example.com/m\n"),
    ]);
    let have = lint_with(
        &steps(&["./a", "./broken", "$/broken", "$/sub/x", "$/nothing/", "$/mod/x", "./nothing", "$/x@v1"]),
        None,
        cache.clone(),
    );
    assert_eq!(
        have,
        [
            r#"6:15: incorrect color "pink" at branding.icon in metadata of "A" action at "./a/action.yml". see the official document to know the exhaustive list of supported colors: https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#brandingcolor [invalid-local-action]"#,
            r#"6:15: input "old" is deprecated but "deprecationMessage" is empty in metadata of "A" action at "./a/action.yml" [invalid-local-action]"#,
            r#"6:15: file "index.js" does not exist in "./a". it is specified at "main" key in "runs" section in "A" action [invalid-local-action]"#,
            r#"6:15: "pre" is required when "pre-if" is specified in "runs" section in "A" action. the action is defined at "./a" [invalid-local-action]"#,
            r#"6:15: missing input "x" which is required by action "A" defined at "./a". all required inputs are "x" [missing-action-input]"#,
            r#"7:15: could not parse action metadata in "./broken": line 2: yaml: inputs must be mapping node but scalar node was found at line 2, column 9 [invalid-local-action]"#,
            r#"8:15: could not parse action metadata in "./broken": line 2: yaml: inputs must be mapping node but scalar node was found at line 2, column 9 [invalid-local-action]"#,
            r#"10:15: "$/nothing/" does not refer to an action: the repository has no action.yml or action.yaml in "./nothing". a self-repository reference is resolved at the commit that runs the workflow, so the action must be in the repository [invalid-local-action]"#,
            r#"13:15: "$/x@v1" has an "@ref" suffix, which a self-repository reference cannot have because "$/" always refers to the commit that runs the workflow. remove the suffix [invalid-local-action]"#,
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn shared_findings() {
    let (dir, cache) = repo(&[("b/action.yml", "name: B\ninputs: 1\n")]);
    let (w, _) = jactionlint_workflow::parse(&steps(&["./b", "./b"]));
    let mut r = RuleAction::new(cache);
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    assert_eq!(r.shared_errs().len(), 2);
    assert_eq!(r.base.errs().len(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn popular_actions() {
    let have = lint_with(
        &steps(&["actions/checkout@v1", "actions/checkout@v4", "owner/repo@", "owner@v1"]),
        Some("rules:\n  unpinned-uses: off\n"),
        Arc::default(),
    );
    assert!(
        have.iter().any(|l| l.starts_with("6:15: the runner of \"actions/checkout@v1\" action is too old")),
        "{have:?}"
    );
    assert!(have.iter().any(|l| l.contains("\"owner/repo@\" in invalid format because owner and repo and ref should not be empty")), "{have:?}");
    assert!(have.iter().any(|l| l.contains("\"owner@v1\" in invalid format because owner is missing")), "{have:?}");
}

#[test]
fn branding_tables_are_sorted() {
    assert!(BRANDING_ICONS.windows(2).all(|w| w[0] < w[1]));
    assert!(BRANDING_COLORS.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(BRANDING_ICONS.len(), 257);
}

#[test]
fn url_uses_helpers() {
    assert_eq!(repo_of_url_uses("https://code.forgejo.org/actions/checkout@v4"), "actions/checkout@v4");
    assert_eq!(repo_of_url_uses("https://host"), "https://host");
    assert_eq!(repo_of_url_uses("actions/checkout@v4"), "actions/checkout@v4");
    assert_eq!(go_base("a/b/Dockerfile"), "Dockerfile");
    assert_eq!(go_base("Dockerfile/"), "Dockerfile");
    assert_eq!(go_base(""), ".");
}

#[test]
fn shown_paths_use_slashes() {
    // The message shows the path the way a workflow refers to it, with `/` also on Windows
    let root = if cfg!(windows) { r"C:\repo" } else { "/repo" };
    let j = |parts: &[&str]| {
        let mut elems = vec![root];
        elems.extend_from_slice(parts);
        gopath::join(&elems)
    };
    assert_eq!(shown_in(root, &j(&[".github", "actions", "a"])), "./.github/actions/a");
    assert_eq!(shown_in(root, &j(&["a", "action.yml"])), "./a/action.yml");
    assert_eq!(shown_in(root, root), "./");
    let outside = j(&["..", "other", "a"]);
    assert_eq!(shown_in(root, &outside), outside);
    assert_eq!(shown_in(root, ""), "");
}

#[test]
fn submodule_paths_use_slashes() {
    let root = std::env::temp_dir().join(format!("jactionlint-submodule-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".gitmodules"), "[submodule \"x\"]\n\tpath = vendor/x\n\turl = https://example.com/x\n")
        .unwrap();
    let root_s = root.to_string_lossy().into_owned();
    assert!(in_submodule(&root_s, "vendor/x"));
    assert!(in_submodule(&root_s, "./vendor/x/action"));
    assert!(!in_submodule(&root_s, "vendor/xy"));
    assert!(!in_submodule(&root_s, "other"));
    std::fs::remove_dir_all(&root).unwrap();
}
