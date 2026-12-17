//! The tests of action_metadata_test.go.

use super::*;
use std::sync::Mutex as StdMutex;

fn testdir() -> String {
    gopath::clean(&format!("{}/../../testdata/action_metadata", env!("CARGO_MANIFEST_DIR")))
}

fn input(name: &str, required: bool, deprecated: bool, msg: &str) -> ActionMetadataInput {
    ActionMetadataInput { name: name.into(), required, deprecated, deprecation_message: msg.into() }
}

/// `testGetWantedActionMetadata`.
fn wanted() -> ActionMetadata {
    let mut inputs = IndexMap::new();
    inputs.insert("name".to_string(), input("name", false, false, ""));
    inputs.insert("message".to_string(), input("message", true, false, ""));
    inputs.insert("addition".to_string(), input("addition", false, false, ""));
    let mut outputs = IndexMap::new();
    outputs.insert("user_id".to_string(), ActionMetadataOutput { name: "user_id".into() });
    ActionMetadata {
        name: "My action".into(),
        description: "my action".into(),
        inputs: Some(inputs),
        outputs: Some(outputs),
        runs: ActionMetadataRuns { using: "node20".into(), main: "index.js".into(), ..Default::default() },
        ..Default::default()
    }
}

/// Compares without the unexported fields, as `testDiffActionMetadata` does.
fn same(want: &ActionMetadata, have: &ActionMetadata) {
    let mut have = have.clone();
    have.dir = String::new();
    have.file = String::new();
    assert_eq!(*want, have);
}

fn check_path(spec: &str, m: &ActionMetadata) {
    let d = gopath::join(&[&testdir(), spec]);
    let want = ["action.yml", "action.yaml"]
        .iter()
        .map(|f| gopath::join(&[&d, f]))
        .find(|p| std::path::Path::new(p).exists())
        .expect("metadata file exists");
    assert_eq!(m.path(), want, "{spec}");
    assert_eq!(m.dir(), gopath::dir(&want), "{spec}");
}

#[test]
fn find_metadata_ok() {
    let c = LocalActionsCache::new(&testdir(), None);

    let mut empty = wanted();
    empty.inputs = None;
    empty.outputs = None;

    let mut upper = wanted();
    for i in upper.inputs.as_mut().unwrap().values_mut() {
        i.name = i.name.to_uppercase();
    }
    for o in upper.outputs.as_mut().unwrap().values_mut() {
        o.name = o.name.to_uppercase();
    }

    let mut branding = wanted();
    branding.branding = ActionMetadataBranding { icon: "edit".into(), color: "white".into() };

    let mut node24 = wanted();
    node24.runs.using = "node24".into();

    let mut deprecated = wanted();
    for i in deprecated.inputs.as_mut().unwrap().values_mut() {
        i.deprecated = true;
        i.deprecation_message = "This is deprecated".into();
    }

    let docker = ActionMetadata {
        name: "My action".into(),
        description: "my action".into(),
        runs: ActionMetadataRuns { using: "docker".into(), image: "Dockerfile".into(), ..Default::default() },
        ..Default::default()
    };
    let composite = ActionMetadata {
        name: "My action".into(),
        description: "my action".into(),
        runs: ActionMetadataRuns { using: "composite".into(), ..Default::default() },
        ..Default::default()
    };

    for (spec, want, ignore_steps) in [
        ("./action-yml", wanted(), false),
        ("./action-yaml", wanted(), false),
        ("./empty", empty, false),
        ("./uppercase", upper, false),
        ("./docker", docker, false),
        ("./composite", composite, true),
        ("./branding", branding, false),
        ("./node24", node24, false),
        ("./deprecated", deprecated, false),
    ] {
        for i in 0..3 {
            let (have, cached) = c.find_metadata(spec).unwrap();
            let have = have.unwrap_or_else(|| panic!("{spec}: metadata is nil"));
            assert_eq!(cached, i > 0, "{spec}");
            let mut have2 = (*have).clone();
            if ignore_steps {
                assert!(have2.runs.steps.as_ref().is_some_and(|s| s.len() == 1));
                have2.runs.steps = None;
            }
            same(&want, &have2);
            check_path(spec, &have);
        }
    }
}

#[test]
fn find_concurrently() {
    let c = LocalActionsCache::new(&testdir(), None);
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..10).map(|_| s.spawn(|| c.find_metadata("./action-yml"))).collect();
        for h in hs {
            let (m, _) = h.join().unwrap().unwrap();
            same(&wanted(), &m.unwrap());
        }
    });
    let (_, cached) = c.find_metadata("./action-yml").unwrap();
    assert!(cached);
}

#[test]
fn parsing_skipped() {
    let cases = [
        (LocalActionsCache::null(None), "./action"),
        (LocalActionsCache::new("", None), "actions/checkout@v4"),
        (LocalActionsCache::new(&testdir(), None), "./this-action-does-not-exist"),
        (LocalActionsCache::new(&testdir(), None), "actions/checkout@v2"),
        (LocalActionsCache::new(&testdir(), None), "docker://example.com/foo/bar"),
    ];
    for (c, spec) in cases {
        let (m, cached) = c.find_metadata(spec).unwrap();
        assert!(m.is_none(), "{spec}");
        assert!(!cached, "{spec}");
    }
}

#[test]
fn log_cache_hit() {
    let logs: Arc<StdMutex<String>> = Arc::default();
    let l = logs.clone();
    let dbg: DebugLog = Arc::new(move |s: &str| l.lock().unwrap().push_str(s));
    let c = LocalActionsCache::new(&testdir(), Some(dbg));
    for _ in 0..2 {
        let (m, _) = c.find_metadata("./action-yml").unwrap();
        same(&wanted(), &m.unwrap());
    }
    let logs = logs.lock().unwrap();
    let lines: Vec<&str> = logs.trim().split('\n').collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let dir = gopath::join(&[&testdir(), "action-yml"]);
    assert!(lines[0].contains(&format!("New metadata parsed from action {dir}")), "{}", lines[0]);
    assert!(lines[1].contains("Cache hit for ./action-yml"), "{}", lines[1]);
}

#[test]
fn broken_metadata() {
    let c = LocalActionsCache::new(&testdir(), None);
    let e = c.find_metadata("./broken").unwrap_err();
    assert!(e.contains("could not parse action metadata"), "{e}");
    // The second search is no error, so that the same error is not reported from several rules
    let (m, cached) = c.find_metadata("./broken").unwrap();
    assert!(m.is_none());
    assert!(cached);
    // Lookup returns it every time
    assert_eq!(c.lookup("./broken").unwrap_err(), e);
    assert_eq!(c.lookup("$/broken").unwrap_err(), e);
    // One slash at the end of the path is removed from the message, as v2's strings.TrimSuffix removes it
    for (spec, shown) in [("./broken/", "\"./broken\""), ("./broken//", "\"./broken/\"")] {
        let c = LocalActionsCache::new(&testdir(), None);
        let e = c.find_metadata(spec).unwrap_err();
        assert!(e.starts_with(&format!("could not parse action metadata in {shown}: ")), "{spec}: {e}");
    }
}

/// Workers which look up the same broken action at once all see its error: the cache never shows an invalid entry
/// without the error, as the lock of v2's `writeInvalid` ensures.
#[test]
fn broken_metadata_from_several_threads() {
    for _ in 0..200 {
        let c = LocalActionsCache::new(&testdir(), None);
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    barrier.wait();
                    let r = c.lookup("./broken");
                    assert!(r.is_err(), "a broken action was looked up as {r:?}");
                });
            }
        });
    }
}

#[test]
fn duplicate_inputs_outputs() {
    let c = LocalActionsCache::new(&testdir(), None);
    for (spec, want) in
        [("./input-duplicate", "input \"FOO\" is duplicated"), ("./output-duplicate", "output \"FOO\" is duplicated")]
    {
        let e = c.find_metadata(spec).unwrap_err();
        assert!(e.contains(want), "{e}");
    }
}

#[test]
fn shares_entry_between_uses_forms() {
    for (writes, reads) in [
        ("./action-yml", "./action-yml"),
        ("$/action-yml", "$/action-yml"),
        ("./action-yml", "$/action-yml"),
        ("$/action-yml", "./action-yml"),
    ] {
        let c = LocalActionsCache::new(&testdir(), None);
        let (w, cached) = c.find_metadata(writes).unwrap();
        assert!(!cached);
        let w = w.unwrap();
        same(&wanted(), &w);
        check_path("action-yml", &w);
        let (r, cached) = c.find_metadata(reads).unwrap();
        assert!(cached);
        assert!(Arc::ptr_eq(&w, &r.unwrap()), "{reads} did not hit the entry of {writes}");
    }
}

#[test]
fn cache_factory() {
    let mut f = LocalActionsCacheFactory::new(None);
    let c1 = f.get_cache(Some("path/to/project1"));
    let c2 = f.get_cache(Some("path/to/project2"));
    assert!(!Arc::ptr_eq(&c1, &c2));
    let c3 = f.get_cache(Some("path/to/project1"));
    assert!(Arc::ptr_eq(&c1, &c3));
    assert!(f.get_cache(None).root().is_none());
}

#[test]
fn siblings_are_shared() {
    #[derive(Default)]
    struct S(StdMutex<u32>);
    let c = LocalActionsCache::null(None);
    *c.siblings::<S>().0.lock().unwrap() += 1;
    assert_eq!(*c.siblings::<S>().0.lock().unwrap(), 1);
}

#[test]
fn unmarshal_ok() {
    let (m, errs) = unmarshal(b"name: Test").unwrap();
    assert!(errs.is_empty());
    assert_eq!(m, ActionMetadata { name: "Test".into(), ..Default::default() });

    let src = "name: Test\ninputs:\n  input1:\n    description: test\n  input2:\n    description: test\n    required: false\n  input3:\n    description: test\n    required: true\n    default: 'default'\n  input4:\n    description: test\n    required: false\n    default: 'default'\n  input5:\n    description: test\n    required: true\n  input_snake-case:\n    description: test\n  camelCaseInput:\n    description: test\n";
    let m = decode_action_metadata(src.as_bytes(), false).unwrap();
    let have: Vec<_> = m.inputs().map(|(k, v)| (k.as_str(), v.name.as_str(), v.required, v.deprecated)).collect();
    assert_eq!(
        have,
        [
            ("input1", "input1", false, false),
            ("input2", "input2", false, false),
            ("input3", "input3", false, false),
            ("input4", "input4", false, false),
            ("input5", "input5", true, false),
            ("input_snake-case", "input_snake-case", false, false),
            ("camelcaseinput", "camelCaseInput", false, false),
        ]
    );

    let m = decode_action_metadata(
        b"name: Test\noutputs:\n  output1:\n    description: test\n  output2:\n    description: test\n",
        false,
    )
    .unwrap();
    assert_eq!(
        m.outputs().map(|(k, v)| (k.as_str(), v.name.as_str())).collect::<Vec<_>>(),
        [("output1", "output1"), ("output2", "output2")]
    );

    let src = "name: Test\ninputs:\n  input1:\n    description: test\n    deprecationMessage: foo\n  input2:\n    description: test\n    deprecationMessage: ' foo bar '\n    required: true\n  input3:\n    description: test\n    deprecationMessage:\n  input4:\n    description: test\n    deprecationMessage: ''\n";
    let m = decode_action_metadata(src.as_bytes(), false).unwrap();
    let have: Vec<_> = m.inputs().map(|(_, v)| v.clone()).collect();
    assert_eq!(
        have,
        [
            input("input1", false, true, "foo"),
            input("input2", true, true, "foo bar"),
            input("input3", false, true, ""),
            input("input4", false, true, ""),
        ]
    );
}

/// The messages of v2's `decodeActionMetadata`, taken from v2.
#[test]
fn decode_errors_like_v2() {
    for (src, want) in [
        (
            "name: Test\ninputs: \"foo\"",
            Some("line 2: yaml: inputs must be mapping node but scalar node was found at line 2, column 9"),
        ),
        (
            "name: Test\ninputs:\n  input1: \"foo\"",
            Some("line 3: cannot construct !!str `foo` into jactionlint.actionInputMetadata"),
        ),
        (
            "name: Test\ninputs:\n  input1:\n    required: abc\n    default: [1]\n",
            Some(
                "yaml: construct errors: line 4: cannot construct !!str `abc` into bool; line 5: cannot construct !!seq into string",
            ),
        ),
        (
            "name: Test\ninputs:\n  input1:\n    foo: bar\n  FOO:\n    x: y\n",
            Some("line 3: unexpected key \"x\" for definition of input \"FOO\""),
        ),
        ("name: Test\ninputs:\n  a: {}\n  A: {}\n", Some("line 3: input \"A\" is duplicated")),
        ("name: Test\noutputs:\n  a: {}\n  A: {}\n", Some("line 3: output \"A\" is duplicated")),
        (
            "name: [1]\ndescription: {a: 1}\n",
            Some(
                "yaml: construct errors: line 1: cannot construct !!seq into string; line 2: cannot construct !!map into string",
            ),
        ),
        ("name: x\nname: y\n", Some("line 2: mapping key \"name\" already defined at line 1")),
        (
            "name: x\nruns:\n  using: 1\n  steps: 3\n  args: {}\n  env: []\n",
            Some(
                "yaml: construct errors: line 4: cannot construct !!int `3` into []interface {}; line 5: cannot construct !!map into []interface {}; line 6: cannot construct !!seq into map[string]interface {}",
            ),
        ),
        ("foo", Some("line 1: cannot construct !!str `foo` into jactionlint.ActionMetadata")),
        ("- a", Some("line 1: cannot construct !!seq into jactionlint.ActionMetadata")),
        ("", None),
        ("name: 2001-01-01\n", Some("line 1: cannot construct !!timestamp `2001-01-01` into string")),
        ("name: ~\ndescription: true\nruns:\n  main: 1.5\n", None),
        (
            "inputs:\n  a:\n    required: 2001-01-01\n",
            Some("line 3: cannot construct !!timestamp `2001-01-01` into bool"),
        ),
        (
            "inputs:\n  a: [1]\noutputs: 3\n",
            Some(
                "yaml: construct errors: line 2: cannot construct !!seq into jactionlint.actionInputMetadata; line 3: yaml: outputs must be mapping node but scalar node was found at line 3, column 10",
            ),
        ),
        ("inputs:\n  a:\n    deprecationMessage: [x]\n", Some("line 3: cannot construct !!seq into string")),
        ("x: &a {name: n}\n<<: *a\n", None),
        ("branding: 3\n", Some("line 1: cannot construct !!int `3` into jactionlint.ActionMetadataBranding")),
        ("runs: 3\n", Some("line 1: cannot construct !!int `3` into jactionlint.ActionMetadataRuns")),
    ] {
        let have = decode_action_metadata(src.as_bytes(), false);
        assert_eq!(have.as_ref().err().map(String::as_str), want, "{src:?}");
    }
    let m = decode_action_metadata(b"x: &a {name: n}\n<<: *a\n", false).unwrap();
    assert_eq!(m.name, "n");
    let m = decode_action_metadata(b"name: ~\ndescription: true\nruns:\n  main: 1.5\n", false).unwrap();
    assert_eq!((m.name.as_str(), m.description.as_str(), m.runs.main.as_str()), ("", "true", "1.5"));
    let m = decode_action_metadata(b"inputs: \n  a: \n    required: yes\n  b:\n    required: true\n    default: ~\n  c:\n    required: true\n    default: \"\"\n", false).unwrap();
    assert_eq!(m.inputs().map(|(_, i)| i.required).collect::<Vec<_>>(), [true, true, false]);
}

#[test]
fn lenient_decoding() {
    let src = b"name: Test\ninputs:\n  input1:\n    type: string\n";
    assert!(decode_action_metadata(src, false).is_err());
    let m = decode_action_metadata(src, true).unwrap();
    assert_eq!(m.input("input1").map(|i| i.name.as_str()), Some("input1"));
}

/// `runs.env` is a `map[string]any` of v2, into which yaml.v4 merges the mappings of a `<<` key; the outputs and
/// messages are taken from v2.
#[test]
fn env_merge_keys() {
    let env = |src: &str| decode_action_metadata(src.as_bytes(), false).map(|m| m.runs.env);
    let s = |k: &str, v: &str| (k.to_string(), Any::Str(v.to_string()));
    assert_eq!(
        env("x: &e {A: a, B: b}\nruns:\n  env:\n    <<: *e\n    B: own\n    C: c\n"),
        Ok(Some(vec![s("B", "own"), s("C", "c"), s("A", "a")]))
    );
    assert_eq!(env("runs:\n  env:\n    <<: [{A: a}, {A: z, D: d}]\n"), Ok(Some(vec![s("A", "a"), s("D", "d")])));
    assert_eq!(env("runs:\n  env:\n    '<<': x\n"), Ok(Some(vec![s("<<", "x")])));
    assert_eq!(
        env("runs:\n  env:\n    <<: 3\n"),
        Err("go-yaml load error in constructor at L3.C9: map merge requires map or sequence of maps as the value"
            .into())
    );
    assert_eq!(
        env("runs:\n  env:\n    <<: [{A: a}, 3]\n  using: [1]\n"),
        Err("go-yaml load error in constructor at L3.C18: map merge requires map or sequence of maps as the value"
            .into())
    );
    // The error stops the decoding: the error of `name` before it is not reported
    assert_eq!(
        decode_action_metadata(b"name: [1]\nruns:\n  <<: 3\n", false).err().as_deref(),
        Some("go-yaml load error in constructor at L3.C7: map merge requires map or sequence of maps as the value")
    );
}

/// A merge whose value is not a mapping inside a value decoded into `any` (a step of a composite action, a value of
/// `env`) stops the decoding as it does in v2; the messages are taken from v2.
#[test]
fn merge_errors_inside_any_values() {
    let err = |src: &str| decode_action_metadata(src.as_bytes(), false).err();
    assert_eq!(
        err("name: x\ndescription: d\nruns:\n  using: composite\n  steps: [{<<: 3}]\n").as_deref(),
        Some("go-yaml load error in constructor at L5.C16: map merge requires map or sequence of maps as the value")
    );
    assert_eq!(
        err("name: x\ndescription: d\nruns:\n  using: node20\n  main: i.js\n  env: {A: {<<: [1]}}\n").as_deref(),
        Some("go-yaml load error in constructor at L6.C18: map merge requires map or sequence of maps as the value")
    );
    // and the lenient decoding does not accept it
    assert!(decode_action_metadata(b"runs:\n  using: composite\n  steps: [{<<: 3}]\n", true).is_err());
}

/// yaml.v4 decodes the values of a mapping before it merges the mappings of its `<<`, and the first merge which is
/// not a mapping stops the decoding, wherever it is: in a struct or in a value decoded into `any`. The messages are
/// taken from v2.
#[test]
fn first_merge_error_stops_the_decoding() {
    let err = |src: &str| decode_action_metadata(src.as_bytes(), false).err();
    let at = |l: usize, c: usize| {
        Some(format!(
            "go-yaml load error in constructor at L{l}.C{c}: map merge requires map or sequence of maps as the value"
        ))
    };
    // The merge of "branding" is met before the steps of "runs"
    assert_eq!(err("name: [x]\nbranding:\n  <<: 3\nruns:\n  using: composite\n  steps: [{<<: 2}]\n"), at(3, 7));
    // The steps of "runs" are decoded before its own merge
    assert_eq!(err("runs:\n  <<: 1\n  using: composite\n  steps: [{<<: 2}]\n"), at(4, 16));
    // The mappings of a merge before the one which is not a mapping are merged first
    assert_eq!(err("runs:\n  using: composite\n  <<: [{steps: [{<<: 5}]}, 3]\n"), at(3, 22));
    assert_eq!(err("branding:\n  <<: [{icon: [1]}, 3]\n"), at(2, 21));
    assert_eq!(err("branding:\n  <<: {<<: 7, icon: x}\n  color: [1]\n"), at(2, 12));
}

/// A merge which is not a mapping in the definition of an input stops the decode of that definition alone (its
/// `v.Decode`), whose error yaml.v4 reports at the line of "inputs" with the other errors of the file. The messages
/// are taken from v2.
#[test]
fn merge_errors_in_inputs() {
    let err = |src: &str| decode_action_metadata(src.as_bytes(), false).err();
    let merge = "go-yaml load error in constructor at";
    assert_eq!(
        err("name: a\ninputs:\n  x:\n    <<: 1\n    required: true\n").as_deref(),
        Some(format!("line 3: {merge} L4.C9: map merge requires map or sequence of maps as the value").as_str())
    );
    assert_eq!(
        err("name: [x]\ninputs:\n  x:\n    <<: 1\n").as_deref(),
        Some(
            format!(
                "yaml: construct errors: line 1: cannot construct !!seq into string; line 3: {merge} L4.C9: map merge \
                 requires map or sequence of maps as the value"
            )
            .as_str()
        )
    );
    // The errors of the definition before the merge are not reported, nor is an unexpected key of another input
    assert_eq!(
        err("inputs:\n  y:\n    type: string\n  x:\n    required: [1]\n    <<: [{required: abc}, 3]\n").as_deref(),
        Some(format!("line 2: {merge} L6.C27: map merge requires map or sequence of maps as the value").as_str())
    );
    assert!(decode_action_metadata(b"inputs:\n  x:\n    <<: 1\n", true).is_err());
}

/// yaml.v4 decodes the key and then the value of each field of a struct, then the mappings of its merge (`<<`) as it
/// reaches them, checking each for keys written twice then. The errors are joined in that order; the messages are
/// taken from v2.
#[test]
fn errors_in_the_order_of_v2() {
    let err = |src: &str| decode_action_metadata(src.as_bytes(), false).err();
    let seq = "cannot construct !!seq into string";
    for (src, want) in [
        ("runs:\n  using: [x]\n  ? [k]\n  : v\n  main: [y]\n", format!("line 2: {seq}; line 3: {seq}; line 5: {seq}")),
        (
            "runs:\n  using: [x]\n  <<: {main: [z], ? [k]: v}\n  pre: [y]\n",
            format!("line 2: {seq}; line 4: {seq}; line 3: {seq}; line 3: {seq}"),
        ),
        (
            "runs:\n  using: [x]\n  <<: {main: [z], main: [w]}\n  pre: [y]\n",
            format!("line 2: {seq}; line 4: {seq}; line 3: mapping key \"main\" already defined at line 3"),
        ),
        (
            "runs:\n  using: [x]\n  <<: [{main: [z], <<: {pre: [q]}}, {post: [r]}]\n  image: [y]\n",
            format!("line 2: {seq}; line 4: {seq}; line 3: {seq}; line 3: {seq}; line 3: {seq}"),
        ),
        (
            "runs:\n  using: [x]\n  env: {<<: {a: 1, a: 2}, b: 3}\n  image: [y]\n",
            format!("line 2: {seq}; line 3: mapping key \"a\" already defined at line 3; line 4: {seq}"),
        ),
        (
            "runs:\n  2001-01-01: x\n  using: [x]\n",
            format!("line 2: cannot construct !!timestamp `2001-01-01` into string; line 3: {seq}"),
        ),
    ] {
        assert_eq!(err(src), Some(format!("yaml: construct errors: {want}")), "{src:?}");
    }
}

/// An alias inside the node of its own anchor is followed as yaml.v4 follows it: decoding the node again into a value
/// which contains the alias stops the decode, while a value which does not reach the alias again (a string, or a
/// field which the struct does not have) is decoded or reported as any other. The messages are taken from v2.
#[test]
fn recursive_aliases_like_v2() {
    let err = |src: &str| decode_action_metadata(src.as_bytes(), false).err();
    let itself = |l: usize, c: usize, a: &str| {
        Some(format!("go-yaml load error in composer at L{l}.C{c}: anchor '{a}' value contains itself"))
    };
    for (src, want) in [
        ("runs: {using: composite, steps: &s [*s]}\n", itself(1, 37, "s")),
        ("runs:\n  using: docker\n  image: x\n  args: &a [1, *a]\n", itself(4, 16, "a")),
        ("runs:\n  using: docker\n  image: x\n  env: &e {X: *e}\n", itself(4, 15, "e")),
        (
            "runs:\n  using: composite\n  steps: &s\n    - run: echo\n      shell: bash\n      with: *s\n",
            itself(6, 13, "s"),
        ),
        ("runs:\n  using: docker\n  image: x\n  env: &e {<<: *e}\n", itself(4, 16, "e")),
        ("runs:\n  using: docker\n  image: x\n  env: &e {<<: [*e]}\n", itself(4, 17, "e")),
        ("runs: &r\n  <<: *r\n  using: x\n", itself(2, 7, "r")),
        ("runs: &r\n  using: composite\n  steps: [*r]\n", itself(3, 11, "r")),
        // The first error which stops the decode is the one returned
        ("runs: {using: composite, steps: &s [*s], args: [1], env: {<<: 3}}\n", itself(1, 37, "s")),
        (
            "runs: {using: composite, env: {<<: 3}, steps: &s [*s]}\n",
            Some(
                "go-yaml load error in constructor at L1.C36: map merge requires map or sequence of maps as the value"
                    .to_string(),
            ),
        ),
        // A string does not contain the alias: the node of the anchor is the wrong type
        ("runs: &r\n  using: *r\n", Some("line 1: cannot construct !!map into string".to_string())),
        ("name: &n [*n]\n", Some("line 1: cannot construct !!seq into string".to_string())),
        ("branding: &b\n  icon: [*b]\n", Some("line 2: cannot construct !!seq into string".to_string())),
        ("inputs:\n  a: &i\n    required: *i\n", Some("line 2: cannot construct !!map into bool".to_string())),
        // The definition of an input is decoded on its own, and its error is reported at the inputs
        ("inputs:\n  a: &i {<<: *i}\n", Some(format!("line 2: {}", itself(2, 14, "i").unwrap_or_default()))),
        // Not decoded: the alias is not met again
        ("unknown: &u [*u]\nname: x\n", None),
        ("inputs: &i\n  a: *i\n", None),
    ] {
        assert_eq!(err(src), want, "{src:?}");
    }

    // Nested anchors whose aliases lead from one to the other stop at the first alias met again, at once
    let n = 200;
    let mut src = "runs:\n  using: composite\n  steps: ".to_string();
    for i in 0..n {
        src.push_str(&format!("&a{i} ["));
    }
    src.push_str(&(0..n).map(|i| format!("*a{i}")).collect::<Vec<_>>().join(", "));
    src.push_str(&"]".repeat(n));
    src.push('\n');
    let col = src.lines().nth(2).and_then(|l| l.find("*a0")).unwrap_or_default() + 1;
    assert_eq!(err(&src), itself(3, col, "a0"));
}

/// v2 reads the keys of the definition of an input from the node as it is written, and an alias has none: it is not
/// checked for unexpected keys and is not deprecated, though its values are decoded. The values are taken from v2.
#[test]
fn aliased_input_definitions() {
    let m = decode_action_metadata(b"x: &d {foo: bar}\ninputs:\n  a: *d\n", false).unwrap();
    assert_eq!(m.input("a"), Some(&input("a", false, false, "")));
    let m = decode_action_metadata(b"inputs:\n  a: &d {deprecationMessage: x}\n  b: *d\n", false).unwrap();
    assert_eq!(m.input("a"), Some(&input("a", false, true, "x")));
    assert_eq!(m.input("b"), Some(&input("b", false, false, "x")));
    assert_eq!(
        decode_action_metadata(b"inputs: &i\n  a: {}\n  b: {<<: *i}\n", false).err().as_deref(),
        Some("line 1: unexpected key \"<<\" for definition of input \"b\"")
    );
}
