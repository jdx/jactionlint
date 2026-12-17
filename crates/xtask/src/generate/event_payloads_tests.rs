use super::*;

/// Two events of the real table are enough: pull_request_target has the payload of pull_request, and the universe
/// has the properties of the events which are not in the table, too.
const TEST_CONFIG: Config<'static> = Config {
    events: &[("pull_request", "pull_request"), ("pull_request_target", "pull_request"), ("push", "push")],
    extra_props: &[("push:head_commit", &["extra_field"])],
};

fn test_inputs() -> Inputs {
    let files: &[(&str, &str)] = &[
        (
            "pull_request/opened.schema.json",
            r#"{
  "type": "object",
  "properties": {
    "action": {"type": "string", "enum": ["opened"]},
    "number": {"type": "integer"},
    "Pull_Request": {
      "allOf": [
        {"$ref": "common/pull-request.schema.json"},
        {"type": "object", "properties": {"state": {"type": "string", "enum": ["open"]}, "merged_by": {"type": "null"}}}
      ]
    },
    "repository": {"$ref": "common/repository.schema.json"},
    "sender": {"$ref": "common/user.schema.json"},
    "changes": {"type": "object", "properties": {"title": {"type": "object", "properties": {"from": {"type": "string"}}}}}
  },
  "additionalProperties": false
}"#,
        ),
        (
            "pull_request/closed.schema.json",
            r#"{
  "type": "object",
  "properties": {
    "action": {"type": "string", "enum": ["closed"]},
    "pull_request": {"$ref": "common/pull-request.schema.json"},
    "label": {"oneOf": [{"type": "null"}, {"$ref": "common/label.schema.json"}]}
  }
}"#,
        ),
        (
            "push/event.schema.json",
            r#"{
  "type": "object",
  "properties": {
    "ref": {"type": "string"},
    "commits": {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}, "author": {"type": "object", "properties": {"name": {"type": "string"}, "deep": {"type": "object", "properties": {"x": {"type": "string"}}}}}}}},
    "head_commit": {"type": ["object", "null"], "properties": {"id": {"type": "string"}}},
    "repository": {"$ref": "common/repository.schema.json"},
    "pusher": {"type": "object", "properties": {"name": {"type": "string"}}},
    "labels": {"type": "array", "items": {"type": "string"}}
  }
}"#,
        ),
        (
            "ping/event.schema.json",
            r#"{"type": "object", "properties": {"zen": {"type": "string"}, "hook_id": {"type": "integer"}}}"#,
        ),
        (
            "common/pull-request.schema.json",
            r#"{
  "type": "object",
  "properties": {
    "id": {"type": "integer"},
    "title": {"type": "string"},
    "state": {"type": "string"},
    "user": {"$ref": "user.schema.json"},
    "head": {"type": "object", "properties": {"ref": {"type": "string"}, "repo": {"$ref": "repository.schema.json"}}},
    "labels": {"type": "array", "items": {"$ref": "label.schema.json"}},
    "payload": {"type": "object", "properties": {"a": {"type": "string"}}}
  },
  "additionalProperties": false
}"#,
        ),
        (
            "common/repository.schema.json",
            r#"{
  "type": "object",
  "properties": {
    "id": {"type": "integer"},
    "name": {"type": "string"},
    "full_name": {"type": "string"},
    "description": {"type": ["string", "null"]},
    "owner": {"$ref": "user.schema.json"},
    "custom": {"type": "object", "additionalProperties": {"type": "string"}}
  }
}"#,
        ),
        (
            "common/user.schema.json",
            r#"{"type": "object", "properties": {"login": {"type": "string"}, "id": {"type": "integer"}}}"#,
        ),
        (
            "common/label.schema.json",
            r#"{"type": "object", "properties": {"name": {"type": "string"}, "color": {"type": "string"}, "default": {"type": "boolean"}}}"#,
        ),
    ];
    let api = r##"{
  "info": {"version": "9.9.9"},
  "x-webhooks": {
    "pull-request-opened": {"post": {
      "x-github": {"subcategory": "pull_request"},
      "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/webhook-pull-request-opened"}}}}
    }},
    "push": {"post": {
      "x-github": {"subcategory": "push"},
      "requestBody": {"content": {"application/json": {"schema": {"type": "object", "properties": {
        "enterprise": {"type": "object", "properties": {"slug": {"type": "string"}}},
        "ref": {"type": "string"}
      }}}}}
    }},
    "installation-created": {"post": {
      "x-github": {"subcategory": "installation"},
      "requestBody": {"content": {"application/json": {"schema": {"type": "object", "properties": {"installation": {"type": "object"}}}}}}
    }}
  },
  "components": {"schemas": {
    "webhook-pull-request-opened": {"type": "object", "properties": {
      "action": {"type": "string"},
      "pull_request": {"$ref": "#/components/schemas/pull-request-webhook"}
    }},
    "pull-request-webhook": {"type": "object", "properties": {
      "title": {"type": "string"},
      "auto_merge": {"type": "object", "properties": {"enabled_by": {"type": "string"}}}
    }}
  }}
}"##;
    Inputs {
        octokit: files.iter().map(|(k, v)| (k.to_string(), v.as_bytes().to_vec())).collect(),
        api: parse_object(api.as_bytes()).unwrap(),
        octokit_commit: "abc123".into(),
        api_version: "9.9.9".into(),
    }
}

fn golden_path() -> std::path::PathBuf {
    util::repo_root().join("scripts/generate-event-payloads/testdata/payload_data.rs")
}

/// With `JACTIONLINT_UPDATE_GOLDEN=1` the test writes the golden file.
#[test]
fn generate_golden() {
    let got = generate(&test_inputs(), &TEST_CONFIG).unwrap();
    if std::env::var_os("JACTIONLINT_UPDATE_GOLDEN").is_some() {
        std::fs::write(golden_path(), &got).unwrap();
    }
    let want = std::fs::read_to_string(golden_path()).unwrap().replace("\r\n", "\n");
    assert_eq!(got, want, "the output differs from {} (run with JACTIONLINT_UPDATE_GOLDEN=1)", golden_path().display());
}

#[test]
fn generate_is_deterministic() {
    let first = generate(&test_inputs(), &TEST_CONFIG).unwrap();
    for _ in 0..5 {
        assert_eq!(generate(&test_inputs(), &TEST_CONFIG).unwrap(), first);
    }
}

#[test]
fn generate_shapes() {
    let src = generate(&test_inputs(), &TEST_CONFIG).unwrap();
    for want in [
        // The properties of the actions of both sources are merged, and names are lower case
        "pull_request:",
        "action",
        "number",
        "label:",
        "auto_merge",
        // pull_request_target has the payload of pull_request
        r#"("pull_request_target", "=pull_request")"#,
        // The extra properties are added where they are said to be
        "extra_field",
        // The universe has the events which are not in the table
        "zen",
        "hook_id",
        "installation",
        "client_payload",
        "schedule",
    ] {
        assert!(src.contains(want), "{want:?} is not in the output:\n{src}");
    }
    for unwanted in [
        "Pull_Request",
        // The contents of accounts are not looked into
        "login",
        // Arbitrary objects and what is deeper than MAX_LEVELS are not looked into
        "x:",
        "a:",
    ] {
        assert!(!src.contains(unwanted), "{unwanted:?} is in the output:\n{src}");
    }
    // The header says where the shapes come from
    for want in ["cargo xtask event-payloads", "abc123", "9.9.9", "MIT licence"] {
        assert!(src.contains(want), "the header lacks {want:?}");
    }
}

#[test]
fn generate_errors() {
    type Break = Box<dyn Fn(&mut Inputs)>;
    let cases: Vec<(&str, Break)> = vec![
        (
            "event without schemas",
            Box::new(|i| {
                i.octokit.remove("push/event.schema.json");
                i.api["x-webhooks"].as_object_mut().unwrap().remove("push");
            }),
        ),
        (
            "missing reference",
            Box::new(|i| {
                i.octokit.insert(
                    "common/user.schema.json".into(),
                    br#"{"type": "object", "properties": {"x": {"$ref": "nowhere.schema.json"}}}"#.to_vec(),
                );
                i.octokit.insert(
                    "common/repository.schema.json".into(),
                    br#"{"type": "object", "properties": {"owner": {"$ref": "user.schema.json"}}}"#.to_vec(),
                );
            }),
        ),
        (
            "broken json",
            Box::new(|i| {
                i.octokit.insert("common/label.schema.json".into(), b"{".to_vec());
            }),
        ),
        (
            "name which cannot be written",
            Box::new(|i| {
                i.octokit.insert(
                    "push/event.schema.json".into(),
                    br#"{"type": "object", "properties": {"a,b": {"type": "string"}}}"#.to_vec(),
                );
            }),
        ),
        (
            "webhook without event",
            Box::new(|i| {
                i.api["x-webhooks"]["push"] = serde_json::json!({"post": {}});
            }),
        ),
    ];
    for (name, modify) in cases {
        let mut i = test_inputs();
        modify(&mut i);
        if let Ok(out) = generate(&i, &TEST_CONFIG) {
            panic!("{name}: want an error but got the output:\n{out}");
        }
    }
}

#[test]
fn recursive_reference_is_an_error() {
    let mut i = test_inputs();
    i.octokit.insert("common/label.schema.json".into(), br#"{"$ref": "label.schema.json"}"#.to_vec());
    assert!(generate(&i, &TEST_CONFIG).is_err());
}

/// The keys of the schemas and the references between them are `/`-separated on every platform, as the old
/// generator joined them with `path.Join(path.Dir(base), ref)`: on Windows a native join would look up
/// `pull_request\closed.schema.json`, which is not a key.
#[test]
fn octokit_references_are_slash_separated() {
    let mut files = OctokitFiles::new();
    for k in [
        "common/user.schema.json",
        "pull_request/closed.schema.json",
        "pull_request/a\\b.schema.json",
        "top.schema.json",
    ] {
        files.insert(k.into(), b"{}".to_vec());
    }
    let o = Octokit(&files);
    for (base, reference, want) in [
        ("pull_request/opened.schema.json", "closed.schema.json", "pull_request/closed.schema.json"),
        ("pull_request/opened.schema.json", "./closed.schema.json", "pull_request/closed.schema.json"),
        ("pull_request/opened.schema.json", "../top.schema.json", "top.schema.json"),
        ("pull_request/opened.schema.json", "common/user.schema.json", "common/user.schema.json"),
        ("common/pull-request.schema.json", "user.schema.json", "common/user.schema.json"),
        ("top.schema.json", "pull_request/closed.schema.json", "pull_request/closed.schema.json"),
        // `\\` is a character of the name, not a separator.
        ("pull_request/opened.schema.json", "a\\b.schema.json", "pull_request/a\\b.schema.json"),
    ] {
        match o.resolve(base, reference) {
            Ok((_, p)) => assert_eq!(p, want, "{base} + {reference}"),
            Err(e) => panic!("{base} + {reference}: {e}"),
        }
    }
}

fn obj(names: &[&str]) -> Rc<Node> {
    let mut n = Node::new(Kind::Object);
    for k in names {
        n.props.insert(k.to_string(), any_node());
    }
    Rc::new(n)
}

fn array(elem: Rc<Node>) -> Rc<Node> {
    let mut n = Node::new(Kind::Array);
    n.elem = Some(elem);
    Rc::new(n)
}

#[test]
fn merge_cases() {
    let null = || Rc::new(Node::new(Kind::Null));
    type Case = (Option<Rc<Node>>, Option<Rc<Node>>, Kind, usize);
    let cases: Vec<Case> = vec![
        (Some(obj(&["a"])), Some(obj(&["b"])), Kind::Object, 2),
        (Some(obj(&["a"])), Some(null()), Kind::Object, 1),
        (Some(null()), Some(obj(&["a"])), Kind::Object, 1),
        (Some(obj(&["a"])), Some(any_node()), Kind::Any, 0),
        (Some(array(obj(&["a"]))), Some(array(obj(&["b"]))), Kind::Array, 0),
        (Some(array(obj(&["a"]))), Some(obj(&["b"])), Kind::Any, 0),
        (None, Some(obj(&["a"])), Kind::Object, 1),
    ];
    for (i, (a, b, kind, n)) in cases.into_iter().enumerate() {
        let got = merge(a, b).unwrap();
        assert_eq!((got.kind, got.props.len()), (kind, n), "case {i}");
        if kind == Kind::Array {
            assert_eq!(got.elem.as_ref().unwrap().props.len(), 2, "case {i}: the elements are merged");
        }
    }
    // merge does not change its arguments
    let (a, b) = (obj(&["a"]), obj(&["b"]));
    merge(Some(a.clone()), Some(b.clone()));
    assert_eq!((a.props.len(), b.props.len()), (1, 1));
}

#[test]
fn wrap_keeps_the_text() {
    let long = "abcdefghij,".repeat(30);
    let got = wrap(&long, "\t");
    assert_eq!(got.replace(['\n', '\t'], ""), long);
    for l in got.split('\n') {
        assert!(l.len() <= LINE_WIDTH + 12, "line is too long: {}", l.len());
    }
}

fn tarball(global_comment: Option<&str>, files: &[(&str, &str)]) -> Vec<u8> {
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(vec![], flate2::Compression::default()));
    if let Some(c) = global_comment {
        let record = format!(" comment={c}\n");
        let record = format!("{}{record}", record.len() + (record.len() + 1).to_string().len());
        let mut h = tar::Header::new_ustar();
        h.set_path("pax_global_header").unwrap();
        h.set_entry_type(tar::EntryType::XGlobalHeader);
        h.set_size(record.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append(&h, record.as_bytes()).unwrap();
    }
    for (name, body) in files {
        let mut h = tar::Header::new_ustar();
        h.set_path(name).unwrap();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_cksum();
        b.append(&h, body.as_bytes()).unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

#[test]
fn read_tarball_cases() {
    let files = [
        ("webhooks-0123abc/payload-schemas/api.github.com/push/event.schema.json", "{}"),
        ("webhooks-0123abc/payload-schemas/api.github.com/common/user.schema.json", "{}"),
        ("webhooks-0123abc/payload-schemas/index.mts", "x"),
        ("webhooks-0123abc/README.md", "x"),
    ];
    let (fs, commit) = read_tarball(&tarball(Some("feedbeef0123"), &files)).unwrap();
    assert_eq!(commit, "feedbeef0123");
    assert_eq!(fs.keys().collect::<Vec<_>>(), ["common/user.schema.json", "push/event.schema.json"]);
    assert!(read_tarball(b"not a tarball").is_err());
    // Without the comment, the commit is in the name of the directory
    let (_, commit) = read_tarball(&tarball(None, &files[..1])).unwrap();
    assert_eq!(commit, "0123abc");
}

#[test]
fn run_writes_only_when_the_input_is_good() {
    let dir = std::env::temp_dir().join(format!("xtask-payloads-{}", std::process::id()));
    let schemas = dir.join("schemas");
    std::fs::create_dir_all(&schemas).unwrap();
    let dst = dir.join("out.rs");
    std::fs::write(&dst, "old").unwrap();
    std::fs::write(schemas.join("x.schema.json"), "{}").unwrap();
    let api = dir.join("api.json");
    std::fs::write(&api, r#"{"info": {"version": "1"}, "x-webhooks": {}}"#).unwrap();
    let arg = |p: &Path| p.to_string_lossy().into_owned();
    // A failed run leaves the output as it is: the events have no schema
    assert!(run(&[arg(&schemas), arg(&api), arg(&dst)], &mut vec![]).is_err());
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "old");
    assert!(run(&["a".into(), "b".into()], &mut vec![]).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
