//! The Dependabot configurations (dependabot_test.go and rule_dependabot*_test.go): the fixtures of
//! testdata/{ok,err,examples}/dependabot_*.yaml, linted as `.github/dependabot.yml` and compared with their golden
//! files, and the tests of the rules which need the linter or a repository.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{compare, fixture_config, temp_dir, testdata, with_test_profile};
use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::registry::Profile;
use jactionlint_config::{Config, RuleConfig};
use jactionlint_core::{NoFixCode, Severity};
use jactionlint_dependabot::{Dependabot, DependabotUpdate};
use jactionlint_fix::engine::{FixMode, apply_fixes};
use jactionlint_rules::RuleBase;
use jactionlint_rules::dependabot::{DependabotPass, DependabotRule};
use jactionlint_rules::pass::VisitResult;

/// The path the fixtures are linted as (`dependabotFixturePath`).
const FIXTURE_PATH: &str = ".github/dependabot.yml";

/// `dependabotRuleFixtures`: the fixtures which test a rule of dependabot.yml. The other fixtures test the syntax, so
/// they run with these rules turned off.
const RULE_FIXTURES: &[(&str, &str)] = &[
    ("dependabot_cooldown", "dependabot-cooldown"),
    ("dependabot_execution", "dependabot-execution"),
    ("dependabot_registry_credentials", "hardcoded-registry-credentials"),
];

fn rule_of_fixture(name: &str) -> Option<&'static str> {
    RULE_FIXTURES.iter().find(|(n, _)| *n == name).map(|(_, id)| *id)
}

/// `dependabotFixtureConfig`.
fn fixture_cfg(name: &str) -> Config {
    let mut cfg = fixture_config(&[]);
    for (_, id) in RULE_FIXTURES {
        cfg.rules.insert(id.to_string(), RuleConfig::with_level(Severity::Off));
    }
    if let Some(id) = rule_of_fixture(name) {
        cfg.rules.insert(id.to_string(), RuleConfig::with_level(Severity::Error)); // not in the profile of the tests
    }
    cfg
}

fn linter(opts: LinterOptions) -> Linter {
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

fn lint_with(cfg: Config, path: &str, src: &[u8], project_dir: Option<&Path>) -> Vec<Error> {
    let l = linter(LinterOptions { config: Some(cfg), ..Default::default() });
    let proj = project_dir.map(|d| Arc::new(Project::with_config(&d.to_string_lossy(), None)));
    l.lint(path, src, proj).unwrap()
}

fn fixtures(subdir: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(testdata().join(subdir))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with("dependabot_") && n.ends_with(".yaml")
        })
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no Dependabot fixture in testdata/{subdir}");
    v
}

/// `TestDependabotFixtures`.
#[test]
fn fixtures_match_golden_files() {
    let mut failures = Vec::new();
    for subdir in ["ok", "err", "examples"] {
        for f in fixtures(subdir) {
            let name = f.file_stem().unwrap().to_string_lossy().to_string();
            let src = std::fs::read(&f).unwrap();
            let errs = lint_with(fixture_cfg(&name), FIXTURE_PATH, &src, f.parent());
            if subdir == "ok" {
                if !errs.is_empty() {
                    failures.push(format!("ok/{name}: {errs:?}"));
                }
                continue;
            }
            for e in &errs {
                if e.id != "dependabot-syntax" && e.id != "yaml-syntax" && Some(e.id.as_str()) != rule_of_fixture(&name)
                {
                    failures.push(format!("{subdir}/{name}: unexpected ID {:?}: {e}", e.id));
                }
            }
            if let Some(d) = compare(&f.with_extension("out"), &errs) {
                failures.push(format!("{subdir}/{name}:\n{d}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The configuration with the correctness profile when it sets none, as the Go tests run (`implicitProfile`).
fn parse(src: &str) -> Config {
    with_test_profile(
        jactionlint_config::parse_config(src.as_bytes())
            .unwrap_or_else(|e| panic!("invalid configuration {src:?}: {e}")),
    )
}

/// `lintDependabot`: the source as `.github/dependabot.yml` with the configuration, in the repository if any.
fn lint_dependabot(src: &str, cfg: Config, root: Option<&Path>) -> Vec<Error> {
    lint_with(cfg, FIXTURE_PATH, src.as_bytes(), root)
}

/// The files of a repository: the paths and the contents.
type Files<'a> = Vec<(&'a str, &'a str)>;

/// `writeProject`: a repository with the files.
fn write_project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = temp_dir(name);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for (rel, body) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    root
}

/// `cooldownConfig`: the rule at the warning level with the options.
fn cooldown_config(opts: &str) -> Config {
    let mut s = String::from("rules:\n  dependabot-cooldown:\n    level: warning\n");
    for o in opts.split(',').filter(|o| !o.is_empty()) {
        s.push_str(&format!("    {o}\n"));
    }
    parse(&s)
}

/// The sample rule of the plumbing for Dependabot rules (`testNoNpmRule`).
struct NoNpmRule {
    base: RuleBase,
    visits: Arc<Mutex<(usize, usize, usize)>>,
}

impl DependabotPass for NoNpmRule {
    fn visit_dependabot_pre(&mut self, _: &Dependabot) -> VisitResult {
        self.visits.lock().unwrap().0 += 1;
        Ok(())
    }
    fn visit_dependabot_post(&mut self, _: &Dependabot) -> VisitResult {
        self.visits.lock().unwrap().1 += 1;
        Ok(())
    }
    fn visit_dependabot_update(&mut self, n: &DependabotUpdate) -> VisitResult {
        self.visits.lock().unwrap().2 += 1;
        if let Some(e) = n.package_ecosystem.as_ref().filter(|e| e.value == "npm") {
            self.base.error(e.pos, format!("package ecosystem {:?} is not allowed", e.value));
        }
        Ok(())
    }
}

impl DependabotRule for NoNpmRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn no_npm_linter(cfg: Config, visits: &Arc<Mutex<(usize, usize, usize)>>) -> Linter {
    let v = visits.clone();
    let opts = LinterOptions {
        config: Some(cfg),
        on_dependabot_rules_created: Some(Box::new(move |mut rules| {
            rules.push(Box::new(NoNpmRule { base: RuleBase::new("test-no-npm", "reports npm"), visits: v.clone() }));
            rules
        })),
        ..Default::default()
    };
    linter(opts)
}

/// `TestDependabotRuleVisitor`.
#[test]
fn rule_visitor() {
    let src = std::fs::read(testdata().join("ok/dependabot_full.yaml")).unwrap();
    let visits = Arc::new(Mutex::new((0, 0, 0)));
    let l = no_npm_linter(fixture_cfg(""), &visits);
    let errs = l.lint(FIXTURE_PATH, &src, None).unwrap();
    assert_eq!(*visits.lock().unwrap(), (1, 1, 3), "unexpected number of visits");
    assert_eq!(errs.len(), 2, "{errs:?}");
    let e = &errs[0];
    assert_eq!(
        (e.line, e.column, e.id.as_str(), e.kind.as_str(), e.filepath.as_str(), e.message.as_str()),
        (15, 24, "test-no-npm", "test-no-npm", FIXTURE_PATH, r#"package ecosystem "npm" is not allowed"#)
    );
    assert_eq!(errs[1].line, 72);
}

/// `TestDependabotRuleIsNotCalledForWorkflow`: a workflow named dependabot.yml in the workflows directory is a workflow.
#[test]
fn rule_is_not_called_for_workflow() {
    let visits = Arc::new(Mutex::new((0, 0, 0)));
    let l = no_npm_linter(with_test_profile(Config::default()), &visits);
    let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo hi\n";
    let errs = l.lint(".github/workflows/dependabot.yml", src.as_bytes(), None).unwrap();
    assert!(errs.is_empty() && visits.lock().unwrap().0 == 0, "{errs:?}");
}

/// `TestWorkflowRulesDoNotRunOnDependabot`.
#[test]
fn workflow_rules_do_not_run_on_dependabot() {
    let called = Arc::new(Mutex::new(0));
    let c = called.clone();
    let opts = LinterOptions {
        config: Some(with_test_profile(Config::default())),
        on_rules_created: Some(Box::new(move |rules| {
            *c.lock().unwrap() += 1;
            rules
        })),
        ..Default::default()
    };
    let l = linter(opts);
    let src = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: daily\n    cooldown:\n      default-days: 7\n";
    let errs = l.lint(FIXTURE_PATH, src.as_bytes(), None).unwrap();
    assert!(errs.is_empty() && *called.lock().unwrap() == 0, "{errs:?}");
    // The syntax errors are those of dependabot.yml, not of workflows
    let errs = l.lint(FIXTURE_PATH, b"on: push\n", None).unwrap();
    assert!(!errs.is_empty());
    for e in &errs {
        assert_eq!(e.id, "dependabot-syntax", "{e}");
    }
}

/// `brokenDependabot`: one syntax error, and the cooldown set so that no other rule reports.
const BROKEN: &str = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: daily\n      dayy: monday\n    cooldown:\n      default-days: 7\n";
const CI: &str =
    "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo hi\n";

/// `makeDependabotProject`.
fn dependabot_project(name: &str, files: &[(&str, &str)], config: &str) -> PathBuf {
    let mut all: Vec<(String, &str)> = vec![(".github/workflows/ci.yaml".to_string(), CI)];
    all.extend(files.iter().map(|(n, c)| (format!(".github/{n}"), *c)));
    if !config.is_empty() {
        all.push((".github/jactionlint.yaml".to_string(), config));
    }
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, c)| (n.as_str(), *c)).collect();
    write_project(name, &refs)
}

/// `lintRepo`: the repository mode, with the text output.
fn lint_repo(root: &Path, mut opts: LinterOptions) -> (Vec<Error>, String) {
    let (out, buf) = Output::buffer();
    let r = root.to_string_lossy().into_owned();
    opts.working_dir = r.clone();
    opts.color = jactionlint::ColorOption::Never;
    // The configuration file of the repository sets no profile: the Go tests run with the correctness one
    opts.profile = Some(Profile::Correctness);
    let l = Linter::new(out, Output::discard(), opts).unwrap();
    let errs = l.lint_repository("").unwrap();
    (errs, buf.text())
}

/// `TestLintRepositoryFindsDependabot`.
#[test]
fn repository_mode_finds_dependabot() {
    for name in ["dependabot.yml", "dependabot.yaml"] {
        let root = dependabot_project(&format!("dependabot-repo-{name}"), &[(name, BROKEN)], "");
        let (errs, out) = lint_repo(&root, LinterOptions::default());
        assert_eq!(errs.len(), 1, "{errs:?}");
        // The path relative to the working directory, with the separator of the OS as v2 prints it
        // (`filepath.Join(".github", name)` in the Go test)
        let want = Path::new(".github").join(name).to_string_lossy().into_owned();
        let e = &errs[0];
        assert!(e.filepath == want && e.id == "dependabot-syntax" && e.line == 7 && e.column == 7, "{e:?}");
        assert!(out.contains(&format!("{want}:7:7: unexpected key \"dayy\"")), "{out}");
    }
    // TestLintRepositoryWithoutDependabot
    let root = dependabot_project("dependabot-repo-none", &[], "");
    assert!(lint_repo(&root, LinterOptions::default()).0.is_empty());
}

/// `TestLintRepositoryDependabotAndWorkflowErrors`.
#[test]
fn repository_mode_dependabot_and_workflow_errors() {
    let root = dependabot_project("dependabot-repo-both", &[("dependabot.yml", BROKEN)], "");
    std::fs::write(root.join(".github/workflows/bad.yaml"), "on: push\njobs: {}\nfoo: bar\n").unwrap();
    let (errs, _) = lint_repo(&root, LinterOptions::default());
    let n = |id: &str| errs.iter().filter(|e| e.id == id).count();
    assert!(n("dependabot-syntax") == 1 && n("workflow-syntax") > 0, "{errs:?}");
}

/// `TestLintDependabotFromStdin`.
#[test]
fn dependabot_from_stdin() {
    let stdin = |name: &str| {
        let (out, buf) = Output::buffer();
        let opts = LinterOptions {
            stdin_file_name: name.to_string(),
            color: jactionlint::ColorOption::Never,
            ..Default::default()
        };
        let l = Linter::new(out, Output::discard(), opts).unwrap();
        let errs = l.lint_stdin(&mut BROKEN.as_bytes()).unwrap();
        (errs, buf.text())
    };
    let (errs, out) = stdin(".github/dependabot.yml");
    assert!(
        errs.len() == 1
            && errs[0].filepath == ".github/dependabot.yml"
            && out.starts_with(".github/dependabot.yml:7:7:"),
        "{errs:?} {out}"
    );
    // A bare file name is also detected
    let (errs, _) = stdin("dependabot.yaml");
    assert!(errs.len() == 1 && errs[0].id == "dependabot-syntax", "{errs:?}");
    // Otherwise it is a workflow
    let (errs, _) = stdin("test.yaml");
    assert!(!errs.is_empty() && errs[0].id != "dependabot-syntax", "{errs:?}");
}

/// `TestDependabotIgnores`.
#[test]
fn ignores() {
    let only = |name: &str, src: &str, config: &str, opts: LinterOptions| {
        let root = dependabot_project(name, &[("dependabot.yml", src)], config);
        lint_repo(&root, opts)
    };
    let d = LinterOptions::default;
    let (errs, out) =
        only("dep-ign-1", BROKEN, "paths:\n  .github/dependabot.yml:\n    ignore:\n      - dependabot-syntax\n", d());
    assert!(errs.is_empty() && out.is_empty(), "path config by rule ID: {errs:?} {out}");
    let (errs, out) = only(
        "dep-ign-2",
        BROKEN,
        "paths:\n  .github/dependabot.y*ml:\n    ignore:\n      - 'unexpected key \"dayy\"'\n",
        d(),
    );
    assert!(errs.is_empty() && out.is_empty(), "path config by glob and message: {errs:?} {out}");
    let (errs, _) =
        only("dep-ign-3", BROKEN, "paths:\n  .github/workflows/**:\n    ignore:\n      - dependabot-syntax\n", d());
    assert_eq!(errs.len(), 1, "path config of workflows does not apply");
    let (errs, _) = only("dep-ign-4", BROKEN, "rules:\n  dependabot-syntax: off\n", d());
    assert!(errs.is_empty(), "rule is turned off: {errs:?}");
    let (errs, _) = only("dep-ign-5", BROKEN, "rules:\n  dependabot-syntax: warn\n", d());
    assert!(errs.len() == 1 && errs[0].severity == Severity::Warn, "rule level: {errs:?}");
    let (errs, _) =
        only("dep-ign-6", BROKEN, "", LinterOptions { ignore_patterns: vec!["unexpected key".to_string()], ..d() });
    assert!(errs.is_empty(), "--ignore option: {errs:?}");
    let src =
        BROKEN.replacen("      dayy: monday", "      # jactionlint ignore=dependabot-syntax\n      dayy: monday", 1);
    let (errs, out) = only("dep-ign-7", &src, "", d());
    assert!(errs.is_empty() && out.is_empty(), "inline comment: {errs:?} {out}");
    let src = "version: 2\n# jactionlint ignore=dependabot-syntax\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: daily\n    cooldown:\n      default-days: 7\n";
    let (errs, _) = only("dep-ign-8", src, "rules:\n  unused-ignore: error\n", d());
    assert!(errs.len() == 1 && errs[0].id == "unused-ignore", "unused inline comment: {errs:?}");
}

/// `TestDependabotOutputFormats`, the text format.
#[test]
fn text_output() {
    let root = dependabot_project("dependabot-text", &[("dependabot.yml", BROKEN)], "");
    let (_, out) = lint_repo(&root, LinterOptions::default());
    // `.github\dependabot.yml` on Windows, as v2 prints it
    let file = Path::new(".github").join("dependabot.yml");
    let want = format!(
        "{}:7:7: unexpected key \"dayy\" for \"schedule\" section. expected one of \"cronjob\", \"day\", \"interval\", \"time\", \"timezone\" [dependabot-syntax]\n  |\n7 |       dayy: monday\n  |       ^~~~~\n",
        file.display()
    );
    assert_eq!(out, want);
}

/// `TestDependabotMisspelledKeyIsOneFinding`: a misspelled key is one finding: not also a missing key, and the
/// message does not read as two mistakes.
#[test]
fn misspelled_key_is_one_finding() {
    let src = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: monthly\n    pull-request-branch-name:\n      word-separator: \"-\"\n";
    let root = dependabot_project("dependabot-misspelled", &[("dependabot.yml", src)], "");
    let (errs, _) = lint_repo(&root, LinterOptions::default());
    let got: Vec<&str> = errs.iter().filter(|e| e.id == "dependabot-syntax").map(|e| e.message.as_str()).collect();
    assert_eq!(
        got,
        [
            r#"unexpected key "word-separator" for "pull-request-branch-name" section. the only key it takes is "separator""#
        ]
    );
}

/// `TestDependabotCooldownSemverDays`.
#[test]
fn cooldown_semver_days() {
    let update = |eco: &str, cooldown: &str| {
        format!(
            "version: 2\nupdates:\n  - package-ecosystem: {eco}\n    directory: /\n    schedule:\n      interval: weekly\n{cooldown}"
        )
    };
    let tests: Vec<(&str, String, &str, Vec<&str>)> = vec![
        (
            "every kind has a period of the minimum and default-days is missing",
            update(
                "npm",
                "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
            ),
            "",
            vec![
                r#""cooldown" does not set "default-days", so Dependabot applies its implicit cooldown of 3 days. the three "semver-*-days" periods do not cover every update"#,
            ],
        ),
        (
            "every kind has a period and default-days is long enough",
            update(
                "npm",
                "    cooldown:\n      default-days: 7\n      semver-major-days: 30\n      semver-minor-days: 14\n      semver-patch-days: 7\n",
            ),
            "",
            vec![],
        ),
        (
            "a short period is reported at its key",
            update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"),
            "",
            vec![r#""cooldown.semver-patch-days" is 1"#],
        ),
        (
            "each short period is reported",
            update(
                "uv",
                "    cooldown:\n      default-days: 30\n      semver-major-days: 3\n      semver-minor-days: 3\n      semver-patch-days: 30\n",
            ),
            "",
            vec![r#""cooldown.semver-major-days" is 3"#, r#""cooldown.semver-minor-days" is 3"#],
        ),
        (
            "a period of 0 waits for a default-days that is long enough",
            update(
                "uv",
                "    cooldown:\n      default-days: 30\n      semver-major-days: 30\n      semver-minor-days: 3\n      semver-patch-days: 0\n",
            ),
            "",
            vec![r#""cooldown.semver-minor-days" is 3"#],
        ),
        (
            "a period of 0 and nothing else to report",
            update("uv", "    cooldown:\n      default-days: 30\n      semver-patch-days: 0\n"),
            "",
            vec![],
        ),
        (
            "a period of 0 is reported when default-days is short",
            update("uv", "    cooldown:\n      default-days: 2\n      semver-patch-days: 0\n"),
            "",
            vec![r#""cooldown.default-days" is 2"#, r#""cooldown.semver-patch-days" is 0"#],
        ),
        (
            "a period of 0 is reported when default-days is missing",
            update("uv", "    cooldown:\n      semver-patch-days: 0\n"),
            "",
            vec![r#""cooldown" does not set "default-days""#, r#""cooldown.semver-patch-days" is 0"#],
        ),
        (
            "a period of 0 waits for an implicit default-days that is long enough",
            update("npm", "    cooldown:\n      semver-patch-days: 0\n"),
            "days: 3",
            vec![],
        ),
        (
            "a period of 0 is reported when the implicit default-days is short",
            update("npm", "    cooldown:\n      semver-patch-days: 0\n"),
            "days: 4",
            vec![r#""cooldown" does not set "default-days""#, r#""cooldown.semver-patch-days" is 0"#],
        ),
        (
            "a period of 0 beside a default-days that is not a number is reported",
            update("npm", "    cooldown:\n      default-days: soon\n      semver-patch-days: 0\n"),
            "days: 3",
            vec!["default-days must be an integer", r#""cooldown.semver-patch-days" is 0"#],
        ),
        (
            "every kind has a period, one is short and default-days is missing",
            update(
                "cargo",
                "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 6\n",
            ),
            "",
            vec![r#""cooldown" does not set "default-days""#, r#""cooldown.semver-patch-days" is 6"#],
        ),
        (
            "two kinds have a period: the third falls back to the implicit default-days",
            update("pip", "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n"),
            "",
            vec![r#""cooldown" does not set "default-days""#],
        ),
        (
            "a short period and no default-days",
            update("gomod", "    cooldown:\n      semver-major-days: 2\n"),
            "",
            vec![r#""cooldown" does not set "default-days""#, r#""cooldown.semver-major-days" is 2"#],
        ),
        (
            "default-days is compared when every kind has a period",
            update(
                "bundler",
                "    cooldown:\n      default-days: 0\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
            ),
            "",
            vec![
                r#""cooldown.default-days" is 0, which is less than the minimum 7 days. the three "semver-*-days" periods do not cover every update"#,
            ],
        ),
        (
            "a short default-days and two kinds with a period",
            update(
                "bundler",
                "    cooldown:\n      default-days: 2\n      semver-major-days: 7\n      semver-minor-days: 7\n",
            ),
            "",
            vec![r#""cooldown.default-days" is 2"#],
        ),
        (
            "the advice to remove a period needs a default-days that is long enough",
            update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"),
            "",
            vec![r#"set it to at least 7, or remove it so that "default-days" applies"#],
        ),
        (
            "no advice to remove a period when default-days is short",
            update("npm", "    cooldown:\n      default-days: 2\n      semver-patch-days: 1\n"),
            "",
            vec![
                r#""cooldown.default-days" is 2"#,
                r#""cooldown.semver-patch-days" is 1, which is less than the minimum 7 days. set it to at least 7. set"#,
            ],
        ),
        (
            "no advice to remove a period when default-days is missing",
            update(
                "npm",
                "    cooldown:\n      semver-major-days: 3\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
            ),
            "",
            vec![
                r#""cooldown" does not set "default-days""#,
                r#""cooldown.semver-major-days" is 3, which is less than the minimum 7 days. set it to at least 7. set"#,
            ],
        ),
        (
            "a default-days that is not a number does not hide a short period",
            update("npm", "    cooldown:\n      default-days: soon\n      semver-patch-days: 1\n"),
            "",
            vec!["default-days must be an integer", r#""cooldown.semver-patch-days" is 1"#],
        ),
        (
            "the periods are compared with the days option",
            update("npm", "    cooldown:\n      default-days: 14\n      semver-major-days: 10\n"),
            "days: 14",
            vec![r#""cooldown.semver-major-days" is 10, which is less than the minimum 14 days"#],
        ),
        (
            "an ecosystem without SemVer periods ignores a short one",
            update("docker", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"),
            "",
            vec![],
        ),
        (
            "an ecosystem without SemVer periods needs default-days",
            update(
                "github-actions",
                "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
            ),
            "",
            vec![r#""cooldown" does not set "default-days""#],
        ),
        (
            "an update that proposes nothing",
            update(
                "npm",
                "    open-pull-requests-limit: 0\n    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n",
            ),
            "",
            vec![],
        ),
        (
            "a period that is not a number is a syntax error only",
            update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: soon\n"),
            "",
            vec!["semver-patch-days must be an integer"],
        ),
    ];
    for (name, src, opts, want) in tests {
        let errs = lint_dependabot(&src, cooldown_config(opts), None);
        assert_eq!(errs.len(), want.len(), "{name}: {errs:?}");
        for (e, w) in errs.iter().zip(&want) {
            assert!(e.message.contains(w), "{name}: want {w:?} in {:?}", e.message);
        }
    }
}

/// `TestDependabotCooldownMinimum`.
#[test]
fn cooldown_minimum() {
    let src =
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n";
    // The implicit cooldown of Dependabot is 3 days, so a lower minimum is satisfied without the section.
    assert!(lint_dependabot(src, cooldown_config("days: 3"), None).is_empty());
    assert_eq!(lint_dependabot(src, cooldown_config("days: 4"), None).len(), 1);
    // Every update is checked independently
    let two = format!(
        "{src}  - package-ecosystem: pip\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 30\n  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n"
    );
    let errs = lint_dependabot(&two, cooldown_config(""), None);
    assert!(errs.len() == 2 && errs[0].line == 3 && errs[1].line == 13, "{errs:?}");
    // The profile "default" enables the rule at error level
    let errs = lint_dependabot(src, parse("profile: default\n"), None);
    assert!(errs.len() == 1 && errs[0].severity == Severity::Error, "{errs:?}");
    // And the rule can be turned off
    assert!(lint_dependabot(src, parse("rules:\n  dependabot-cooldown: off\n"), None).is_empty());
}

/// `TestPitfallDependabotCooldownEcosystems` (pitfalls_test.go): the ecosystems which Dependabot has more recently
/// support the cooldown too, so the finding has its fix.
#[test]
fn pitfall_cooldown_ecosystems() {
    for eco in
        ["opentofu", "terraform", "docker", "docker-compose", "devcontainers", "github-actions", "pre-commit", "npm"]
    {
        let src = format!(
            "version: 2\nupdates:\n  - package-ecosystem: {eco}\n    directory: /\n    schedule:\n      interval: weekly\n"
        );
        let errs = lint_dependabot(&src, cooldown_config("default-days: 7"), None);
        assert!(errs.len() == 1 && errs[0].id == "dependabot-cooldown" && errs[0].fix.is_some(), "{eco}: {errs:?}");
    }
}

/// `TestDependabotCooldownFix`: the fixes, or the reason for having none.
#[test]
fn cooldown_fix() {
    let head = "version: 2\nupdates:\n";
    let h = |s: &str| format!("{head}{s}");
    // the source, the options, the source after the safe fixes ("" for a finding without a fix)
    let tests: Vec<(&str, String, &str, String)> = vec![
        (
            "missing cooldown",
            h("  - package-ecosystem: npm\n    directory: \"/\"\n    schedule:\n      interval: weekly\n"),
            "default-days: 14",
            h("  - package-ecosystem: npm\n    cooldown:\n      default-days: 14\n    directory: \"/\"\n    schedule:\n      interval: weekly\n"),
        ),
        (
            "missing cooldown, quoted ecosystem with a comment and 4 spaces indent",
            "version: 2\nupdates:\n    -   package-ecosystem: 'npm' # js\n        directory: /\n        schedule: {interval: weekly}\n".into(),
            "default-days: 7",
            "version: 2\nupdates:\n    -   package-ecosystem: 'npm' # js\n        cooldown:\n          default-days: 7\n        directory: /\n        schedule: {interval: weekly}\n".into(),
        ),
        (
            "missing cooldown when the ecosystem is not the first key",
            h("  - directory: /\n    package-ecosystem: pip\n    schedule:\n      interval: weekly\n"),
            "default-days: 7",
            h("  - directory: /\n    package-ecosystem: pip\n    cooldown:\n      default-days: 7\n    schedule:\n      interval: weekly\n"),
        ),
        (
            "CRLF",
            "version: 2\r\nupdates:\r\n  - package-ecosystem: npm\r\n    directory: /\r\n    schedule:\r\n      interval: weekly\r\n".into(),
            "default-days: 7",
            "version: 2\r\nupdates:\r\n  - package-ecosystem: npm\r\n    cooldown:\r\n      default-days: 7\r\n    directory: /\r\n    schedule:\r\n      interval: weekly\r\n".into(),
        ),
        (
            "ecosystem on the last line without a newline",
            h("  - directory: /\n    schedule:\n      interval: weekly\n    package-ecosystem: npm"),
            "default-days: 7",
            h("  - directory: /\n    schedule:\n      interval: weekly\n    package-ecosystem: npm\n    cooldown:\n      default-days: 7"),
        ),
        (
            "cooldown without default-days",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: # note\n      # comment\n      semver-major-days: 30\n"),
            "default-days: 7",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: # note\n      default-days: 7\n      # comment\n      semver-major-days: 30\n"),
        ),
        (
            "cooldown as the first key of the item",
            h("  - cooldown:\n      semver-major-days: 30\n    package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"),
            "default-days: 7",
            h("  - cooldown:\n      default-days: 7\n      semver-major-days: 30\n    package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"),
        ),
        (
            "too small default-days",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 2 # short\n"),
            "default-days: 10",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10 # short\n"),
        ),
        (
            "too small default-days in flow style",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {default-days: 2}\n"),
            "default-days: 10",
            String::new(),
        ),
        (
            "cooldown in flow style without default-days",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {semver-major-days: 30}\n"),
            "default-days: 10",
            String::new(),
        ),
        (
            "ecosystem in flow style",
            h("  - {package-ecosystem: npm, directory: /, schedule: {interval: weekly}}\n"),
            "default-days: 10",
            String::new(),
        ),
        (
            "no default-days option, no fix",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"),
            "",
            String::new(),
        ),
        (
            "the fix value would not satisfy the rule",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"),
            "default-days: 5",
            String::new(),
        ),
        (
            "the fix value above the limit of Dependabot",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"),
            "days: 14,default-days: 100",
            String::new(),
        ),
        (
            "the fix value must satisfy a raised minimum",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10\n"),
            "days: 14,default-days: 10",
            String::new(),
        ),
        (
            "too small semver-patch-days",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-patch-days: 1 # fast\n"),
            "default-days: 10",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-patch-days: 10 # fast\n"),
        ),
        (
            "too small semver-major-days when every kind of update has its own period",
            h("  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-major-days: 3\n      semver-minor-days: 7\n      semver-patch-days: 7\n"),
            "default-days: 7",
            h("  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n"),
        ),
        (
            // the kind of update without a period waits for default-days
            "too small default-days beside two periods",
            h("  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 2\n      semver-minor-days: 7\n      semver-patch-days: 7\n"),
            "default-days: 7",
            h("  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n"),
        ),
        (
            "too small semver-minor-days in flow style",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {default-days: 7, semver-minor-days: 2}\n"),
            "default-days: 10",
            String::new(),
        ),
        (
            "too small semver-minor-days without the option of the fix",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-minor-days: 2\n"),
            "",
            String::new(),
        ),
        (
            "raised minimum",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10\n"),
            "days: 14,default-days: 21",
            h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 21\n"),
        ),
    ];
    for (name, src, opts, want) in tests {
        let errs = lint_dependabot(&src, cooldown_config(opts), None);
        assert!(errs.len() == 1 && errs[0].id == "dependabot-cooldown", "{name}: {errs:?}");
        if want.is_empty() {
            assert!(errs[0].fix.is_none() && errs[0].no_fix.is_some(), "{name}: no fix is expected: {:?}", errs[0]);
            continue;
        }
        assert!(errs[0].fix.as_ref().is_some_and(|f| !f.unsafe_), "{name}: a safe fix is expected: {:?}", errs[0]);
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
        assert_eq!((n, String::from_utf8(got.clone()).unwrap()), (1, want.clone()), "{name}");
        let again = lint_dependabot(&want, cooldown_config(opts), None);
        assert!(again.is_empty(), "{name}: the fixed source still has errors: {again:?}");
    }

    // The reasons which the options give
    let src = h("  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n");
    let errs = lint_dependabot(&src, cooldown_config(""), None);
    let why = errs[0].no_fix.as_ref().unwrap();
    assert_eq!((why.code, why.option.as_str()), (NoFixCode::OptionRequired, "dependabot-cooldown.default-days"));
    assert!(errs[0].message.ends_with("to turn on the --fix fix"), "{}", errs[0].message);
    let errs = lint_dependabot(&src, cooldown_config("default-days: 3"), None);
    let why = errs[0].no_fix.as_ref().unwrap();
    assert_eq!(why.code, NoFixCode::OptionInvalid);
    assert_eq!(
        why.reason,
        "the dependabot-cooldown option default-days must be between 7 and 90 for the fix to use it"
    );
    assert!(!errs[0].message.contains("--fix"), "{}", errs[0].message);
    // And the shape of the update
    let errs = lint_dependabot(
        &h("  - {package-ecosystem: npm, directory: /, schedule: {interval: weekly}}\n"),
        cooldown_config("default-days: 10"),
        None,
    );
    assert_eq!(errs[0].no_fix.as_ref().unwrap().code, NoFixCode::UnsupportedShape);
}

/// `TestDependabotCooldownWithInvalidDefaultDays`: the syntax error only.
#[test]
fn cooldown_with_invalid_default_days() {
    for value in [r#""7""#, "null", "", "seven", "[7]"] {
        let src = format!(
            "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: {value}\n"
        );
        let errs = lint_dependabot(&src, cooldown_config("default-days: 7"), None);
        assert!(errs.len() == 1 && errs[0].id == "dependabot-syntax", "default-days: {value}: {errs:?}");
    }
}

/// `TestDependabotCooldownSkipsDisabledUpdates`.
#[test]
fn cooldown_skips_disabled_updates() {
    let tail = "    directory: /\n    schedule:\n      interval: weekly\n";
    for (name, body, want) in [
        ("enabled", format!("  - package-ecosystem: npm\n{tail}"), 1),
        (
            "ignore all dependencies",
            format!("  - package-ecosystem: npm\n{tail}    ignore:\n      - dependency-name: \"*\"\n"),
            0,
        ),
        (
            "ignore all update types",
            format!(
                "  - package-ecosystem: npm\n{tail}    ignore:\n      - dependency-name: \"*\"\n        update-types: [\"version-update:semver-major\", \"version-update:semver-minor\", \"version-update:semver-patch\"]\n"
            ),
            0,
        ),
        (
            "ignore only major",
            format!(
                "  - package-ecosystem: npm\n{tail}    ignore:\n      - dependency-name: \"*\"\n        update-types: [\"version-update:semver-major\"]\n"
            ),
            1,
        ),
        (
            "ignore with versions",
            format!(
                "  - package-ecosystem: npm\n{tail}    ignore:\n      - dependency-name: \"*\"\n        versions: [\"1.x\"]\n"
            ),
            1,
        ),
        (
            "ignore one dependency",
            format!("  - package-ecosystem: npm\n{tail}    ignore:\n      - dependency-name: left-pad\n"),
            1,
        ),
        ("zero pull requests", format!("  - package-ecosystem: pip\n{tail}    open-pull-requests-limit: 0\n"), 0),
        ("some pull requests", format!("  - package-ecosystem: pip\n{tail}    open-pull-requests-limit: 5\n"), 1),
    ] {
        let errs = lint_dependabot(&format!("version: 2\nupdates:\n{body}"), cooldown_config(""), None);
        assert_eq!(errs.len(), want, "{name}: {errs:?}");
    }
}

/// `TestDependabotExecutionFix`: the unsafe fix which sets the value to "deny".
#[test]
fn execution_fix() {
    for value in ["allow", r#""allow""#, "'allow'"] {
        let src = format!(
            "version: 2\nupdates:\n  - package-ecosystem: pip\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n    insecure-external-code-execution: {value} # needed\n"
        );
        let errs = lint_dependabot(&src, parse("profile: default\n"), None);
        assert!(
            errs.len() == 1 && errs[0].id == "dependabot-execution" && errs[0].severity == Severity::Error,
            "{value}: {errs:?}"
        );
        assert!(errs[0].fix.as_ref().is_some_and(|f| f.unsafe_), "{value}: an unsafe fix is expected: {:?}", errs[0]);
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
        assert!(n == 0 && got == src.as_bytes(), "{value}: an unsafe fix must not be applied by default");
        let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
        let want = src.replacen(value, &value.replacen("allow", "deny", 1), 1);
        assert_eq!((n, String::from_utf8(got).unwrap()), (1, want.clone()), "{value}");
        assert!(lint_dependabot(&want, parse("profile: default\n"), None).is_empty(), "{value}");
    }
    // A value which the fix cannot edit exactly
    let src = "version: 2\nupdates:\n  - {package-ecosystem: pip, directory: /, schedule: {interval: weekly}, cooldown: {default-days: 7}, insecure-external-code-execution: allow}\n";
    let errs = lint_dependabot(src, parse("profile: default\n"), None);
    assert!(errs.len() == 1 && errs[0].fix.is_none(), "{errs:?}");
    assert_eq!(errs[0].no_fix.as_ref().unwrap().code, NoFixCode::UnsupportedShape);
}

/// `TestDependabotFixesOfSeveralUpdates`.
#[test]
fn fixes_of_several_updates() {
    let src = concat!(
        "version: 2\nupdates:\n",
        "  - package-ecosystem: npm\n    directory: /\n    schedule: {interval: weekly}\n",
        "  - package-ecosystem: pip\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 1\n    insecure-external-code-execution: allow\n",
        "  - package-ecosystem: cargo\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      semver-major-days: 30\n",
    );
    let want = concat!(
        "version: 2\nupdates:\n",
        "  - package-ecosystem: npm\n    cooldown:\n      default-days: 9\n    directory: /\n    schedule: {interval: weekly}\n",
        "  - package-ecosystem: pip\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 9\n    insecure-external-code-execution: deny\n",
        "  - package-ecosystem: cargo\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 9\n      semver-major-days: 30\n",
    );
    let cfg = || {
        parse(
            "rules:\n  dependabot-cooldown:\n    level: warning\n    default-days: 9\n  dependabot-execution: error\n",
        )
    };
    let errs = lint_dependabot(src, cfg(), None);
    assert_eq!(errs.len(), 4, "{errs:?}");
    let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
    assert_eq!((n, String::from_utf8(got).unwrap()), (4, want.to_string()));
    assert!(lint_dependabot(want, cfg(), None).is_empty());
    // Without the unsafe fixes only the cooldown is fixed and the allow stays
    let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
    assert!(n == 3 && String::from_utf8(got).unwrap().contains("allow"));
}

const REGISTRY_TAIL: &str = "updates:\n  - package-ecosystem: npm\n    directory: /\n    schedule: {interval: weekly}\n    cooldown: {default-days: 7}\n";

/// `TestHardcodedRegistryCredentials`.
#[test]
fn hardcoded_registry_credentials() {
    for (name, reg, want) in [
        (
            "password",
            "  a:\n    type: docker-registry\n    username: u\n    password: hunter2\n",
            vec!["4:15:password"],
        ),
        ("token, quoted", "  a:\n    type: npm-registry\n    token: 'hunter2'\n", vec!["3:12:token"]),
        ("key", "  a:\n    type: hex-organization\n    organization: o\n    key: hunter2\n", vec!["4:10:key"]),
        ("auth-key", "  a:\n    type: hex-repository\n    repo: r\n    auth-key: hunter2\n", vec!["4:15:auth-key"]),
        (
            "a literal that looks like a variable",
            "  a:\n    type: npm-registry\n    token: $NPM_TOKEN\n",
            vec!["3:12:token"],
        ),
        ("a literal in a flow mapping", "  a: {type: npm-registry, token: hunter2}\n", vec!["1:34:token"]),
        (
            "password and token of two registries",
            "  a:\n    type: npm-registry\n    token: x\n  b:\n    type: nuget-feed\n    username: u\n    password: y\n",
            vec!["3:12:token", "7:15:password"],
        ),
        (
            "password in the URL",
            "  a:\n    type: maven-repository\n    url: https://u:hunter2@example.com/r\n",
            vec!["3:10:url"],
        ),
        (
            "password in the URL without a path",
            "  a:\n    type: maven-repository\n    url: https://u:hunter2@example.com\n",
            vec!["3:10:url"],
        ),
        (
            "password in the URL with an @ in the query",
            "  a:\n    type: maven-repository\n    url: https://u:hunter2@example.com/r?a=b@c\n",
            vec!["3:10:url"],
        ),
        ("secret", "  a:\n    type: npm-registry\n    token: ${{secrets.NPM_TOKEN}}\n", vec![]),
        ("secret with spaces", "  a:\n    type: npm-registry\n    token: ${{ secrets.NPM_TOKEN }}\n", vec![]),
        (
            "secret with spaces, quoted",
            "  a:\n    type: docker-registry\n    username: u\n    password: \"${{ secrets.PW }}\"\n",
            vec![],
        ),
        (
            "secret in the URL",
            "  a:\n    type: maven-repository\n    url: https://u:${{secrets.PW}}@example.com/r\n",
            vec![],
        ),
        (
            "username only",
            "  a:\n    type: docker-registry\n    username: octocat\n    password: ${{secrets.PW}}\n",
            vec![],
        ),
        (
            "literal username is not a credential",
            "  a:\n    type: git\n    url: https://example.com\n    username: x-access-token\n    password: ${{secrets.PW}}\n",
            vec![],
        ),
        (
            "user in the URL without a password",
            "  a:\n    type: maven-repository\n    url: https://u@example.com/r\n",
            vec![],
        ),
        ("empty password in the URL", "  a:\n    type: maven-repository\n    url: https://u:@example.com/r\n", vec![]),
        (
            "an @ in the path is not user information",
            "  a:\n    type: npm-registry\n    url: https://example.com/@scope:name\n",
            vec![],
        ),
        (
            "an @ in the query is not user information",
            "  a:\n    type: npm-registry\n    url: https://example.com/r?a=b:c@d\n",
            vec![],
        ),
        ("URL without a scheme", "  a:\n    type: docker-registry\n    url: u:p@registry.example.com\n", vec![]),
        (
            "OIDC",
            "  a:\n    type: docker-registry\n    url: https://example.azurecr.io\n    tenant-id: t\n    client-id: c\n",
            vec![],
        ),
        (
            "AWS and other settings without a secret",
            "  a:\n    type: maven-repository\n    url: https://example.com\n    aws-region: us-east-1\n    account-id: \"1\"\n    role-name: r\n    domain: d\n",
            vec![],
        ),
        (
            "public key fingerprint",
            "  a:\n    type: hex-repository\n    repo: r\n    auth-key: ${{secrets.K}}\n    public-key-fingerprint: abcdef\n",
            vec![],
        ),
        (
            "replaces-base",
            "  a:\n    type: npm-registry\n    url: https://example.com\n    replaces-base: true\n    token: ${{secrets.T}}\n",
            vec![],
        ),
    ] {
        let src = format!("version: 2\nregistries:\n{reg}{REGISTRY_TAIL}");
        // The line of the section is 3
        let errs = lint_dependabot(&src, parse("profile: default\n"), None);
        let mut got = Vec::new();
        for e in &errs {
            assert_eq!(e.id, "hardcoded-registry-credentials", "{name}: {e:?}");
            assert_eq!(e.severity, Severity::Error, "{name}");
            assert!(e.fix.is_none() && !e.message.contains("hunter2"), "{name}: {e:?}");
            let word = e.message.replace('"', " ").split_whitespace().next().unwrap().to_string();
            got.push(format!("{}:{}:{word}", e.line - 2, e.column));
        }
        assert_eq!(got, want, "{name}: {errs:?}");
    }
}

/// `TestHardcodedRegistryCredentialsProfileAndConfig`.
#[test]
fn hardcoded_registry_credentials_profile_and_config() {
    let src = format!("version: 2\nregistries:\n  a:\n    type: npm-registry\n    token: hunter2\n{REGISTRY_TAIL}");
    // The correctness profile does not have the rule
    assert!(lint_dependabot(&src, parse("profile: correctness\n"), None).is_empty());
    let errs = lint_dependabot(&src, parse("profile: default\n"), None);
    assert!(errs.len() == 1 && errs[0].severity == Severity::Error, "{errs:?}");
    let off = parse("profile: default\nrules:\n  hardcoded-registry-credentials: off\n");
    assert!(lint_dependabot(&src, off, None).is_empty());
    // A registry which no update uses still holds the credential in the repository
    let unused = "version: 2\nregistries:\n  a:\n    type: npm-registry\n    token: hunter2\nupdates:\n  - package-ecosystem: pip\n    directory: /\n    schedule: {interval: weekly}\n    cooldown: {default-days: 7}\n";
    assert_eq!(lint_dependabot(unused, parse("profile: default\n"), None).len(), 1);
}

/// The configuration of the tests of dependabot-missing-actions-update.
fn pedantic() -> Config {
    parse("profile: pedantic\nrules:\n  dependabot-cooldown: off\n")
}

fn missing_update_messages(src: &str, root: &Path) -> Vec<Error> {
    lint_dependabot(src, pedantic(), Some(root))
        .into_iter()
        .filter(|e| e.id == "dependabot-missing-actions-update")
        .collect()
}

/// `TestDependabotMissingActionsUpdate`.
#[test]
fn missing_actions_update() {
    let without =
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n";
    let with = format!(
        "{without}  - package-ecosystem: github-actions\n    directory: /\n    schedule:\n      interval: weekly\n"
    );
    let uses_action =
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let ci = ".github/workflows/ci.yml";
    let tests: Vec<(&str, &str, Files, bool)> = vec![
        ("actions without update", without, vec![(ci, uses_action)], true),
        (
            "reusable workflow",
            without,
            vec![(
                ".github/workflows/ci.yaml",
                "on: push\njobs:\n  call:\n    uses: org/repo/.github/workflows/x.yml@v1\n",
            )],
            true,
        ),
        (
            "quoted uses",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses: 'actions/checkout@v4' # c\n",
            )],
            true,
        ),
        ("update exists", &with, vec![(ci, uses_action)], false),
        ("no workflows", without, vec![("README.md", "x")], false),
        (
            "workflows without uses",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - run: echo uses actions/checkout\n",
            )],
            false,
        ),
        (
            "only local actions and docker",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses: ./.github/actions/foo\n      - uses: docker://alpine:3\n",
            )],
            false,
        ),
        (
            "commented uses",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      # - uses: actions/checkout@v4\n      - run: echo\n",
            )],
            false,
        ),
        ("renovate", without, vec![(ci, uses_action), ("renovate.json", "{}")], false),
        (
            "uses in the text of a script",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - run: |\n          echo hello\n          uses: actions/checkout@v4\n",
            )],
            false,
        ),
        (
            "uses on the next line",
            without,
            vec![(
                ci,
                "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses:\n          actions/checkout@v4\n",
            )],
            true,
        ),
        (
            "uses in a flow mapping",
            without,
            vec![(ci, "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - {uses: actions/checkout@v4}\n")],
            true,
        ),
        (
            "renovate key of package.json",
            without,
            vec![
                (ci, uses_action),
                ("package.json", "{\"name\": \"x\", \"renovate\": {\"extends\": [\"config:recommended\"]}}"),
            ],
            false,
        ),
        (
            "package.json without renovate",
            without,
            vec![(ci, uses_action), ("package.json", "{\"name\": \"x\"}")],
            true,
        ),
        ("renovate in .github", without, vec![(ci, uses_action), (".github/renovate.json5", "{}")], false),
    ];
    for (i, (name, src, files, want)) in tests.into_iter().enumerate() {
        let root = write_project(&format!("dep-missing-{i}"), &files);
        let errs = lint_dependabot(src, pedantic(), Some(&root));
        if !want {
            assert!(errs.is_empty(), "{name}: {errs:?}");
            continue;
        }
        assert!(
            errs.len() == 1
                && errs[0].id == "dependabot-missing-actions-update"
                && errs[0].line == 1
                && errs[0].fix.is_none(),
            "{name}: {errs:?}"
        );
    }
    // not enabled by default
    let root = write_project("dep-missing-default", &[(ci, uses_action)]);
    assert!(lint_dependabot(without, parse("rules:\n  dependabot-cooldown: off\n"), Some(&root)).is_empty());
}

const COMPOSITE: &str =
    "runs:\n  using: composite\n  steps:\n    - uses: actions/setup-node@v4\n    - run: echo\n      shell: bash\n";
const WORKFLOW_WITH_SETUP: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/setup\n      - uses: actions/checkout@v4\n";

/// `TestDependabotMissingActionsUpdateLocalActions`: with the unsafe fix of a single "directory: /".
#[test]
fn missing_actions_update_local_actions() {
    let npm =
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n";
    let gh = |dirs: &str| {
        format!("{npm}  - package-ecosystem: github-actions\n{dirs}    schedule:\n      interval: weekly\n")
    };
    let files = [
        (".github/workflows/ci.yml", WORKFLOW_WITH_SETUP),
        (".github/actions/setup/action.yml", COMPOSITE),
        (".github/actions/other/action.yml", COMPOSITE),
        (
            ".github/actions/nouses/action.yml",
            "runs:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n",
        ),
        (
            ".github/actions/local/action.yml",
            "runs:\n  using: composite\n  steps:\n    - uses: ./.github/actions/nouses\n    - uses: docker://alpine:3\n",
        ),
    ];
    let second = "  - package-ecosystem: github-actions\n    directory: /.github/actions/setup\n    schedule:\n      interval: weekly\n";
    let names = "  - package-ecosystem: github-actions\n    directories: [\"/.github/actions/setup\", \"/.github/actions/other\"]\n    schedule:\n      interval: weekly\n";
    let fixed = gh("    directories: [\"/\", \"/.github/actions/**/*\"]\n");
    // the source, whether it is reported, the source after the unsafe fixes ("" for a finding without a fix)
    let tests: Vec<(&str, String, bool, String)> = vec![
        ("directory /", gh("    directory: /\n"), true, fixed.clone()),
        ("quoted directory", gh("    directory: \"/\"\n"), true, fixed.clone()),
        (
            "directories with the glob",
            gh("    directories:\n      - /\n      - /.github/actions/**/*\n"),
            false,
            String::new(),
        ),
        (
            "directories with the names",
            gh("    directories: [\"/\", \"/.github/actions/setup\", \"/.github/actions/other\"]\n"),
            false,
            String::new(),
        ),
        (
            "directories with one name",
            gh("    directories: [\"/\", \"/.github/actions/setup\"]\n"),
            true,
            String::new(),
        ),
        ("a second update for the actions", format!("{}{second}", gh("    directory: /\n")), true, String::new()),
        ("a glob in directory is not expanded", gh("    directory: /.github/actions/*\n"), true, String::new()),
        ("only the actions with directories", gh("    directories: [\"/.github/actions/*\"]\n"), false, String::new()),
        (
            "a glob in directory next to the names",
            format!("{}{names}", gh("    directory: /.github/actions/*\n")),
            false,
            String::new(),
        ),
    ];
    for (i, (name, src, want, fixed)) in tests.into_iter().enumerate() {
        let root = write_project(&format!("dep-local-{i}"), &files);
        let got = missing_update_messages(&src, &root);
        if !want {
            assert!(got.is_empty(), "{name}: {got:?}");
            continue;
        }
        assert_eq!(got.len(), 1, "{name}: {got:?}");
        let m = &got[0].message;
        assert!(
            m.contains("local composite actions") && !m.contains("nouses") && !m.contains("/.github/actions/local"),
            "{name}: {m}"
        );
        if fixed.is_empty() {
            assert!(got[0].fix.is_none() && got[0].no_fix.is_some(), "{name}: want no fix with a reason: {:?}", got[0]);
            continue;
        }
        assert!(got[0].fix.as_ref().is_some_and(|f| f.unsafe_), "{name}: want an unsafe fix: {:?}", got[0].fix);
        let (safe, n) = apply_fixes(src.as_bytes(), &got, FixMode::Safe);
        assert!(n == 0 && safe == src.as_bytes(), "{name}: the unsafe fix was applied by default");
        let (out, n) = apply_fixes(src.as_bytes(), &got, FixMode::Unsafe);
        assert_eq!((n, String::from_utf8(out.clone()).unwrap()), (1, fixed.clone()), "{name}");
        let again = lint_dependabot(&fixed, pedantic(), Some(&root));
        assert!(again.is_empty(), "{name}: the fixed source still has findings: {again:?}");
    }
    let root = write_project(
        "dep-local-none",
        &[
            (".github/workflows/ci.yml", WORKFLOW_WITH_SETUP),
            (
                ".github/actions/setup/action.yml",
                "runs:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n",
            ),
        ],
    );
    assert!(
        lint_dependabot(&gh("    directory: /\n"), pedantic(), Some(&root)).is_empty(),
        "no local action with external uses"
    );
    let mut with_renovate = files.to_vec();
    with_renovate.push(("renovate.json", "{}"));
    let root = write_project("dep-local-renovate", &with_renovate);
    assert!(lint_dependabot(&gh("    directory: /\n"), pedantic(), Some(&root)).is_empty(), "renovate");
}

/// `TestDependabotMissingActionsUpdateIgnoresDisabledUpdates`.
#[test]
fn missing_actions_update_ignores_disabled_updates() {
    let composite = "runs:\n  using: composite\n  steps:\n    - uses: actions/setup-node@v4\n";
    let workflow = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let with_actions = vec![(".github/workflows/ci.yml", workflow), (".github/actions/setup/action.yml", composite)];
    let no_external = vec![(
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    )];
    let update = |dirs: &str, extra: &str| {
        format!("  - package-ecosystem: github-actions\n{dirs}    schedule:\n      interval: weekly\n{extra}")
    };
    let head = "version: 2\nupdates:\n";
    let tests = vec![
        (
            "only a disabled update",
            &with_actions,
            format!("{head}{}", update("    directory: /\n", "    open-pull-requests-limit: 0\n")),
            "is disabled",
        ),
        (
            "only an update which ignores everything",
            &with_actions,
            format!("{head}{}", update("    directory: /\n", "    ignore:\n      - dependency-name: \"*\"\n")),
            "is disabled",
        ),
        (
            "a disabled update next to an active one which covers everything",
            &with_actions,
            format!(
                "{head}{}{}",
                update("    directories: [\"/\", \"/.github/actions/**/*\"]\n", "    open-pull-requests-limit: 5\n"),
                update("    directory: /\n", "    open-pull-requests-limit: 0\n")
            ),
            "",
        ),
        (
            "the active one is the root, the actions are in a disabled one",
            &with_actions,
            format!(
                "{head}{}{}",
                update("    directory: /\n", "    open-pull-requests-limit: 5\n"),
                update("    directories: [\"/.github/actions/setup\"]\n", "    open-pull-requests-limit: 0\n")
            ),
            "does not cover the local composite actions",
        ),
        (
            "the actions are in an active one and the root in a disabled one",
            &with_actions,
            format!(
                "{head}{}{}",
                update("    directory: /\n", "    open-pull-requests-limit: 0\n"),
                update("    directories: [\"/.github/actions/setup\"]\n", "    open-pull-requests-limit: 5\n")
            ),
            "",
        ),
        (
            "a limit of 5",
            &with_actions,
            format!(
                "{head}{}",
                update("    directories: [\"/\", \"/.github/actions/setup\"]\n", "    open-pull-requests-limit: 5\n")
            ),
            "",
        ),
        (
            "a disabled update and no action to update",
            &no_external,
            format!("{head}{}", update("    directory: /\n", "    open-pull-requests-limit: 0\n")),
            "",
        ),
    ];
    for (i, (name, files, src, want)) in tests.into_iter().enumerate() {
        let root = write_project(&format!("dep-disabled-{i}"), files);
        let got = missing_update_messages(&src, &root);
        if want.is_empty() {
            assert!(got.is_empty(), "{name}: {got:?}");
        } else {
            assert!(got.len() == 1 && got[0].message.contains(want), "{name}: {got:?}");
        }
    }
}

/// `TestDependabotMissingActionsUpdateExternalActionsOnlyInLocalActions`.
#[test]
fn missing_actions_update_external_actions_only_in_local_actions() {
    let plain = "runs:\n  using: composite\n  steps:\n    - run: echo\n      shell: bash\n";
    let files = vec![
        (
            ".github/workflows/ci.yml",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n",
        ),
        (".github/actions/x/action.yml", "runs:\n  using: composite\n  steps:\n    - uses: actions/checkout@v4\n"),
        (".github/actions/plain/action.yml", plain),
    ];
    let head =
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n";
    let update = |extra: &str| {
        format!(
            "{head}  - package-ecosystem: github-actions\n    directory: /\n    schedule:\n      interval: weekly\n{extra}"
        )
    };
    let only_plain = vec![
        (
            ".github/workflows/ci.yml",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/plain\n",
        ),
        (".github/actions/plain/action.yml", plain),
    ];
    let none = vec![(
        ".github/workflows/ci.yml",
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
    )];
    let tests = vec![
        ("all updates disabled", &files, update("    open-pull-requests-limit: 0\n"), "is disabled"),
        ("no github-actions update", &files, head.to_string(), "no update has"),
        (
            "an active update which does not cover the action",
            &files,
            update(""),
            "does not cover the local composite actions",
        ),
        ("no external action anywhere", &only_plain, update("    open-pull-requests-limit: 0\n"), ""),
        ("no external action and no update", &none, head.to_string(), ""),
    ];
    for (i, (name, files, src, want)) in tests.into_iter().enumerate() {
        let root = write_project(&format!("dep-only-local-{i}"), files);
        let got = missing_update_messages(&src, &root);
        if want.is_empty() {
            assert!(got.is_empty(), "{name}: {got:?}");
        } else {
            assert!(got.len() == 1 && got[0].message.contains(want), "{name}: {got:?}");
        }
    }
}

/// `TestDependabotMissingActionsUpdateMessageWhereActionsAre` and
/// `TestDependabotMissingActionsUpdateAdviceKeepsConfiguredDirectories`.
#[test]
fn missing_actions_update_messages() {
    let workflow =
        |uses: &str| format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n");
    let local = "runs:\n  using: composite\n  steps:\n    - uses: actions/checkout@v4\n";
    let head =
        "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n";
    let disabled = format!(
        "{head}  - package-ecosystem: github-actions\n    directory: /\n    open-pull-requests-limit: 0\n    schedule:\n      interval: weekly\n"
    );
    let (wf_checkout, wf_local) = (workflow("actions/checkout@v4"), workflow("./.github/actions/x"));
    let ci = ".github/workflows/ci.yml";
    let x = ".github/actions/x/action.yml";
    let keep = "version: 2\nupdates:\n  - package-ecosystem: github-actions\n    directories: [\"/\", \"/tools/*\"]\n";
    let cases: Vec<(&str, Files, String, &str)> = vec![
        (
            "missing, workflows only",
            vec![(ci, &wf_checkout)],
            head.to_string(),
            r#"this repository uses actions in its workflows but no update has the "github-actions" package ecosystem, so Dependabot never updates them. add an update with "package-ecosystem: github-actions" and "directory: /""#,
        ),
        (
            "missing, local actions only",
            vec![(ci, &wf_local), (x, local)],
            head.to_string(),
            r#"this repository uses actions in the local composite actions in "/.github/actions/x" but no update has the "github-actions" package ecosystem, so Dependabot never updates them. add an update with "package-ecosystem: github-actions" and "directories: ["/", "/.github/actions/**/*"]""#,
        ),
        (
            "missing, both",
            vec![(ci, &wf_checkout), (x, local)],
            head.to_string(),
            r#"this repository uses actions in its workflows and in the local composite actions in "/.github/actions/x" but no update has the "github-actions" package ecosystem, so Dependabot never updates them. add an update with "package-ecosystem: github-actions" and "directories: ["/", "/.github/actions/**/*"]""#,
        ),
        (
            "disabled, workflows only",
            vec![(ci, &wf_checkout)],
            disabled.clone(),
            r#"this repository uses actions in its workflows but every update with the "github-actions" package ecosystem is disabled ("open-pull-requests-limit: 0", or an "ignore" of every dependency), so Dependabot never updates them. enable one of them"#,
        ),
        (
            "disabled, local actions only",
            vec![(ci, &wf_local), (x, local)],
            disabled.clone(),
            r#"this repository uses actions in the local composite actions in "/.github/actions/x" but every update with the "github-actions" package ecosystem is disabled ("open-pull-requests-limit: 0", or an "ignore" of every dependency), so Dependabot never updates them. enable one of them with "directories: ["/", "/.github/actions/**/*"]""#,
        ),
        (
            "disabled update keeps the directories",
            vec![(ci, &wf_local), (x, local)],
            format!("{keep}    open-pull-requests-limit: 0\n    schedule:\n      interval: weekly\n"),
            r#"this repository uses actions in the local composite actions in "/.github/actions/x" but every update with the "github-actions" package ecosystem is disabled ("open-pull-requests-limit: 0", or an "ignore" of every dependency), so Dependabot never updates them. enable one of them with "directories: ["/", "/tools/*", "/.github/actions/**/*"]""#,
        ),
        (
            "update which does not cover the actions keeps the directories",
            vec![(ci, &wf_local), (x, local)],
            format!("{keep}    schedule:\n      interval: weekly\n"),
            r#"the "github-actions" update does not cover the local composite actions in "/.github/actions/x", which use actions, so Dependabot never updates them: it reads the workflows and the "action.yml" of the directories it is given, and the directory "/" is the workflows and the root only. add them: "directories: ["/", "/tools/*", "/.github/actions/**/*"]""#,
        ),
    ];
    for (i, (name, files, src, want)) in cases.into_iter().enumerate() {
        let root = write_project(&format!("dep-msg-{i}"), &files);
        let got: Vec<String> = missing_update_messages(&src, &root).into_iter().map(|e| e.message).collect();
        assert_eq!(got, [want], "{name}");
    }
}

/// `TestDependabotUsesFormsAgreeInWorkflowsAndActions`: both checks of dependabot-missing-actions-update agree on which
/// `uses:` forms Dependabot can update.
#[test]
fn uses_forms_agree_in_workflows_and_actions() {
    use jactionlint_rules::rules::dependabot_missing_actions_update::{
        has_external_actions, local_actions_with_external_uses,
    };
    use jactionlint_workflow::graph::CallGraph;
    for (i, (name, uses, want)) in [
        ("a local action", "./.github/actions/x", false),
        ("a local action by the self repository form", "$/.github/actions/x", false),
        ("a docker image", "docker://alpine:3", false),
        ("an action", "actions/checkout@v4", true),
        ("an action in a subdirectory", "github/codeql-action/init@v3", true),
        ("a pinned action", "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683", true),
        ("a reusable workflow", "octo/repo/.github/workflows/x.yml@v1", true),
        ("an expression", "${{ vars.ACTION }}", false),
        ("an expression in the ref", "actions/checkout@${{ vars.REF }}", false),
    ]
    .into_iter()
    .enumerate()
    {
        let root = write_project(
            &format!("dep-forms-wf-{i}"),
            &[(
                ".github/workflows/ci.yml",
                &format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n"),
            )],
        );
        assert_eq!(
            has_external_actions(&root.join(".github/workflows").to_string_lossy()),
            want,
            "workflow step: {name}"
        );
        let root = write_project(
            &format!("dep-forms-action-{i}"),
            &[
                (
                    ".github/workflows/ci.yml",
                    "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n",
                ),
                (".github/actions/x/action.yml", &format!("runs:\n  using: composite\n  steps:\n    - uses: {uses}\n")),
            ],
        );
        let r = root.to_string_lossy().into_owned();
        let dirs = local_actions_with_external_uses(&r, &CallGraph::new(&r).action_paths());
        assert_eq!(dirs.len() == 1, want, "composite action step: {name}: {dirs:?}");
    }
    for (i, (uses, want)) in
        [("octo/repo/.github/workflows/x.yml@v1", true), ("./.github/workflows/x.yml", false), ("${{ vars.W }}", false)]
            .into_iter()
            .enumerate()
    {
        let root = write_project(
            &format!("dep-forms-job-{i}"),
            &[(".github/workflows/ci.yml", &format!("on: push\njobs:\n  a:\n    uses: {uses}\n"))],
        );
        assert_eq!(has_external_actions(&root.join(".github/workflows").to_string_lossy()), want, "job uses {uses:?}");
    }
}
