//! The tests which guard the files of the repository and the promises of the project rather than the findings of a
//! rule: the rule IDs are stable, the profile of every rule is a reviewed decision, the docs describe every rule and
//! every option, and the demo of the README is what jactionlint prints. They were Go tests of v2
//! (rule_registry_test.go, rule_profiles_test.go, command_options_test.go, checks_index_test.go,
//! action_file_test.go, ux_test.go, pre_commit_hooks_test.go and docs_demo_test.go), ported when the Go code was
//! deleted.
//!
//! Update modes:
//!
//! - `JACTIONLINT_UPDATE_RULE_IDS=<name> cargo test -p jactionlint --test repo_guards rule_ids_are_stable` appends the
//!   IDs of new rules to testdata/rule_ids.d/<name>.txt (`mise run rule-ids <name>`);
//! - `JACTIONLINT_UPDATE_PROFILES=1 cargo test -p jactionlint --test repo_guards rule_profiles_snapshot` writes
//!   testdata/profiles.txt.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use common::root;
use jactionlint::cli::options::{Cli, LEGACY_OPTIONS};
use jactionlint_config::registry::{
    LEGACY_RULE_ORDER, Profile, RuleGroup, RuleInfo, lookup_renamed, lookup_rule, renamed_rules, rules,
};
use jactionlint_core::Severity;
use regex::Regex;

fn read(rel: &str) -> String {
    let p = root().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n")
}

/// The id of an anchor line of docs/checks.md (`reAnchorLine` of explain.go).
fn anchor_line(l: &str) -> Option<&str> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"^<a id="([^"]+)"></a>\s*$"#).unwrap());
    re.captures(l).map(|c| c.get(1).unwrap().as_str())
}

fn fail(errors: Vec<String>) {
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

// ---------------------------------------------------------------------------------------------------------------
// The rule registry (rule_registry_test.go)

/// `TestRuleRegistryIsWellFormed`.
#[test]
fn rule_registry_is_well_formed() {
    let checks = read("docs/checks.md");
    let id_re = Regex::new(r"^[a-z][a-z0-9]*(-[a-z0-9]+)*$").unwrap();
    let mut errors = vec![];
    let mut seen = BTreeSet::new();
    let mut prev = "";
    for r in rules() {
        if !id_re.is_match(r.id) {
            errors.push(format!("rule ID {:?} must be kebab-case", r.id));
        }
        if !seen.insert(r.id) {
            errors.push(format!("rule ID {:?} is registered twice", r.id));
        }
        if r.id <= prev {
            errors.push(format!("rule ID {:?} must be sorted after {prev:?}", r.id));
        }
        prev = r.id;
        if r.summary.is_empty() || !r.summary.ends_with('.') {
            errors.push(format!("rule {:?} must have a summary which ends with a period: {:?}", r.id, r.summary));
        }
        if r.default_level == Severity::Off {
            errors.push(format!("rule {:?} has the invalid default level off", r.id));
        }
        if r.online && r.profile.is_some() {
            errors.push(format!("online rule {:?} must be independent of the profile", r.id));
        }
        if !r.docs_anchor.is_empty() && !checks.contains(&format!("<a id=\"{}\"></a>", r.docs_anchor)) {
            errors.push(format!(
                "rule {:?} refers to anchor {:?} which does not exist in docs/checks.md",
                r.id, r.docs_anchor
            ));
        }
        for o in r.options {
            if o.name.is_empty() || o.name == "level" {
                errors.push(format!("rule {:?} has an option with invalid name {:?}", r.id, o.name));
            }
        }
        if !r.doc_url().ends_with(&format!("/rules#{}", r.id)) {
            errors.push(format!("unexpected doc URL {:?}", r.doc_url()));
        }
    }
    assert!(lookup_rule("unpinned-uses").is_some());
    assert!(lookup_rule("no-such-rule").is_none());
    fail(errors);
}

/// The file of rule_ids.d which lists the IDs merged into another rule before the first release.
const REMOVED_BEFORE_RELEASE: &str = "removed-before-release.txt";

/// `TestRuleIDsAreStable`. Rule IDs are public API: they are written in configuration files, ignore comments and CI
/// annotations. testdata/rule_ids.d/*.txt is the snapshot of every ID that has been released. Removing or renaming an
/// ID breaks users, so it fails this test. A new rule adds its ID with `JACTIONLINT_UPDATE_RULE_IDS=<name>`, which
/// writes rule_ids.d/<name>.txt, so that every batch of rules owns a file.
#[test]
fn rule_ids_are_stable() {
    let dir = root().join("testdata/rule_ids.d");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no snapshot files in {}", dir.display());

    let mut snapshot = BTreeMap::new();
    let mut retired = BTreeSet::new();
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        for line in std::fs::read_to_string(f).unwrap().lines() {
            let id = line.trim();
            if id.is_empty() || id.starts_with('#') {
                continue;
            }
            snapshot.insert(id.to_string(), name.clone());
            if name == REMOVED_BEFORE_RELEASE {
                retired.insert(id.to_string());
            }
        }
    }

    let mut errors = vec![];
    for (id, file) in &snapshot {
        if retired.contains(id) {
            // Merged into another rule before the release. It must stay accepted as an alias
            if lookup_rule(id).is_some() {
                errors.push(format!(
                    "rule ID {id:?} is listed in {file} but is registered again. a retired ID is never reused"
                ));
            }
            match lookup_renamed(id) {
                None => errors.push(format!(
                    "rule ID {id:?} (listed in {file}) was merged into another rule but is not in the renamed rules, so ignores of it stop working"
                )),
                Some(rr) if lookup_rule(rr.id).is_none() => {
                    errors.push(format!("retired rule ID {id:?} points to {:?}, which is not registered", rr.id))
                }
                Some(_) => {}
            }
            continue;
        }
        if lookup_rule(id).is_none() {
            errors.push(format!(
                "rule ID {id:?} (listed in {file}) was removed or renamed. IDs are stable; keep it registered"
            ));
        }
    }
    for rr in renamed_rules() {
        if !retired.contains(rr.old) {
            errors.push(format!(
                "the renamed rules have {:?}, which testdata/rule_ids.d/{REMOVED_BEFORE_RELEASE} does not list",
                rr.old
            ));
        }
    }

    let added: Vec<&str> = rules().iter().map(|r| r.id).filter(|id| !snapshot.contains_key(*id)).collect();
    if !added.is_empty() {
        if let Ok(name) = std::env::var("JACTIONLINT_UPDATE_RULE_IDS") {
            assert!(
                Regex::new(r"^[a-z0-9][a-z0-9_-]*$").unwrap().is_match(&name),
                "invalid JACTIONLINT_UPDATE_RULE_IDS name {name:?}"
            );
            let dst = dir.join(format!("{name}.txt"));
            let mut out = std::fs::read_to_string(&dst).unwrap_or_default();
            for id in &added {
                // rules() is sorted by ID
                out.push_str(id);
                out.push('\n');
            }
            std::fs::write(&dst, out).unwrap();
            eprintln!("wrote {} rule IDs to {}", added.len(), dst.display());
        } else {
            for id in added {
                errors.push(format!(
                    "rule ID {id:?} is in no testdata/rule_ids.d/*.txt. run: mise run rule-ids <name> \
                     (JACTIONLINT_UPDATE_RULE_IDS=<name> cargo test -p jactionlint --test repo_guards rule_ids_are_stable)"
                ));
            }
        }
    }
    fail(errors);
}

/// The Rust files of the crates, but the tests and the rule table.
fn source_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                if name != "tests" && name != "testdata" {
                    walk(&p, out);
                }
            } else if name.ends_with(".rs")
                && name != "rule_table.rs"
                && name != "tests.rs"
                && !name.ends_with("_tests.rs")
            {
                out.push(p);
            }
        }
    }
    let mut out = vec![];
    for e in std::fs::read_dir(root().join("crates")).unwrap() {
        let src = e.unwrap().path().join("src");
        if src.is_dir() {
            walk(&src, &mut out);
        }
    }
    out.sort();
    out
}

/// `TestRuleIDsInSourceMatchRegistry`: every ID which the code reports by a literal is registered, and every
/// registered ID appears in the code outside the table, so that a typo of an ID which no test input triggers fails.
#[test]
fn rule_ids_in_source_match_registry() {
    let report = Regex::new(r#"\b(?:report_id|report_range|error_id_at|error_id|errorf_id)\(\s*"([^"]+)""#).unwrap();
    let literal = Regex::new(r#""([a-z][a-z0-9]*(?:-[a-z0-9]+)*)""#).unwrap();
    let mut used = BTreeSet::new();
    let mut errors = vec![];
    for f in source_files() {
        let src = std::fs::read_to_string(&f).unwrap();
        for c in report.captures_iter(&src) {
            let id = &c[1];
            if lookup_rule(id).is_none() {
                errors.push(format!("{}: rule ID {id:?} is reported but not registered", f.display()));
            }
        }
        for c in literal.captures_iter(&src) {
            used.insert(c[1].to_string());
        }
    }
    for r in rules() {
        if !used.contains(r.id) {
            errors.push(format!("rule ID {:?} is registered but no source names it", r.id));
        }
    }
    fail(errors);
}

/// `TestRuleFactoryOrderIsStable`, the part on the registry: the legacy rules are known.
#[test]
fn legacy_rule_order_is_unique() {
    let set: BTreeSet<_> = LEGACY_RULE_ORDER.iter().collect();
    assert_eq!(set.len(), LEGACY_RULE_ORDER.len(), "LEGACY_RULE_ORDER has a duplicate");
}

// ---------------------------------------------------------------------------------------------------------------
// The profiles (rule_profiles_test.go)

/// The line of testdata/profiles.txt for a rule: "id profile group level". The profile is "online" for the rules
/// which only run with --online and "configured" for the ones no profile enables.
fn profile_snapshot_line(r: &RuleInfo) -> String {
    let profile = match r.profile {
        _ if r.online => "online",
        None => "configured",
        Some(p) => p.as_str(),
    };
    format!("{} {profile} {} {}", r.id, r.group.as_str(), r.default_level.as_str())
}

/// `TestRuleProfilesSnapshot`. The profile and the level of every rule are a decision: they decide which workflows
/// fail in a repository that follows a profile. testdata/profiles.txt records them, so changing one needs a change of
/// the snapshot that a reviewer sees, and a new rule needs its line. `JACTIONLINT_UPDATE_PROFILES=1` writes the file;
/// put the table of the changes in the description of the pull request.
#[test]
fn rule_profiles_snapshot() {
    let path = root().join("testdata/profiles.txt");
    let want: Vec<String> = rules().iter().map(profile_snapshot_line).collect();
    if std::env::var_os("JACTIONLINT_UPDATE_PROFILES").is_some() {
        std::fs::write(&path, want.join("\n") + "\n").unwrap();
        return;
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let have: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut errors = vec![];
    for l in &have {
        if !want.iter().any(|w| w == l) {
            errors.push(format!(
                "testdata/profiles.txt has {l:?}, which no rule has any more (profile, group or level changed, or the rule is gone). run the test with JACTIONLINT_UPDATE_PROFILES=1 after deciding it"
            ));
        }
    }
    for l in &want {
        if !have.contains(&l.as_str()) {
            errors.push(format!(
                "testdata/profiles.txt lacks {l:?}. a new rule needs the decision of its profile; run the test with JACTIONLINT_UPDATE_PROFILES=1"
            ));
        }
    }
    fail(errors);
}

/// `TestRuleProfilesInvariants`: each profile includes the one before it, the rules of the default profile report
/// errors, and the correctness profile has no security posture or policy rule but the documented ones.
#[test]
fn rule_profiles_invariants() {
    // Rules of the policy or security group that the correctness profile has anyway
    let correctness_exceptions = [
        "template-injection",              // actionlint reports the untrusted inputs in a script too
        "hardcoded-container-credentials", // actionlint has the check (credentials)
        "expired-ignore",                  // it reports the config's own ignores that expired, which the user asked for
        "unused-baseline-entry",           // it only runs with --baseline-check, which the user asked for
    ];
    // Rules of the correctness and default profiles that are not errors
    let not_error = ["unused-baseline-entry"]; // an info finding by design; only --baseline-check produces it
    let mut errors = vec![];
    for r in rules() {
        let Some(p) = r.profile else { continue };
        if r.online {
            continue;
        }
        if p == Profile::Correctness && r.group != RuleGroup::Correctness && !correctness_exceptions.contains(&r.id) {
            errors.push(format!(
                "rule {:?} ({}) is in the correctness profile, which has only the correctness group",
                r.id,
                r.group.as_str()
            ));
        }
        if p != Profile::Pedantic && r.default_level != Severity::Error && !not_error.contains(&r.id) {
            errors.push(format!(
                "rule {:?} of the {} profile reports {} but the rules of the correctness and default profiles are errors",
                r.id,
                p.as_str(),
                r.default_level.as_str()
            ));
        }
    }
    assert!(
        Profile::Pedantic.includes(Profile::Default)
            && Profile::Default.includes(Profile::Correctness)
            && !Profile::Correctness.includes(Profile::Default),
        "each profile must include the one before it"
    );
    fail(errors);
}

// ---------------------------------------------------------------------------------------------------------------
// docs/checks.md

/// `TestEveryRuleHasADocsAnchor` (ux_test.go).
#[test]
fn every_rule_has_a_docs_anchor() {
    let elsewhere = ["yaml-syntax", "required-actions", "unused-baseline-entry"];
    let missing: Vec<&str> =
        rules().iter().filter(|r| r.docs_anchor.is_empty() && !elsewhere.contains(&r.id)).map(|r| r.id).collect();
    assert!(missing.is_empty(), "rules without a docs anchor: {missing:?}");
}

/// `TestActionScopeIsDocumented` (action_file_test.go): the table of the section about composite actions names every
/// rule.
#[test]
fn action_scope_is_documented() {
    let doc = read("docs/checks.md");
    let i = doc
        .find("<a id=\"check-composite-actions\"></a>")
        .expect("docs/checks.md has no section for composite actions");
    let mut sec = &doc[i..];
    if let Some(j) = sec[1..].find("<a id=\"") {
        sec = &sec[..j + 1];
    }
    let missing: Vec<&str> = rules().iter().map(|r| r.id).filter(|id| !sec.contains(&format!("`{id}`"))).collect();
    assert!(
        missing.is_empty(),
        "the table of composite actions in docs/checks.md does not mention the rules {missing:?}"
    );
}

/// `TestChecksIndexListsEverySection`: the index at the top of docs/checks.md links every section, and every
/// subsection that has an anchor of its own. The list is written by hand.
#[test]
fn checks_index_lists_every_section() {
    let doc = read("docs/checks.md");
    let lines: Vec<&str> = doc.split('\n').collect();
    let first = lines.iter().position(|l| anchor_line(l).is_some()).expect("docs/checks.md has no section anchors");
    let index = lines[..first].join("\n");
    let linked: BTreeSet<&str> =
        Regex::new(r"\]\(#([^)\s]+)\)").unwrap().captures_iter(&index).map(|c| c.get(1).unwrap().as_str()).collect();

    // A run of anchor lines directly above a heading are the names of one section: one link is enough.
    let mut errors = vec![];
    let mut fence = false;
    let mut block: Vec<&str> = vec![];
    for l in &lines[first..] {
        if l.starts_with("```") {
            fence = !fence;
        }
        if fence {
            continue;
        }
        if let Some(id) = anchor_line(l) {
            block.push(id);
            continue;
        }
        if l.starts_with('#') {
            if !block.is_empty() && !block.iter().any(|id| linked.contains(id)) {
                errors.push(format!("the index at the top of docs/checks.md does not link {l:?} (anchors {block:?})"));
            }
            block.clear();
        } else if !l.trim().is_empty() {
            block.clear(); // an anchor that is not above a heading names part of the text above it
        }
    }
    fail(errors);
}

/// `TestChecksPageSkipsNoOutput` (scripts/check-checks): every output of the checks page is generated and verified.
#[test]
fn checks_page_skips_no_output() {
    let doc = read("docs/checks.md");
    for (i, l) in doc.lines().enumerate() {
        assert!(
            l.trim() != "<!-- Skip update output -->",
            "docs/checks.md:{}: an output of the checks page must not be skipped",
            i + 1
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The command line (command_options_test.go)

/// The long name and the short letter of every option of the linter, as the usage spec declares them.
fn cli_options() -> Vec<(String, Option<char>)> {
    Cli::spec()
        .root
        .flags
        .iter()
        .filter(|f| !f.hide)
        .map(|f| (f.flag.longs[0].to_string(), f.flag.shorts.first().map(|c| *c as char)))
        .collect()
}

/// jactionlint.usage.kdl is the spec of this command line, as `cargo xtask cli-doc` writes it.
#[test]
fn usage_spec_is_current() {
    let have = read("jactionlint.usage.kdl");
    let have: String = have.lines().filter(|l| !l.starts_with("//")).map(|l| format!("{l}\n")).collect();
    assert_eq!(
        have.trim_end(),
        Cli::to_kdl().trim_end(),
        "jactionlint.usage.kdl is out of date: run `cargo xtask cli-doc` (mise run cli-doc)"
    );
}

/// `TestCLIOptionsAreDocumented`: docs/cli.md and the man page name every option, and the migration guide of v2 the
/// options which replace one of v1.
#[test]
fn cli_options_are_documented() {
    let word =
        |option: &str| Regex::new(&format!(r"(^|[^A-Za-z0-9-]){}($|[^A-Za-z0-9-])", regex::escape(option))).unwrap();
    let mut errors = vec![];
    let options = cli_options();
    assert!(options.len() > 50, "the spec lists {} options", options.len());
    for file in ["docs/cli.md", "man/jactionlint.1.ronn"] {
        let text = read(file);
        for (long, short) in &options {
            if !word(&format!("--{long}")).is_match(&text) {
                errors.push(format!("{file} does not document --{long}"));
            }
            if let Some(c) = short
                && !word(&format!("-{c}")).is_match(&text)
            {
                errors.push(format!("{file} does not mention -{c}"));
            }
        }
    }
    let migration = read("docs/v2-migration.md");
    for (_, new) in LEGACY_OPTIONS {
        if !migration.contains(&format!("`{new}")) {
            errors.push(format!("docs/v2-migration.md does not list {new}"));
        }
    }
    fail(errors);
}

/// `TestNoStaleV1Options`: the single-dash long options of v1 stay out of the documentation, the scripts and the
/// workflows. The migration table of docs/v2-migration.md may name them: it sits between the legacy-options markers.
#[test]
fn no_stale_v1_options() {
    let stale = Regex::new(
        r"(^|[^-A-Za-z0-9_./])-(help|profile|format|fix|no-color|color|oneline|diff|rules|rule-ids|min-severity|strict-exit|no-hints|debug|verbose|version|ignore|shellcheck|pyflakes|config-file|init-config|migrate-config|migrate-ignores|stdin-filename|online|baseline|baseline-write|baseline-check|sarif-hide-baselined|online-[a-z-]+)([^A-Za-z0-9_-]|$)",
    )
    .unwrap();
    let mut files: Vec<String> = ["README.md", "CONTRIBUTING.md", "hk.pkl", "mise.toml", "Dockerfile"]
        .iter()
        .filter(|f| root().join(f).exists())
        .map(|f| f.to_string())
        .collect();
    fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(root.join(rel)) else { return };
        for e in entries {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let p = format!("{rel}/{name}");
            if e.file_type().unwrap().is_dir() {
                if !matches!(
                    name.as_str(),
                    "generate-popular-actions"
                        | "node_modules"
                        | ".vitepress"
                        | "public"
                        | "bench"
                        | "fix"
                        | "realworld"
                        | "fuzz"
                ) {
                    walk(root, &p, out);
                }
                continue;
            }
            if name.ends_with("package-lock.json") {
                continue;
            }
            if p.starts_with("testdata/")
                && !name.ends_with(".sh")
                && !name.ends_with(".md")
                && !p.starts_with("testdata/rule_ids.d/")
            {
                continue;
            }
            out.push(p);
        }
    }
    for dir in ["docs", "man", "scripts", ".github", "testdata"] {
        walk(&root(), dir, &mut files);
    }
    files.sort();
    let mut errors = vec![];
    for file in &files {
        let Ok(bytes) = std::fs::read(root().join(file)) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let mut in_table = false;
        for (i, line) in text.split('\n').enumerate() {
            if line.contains("<!-- legacy-options:start -->") {
                in_table = true;
            } else if line.contains("<!-- legacy-options:end -->") {
                in_table = false;
            }
            if in_table {
                continue;
            }
            // the helper tools have options of their own, e.g. `check-checks -fix`
            if line.contains("check-checks") && line.contains("-fix") {
                continue;
            }
            if let Some(c) = stale.captures(line) {
                errors.push(format!(
                    "{file}:{} uses the v1 option -{} (write --{}): {}",
                    i + 1,
                    &c[2],
                    &c[2],
                    line.trim()
                ));
            }
        }
    }
    fail(errors);
}

// ---------------------------------------------------------------------------------------------------------------
// The pre-commit hook of docs/hooks.md (pre_commit_hooks_test.go)

/// `TestPreCommitHooksFiles`: the repository-local pre-commit hook that docs/hooks.md shows runs for everything
/// jactionlint lints (the workflows, the metadata files of actions in any directory and .github/dependabot.yml) and
/// not for look-alikes. v2 checked the hooks of .pre-commit-hooks.yaml, which v3 does not publish. pre-commit matches
/// `files` with Python's re.search; the pattern uses only syntax that the regex crate reads the same way.
#[test]
fn pre_commit_hooks_files() {
    let text = read("docs/hooks.md");
    let patterns: Vec<&str> =
        text.lines().filter_map(|l| l.trim().strip_prefix("files: ")).map(|p| p.trim().trim_matches('\'')).collect();
    assert!(!patterns.is_empty(), "no pre-commit hook found in docs/hooks.md");
    let linted = [
        ".github/workflows/ci.yml",
        ".github/workflows/ci.yaml",
        ".github/workflows/sub/nested.yml",
        "action.yml",
        "action.yaml",
        ".github/actions/setup/action.yml",
        "packages/tool/action.yaml",
        ".github/dependabot.yml",
        ".github/dependabot.yaml",
    ];
    let ignored = [
        "docker-compose.yml",
        "my-action.yml",
        "action.yml.bak",
        "actions.yml",
        "dependabot.yml",
        "src/dependabot.yml",
        ".github/dependabot.yml.orig",
        ".github/ISSUE_TEMPLATE/config.yml",
        ".github/jactionlint.yaml",
        "docs/.github/workflows-notes.yml",
        "src/.github/workflows/ci.yml",
    ];
    let mut errors = vec![];
    for p in linted {
        if !jactionlint_workflow::is_action_path(p)
            && !jactionlint::project::is_dependabot_path(p)
            && !p.starts_with(".github/workflows/")
        {
            errors.push(format!("jactionlint does not lint {p}: fix the test list"));
        }
    }
    for pat in &patterns {
        let re = Regex::new(pat).unwrap_or_else(|e| panic!("files {pat:?}: {e}"));
        for p in linted {
            if !re.is_match(p) {
                errors.push(format!("the hook with files {pat:?} does not run for {p}"));
            }
        }
        for p in ignored {
            if re.is_match(p) {
                errors.push(format!("the hook with files {pat:?} runs for {p}"));
            }
        }
        if pat != &patterns[0] {
            errors.push(format!("a hook has files {pat:?}, the first hook has {:?}", patterns[0]));
        }
    }
    fail(errors);
}

// ---------------------------------------------------------------------------------------------------------------
// The demo of the README and the home page (docs_demo_test.go)

/// The content of the code fence that follows the line "<!-- marker -->".
fn demo_block(src: &str, marker: &str) -> Option<String> {
    let lines: Vec<&str> = src.split('\n').collect();
    for (i, l) in lines.iter().enumerate() {
        if l.trim() != format!("<!-- {marker} -->") {
            continue;
        }
        if i + 1 >= lines.len() || !lines[i + 1].starts_with("```") {
            return None;
        }
        let mut b = String::new();
        for c in &lines[i + 2..] {
            if c.starts_with("```") {
                return Some(b);
            }
            b.push_str(c);
            b.push('\n');
        }
    }
    None
}

/// `TestDocsDemoIsCurrent`. The README and the home page of the site show the same demo: a broken workflow, what
/// jactionlint reports for it and what --fix changes. The blocks are marked with an HTML comment on the line directly
/// above the code fence:
///
/// - `<!-- demo:input -->`: the workflow; it is saved as test.yaml
/// - `<!-- demo:output -->`: the output of `jactionlint --no-color --no-hints test.yaml` (default profile)
/// - `<!-- demo:output-correctness -->`: optional, the same with `--profile correctness`
/// - `<!-- demo:diff -->`: optional, the standard output of the same command with `--diff`
///
/// When it fails after a change of a rule, regenerate the output blocks of both files by running the command in an
/// empty Git repository. The home page draws its picture of the findings from these blocks
/// (docs/.vitepress/home.data.ts).
#[test]
fn docs_demo_is_current() {
    for tool in ["shellcheck", "pyflakes"] {
        if common::tool(tool).is_none() {
            return; // the output of a run depends on it
        }
    }
    let files = ["README.md", "docs/index.md"];
    let mut input = String::new();
    let mut outputs: BTreeMap<&str, String> = BTreeMap::new();
    let mut errors = vec![];
    for file in files {
        let src = read(file);
        let inp = demo_block(&src, "demo:input").unwrap_or_else(|| panic!("{file} has no <!-- demo:input --> block"));
        if input.is_empty() {
            input = inp;
        } else if inp != input {
            errors.push(format!("the demo input of {file} differs from the one of {}", files[0]));
        }
        for name in ["demo:output", "demo:output-correctness", "demo:diff"] {
            let Some(out) = demo_block(&src, name) else {
                assert!(name != "demo:output", "{file} has no <!-- demo:output --> block");
                continue;
            };
            if let Some(prev) = outputs.get(name)
                && prev != &out
            {
                errors.push(format!("the {name} block of {file} differs from the one of {}", files[0]));
            }
            outputs.insert(name, out);
        }
    }

    let dir = common::temp_dir("docs-demo");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join("test.yaml"), &input).unwrap();
    // A configuration file of the machine that runs the test must not change the output
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let home = home.to_string_lossy().into_owned();
    let env = [("XDG_CONFIG_HOME", home.as_str()), ("HOME", home.as_str()), ("APPDATA", home.as_str())];
    for (name, want) in &outputs {
        let mut args = vec!["--no-color", "--no-hints"];
        match *name {
            "demo:output-correctness" => args.extend(["--profile", "correctness"]),
            "demo:diff" => args.push("--diff"), // the diff goes to stdout, the findings that are left to stderr
            _ => {}
        }
        args.push("test.yaml");
        let (_, got, _) = common::run::run_bin(Some(&dir), &args, &env);
        if &got != want {
            errors.push(format!(
                "the {name} block of the README and the home page is out of date.\n--- documented\n{want}\n--- jactionlint {}\n{got}",
                args.join(" ")
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    fail(errors);
}
