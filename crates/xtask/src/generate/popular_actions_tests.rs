use super::*;

fn testdata(p: &str) -> String {
    util::repo_root().join("scripts/generate-popular-actions/testdata").join(p).to_string_lossy().into_owned()
}

/// Runs the tool with the arguments: the status, stdout, stderr and the log.
fn run_with(args: &[&str], base: Option<&str>) -> (u8, String, String, String) {
    let (mut stdout, mut stderr, mut log) = (vec![], vec![], vec![]);
    let mut g = new_gen(&mut stdout, &mut stderr, &mut log);
    if let Some(b) = base {
        g.raw_base = b.into();
    }
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let status = g.run(&args);
    let s = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (status, s(stdout), s(stderr), s(log))
}

fn run_args(args: &[&str]) -> (u8, String, String) {
    let (status, out, err, _) = run_with(args, None);
    (status, out, err)
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap().replace("\r\n", "\n")
}

#[test]
fn default_popular_actions() {
    let (mut o, mut e, mut l) = (vec![], vec![], vec![]);
    let actions = new_gen(&mut o, &mut e, &mut l).registry().unwrap();
    assert!(!actions.is_empty());
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (i, a) in actions.iter().enumerate() {
        assert!(!a.slug.is_empty(), "repository slug must not be empty at [{i}]");
        if let Some(j) = seen.insert((a.slug.clone(), a.path.clone()), i) {
            panic!("duplicate registry: action {:?} at [{i}] was already added at [{j}]", a.slug);
        }
        assert!(!a.tags.is_empty(), "no tag is specified for {:?}", a.slug);
        let mut tags = std::collections::HashSet::new();
        for t in &a.tags {
            assert!(!t.is_empty(), "an empty tag at action {:?}", a.slug);
            assert_ne!(t, &a.next, "a tag of {:?} is equal to the next version", a.slug);
            assert!(tags.insert(t), "duplicate tag {t:?} at action {:?}", a.slug);
        }
        assert!(["yaml", "yml", ""].contains(&a.file_ext.as_str()), "file ext of {:?}: {:?}", a.slug, a.file_ext);
    }
}

const JSONL: &[&str] =
    &["no_new_version", "skip_inputs", "skip_outputs", "skip_both", "outdated", "known_outdated", "deprecated"];

#[test]
fn read_write_jsonl() {
    for name in JSONL {
        let f = testdata(&format!("jsonl/{name}.jsonl"));
        let (status, out, err) = run_args(&["-s", &f, "-f", "jsonl"]);
        assert_eq!(status, 0, "{name}: {err}");
        assert_eq!(out, read(&f), "{name}: read content and output content differ");
    }
}

/// The Rust tables of the JSONL files are the ones which TestRustData of v2 wrote from the Go files of
/// testdata/go, which v2 wrote from the same JSONL files.
#[test]
fn write_rust_to_stdout() {
    for name in ["no_new_version", "skip_inputs", "skip_outputs", "skip_both", "outdated", "deprecated"] {
        let (status, out, err) = run_args(&["-s", &testdata(&format!("jsonl/{name}.jsonl"))]);
        assert_eq!(status, 0, "{name}: {err}");
        assert_eq!(out, read(&testdata(&format!("rust/{name}.rs"))), "{name}");
    }
}

#[test]
fn write_files() {
    let dir = std::env::temp_dir().join(format!("xtask-popular-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = testdata("jsonl/no_new_version.jsonl");
    let jsonl = dir.join("out.jsonl").to_string_lossy().into_owned();
    let (status, out, err) = run_args(&["-s", &src, "-f", "jsonl", &jsonl]);
    assert_eq!((status, out.as_str()), (0, ""), "{err}");
    assert_eq!(read(&jsonl), read(&src));
    let rs = dir.join("out.rs").to_string_lossy().into_owned();
    let (status, _, err) = run_args(&["-s", &src, &rs]);
    assert_eq!(status, 0, "{err}");
    assert_eq!(read(&rs), read(&testdata("rust/no_new_version.rs")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn log_output() {
    let f = testdata("jsonl/no_new_version.jsonl");
    let (status, out, _, log) = run_with(&["-s", &f, "-f", "jsonl"], None);
    assert_eq!(status, 0);
    assert!(!out.is_empty() && !log.is_empty());
    let (status, out, _, log) = run_with(&["-s", &f, "-f", "jsonl", "-q"], None);
    assert_eq!(status, 0);
    assert!(!out.is_empty());
    assert!(log.is_empty(), "-q did not suppress log output");
}

#[test]
fn help_output() {
    let (status, _, err) = run_args(&["--help"]);
    assert_eq!(status, 0);
    assert!(err.contains("Usage:"), "{err}");
}

#[test]
fn could_not_read_jsonl_file() {
    for (file, want) in [
        ("this-file-does-not-exist.jsonl", "could not read file"),
        ("test.txt", "JSONL file name must end with \".jsonl\""),
        ("broken.jsonl", "could not parse line as JSON for action metadata"),
    ] {
        let (status, _, err) = run_args(&["-s", &testdata(&format!("jsonl/{file}"))]);
        assert_ne!(status, 0, "{file}");
        assert!(err.contains(want), "{file}: {err}");
    }
}

#[test]
fn could_not_create_output_file() {
    let out = testdata("this-dir-does-not-exit/foo.jsonl");
    let (status, _, err) = run_args(&["-s", &testdata("jsonl/no_new_version.jsonl"), "-f", "jsonl", &out]);
    assert_ne!(status, 0);
    assert!(err.contains("could not open file to output"), "{err}");
}

struct ErrWriter;
impl Write for ErrWriter {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("dummy error"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn write_error() {
    for format in ["rust", "jsonl"] {
        let (mut stderr, mut log) = (vec![], vec![]);
        let f = testdata("jsonl/no_new_version.jsonl");
        let args: Vec<String> = ["-s", &f, "-f", format].iter().map(|s| s.to_string()).collect();
        let status = new_gen(&mut ErrWriter, &mut stderr, &mut log).run(&args);
        assert_ne!(status, 0);
        assert!(String::from_utf8(stderr).unwrap().contains("dummy error"), "{format}");
    }
}

#[test]
fn invalid_command_args() {
    for (args, want) in [
        (&["-f", "foo"][..], "invalid value for -f option: foo"),
        (&["aaa.rs", "bbb.rs"][..], "this command takes one or zero argument but given: [aaa.rs bbb.rs]"),
        (&["-unknown-flag"][..], "flag provided but not defined: -unknown-flag"),
    ] {
        let (status, _, err) = run_args(args);
        assert_ne!(status, 0, "{args:?}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
}

#[test]
fn read_action_registry_error() {
    for (file, want) in [
        ("broken.json", "could not parse the local action registry file as JSON:"),
        ("oops-this-file-doesnt-exist.json", "could not read the file for actions registry:"),
    ] {
        let (status, _, err) = run_args(&["-d", "-r", &testdata(&format!("registry/{file}"))]);
        assert_eq!(status, 1, "{file}");
        assert!(err.contains(want), "{file}: {err}");
    }
}

#[test]
fn action_urls_and_specs() {
    let a = |slug: &str, path: &str, ext: &str| Registry {
        slug: slug.into(),
        path: path.into(),
        file_ext: ext.into(),
        ..Default::default()
    };
    assert_eq!(a("foo/bar", "", "").raw_url(RAW_BASE, "v1"), "https://raw.githubusercontent.com/foo/bar/v1/action.yml");
    assert_eq!(
        a("foo/bar", "/a/b", "").raw_url(RAW_BASE, "v1"),
        "https://raw.githubusercontent.com/foo/bar/v1/a/b/action.yml"
    );
    assert_eq!(
        a("foo/bar", "", "yaml").raw_url(RAW_BASE, "v1"),
        "https://raw.githubusercontent.com/foo/bar/v1/action.yaml"
    );
    assert_eq!(a("foo/bar", "", "").github_url("v1"), "https://github.com/foo/bar/tree/v1");
    assert_eq!(a("foo/bar", "/a/b", "").github_url("v1"), "https://github.com/foo/bar/tree/v1/a/b");
    assert_eq!(a("foo/bar", "", "").spec("v1"), "foo/bar@v1");
    assert_eq!(a("foo/bar", "/a/b", "").spec("v1"), "foo/bar/a/b@v1");
}

#[test]
fn outdated_and_runtimes() {
    assert!(is_outdated("actions/checkout@v1", "node20"));
    assert!(is_outdated("x/y@v1", "node16"));
    assert!(!is_outdated("x/y@v1", "node20"));
    assert!(!is_outdated("x/y@v1", "node+16"));
    assert!(!is_outdated("x/y@v1", "node999"));
    assert!(!is_outdated("x/y@v1", "Node16"));
    assert!(is_node_runtime("Node24"));
    assert!(!is_node_runtime("composite"));
    assert!(!is_node_runtime("node"));
}

/// A server of action.yml files on localhost: the paths of `found` answer 200 (with an empty action.yml), the others
/// 404, and every request `status` when it is set.
fn serve(found: &'static [&'static str], status: Option<u16>) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", server.server_addr().to_ip().unwrap());
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let code = status.unwrap_or(if found.contains(&req.url()) { 200 } else { 404 });
            let _ = req.respond(
                tiny_http::Response::from_string("name: test\nruns:\n  using: node24\n").with_status_code(code),
            );
        }
    });
    addr
}

const WRITE_REGISTRY_INPUT: &str = r#"[
    {
        "slug": "a/one",
        "tags": ["v1", "v2"],
        "next": "v3"
    },
    {
        "slug": "a/one",
        "path": "/sub",
        "tags": ["v2"],
        "next": "v3"
    },
    {
      "slug": "b/two",
      "tags": ["v1"],
      "next": "v2"
    },
    {
        "slug": "c/three",
        "tags": ["v1"],
        "next": "v1.2.3"
    },
    {
        "slug": "d/four",
        "tags": ["v1"],
        "next": "v2"
    }
]
"#;

/// Only a/one@v3, b/two@v2 and c/three@v1.2.3 exist. a/one/sub@v3 and d/four@v2 do not.
const RELEASES: &[&str] = &["/a/one/v3/action.yml", "/b/two/v2/action.yml", "/c/three/v1.2.3/action.yml"];

fn temp_registry(name: &str, content: &str) -> String {
    let dir = std::env::temp_dir().join(format!("xtask-registry-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("registry.json");
    std::fs::write(&f, content).unwrap();
    f.to_string_lossy().into_owned()
}

#[test]
fn detect_write_registry() {
    let base = serve(RELEASES, None);
    let f = temp_registry("write", WRITE_REGISTRY_INPUT);
    let (status, out, err, _) = run_with(&["-d", "-w", "-r", &f], Some(&base));
    assert_eq!(status, 0, "{err}");
    // Formatting is kept. The entry without a path is not confused with the entry of the same slug with a path.
    let want = WRITE_REGISTRY_INPUT
        .replace(
            "\"tags\": [\"v1\", \"v2\"],\n        \"next\": \"v3\"",
            "\"tags\": [\"v1\", \"v2\", \"v3\"],\n        \"next\": \"v4\"",
        )
        .replace("\"tags\": [\"v1\"],\n      \"next\": \"v2\"", "\"tags\": [\"v1\", \"v2\"],\n      \"next\": \"v3\"");
    assert_eq!(read(&f), want);
    for w in [
        "https://github.com/a/one/tree/v3".to_string(),
        format!("Added to {f}: a/one@v3"),
        format!("Added to {f}: b/two@v2"),
        format!("Not added automatically, update {f} by hand: c/three@v1.2.3"),
    ] {
        assert!(out.contains(&w), "{w:?} is not in stdout: {out:?}");
    }
    assert!(!out.contains("d/four") && !out.contains("a/one/sub"), "a release which does not exist is reported: {out}");
    // The updated registry is the new base: running again finds nothing new except the one which needs a human
    let (status, out, _, _) = run_with(&["-d", "-w", "-r", &f], Some(&base));
    assert_eq!(status, 0);
    assert!(!out.contains("Added to"), "a release was added twice: {out}");
}

#[test]
fn detect_without_write_exits_with_status_2() {
    let base = serve(RELEASES, None);
    let f = temp_registry("nowrite", WRITE_REGISTRY_INPUT);
    let (status, out, _, _) = run_with(&["-d", "-r", &f], Some(&base));
    assert_eq!(status, 2);
    assert!(out.contains("https://github.com/b/two/tree/v2"), "{out}");
    assert_eq!(read(&f), WRITE_REGISTRY_INPUT);
}

#[test]
fn detect_no_release() {
    let base = serve(&[], None);
    for f in ["no_new_version.json", "empty_next_version.json"] {
        let (status, out, _, _) = run_with(&["-d", "-r", &testdata(&format!("registry/{f}"))], Some(&base));
        assert_eq!((status, out.as_str()), (0, "No new release was found\n"), "{f}");
    }
}

#[test]
fn detect_error_bad_request() {
    let base = serve(&[], Some(400));
    let (status, _, err, _) = run_with(&["-d", "-r", &testdata("registry/empty_slug.json")], Some(&base));
    assert_eq!(status, 1);
    assert!(
        err.contains(&format!("head request for {base}//v2/action.yml was not successful: 400 Bad Request")),
        "{err}"
    );
}

#[test]
fn write_registry_needs_detect_and_registry() {
    for args in [&["-w", "-r", "registry.json"][..], &["-d", "-w"][..]] {
        let (status, _, err) = run_args(args);
        assert_eq!(status, 1, "{args:?}");
        assert!(err.contains("-w flag requires both -d and -r flags"), "{err}");
    }
}

#[test]
fn detect_write_registry_empty_tags() {
    let input = "[\n    {\n        \"slug\": \"a/one\",\n        \"tags\": [],\n        \"next\": \"v3\"\n    },\n    {\n        \"slug\": \"b/two\",\n        \"tags\": [ ],\n        \"next\": \"v2\"\n    }\n]\n";
    let base = serve(RELEASES, None);
    let f = temp_registry("empty", input);
    let (status, _, err, _) = run_with(&["-d", "-w", "-r", &f], Some(&base));
    assert_eq!(status, 0, "{err}");
    let want = input
        .replace("\"tags\": [],\n        \"next\": \"v3\"", "\"tags\": [\"v3\"],\n        \"next\": \"v4\"")
        .replace("\"tags\": [ ],\n        \"next\": \"v2\"", "\"tags\": [\"v2\"],\n        \"next\": \"v3\"");
    let have = read(&f);
    assert_eq!(have, want);
    serde_json::from_str::<Vec<Registry>>(&have).unwrap();
}

#[test]
fn detect_write_registry_invalid_result_is_not_written() {
    // Each entry is valid on its own but the array lacks a comma, so the result cannot be read back
    let input = "[\n    {\n        \"slug\": \"a/one\",\n        \"tags\": [\"v1\", \"v2\"],\n        \"next\": \"v3\"\n    }\n    {\n        \"slug\": \"d/four\",\n        \"tags\": [\"v1\"]\n    }\n]\n";
    let base = serve(RELEASES, None);
    let f = temp_registry("invalid", input);
    // The registry itself is invalid, so it is rejected before anything is written
    let (status, _, _, _) = run_with(&["-d", "-w", "-r", &f], Some(&base));
    assert_eq!(status, 1);
    assert_eq!(read(&f), input);
}

#[test]
fn register_new_releases_rejects_invalid_result() {
    let input = "[\n    {\n        \"slug\": \"a/one\",\n        \"tags\": [\"v1\", \"v2\"],\n        \"next\": \"v3\"\n    } trailing\n]";
    let found = [Registry {
        slug: "a/one".into(),
        tags: vec!["v1".into(), "v2".into()],
        next: "v3".into(),
        ..Default::default()
    }];
    let e = register_new_releases(input.as_bytes(), &found).unwrap_err();
    assert!(e.contains("not valid JSON"), "{e}");
}

#[test]
fn fetch_from_a_server() {
    let base = serve(&["/rhysd/action-setup-vim/v1/action.yml"], None);
    let f = temp_registry("fetch", r#"[{"slug": "rhysd/action-setup-vim", "tags": ["v1"], "skip_outputs": true}]"#);
    let (status, out, err, _) = run_with(&["-r", &f, "-f", "jsonl"], Some(&base));
    assert_eq!(status, 0, "{err}");
    assert!(out.starts_with(r#"{"spec":"rhysd/action-setup-vim@v1","metadata":{"name":"test","inputs":null,"outputs":null,"skip_inputs":false,"skip_outputs":true,"runs":{"using":"node24""#), "{out}");
    // A request which fails stops the run
    let f = temp_registry("notfound", r#"[{"slug": "rhysd/action-setup-vim", "tags": ["v1", "v2"]}]"#);
    let (status, _, err, _) = run_with(&["-r", &f], Some(&base));
    assert_eq!(status, 1);
    assert!(err.contains("request was not successful"), "{err}");
}

/// The tests of v2 which fetch the real action.yml files from GitHub.
#[test]
#[ignore = "needs the network"]
fn fetch_remote_yaml() {
    for (registry, want) in [("fetch.json", "fetched"), ("outdated.json", "outdated"), ("skip_both.json", "skip_both")]
    {
        let (status, out, err) = run_args(&["-r", &testdata(&format!("registry/{registry}"))]);
        assert_eq!(status, 0, "{registry}: {err}");
        assert_eq!(out, read(&testdata(&format!("rust/{want}.rs"))), "{registry}");
    }
    let (status, out, _) = run_args(&["-r", &testdata("registry/outdated.json"), "-f", "jsonl"]);
    assert_eq!(status, 0);
    assert_eq!(out, read(&testdata("jsonl/outdated.jsonl")));
    let (status, _, err) = run_args(&["-r", &testdata("registry/repo_not_found.json")]);
    assert_ne!(status, 0);
    assert!(err.contains("request was not successful"), "{err}");
    let (status, out, _) = run_args(&["-d", "-r", &testdata("registry/new_release.json")]);
    assert_eq!(status, 2);
    assert!(out.contains("https://github.com/rhysd/action-setup-vim/tree/v1"), "{out}");
}
