//! The passes of `--fix` and `--diff` with the linter and the command (fix_test.go, fix_engine_test.go,
//! source_write_invariants_test.go, readonly_regression_test.go, and the tests of `--fix` of
//! rule_dependabot_test.go, actions_lock_prune_test.go, online_pin_command_test.go and external_tools_test.go).
//!
//! The rules with fixes which the tests add come in through `LinterOptions::on_rules_created` (v2's
//! `OnRulesCreated`), and through `Command::on_rules_created` for the command (v2's `onRulesCreated`).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arbitre::cli::{Command, CommandRulesHook, EXIT_OK, EXIT_PROBLEMS, EXIT_USAGE};
use arbitre::linter::RulesHook;
use arbitre::linter::fix::{FixOptions, FixResult};
use arbitre::output::SharedBuf;
use arbitre::{Linter, LinterOptions, Output};
use arbitre_config::registry::Profile;
use arbitre_config::{Config, parse_config};
use arbitre_core::gofmt::go_quote;
use arbitre_core::{Fix, TextEdit};
use arbitre_fix::FixMode;
use arbitre_rules::{Pass, Rule, RuleBase, VisitResult};
use arbitre_workflow::ast::{Exec, Pos, Step, Workflow};
use common::TempDir;
use common::{fixture_config, testdata, with_test_profile};

// The rules of the tests

/// `replacingRule`: reports every `run:` script whose line contains one of the keys of the replacements, with a fix
/// which replaces it with the value.
struct ReplacingRule {
    base: RuleBase,
    src: String,
    replacements: Vec<(String, String)>,
    unsafe_: bool,
}

impl Pass for ReplacingRule {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.src = n.source.clone();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = &run.run else { return Ok(()) };
        // The offset of the value: the position is a line and a column in code points
        let lines: Vec<&str> = self.src.split_inclusive('\n').collect();
        let off: usize = lines[..r.pos.line - 1].iter().map(|l| l.len()).sum();
        let line = lines[r.pos.line - 1];
        for (from, to) in &self.replacements {
            if let Some(i) = line.find(from.as_str()) {
                let fix = Fix {
                    description: format!("replace {from}"),
                    unsafe_: self.unsafe_,
                    edits: vec![TextEdit { start: off + i, end: off + i + from.len(), new_text: to.clone() }],
                };
                self.base.report_with_fix(
                    "fixable",
                    r.pos,
                    format!("{} should be {}", go_quote(from), go_quote(to)),
                    Some(fix),
                );
            }
        }
        Ok(())
    }
}

impl Rule for ReplacingRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn replacing(repl: &[(&str, &str)], unsafe_: bool) -> Box<dyn Rule> {
    Box::new(ReplacingRule {
        base: RuleBase::new("replacer", ""),
        src: String::new(),
        replacements: repl.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        unsafe_,
    })
}

/// `flipRule`: "aaa" becomes "bbb" in a pass and "bbb" becomes "aaa" in the next.
struct FlipRule {
    base: RuleBase,
    src: String,
}

impl Pass for FlipRule {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.src = n.source.clone();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        for (a, b) in [("aaa", "bbb"), ("bbb", "aaa")] {
            if let Some(i) = self.src.find(&format!("echo {a}")) {
                let fix = Fix {
                    edits: vec![TextEdit { start: i + 5, end: i + 8, new_text: b.to_string() }],
                    ..Default::default()
                };
                self.base.report_with_fix("fixable", n.pos, "flip", Some(fix));
                return Ok(());
            }
        }
        Ok(())
    }
}

impl Rule for FlipRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `wholeFileRule`: fixes "aaa" in the `run:` of any file.
struct WholeFileRule {
    base: RuleBase,
    src: String,
}

impl Pass for WholeFileRule {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.src = n.source.clone();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(r) = &run.run else { return Ok(()) };
        if !r.value.contains("aaa") {
            return Ok(());
        }
        let lines: Vec<&str> = self.src.split_inclusive('\n').collect();
        if lines.len() < r.pos.line || !lines[r.pos.line - 1].contains("aaa") {
            return Ok(());
        }
        let off: usize = lines[..r.pos.line - 1].iter().map(|l| l.len()).sum();
        let i = lines[r.pos.line - 1].find("aaa").unwrap();
        let fix = Fix {
            edits: vec![TextEdit { start: off + i, end: off + i + 3, new_text: "AAA".to_string() }],
            ..Default::default()
        };
        self.base.report_with_fix("fixable", n.pos, "aaa", Some(fix));
        Ok(())
    }
}

impl Rule for WholeFileRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn whole_file_hook() -> RulesHook {
    Box::new(|mut rules| {
        rules.push(Box::new(WholeFileRule { base: RuleBase::new("whole", ""), src: String::new() }));
        rules
    })
}

/// `editRule`: reports every occurrence of `find` in the source with the rule ID, and a fix which replaces it with
/// `repl`.
struct EditRule {
    base: RuleBase,
    id: String,
    find: String,
    repl: String,
}

impl Pass for EditRule {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        let src = &n.source;
        let mut off = 0;
        while let Some(i) = src[off..].find(self.find.as_str()) {
            let at = off + i;
            let line = 1 + src[..at].matches('\n').count();
            let fix = Fix {
                description: self.id.clone(),
                unsafe_: false,
                edits: vec![TextEdit { start: at, end: at + self.find.len(), new_text: self.repl.clone() }],
            };
            self.base.report_with_fix(&self.id, Pos { line, col: 1 }, format!("found {}", self.find), Some(fix));
            off = at + self.find.len();
        }
        Ok(())
    }
}

impl Rule for EditRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `newEditRule`: the rules of the hooks of the tests, as `(id, find, repl)`.
type Edits = &'static [(&'static str, &'static str, &'static str)];

fn edit_rules(edits: Edits) -> Vec<Box<dyn Rule>> {
    edits
        .iter()
        .map(|(id, find, repl)| {
            let name: &'static str = format!("edit-{id}").leak();
            Box::new(EditRule {
                base: RuleBase::new(name, ""),
                id: id.to_string(),
                find: find.to_string(),
                repl: repl.to_string(),
            }) as Box<dyn Rule>
        })
        .collect()
}

/// `chain(newEditRule(...), ...)` for the linter.
fn edit_hook(edits: Edits) -> RulesHook {
    Box::new(move |mut rules| {
        rules.extend(edit_rules(edits));
        rules
    })
}

// The repositories and the linters

/// `writeProject`: a repository (a `.git` directory) with the files.
fn write_project(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    for (name, body) in files {
        let p = dir.path().join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    dir
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn read(p: &str) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn ci_path(root: &TempDir) -> String {
    s(&root.path().join(".github/workflows/ci.yaml"))
}

/// A linter with the hook and the configuration (`fixtureConfig` when `None`), the gcc format, and buffers for the
/// output and the log (`engineLinter`, `newFixLinter`).
fn fix_linter(
    root: &TempDir,
    hook: Option<RulesHook>,
    cfg: Option<Config>,
    format: &str,
) -> (Linter, SharedBuf, SharedBuf) {
    let (out, ob) = Output::buffer();
    let (log, lb) = Output::buffer();
    let opts = LinterOptions {
        working_dir: s(root.path()),
        format: format.to_string(),
        on_rules_created: hook,
        config: Some(cfg.unwrap_or_else(|| fixture_config(&[]))),
        ..Default::default()
    };
    (Linter::new(out, log, opts).unwrap(), ob, lb)
}

fn replacing_hook(repl: &'static [(&'static str, &'static str)], unsafe_: bool) -> RulesHook {
    Box::new(move |mut rules| {
        rules.push(replacing(repl, unsafe_));
        rules
    })
}

fn fix(l: &Linter, paths: &[String], opts: &FixOptions) -> FixResult {
    l.fix_files(paths, None, opts).unwrap()
}

fn mode(m: FixMode) -> FixOptions {
    FixOptions::new(m)
}

const FIX_WORKFLOW: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo aaa\n      - run: echo keep こんにちは bbb\n      - run: echo ${{ undefined_var }}\n";

#[cfg(unix)]
fn perm(p: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn chmod(p: &str, m: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
}

fn temp_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".arbitre-fix-"))
        .collect()
}

// fix_test.go

/// `TestFixFiles`.
#[test]
fn fix_files() {
    let root = write_project(&[(".github/workflows/ci.yaml", FIX_WORKFLOW)]);
    let path = ci_path(&root);
    #[cfg(unix)]
    chmod(&path, 0o755);

    let repl: &'static [(&str, &str)] = &[("aaa", "AAA"), ("bbb", "BBB")];
    let (l, out, log) = fix_linter(&root, Some(replacing_hook(repl, false)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));

    let want = FIX_WORKFLOW.replace("echo aaa", "echo AAA").replace("keep こんにちは bbb", "keep こんにちは BBB");
    assert_eq!(read(&path), want);
    #[cfg(unix)]
    assert_eq!(perm(&path), 0o755, "the permission changed");
    assert!(res.applied == 2 && res.fixed == [path.clone()], "unexpected result: {res:?}");
    // Only the error which cannot be fixed remains, and it is the only output
    assert!(res.errors.len() == 1 && res.errors[0].id == "undefined-property", "{:?}", res.errors);
    let o = out.text();
    assert!(o.contains("undefined-property") && !o.contains("fixable") && o.matches('\n').count() == 1, "{o:?}");
    assert!(log.text().contains("Fixed 2 problem(s) in 1 file(s)"), "summary must be in the log: {:?}", log.text());

    // Idempotent: nothing changes the second time and the file is not touched
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    let (l, _, log) = fix_linter(&root, Some(replacing_hook(repl, false)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(
        res.applied == 0 && res.fixed.is_empty() && res.errors.len() == 1 && !log.text().contains("Fixed"),
        "the second run must not fix anything: {res:?} {:?}",
        log.text()
    );
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before, "a file without fixes was rewritten");
    let left = temp_files(&root.path().join(".github/workflows"));
    assert!(left.is_empty(), "temporary files remain: {left:?}");
}

/// `TestFixFilesUnsafe`.
#[test]
fn fix_files_unsafe() {
    let root = write_project(&[(".github/workflows/ci.yaml", FIX_WORKFLOW)]);
    let path = ci_path(&root);
    let repl: &'static [(&str, &str)] = &[("aaa", "AAA")];

    let (l, _, _) = fix_linter(&root, Some(replacing_hook(repl, true)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    let b = read(&path);
    assert!(b == FIX_WORKFLOW && res.applied == 0 && res.errors.len() == 2, "an unsafe fix was applied: {res:?}\n{b}");

    let (l, _, _) = fix_linter(&root, Some(replacing_hook(repl, true)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Unsafe));
    let b = read(&path);
    assert!(
        b.contains("echo AAA") && res.applied == 1 && res.errors.len() == 1,
        "an unsafe fix must be applied on request: {res:?}\n{b}"
    );
}

/// `TestFixFilesRepeatsUntilNothingChanges`.
#[test]
fn fix_files_repeats_until_nothing_changes() {
    let root = write_project(&[(
        ".github/workflows/ci.yaml",
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo one\n",
    )]);
    let path = ci_path(&root);

    // The fix of the first pass makes the rule report the second one
    let (l, _, _) = fix_linter(&root, Some(replacing_hook(&[("one", "two"), ("two", "three")], false)), None, "");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(read(&path).contains("echo three"), "fixing must repeat: {}", read(&path));
    assert!(res.applied == 2 && res.fixed.len() == 1 && res.errors.is_empty(), "unexpected result: {res:?}");

    // A rule whose fixes undo each other cannot make the loop endless
    std::fs::write(&path, "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo aaa\n")
        .unwrap();
    // "aaa" -> "bbb" is applied in a pass and "bbb" -> "aaa" in the next pass
    let hook: RulesHook = Box::new(|mut rules| {
        rules.push(Box::new(FlipRule { base: RuleBase::new("flip", ""), src: String::new() }));
        rules
    });
    let (l, _, _) = fix_linter(&root, Some(hook), None, "");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    // The fixes undo each other: the file is left as it was and the failure names the rule
    let b = read(&path);
    assert!(
        b.contains("echo aaa") && res.applied == 0 && res.fixed.is_empty(),
        "a cycle must leave the file as it was: {res:?}\n{b}"
    );
    assert!(
        res.failures.len() == 1
            && res.failures[0].rules[0] == "fixable"
            && res.failures[0].reason.contains("undo each other"),
        "the failure must name the rule: {:?}",
        res.failures
    );
}

/// `TestFixRepositoryAndManyFiles`.
#[test]
fn fix_repository_and_many_files() {
    let wf =
        |n: &str| format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {n}\n");
    let (a, b, c) = (wf("aaa"), wf("zzz"), wf("aaa"));
    let root = write_project(&[
        (".github/workflows/a.yaml", &a),
        (".github/workflows/b.yaml", &b),
        (".github/workflows/c.yaml", &c),
    ]);
    let (l, _, _) = fix_linter(&root, Some(whole_file_hook()), None, "gcc");
    let res = l.fix_repository(&s(root.path()), &mode(FixMode::Safe)).unwrap();
    assert!(res.applied == 2 && res.fixed.len() == 2 && res.errors.is_empty(), "unexpected result: {res:?}");
    for n in ["a", "c"] {
        let b = read(&s(&root.path().join(format!(".github/workflows/{n}.yaml"))));
        assert!(b.contains("echo AAA"), "{n}.yaml was not fixed: {b}");
    }
    assert_eq!(read(&s(&root.path().join(".github/workflows/b.yaml"))), wf("zzz"), "b.yaml must not change");

    // Errors
    let outside = TempDir::new();
    assert!(l.fix_repository(&s(outside.path()), &mode(FixMode::Safe)).is_err(), "outside of a project");
    assert!(
        l.fix_files(&[s(&root.path().join("nothing.yaml"))], None, &mode(FixMode::Safe)).is_err(),
        "a missing file must be an error"
    );
    // v2's invalid mode (0) cannot be written: FixMode has the two modes only
    let res = l.fix_files(&[], None, &mode(FixMode::Safe)).unwrap();
    assert_eq!(res.applied, 0, "no file: {res:?}");
}

/// Runs the command in the directory (`""` for the one of the process) with the hook of the rules, and returns the
/// exit status, stdout and stderr. Without `--profile` it runs with the correctness profile, which the Go tests give
/// a configuration without a profile (`implicitProfile`).
fn run_command(dir: &str, hook: Option<CommandRulesHook>, args: &[&str]) -> (i32, String, String) {
    let (stdout, out) = Output::buffer();
    let (stderr, err) = Output::buffer();
    let mut stdin = std::io::empty();
    let mut cmd = Command { stdin: &mut stdin, stdout, stderr, working_dir: dir.to_string(), on_rules_created: hook };
    let mut all = vec!["arbitre".to_string()];
    if !args.contains(&"--profile") {
        all.extend(["--profile".to_string(), "correctness".to_string()]);
    }
    all.extend(args.iter().map(|a| a.to_string()));
    let code = cmd.main(&all);
    (code, out.text(), err.text())
}

fn command_replacing_hook(repl: &'static [(&'static str, &'static str)], unsafe_: bool) -> CommandRulesHook {
    Arc::new(move |mut rules| {
        rules.push(replacing(repl, unsafe_));
        rules
    })
}

/// `sarifRunOf(...)["results"]`.
fn sarif_results(stdout: &str) -> Vec<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    v["runs"][0]["results"].as_array().cloned().unwrap_or_default()
}

/// `TestCommandFix`.
#[test]
fn command_fix() {
    let root = write_project(&[(".github/workflows/ci.yaml", FIX_WORKFLOW)]);
    let path = ci_path(&root);
    let cfg = s(&root.path().join("arbitre.yaml"));
    let aaa: &'static [(&str, &str)] = &[("aaa", "AAA")];
    let run = |hook: Option<CommandRulesHook>, args: &[&str]| {
        let mut all = vec!["--no-color", "--config-file", &cfg];
        all.extend(args);
        run_command("", hook, &all)
    };
    std::fs::write(
        &cfg,
        "rules:\n  local-action-checkout: off\n  unsound-ternary: off\n  workflow-run-names: off\n  missing-timeout: off\n",
    )
    .unwrap();

    // Unfixable errors remain: exit status 1
    let (code, stdout, stderr) = run(Some(command_replacing_hook(aaa, false)), &["--fix", &path]);
    assert!(
        code == EXIT_PROBLEMS
            && stdout.contains("undefined variable")
            && stderr.contains("Fixed 1 problem(s) in 1 file(s)"),
        "exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(read(&path).contains("echo AAA"), "not fixed: {}", read(&path));

    // Run again: nothing to fix. The exit status stays 1 because of the remaining error
    let (code, stdout, stderr) = run(Some(command_replacing_hook(aaa, false)), &["--fix", &path]);
    assert!(
        code == EXIT_PROBLEMS && !stderr.contains("Fixed") && stdout.contains("undefined variable"),
        "exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Everything is fixed: exit status 0 and no output
    std::fs::write(&path, FIX_WORKFLOW.replacen("\n      - run: echo ${{ undefined_var }}", "", 1)).unwrap();
    let (code, stdout, stderr) = run(Some(command_replacing_hook(aaa, false)), &["--fix", &path]);
    assert!(
        code == EXIT_OK && stdout.is_empty() && stderr.contains("Fixed 1 problem(s)"),
        "exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
    );

    // With SARIF the only thing on stdout is the log of what remains
    std::fs::write(&path, FIX_WORKFLOW).unwrap();
    let (code, stdout, _) = run(Some(command_replacing_hook(aaa, false)), &["--fix", "--format", "sarif", &path]);
    let results = sarif_results(&stdout);
    assert!(
        code == EXIT_PROBLEMS && results.len() == 1 && results[0]["ruleId"] == "undefined-property",
        "exit status {code}, results {results:?}"
    );

    // --fix=unsafe
    std::fs::write(&path, FIX_WORKFLOW).unwrap();
    let (code, _, _) = run(Some(command_replacing_hook(aaa, true)), &["--fix", &path]);
    assert!(
        !read(&path).contains("echo AAA") && code == EXIT_PROBLEMS,
        "an unsafe fix must not be applied by --fix: {}",
        read(&path)
    );
    run(Some(command_replacing_hook(aaa, true)), &["--fix=unsafe", &path]);
    assert!(read(&path).contains("echo AAA"), "--fix=unsafe must apply it: {}", read(&path));

    // Only warnings remain: exit status 0
    std::fs::write(&cfg, "rules:\n  undefined-property: warn\n  missing-timeout: off\n").unwrap();
    let (code, stdout, _) = run(None, &["--fix", &path]);
    assert!(code == EXIT_OK && stdout.contains("warning:"), "exit status {code}, stdout {stdout}");

    // Without a file, the files of the project are fixed
    std::fs::write(&path, FIX_WORKFLOW).unwrap();
    let (_, _, stderr) =
        run_command(&s(root.path()), Some(command_replacing_hook(aaa, false)), &["--no-color", "--fix"]);
    assert!(read(&path).contains("echo AAA"), "the project was not fixed: {}\n{stderr}", read(&path));

    // Invalid usage
    let (code, _, stderr) = run(None, &["--fix", "-"]);
    assert!(code == EXIT_USAGE && stderr.contains("stdin"), "--fix with stdin: {code} {stderr:?}");
    let (code, _, stderr) = run(None, &["--fix=maybe", &path]);
    assert!(code == EXIT_USAGE && stderr.contains("--fix"), "--fix=maybe: {code} {stderr:?}");
    let (code, _, stderr) = run(None, &["--fix=false", &path]);
    assert!(code == EXIT_USAGE && stderr.contains("--fix=unsafe"), "--fix=false: {code} {stderr:?}");
}

const BROKEN_DEPENDABOT: &str =
    "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    unknown-key: 1\n";

/// `TestFixRepositoryIncludesTheDependabotConfiguration`: `fix_repository` looks at the files `lint_repository`
/// looks at, the Dependabot configuration included: its findings are part of what remains.
#[test]
fn fix_repository_includes_the_dependabot_configuration() {
    let wf = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo aaa\n";
    let root = write_project(&[(".github/workflows/a.yaml", wf), (".github/dependabot.yml", BROKEN_DEPENDABOT)]);
    let (l, out, _) = fix_linter(&root, Some(whole_file_hook()), None, "gcc");

    let lint = l.lint_repository(&s(root.path())).unwrap();
    let want = lint.iter().filter(|e| e.filepath.ends_with("dependabot.yml")).count();
    assert!(want > 0, "lint_repository reports nothing for the broken dependabot.yml: {lint:?}");

    let before = out.text().len();
    let res = l.fix_repository(&s(root.path()), &mode(FixMode::Safe)).unwrap();
    assert_eq!(res.applied, 1, "the workflow should be fixed: {res:?}");
    let got = res.errors.iter().filter(|e| e.filepath.ends_with("dependabot.yml")).count();
    let o = out.text()[before..].to_string();
    assert!(
        got == want && o.contains("dependabot.yml"),
        "the findings of dependabot.yml are missing: {got} of {want}\n{o}"
    );
}

/// `strict-exit` in the config file makes a warning exit with status 1, like `--strict-exit`.
#[test]
fn command_strict_exit_config() {
    let root = write_project(&[(".github/workflows/ci.yaml", FIX_WORKFLOW)]);
    let path = ci_path(&root);
    let cfg = s(&root.path().join("arbitre.yaml"));
    let warn = "rules:\n  undefined-property: warn\n  missing-timeout: off\n";
    let run = |extra: &[&str]| {
        let mut all = vec!["--no-color", "--config-file", &cfg[..]];
        all.extend(extra);
        all.push(&path);
        run_command("", None, &all).0
    };
    std::fs::write(&cfg, warn).unwrap();
    assert_eq!(run(&[]), EXIT_OK, "warnings only");
    assert_eq!(run(&["--strict-exit"]), EXIT_PROBLEMS, "the flag");
    std::fs::write(&cfg, format!("strict-exit: true\n{warn}")).unwrap();
    assert_eq!(run(&[]), EXIT_PROBLEMS, "strict-exit: true");
    std::fs::write(&cfg, format!("strict-exit: false\n{warn}")).unwrap();
    assert_eq!(run(&[]), EXIT_OK, "strict-exit: false");
}

/// `TestCommandFixWithoutArgumentsReportsTheDependabotConfiguration`.
#[test]
fn command_fix_without_arguments_reports_the_dependabot_configuration() {
    let root = write_project(&[
        (
            ".github/workflows/ci.yaml",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n",
        ),
        (".github/dependabot.yml", BROKEN_DEPENDABOT),
    ]);
    let (code, stdout, stderr) = run_command(&s(root.path()), None, &["--no-color", "--fix"]);
    assert!(
        code == EXIT_PROBLEMS && stdout.contains("dependabot.yml"),
        "exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
}

// fix_engine_test.go

const ENGINE_WORKFLOW: &str =
    "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo aaa\n      - run: echo ccc\n";

fn engine_project() -> (TempDir, String) {
    let root = write_project(&[(".github/workflows/ci.yaml", ENGINE_WORKFLOW)]);
    let path = ci_path(&root);
    (root, path)
}

/// `TestFixOnlyRules`.
#[test]
fn fix_only_rules() {
    let (root, path) = engine_project();
    const HOOK: Edits = &[("rule-a", "aaa", "AAA"), ("rule-c", "ccc", "CCC")];

    let (l, _, _) = fix_linter(&root, Some(edit_hook(HOOK)), None, "gcc");
    let opts = FixOptions { rules: vec!["rule-c".to_string()], ..mode(FixMode::Safe) };
    let res = fix(&l, std::slice::from_ref(&path), &opts);
    let b = read(&path);
    assert!(b.contains("echo aaa") && b.contains("echo CCC"), "only rule-c must be fixed:\n{b}");
    assert!(
        res.applied == 1 && res.by_rule.get("rule-c") == Some(&1) && res.by_rule.len() == 1,
        "unexpected result: {res:?}"
    );
    // The finding of the other rule remains
    assert!(res.errors.len() == 1 && res.errors[0].id == "rule-a", "rule-a must remain: {:?}", res.errors);

    // The same restriction from the config file
    let mut cfg = fixture_config(&[]);
    cfg.fix.rules = Some(vec!["rule-a".to_string()]);
    let (l, _, _) = fix_linter(&root, Some(edit_hook(HOOK)), Some(cfg), "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    let b = read(&path);
    assert!(
        b.contains("echo AAA") && b.contains("echo CCC") && res.applied == 1,
        "the config must restrict to rule-a (rule-c was fixed before):\n{b}\n{res:?}"
    );
}

/// `TestFixDryRunWritesNothing`.
#[test]
fn fix_dry_run_writes_nothing() {
    let (root, path) = engine_project();
    let (l, out, log) = fix_linter(&root, Some(edit_hook(&[("rule-a", "aaa", "AAA")])), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &FixOptions { dry_run: true, ..mode(FixMode::Safe) });
    assert_eq!(read(&path), ENGINE_WORKFLOW, "the file must not be written");
    let rel = ".github/workflows/ci.yaml";
    let want = format!(
        "--- a/{rel}\n+++ b/{rel}\n@@ -3,5 +3,5 @@\n   j:\n     runs-on: ubuntu-latest\n     steps:\n-      - run: echo aaa\n+      - run: echo AAA\n       - run: echo ccc\n"
    );
    assert_eq!(res.diff, want);
    assert_eq!(out.text(), want);
    let log = log.text();
    assert!(log.contains("Would fix 1 problem(s) in 1 file(s)") && log.contains("rule-a: 1"), "summary: {log:?}");
    assert!(res.applied == 1 && res.fixed.len() == 1, "unexpected result: {res:?}");
}

/// `TestFixRefusesAFixWhichBreaksTheFile`.
#[test]
fn fix_refuses_a_fix_which_breaks_the_file() {
    let (root, path) = engine_project();
    // bad-rule turns the steps into an unterminated flow sequence. good-rule is fine
    const HOOK: Edits =
        &[("bad-rule", "runs-on: ubuntu-latest", "runs-on: [ubuntu-latest"), ("good-rule", "ccc", "CCC")];
    let (l, _, log) = fix_linter(&root, Some(edit_hook(HOOK)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    let b = read(&path);
    assert!(
        !b.contains("[ubuntu") && b.contains("echo CCC"),
        "the bad fix must be refused and the good one applied:\n{b}"
    );
    assert!(
        res.failures.len() == 1
            && res.failures[0].rules[0] == "bad-rule"
            && res.failures[0].reason.contains("not valid YAML"),
        "the failure must name the rule: {:?}",
        res.failures
    );
    assert!(res.by_rule.get("good-rule") == Some(&1) && !res.by_rule.contains_key("bad-rule"), "{:?}", res.by_rule);
    assert!(log.text().contains("bad-rule"), "the log must name the rule: {:?}", log.text());
}

/// `TestFixRefusesAChangeAwayFromTheEdits`: an edit which stays valid YAML is allowed to change what it covers.
#[test]
fn fix_allows_a_change_within_the_edits() {
    let (root, path) = engine_project();
    let (l, _, _) = fix_linter(&root, Some(edit_hook(&[("rename", "  j:\n", "  k:\n")])), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(res.failures.is_empty() && res.applied == 1, "an edit is allowed to change what it covers: {res:?}");
}

/// `TestFixDoesNotConverge`.
#[test]
fn fix_does_not_converge() {
    let (root, path) = engine_project();
    // The text grows with each pass: echo aaa -> echo aaaa -> ...
    let (l, _, log) = fix_linter(&root, Some(edit_hook(&[("grower", "echo aaa", "echo aaaa")])), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &FixOptions { max_passes: 3, ..mode(FixMode::Safe) });
    assert_eq!(read(&path), ENGINE_WORKFLOW, "the file must be left as it was");
    assert!(
        res.failures.len() == 1
            && res.failures[0].rules[0] == "grower"
            && res.failures[0].reason.contains("did not converge after 3 passes"),
        "unexpected failures: {:?}",
        res.failures
    );
    assert!(res.applied == 0 && res.fixed.is_empty(), "nothing counts as fixed: {res:?}");
    let log = log.text();
    assert!(log.contains("error:") && log.contains("grower"), "the log must report it: {log:?}");
}

/// `TestFixKeepsCRLFModeAndSymlink`.
#[cfg(unix)]
#[test]
fn fix_keeps_crlf_mode_and_symlink() {
    let crlf = ENGINE_WORKFLOW.replace('\n', "\r\n");
    let root = write_project(&[("real/ci.yaml", &crlf)]);
    let real = s(&root.path().join("real/ci.yaml"));
    chmod(&real, 0o750);
    std::fs::create_dir_all(root.path().join(".github/workflows")).unwrap();
    let link = ci_path(&root);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let (l, _, _) = fix_linter(&root, Some(edit_hook(&[("rule-a", "aaa", "AAA")])), None, "gcc");
    fix(&l, std::slice::from_ref(&link), &mode(FixMode::Safe));
    assert_eq!(read(&real), crlf.replacen("aaa", "AAA", 1), "CRLF must be kept");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the symbolic link must stay a link");
    assert_eq!(perm(&real), 0o750, "the mode changed");
    let left = temp_files(&root.path().join("real"));
    assert!(left.is_empty(), "temporary files remain: {left:?}");
}

/// `TestFixRefusesToWriteAFileChangedMeanwhile`.
#[test]
fn fix_refuses_to_write_a_file_changed_meanwhile() {
    let root = write_project(&[("a.yaml", "x: 1\n")]);
    let p = s(&root.path().join("a.yaml"));
    let err = arbitre_fix::write::write_file_unchanged(&p, b"different\n", b"y").unwrap_err();
    assert!(err.contains("changed while"), "{err}");
    assert_eq!(read(&p), "x: 1\n", "the file must not be written");
    arbitre_fix::write::write_file_unchanged(&p, b"x: 1\n", b"y: 2\n").unwrap();
    assert_eq!(read(&p), "y: 2\n", "the file must be written");
}

/// `TestCommandDiffAndRules`.
#[test]
fn command_diff_and_rules() {
    let root = write_project(&[
        (".github/workflows/ci.yaml", ENGINE_WORKFLOW),
        (
            "arbitre.yaml",
            "rules:\n  insecure-commands: error\n  local-action-checkout: off\n  unsound-ternary: off\n  workflow-run-names: off\n  missing-timeout: off\n",
        ),
    ]);
    let path = ci_path(&root);
    let cfg = s(&root.path().join("arbitre.yaml"));
    let run = |args: &[&str]| {
        let hook: CommandRulesHook = Arc::new(|mut rules| {
            rules.extend(edit_rules(&[("template-injection", "aaa", "AAA"), ("insecure-commands", "ccc", "CCC")]));
            rules
        });
        let mut all = vec!["--no-color", "--config-file", &cfg];
        all.extend(args);
        run_command("", Some(hook), &all)
    };

    let (code, stdout, stderr) = run(&["--diff", &path]);
    assert!(
        code == EXIT_PROBLEMS && stdout.contains("-      - run: echo aaa") && stdout.contains("+      - run: echo CCC"),
        "--diff: {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(read(&path), ENGINE_WORKFLOW, "--diff must not write");
    // The remaining errors do not mix with the diff on stdout
    let (code, stdout, _) = run(&["--diff", "--fix-rules", "template-injection", &path]);
    assert!(
        code == EXIT_PROBLEMS
            && !stdout.contains("CCC")
            && stdout.contains("AAA")
            && !stdout.contains("[edit-insecure-commands]"),
        "--diff --fix-rules: {code}\nstdout: {stdout}"
    );

    let (code, _, stderr) = run(&["--fix", "--fix-rules", "insecure-commands", &path]);
    let b = read(&path);
    assert!(
        code == EXIT_PROBLEMS
            && b.contains("echo CCC")
            && b.contains("echo aaa")
            && stderr.contains("insecure-commands: 1"),
        "--fix --fix-rules: {code}\n{b}\n{stderr}"
    );

    let (code, _, stderr) = run(&["--fix-rules", "insecure-commands", &path]);
    assert!(code == EXIT_USAGE && stderr.contains("--fix or --diff"), "--fix-rules without --fix: {code} {stderr:?}");
    let (code, _, stderr) = run(&["--diff", "--fix-rules=,", &path]);
    assert!(
        code == EXIT_USAGE && stderr.contains("lists no rule ID"),
        "an empty rule list must not select every fix: {code} {stderr:?}"
    );
    let (code, _, stderr) = run(&["--fix", "--fix-rules", "missing-timout", &path]);
    assert!(
        code == EXIT_USAGE && stderr.contains(r#"did you mean "missing-timeout""#),
        "unknown rule: {code} {stderr:?}"
    );
}

/// `TestConfigFixRules`.
#[test]
fn config_fix_rules() {
    let c = parse_config(b"fix:\n  rules: [missing-timeout, template-injection]\n").unwrap();
    let rules = c.fix.rules.unwrap_or_default();
    assert!(rules.len() == 2 && rules[1] == "template-injection", "unexpected rules: {rules:?}");
    for (input, want) in [
        ("fix:\n  rules: [missing-timout]\n", r#"unknown rule ID "missing-timout" in "fix.rules""#),
        ("fix:\n  rulez: []\n", r#"unknown key "rulez""#),
    ] {
        match parse_config(input.as_bytes()) {
            Err(e) => assert!(e.to_string().contains(want), "{input:?}: want an error with {want:?}, got {e}"),
            Ok(_) => panic!("{input:?}: want an error with {want:?}"),
        }
    }
}

fn pedantic_config() -> Config {
    with_test_profile(parse_config(b"profile: pedantic\nrules:\n  missing-timeout:\n    default-minutes: 5\n").unwrap())
}

/// `TestFixRealRulesOnTrickyYAML`: the fixes of the real rules over tricky YAML: every result is valid, nothing is
/// refused, and a second run changes nothing.
#[test]
fn fix_real_rules_on_tricky_yaml() {
    let steps = [
        ("double quoted", "      - run: \"echo ${{ github.event.issue.title }}\"\n"),
        ("single quoted", "      - run: 'echo ${{ github.event.issue.title }}'\n"),
        ("plain", "      - run: echo ${{ github.event.issue.title }}\n"),
        ("plain start", "      - run: ${{ github.event.issue.title }}\n"),
        ("literal", "      - run: |\n          echo ${{ github.event.issue.title }}\n          echo done\n"),
        ("folded", "      - run: >\n          echo ${{ github.event.issue.title }}\n"),
        ("env flow", "      - run: echo ${{ github.event.issue.title }}\n        env: {A: b}\n"),
        ("env block", "      - run: echo ${{ github.event.issue.title }}\n        env:\n          A: b\n"),
        ("flow step", "      - {run: 'echo ${{ github.event.issue.title }}'}\n"),
        ("colon in format", "      - run: \"echo ${{ format('{0}: {1}', github.event.issue.title, 'x') }}\"\n"),
        ("comment", "      - run: echo ${{ github.event.issue.title }} # note\n"),
        ("two", "      - run: echo ${{ github.event.issue.title }} ${{ github.event.pull_request.body }}\n"),
        (
            "github-script",
            "      - uses: actions/github-script@v7\n        with:\n          script: |\n            console.log('${{ github.event.issue.title }}')\n",
        ),
    ];
    for (name, step) in steps {
        for eol in ["\n", "\r\n"] {
            let src =
                format!("on: issues\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{step}").replace('\n', eol);
            let root = write_project(&[(".github/workflows/ci.yaml", &src)]);
            let path = ci_path(&root);
            let (l, _, _) = fix_linter(&root, None, Some(pedantic_config()), "");
            let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Unsafe));
            assert!(res.failures.is_empty(), "{name} {eol:?}: a fix was refused: {:?}", res.failures);
            let b = std::fs::read(&path).unwrap();
            if let Err(e) = arbitre_fix::verify::parse_yaml_docs(&b) {
                panic!("{name} {eol:?}: invalid YAML: {e:?}\n{}", String::from_utf8_lossy(&b));
            }
            let text = String::from_utf8(b.clone()).unwrap();
            assert!(
                eol == "\n" || !text.replace("\r\n", "").contains('\n'),
                "{name}: a bare LF was added to a CRLF file:\n{text:?}"
            );
            let (l, _, _) = fix_linter(&root, None, Some(pedantic_config()), "");
            let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Unsafe));
            let again = std::fs::read(&path).unwrap();
            assert!(res.applied == 0 && again == b, "{name} {eol:?}: the second run changed the file: {res:?}\n{text}");
        }
    }
}

/// `TestFixRetriesTheFixesDroppedForARefusedOne`: a refused fix does not keep an overlapping fix of another rule from
/// being applied.
#[test]
fn fix_retries_the_fixes_dropped_for_a_refused_one() {
    let (root, path) = engine_project();
    // Both rules edit "ubuntu-latest". The first one wins the overlap and breaks the file
    const HOOK: Edits = &[
        ("a-bad-rule", "runs-on: ubuntu-latest", "runs-on: [ubuntu-latest"),
        ("z-good-rule", "ubuntu-latest", "ubuntu-24.04"),
    ];
    let (l, _, _) = fix_linter(&root, Some(edit_hook(HOOK)), None, "gcc");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    let b = read(&path);
    assert!(
        b.contains("runs-on: ubuntu-24.04") && !b.contains("[ubuntu"),
        "the overlapping good fix must be applied once the bad one is refused:\n{b}"
    );
    assert!(res.failures.len() == 1 && res.by_rule.get("z-good-rule") == Some(&1), "unexpected result: {res:?}");
}

/// `TestWriteFileKeepingModeDoesNotTruncateWhenNoTempFileCanBeMade`: when no temporary file can be made next to the
/// file, it is not written in place: the error says so and the file is as it was.
#[cfg(unix)]
#[test]
fn write_file_keeping_mode_does_not_truncate_when_no_temp_file_can_be_made() {
    let dir = TempDir::new();
    let path = s(&dir.path().join("a.yaml"));
    std::fs::write(&path, "old\n").unwrap();
    let d = s(dir.path());
    chmod(&d, 0o555);
    struct Restore(String);
    impl Drop for Restore {
        fn drop(&mut self) {
            chmod(&self.0, 0o755);
        }
    }
    let _restore = Restore(d);
    // root can write in any directory (`os.Geteuid() == 0` in v2)
    if std::fs::write(dir.path().join("probe"), "").is_ok() {
        eprintln!("skipped: needs a directory that cannot be written");
        return;
    }
    let err = arbitre_fix::write::write_file_keeping_mode(&path, b"new\n").unwrap_err();
    assert!(err.contains("left as it was"), "want an error that says the file is untouched: {err}");
    assert_eq!(read(&path), "old\n", "the file changed");
}

// rule_dependabot_test.go

/// `makeDependabotProject`: a repository with a workflow, the files in `.github` and the configuration.
fn dependabot_project(files: &[(&str, &str)], config: &str) -> TempDir {
    let ci = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - run: echo hi\n";
    let mut all: Vec<(String, &str)> = vec![(".github/workflows/ci.yaml".to_string(), ci)];
    all.extend(files.iter().map(|(n, c)| (format!(".github/{n}"), *c)));
    all.push((".github/arbitre.yaml".to_string(), config));
    let refs: Vec<(&str, &str)> = all.iter().map(|(n, c)| (n.as_str(), *c)).collect();
    write_project(&refs)
}

/// `TestFixRepositoryFixesDependabot`.
#[test]
fn fix_repository_fixes_dependabot() {
    let src = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    insecure-external-code-execution: allow\n";
    let root = dependabot_project(
        &[("dependabot.yml", src)],
        "rules:\n  dependabot-execution: error\n  dependabot-cooldown:\n    default-days: 7\n",
    );
    let opts = LinterOptions {
        working_dir: s(root.path()),
        // The configuration file of the repository sets no profile: the Go tests run with the correctness one
        profile: Some(Profile::Correctness),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let res = l.fix_repository("", &mode(FixMode::Safe)).unwrap();
    let want = "version: 2\nupdates:\n  - package-ecosystem: npm\n    cooldown:\n      default-days: 7\n    directory: /\n    schedule:\n      interval: weekly\n    insecure-external-code-execution: allow\n";
    let b = read(&s(&root.path().join(".github/dependabot.yml")));
    assert!(b == want && res.applied == 1, "applied {} fixes: {b:?}", res.applied);
    // The unsafe fix remains as a finding
    assert!(res.errors.len() == 1 && res.errors[0].id == "dependabot-execution", "{:?}", res.errors);
}

/// `TestFixRepositoryKeepsSyntaxErrorsOfDependabot`: `--fix` without files fixes the Dependabot configuration and
/// still reports what it cannot fix, a syntax error included, so that the exit status stays 1.
#[test]
fn fix_repository_keeps_syntax_errors_of_dependabot() {
    let src = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    unknown-key: 1\n";
    let root = dependabot_project(&[("dependabot.yml", src)], "rules:\n  dependabot-cooldown:\n    default-days: 7\n");
    let (code, stdout, stderr) = run_command(&s(root.path()), None, &["--no-color", "--fix"]);
    assert!(
        code == EXIT_PROBLEMS && stdout.contains("unknown-key"),
        "exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
    );
    let b = read(&s(&root.path().join(".github/dependabot.yml")));
    assert!(b.contains("default-days: 7"), "the cooldown was not added: {b}");
}

// actions_lock_prune_test.go

/// `TestCommandLintsTheLockFileOfTheGivenWorkflows`: a hook which passes only the changed files: a workflow was
/// deleted, the lock file still lists it, and only another workflow is given. The stale entry is reported, and
/// `--fix` removes it from the lock file.
#[test]
// It runs the binary, which needs both features
#[cfg(all(feature = "run", feature = "http"))]
fn command_lints_the_lock_file_of_the_given_workflows() {
    let root = write_project(&[
        (".git/HEAD", "ref: refs/heads/main\n"),
        (
            ".github/workflows/ci.yml",
            "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
        ),
        (
            ".github/workflows/actions.lock",
            "version: 'v0.0.3'\nworkflows:\n    '.github/workflows/ci.yml':\n        - 'actions/checkout@v4'\n    '.github/workflows/two.yml':\n        - 'actions/checkout@v4'\ndependencies:\n    'actions/checkout@v4':\n        ref: 'v4'\n        commit: 'sha1-11d5960a326750d5838078e36cf38b85af677262'\n        owner_id: 44036562\n        repo_id: 197814629\n",
        ),
    ]);
    // v2 changes to the directory and gives the path relative to it: the binary runs in the directory
    let dir = root.path();
    let ci = ".github/workflows/ci.yml";
    let lock = root.path().join(".github/workflows/actions.lock");
    let env = [("XDG_CONFIG_HOME", s(dir)), ("ARBITRE_ONLINE", String::new())];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let (code, out, err) = common::run::run_bin(Some(dir), &["--format", "gcc", "--select", "actions-lock", ci], &env);
    assert!(
        code == 1 && (out.clone() + &err).contains(r#"two.yml" does not exist"#),
        "status {code}, the stale entry must be reported: {out}{err}"
    );

    let (code, out, err) = common::run::run_bin(Some(dir), &["--fix", "--select", "actions-lock", ci], &env);
    assert_eq!(code, 0, "status after --fix: {out}{err}");
    let b = read(&s(&lock));
    assert!(
        !b.contains("two.yml") && b.contains("ci.yml"),
        "the entry of two.yml must be removed and nothing else:\n{b}"
    );
}

// online_pin_command_test.go

/// `TestCommandOnlineFixPinsTags` with the fixture client instead of the fake server: offline `--fix` changes
/// nothing, online it pins the tags, and running it again changes nothing.
#[test]
fn online_fix_pins_tags() {
    let wf = |uses: &[&str]| {
        let mut s = String::from("on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n");
        for u in uses {
            s.push_str(&format!("      - {u}\n"));
        }
        s
    };
    let src = wf(&["uses: actions/checkout@v4", r#"uses: "actions/checkout@v4"   "#, "uses: actions/checkout@v4 # v4"]);
    let root = write_project(&[
        (".github/workflows/ci.yaml", &src),
        (".github/arbitre.yaml", "rules:\n  unpinned-uses: error\n"),
    ]);
    let path = ci_path(&root);
    let linter = |online: bool| {
        let opts = LinterOptions {
            working_dir: s(root.path()),
            profile: Some(Profile::Correctness),
            online,
            github_client: online.then(common::online_fixture_client),
            ..Default::default()
        };
        Linter::new(Output::discard(), Output::discard(), opts).unwrap()
    };

    // Without the online checks nothing can be resolved: the finding has no fix
    let res = fix(&linter(false), std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(!res.errors.is_empty() && res.applied == 0, "{res:?}");
    assert_eq!(read(&path), src, "offline --fix must not change the file");

    let res = fix(&linter(true), std::slice::from_ref(&path), &mode(FixMode::Safe));
    let pin = "11d5960a326750d5838078e36cf38b85af677262";
    let want = wf(&[
        &format!("uses: actions/checkout@{pin} # v4"),
        &format!(r#"uses: "actions/checkout@{pin}" # v4"#),
        &format!("uses: actions/checkout@{pin} # v4"),
    ]);
    let b = read(&path);
    assert!(b == want && res.errors.is_empty(), "unexpected result: {res:?}\n{b}\nwant:\n{want}");

    // Running it again changes nothing
    let res = fix(&linter(true), std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(res.applied == 0 && res.errors.is_empty() && read(&path) == b, "--fix is not idempotent: {res:?}");
}

// external_tools_test.go

/// `TestToolScriptsAreCountedOncePerFile`: `--fix` lints a file again for each pass, and `--diff` does too, but the
/// scripts of a file count once per run, as in a plain run. v2 runs it with an empty PATH; the commands here are
/// names which no PATH has, which the linter treats the same. With shellcheck and pyflakes installed it runs again
/// with them.
#[test]
fn tool_scripts_are_counted_once_per_file() {
    let mut runs = vec![("arbitre-test-no-shellcheck", "arbitre-test-no-pyflakes", false)];
    if common::tool("shellcheck").is_some() && common::tool("pyflakes").is_some() {
        runs.push(("shellcheck", "pyflakes", true));
    }
    for (shellcheck, pyflakes, installed) in runs {
        let root = write_project(&[]);
        // artipacked has a safe fix, so the file is linted again after the pass. Three scripts: two bash and one
        // python
        let src = "on: push\npermissions: {}\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n".to_string()
            + "      - uses: actions/checkout@08c6903cd8c0fde910a37f88322edcfb5dd907a8\n"
            + "      - run: echo one\n      - run: echo two\n        shell: bash\n      - run: print(1)\n        shell: python\n";
        let f = ci_path(&root);
        std::fs::create_dir_all(root.path().join(".github/workflows")).unwrap();
        let write = || std::fs::write(&f, &src).unwrap();
        let new_linter = || {
            let opts = LinterOptions {
                shellcheck: shellcheck.to_string(),
                pyflakes: pyflakes.to_string(),
                profile: Some(Profile::Default),
                ..Default::default()
            };
            Linter::new(Output::discard(), Output::discard(), opts).unwrap()
        };

        write();
        let plain = new_linter();
        plain.lint_file(&f, None).unwrap();
        let want = plain.external_tools();
        let counts = |t: &str| want.get(t).map(|s| if installed { s.scripts } else { s.skipped_scripts });
        assert!(counts("shellcheck") == Some(2) && counts("pyflakes") == Some(1), "the plain run: {want:?}");

        write();
        let fixer = new_linter();
        let res = fix(&fixer, std::slice::from_ref(&f), &mode(FixMode::Safe));
        assert!(res.applied > 0, "the file must have been fixed, so that it was linted again: {res:?}");
        assert_eq!(fixer.external_tools(), want, "--fix counted differently from a plain run");

        write();
        let diff = new_linter();
        fix(&diff, std::slice::from_ref(&f), &FixOptions { dry_run: true, ..mode(FixMode::Safe) });
        assert_eq!(diff.external_tools(), want, "--diff counted differently from a plain run");
        if !installed {
            let n = fixer.tool_notes();
            assert!(
                n.len() == 2
                    && n[0].contains("did not check 2 shell scripts")
                    && n[1].contains("did not check 1 Python script."),
                "the notes: {n:?}"
            );
        }
    }
}

// readonly_regression_test.go and source_write_invariants_test.go

const REGRESSION_SHA: &str = "11bd71901bbe5b1630ceea73d27597364c9af683";

/// `readOnlyWorkflow`: a workflow with a fixable finding (missing-permissions), so that `--diff` and `--fix` have
/// something to report.
fn read_only_workflow() -> String {
    format!(
        "on: push\r\njobs:\r\n  j:\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      # keep me\r\n      - uses: actions/checkout@{REGRESSION_SHA} # v4.2.2\r\n      - run: echo hi\r\n"
    )
}

/// `writeWorkflow`: a directory outside of any repository with the workflow `w.yaml`. The command runs in it, so that
/// the configuration of this repository stays out of the run.
fn write_workflow(content: &str) -> (TempDir, String) {
    let dir = TempDir::new();
    let path = s(&dir.path().join("w.yaml"));
    std::fs::write(&path, content).unwrap();
    (dir, path)
}

/// `runRegression`.
fn run_regression(dir: &TempDir, args: &[&str]) -> (i32, String, String) {
    let mut all = vec!["--profile", "default", "--shellcheck=", "--pyflakes="];
    all.extend(args);
    run_command(&s(dir.path()), None, &all)
}

/// `dirSnapshot`: every file under the directory with its content and its modification time.
fn dir_snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut snap = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                stack.push(p);
            } else {
                let m = std::fs::metadata(&p).unwrap().modified().unwrap();
                snap.insert(p.clone(), (std::fs::read(&p).unwrap(), m));
            }
        }
    }
    snap
}

/// `TestReadOnlyOutputsDoNotWriteSources`.
#[test]
fn read_only_outputs_do_not_write_sources() {
    let cases: &[(&str, &[&str], &str, i32)] = &[
        ("check", &[], "[missing-timeout]", 1),
        ("check-json", &["--format", "json"], r#""missing-timeout""#, 1),
        ("sarif", &["--format", "sarif"], r#""ruleId""#, 1),
        ("diff", &["--diff"], "+permissions:", 1),
        ("diff-sarif", &["--diff", "--format", "sarif"], "", -1),
    ];
    for (name, args, want_out, want_code) in cases {
        let (dir, path) = write_workflow(&read_only_workflow());
        let before = dir_snapshot(dir.path());
        let mut all = args.to_vec();
        all.push(&path);
        let (code, stdout, stderr) = run_regression(&dir, &all);
        assert!(*want_code < 0 || code == *want_code, "{name}: exit status {code}\nstdout: {stdout}\nstderr: {stderr}");
        assert!(
            (stdout.clone() + &stderr).contains(want_out),
            "{name}: no {want_out:?}\nstdout: {stdout}\nstderr: {stderr}"
        );
        assert!(dir_snapshot(dir.path()) == before, "{name}: a read-only run changed the directory");
        assert_eq!(read(&path), read_only_workflow(), "{name}: the source changed");
    }
}

/// `TestDiffPlansFixWithoutApplying`.
#[test]
fn diff_plans_fix_without_applying() {
    let (dir, path) = write_workflow(&read_only_workflow());
    let (_, diff, _) = run_regression(&dir, &["--diff", &path]);
    assert!(diff.contains("+permissions:"), "diff should plan the permissions fix: {diff:?}");
    assert_eq!(read(&path), read_only_workflow(), "--diff applied the fix");
    // The plan is real: applying it with --fix produces what the diff described, and the SHA/version comment and
    // unrelated comment survive with CRLF intact
    let (code, out, err) = run_regression(&dir, &["--fix", &path]);
    assert!(code == 0 || code == 1, "--fix failed: {code} {out} {err}");
    let got = read(&path);
    for want in [
        "permissions:".to_string(),
        "# keep me\r\n".to_string(),
        format!("actions/checkout@{REGRESSION_SHA} # v4.2.2\r\n"),
    ] {
        assert!(got.contains(&want), "the fixed file should contain {want:?}: {got:?}");
    }
    assert_eq!(got.matches('\n').count(), got.matches("\r\n").count(), "the fix introduced a bare LF: {got:?}");
}

/// `TestMigrateIgnoresKeepsVersionCommentOnUses`.
#[test]
fn migrate_ignores_keeps_version_comment_on_uses() {
    let src = format!(
        "on: push\r\njobs:\r\n  j:\r\n    runs-on: ubuntu-latest\r\n    timeout-minutes: 5\r\n    steps:\r\n      # unrelated\r\n      - name: x\r\n        uses: actions/checkout@{REGRESSION_SHA} # v4.2.2 # zizmor: ignore[artipacked]\r\n      - run: echo hi # plain trailing comment\r\n"
    );
    let (dir, path) = write_workflow(&src);
    let (code, out, err) = run_command(&s(dir.path()), None, &["--migrate-ignores", &path]);
    assert_eq!(code, 0, "{out}{err}");
    let got = read(&path);
    assert!(
        got.contains(&format!("uses: actions/checkout@{REGRESSION_SHA} # v4.2.2\r\n")),
        "the version comment must stay on the uses: line: {got:?}"
    );
    for want in ["# unrelated\r\n", "# arbitre ignore=artipacked\r\n", "# plain trailing comment\r\n"] {
        assert!(got.contains(want), "the result should contain {want:?}: {got:?}");
    }
    assert!(!got.contains("zizmor"), "the zizmor comment should be migrated away: {got:?}");
    assert_eq!(got.matches('\n').count(), got.matches("\r\n").count(), "the migration introduced a bare LF: {got:?}");
}

/// `TestFixKeepsVersionCommentOnUses`.
#[test]
fn fix_keeps_version_comment_on_uses() {
    let (dir, path) = write_workflow(&read_only_workflow());
    run_regression(&dir, &["--fix", &path]);
    let b = read(&path);
    assert!(
        b.contains(&format!("uses: actions/checkout@{REGRESSION_SHA} # v4.2.2")),
        "--fix detached the comment: {b:?}"
    );
}

/// `sourceVariants`: the line-ending and BOM variants of a fixture.
fn source_variants(src: &str) -> Vec<(&'static str, String)> {
    let lf = src.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    const BOM: &str = "\u{feff}";
    vec![
        ("lf", lf.clone()),
        ("crlf", crlf.clone()),
        ("bom-lf", format!("{BOM}{lf}")),
        ("bom-crlf", format!("{BOM}{crlf}")),
    ]
}

/// `fixtureWorkflows`: the workflows of testdata/fix, without the expected results.
fn fixture_workflows() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(testdata().join("fix"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.ends_with(".yaml") && !n.ends_with(".fixed.yaml") && !n.ends_with(".unsafe.yaml")
        })
        .collect();
    files.sort();
    assert!(files.len() >= 30, "testdata/fix must have the workflows but got {}", files.len());
    files
}

/// `TestReportingNeverWritesSourcesForEveryFixture`: a run which only reports (the formats, and `--diff`, which plans
/// the fixes) never touches the source, its modification time or the files next to it, whatever its line ends and
/// BOM.
#[test]
fn reporting_never_writes_sources_for_every_fixture() {
    let outputs: &[&[&str]] = &[
        &[],
        &["--format", "oneline"],
        &["--format", "json"],
        &["--format", "jsonl"],
        &["--format", "sarif"],
        &["--format", "summary"],
        &["--diff"],
        &["--fix=unsafe", "--diff"],
        &["--diff", "--format", "sarif"],
        &["--export-facts"],
    ];
    for f in fixture_workflows() {
        let raw = std::fs::read_to_string(&f).unwrap();
        let variants = source_variants(&raw);
        // The extreme variants cover the other two
        for (vname, content) in variants.iter().filter(|(n, _)| *n == "lf" || *n == "bom-crlf") {
            let name = format!("{}/{vname}", f.file_name().unwrap().to_string_lossy());
            let (dir, path) = write_workflow(content);
            let before = dir_snapshot(dir.path());
            for args in outputs {
                let mut all = args.to_vec();
                all.push(&path);
                // 0 is a clean run and 1 a run with findings; 2 and up is a command that failed before it linted
                let (code, stdout, stderr) = run_regression(&dir, &all);
                assert!(
                    code == 0 || code == 1,
                    "{name} {args:?}: exit status {code}\nstdout: {stdout}\nstderr: {stderr}"
                );
                assert!(dir_snapshot(dir.path()) == before, "{name} {args:?} changed the directory");
            }
            assert!(read(&path) == *content, "{name}: the source changed");
        }
    }
}

/// `TestMigrateIgnoresKeepsSourceShapeInEveryVariant`: `--migrate-ignores` rewrites sources, so it keeps what it does
/// not migrate: the version comment on the `uses:` line, the other comments, the BOM and the line ends.
#[test]
fn migrate_ignores_keeps_source_shape_in_every_variant() {
    let base = format!(
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      # unrelated\n      - uses: actions/checkout@{REGRESSION_SHA} # v4.2.2 # zizmor: ignore[artipacked]\n      - run: echo hi # plain trailing comment\n"
    );
    for (vname, content) in source_variants(&base) {
        let (dir, path) = write_workflow(&content);
        let (code, out, err) = run_command(&s(dir.path()), None, &["--migrate-ignores", &path]);
        assert_eq!(code, 0, "{vname}: {out}{err}");
        let got = read(&path);
        assert!(!got.contains("zizmor"), "{vname}: the zizmor comment should be migrated: {got:?}");
        assert_eq!(
            content.starts_with('\u{feff}'),
            got.starts_with('\u{feff}'),
            "{vname}: the BOM was added or removed"
        );
        let eol = if content.contains("\r\n") { "\r\n" } else { "\n" };
        for want in [
            format!("uses: actions/checkout@{REGRESSION_SHA} # v4.2.2{eol}"),
            format!("# unrelated{eol}"),
            format!("# plain trailing comment{eol}"),
            format!("# arbitre ignore=artipacked{eol}"),
        ] {
            assert!(got.contains(&want), "{vname}: the result should contain {want:?}: {got:?}");
        }
        assert_eq!(got.matches('\n').count(), got.matches(eol).count(), "{vname}: the line ends changed: {got:?}");
    }
}

// action_features_test.go

const ACTION_WITH_CHECKOUT: &str = "name: x\ndescription: y\nruns:\n  using: composite\n  steps:\n    - uses: actions/checkout@v4\n    - run: echo hi\n      shell: bash\n";

/// `TestActionFixes`: the fixes of the metadata of a local action.
#[test]
fn action_fixes() {
    let root = write_project(&[
        (
            ".github/workflows/ci.yml",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n",
        ),
        (".github/actions/x/action.yml", ACTION_WITH_CHECKOUT),
    ]);
    let path = s(&root.path().join(".github/actions/x/action.yml"));
    let cfg = with_test_profile(parse_config(b"rules:\n  artipacked: warn\n  unused-ignore: error\n").unwrap());
    let (l, _, _) = fix_linter(&root, None, Some(cfg), "");
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert!(res.applied == 1 && res.fixed.len() == 1, "unexpected result: {res:?}");
    let b = read(&path);
    assert!(b.contains("with:\n        persist-credentials: false"), "the fix was not applied:\n{b}");
    // Linting again is clean for the fixed rule and applies nothing
    assert!(!res.errors.iter().any(|e| e.id == "artipacked"), "the fixed finding remains: {:?}", res.errors);
    let res = fix(&l, std::slice::from_ref(&path), &mode(FixMode::Safe));
    assert_eq!(res.applied, 0, "fixing must be idempotent: {res:?}");
}

// baseline_test.go

/// `TestBaselineWithFixFixesBaselinedFindings`: `--fix` fixes the findings the baseline accepts too, and their entries
/// are unused afterwards.
#[test]
fn baseline_with_fix_fixes_baselined_findings() {
    let workflow = "name: CI\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: echo ${{ github.event.head_commit.message }}\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n";
    let root = write_project(&[
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".github/workflows/ci.yaml", workflow),
        (".github/arbitre.yaml", "rules:\n  missing-timeout:\n    default-minutes: 10\n"),
    ]);
    let dir = s(root.path());
    let run = |args: &[&str]| {
        let mut all = vec!["--no-color", "--shellcheck=", "--pyflakes=", "--rule-ids", "--format", "oneline"];
        all.extend(args);
        run_command(&dir, None, &all)
    };
    run(&["--baseline-write"]);
    let (code, out, err) = run(&["--baseline", "--fix"]);
    assert_eq!(code, 0, "every remaining finding is baselined: {out}{err}");
    let got = read(&ci_path(&root));
    assert_eq!(got.matches("timeout-minutes: 10").count(), 2, "--fix must fix the baselined findings, too:\n{got}");
    let (code, out, _) = run(&["--baseline-check"]);
    let unused = out.lines().filter(|l| l.ends_with(" [unused-baseline-entry]")).count();
    assert!(code == 0 && unused == 2, "the fixed findings leave unused entries: {code} {out:?}");
}

// config_ignores_round3_test.go

/// `TestFixReportsConfigIgnoreFindings`: `--fix` reports the findings about the "ignores" of the configuration like a
/// plain run, and the configuration is no file to fix.
#[test]
fn fix_reports_config_ignore_findings() {
    let workflow = "name: ci\non: push\npermissions: {}\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/setup-node@v4\n        id: node\n        name: Set up node\n  lint:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - uses: actions/checkout@v4\n";
    let cfg = "profile: pedantic\nignores:\n  - {rule: unpinned-uses, uses: nothing/here, expires: 2026-10-15}\n  - {rule: unpinned-uses, uses: nothing/else}\n";
    let root = write_project(&[(".github/workflows/ci.yaml", workflow), (".github/arbitre.yaml", cfg)]);
    let dir = s(root.path());
    let opts = LinterOptions {
        working_dir: dir.clone(),
        config_file: format!("{dir}/.github/arbitre.yaml"),
        now: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_791_473_400)),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    let res = l.fix_repository(&dir, &mode(FixMode::Safe)).unwrap();
    let count = |id: &str| res.errors.iter().filter(|e| e.id == id).count();
    assert!(
        count("unused-ignore") == 2 && count("expired-ignore") == 1,
        "--fix must report the findings about the config like a plain run: {:?}",
        res.errors.iter().map(|e| format!("{}:{}", e.line, e.id)).collect::<Vec<_>>()
    );
    // The name of the file: the temporary directory has "arbitre" in its name
    for f in &res.fixed {
        let name = Path::new(f).file_name().unwrap().to_string_lossy();
        assert!(!(name.ends_with(".yaml") && name.contains("arbitre")), "the config file is not a file to fix: {f}");
    }
}
