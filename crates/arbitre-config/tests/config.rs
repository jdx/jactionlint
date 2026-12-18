//! The behavior cases of config_test.go, config_rules_test.go and config_ignores_test.go of v2.

use std::path::{Path, PathBuf};

use arbitre_config::ignores::{ConfigIgnore, ScopeIndex};
use arbitre_config::rules::{did_you_mean, edit_distance};
use arbitre_config::{
    Config, IgnorePattern, OptionValue, ignore_patterns_match, parse_config, read_config_file, rules,
    write_default_config_file,
};
use arbitre_core::{Error, Severity};

fn must(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("{src:?}: {e}"))
}

fn msg(m: &str) -> Error {
    Error { message: m.to_string(), ..Default::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("arbitre-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    fn write(&self, name: &str, body: &str) -> String {
        let p = self.0.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p.to_str().unwrap().to_string()
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn self_hosted_runner_labels() {
    for (src, want) in [
        ("", None),
        ("self-hosted-runner:\n", None),
        ("self-hosted-runner:\n  labels:", None),
        ("self-hosted-runner:\n  labels: []", Some(vec![])),
        ("self-hosted-runner:\n  labels: [foo, bar]", Some(vec!["foo".to_string(), "bar".to_string()])),
    ] {
        assert_eq!(must(src).self_hosted_runner.labels, want, "{src:?}");
    }
    assert!(must("self-hosted-runner:\n  strict-labels: true\n  labels: [foo]").self_hosted_runner.strict_labels);
    assert!(!must("self-hosted-runner:\n  labels: [foo]").self_hosted_runner.strict_labels);
}

#[test]
fn parse_errors() {
    for (src, want) in [
        ("self-hosted-runner: 42", "cannot construct"),
        ("\npaths:\n  foo:\n    ignore: foo+\n", "\"ignore\" must be a sequence node"),
        ("\npaths:\n  foo:\n    ignore: ['(foo']\n", "invalid regular expression \"(foo\" in \"ignore\""),
        ("\npaths:\n  foo:\n    ignore: [{}]\n", "\"ignore\" items must be strings"),
        ("\npaths:\n  foo:\n    ignore: [[foo]]\n", "\"ignore\" items must be strings"),
        ("\npaths:\n  foo:\n    ignore: [42]\n", "\"ignore\" items must be strings"),
        ("\npaths:\n  foo.{txt,xml:\n", "invalid glob pattern"),
        ("assume-default-permissions: foo\n", "invalid value \"foo\" for \"assume-default-permissions\""),
    ] {
        let err = parse_config(src.as_bytes()).unwrap_err();
        assert!(err.contains(want), "{err:?} does not contain {want:?}");
    }
}

/// The values of the options are decoded into `any`, where yaml.v4 expands merge keys
#[test]
fn merge_keys_in_rule_options() {
    let policies = |src: &str| match parse_config(src.as_bytes()).map(|c| c.rule_option("unpinned-uses", "policies")) {
        Ok(Some(OptionValue::StringMap(m))) => Ok(m.into_iter().collect::<Vec<_>>()),
        Ok(v) => panic!("{src:?}: {v:?}"),
        Err(e) => Err(e),
    };
    let pairs = |p: &[(&str, &str)]| p.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    for (src, want) in [
        ("rules: {unpinned-uses: {policies: {<<: {\"actions/*\": any}}}}\n", &[("actions/*", "any")][..]),
        // the keys of the mapping and of the mappings merged first win
        (
            "rules:\n  unpinned-uses:\n    policies:\n      \"x/*\": any\n      <<: [{\"x/*\": ref-pin, \"y/*\": any}, {\"y/*\": ref-pin, \"z/*\": hash-pin}]\n",
            &[("x/*", "any"), ("y/*", "any"), ("z/*", "hash-pin")],
        ),
        ("rules: {unpinned-uses: {policies: {<<: {<<: {\"a/*\": any}, \"a/*\": ref-pin}}}}\n", &[("a/*", "ref-pin")]),
        ("rules: {unpinned-uses: {policies: {!!merge m: {\"a/*\": any}}}}\n", &[("a/*", "any")]),
        ("rules: {unpinned-uses: {policies: {<<: {1: any}}}}\n", &[("1", "any")]),
    ] {
        assert_eq!(policies(src), Ok(pairs(want)), "{src:?}");
    }
    for (src, want) in [
        (
            "rules: {unpinned-uses: {policies: {<<: 1}}}\n",
            "yaml: construct errors: line 1: go-yaml load error in constructor at L1.C40: map merge requires map or sequence of maps as the value",
        ),
        (
            "rules: {unpinned-uses: {policies: {<<: [1]}}}\n",
            "yaml: construct errors: line 1: go-yaml load error in constructor at L1.C41: map merge requires map or sequence of maps as the value",
        ),
        (
            "rules: {unpinned-uses: {policies: {<<: {\"a/*\": any}, <<: {\"b/*\": any}}}}\n",
            "yaml: construct errors: line 1: mapping key \"<<\" already defined at line 1",
        ),
        // a quoted "<<" is a string
        (
            "rules: {unpinned-uses: {policies: {\"<<\": {\"a/*\": any}}}}\n",
            "invalid value map[<<:map[a/*:any]] for option \"policies\" of rule \"unpinned-uses\" in \"rules\": the value of \"<<\" must be a string",
        ),
    ] {
        assert_eq!(policies(src), Err(want.to_string()), "{src:?}");
    }
}

#[test]
fn assume_default_permissions() {
    assert_eq!(must("").assume_default_permissions, None);
    assert_eq!(
        must("assume-default-permissions: restricted\n").assume_default_permissions.as_deref(),
        Some("restricted")
    );
    assert_eq!(
        must("assume-default-permissions: permissive\n").assume_default_permissions.as_deref(),
        Some("permissive")
    );
}

#[test]
fn path_config_ignores() {
    for (src, want) in [
        ("", false),
        ("ignore: []", false),
        ("ignore: ['(is )+']", true),
        ("ignore: ['does not match', '(is )+']", true),
        ("ignore: ['does not match', 'does not match 2']", false),
    ] {
        let c = must(&format!("paths:\n  x:\n    {src}\n").replace("    \n", "\n"));
        let pc = c.paths.get("x").cloned().unwrap_or_default();
        assert_eq!(ignore_patterns_match(&pc.ignore, &msg("this is test")), want, "{src:?}");
    }
}

#[test]
fn ignore_by_paths() {
    let c = must(
        "
paths:
  .github/workflows/**/*.yaml:
    ignore: [xxx]
  .github/workflows/*.yaml:
    ignore: [yyy]
  .github/workflows/a/*.yaml:
    ignore: [zzz]
  .github/workflows/*/b.yaml:
    ignore: [uuu]
  .github/workflows/a/b.yaml:
    ignore: [vvv]
  .github/workflows/**/x.yaml:
    ignore: [www]
  .github/workflows/**/*.{yml,yaml}:
    ignore: [ttt]
",
    );
    for (path, m, want) in [
        ("foo.yaml", "xxx", false),
        (".github/workflows/a.yaml", "xxx", true),
        (".github/workflows/a/b.yaml", "xxx", true),
        (".github/workflows/a/b/c/d/e/f/g/h.yaml", "xxx", true),
        (".github/workflows/a.yaml", "yyy", true),
        (".github/workflows/a/b.yaml", "yyy", false),
        (".github/workflows/a/b.yaml", "zzz", true),
        (".github/workflows/a/a.yaml", "zzz", true),
        (".github/workflows/b/b.yaml", "zzz", false),
        (".github/workflows/a/b.yaml", "uuu", true),
        (".github/workflows/b/b.yaml", "uuu", true),
        (".github/workflows/a/a.yaml", "uuu", false),
        (".github/workflows/a/b.yaml", "vvv", true),
        (".github/workflows/b/b.yaml", "vvv", false),
        (".github/workflows/a/a.yaml", "vvv", false),
        (".github/workflows/x.yaml", "www", true),
        (".github/workflows/a/x.yaml", "www", true),
        (".github/workflows/a/b/x.yaml", "www", true),
        (".github/workflows/a/b/c/x.yaml", "www", true),
        (".github/workflows/a/b.yaml", "this is not ignored", false),
        (".github/workflows/a.yml", "xxx", false),
        (".github/workflows/a.yml", "ttt", true),
    ] {
        let ignored = c.path_configs(path).iter().any(|pc| ignore_patterns_match(&pc.ignore, &msg(m)));
        assert_eq!(ignored, want, "{path} {m}");
    }
}

fn testdata(p: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/config").join(p).to_str().unwrap().to_string()
}

#[test]
fn read_file() {
    let c = read_config_file(&testdata("ok.yml")).unwrap();
    assert_eq!(c.self_hosted_runner.labels, Some(vec!["foo".to_string(), "bar".to_string()]));
    let e = read_config_file(&testdata("does-not-exist.yml")).unwrap_err();
    assert!(e.message.contains("could not read config file") && e.not_exist, "{e:?}");
    let e = read_config_file(&testdata("broken.yml")).unwrap_err();
    assert!(e.message.contains("could not parse config file"), "{e:?}");
}

#[test]
fn default_config_file() {
    let d = TempDir::new("default");
    let p = d.path("default-config-for-test.yml");
    write_default_config_file(&p).unwrap();
    let c = read_config_file(&p).unwrap();
    assert_eq!(c.self_hosted_runner.labels, Some(vec![]));
    assert_eq!(c.config_variables, None);
    assert!(c.paths.is_empty());
    assert!(c.deprecations.is_empty());
    let (out, migrated) = arbitre_config::migrate::migrate_config(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert!(migrated.is_empty() && !out.is_empty());

    let err = write_default_config_file(&testdata("dir-does-not-exist/test.yml")).unwrap_err();
    assert!(err.contains("could not write default configuration file"), "{err}");
}

#[test]
fn rules_parse() {
    let c = must(
        "
profile: pedantic
rules:
  unpinned-uses: warn
  require-shell: off
  missing-timeout: error
  max-run-lines:
    level: info
    max: 42
  timeout-too-long:
    max: 12.5
  invalid-glob: true
  matrix-duplicate-value: false
",
    );
    for (id, want) in [
        ("unpinned-uses", Severity::Warn),
        ("require-shell", Severity::Off),
        ("missing-timeout", Severity::Error),
        ("max-run-lines", Severity::Info),
        ("timeout-too-long", Severity::Error),
        ("invalid-glob", Severity::Error),
        ("matrix-duplicate-value", Severity::Off),
        ("missing-permissions", Severity::Error),
        ("unused-ignore-unknown", Severity::Error),
    ] {
        assert_eq!(c.rule_level(id), want, "{id}");
    }
    assert_eq!(c.rule_option("max-run-lines", "max"), Some(OptionValue::Int(42)));
    assert_eq!(c.rule_option("timeout-too-long", "max"), Some(OptionValue::Number(12.5)));
    assert_eq!(c.rule_option("require-shell", "max"), None);
    assert!(c.deprecations.is_empty());

    let c = must("rules:\n  require-shell: \"off\"\n  unpinned-uses: WARNING\n");
    assert_eq!(c.rule_level("require-shell"), Severity::Off);
    assert_eq!(c.rule_level("unpinned-uses"), Severity::Warn);
}

#[test]
fn rule_level_by_profile() {
    let ids = [
        "expression-type",
        "unsound-ternary",
        "template-injection",
        "unpinned-uses",
        "missing-permissions",
        "adhoc-packages",
        "require-shell",
        "max-run-lines",
        "timeout-too-long",
        "required-actions",
    ];
    let correctness = &ids[..3];
    let def = &ids[..6];
    let pedantic = &ids[..8];
    for (profile, want) in [
        ("correctness", correctness),
        ("default", def),
        ("pedantic", pedantic),
        ("strict", pedantic),
        ("all", pedantic),
    ] {
        let c = must(&format!("profile: {profile}\n"));
        for id in ids {
            assert_eq!(c.rule_enabled(id), want.contains(&id), "{profile} {id}");
        }
    }
    for c in [Config::default(), must("")] {
        for id in ids {
            assert_eq!(c.rule_enabled(id), def.contains(&id), "no profile: {id}");
        }
    }
    assert!(Config::default().rule_option("max-run-lines", "max").is_some());
    assert_eq!(must("profile: pedantic\n").rule_option_number("max-run-lines", "max"), Some(100.0));
    assert!(must("required-actions:\n  - action: actions/checkout\n").rule_enabled("required-actions"));
    let c = must("required-actions:\n  - action: actions/checkout\nrules:\n  required-actions: warn\n");
    assert_eq!(c.rule_level("required-actions"), Severity::Warn);
}

#[test]
fn strict_errors() {
    for (src, wants) in [
        (
            "nothing-like-it: 1\n",
            &["unknown key \"nothing-like-it\" in the configuration at line 1, column 1", "available keys are"][..],
        ),
        (
            "self-hosted-runnr:\n  labels: []\n",
            &["unknown key \"self-hosted-runnr\"", "did you mean \"self-hosted-runner\"?"],
        ),
        ("\nrequire-shel: true\n", &["line 2, column 1", "did you mean \"require-shell\"?"]),
        (
            "self-hosted-runner:\n  label: [a]\n",
            &["unknown key \"label\" in \"self-hosted-runner\" at line 2, column 3", "did you mean \"labels\"?"],
        ),
        ("paths:\n  a.yaml:\n    ignor: [x]\n", &["unknown key \"ignor\" in \"paths\"", "did you mean \"ignore\"?"]),
        (
            "required-actions:\n  - action: a/b\n    ver: v1\n",
            &["unknown key \"ver\" in \"required-actions\"", "did you mean \"version\"?"],
        ),
        ("timeout-minutes:\n  require: true\n", &["unknown key \"require\" in \"timeout-minutes\""]),
        (
            "rules:\n  unpinned-use: error\n",
            &[
                "unknown rule ID \"unpinned-use\" in \"rules\" at line 2, column 3",
                "did you mean \"unpinned-uses\"?",
                "https://arbitre.jdx.dev/rules",
            ],
        ),
        (
            "fix:\n  rules: [missing-timout]\n",
            &["unknown rule ID \"missing-timout\" in \"fix.rules\" at line 2", "did you mean \"missing-timeout\"?"],
        ),
        (
            "config-variables: &ids [missing-timout]\nfix:\n  rules: *ids\n",
            &["unknown rule ID \"missing-timout\" in \"fix.rules\" at line 1"],
        ),
        ("rules:\n  zzzzzzzz: error\n", &["unknown rule ID \"zzzzzzzz\"", "https://arbitre.jdx.dev/rules"]),
        (
            "rules:\n  max-run-lines:\n    maxx: 3\n",
            &["unknown key \"maxx\" in the options of rule \"max-run-lines\"", "did you mean \"max\"?"],
        ),
        ("rules:\n  require-shell:\n    max: 3\n", &["unknown key \"max\" in the options of rule \"require-shell\""]),
        ("rules:\n  require-shell: fatal\n", &["invalid severity \"fatal\"", "line 2, column 18"]),
        ("rules:\n  require-shell: {level: fatal}\n", &["\"level\" must be one of"]),
        ("rules:\n  require-shell: [error]\n", &["a rule must be configured with a level or a mapping"]),
        (
            "rules:\n  max-run-lines: {max: -1}\n",
            &["invalid value -1 for option \"max\" of rule \"max-run-lines\"", "non-negative integer"],
        ),
        ("rules:\n  max-run-lines: {max: 1.5}\n", &["option \"max\"", "non-negative integer"]),
        ("rules:\n  timeout-too-long: {max: abc}\n", &["option \"max\"", "non-negative number"]),
        ("rules:\n  timeout-too-long: {max: .nan}\n", &["option \"max\"", "non-negative number"]),
        ("profile: paranoid\n", &["invalid profile \"paranoid\"", "in \"profile\""]),
        ("extends: [a.yaml]\n", &["\"extends\" can be used only in a config file"]),
        ("max-run-lines: -1\n", &["\"max-run-lines\" must not be negative"]),
        ("rules: [\n", &["yaml"]),
        (
            "rules:\n  max-run-lines: {max: 18446744073709551615}\n",
            &["it is too large: the greatest value is 9223372036854775807"],
        ),
    ] {
        let err = parse_config(src.as_bytes()).unwrap_err();
        for w in wants {
            assert!(err.contains(w), "{err:?} does not contain {w:?}");
        }
        assert!(!err.contains('\n'), "{err:?}");
    }
}

#[test]
fn legacy_keys() {
    let c = must(
        "
require-commit-hash: true
require-permissions: true
require-checkout-before-local-action: false
require-expression-wrapping: true
check-falsy-ternary: false
check-workflow-run-names: true
require-shell: true
max-run-lines: 30
timeout-minutes:
  required: true
  max: 45
",
    );
    for (id, lv) in [
        ("unpinned-uses", Severity::Error),
        ("missing-permissions", Severity::Error),
        ("local-action-checkout", Severity::Off),
        ("require-expression-wrapping", Severity::Error),
        ("unsound-ternary", Severity::Off),
        ("workflow-run-names", Severity::Error),
        ("require-shell", Severity::Error),
        ("max-run-lines", Severity::Error),
        ("missing-timeout", Severity::Error),
        ("timeout-too-long", Severity::Error),
    ] {
        assert_eq!(c.rule_level(id), lv, "{id}");
    }
    assert_eq!(c.rule_option_number("max-run-lines", "max"), Some(30.0));
    assert_eq!(c.rule_option_number("timeout-too-long", "max"), Some(45.0));
    assert_eq!(c.deprecations.len(), 9, "{:?}", c.deprecations);
    assert!(c.deprecations.iter().all(|d| d.contains("is deprecated") && d.contains("--migrate-config")));

    let c = must("timeout-minutes:\n  max: 5\n");
    assert!(!c.rules.contains_key("missing-timeout") && c.rule_enabled("timeout-too-long"));
    assert!(!must("profile: pedantic\nmax-run-lines: 0\n").rule_enabled("max-run-lines"));
    assert_eq!(
        must("require-shell: true\nrules:\n  require-shell: warn\n").rule_level("require-shell"),
        Severity::Warn
    );

    for profile in ["default", "strict", "all"] {
        let with = must(&format!("profile: {profile}\ntimeout-minutes:\n  max: 30\n"));
        let without = must(&format!("profile: {profile}\n"));
        assert_eq!(with.rule_level("missing-timeout"), without.rule_level("missing-timeout"), "{profile}");
        assert!(with.rule_enabled("timeout-too-long"));
    }
    assert!(
        !must("profile: pedantic\ntimeout-minutes:\n  required: false\n  max: 30\n").rule_enabled("missing-timeout")
    );
    let on = must("timeout-minutes:\n  required: true\n");
    assert_eq!(on.rule_level("missing-timeout"), Severity::Error);
    assert_eq!(on.deprecations.len(), 1);
    assert!(!must("timeout-minutes:\n  max: 3\n").deprecations[0].contains("missing-timeout"));
}

#[test]
fn extends() {
    let d = TempDir::new("extends");
    d.write(
        "org/base.yaml",
        "
profile: pedantic
rules:
  unpinned-uses: warn
  require-shell: error
self-hosted-runner:
  labels: [org]
  strict-labels: true
config-variables: [A]
paths:
  a.yaml:
    ignore: [org-a]
  b.yaml:
    ignore: [org-b]
",
    );
    d.write(
        "org/second.yaml",
        "
rules:
  require-shell: info
self-hosted-runner:
  labels: [second]
require-checkout-before-local-action: true
",
    );
    let repo = d.write(
        "repo/.github/arbitre.yaml",
        "
extends:
  - ../../org/base.yaml
  - ../../org/second.yaml
rules:
  unpinned-uses: error
paths:
  b.yaml:
    ignore: [repo-b]
",
    );
    let c = read_config_file(&repo).unwrap();
    assert_eq!(c.profile, Some(arbitre_config::registry::Profile::Pedantic));
    assert_eq!(c.rule_level("unpinned-uses"), Severity::Error);
    assert_eq!(c.rule_level("require-shell"), Severity::Info);
    assert!(c.rule_enabled("local-action-checkout"));
    assert_eq!(c.self_hosted_runner.labels, Some(vec!["second".to_string()]));
    assert!(c.self_hosted_runner.strict_labels);
    assert_eq!(c.config_variables, Some(vec!["A".to_string()]));
    assert_eq!(c.paths.len(), 2);
    assert!(ignore_patterns_match(&c.paths["a.yaml"].ignore, &msg("org-a")));
    assert!(ignore_patterns_match(&c.paths["b.yaml"].ignore, &msg("repo-b")));
    assert!(!ignore_patterns_match(&c.paths["b.yaml"].ignore, &msg("org-b")));
    assert_eq!(c.deprecations.len(), 1);
    assert!(c.deprecations[0].contains("second.yaml"));
    assert_eq!(c.path, repo);

    let p = d.write("missing.yaml", "extends: [nothing.yaml]\n");
    let e = read_config_file(&p).unwrap_err();
    assert!(e.message.contains("could not load \"nothing.yaml\" listed in \"extends\"") && e.extends && e.not_exist);
    d.write("cycle/a.yaml", "extends: [b.yaml]\n");
    d.write("cycle/b.yaml", "extends: [a.yaml]\n");
    assert!(read_config_file(&d.path("cycle/a.yaml")).unwrap_err().message.contains("makes a cycle"));
    let p = d.write("self.yaml", "extends: [self.yaml]\n");
    assert!(read_config_file(&p).unwrap_err().message.contains("makes a cycle"));
    for i in 0..12u8 {
        let body = if i < 11 {
            format!("extends: [deep{}.yaml]\n", (b'a' + i + 1) as char)
        } else {
            "profile: pedantic\n".into()
        };
        d.write(&format!("deep/deep{}.yaml", (b'a' + i) as char), &body);
    }
    assert!(read_config_file(&d.path("deep/deepa.yaml")).unwrap_err().message.contains("more than"));
    d.write("broken/base.yaml", "rules:\n  nope: error\n");
    let p = d.write("broken/c.yaml", "extends: [base.yaml]\n");
    let e = read_config_file(&p).unwrap_err().message;
    assert!(e.contains("base.yaml") && e.contains("unknown rule ID \"nope\""), "{e}");
    let abs = d.write("abs/base.yaml", "profile: pedantic\n");
    let p = d.write("abs/c.yaml", &format!("extends: ['{abs}']\n"));
    assert_eq!(read_config_file(&p).unwrap().profile, Some(arbitre_config::registry::Profile::Pedantic));
}

#[test]
fn repo_config_names() {
    let d = TempDir::new("repo");
    assert!(arbitre_config::load_repo_config(&d.path("")).unwrap().is_none());
    d.write(".github/actionlint.yml", "self-hosted-runner:\n  labels: [old]\n");
    let c = arbitre_config::load_repo_config(&d.path("")).unwrap().unwrap();
    assert_eq!(c.profile_notices.len(), 1);
    assert!(c.profile_notices[0].starts_with("config file \".github/actionlint.yml\" was read as an arbitre config"));
    d.write(".github/arbitre.yaml", "profile: pedantic\n");
    let c = arbitre_config::load_repo_config(&d.path("")).unwrap().unwrap();
    assert!(c.profile_notices.is_empty());
    d.write(".github/arbitre.yaml", "extends: [nope.yaml]\n");
    let e = arbitre_config::load_repo_config(&d.path("")).unwrap_err();
    assert!(e.message.contains("listed in \"extends\""), "{e}");
}

#[test]
fn did_you_mean_cases() {
    let c = ["labels", "strict-labels", "ignore"];
    for (w, want) in [
        ("label", Some("labels")),
        ("lables", Some("labels")),
        ("strict-label", Some("strict-labels")),
        ("IGNORE", Some("ignore")),
        ("ignor", Some("ignore")),
        ("zzz", None),
        ("", None),
    ] {
        assert_eq!(did_you_mean(w, &c), want, "{w}");
    }
    assert_eq!(edit_distance("kitten", "sitting"), 3);
    assert_eq!(edit_distance("ab", "ba"), 1);
}

#[test]
fn ignore_pattern() {
    let p = IgnorePattern::parse("unpinned-uses").unwrap();
    assert!(p.matches(&Error { id: "unpinned-uses".into(), ..Default::default() }));
    let p = IgnorePattern::parse("misfeature-custom-shell").unwrap();
    assert_eq!(p.id, "misfeature");
    assert_eq!(p.to_string(), "misfeature-custom-shell");
    assert!(!p.matches(&Error { id: "misfeature".into(), ..Default::default() }));
    assert!(p.matches(&Error {
        id: "misfeature".into(),
        retired_id: "misfeature-custom-shell".into(),
        ..Default::default()
    }));
    assert!(p.deprecation().is_some());
    assert_eq!(IgnorePattern::parse("(").unwrap_err(), "error parsing regexp: missing closing ): `(`");
    let c = must("paths:\n  a:\n    ignore: [misfeature-custom-shell]\n");
    assert_eq!(c.deprecations.len(), 1);
    assert!(c.deprecations[0].starts_with("\"paths\": the rule ID \"misfeature-custom-shell\" was merged"));
}

fn config_ignore(src: &str) -> ConfigIgnore {
    let c = must(&format!("ignores:\n{src}"));
    c.ignores.into_iter().next().unwrap()
}

#[test]
fn config_ignores() {
    let ig = config_ignore("  - rule: [unpinned-uses, forbidden-uses]\n    uses: actions/*\n    job: Build\n");
    assert_eq!((ig.line, ig.column), (2, 5));
    let sc = arbitre_config::ignores::IgnoreScope {
        job: "build".into(),
        uses: "actions/checkout@v4".into(),
        has_step: true,
        ..Default::default()
    };
    assert!(ig.matches("unpinned-uses", &sc, "a.yml", ""));
    assert!(!ig.matches("missing-timeout", &sc, "a.yml", ""));
    assert!(!ig.matches(
        "unpinned-uses",
        &arbitre_config::ignores::IgnoreScope { uses: "other/x@v1".into(), ..sc.clone() },
        "a.yml",
        ""
    ));

    for (src, uses, want) in [
        ("uses: docker://alpine:3.20", "docker://alpine:3.20", true),
        ("uses: docker://alpine:3.20", "docker://alpine:3.21", false),
        ("uses: 'docker://alpine*'", "docker://alpine:3.21", true),
        ("uses: ./.github/actions/foo", "$/.github/actions/foo", true),
        ("uses: '$/.github/actions/*'", "./.github/actions/foo", true),
        ("uses: '/^actions\\/(checkout|cache)@/'", "actions/cache@v4", true),
        ("uses: '/^\\.\\/x$/'", "$/x", true),
        ("uses: actions/checkout@V4", "actions/checkout@v4", false),
        ("uses: Actions/Checkout", "actions/checkout@v4", true),
    ] {
        let ig = config_ignore(&format!("  - rule: unpinned-uses\n    {src}\n"));
        assert_eq!(ig.match_uses(uses), want, "{src} {uses}");
    }

    for (src, want) in [
        ("  - file: x\n", "\"rule\" is required in an item of \"ignores\" at line 2, column 5"),
        ("  - rule: x\n    file: y\n", "unknown rule ID \"x\" in \"ignores\""),
        (
            "  - rule: unpinned-uses\n",
            "an item of \"ignores\" for \"unpinned-uses\" needs at least one of \"file\", \"uses\", \"job\" and \"step\"",
        ),
        ("  - rule: unpinned-uses\n    file: '['\n", "invalid glob pattern \"[\" in \"file\" of \"ignores\""),
        ("  - rule: unpinned-uses\n    file: x\n    expires: 2027-02-30\n", "invalid date \"2027-02-30\""),
        ("  - rule: unpinned-uses\n    uses: /(/\n", "invalid regular expression \"/(/\" in \"uses\" of \"ignores\""),
        ("  - rule: unpinned-uses\n    job: [x]\n", "\"job\" in \"ignores\" must be a string at line 3, column 10"),
        ("  - 3\n", "an item of \"ignores\" must be a mapping"),
        (
            "  - rule: unpinned-uses\n    job: x\n    allow-unused: yes\n",
            "\"allow-unused\" in \"ignores\" must be true or false",
        ),
    ] {
        let err = parse_config(format!("ignores:\n{src}").as_bytes()).unwrap_err();
        assert!(err.contains(want), "{err:?} does not contain {want:?}");
    }
}

#[test]
fn config_ignore_expiry() {
    use arbitre_config::ignores::Date;
    let ig = config_ignore("  - rule: unpinned-uses\n    file: x\n    expires: 2027-01-31\n    reason: org ruleset\n");
    let day = |s: &str| Date::parse(s).unwrap();
    assert!(!ig.expired(day("2027-01-31")));
    assert!(ig.expired(day("2027-02-01")));
    assert!(ig.expiry_finding(day("2027-01-01")).is_none());
    let (e, upcoming) = ig.expiry_finding(day("2027-01-20")).unwrap();
    assert!(upcoming);
    assert_eq!(
        e.message,
        "the ignore for \"unpinned-uses\" (file \"x\") expires on 2027-01-31 (in 11 days) (reason: org ruleset)"
    );
    let (e, upcoming) = ig.expiry_finding(day("2027-02-01")).unwrap();
    assert!(!upcoming);
    assert_eq!(e.id, "expired-ignore");
    assert_eq!((e.line, e.column, e.kind.as_str()), (2, 5, "ignore"));
    assert!(e.message.starts_with("the ignore for \"unpinned-uses\" (file \"x\") expired on 2027-01-31 and no longer"));
    assert_eq!(
        ig.unused_finding().message,
        "the ignore for \"unpinned-uses\" (file \"x\") did not suppress any finding. remove it from \"ignores\" (reason: org ruleset)"
    );
}

#[test]
fn config_ignore_snippet() {
    let ig = config_ignore(
        "  - rule: [unpinned-uses, forbidden-uses]\n    uses: 'actions/*'\n    job: build\n    reason: 'a: b'\n    expires: '2027-01-01'\n    allow-unused: true\n",
    );
    assert_eq!(
        ig.snippet(),
        "- rule: [unpinned-uses, forbidden-uses]\n  uses: actions/*\n  job: build\n  reason: 'a: b'\n  expires: \"2027-01-01\"\n  allow-unused: true\n"
    );
}

#[test]
fn scope_index() {
    let src = "on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - id: co
        uses: actions/checkout@v4
      -
        name: Test
        run: make test
      - if: false
        uses: actions/cache@v4
    timeout-minutes: 5
  Call:
    uses: o/r/.github/workflows/w.yml@v1
";
    let w = arbitre_workflow::parse(src).0.unwrap();
    let idx = ScopeIndex::new(&w, src);
    let sc = idx.scope_at(7);
    assert_eq!(
        (sc.job.as_str(), sc.step_id.as_str(), sc.uses.as_str(), sc.has_step),
        ("build", "co", "actions/checkout@v4", true)
    );
    let sc = idx.scope_at(10);
    assert_eq!((sc.step_name.as_str(), sc.has_step), ("Test", true));
    assert!(!idx.scope_at(8).has_step, "the dash alone belongs to no step");
    assert!(!idx.scope_at(13).has_step, "the keys of the job after the steps are no step");
    assert!(idx.unreachable_at(12));
    assert!(!idx.unreachable_at(10));
    let sc = idx.scope_at(15);
    assert_eq!((sc.job.as_str(), sc.uses.as_str()), ("Call", "o/r/.github/workflows/w.yml@v1"));
    assert_eq!(idx.scope_at(1), Default::default());
}

#[test]
fn rule_options_of_all_rules_have_valid_defaults() {
    let c = Config::default();
    for r in rules() {
        for o in r.options {
            let _ = c.rule_option(r.id, o.name);
        }
    }
}

/// A recursive alias (an alias inside the node of its own anchor) is decoded as yaml.v4 decodes it: the node of its
/// anchor is decoded in its place, and meeting the alias again inside it stops the decode. The messages are v2's.
#[test]
fn recursive_aliases() {
    for (src, want) in [
        (
            "self-hosted-runner: &s\n  labels: *s\n",
            Some("yaml: construct errors: line 1: cannot construct !!map into []string"),
        ),
        ("config-variables: &v [*v]\n", Some("yaml: construct errors: line 1: cannot construct !!seq into string")),
        (
            "config-variables: &v [a, {b: *v}]\n",
            Some("yaml: construct errors: line 1: cannot construct !!map into string"),
        ),
        (
            "paths:\n  \"**/*.yml\":\n    ignore: &i [*i]\n",
            Some("yaml: construct errors: line 3: yaml: \"ignore\" items must be strings at line 3, column 17"),
        ),
        (
            "rules:\n  shellcheck: &x\n    y: [*x]\n",
            Some(
                "unknown key \"y\" in the options of rule \"shellcheck\" at line 3, column 5. available keys are \"level\"",
            ),
        ),
        ("online:\n  timeout: &t [*t]\n", Some("yaml: construct errors: line 2: cannot construct !!map into bool")),
        (
            "rules:\n  deprecated-commands:\n    level: error\n    x: &a [*a]\n",
            Some(
                "unknown key \"x\" in the options of rule \"deprecated-commands\" at line 4, column 5. available keys are \"level\"",
            ),
        ),
        (
            "rules:\n  shellcheck:\n    level: error\n    enable: &a [*a]\n",
            Some(
                "unknown key \"enable\" in the options of rule \"shellcheck\" at line 4, column 5. available keys are \"level\"",
            ),
        ),
        (
            "fix:\n  rules: &f [*f]\n",
            Some(
                "unknown rule ID \"f\" in \"fix.rules\" at line 2, column 14. see https://arbitre.jdx.dev/rules for all rule IDs",
            ),
        ),
        (
            "self-hosted-runner:\n  labels: &l [a, *l]\n",
            Some("yaml: construct errors: line 2: cannot construct !!seq into string"),
        ),
        (
            "config-variables: &v [a]\nconfig-secrets: [*v]\n",
            Some("yaml: construct errors: line 1: cannot construct !!seq into string"),
        ),
        ("profile: &p [*p]\n", Some("yaml: construct errors: line 1: cannot construct !!seq into arbitre.Profile")),
        (
            "paths: &p\n  ignore: *p\n",
            Some("go-yaml load error in composer at L2.C11: anchor 'p' value contains itself"),
        ),
        ("paths: &p\n  \"**/*.yml\": *p\n", None),
        (
            "rules:\n  deprecated-commands: &r\n    level: *r\n",
            Some(
                "yaml: construct errors: line 2: \"level\" must be one of \"off\", \"info\", \"warn\" and \"error\" at line 3, column 12",
            ),
        ),
        (
            "rules:\n  shellcheck:\n    level: error\n    shell: &s [*s]\n",
            Some(
                "unknown key \"shell\" in the options of rule \"shellcheck\" at line 4, column 5. available keys are \"level\"",
            ),
        ),
        (
            "ignores: &i [*i]\n",
            Some("yaml: construct errors: line 1: yaml: an item of \"ignores\" must be a mapping at line 1, column 10"),
        ),
        (
            "required-checks: &r [*r]\n",
            Some(
                "yaml: construct errors: line 1: an item of \"required-checks\" must be a mapping at line 1, column 18",
            ),
        ),
        (
            "required-actions: &r [*r]\n",
            Some("yaml: construct errors: line 1: cannot construct !!seq into arbitre.RequiredActionRule"),
        ),
        (
            "update: &u\n  include-tags: *u\n",
            Some(
                "yaml: construct errors: line 1: yaml: the tag patterns must be a string or a list of strings at line 1, column 9",
            ),
        ),
        (
            "paths:\n  \"**/*.yml\": &p\n    ignore: *p\n",
            Some("yaml: construct errors: line 2: yaml: \"ignore\" must be a sequence node at line 2, column 15"),
        ),
        (
            "timeout-minutes: &t\n  max: *t\n",
            Some("yaml: construct errors: line 1: cannot construct !!map into float64"),
        ),
        (
            "fix: &f\n  rules: *f\n",
            Some(
                "unknown rule ID \"rules\" in \"fix.rules\" at line 2, column 3. see https://arbitre.jdx.dev/rules for all rule IDs",
            ),
        ),
        (
            "online-options: &o\n  allow: *o\n",
            Some("yaml: construct errors: line 1: cannot construct !!map into []string"),
        ),
        ("shellcheck: &s\n  args: [*s]\n", Some("yaml: construct errors: line 1: cannot construct !!map into string")),
        (
            "rules: &r\n  shellcheck: *r\n",
            Some(
                "yaml: construct errors: line 1: go-yaml load error in composer at L2.C15: anchor 'r' value contains itself",
            ),
        ),
    ] {
        assert_eq!(parse_config(src.as_bytes()).err().as_deref(), want, "{src:?}");
    }
}

#[test]
fn strict_exit_key() {
    assert!(!parse_config(b"online: true\n").unwrap().strict_exit);
    assert!(parse_config(b"strict-exit: true\n").unwrap().strict_exit);
    let mut base = parse_config(b"strict-exit: true\n").unwrap();
    base.merge(&parse_config(b"strict-exit: false\n").unwrap());
    assert!(!base.strict_exit);
}
