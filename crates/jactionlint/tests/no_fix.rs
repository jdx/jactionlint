//! The fix fields of the outputs and the reasons why a finding has no fix: no_fix_test.go, no_fix_sites_test.go,
//! no_fix_format_test.go (with the goldens of testdata/nofix), no_fix_invariant_test.go and
//! format_fix_status_test.go.

mod common;

use std::process::Command;
use std::sync::Arc;

use jactionlint::project::Project;
use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::registry::lookup_rule;
use jactionlint_config::{Config, RuleConfig, parse_config};
use jactionlint_core::{NoFixCode, Severity};
use jactionlint_rules::support::helpers::PULL_REQUEST_EVENTS;
use jactionlint_workflow::ast::{Exec, Workflow, walk_steps};
use serde_json::Value;

/// The binary needs both features.
#[cfg(all(feature = "run", feature = "http"))]
const BIN: &str = env!("CARGO_BIN_EXE_jactionlint");

/// `mustParseConfig`, with the correctness profile of the Go tests when the configuration sets none.
fn config(src: &str) -> Config {
    common::with_test_profile(parse_config(src.as_bytes()).unwrap_or_else(|e| panic!("invalid config {src:?}: {e}")))
}

fn linter(cfg: Config, format: &str, out: Output) -> Linter {
    let opts = LinterOptions {
        config: Some(cfg),
        format: format.to_string(),
        working_dir: common::root().to_string_lossy().into_owned(),
        ..Default::default()
    };
    Linter::new(out, Output::discard(), opts).unwrap()
}

/// `lintForNoFix`.
fn lint(cfg: Config, src: &str) -> Vec<Error> {
    linter(cfg, "", Output::discard()).lint("w.yaml", src.as_bytes(), None).unwrap()
}

/// `findNoFix`.
fn find<'a>(errs: &'a [Error], id: &str) -> Option<&'a Error> {
    errs.iter().find(|e| e.id == id)
}

// no_fix_test.go

#[test]
fn no_fix_reasons() {
    const SRC: &str =
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n";
    let mut cfg = common::with_test_profile(Config::default());
    cfg.rules.insert("missing-timeout".into(), RuleConfig::with_level(Severity::Error));
    cfg.rules.insert("unpinned-uses".into(), RuleConfig::with_level(Severity::Error));
    let errs = lint(cfg.clone(), SRC);

    let e = find(&errs, "missing-timeout");
    assert!(
        e.is_some_and(|e| e.fix.is_none()
            && e.no_fix
                .as_ref()
                .is_some_and(|n| n.code == NoFixCode::OptionRequired && n.option == "missing-timeout.default-minutes")),
        "missing-timeout: {e:?}"
    );
    let e = find(&errs, "unpinned-uses");
    assert!(
        e.is_some_and(|e| e.no_fix.as_ref().is_some_and(|n| n.code == NoFixCode::OnlineRequired)),
        "unpinned-uses: {e:?}"
    );
    // An advice-only finding has no reason, which tells it from an unavailable fix
    for e in &errs {
        if e.id.is_empty() || e.fix.is_some() {
            continue;
        }
        if e.no_fix.is_some() && !"missing-timeout unpinned-uses".contains(e.id.as_str()) {
            panic!("{} has a NoFix: {:?}", e.id, e.no_fix);
        }
    }

    // The JSON of the finding (`GetTemplateFields`)
    let (out, buf) = Output::buffer();
    linter(cfg, "json", out).lint("w.yaml", SRC.as_bytes(), None).unwrap();
    let json = buf.text();
    assert!(json.contains(r#""no_fix":{"code":"option-required""#), "JSON: {json}");
}

// no_fix_sites_test.go

const PEDANTIC: &str = "profile: pedantic\nrules:\n  missing-timeout: error\n  mutable-runner-label: warn\n";

/// A case of [`no_fix_sites`].
type Site = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str, Option<NoFixCode>);

/// `TestNoFixSites`: the reason for each place where a rule that can fix a finding does not. A finding whose fix is
/// unavailable says so (a code and a reason), and a finding that the rule never fixes does not.
#[test]
fn no_fix_sites() {
    // name, file, config, source, rule ID, the text of the message which picks the finding ("" for the first),
    // and the code (None: the finding must have no reason at all, it is advice only)
    let tests: &[Site] = &[
        (
            "anonymous workflow with two jobs and no file name",
            "<stdin>",
            PEDANTIC,
            "on: push\njobs:\n  a:\n    name: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    name: b\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "anonymous-definition",
            "workflow has no",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "anonymous job in a flow mapping",
            "w.yaml",
            PEDANTIC,
            "name: w\non: push\njobs:\n  a: {runs-on: ubuntu-latest, steps: [{run: echo}]}\n",
            "anonymous-definition",
            r#"job "a""#,
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "cancel-in-progress is an expression",
            "w.yaml",
            "",
            "on:\n  push:\n    branches: [main]\npermissions: {}\njobs:\n  docs:\n    runs-on: ubuntu-latest\n    environment: github-pages\n    concurrency:\n      group: pages-${{ github.ref }}\n      cancel-in-progress: ${{ github.ref != 'refs/heads/gh-pages' }}\n    steps:\n      - run: echo deploy\n",
            "concurrency-cancels-release",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "concurrency of a pull request workflow with a job that has its own group",
            "w.yaml",
            "",
            "on: pull_request\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    concurrency: own\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "concurrency-limits",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "concurrency of a push workflow is advice only",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "concurrency-limits",
            "",
            None,
        ),
        (
            "tee without -a cannot be edited",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo A=1 >> $GITHUB_ENV\n          echo B=2 | tee $GITHUB_ENV\n",
            "environment-file-redirect",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "mutable runner label without a pin",
            "w.yaml",
            PEDANTIC,
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "mutable-runner-label",
            "",
            Some(NoFixCode::OptionRequired),
        ),
        (
            "mutable runner label of a matrix",
            "w.yaml",
            "profile: pedantic\nrules:\n  mutable-runner-label:\n    level: warn\n    pin:\n      ubuntu-latest: ubuntu-24.04\n",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    steps:\n      - run: echo\n",
            "mutable-runner-label",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "uses path that climbs out of the repository",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout/../../x@v4\n",
            "obfuscation",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "constant expression is advice only",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          X: ${{ 'a' }}\n",
            "obfuscation",
            "",
            None,
        ),
        (
            "pipeline in a step that runs with sh",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - shell: sh\n        run: |\n          curl -s https://example.com | wc -l\n",
            "pipeline-without-pipefail",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "pipeline next to one that quits early",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          curl -s https://example.com | wc -l\n          yes | head -n1\n",
            "pipeline-without-pipefail",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "pipeline in a script that is not a literal block",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: curl -s https://example.com | wc -l\n",
            "pipeline-without-pipefail",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "expansion in a PowerShell script",
            "w.yaml",
            "",
            "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - shell: pwsh\n        run: Write-Host \"${{ github.event.issue.title }}\"\n",
            "template-injection",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "expansion that is not a plain reference",
            "w.yaml",
            "",
            "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"${{ format('{0}!', github.event.issue.title) }}\"\n",
            "template-injection",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "expansion in the script of github-script is advice only",
            "w.yaml",
            "",
            "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: console.log('${{ github.event.issue.title }}')\n",
            "template-injection",
            "",
            None,
        ),
        (
            "cargo install in a quoted word",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo \"install\" ripgrep\n",
            "unlocked-install",
            "cargo install",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "npm install is advice only",
            "w.yaml",
            "",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm install\n",
            "unlocked-install",
            "npm",
            None,
        ),
        (
            "bot condition of a workflow with other events than pull requests",
            "w.yaml",
            "",
            "on: [pull_request_target, workflow_dispatch]\npermissions: {}\njobs:\n  a:\n    if: github.actor == 'dependabot[bot]'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "bot-conditions",
            "",
            Some(NoFixCode::NeedsJudgment),
        ),
        (
            "insecure commands in a flow mapping",
            "w.yaml",
            "",
            "on: push\npermissions: {}\nenv: {ACTIONS_ALLOW_UNSECURE_COMMANDS: true, B: x}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            "insecure-commands",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
        (
            "self-repository path with an anchor",
            "w.yaml",
            "rules:\n  self-repository: warn\n",
            "on: push\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: &p ./.github/actions/x\n",
            "self-repository",
            "",
            Some(NoFixCode::UnsupportedShape),
        ),
    ];
    for (name, file, cfg, src, id, pick, code) in tests {
        let cfg = config(if cfg.is_empty() { "profile: pedantic\n" } else { cfg });
        let errs = linter(cfg, "", Output::discard()).lint(file, src.as_bytes(), None).unwrap();
        let e = errs
            .iter()
            .find(|x| x.id == *id && x.message.contains(pick))
            .unwrap_or_else(|| panic!("{name}: no {id} finding in {errs:?}"));
        assert!(e.fix.is_none(), "{name}: the finding has a fix: {:?}", e.fix);
        match (code, &e.no_fix) {
            (None, Some(n)) => panic!("{name}: an advice-only finding has a reason: {n:?}"),
            (Some(c), None) => panic!("{name}: no reason, want {}", c.as_str()),
            (Some(c), Some(n)) => {
                assert_eq!(n.code, *c, "{name}: code {} ({}), want {}", n.code.as_str(), n.reason, c.as_str());
                assert!(!n.reason.is_empty(), "{name}: the reason is empty");
            }
            (None, None) => {}
        }
    }
}

/// `TestNoFixShellReasons`: the reason of a script that no fix is written for names what stands in the way, not only
/// that it is not bash or sh.
#[test]
fn no_fix_shell_reasons() {
    const TAIL: &str = "      - run: echo \"${{ github.event.issue.title }}\"\n";
    let tests = [
        (
            "pwsh",
            "    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: pwsh\n    steps:\n",
            r#"with the shell "pwsh""#,
            "",
        ),
        ("windows runner", "    runs-on: windows-latest\n    steps:\n", "runs on Windows", "another shell"),
        (
            "self-hosted runner",
            "    runs-on: [self-hosted, gpu]\n    steps:\n",
            "self-hosted or custom runner",
            "Windows",
        ),
        (
            "runs-on expression",
            "    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    steps:\n",
            "chosen by an expression",
            "Windows",
        ),
        (
            "shell expression",
            "    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: ${{ vars.SHELL }}\n    steps:\n",
            "set by an expression",
            "",
        ),
        (
            "bash template",
            "    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: bash -c \"{0}\"\n    steps:\n",
            "options or a template that the fix does not understand",
            "bash and sh only",
        ),
    ];
    for (name, job, want, not_want) in tests {
        let src = format!("on: issues\npermissions: {{}}\njobs:\n  a:\n{job}{TAIL}");
        let errs = lint(config("profile: pedantic\n"), &src);
        let n = find(&errs, "template-injection")
            .and_then(|e| e.no_fix.as_ref())
            .unwrap_or_else(|| panic!("{name}: no reason: {errs:?}"));
        assert!(
            n.code == NoFixCode::UnsupportedShape
                && n.reason.contains(want)
                && (not_want.is_empty() || !n.reason.contains(not_want)),
            "{name}: reason {:?}: want {want:?}, not {not_want:?}",
            n.reason
        );
    }
}

/// A fix of a step whose env:, script, step or job is shared with another place through a YAML anchor and an alias
/// would change that place too (a variable added to a shared env: reaches the other step), so there is none. An
/// anchor elsewhere does not stop the fix. Not in v2, which fixed these.
#[test]
fn no_fix_shared_through_an_alias() {
    const HEAD: &str = "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n";
    const RUN: &str = "echo \"${{ github.event.issue.title }}\"";
    // The reason, or "" for a fix
    const SHARED: &str = "YAML anchor and alias";
    let tests = [
        (
            "env with an anchor",
            format!(
                "      - env: &shared\n          A: 1\n        run: {RUN}\n      - env: *shared\n        run: echo \"${{ISSUE_TITLE:-keep}}\"\n"
            ),
            SHARED,
        ),
        (
            "env is an alias",
            format!(
                "      - env: &shared\n          A: 1\n        run: echo \"${{ISSUE_TITLE:-keep}}\"\n      - env: *shared\n        run: {RUN}\n"
            ),
            SHARED,
        ),
        (
            "script with an anchor",
            format!("      - run: &s |\n          {RUN}\n      - env:\n          A: 1\n        run: *s\n"),
            // The anchor is where the scalar starts, so v2 did not fix it either
            "position of the expression in the file is not exact",
        ),
        (
            "step with an anchor",
            format!("      - &step\n        run: {RUN}\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - *step\n"),
            SHARED,
        ),
        (
            "anchor elsewhere",
            format!(
                "      - run: {RUN}\n      - env: &other\n          A: 1\n        run: echo hi\n      - env: *other\n        run: echo hi\n"
            ),
            "",
        ),
        (
            "anchor elsewhere, env of the step",
            format!(
                "      - env:\n          B: 1\n        run: {RUN}\n      - env: &other\n          A: 1\n        run: echo hi\n      - env: *other\n        run: echo hi\n"
            ),
            "",
        ),
    ];
    for (name, steps, want) in tests {
        let src = format!("{HEAD}{steps}");
        let errs = lint(config("profile: pedantic\n"), &src);
        let found: Vec<&Error> = errs.iter().filter(|e| e.id == "template-injection").collect();
        assert!(!found.is_empty(), "{name}: no finding: {errs:?}");
        for e in found {
            if want.is_empty() {
                assert!(e.fix.is_some(), "{name}: want a fix: {e:?}");
                continue;
            }
            assert!(e.fix.is_none(), "{name}: want no fix: {:?}", e.fix);
            let n = e.no_fix.as_ref().unwrap_or_else(|| panic!("{name}: no reason: {e:?}"));
            assert!(n.code == NoFixCode::UnsupportedShape && n.reason.contains(want), "{name}: reason {:?}", n.reason);
        }
    }
}

// no_fix_format_test.go

/// `noFixGoldenConfig`: the rules whose findings have no applicable fix for a different reason each: a missing option
/// (missing-timeout), a lookup that is off (unpinned-uses), an unsafe fix (insecure-commands), and one that needs a
/// person (template-injection), next to findings with a safe fix and with none by design.
fn no_fix_golden_config() -> Config {
    config(
        "rules:\n  missing-timeout: error\n  unpinned-uses: error\n  missing-permissions: error\n  concurrency-limits: error\n  insecure-commands: error\n  template-injection: error\n",
    )
}

/// `lintNoFixGolden`: testdata/nofix/w.yaml linted in the format.
fn lint_no_fix_golden(format: &str) -> String {
    let (out, buf) = Output::buffer();
    let l = linter(no_fix_golden_config(), format, out);
    let dir = common::testdata().join("nofix");
    let proj = Arc::new(Project::with_config(&dir.to_string_lossy(), None));
    l.lint_file(&dir.join("w.yaml").to_string_lossy(), Some(proj)).unwrap();
    // The path is shown with the separator of the platform; the goldens have `/`, as lintNoFixGolden makes it on Windows
    let out = buf.text();
    if cfg!(windows) { out.replace(r"testdata\\nofix\\", "testdata/nofix/") } else { out }
}

/// `TestNoFixGoldens`: the JSON and the SARIF log of findings that have no applicable fix, byte for byte.
#[test]
fn no_fix_goldens() {
    for (format, file) in [("json", "w.json"), ("sarif", "w.sarif")] {
        let want = std::fs::read_to_string(common::testdata().join("nofix").join(file)).unwrap();
        let mut have = lint_no_fix_golden(format);
        if format == "sarif" {
            // The golden has the version of v2 under `go test`, which is not a semantic version
            have = have
                .replace(&format!("\"version\": \"{}\"", jactionlint::VERSION), "\"version\": \"(devel)\"")
                .lines()
                .filter(|l| !l.contains("\"semanticVersion\""))
                .map(|l| format!("{l}\n"))
                .collect();
        }
        assert_eq!(want, have, "{file}");
    }
}

/// `TestNoFixSARIFContract`: what hk's sarif-diff and code scanning rely on. A result which has no fix to offer has no
/// "fixes" entry at all, and says why in its properties; a finding which is advice only has no reason; and the names
/// of the existing properties are unchanged.
#[test]
fn no_fix_sarif_contract() {
    let doc: Value = serde_json::from_str(&lint_no_fix_golden("sarif")).unwrap();
    let runs = doc["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "one run is expected");
    let want = [
        ("missing-timeout", "option-required"),
        ("unpinned-uses", "online-required"),
        ("insecure-commands", "unsafe-edit"), // the fix exists but SARIF never offers an unsafe one
        ("template-injection", "needs-judgment"),
    ];
    let mut seen = std::collections::BTreeSet::new();
    for res in runs[0]["results"].as_array().unwrap() {
        let id = res["ruleId"].as_str().unwrap();
        let props = &res["properties"];
        let code = props["noFixCode"].as_str().unwrap_or_default();
        let has_fixes = res.get("fixes").is_some();
        if !code.is_empty() {
            assert!(!has_fixes, "{id} has both fixes and noFixCode");
            assert!(props["noFixReason"].as_str().is_some_and(|r| !r.is_empty()), "{id} has a code and no reason");
        }
        match want.iter().find(|w| w.0 == id) {
            Some(w) if w.1 == code => {
                seen.insert(id.to_string());
            }
            Some(_) => {}
            None => assert!(code.is_empty(), "{id}: unexpected noFixCode {code:?}"),
        }
        match id {
            "missing-permissions" => {
                seen.insert(id.to_string());
                assert!(has_fixes, "a finding with a safe fix lost its fixes");
            }
            "concurrency-limits" => {
                seen.insert(id.to_string());
                assert!(code.is_empty(), "an advice-only finding must have no reason: {props}");
            }
            _ => {}
        }
    }
    for (id, code) in want {
        assert!(seen.contains(id), "{id}: noFixCode {code:?} not found");
    }
    for id in ["missing-permissions", "concurrency-limits"] {
        assert!(seen.contains(id), "{id} was not reported, so its case is not tested");
    }
}

/// `TestNoFixJSONUnsafeFixStaysAFix`: an unsafe fix is a fix in the JSON (marked unsafe, with its edits) and has no
/// no_fix: only the SARIF log, which cannot carry an unsafe fix, needs the reason.
#[test]
fn no_fix_json_unsafe_fix_stays_a_fix() {
    let have: Value = serde_json::from_str(&lint_no_fix_golden("json")).unwrap();
    let e =
        have.as_array().unwrap().iter().find(|e| e["id"] == "insecure-commands").expect("no insecure-commands finding");
    assert!(e["fix"]["unsafe"] == true && e.get("no_fix").is_none(), "insecure-commands: {e}");
}

// no_fix_invariant_test.go

/// `adviceOnlyKinds`: the findings of rules that can fix others which the rule never fixes. They have neither a Fix nor
/// a NoFix on purpose: "advice only" is told from "the fix is unavailable" by the absence of a reason. Every other
/// finding of a rule with Fixable set has one or the other.
fn advice_only(e: &Error, w: &Workflow) -> bool {
    match e.id.as_str() {
        // Only the "uses:" paths are fixed; a constant or computed expression is rewritten by a person
        "obfuscation" => !e.message.starts_with("path of "),
        // Only the pedantic finding of a shell variable in the input of an action: the value may be meant as it is
        "malformed-expression-delimiters" => e.message.contains("is not expanded here"),
        // Only the expansions in run: scripts of bash and sh are fixed (a script of github-script, a prompt, a
        // docker option...)
        "template-injection" => !in_run_script(e, w),
        // Only cargo install gets --locked; the other installers are advice
        "unlocked-install" => !e.message.starts_with(r#""cargo install""#),
        // Only the local-actions variant has a fix; the missing or disabled update is for a person to add
        "dependabot-missing-actions-update" => !e.message.contains("local composite actions"),
        // A workflow which is not run for pull requests only: whether a push, tag or manual run may cancel the older
        // ones is left to the person
        "concurrency-limits" => {
            e.message.starts_with(r#""concurrency:" is only a group name"#)
                || w.on.iter().flatten().any(|ev| !PULL_REQUEST_EVENTS.contains(&ev.event_name()))
        }
        // The ignores of the config file are not edited by the fixer
        "unused-ignore" => e.message.starts_with("the ignore for "),
        _ => false,
    }
}

/// `inRunScript`: whether the finding is inside the script of a run: step, the only place where the fix of
/// template-injection works.
fn in_run_script(e: &Error, w: &Workflow) -> bool {
    let mut found = false;
    for j in w.jobs.iter().flat_map(|j| j.values()) {
        walk_steps(j.steps.as_deref().unwrap_or_default(), &mut |s| {
            if let Some(Exec::Run(r)) = &s.exec
                && let Some(run) = &r.run
            {
                let from = run.pos.line;
                if e.line >= from && e.line <= from + run.value.matches('\n').count() + 1 {
                    found = true;
                }
            }
        });
    }
    found
}

/// `TestFixableRulesExplainMissingFix`: the contract of `Error.no_fix`. A finding of a rule which has fixes (fixable)
/// either carries a fix, or says why it has none, or is one of the kinds the rule never fixes. A new site that reports
/// without a fix and without a reason would be advice only by accident.
#[test]
fn fixable_rules_explain_missing_fix() {
    let cfg = config("profile: pedantic\nrules:\n  missing-timeout: error\n  mutable-runner-label: warn\n");
    let mut bad = Vec::new();
    let mut check = |name: &str, src: &[u8]| {
        let opts = LinterOptions { config: Some(cfg.clone()), no_ignores: true, ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let errs = l.lint(name, src, None).unwrap_or_default();
        for e in &errs {
            if !lookup_rule(&e.id).is_some_and(|r| r.fixable) || e.fix.is_some() || e.no_fix.is_some() {
                continue;
            }
            if let (Some(w), _) = jactionlint_workflow::parse(&String::from_utf8_lossy(src))
                && advice_only(e, &w)
            {
                continue;
            }
            bad.push(format!("{name}:{}: {} has neither a fix nor a reason: {}", e.line, e.id, e.message));
        }
    };
    for d in ["err", "examples", "fix", "ok"] {
        let mut files: Vec<_> = std::fs::read_dir(common::testdata().join(d))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"))
            .collect();
        files.sort();
        for f in files {
            check(&f.to_string_lossy(), &std::fs::read(&f).unwrap());
        }
    }
    // Every fifth workflow of the real-world corpus, as the Go test does without -short
    match real_world_corpus() {
        Some(files) => {
            for (name, src) in files.iter().step_by(5) {
                check(name, src);
            }
        }
        None => eprintln!("unzip is not on PATH: the real-world corpus is not checked"),
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// `realWorldCorpus`: the workflows of testdata/realworld/dataset.zip in the order of the archive, extracted with
/// unzip (no crate reads zip files), or None without unzip.
fn real_world_corpus() -> Option<Vec<(String, Vec<u8>)>> {
    let zip = common::testdata().join("realworld").join("dataset.zip");
    let list = Command::new("unzip").arg("-Z1").arg(&zip).output().ok().filter(|o| o.status.success())?;
    let dir = common::temp_dir("no-fix-corpus");
    let ok = Command::new("unzip").args(["-q", "-o"]).arg(&zip).arg("-d").arg(&dir).status().ok()?;
    assert!(ok.success(), "unzip failed");
    let files = String::from_utf8(list.stdout)
        .unwrap()
        .lines()
        .filter(|n| !n.is_empty() && !n.ends_with('/'))
        .map(|n| (n.to_string(), std::fs::read(dir.join(n)).unwrap()))
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    Some(files)
}

// format_fix_status_test.go

/// `fixStatusWorkflow`: a finding with a safe fix (missing-permissions), one with an unsafe fix (insecure-commands),
/// one whose fix needs an option (missing-timeout) and one that is advice only (concurrency-limits of a push
/// workflow), in a repository.
#[cfg(all(feature = "run", feature = "http"))]
fn fix_status_workflow() -> std::path::PathBuf {
    let root = common::temp_dir("fix-status");
    let wd = root.join(".github").join("workflows");
    std::fs::create_dir_all(&wd).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let f = wd.join("ci.yaml");
    std::fs::write(
        &f,
        "on: push\nenv:\n  ACTIONS_ALLOW_UNSECURE_COMMANDS: true\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n",
    )
    .unwrap();
    f
}

/// `runDocURLs`: the standard output of the command with the arguments.
#[cfg(all(feature = "run", feature = "http"))]
fn run_cmd(args: &[&str], f: &std::path::Path) -> String {
    let xdg = common::temp_dir("fix-status-xdg");
    let out = Command::new(BIN)
        .args(["--no-color", "--profile", "default", "--shellcheck=", "--pyflakes="])
        .args(args)
        .arg(f)
        .env("XDG_CONFIG_HOME", &xdg)
        .env_remove("JACTIONLINT_ONLINE")
        .current_dir(common::root())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[test]
#[cfg(all(feature = "run", feature = "http"))]
fn show_fix_status() {
    let f = fix_status_workflow();

    // off by default
    for format in ["text", "github", "oneline", "gcc"] {
        let out = run_cmd(&["--format", format], &f);
        assert!(
            !out.contains("no fix (") && !out.contains("fix: "),
            "{format}: the fix status is printed without --show-fix-status:\n{out}"
        );
    }

    // text: a line under each finding that can be fixed
    let out = run_cmd(&["--show-fix-status"], &f);
    for want in [
        "  = fix: Add permissions: contents: read (apply it with --fix)\n",
        "  = fix: Remove ACTIONS_ALLOW_UNSECURE_COMMANDS (may change behavior: apply it with --fix=unsafe)\n",
        "  = no fix (option-required): set the missing-timeout option default-minutes to enable the fix",
    ] {
        assert!(out.contains(want), "the output does not contain {want:?}:\n{out}");
    }
    // The finding that is advice only has no line: it is not a fix that is missing
    for block in out.split("ci.yaml:") {
        assert!(
            !(block.contains("[concurrency-limits]") && block.contains("  = ")),
            "an advice-only finding has a fix status:\n{block}"
        );
    }

    // oneline stays one line
    let out = run_cmd(&["--show-fix-status", "--format", "oneline"], &f);
    assert!(
        !out.contains("= ") && out.matches('\n').count() == out.matches("ci.yaml:").count(),
        "a finding must stay one line:\n{out}"
    );

    // github: in the message
    let out = run_cmd(&["--show-fix-status", "--format", "github"], &f);
    assert!(
        out.contains("%0Ano fix (option-required): set the missing-timeout option default-minutes"),
        "the message has no reason:\n{out}"
    );
    assert_eq!(
        out.matches('\n').count(),
        out.matches("::error ").count() + out.matches("::warning ").count() + out.matches("::notice ").count(),
        "an annotation must stay one line:\n{out}"
    );

    // formats which have the status as data are unchanged
    for format in ["json", "sarif", "gcc", "summary"] {
        assert_eq!(
            run_cmd(&["--format", format], &f),
            run_cmd(&["--show-fix-status", "--format", format], &f),
            "{format} changes with --show-fix-status"
        );
    }
}
